use super::{
    fit::{Fold, reconstructible, remembered, stub, words},
    tokens,
};
use crate::{
    model::{Message, Role, ToolCall},
    storage::Entry,
    tool::Tool,
};
use protocol::RunId;

const VIEWS: usize = 3;
const RETIRED_FROM: usize = 200;
const RETIRED_TOGETHER: usize = 4_000;

pub(super) fn retire(
    history: &mut Vec<Entry>,
    current: RunId,
    steps: &mut Vec<String>,
) -> Vec<Fold> {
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
    for index in finished(history, current) {
        if gone.contains(&index) {
            continue;
        }
        let entry = &history[index];
        let call = entry.message.tool_call_id.as_ref();
        let shown = remembered(
            call.and_then(|c| calls.get(c)).map(|(_, c)| c),
            entry,
            &asked,
        );
        steps.extend(shown.clone());
        folds.retain(|fold| fold.seq != entry.seq);
        folds.push(Fold {
            seq: entry.seq,
            gone: true,
            shown,
        });
        gone.push(index);
    }
    for &index in &gone {
        let seq = history[index].seq;
        if !folds.iter().any(|fold| fold.seq == seq) {
            folds.push(Fold {
                seq,
                gone: true,
                shown: None,
            });
        }
    }
    let mut index = 0;
    history.retain(|_| {
        index += 1;
        !gone.contains(&(index - 1))
    });
    folds
}

fn finished(history: &[Entry], current: RunId) -> Vec<usize> {
    let mut found = Vec::new();
    let mut size = 0;
    let mut end = history.len();
    let mut views = 0;
    for index in (0..history.len()).rev() {
        let entry = &history[index];
        if entry.run != current || entry.message.role == Role::Tool {
            continue;
        }
        let exchange = index..end;
        end = index;
        views += usize::from(entry.message.role == Role::Assistant);
        let answers = &history[index + 1..exchange.end];
        let tools = &entry.message.tool_calls;
        if views > VIEWS
            && !tools.is_empty()
            && tools
                .iter()
                .all(|call| reconstructible(&call.name) || call.name == Tool::Progress.name())
            && answers
                .iter()
                .all(|e| e.shortened || tokens(&e.message) < RETIRED_FROM)
        {
            size += history[exchange.clone()]
                .iter()
                .map(|e| tokens(&e.message))
                .sum::<usize>();
            found.extend(exchange);
        }
    }
    if size < RETIRED_TOGETHER {
        found.clear();
    }
    found.sort_unstable();
    found
}

fn recorded_elsewhere(message: &Message) -> bool {
    !message.tool_calls.is_empty()
        && message.content.trim().is_empty()
        && message
            .tool_calls
            .iter()
            .all(|call| call.name == Tool::Progress.name())
}
