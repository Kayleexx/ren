use super::{Runtime, refuse, storage_error};
use crate::{
    check, receipt,
    storage::{Drafted, Recorded},
    tool::Sandbox,
};
use protocol::{
    Basis, CheckResult, CheckView, DraftState, ErrorBody, ErrorKind, Mark, Price, ProofView,
    Receipt, ReceiptItem, RunId,
};

pub(super) struct Reviewed<'a> {
    pub root: &'a std::path::Path,
    pub state: DraftState,
    pub files: &'a [Drafted],
    pub hash: &'a str,
    pub check: Option<&'a CheckView>,
    pub rerun: Option<&'a check::Ran>,
}

fn noticed(text: String) -> ReceiptItem {
    ReceiptItem {
        mark: Some(Mark::Risk),
        skipped: false,
        text,
        details: Vec::new(),
        basis: Basis::Seen,
        quote: None,
        source: None,
    }
}

fn weight(item: &ReceiptItem) -> u8 {
    match (item.mark, item.basis) {
        (Some(Mark::Serious), _) => 0,
        (Some(Mark::Risk), _) => 1,
        (Some(Mark::Unclear), _) => 2,
        (None, Basis::You | Basis::Rule) => 3,
        (None, _) => 4,
    }
}

impl Runtime {
    pub(super) async fn receipt(
        &self,
        run: RunId,
        reviewed: Reviewed<'_>,
    ) -> Result<Receipt, ErrorBody> {
        let recorded: Recorded = self
            .inner
            .store
            .call(move |db| db.receipt(run))
            .await
            .map_err(storage_error)?;
        let sandbox = Sandbox::new(reviewed.root.to_owned(), self.inner.data_dir.clone());
        let files = reviewed.files.to_vec();
        let mut items = tokio::task::spawn_blocking(move || receipt::of_draft(&sandbox, &files))
            .await
            .map_err(|error| refuse(ErrorKind::Storage, error))?;
        let moved = receipt::moved_to(reviewed.files);
        let left: Vec<&str> = reviewed
            .files
            .iter()
            .filter(|file| file.base.is_none() && file.content.is_some())
            .filter(|file| recorded.left.contains(&file.path))
            .filter(|file| !moved.contains(file.path.as_str()))
            .map(|file| file.path.as_str())
            .collect();
        if !left.is_empty() {
            let files = if left.len() == 1 {
                "a new file"
            } else {
                "new files"
            };
            items.push(noticed(format!(
                "a command left {files}: {}",
                left.join(", ")
            )));
        }
        let checked_unlimited = reviewed.rerun.or(recorded.check.as_ref());
        if recorded.unlimited || checked_unlimited.is_some_and(|ran| ran.unlimited) {
            items.push(noticed(
                "a command ran without a memory limit: systemd-run does not work here".to_owned(),
            ));
        }
        if recorded.downloaded {
            items.push(noticed("downloaded packages without asking you".to_owned()));
        }
        if recorded.helper_failed {
            items.push(noticed("a helper did not finish".to_owned()));
        }
        if recorded.helper_wrote && reviewed.check.is_none() {
            items.push(noticed(
                "the helpers' changes were not tested together".to_owned(),
            ));
        }
        for unkept in recorded.commands.iter().filter_map(|c| c.unkept.as_ref()) {
            items.push(noticed(format!(
                "a command made files that were not kept: {unkept}"
            )));
        }
        items.extend(recorded.items);
        items.sort_by_key(weight);
        let now = match reviewed.state {
            DraftState::Open => check::mark(reviewed.root).await,
            _ => None,
        };
        let moved = |mark: &str| now.is_some_and(|now| format!("{now:016x}") != mark);
        let mut proofs: Vec<ProofView> = recorded
            .commands
            .iter()
            .map(|command| ProofView {
                command: command.command.clone(),
                passed: command.passed,
                current: command.ran_on == reviewed.hash,
                changed: command.changed,
                project_changed: moved(&command.project_mark),
            })
            .collect();
        let wrote: Vec<&str> = recorded
            .commands
            .iter()
            .filter(|command| command.changed > 0 && command.last)
            .map(|command| command.command.as_str())
            .collect();
        let ran = reviewed.rerun.or(recorded.check.as_ref());
        if let Some((view, ran)) = reviewed.check.zip(ran)
            && ran.unrun.is_none()
        {
            proofs.retain(|proof| proof.command != view.command);
            proofs.push(ProofView {
                command: view.command.clone(),
                passed: match view.result {
                    CheckResult::Passed => true,
                    CheckResult::Failing => false,
                    CheckResult::NotChecked => ran.passed(),
                },
                current: ran.draft.as_deref() == Some(reviewed.hash),
                changed: 0,
                project_changed: ran.mark.is_some_and(|mark| moved(&format!("{mark:016x}"))),
            });
        }
        let checked = reviewed.check.map(|view| view.command.as_str());
        let before = proofs.len();
        proofs.retain(|proof| {
            let command = proof.command.as_str();
            proof.current || Some(command) == checked || wrote.contains(&command)
        });
        let older = u32::try_from(before - proofs.len()).unwrap_or(u32::MAX);
        let mut cost = recorded.cost;
        cost.price = self
            .priced(
                recorded
                    .models
                    .iter()
                    .map(|(model, ..)| (model.clone(), 0, 0))
                    .collect(),
            )
            .iter()
            .zip(&recorded.models)
            .try_fold(0_u64, |total, (spend, (_, input, output))| {
                let spent = match spend.price {
                    Price::Free | Price::Plan => 0,
                    Price::Paid { .. } if recorded.unreported => return None,
                    Price::Paid {
                        input: per_input,
                        output: per_output,
                    } => {
                        input
                            .saturating_mul(per_input)
                            .saturating_add(output.saturating_mul(per_output))
                            / 1_000_000
                    }
                    Price::Unknown => return None,
                };
                Some(total.saturating_add(spent))
            });
        Ok(Receipt {
            noted: recorded.noted,
            items,
            proofs,
            older,
            unread: receipt::unread(reviewed.files),
            cost,
        })
    }
}
