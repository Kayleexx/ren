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

fn reconstructible(name: &str) -> bool {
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

fn words(text: &str) -> std::collections::BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.chars().count() >= 4)
        .map(str::to_lowercase)
        .collect()
}

const DIGEST_CHARS: usize = 240;
const REPORT_BYTES: usize = 1200;

fn excerpt(result: &str, asked: &std::collections::BTreeSet<String>) -> Vec<String> {
    let lines: Vec<(&str, std::collections::BTreeSet<String>)> =
        result.lines().map(|line| (line, words(line))).collect();
    let mut seen: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    for (_, found) in &lines {
        for word in found.intersection(asked) {
            *seen.entry(word).or_default() += 1;
        }
    }
    let mut scored: Vec<(usize, usize, &str)> = lines
        .iter()
        .enumerate()
        .map(|(index, (line, found))| {
            let score = found
                .intersection(asked)
                .map(|word| 1000 / seen.get(word.as_str()).copied().unwrap_or(1).max(1))
                .sum();
            (score, index, *line)
        })
        .filter(|(score, ..)| *score > 0)
        .collect();
    scored.sort_by_key(|&(score, index, _)| (std::cmp::Reverse(score), index));
    let best = scored.first().map_or(0, |&(score, ..)| score);
    scored.retain(|&(score, ..)| score * 4 >= best);
    scored.truncate(KEPT_LINES);
    scored.sort_by_key(|&(_, index, _)| index);
    scored
        .iter()
        .map(|(_, _, line)| line.chars().take(KEPT_LINE_CHARS).collect())
        .collect()
}

