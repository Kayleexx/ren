use super::{Runtime, storage_error};
use crate::{
    check,
    receipt::{self, Before},
    storage::{Drafted, Recorded},
};
use protocol::{
    Basis, CheckResult, CheckView, DraftState, ErrorBody, Mark, Price, ProofView, Receipt,
    ReceiptItem, RunId,
};

pub(super) struct Reviewed<'a> {
    pub root: &'a std::path::Path,
    pub state: DraftState,
    pub files: &'a [Drafted],
    pub hash: &'a str,
    pub check: Option<&'a CheckView>,
    pub rerun: Option<&'a check::Ran>,
}

fn seen(text: String) -> ReceiptItem {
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
        (Some(Mark::Risk), _) => 0,
        (Some(Mark::Unclear), _) => 1,
        (None, Basis::You | Basis::Rule) => 2,
        (None, _) => 3,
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
        let changed: Vec<_> = reviewed
            .files
            .iter()
            .map(|file| Before {
                path: &file.path,
                before: file.base.as_deref(),
                after: file.content.as_deref(),
            })
            .collect();
        let mut items = receipt::seen(&changed);
        if recorded.downloaded {
            items.push(seen("downloaded packages without asking you".to_owned()));
        }
        if recorded.helper_failed {
            items.push(seen("a helper did not finish".to_owned()));
        }
        for unkept in recorded.commands.iter().filter_map(|c| c.unkept.as_ref()) {
            items.push(seen(format!(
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
        let ran = reviewed.rerun.or(recorded.check.as_ref());
        if let Some((view, ran)) = reviewed.check.zip(ran)
            && view.result != CheckResult::NotChecked
        {
            proofs.retain(|proof| proof.command != view.command);
            proofs.push(ProofView {
                command: view.command.clone(),
                passed: view.result == CheckResult::Passed,
                current: ran.draft.as_deref() == Some(reviewed.hash),
                changed: 0,
                project_changed: ran.mark.is_some_and(|mark| moved(&format!("{mark:016x}"))),
            });
        }
        let mut cost = recorded.cost;
        cost.price = if recorded.unreported {
            None
        } else {
            self.priced(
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
            })
        };
        Ok(Receipt {
            noted: recorded.noted,
            items,
            proofs,
            cost,
        })
    }
}
