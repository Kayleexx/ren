use super::{estimate, tokens};
use crate::{
    model::{Message, Role, ToolCall},
    storage::Entry,
    tool::{Tool, omit_middle},
};
use protocol::RunId;

const MIN_RESULT_BYTES: usize = 512;
const SHORTENED: &str = "[result shortened to save room";
const KEPT_LINES: usize = 3;
const KEPT_LINE_CHARS: usize = 160;

pub(super) fn reconstructible(name: &str) -> bool {
    matches!(
        Tool::named(name),
        Some(
            Tool::ListFiles
                | Tool::ReadFile
                | Tool::SearchFiles
                | Tool::Calculate
                | Tool::Sha256
                | Tool::RecallMemory
        )
    )
}

pub(super) fn words(text: &str) -> std::collections::BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.chars().count() >= 4)
        .map(str::to_lowercase)
        .collect()
}

const DIGEST_CHARS: usize = 240;
const REPORT_BYTES: usize = 1200;
const REPORTED: [&str; 2] = [" (cite it as ", " did not finish the work assigned in "];

fn excerpt(result: &str, asked: &std::collections::BTreeSet<String>) -> Vec<String> {
    let lines: Vec<(&str, std::collections::BTreeSet<String>)> =
        result.lines().map(|line| (line, words(line))).collect();
    let mut seen: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    for (_, found) in &lines {
        for word in found.intersection(asked) {
            *seen.entry(word).or_default() += 1;
        }
    }
    let common = (lines.len() / 4).max(KEPT_LINES);
    seen.retain(|_, count| *count <= common);
    let mut scored: Vec<(usize, usize, &str)> = lines
        .iter()
        .enumerate()
        .map(|(index, (line, found))| {
            let score = found
                .intersection(asked)
                .filter_map(|word| seen.get(word.as_str()))
                .map(|count| 1000 / count)
                .sum();
            (score, index, *line)
        })
        .filter(|(score, ..)| *score > 0)
        .collect();
    scored.sort_by_key(|&(score, index, _)| (std::cmp::Reverse(score), index));
    if scored.is_empty() {
        return standing_out(result);
    }
    let best = scored.first().map_or(0, |&(score, ..)| score);
    scored.retain(|&(score, ..)| score * 4 >= best);
    scored.truncate(KEPT_LINES);
    for line in standing_out(result) {
        let known = |kept: &(usize, usize, &str)| kept.2.starts_with(line.as_str());
        if scored.len() < KEPT_LINES
            && !scored.iter().any(known)
            && let Some(index) = lines.iter().position(|(l, _)| l.starts_with(line.as_str()))
        {
            scored.push((0, index, lines[index].0));
        }
    }
    scored.sort_by_key(|&(_, index, _)| index);
    scored
        .iter()
        .map(|(_, _, line)| line.chars().take(KEPT_LINE_CHARS).collect())
        .collect()
}

fn standing_out(result: &str) -> Vec<String> {
    let shape = |line: &str| line.replace(|c: char| c.is_ascii_digit(), "#");
    let lines: Vec<&str> = result.lines().filter(|l| !l.trim().is_empty()).collect();
    let mut seen: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for line in &lines {
        *seen.entry(shape(line)).or_default() += 1;
    }
    let repetitive = seen.len() * 2 < lines.len();
    let kept: Vec<&&str> = lines
        .iter()
        .filter(|line| !repetitive || seen.get(&shape(line)) == Some(&1))
        .collect();
    let last = if repetitive { kept.last() } else { None };
    let first = kept.iter().take(KEPT_LINES - 1);
    let mut chosen: Vec<&str> = first.map(|line| **line).collect();
    if let Some(last) = last
        && !chosen.contains(last)
    {
        chosen.push(last);
    }
    chosen
        .iter()
        .map(|line| line.chars().take(KEPT_LINE_CHARS).collect())
        .collect()
}

pub(super) fn stub(
    call: &ToolCall,
    result: &str,
    asked: &std::collections::BTreeSet<String>,
) -> String {
    let kept = excerpt(result, asked);
    let summary = call.summary();
    if kept.is_empty() {
        return format!("[result omitted to save room; call `{summary}` again if you need it]");
    }
    format!(
        "{SHORTENED}; the lines most likely to matter:\n{}\ncall again only if you need more than this]",
        kept.join("\n")
    )
}