fn stub(call: &ToolCall, result: &str, asked: &std::collections::BTreeSet<String>) -> String {
    let kept = excerpt(result, asked);
    let summary = call.summary();
    if kept.is_empty() {
        return format!("[result omitted to save room; call `{summary}` again if you need it]");
    }
    format!(
        "{SHORTENED}; the lines that match the request:\n{}\ncall again only if you need more than this]",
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

const VIEWS: usize = 3;
const RETIRED_FROM: usize = 200;
const RETIRED_TOGETHER: usize = 4_000;

pub(super) fn retire(history: &mut Vec<Entry>, current: RunId, steps: &[String]) -> Vec<Fold> {
    let calls: std::collections::HashMap<String, (usize, ToolCall)> = history
        .iter()
        .enumerate()
        .filter(|(_, e)| e.run == current)
        .flat_map(|(i, e)| e.message.tool_calls.iter().map(move |c| (i, c)))
        .map(|(i, call)| (call.id.clone(), (i, call.clone())))
        .collect();
    let refetched = |at: usize, call: &ToolCall| {
        let summary = call.summary();
        steps.iter().any(|step| step.starts_with(&summary))
            || calls
                .values()
                .any(|(i, c)| *i < at && c.name == call.name && c.arguments == call.arguments)
    };
    let mut views = 0;
    let mut together = 0;
    let mut used = Vec::new();
    let mut gone = Vec::new();
    for (index, entry) in history.iter().enumerate().rev() {
        if entry.run != current {
            break;
        }
        if entry.message.role == Role::Assistant {
            views += 1;
        }
        if views < VIEWS || entry.shortened {
            continue;
        }
        let size = entry.tokens.unwrap_or_else(|| tokens(&entry.message));
        if recorded_elsewhere(&entry.message) {
            together += size;
            let answered = |e: &&Entry| e.message.role == Role::Tool;
            let end = index + 1 + history[index + 1..].iter().take_while(answered).count();
            gone.extend(index..end);
            continue;
        }
        let Some((at, call)) = entry
            .message
            .tool_call_id
            .as_ref()
            .and_then(|c| calls.get(c))
        else {
            continue;
        };
        if size >= RETIRED_FROM && reconstructible(&call.name) && !refetched(*at, call) {
            together += size;
            used.push((index, call));
        }
    }
    if together < RETIRED_TOGETHER {
        return Vec::new();
    }
    let asked = history
        .iter()
        .find(|e| e.run == current)
        .map(|e| words(&e.message.content))
        .unwrap_or_default();
    let mut folds: Vec<Fold> = used
        .into_iter()
        .map(|(index, call)| {
            let entry = &mut history[index];
            let text = stub(call, &entry.message.content, &asked);
            entry.message.content.clone_from(&text);
            entry.shortened = true;
            entry.tokens = None;
            Fold {
                seq: entry.seq,
                gone: false,
                shown: Some(text),
            }
        })
        .collect();
    folds.extend(gone.iter().map(|&index| Fold {
        seq: history[index].seq,
        gone: true,
        shown: None,
    }));
    let mut index = 0;
    history.retain(|_| {
        index += 1;
        !gone.contains(&(index - 1))
    });
    folds
}

fn recorded_elsewhere(message: &Message) -> bool {
    !message.tool_calls.is_empty()
        && message.content.trim().is_empty()
        && message
            .tool_calls
            .iter()
            .all(|call| call.name == Tool::Progress.name())
}

pub(super) fn evict(
    history: &mut Vec<Entry>,
    current: RunId,
    room: usize,
    keep: &[String],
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
    let asked = own
        .first()
        .map(|&i| words(&history[i].message.content))
        .unwrap_or_default();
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
            Some(call) => stub(call, &entry.message.content, &asked),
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
                    let said = entry.message.content.trim();
                    let shown = match named(entry) {
                        Some((call, _)) if reconstructible(&call.name) => {
                            Some(digest(call, entry, &asked))
                        }
                        None if !said.is_empty() => {
                            let said: String = said.chars().take(KEPT_LINE_CHARS).collect();
                            Some(format!("you said: {}", said.replace('\n', " ")))
                        }
                        _ => None,
                    };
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

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn entry(run: u128, text: &str) -> Entry {
        Entry {
            run: RunId::new(Uuid::from_u128(run)),
            seq: run as i64,
            message: Message::new(Role::User, text),
            invocation: None,
            tokens: None,
            shortened: false,
        }
    }

    #[test]
    fn a_cut_result_keeps_both_ends_and_says_what_is_missing() {
        let lines: Vec<String> = (1..=400).map(|n| format!("line {n}")).collect();
        let mut text = lines.join("\n");
        shorten(&mut text, 300);
        assert!(estimate(&text) <= 300);
        assert!(text.starts_with("line 1\n"), "{text}");
        assert!(text.ends_with("line 400"), "{text}");
        assert!(text.contains("[truncated: ") && text.contains("read_file with offset"));
        assert!(!text.contains("line 200\n"));
    }

    #[test]
    fn results_are_cut_only_when_they_do_not_fit_and_largest_first() {
        let run = RunId::new(Uuid::from_u128(1));
        let result = |len: usize| {
            let mut entry = entry(1, &"x".repeat(len));
            entry.message.role = Role::Tool;
            entry
        };
        let original = [result(100), result(6_000), result(9_000)];
        let mut history = original.to_vec();
        fit(&mut history, run, 6_000);
        assert_eq!(history[2].message.content.len(), 9_000);
        fit(&mut history, run, 2_000);
        let sizes: Vec<usize> = history.iter().map(|e| e.message.content.len()).collect();
        assert_eq!(sizes[0], 100);
        assert!(history[1].message.content.contains("[truncated: "));
        assert!(sizes[1].abs_diff(sizes[2]) <= 200, "{sizes:?}");
        assert!(history.iter().map(|e| tokens(&e.message)).sum::<usize>() <= 2_000 + 40);
    }

    fn reads(turns: usize) -> Vec<Entry> {
        let run = RunId::new(Uuid::from_u128(1));
        let mut history = vec![entry(1, "read every file")];
        for turn in 0..turns {
            let invocation = Some(protocol::InvocationId::new(Uuid::from_u128(
                100 + turn as u128,
            )));
            let id = format!("c{turn}");
            let mut asked = Message::new(Role::Assistant, "");
            asked.tool_calls = vec![ToolCall {
                id: id.clone(),
                name: "read_file".into(),
                arguments: serde_json::json!({ "path": format!("f{turn}.rs") }),
                origin: None,
                extra: None,
            }];
            let mut result = Message::new(Role::Tool, format!("{turn} {}", "word ".repeat(1200)));
            result.tool_call_id = Some(id);
            for message in [asked, result] {
                history.push(Entry {
                    run,
                    seq: history.len() as i64,
                    message,
                    invocation,
                    tokens: None,
                    shortened: false,
                });
            }
        }
        history
    }

    #[test]
    fn eviction_comes_in_batches_and_never_changes_what_was_already_decided() {
        let run = RunId::new(Uuid::from_u128(1));
        let room = 12_000;
        let keep = ["c0".to_owned()];
        let mut history = vec![entry(1, "read every file")];
        let mut steps = Vec::new();
        let mut batches = 0;
        for (turn, exchange) in reads(400)[1..].chunks(2).enumerate() {
            history.extend_from_slice(exchange);
            let before: Vec<(i64, String)> = history
                .iter()
                .filter(|e| e.shortened)
                .map(|e| (e.seq, e.message.content.clone()))
                .collect();
            let folds = evict(&mut history, run, room, &keep, &mut steps);
            batches += usize::from(!folds.is_empty());
            let total: usize = history.iter().map(|e| tokens(&e.message)).sum();
            assert!(total <= room, "{turn}: {total}");
            assert!(history.len() < 300, "{} messages kept", history.len());
            assert!(
                before.iter().all(|(seq, text)| history
                    .iter()
                    .find(|e| e.seq == *seq)
                    .is_none_or(|e| e.message.content == *text)),
                "a decision changed"
            );
            let last = history
                .last()
                .map(|e| (e.shortened, e.message.content.len()));
            assert!(last.is_some_and(|(cut, len)| !cut && len > 5000));
        }
        assert!((60..=140).contains(&batches), "{batches} batches");
        assert!(
            history
                .iter()
                .any(|e| e.message.tool_call_id.as_deref() == Some("c0")),
            "cited evidence stays while there is room"
        );
        assert!(
            steps.iter().any(|s| s.starts_with("read_file")),
            "{steps:?}"
        );
        let text = earlier_steps(&steps, 500);
        assert!(estimate(&text) < 700 && text.contains("Older ones are not listed"));
    }

    #[test]
    fn results_already_used_are_not_sent_again_but_one_fetched_twice_stays() {
        let run = RunId::new(Uuid::from_u128(1));
        let whole = |history: &[Entry]| {
            history
                .iter()
                .filter(|e| e.message.role == Role::Tool && !e.shortened)
                .count()
        };
        let mut history = reads(4);
        assert!(
            retire(&mut history, run, &[]).is_empty(),
            "too little to gain"
        );
        let mut history = reads(8);
        let folds = retire(&mut history, run, &[]);
        assert_eq!((folds.len(), whole(&history)), (5, 3));
        assert!(history[history.len() - 1].message.content.len() > 5000);
        let mut again = reads(8);
        let arguments = again[1].message.tool_calls[0].arguments.clone();
        again[5].message.tool_calls[0].arguments = arguments;
        retire(&mut again, run, &[]);
        assert_eq!(whole(&again), 4);
        assert!(!again[6].shortened);
        let mut recorded = reads(8);
        recorded[1].message.tool_calls[0].name = Tool::Progress.name().to_owned();
        retire(&mut recorded, run, &[]);
        assert_eq!(
            recorded.len(),
            15,
            "a settled requirement is in the status already"
        );
    }

    #[test]
    fn evidence_cited_for_many_requirements_cannot_fill_the_context() {
        let run = RunId::new(Uuid::from_u128(1));
        let mut history = reads(60);
        let keep: Vec<String> = (0..60).map(|turn| format!("c{turn}")).collect();
        let folds = evict(&mut history, run, 12_000, &keep, &mut Vec::new());
        let total: usize = history.iter().map(|e| tokens(&e.message)).sum();
        assert!(total <= 12_000 && !folds.is_empty(), "{total}");
    }

    #[test]
    fn an_evicted_result_keeps_the_lines_the_request_asks_about() {
        let call = ToolCall {
            id: "c1".to_owned(),
            name: "read_file".to_owned(),
            arguments: serde_json::json!({ "path": "req3.txt" }),
            origin: None,
            extra: None,
        };
        let filler: String = (0..90)
            .map(|n| format!("background line {n}: nothing required here\n"))
            .collect();
        let result = format!("requirement 3\n{filler}value: JUNIPER\n");
        let asked = words("Each file ends with a line 'value: WORD'. List every WORD.");
        let shortened = stub(&call, &result, &asked);
        assert!(shortened.contains("value: JUNIPER"), "{shortened}");
        assert!(shortened.len() < 700, "{shortened}");
        assert!(stub(&call, "nothing relevant", &asked).starts_with("[result omitted"));
    }
}
