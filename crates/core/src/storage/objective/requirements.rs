use super::*;
use crate::tool::listed;

mod depend;

const MAX_NOTED: usize = 80;
const UNPROVEN: &str = "; nothing can show it";
const ANEW: &str = "; anew";
const MIN_FOUND: usize = 3;
pub(super) const MAX_REQUIREMENTS: usize = 100;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Check {
    path: String,
    contains: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Progress {
    id: String,
    text: Option<String>,
    state: String,
    #[serde(default, deserialize_with = "listed")]
    evidence: Vec<String>,
    #[serde(default, deserialize_with = "listed")]
    after: Vec<String>,
    note: Option<String>,
    check: Option<Check>,
}

fn updates(arguments: &serde_json::Value) -> Result<Vec<Progress>, String> {
    let wrong = |error: serde_json::Error| format!("invalid arguments: {error}");
    let given = match arguments.get("updates") {
        None => {
            return Ok(vec![
                serde_json::from_value(arguments.clone()).map_err(wrong)?,
            ]);
        }
        Some(serde_json::Value::String(text)) => {
            let parsed: serde_json::Value = serde_json::from_str(text).map_err(wrong)?;
            parsed.get("updates").cloned().unwrap_or(parsed)
        }
        Some(list) => list.clone(),
    };
    let found: Vec<Progress> = serde_json::from_value(given).map_err(wrong)?;
    if found.is_empty() {
        return Err("give at least one update".to_owned());
    }
    Ok(found)
}

pub(in crate::storage) struct Stated {
    pub id: String,
    pub evidence: Vec<String>,
    pub check: Option<(String, String)>,
    pub noted: Vec<String>,
}

pub(in crate::storage) fn stated(arguments: &serde_json::Value) -> Vec<Stated> {
    updates(arguments)
        .unwrap_or_default()
        .into_iter()
        .map(|update| Stated {
            id: update.id.trim().to_owned(),
            check: update.check.map(|check| (check.path, check.contains)),
            evidence: update.evidence,
            noted: update.note.as_deref().map_or_else(Vec::new, sentences),
        })
        .collect()
}

fn sentences(note: &str) -> Vec<String> {
    note.split(['"', '\u{201c}', '\u{201d}'])
        .skip(1)
        .step_by(2)
        .filter(|part| needle(part).chars().count() >= MIN_QUOTE)
        .map(str::to_owned)
        .collect()
}

fn line_of<'a>(outcome: &'a str, id: &str) -> Option<&'a str> {
    outcome.lines().find(|line| {
        line.strip_prefix("recorded ")
            .and_then(|rest| rest.strip_prefix(id))
            .is_some_and(|rest| rest.starts_with(": "))
    })
}

const MIN_QUOTE: usize = 8;
const MIN_NAME: usize = 4;
const MAX_SHOWN_LINE: usize = 160;
const LISTED_IDS: usize = 30;
const LISTED_CALLS: u32 = 8;

fn recorded(outcome: &str) -> Option<u32> {
    let after = outcome.split_once("(revision ")?.1;
    after[..after.find(|c: char| !c.is_ascii_digit())?]
        .parse()
        .ok()
}

fn resolved(outcome: &str) -> Option<Vec<String>> {
    let list = outcome.split_once("; evidence ")?.1.trim_end_matches('"');
    Some(list.split_whitespace().map(str::to_owned).collect())
}

