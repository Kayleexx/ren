use super::{estimate, tokens};
use crate::{
    model::{Message, Role},
    storage::Entry,
    tool::{Tool, omit_middle},
};
use protocol::RunId;

const MIN_RESULT_BYTES: usize = 512;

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

fn stub(call: &crate::model::ToolCall) -> String {
    format!(
        "[result omitted to save room: `{}`. Call it again if you need it; it is checked \
         again when you do.]",
        call.summary()
    )
}

pub(super) fn evict(history: &mut Vec<Entry>, current: RunId, room: usize, keep: &[String]) {
    let calls: std::collections::HashMap<String, crate::model::ToolCall> = history
        .iter()
        .filter(|e| e.run == current)
        .flat_map(|e| e.message.tool_calls.iter())
        .map(|call| (call.id.clone(), call.clone()))
        .collect();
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
    let mut evicted = vec![false; own.len()];
    let mut dropped = vec![false; own.len()];
    let mut total = 0;
    for position in 0..own.len() {
        total += size[position];
        if total <= room {
            continue;
        }
        let latest = history[own[position]].invocation;
        let mut candidates: Vec<(usize, usize)> = (0..position)
            .filter(|&p| !evicted[p] && history[own[p]].message.role == Role::Tool)
            .filter(|&p| latest.is_none() || history[own[p]].invocation != latest)
            .filter_map(|p| {
                let id = history[own[p]].message.tool_call_id.as_ref()?;
                let call = calls.get(id)?;
                (reconstructible(&call.name) && !keep.contains(id)).then_some((p, size[p]))
            })
            .collect();
        candidates.sort_by_key(|&(p, size)| (std::cmp::Reverse(size / 256), p));
        for (p, _) in candidates {
            if total <= room / 2 {
                break;
            }
            let message = &mut history[own[p]].message;
            let Some(call) = message.tool_call_id.as_ref().and_then(|id| calls.get(id)) else {
                continue;
            };
            message.content = stub(call);
            let shrunk = tokens(message);
            total = total + shrunk - size[p];
            size[p] = shrunk;
            evicted[p] = true;
        }
        let mut p = 1;
        while total > room / 2 && p < position {
            let end = (p + 1..=position)
                .find(|&q| q == position || history[own[q]].message.role != Role::Tool)
                .unwrap_or(position);
            let exchange = p..end;
            let cited = exchange.clone().any(|q| {
                history[own[q]]
                    .message
                    .tool_call_id
                    .as_ref()
                    .is_some_and(|id| keep.contains(id))
            });
            let recent = latest.is_some() && history[own[p]].invocation == latest;
            if !dropped[p] && !cited && !recent {
                for q in exchange {
                    dropped[q] = true;
                    total -= size[q];
                }
            }
            p = end;
        }
    }
    let gone = dropped.iter().filter(|d| **d).count();
    if gone == 0 {
        return;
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
    if let Some(request) = history.iter_mut().find(|e| e.run == current) {
        request.message.content.push_str(&format!(
            "\n\n[{gone} earlier messages of this task are left out to save room. What they \
             found is kept by Ren; read files again if you need them.]"
        ));
    }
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
    use crate::model::ToolCall;
    use uuid::Uuid;

    fn entry(run: u128, text: &str) -> Entry {
        Entry {
            run: RunId::new(Uuid::from_u128(run)),
            seq: run as i64,
            message: Message::new(Role::User, text),
            invocation: None,
            tokens: None,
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
                });
            }
        }
        history
    }

    #[test]
    fn eviction_comes_in_batches_keeps_the_newest_and_the_cited_and_is_repeatable() {
        let run = RunId::new(Uuid::from_u128(1));
        let room = 12_000;
        let mut previous: Option<Vec<Entry>> = None;
        let mut batches = 0;
        for turns in 1..=30 {
            let mut history = reads(turns);
            evict(&mut history, run, room, &["c0".to_owned()]);
            let total: usize = history.iter().map(|e| tokens(&e.message)).sum();
            assert!(total <= room, "{turns} turns: {total}");
            assert!(!history[2].message.content.starts_with("[result omitted"));
            assert!(
                !history
                    .last()
                    .is_some_and(|e| e.message.content.starts_with('['))
            );
            let texts = |h: &[Entry]| h.iter().map(|e| e.message.clone()).collect::<Vec<_>>();
            let mut again = reads(turns);
            evict(&mut again, run, room, &["c0".to_owned()]);
            assert_eq!(texts(&again), texts(&history));
            if let Some(previous) = previous.replace(history.clone())
                && texts(&history[..previous.len()]) != texts(&previous)
            {
                batches += 1;
            }
        }
        assert!((1..=8).contains(&batches), "{batches} batches");
        let last = previous.unwrap_or_default();
        let stub = last
            .iter()
            .find(|e| e.message.content.starts_with("[result omitted"));
        assert!(stub.is_some_and(|e| e.message.content.contains("read_file")));
    }
}
