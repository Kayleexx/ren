use super::{
    StorageError, Tx,
    memory::{Note, evidence, invalid, normal, save},
};
use protocol::{Author, MemoryId, MemoryKind, MemoryStatus, Urgency};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

const PREDICATES: [(&str, &str); 7] = [
    (" relies on ", "depends_on"),
    (" depends on ", "depends_on"),
    (" verifies with ", "verifies_with"),
    (" is part of ", "part_of"),
    (" connects to ", "connects_to"),
    (" uses ", "uses"),
    (" runs on ", "uses"),
];
const MAX_CLAIMS: usize = 2;
pub(super) const SOURCE_ELIGIBLE: &str = "m.role = 'user' OR (m.role = 'tool' AND EXISTS (
    SELECT 1 FROM tasks t JOIN tool_operations o ON o.task_id = t.id
    WHERE t.run_id = m.run_id AND o.call_id = m.tool_call_id AND o.tool = 'read_file'
      AND o.status = 'succeeded' AND NOT o.superseded AND o.outcome_json = json_quote(m.content)))";

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub(crate) struct Suggestion {
    subject: String,
    predicate: String,
    object: String,
    quote: String,
}

#[derive(Clone, Debug)]
pub(crate) struct Source {
    pub(crate) sequence: i64,
    pub(crate) run: String,
    pub(crate) text: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct Usage {
    estimated_input: usize,
    reported_input: Option<u64>,
    reported_output: Option<u64>,
    cached_input: Option<u64>,
}

impl Usage {
    pub(crate) fn new(estimated_input: usize, usage: crate::model::Usage) -> Self {
        let reported = usage.input_tokens > 0 || usage.output_tokens > 0;
        Self {
            estimated_input,
            reported_input: reported.then_some(usage.input_tokens),
            reported_output: reported.then_some(usage.output_tokens),
            cached_input: usage.cached_input_tokens,
        }
    }

    pub(crate) fn reported(&self) -> u64 {
        self.reported_input.unwrap_or(0) + self.reported_output.unwrap_or(0)
    }