fn citable(tx: &Tx<'_>, root: RunId) -> Result<String, StorageError> {
    let mut statement = tx.prepare_cached(
        "WITH RECURSIVE tree (id) AS (SELECT ?1
             UNION ALL SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.id)
         SELECT o.call_id, o.tool, substr(o.arguments_json, 1, 60) FROM tree
         JOIN tasks t ON t.run_id = tree.id JOIN tool_operations o ON o.task_id = t.id
         WHERE o.status = 'succeeded' AND o.superseded = 0
           AND o.tool NOT IN ('progress', 'stop_helper')
         ORDER BY o.rowid DESC LIMIT ?2",
    )?;
    let calls = statement
        .query_map(params![root.to_string(), LISTED_CALLS], |row| {
            Ok(format!(
                "{} = {} {}",
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(if calls.is_empty() {
        "no call has succeeded yet".to_owned()
    } else {
        format!("recent calls you can cite by id: {}", calls.join("; "))
    })
}

const TRAILING: [(&str, &str); 3] = [(",}", "}"), (",)", ")"), (",]", "]")];

pub(crate) fn needle(quote: &str) -> String {
    let joined: String = quote
        .trim()
        .trim_matches(|c| "\"'`“”‘’".contains(c))
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    let mut flat = TRAILING
        .iter()
        .fold(joined, |text, (from, to)| text.replace(from, to));
    flat.truncate(flat.trim_end_matches(',').len());
    flat
}

pub(crate) fn unlabelled(evidence: &str) -> Option<&str> {
    let (label, rest) = evidence.split_once(": ")?;
    let path = !label.contains(char::is_whitespace) && label.contains(['.', '/']);
    path.then_some(rest)
}

fn unescaped(quote: &str) -> String {
    quote.replace("\\n", "\n").replace("\\t", "\t")
}

fn resolve(tx: &Tx<'_>, root: RunId, evidence: &str) -> Result<Option<String>, StorageError> {
    match found(tx, root, evidence)? {
        Some(call) if permitted(tx, root, &call)? => Ok(Some(call)),
        _ => Ok(None),
    }
}

fn found(tx: &Tx<'_>, root: RunId, evidence: &str) -> Result<Option<String>, StorageError> {
    if cited(tx, root, evidence)? {
        return Ok(Some(evidence.to_owned()));
    }
    for token in evidence.split(|c: char| c.is_whitespace() || ",:;()[]".contains(c)) {
        if token.len() > 2 && cited(tx, root, token)? {
            return Ok(Some(token.to_owned()));
        }
    }
    if let Some((tool, arguments)) = evidence.trim().split_once(' ')
        && let Ok(arguments) = serde_json::from_str::<serde_json::Value>(arguments)
    {
        let call: Option<String> = tx
            .query_row(
                "WITH RECURSIVE tree (id) AS (SELECT ?1
                     UNION ALL SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.id)
                 SELECT o.call_id FROM tree JOIN tasks t ON t.run_id = tree.id
                 JOIN tool_operations o ON o.task_id = t.id
                 WHERE o.tool = ?2 AND o.arguments_json = ?3 AND o.status = 'succeeded'
                   AND o.superseded = 0 ORDER BY o.rowid DESC LIMIT 1",
                params![root.to_string(), tool, arguments.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(call) = call.filter(|call| !call.is_empty()) {
            return Ok(Some(call));
        }
    }
    if let Some(call) = quoted_in(tx, root, &needle(evidence))? {
        return Ok(Some(call));
    }
    if let Some(rest) = unlabelled(evidence)
        && let Some(call) = quoted_in(tx, root, &needle(rest))?
    {
        return Ok(Some(call));
    }
    let inner = evidence
        .split(['"', '\'', '`', '“', '”'])
        .skip(1)
        .step_by(2)
        .max_by_key(|part| part.len());
    match inner {
        Some(part) => quoted_in(tx, root, &needle(part)),
        None => Ok(None),
    }
}

fn quoted_in(tx: &Tx<'_>, root: RunId, needle: &str) -> Result<Option<String>, StorageError> {
    if needle.chars().count() < MIN_QUOTE {
        return Ok(None);
    }
    let flat = |column: &str| {
        let spaceless = format!(
            "replace(replace(replace(replace(lower({column}), ' ', ''), char(13), ''), char(10), ''), char(9), '')"
        );
        TRAILING.iter().fold(spaceless, |text, (from, to)| {
            format!("replace({text}, '{from}', '{to}')")
        })
    };
    let call: Option<String> = tx
        .query_row(
            &format!(
                "WITH RECURSIVE tree (id) AS (SELECT ?1
                     UNION ALL SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.id)
                 SELECT o.call_id FROM tree JOIN tasks t ON t.run_id = tree.id
                 JOIN tool_operations o ON o.task_id = t.id
                 LEFT JOIN runs c ON c.parent_operation = o.id
                 WHERE o.status = 'succeeded' AND o.superseded = 0
                   AND o.tool NOT IN ('progress', 'stop_helper')
                   AND (instr({}, ?2) > 0
                        OR (c.status = 'completed' AND c.outdated = 0 AND instr({}, ?2) > 0))
                 ORDER BY o.rowid DESC LIMIT 1",
                flat("json_extract(o.outcome_json, '$')"),
                flat("c.result")
            ),
            params![root.to_string(), needle],
            |row| row.get(0),
        )
        .optional()?;
    match call {
        Some(call) if cited(tx, root, &call)? => Ok(Some(call)),
        _ => Ok(None),
    }
}

fn working(tx: &Tx<'_>, root: RunId, call: &str) -> Result<bool, StorageError> {
    Ok(tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM runs c JOIN tool_operations o ON o.id = c.parent_operation
             WHERE c.parent_run = ?1 AND o.call_id = ?2 AND o.superseded = 0
               AND c.status IN ('queued', 'running', 'waiting'))",
        params![root.to_string(), call.trim()],
        |row| row.get(0),
    )?)
}

fn cited(tx: &Tx<'_>, root: RunId, call: &str) -> Result<bool, StorageError> {
    Ok(tx.query_row(
        "WITH RECURSIVE tree (id) AS (SELECT ?1
             UNION ALL SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.id)
         SELECT EXISTS (
             SELECT 1 FROM tree JOIN tasks t ON t.run_id = tree.id
             JOIN tool_operations o ON o.task_id = t.id
             WHERE o.call_id = ?2 AND o.status = 'succeeded' AND o.superseded = 0
               AND o.tool NOT IN ('progress', 'stop_helper')
               AND (o.tool != 'delegate' OR NOT EXISTS (
                   SELECT 1 FROM runs c WHERE c.parent_operation = o.id
                   AND (c.status != 'completed' OR c.outdated = 1))))",
        params![root.to_string(), call],
        |row| row.get(0),
    )?)
}