fn digest(call: &ToolCall, entry: &Entry, asked: &std::collections::BTreeSet<String>) -> String {
    let text = &entry.message.content;
    let kept = if !entry.shortened {
        excerpt(text, asked)
    } else if text.starts_with(SHORTENED) {
        let lines: Vec<String> = text.lines().skip(1).map(str::to_owned).collect();
        lines[..lines.len().saturating_sub(1)].to_vec()
    } else {
        Vec::new()
    };
    let mut line = call.summary();
    if !kept.is_empty() {
        line.push_str(" gave: ");
        line.push_str(&kept.join(" / "));
    }
    line.chars().take(DIGEST_CHARS).collect()
}

#[derive(Debug)]
pub struct Fold {
    pub seq: i64,
    pub gone: bool,
    pub shown: Option<String>,
}

pub(super) fn remembered(
    call: Option<&ToolCall>,
    entry: &Entry,
    asked: &std::collections::BTreeSet<String>,
) -> Option<String> {
    let said = entry.message.content.trim();
    match call {
        Some(call) if reconstructible(&call.name) => Some(digest(call, entry, asked)),
        Some(call) if call.name == Tool::Delegate.name() => {
            Some(call.summary().chars().take(DIGEST_CHARS).collect())
        }
        None if is_report(&entry.message) => {
            Some(said.replace('\n', " ").chars().take(DIGEST_CHARS).collect())
        }
        None if !said.is_empty() => {
            let said: String = said.chars().take(KEPT_LINE_CHARS).collect();
            Some(format!("you said: {}", said.replace('\n', " ")))
        }
        _ => None,
    }
}

fn is_report(message: &Message) -> bool {
    message.role == Role::User
        && message.content.starts_with(['R', '@'])
        && message
            .content
            .lines()
            .next()
            .is_some_and(|line| REPORTED.iter().any(|mark| line.contains(mark)))
}

pub(super) fn evict(
    history: &mut Vec<Entry>,
    current: RunId,
    room: usize,
    keep: &[String],
    asked: &std::collections::BTreeSet<String>,
    steps: &mut Vec<String>,
) -> Vec<Fold> {
    let own: Vec<usize> = (0..history.len())
        .filter(|&i| history[i].run == current)
        .collect();
    let mut size: Vec<usize> = own
        .iter()
        .enumerate()
        .map(|(p, &i)| match history[i].tokens {
            Some(stored) if p > 0 => stored,
            _ => tokens(&history[i].message),
        })
        .collect();
    let mut total: usize = size.iter().sum();
    let mut folds = Vec::new();
    if total <= room {
        return folds;
    }
    let calls: std::collections::HashMap<String, ToolCall> = own
        .iter()
        .flat_map(|&i| history[i].message.tool_calls.iter())
        .map(|call| (call.id.clone(), call.clone()))
        .collect();
    let newest = own
        .iter()
        .rposition(|&i| history[i].message.role == Role::Assistant)
        .unwrap_or(0);
    let named = |entry: &Entry| {
        let id = entry.message.tool_call_id.as_ref()?;
        Some((calls.get(id)?, keep.contains(id)))
    };
    let mut candidates: Vec<(bool, std::cmp::Reverse<usize>, usize)> = (1..newest)
        .filter(|&p| !history[own[p]].shortened)
        .filter_map(|p| {
            let entry = &history[own[p]];
            let report = entry.message.role == Role::User && size[p] > REPORT_BYTES / 2;
            let (result, cited) =
                named(entry).map_or((false, true), |(c, k)| (reconstructible(&c.name), k));
            (result || report).then_some((cited, std::cmp::Reverse(size[p] / 256), p))
        })
        .collect();
    candidates.sort_unstable();
    for (_, _, p) in candidates {
        if total <= room / 2 {
            break;
        }
        let entry = &mut history[own[p]];
        let text = match entry
            .message
            .tool_call_id
            .as_ref()
            .and_then(|id| calls.get(id))
        {
            Some(call) => stub(call, &entry.message.content, asked),
            None => {
                let mut text = std::mem::take(&mut entry.message.content);
                text.truncate(text.floor_char_boundary(REPORT_BYTES));
                text.push_str(
                    "\n[shortened to save room; hand over the same task again to get the whole \
                     report back without redoing it]",
                );
                text
            }
        };
        entry.message.content.clone_from(&text);
        entry.shortened = true;
        entry.tokens = None;
        let shrunk = tokens(&entry.message);
        total = (total + shrunk).saturating_sub(size[p]);
        size[p] = shrunk;
        folds.push(Fold {
            seq: entry.seq,
            gone: false,
            shown: Some(text),
        });
    }
    let mut dropped = vec![false; own.len()];
    for (cited_too, goal) in [(false, room / 2), (true, room)] {
        let mut p = 1;
        while total > goal && p < newest {
            let end = (p + 1..=newest)
                .find(|&q| history[own[q]].message.role != Role::Tool)
                .unwrap_or(newest);
            let cited = (p..end).any(|q| named(&history[own[q]]).is_some_and(|(_, k)| k));
            let droppable = history[own[p]].message.role == Role::Assistant;
            if droppable && !dropped[p] && (cited_too || !cited) {
                for q in p..end {
                    dropped[q] = true;
                    total = total.saturating_sub(size[q]);
                    let entry = &history[own[q]];
                    let shown = remembered(named(entry).map(|(call, _)| call), entry, asked);
                    steps.extend(shown.clone());
                    folds.push(Fold {
                        seq: entry.seq,
                        gone: true,
                        shown,
                    });
                }
            }
            p = end;
        }
    }
    if total > room {
        for p in 1..newest {
            let entry = &history[own[p]];
            if total <= room / 2 {
                break;
            }
            if dropped[p] || !is_report(&entry.message) {
                continue;
            }
            dropped[p] = true;
            total = total.saturating_sub(size[p]);
            let shown = remembered(None, entry, asked);
            steps.extend(shown.clone());
            folds.push(Fold {
                seq: entry.seq,
                gone: true,
                shown,
            });
        }
    }
    let removed: std::collections::HashSet<usize> = own
        .iter()
        .zip(&dropped)
        .filter(|(_, d)| **d)
        .map(|(&i, _)| i)
        .collect();
    let mut index = 0;
    history.retain(|_| {
        index += 1;
        !removed.contains(&(index - 1))
    });
    folds
}