    pub(crate) fn with_connections(&self, proposed_connections: usize) -> protocol::LearningUsage {
        protocol::LearningUsage {
            estimated_input: self.estimated_input,
            reported_input: self.reported_input,
            reported_output: self.reported_output,
            cached_input: self.cached_input,
            proposed_connections,
        }
    }
}

fn entity(input: &str) -> bool {
    const DISALLOWED: &str = "a an the i we you he she it they them this that these those which our their some any currently not never no may might can could should would will must want planned plan plans consider considering proposed test testing if or and either formerly before when after until for then previously used instead except without always often";
    !input.is_empty()
        && input.len() <= 40
        && input.split_ascii_whitespace().count() <= 3
        && input.split_ascii_whitespace().all(|word| {
            !DISALLOWED
                .split_ascii_whitespace()
                .any(|blocked| word.eq_ignore_ascii_case(blocked))
                && word.bytes().any(|byte| byte.is_ascii_alphabetic())
                && word
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        })
}

fn relation(text: &str) -> Option<Suggestion> {
    let quote = text.trim();
    let affirmative = quote.strip_suffix('.').unwrap_or(quote);
    if !affirmative.is_ascii()
        || affirmative.len() > 100
        || affirmative.contains(['?', '!', ':', ';'])
    {
        return None;
    }
    let lower = affirmative.to_ascii_lowercase();
    PREDICATES.iter().find_map(|(verb, predicate)| {
        let at = lower.find(verb)?;
        let subject = affirmative[..at].trim();
        let object = affirmative[at + verb.len()..].trim();
        if !entity(subject) || !entity(object) || subject.eq_ignore_ascii_case(object) {
            return None;
        }
        Some(Suggestion {
            subject: subject.to_owned(),
            predicate: (*predicate).to_owned(),
            object: object.to_owned(),
            quote: quote.to_owned(),
        })
    })
}

pub(crate) fn valid_suggestion(proposed: &Suggestion) -> bool {
    if relation(&proposed.quote).as_ref() == Some(proposed) {
        return true;
    }
    let sentence = proposed.quote.strip_suffix('.').unwrap_or(&proposed.quote);
    if sentence.len() > 100
        || !entity(&proposed.subject)
        || !entity(&proposed.object)
        || proposed.subject.eq_ignore_ascii_case(&proposed.object)
    {
        return false;
    }
    let reversed = match proposed.predicate.as_str() {
        "uses" => [
            format!(
                "{} is the datastore used by {}",
                proposed.object, proposed.subject
            ),
            format!(
                "{} is the service used by {}",
                proposed.object, proposed.subject
            ),
        ],
        "depends_on" => [
            format!(
                "{} is the service that {} depends on",
                proposed.object, proposed.subject
            ),
            format!("{} is required by {}", proposed.object, proposed.subject),
        ],
        _ => return false,
    };
    reversed
        .iter()
        .any(|phrase| phrase.eq_ignore_ascii_case(sentence))
}

fn statements(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .flat_map(|line| line.split_inclusive(". "))
        .map(str::trim)
}

pub(crate) fn deterministic(sources: &[Source]) -> Vec<Suggestion> {
    sources
        .iter()
        .flat_map(|source| statements(&source.text))
        .filter_map(relation)
        .take(MAX_CLAIMS)
        .collect()
}

pub(crate) fn may_offer(sources: &[Source]) -> bool {
    sources.iter().any(|source| {
        let text = source.text.to_ascii_lowercase();
        PREDICATES.iter().any(|(verb, _)| text.contains(verb))
            || [" used by ", " required by ", " depends on"]
                .iter()
                .any(|verb| text.contains(verb))
    })
}

pub(super) fn publish(
    tx: &Tx<'_>,
    workspace: &str,
    agent: &str,
    session: protocol::SessionId,
    sources: &[Source],
    incoming: &[Suggestion],
) -> Result<usize, StorageError> {
    let mut saved = 0;
    for suggestion in incoming
        .iter()
        .filter(|value| valid_suggestion(value))
        .take(MAX_CLAIMS * 2)
    {
        if saved == MAX_CLAIMS {
            break;
        }
        let Some(source) = sources
            .iter()
            .find(|line| statements(&line.text).any(|statement| statement == suggestion.quote))
        else {
            continue;
        };
        let signature = format!(
            "{}|{}|{}",
            normal(&suggestion.subject),
            suggestion.predicate,
            normal(&suggestion.object)
        );
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM learned_connections WHERE owner = ?1 AND signature = ?2)",
            params![agent, signature],
            |row| row.get(0),
        )?;
        if exists {
            continue;
        }
        let id = MemoryId::new(tx.new_id()).to_string();
        let annotation = format!(
            "graph: {}-a={} | {} | {}-b={}",
            id, suggestion.subject, suggestion.predicate, id, suggestion.object
        );
        let proposal = Note {
            workspace: workspace.to_owned(),
            owner: Some(agent.to_owned()),
            kind: MemoryKind::Fact,
            urgency: Urgency::Knowledge,
            status: MemoryStatus::Proposed,
            content: suggestion.quote.clone(),
            topics: Vec::new(),
            author: Author::Learned,
            replaces: None,
        };
        save(tx, &id, None, &proposal, Some("connection proposal"), None)?;
        evidence(
            tx,
            &id,
            1,
            Some(&source.run),
            "recorded statement",
            Some(&suggestion.quote),
        )?;
        tx.execute(
            "INSERT INTO learned_connections VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                id,
                session.to_string(),
                source.sequence,
                agent,
                signature,
                annotation
            ],
        )?;
        saved += 1;
    }
    Ok(saved)
}

pub(super) fn approved(
    tx: &Tx<'_>,
    id: &str,
    proposal: &Note,
    revision: u32,
) -> Result<Option<String>, StorageError> {
    let record = tx
        .query_row(
            &format!("SELECT p.annotation, p.owner, m.content, (r.status = 'completed' AND NOT r.withheld
                AND NOT m.superseded AND ({SOURCE_ELIGIBLE}) AND a.workspace_id = ?2
                AND m.session_id IN (SELECT id FROM sessions WHERE agent_id = p.owner)), m.role
             FROM learned_connections p JOIN session_messages m
                 ON m.session_id = p.source_session AND m.seq = p.source_seq
             JOIN runs r ON r.id = m.run_id JOIN agents a ON a.id = p.owner WHERE p.memory_id = ?1"),
            params![id, proposal.workspace],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, bool>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )
        .optional()?;
    let Some((annotation, owner, text, eligible, role)) = record else {
        return Ok(None);
    };
    if revision != 1
        || !eligible
        || proposal.owner.as_deref() != Some(owner.as_str())
        || !statements(&text).any(|line| line == proposal.content)
        || (role == "tool"
            && super::policy::permission_of(tx, &owner, "read_file")? == protocol::Permission::Deny)
    {
        return Err(invalid(
            "the connection proposal or its source changed before review",
        ));
    }
    Ok(Some(format!("{}\n{}", proposal.content, annotation)))
}