fn implied(
    tx: &Tx<'_>,
    root: RunId,
    text: &str,
    note: &str,
) -> Result<Option<String>, StorageError> {
    let read = super::files_read(tx, root)?;
    let words = |text: &str| -> Vec<String> {
        text.split(|c: char| c.is_whitespace() || "`'\",;:()[]".contains(c))
            .map(|word| word.trim_end_matches('.').to_owned())
            .filter(|word| word.chars().count() >= MIN_FOUND)
            .collect()
    };
    let asked = words(text);
    let Some(call) = asked.iter().find_map(|word| read.get(word)) else {
        return Ok(None);
    };
    let found: Vec<String> = words(note)
        .into_iter()
        .filter(|word| !asked.contains(word))
        .collect();
    let result: String = tx.query_row(
        "SELECT coalesce(outcome_json, '') FROM tool_operations
         WHERE task_id = (SELECT id FROM tasks WHERE run_id = ?1) AND call_id = ?2
           AND status = 'succeeded' AND superseded = 0",
        params![root.to_string(), call],
        |row| row.get(0),
    )?;
    let result = words(&result.replace("\\n", " "));
    let shown = !found.is_empty() && found.iter().all(|word| result.contains(word));
    Ok((shown && permitted(tx, root, call)?).then(|| call.clone()))
}

fn names(text: &str) -> Vec<&str> {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == ':'))
        .map(|word| word.trim_matches(':'))
        .filter(|word| {
            word.len() >= MIN_NAME
                && (word.contains('_')
                    || word.contains("::")
                    || word.chars().skip(1).any(char::is_uppercase))
        })
        .collect()
}

fn without_place(line: &str) -> &str {
    let numbered = |at: &str| {
        at.split_once(' ')
            .map_or(at, |(number, _)| number)
            .bytes()
            .all(|b| b.is_ascii_digit())
    };
    match line.split_once(": ") {
        Some((place, rest)) if place.rsplit_once(':').is_some_and(|(_, at)| numbered(at)) => rest,
        _ => line,
    }
}

fn whole_word(line: &str, word: &str) -> bool {
    let part = |c: char| c.is_alphanumeric() || c == '_';
    line.match_indices(word)
        .any(|(at, _)| !line[..at].ends_with(part) && !line[at + word.len()..].starts_with(part))
}

