use super::*;
use serde::Serialize;

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Edit {
    pub revision: u32,
    #[serde(flatten)]
    pub change: Change,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum Change {
    Goal {
        was: String,
        #[serde(default)]
        kept: Vec<String>,
    },
    Add {
        id: String,
        text: String,
    },
    Reword {
        id: String,
        text: String,
        was: String,
    },
    Remove {
        id: String,
        was: String,
    },
    Tie {
        id: String,
    },
    Asked {
        id: String,
        text: String,
    },
}

impl Edit {
    pub(super) fn is_asked(&self) -> bool {
        matches!(self.change, Change::Asked { .. })
    }
}

pub(super) struct Said {
    pub revision: u32,
    pub text: Option<String>,
    pub removed: bool,
}

pub(super) fn edits(tx: &Tx<'_>, root: RunId) -> Result<Vec<Edit>, StorageError> {
    let json: String = tx
        .prepare_cached("SELECT history FROM objectives WHERE run_id = ?1")?
        .query_row([root.to_string()], |row| row.get(0))?;
    Ok(serde_json::from_str(&json)?)
}

pub(super) fn goal_revision(edits: &[Edit]) -> u32 {
    edits
        .iter()
        .filter(|edit| matches!(edit.change, Change::Goal { .. }))
        .map(|edit| edit.revision)
        .max()
        .unwrap_or(1)
}

pub(super) fn said(edits: &[Edit]) -> BTreeMap<&str, Said> {
    let mut said = BTreeMap::new();
    for edit in edits {
        let (id, text, removed) = match &edit.change {
            Change::Goal { .. } | Change::Tie { .. } => continue,
            Change::Add { id, text }
            | Change::Asked { id, text }
            | Change::Reword { id, text, .. } => (id, Some(text), false),
            Change::Remove { id, was } => (id, Some(was), true),
        };
        said.insert(
            id.as_str(),
            Said {
                revision: edit.revision,
                text: text.cloned(),
                removed,
            },
        );
    }
    said
}

pub(super) fn described(edit: &Edit) -> String {
    let short = |text: &str| text.chars().take(MAX_TEXT).collect::<String>();
    let what = match &edit.change {
        Change::Goal { was, kept } if kept.is_empty() => {
            format!("goal changed; it was \"{}\"", short(was))
        }
        Change::Goal { was, kept } => format!(
            "goal changed; it was \"{}\"; you kept {}",
            short(was),
            kept.join(", ")
        ),
        Change::Add { id, text } => format!("you added {id} \"{}\"", short(text)),
        Change::Reword { id, was, .. } => format!("you changed {id}; it was \"{}\"", short(was)),
        Change::Remove { id, was } => format!("you removed {id} \"{}\"", short(was)),
        Change::Tie { id } => format!("you tied {id} to your test"),
        Change::Asked { id, text } => format!("you asked for {id} \"{}\"", short(text)),
    };
    format!("revision {}: {what}", edit.revision)
}

pub(super) fn edit(tx: &Tx<'_>, root: RunId, action: &ObjectiveAction) -> Result<(), StorageError> {
    let refuse = |reason: &str| StorageError::rejected(ErrorKind::InvalidInput, reason.to_owned());
    let line = |text: &str| {
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() || text.len() > MAX_TEXT {
            return Err(refuse("a requirement needs a short line of text"));
        }
        Ok(text)
    };
    let current = requirements(tx, root)?;
    let held = |id: &str| {
        current
            .iter()
            .find(|r| r.id == id && !r.removed)
            .map(|r| r.text.clone())
            .ok_or_else(|| refuse("there is no requirement with that id"))
    };
    let change = match action {
        ObjectiveAction::Add { text } => {
            if current.len() >= requirements::MAX_REQUIREMENTS {
                return Err(refuse("this goal has too many requirements"));
            }
            let id = (1..)
                .map(|n| format!("u{n}"))
                .find(|id| current.iter().all(|r| &r.id != id))
                .unwrap_or_default();
            Change::Add {
                id,
                text: line(text)?,
            }
        }
        ObjectiveAction::Reword { id, text } => Change::Reword {
            was: held(id)?,
            id: id.clone(),
            text: line(text)?,
        },
        ObjectiveAction::Remove { id } => Change::Remove {
            was: held(id)?,
            id: id.clone(),
        },
        ObjectiveAction::Tie { id } => {
            held(id)?;
            if !crate::storage::check::tested(tx, root)? {
                return Err(StorageError::rejected(
                    ErrorKind::InvalidInput,
                    "set a test command first; then this part can be checked by it",
                ));
            }
            Change::Tie { id: id.clone() }
        }
        ObjectiveAction::Revise { goal, keep } => {
            let goal = goal.trim();
            if goal.is_empty() || goal.len() > protocol::MAX_TASK_BYTES {
                return Err(refuse("the goal is empty or too long"));
            }
            let since = goal_revision(&edits(tx, root)?);
            for id in keep {
                if !current
                    .iter()
                    .any(|r| &r.id == id && !r.removed && r.revision >= since)
                {
                    return Err(refuse("only a current requirement can be kept"));
                }
            }
            let was = tx.query_row(
                "SELECT goal FROM objectives WHERE run_id = ?1",
                [root.to_string()],
                |row| row.get(0),
            )?;
            tx.execute(
                "UPDATE objectives SET goal = ?2, revised_at = ?3 WHERE run_id = ?1",
                params![root.to_string(), goal, tx.now().0],
            )?;
            Change::Goal {
                was,
                kept: keep.clone(),
            }
        }
        _ => return Ok(()),
    };
    let changed = match &change {
        Change::Reword { id, .. } | Change::Remove { id, .. } => Some(id.clone()),
        _ => None,
    };
    let mut history = edits(tx, root)?;
    let tie = matches!(change, Change::Tie { .. });
    let revision = revision(tx, root)? + u32::from(!tie);
    history.push(Edit { revision, change });
    tx.execute(
        "UPDATE objectives SET revision = ?2, history = ?3,
             stop = CASE WHEN stop = 'stalled' THEN NULL ELSE stop END
         WHERE run_id = ?1",
        params![root.to_string(), revision, serde_json::to_string(&history)?],
    )?;
    if let Some(id) = &changed {
        tx.execute(
            "UPDATE objectives SET checks = json_remove(checks, '$.\"' || ?2 || '\"')
             WHERE run_id = ?1 AND checks IS NOT NULL",
            params![root.to_string(), id],
        )?;
    }
    if changed.is_some()
        || matches!(
            history.last().map(|edit| &edit.change),
            Some(Change::Goal { .. })
        )
    {
        helpers::stop_working_on(tx, root, &history)?;
    }
    super::forget_stall(tx, root)
}
