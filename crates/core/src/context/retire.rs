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

#[cfg(test)]
mod tests {
    use super::{
        super::fit::tests::{entry, reads},
        *,
    };
    use uuid::Uuid;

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
            retire(&mut history, run, &mut Vec::new()).is_empty(),
            "too little to gain"
        );
        let mut history = reads(8);
        let folds = retire(&mut history, run, &mut Vec::new());
        assert_eq!((folds.len(), whole(&history)), (5, 3));
        assert!(history[history.len() - 1].message.content.len() > 5000);
        let mut again = reads(8);
        let arguments = again[1].message.tool_calls[0].arguments.clone();
        again[5].message.tool_calls[0].arguments = arguments;
        retire(&mut again, run, &mut Vec::new());
        assert_eq!(whole(&again), 4);
        assert!(!again[6].shortened);
        let mut recorded = reads(8);
        recorded[1].message.tool_calls[0].name = Tool::Progress.name().to_owned();
        retire(&mut recorded, run, &mut Vec::new());
        assert_eq!(
            recorded.len(),
            15,
            "a settled requirement is in the status already"
        );
    }

    #[test]
    fn finished_steps_become_one_line_each_and_what_is_sent_stops_growing() {
        let run = RunId::new(Uuid::from_u128(1));
        let mut history = vec![entry(1, "read every file")];
        let mut steps = Vec::new();
        let mut largest = 0;
        for exchange in reads(300)[1..].chunks(2) {
            history.extend_from_slice(exchange);
            retire(&mut history, run, &mut steps);
            largest = largest.max(history.iter().map(|e| tokens(&e.message)).sum::<usize>());
        }
        assert!(largest < 20_000, "{largest}");
        let left = history
            .iter()
            .filter(|e| e.message.role == Role::Tool)
            .count();
        assert_eq!(
            steps.len() + left,
            300,
            "every result is sent or listed once"
        );
    }
}