fn named_lines(
    tx: &Tx<'_>,
    root: RunId,
    text: &str,
) -> Result<Vec<(String, String)>, StorageError> {
    let names = names(text);
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let mut statement = tx.prepare_cached(
        "WITH RECURSIVE tree (id) AS (SELECT ?1
             UNION ALL SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.id)
         SELECT o.call_id, o.outcome_json FROM tree
         JOIN tasks t ON t.run_id = tree.id JOIN tool_operations o ON o.task_id = t.id
         WHERE o.status = 'succeeded' AND o.superseded = 0
           AND o.tool IN ('read_file', 'search_files')
         ORDER BY o.rowid DESC LIMIT ?2",
    )?;
    let results = statement
        .query_map(params![root.to_string(), LISTED_IDS as u32], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut found = Vec::new();
    for (call, outcome) in results {
        let Some(shown) = outcome.and_then(|o| serde_json::from_str::<String>(&o).ok()) else {
            continue;
        };
        for line in shown.lines().map(|line| without_place(line.trim())) {
            if line.len() <= MAX_SHOWN_LINE && names.iter().any(|name| whole_word(line, name)) {
                found.push((call.clone(), line.to_owned()));
            }
        }
    }
    Ok(found)
}

fn permitted(tx: &Tx<'_>, root: RunId, call: &str) -> Result<bool, StorageError> {
    if !crate::storage::history::any_denied(tx)? {
        return Ok(true);
    }
    Ok(tx.query_row(
        "WITH RECURSIVE tree (id) AS (SELECT ?1
             UNION ALL SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.id),
         behind (id) AS (
             SELECT o.id FROM tree CROSS JOIN tasks t ON t.run_id = tree.id
                 CROSS JOIN tool_operations o ON o.task_id = t.id AND o.call_id = ?2
                 WHERE o.status = 'succeeded' AND o.superseded = 0
             UNION SELECT o.id FROM behind b JOIN runs c ON c.parent_operation = b.id
                 JOIN tasks t ON t.run_id = c.id JOIN tool_operations o ON o.task_id = t.id
                 WHERE o.status = 'succeeded' AND o.superseded = 0)
         SELECT NOT EXISTS (
             SELECT 1 FROM behind b JOIN tool_operations o ON o.id = b.id
             JOIN tasks t ON t.id = o.task_id JOIN runs r ON r.id = t.run_id
             JOIN sessions s ON s.id = r.session_id
             JOIN grants g ON g.agent_id = s.agent_id AND g.tool = o.tool
             WHERE g.permission = 'deny')",
        params![root.to_string(), call],
        |row| row.get(0),
    )?)
}

pub(in crate::storage) fn requirements(
    tx: &Tx<'_>,
    root: RunId,
) -> Result<Vec<RequirementView>, StorageError> {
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
        removed: false,
        after: Vec::new(),
        waits: Vec::new(),
        assignee: None,
    };
    let mut streaks: BTreeMap<String, Vec<usize>> = BTreeMap::new();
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
            entry.state = state;
            let streak = streaks.entry(id.to_owned()).or_default();
            if recorded_as.contains(ANEW) {
                streak.clear();
            }
            if state == RequirementState::Done {
                streak.push(at);
            } else {
                streak.clear();
            }
            if state != RequirementState::Done {
                entry.evidence.clear();
            }
            entry.note = update.note.or(entry.note.take());
            if let Some(check) = update.check {
                entry.check = Some(format!("{} contains {:?}", check.path, check.contains));
            }
            if let Some(calls) = resolved(recorded_as) {
                entry.evidence = calls;
            } else if recorded_as.ends_with(UNPROVEN) {
                entry.evidence.clear();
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
    for id in order {
        let Some(mut view) = found.remove(&id) else {
            continue;
        };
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
                views.push(view);
                continue;
            }
            match checks.get(&view.id) {
                Some(true) => view.support = Some(Support::Checked),
                Some(false) => {
                    let check = view.check.as_deref().unwrap_or("what it said");
                    view.note = Some(format!(
                        "{}recorded as done, but Ren's check did not pass: it is not true that \
                         {check}; look again and record what is really there",
                        noted(view.note.take())
                    ));
                    view.state = RequirementState::Pending;
                    view.support = None;
                }
                None => {}
            }
        }
        views.push(view);
    }
    depend::settle(
        &mut views,
        &streaks,
        super::edits::goal_revision(&history),
        &said,
    );
    Ok(views)
}