pub(super) fn earlier_steps(steps: &[String], room: usize) -> String {
    let mut used = 0;
    let kept = steps
        .iter()
        .rev()
        .take_while(|line| {
            used += estimate(line) + 2;
            used <= room
        })
        .count();
    if kept == 0 {
        return String::new();
    }
    let mut text = String::from(
        "\n\n[Earlier steps of this task, shortened to save room. They are done; repeat one only \
         if you need more than is kept here.",
    );
    if kept < steps.len() {
        text.push_str(" Older ones are not listed.");
    }
    for line in &steps[steps.len() - kept..] {
        text.push_str("\n- ");
        text.push_str(line);
    }
    text.push(']');
    text
}

pub(super) fn fit(history: &mut [Entry], current: RunId, room: usize) {
    let own = history.iter().filter(|e| e.run == current);
    let total: usize = own.map(|e| tokens(&e.message)).sum();
    if total <= room {
        return;
    }
    let mut results: Vec<&mut Message> = history
        .iter_mut()
        .filter(|e| e.run == current && e.message.role == Role::Tool)
        .map(|e| &mut e.message)
        .collect();
    let used: usize = results.iter().map(|m| tokens(m)).sum();
    let mut left = room.saturating_sub(total - used);
    results.sort_by_cached_key(|m| estimate(&m.content));
    let count = results.len();
    for (index, result) in results.into_iter().enumerate() {
        let share = (left / (count - index)).max(MIN_RESULT_BYTES / 3);
        if estimate(&result.content) > share {
            shorten(&mut result.content, share);
        }
        left = left.saturating_sub(tokens(result));
    }
}

pub(super) fn shorten(text: &mut String, share: usize) {
    let mut cost = estimate(text);
    if cost <= share {
        return;
    }
    let whole = std::mem::take(text);
    let mut bytes = whole.len();
    while cost > share && bytes > 0 {
        bytes = (bytes * share / cost).min(bytes - 1);
        text.clone_from(&whole);
        omit_middle(text, bytes);
        cost = estimate(text);
    }
    if cost > share {
        text.truncate(text.floor_char_boundary(share));
    }
}
