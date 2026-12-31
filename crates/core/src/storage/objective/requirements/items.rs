use super::*;

pub(in crate::storage) fn requirements(
    tx: &Tx<'_>,
    root: RunId,
) -> Result<Vec<RequirementView>, StorageError> {
    Ok(derived(tx, root)?.0)
}

pub(super) fn derived(
    tx: &Tx<'_>,
    root: RunId,
) -> Result<(Vec<RequirementView>, BTreeSet<String>), StorageError> {
    let mut statement = tx.prepare_cached(
        "SELECT o.arguments_json, coalesce(o.outcome_json, '') FROM tool_operations o
         JOIN tasks t ON t.id = o.task_id
         WHERE t.run_id = ?1 AND o.tool = 'progress' AND o.status = 'succeeded'
           AND o.superseded = 0 ORDER BY o.rowid",
    )?;
    let rows = statement
        .query_map([root.to_string()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let history = super::edits::edits(tx, root)?;
    let said = super::edits::said(&history);
    let mut order = Vec::new();
    let mut found: BTreeMap<String, RequirementView> = BTreeMap::new();
    let blank = |id: &str| RequirementView {
        id: id.to_owned(),
        text: String::new(),
        state: RequirementState::Pending,
        support: None,
        evidence: Vec::new(),
        note: None,
        revision: 1,
        check: None,
        tied: false,
        removed: false,
        reviewed: false,
        after: Vec::new(),
        waits: Vec::new(),
        assignee: None,
    };
    let mut streaks: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut first_checks: BTreeMap<String, String> = BTreeMap::new();
    let mut at = 0;
    for (arguments, outcome) in rows {
        let Ok(arguments) = serde_json::from_str(&arguments) else {
            continue;
        };
        let outcome: String = serde_json::from_str(&outcome).unwrap_or(outcome);
        let given = updates(&arguments).unwrap_or_default();
        let lines: Vec<&str> = outcome.lines().collect();
        let paired = lines.len() == given.len();
        for (place, update) in given.into_iter().enumerate() {
            let id = update.id.trim();
            let line = if paired {
                line_of(lines[place], id)
            } else {
                line_of(&outcome, id)
            };
            let (Some(state), Some(recorded_as)) = (RequirementState::parse(&update.state), line)
            else {
                continue;
            };
            let entry = found.entry(id.to_owned()).or_insert_with(|| {
                order.push(id.to_owned());
                blank(id)
            });
            at += 1;
            if !update.after.is_empty() {
                entry.after = prerequisites(&update.after);
            }
            let asked = recorded(recorded_as).unwrap_or(entry.revision);
            let user = said.get(id);
            if user.is_some_and(|user| user.removed || asked < user.revision) {
                continue;
            }
            if let Some(text) = update.text.filter(|_| user.is_none()) {
                entry.text = text;
            }
            let state = if state == RequirementState::Done && recorded_as.ends_with(UNPROVEN) {
                RequirementState::Unchecked
            } else {
                state
            };
            entry.state = state;
            let streak = streaks.entry(id.to_owned()).or_default();
            if recorded_as.contains(ANEW) {
                streak.clear();
            }
            if state.finished() {
                streak.push(at);
            } else {
                streak.clear();
            }
            if state != RequirementState::Done {
                entry.evidence.clear();
            }
            entry.note = update.note.or(entry.note.take());
            if let Some(check) = update.check {
                let next = format!("{} contains {:?}", check.path, check.contains);
                let same_goal = recorded(recorded_as).is_none_or(|at| at == entry.revision);
                if let Some(earlier) = entry.check.replace(next)
                    && same_goal
                    && entry.check.as_deref() != Some(earlier.as_str())
                {
                    first_checks.entry(id.to_owned()).or_insert(earlier);
                }
            }
            if let Some(calls) = resolved(recorded_as) {
                entry.evidence = calls;
            }
            entry.revision = recorded(recorded_as).unwrap_or(entry.revision);
        }
    }
    for (id, user) in &said {
        let entry = found.entry((*id).to_owned()).or_insert_with(|| {
            order.push((*id).to_owned());
            blank(id)
        });
        if let Some(text) = &user.text {
            entry.text.clone_from(text);
        }
        if user.removed {
            entry.state = RequirementState::Dropped;
            entry.removed = true;
            streaks.remove(*id);
            entry.evidence.clear();
            entry.note = None;
        }
        entry.revision = entry.revision.max(user.revision);
    }
    for edit in &history {
        if let super::edits::Change::Goal { kept, .. } = &edit.change {
            for id in kept {
                if let Some(entry) = found.get_mut(id) {
                    entry.revision = entry.revision.max(edit.revision);
                }
            }
        }
    }
    let holding = if found.is_empty() {
        Vec::new()
    } else {
        super::helpers::holders(tx, root)?
    };
    for view in found.values_mut() {
        view.assignee = holding
            .iter()
            .find(|(_, _, ids)| ids.contains(&view.id))
            .and_then(|(_, agent, _)| AgentName::try_from(agent.clone()).ok());
    }
    let checks = checks(tx, root)?;
    let completed = run_status(tx, root)? == RunState::Completed;
    let mut views = Vec::new();
    let mut reopened = BTreeSet::new();
    for id in order {
        let Some(mut view) = found.remove(&id) else {
            continue;
        };
        if view.state == RequirementState::Unchecked && checks.get(&view.id) == Some(&false) {
            reopen(&mut view);
            reopened.insert(view.id.clone());
        }
        if view.state == RequirementState::Done {
            let mut support = Support::Claimed;
            if !view.evidence.is_empty() {
                let mut all = true;
                for call in &view.evidence {
                    all &= cited(tx, root, call)? && permitted(tx, root, call)?;
                }
                if all {
                    support = if completed {
                        Support::Current
                    } else {
                        Support::Evidenced
                    };
                }
            }
            view.support = Some(support);
            if support == Support::Claimed && !view.evidence.is_empty() && !completed {
                view.note = Some(format!(
                    "{}recorded as done, but what was cited no longer counts; show it again",
                    noted(view.note.take())
                ));
                view.state = RequirementState::Pending;
                view.support = None;
                reopened.insert(view.id.clone());
                views.push(view);
                continue;
            }
            match checks.get(&view.id) {
                Some(true) => {
                    view.support = Some(Support::Found);
                    if let Some(first) = first_checks.get(&view.id) {
                        view.note = Some(format!(
                            "the agent changed what this is checked by; it was {first}"
                        ));
                    }
                }
                Some(false) => {
                    reopen(&mut view);
                    reopened.insert(view.id.clone());
                }
                None => {}
            }
        }
        views.push(view);
    }
    tied(tx, root, &history, &mut views)?;
    depend::settle(
        &mut views,
        &streaks,
        super::edits::goal_revision(&history),
        &said,
    );
    Ok((views, reopened))
}

fn tied(
    tx: &Tx<'_>,
    root: RunId,
    history: &[super::edits::Edit],
    views: &mut [RequirementView],
) -> Result<(), StorageError> {
    let ids: Vec<&str> = history
        .iter()
        .filter_map(|edit| match &edit.change {
            super::edits::Change::Tie { id } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let passed = crate::storage::check::passes(tx, root)?;
    for view in views
        .iter_mut()
        .filter(|view| ids.contains(&view.id.as_str()) && !view.removed)
    {
        view.tied = true;
        if passed && view.state.finished() {
            view.state = RequirementState::Done;
            view.support = Some(Support::Checked);
        }
    }
    Ok(())
}

fn reopen(view: &mut RequirementView) {
    let check = view.check.as_deref().unwrap_or("what it said");
    view.note = Some(format!(
        "{}recorded as done, but Ren's check did not pass: it is not true that {check}; look \
         again and record what is really there",
        noted(view.note.take())
    ));
    view.state = RequirementState::Pending;
    view.support = None;
}

pub(super) fn prerequisites(given: &[String]) -> Vec<String> {
    given
        .iter()
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty() && id != "none")
        .collect()
}

fn noted(note: Option<String>) -> String {
    note.map_or(String::new(), |note| {
        let note: String = note.chars().take(MAX_NOTED).collect();
        format!("you noted \"{note}\"; ")
    })
}

pub(super) fn checks(tx: &Tx<'_>, root: RunId) -> Result<BTreeMap<String, bool>, StorageError> {
    Ok(tx
        .query_row(
            "SELECT checks FROM objectives WHERE run_id = ?1",
            [root.to_string()],
            |row| row.get::<_, Option<String>>(0),
        )?
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default())
}

pub(in crate::storage) fn outstanding(tx: &Tx<'_>, root: RunId) -> Result<bool, StorageError> {
    let history = super::edits::edits(tx, root)?;
    let goal = super::edits::goal_revision(&history);
    let checks = checks(tx, root)?;
    let noted = history
        .iter()
        .filter_map(|edit| match &edit.change {
            super::edits::Change::Asked { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    Ok(requirements(tx, root)?.iter().any(|r| {
        r.revision >= goal
            && !noted.contains(r.id.as_str())
            && (r.state == RequirementState::Pending
                || (r.state == RequirementState::Done
                    && r.check.is_some()
                    && checks.get(&r.id) != Some(&true)))
    }))
}