fn prerequisites(given: &[String]) -> Vec<String> {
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

fn checks(tx: &Tx<'_>, root: RunId) -> Result<BTreeMap<String, bool>, StorageError> {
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
    let goal = super::edits::goal_revision(&super::edits::edits(tx, root)?);
    Ok(requirements(tx, root)?.iter().any(|r| {
        r.revision >= goal
            && (r.state == RequirementState::Pending
                || (r.state == RequirementState::Done
                    && r.check.is_some()
                    && r.support != Some(Support::Checked)))
    }))
}

fn check_update(
    tx: &Tx<'_>,
    root: RunId,
    batch: &mut depend::Batch,
    update: &Progress,
    asked: Option<u32>,
) -> Result<Result<String, String>, StorageError> {
    let Some(state) = RequirementState::parse(&update.state) else {
        return Ok(Err(
            "state must be pending, done, blocked or dropped".to_owned()
        ));
    };
    let id = update.id.trim();
    if id.is_empty()
        || id.len() > 40
        || id.contains(char::is_control)
        || update.text.as_ref().is_some_and(|t| t.len() > MAX_TEXT)
    {
        return Ok(Err(format!(
            "give a short id and at most {MAX_TEXT} characters of text"
        )));
    }
    if !batch.state.contains_key(id) {
        if update.text.as_deref().is_none_or(|t| t.trim().is_empty()) {
            let ids: Vec<&str> = batch
                .state
                .keys()
                .map(String::as_str)
                .take(LISTED_IDS)
                .collect();
            return Ok(Err(if ids.is_empty() {
                format!("`{id}` is new; describe it in `text`")
            } else {
                format!(
                    "there is no `{id}`; use one of the recorded ids ({}), or describe a new one \
                     in `text`",
                    ids.join(", ")
                )
            }));
        }
        if batch.state.len() >= MAX_REQUIREMENTS {
            return Ok(Err(format!("at most {MAX_REQUIREMENTS} requirements")));
        }
    }
    if super::edits::said(&super::edits::edits(tx, root)?)
        .get(id)
        .is_some_and(|user| user.removed)
    {
        return Ok(Err(format!("the user removed {id}; leave it out")));
    }
    let after = if update.after.is_empty() {
        batch.after.get(id).cloned().unwrap_or_default()
    } else {
        prerequisites(&update.after)
    };
    if let Err(refusal) = batch.admits(id, state, &after) {
        return Ok(Err(refusal));
    }
    let mut missing = Vec::new();
    let mut calls = Vec::new();
    let earlier = requirements(tx, root)?.into_iter().find(|r| r.id == id);
    let shown = batch.state.get(id) == Some(&RequirementState::Done)
        && earlier.as_ref().is_some_and(|r| {
            !r.evidence.is_empty()
                && update
                    .text
                    .as_deref()
                    .is_none_or(|text| needle(text) == needle(&r.text))
        });
    let text = update
        .text
        .as_deref()
        .or(earlier.as_ref().map(|r| r.text.as_str()))
        .unwrap_or_default();
    let waived = matches!(update.evidence.as_slice(), [only] if only.eq_ignore_ascii_case("none"));
    if state == RequirementState::Done && (waived || update.evidence.is_empty()) {
        let reason = update.note.as_deref().unwrap_or_default().trim();
        if waived && reason.is_empty() {
            return Ok(Err("say in `note` why nothing can show it".to_owned()));
        }
        if !waived && !shown {
            match implied(tx, root, text, reason)? {
                Some(call) => calls.push(call),
                None => {
                    return Ok(Err(format!(
                        "nothing shows it is done; put the id of the call or report that does, \
                         or a quote from it, in `evidence`, not in `text` ({}). If it is a \
                         judgement or writing that nothing can show, give \
                         `evidence: [\"none\"]` and the reason in `note`",
                        citable(tx, root)?
                    )));
                }
            }
        }
    }
    let mut cited = if waived { &[][..] } else { &update.evidence };
    if cited.len() > 1
        && let Some(call) = quoted_in(tx, root, &needle(&unescaped(&cited.join("\n"))))?
        && permitted(tx, root, &call)?
    {
        calls.push(call);
        cited = &[];
    }
    let lines = if state == RequirementState::Done {
        named_lines(tx, root, text)?
    } else {
        Vec::new()
    };
    for evidence in cited {
        let found = match resolve(tx, root, evidence)? {
            None if evidence.contains("\\n") => resolve(tx, root, &unescaped(evidence))?,
            found => found,
        };
        match found {
            Some(call) if !calls.contains(&call) => calls.push(call),
            Some(_) => {}
            None if state != RequirementState::Done => {}
            None => {
                let short = evidence.trim();
                let found = short
                    .chars()
                    .any(|c| c.is_ascii_digit())
                    .then(|| lines.iter().find(|(_, line)| whole_word(line, short)))
                    .flatten();
                match found {
                    Some((call, _)) if permitted(tx, root, call)? => calls.push(call.clone()),
                    _ if shown => {}
                    _ => missing.push(evidence.as_str()),
                }
            }
        }
    }
    for call in &missing {
        if working(tx, root, call)? {
            return Ok(Err(format!(
                "the helper assigned in {call} has not reported yet; settle {id} once its report \
                 arrives"
            )));
        }
    }
    if !missing.is_empty() {
        let example = lines.first().map_or_else(String::new, |(_, line)| {
            format!("; this line would count: `{line}`")
        });
        return Ok(Err(format!(
            "not usable as evidence: {} (give the id of a successful tool call or helper report, \
             or quote at least {MIN_QUOTE} characters other than spaces, exactly as a result showed them; {}){example}",
            missing.join(", "),
            citable(tx, root)?
        )));
    }
    if let Some(check) = &update.check
        && (check.path.trim().is_empty() || check.contains.is_empty())
    {
        return Ok(Err(
            "a check needs a path and the text it must contain".to_owned()
        ));
    }
    if state == RequirementState::Done
        && update.check.is_none()
        && checks(tx, root)?.get(id) == Some(&false)
    {
        return Ok(Err(
            "Ren's last check of it failed; give a new `check` whose path and text match what \
             you found, or mark it blocked and say why"
                .to_owned(),
        ));
    }
    let revision = match asked {
        Some(seen) => seen,
        None => revision(tx, root)?,
    };
    let cited = if waived {
        UNPROVEN.to_owned()
    } else if calls.is_empty() {
        String::new()
    } else {
        format!("; evidence {}", calls.join(" "))
    };
    let anew = state == RequirementState::Done
        && batch
            .state
            .get(id)
            .is_some_and(|earlier| *earlier != RequirementState::Done);
    let anew = if anew { ANEW } else { "" };
    batch.state.insert(id.to_owned(), state);
    batch.after.insert(id.to_owned(), after);
    Ok(Ok(format!(
        "recorded {id}: {} (revision {revision}){anew}{cited}",
        state.as_str()
    )))
}

impl Database {
    pub fn progress_tool(
        &mut self,
        execution: &Execution,
        operation: OperationId,
        call: &str,
        arguments: &serde_json::Value,
    ) -> Result<(), StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            let root = execution.run;
            let mut lines = Vec::new();
            let mut done = Vec::new();
            let asked = tx
                .query_row(
                    "SELECT b.revision FROM tool_operations o JOIN context_blocks b
                         ON b.invocation_id = o.invocation_id AND b.kind = 'objective'
                     WHERE o.id = ?1",
                    [operation.to_string()],
                    |row| row.get(0),
                )
                .optional()?;
            match updates(arguments) {
                Err(error) => lines.push(format!("error: {error}")),
                Ok(updates) => {
                    let goal = super::edits::goal_revision(&super::edits::edits(tx, root)?);
                    let mut batch = depend::Batch::of(requirements(tx, root)?, goal);
                    batch.coming = updates
                        .iter()
                        .filter(|update| update.text.is_some())
                        .map(|update| update.id.trim().to_owned())
                        .collect();
                    for update in updates {
                        match check_update(tx, root, &mut batch, &update, asked)? {
                            Ok(line) => {
                                lines.push(line);
                                done.push((update.id.trim().to_owned(), update.check.is_some()));
                            }
                            Err(mut error) => {
                                let listed = citable(tx, root)?;
                                if lines.iter().any(|line| line.contains(&listed)) {
                                    error = error.replace(&listed, "as listed above");
                                }
                                let id = update.id.trim().replace(char::is_control, " ");
                                lines.push(format!("error: {id} not recorded: {error}"));
                            }
                        }
                    }
                }
            }
            for (id, _) in done.iter().filter(|(_, checked)| *checked) {
                tx.execute(
                    "UPDATE objectives SET checks = json_remove(checks, '$.\"' || ?2 || '\"')
                     WHERE run_id = ?1 AND checks IS NOT NULL",
                    params![root.to_string(), id],
                )?;
            }
            for line in &mut lines {
                *line = line.replace(char::is_control, " ");
            }
            let (succeeded, text) = (!done.is_empty(), lines.join("\n"));
            let session = execution.session.to_string();
            crate::storage::finish::answer_call(
                tx,
                root,
                &session,
                &operation.to_string(),
                call,
                succeeded,
                &text,
            )
        })
    }

    pub fn wanted_checks(
        &mut self,
        execution: &Execution,
    ) -> Result<Vec<(String, String, String)>, StorageError> {
        self.write(|tx| {
            if !super::coordinator(tx, execution.run)? {
                return Ok(Vec::new());
            }
            let mut statement = tx.prepare_cached(
                "SELECT o.arguments_json FROM tool_operations o JOIN tasks t ON t.id = o.task_id
                 WHERE t.run_id = ?1 AND o.tool = 'progress' AND o.status = 'succeeded'
                   AND o.superseded = 0 ORDER BY o.rowid",
            )?;
            let mut wanted = BTreeMap::new();
            for arguments in
                statement.query_map([execution.run.to_string()], |row| row.get::<_, String>(0))?
            {
                let Ok(arguments) = serde_json::from_str(&arguments?) else {
                    continue;
                };
                for update in updates(&arguments).unwrap_or_default() {
                    if let Some(check) = update.check {
                        wanted.insert(update.id.trim().to_owned(), (check.path, check.contains));
                    }
                }
            }
            let kept = requirements(tx, execution.run)?;
            Ok(wanted
                .into_iter()
                .filter(|(id, _)| kept.iter().any(|r| r.id == *id && r.check.is_some()))
                .map(|(id, (path, contains))| (id, path, contains))
                .collect())
        })
    }

    pub fn record_checks(
        &mut self,
        execution: &Execution,
        results: &[(String, bool)],
    ) -> Result<(), StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            let all: BTreeMap<&str, bool> =
                results.iter().map(|(id, ok)| (id.as_str(), *ok)).collect();
            let json = serde_json::to_string(&all)?;
            tx.execute(
                "UPDATE objectives SET checks = ?2 WHERE run_id = ?1",
                params![execution.run.to_string(), json],
            )?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::recorded;

    #[test]
    fn the_revision_is_read_back_from_what_was_recorded() {
        assert_eq!(recorded("recorded r1: done (revision 3)"), Some(3));
        assert_eq!(recorded("\"recorded r1: done (revision 12)\""), Some(12));
        assert_eq!(recorded("error: nope"), None);
        assert_eq!(
            recorded("recorded r1: done (revision 4); evidence c1 c2"),
            Some(4)
        );
        assert_eq!(
            super::resolved("\"recorded r1: done (revision 4); evidence c1 c2\""),
            Some(vec!["c1".to_owned(), "c2".to_owned()])
        );
        assert_eq!(
            super::needle("\"value: OSPREY\""),
            super::needle("value:OSPREY")
        );
        let batch = "recorded r1: done (revision 2); evidence c1\nerror: r2 not recorded: no\nrecorded r10: pending (revision 2)";
        assert_eq!(super::line_of(batch, "r2"), None);
        assert!(super::line_of(batch, "r1").is_some_and(|l| l.ends_with("c1")));
        for (evidence, rest) in [
            ("README.md: We deploy.", Some("We deploy.")),
            ("src/main.rs:2: const A: u8 = 1;", Some("const A: u8 = 1;")),
            ("port: 9443", None),
            ("We ship: v1.2", None),
        ] {
            assert_eq!(super::unlabelled(evidence), rest, "{evidence}");
        }
        assert_eq!(
            super::needle("req0.txt:92: Value:  OSPREY"),
            "req0.txt:92:value:osprey"
        );
    }
}
