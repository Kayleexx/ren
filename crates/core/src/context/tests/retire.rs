use super::fit::{entry, reads};
use crate::{
    context::{fit::words, retire::retire, tokens},
    model::Role,
    storage::Entry,
    tool::Tool,
};
use protocol::RunId;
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
        retire(
            &mut history,
            run,
            &words("read every file"),
            &mut Vec::new()
        )
        .is_empty(),
        "too little to gain"
    );
    let mut history = reads(8);
    let folds = retire(
        &mut history,
        run,
        &words("read every file"),
        &mut Vec::new(),
    );
    assert_eq!((folds.len(), whole(&history)), (5, 3));
    assert!(history[history.len() - 1].message.content.len() > 5000);
    let mut again = reads(8);
    let arguments = again[1].message.tool_calls[0].arguments.clone();
    again[5].message.tool_calls[0].arguments = arguments;
    retire(&mut again, run, &words("read every file"), &mut Vec::new());
    assert_eq!(whole(&again), 4);
    assert!(!again[6].shortened);
    let mut recorded = reads(8);
    recorded[1].message.tool_calls[0].name = Tool::Progress.name().to_owned();
    retire(
        &mut recorded,
        run,
        &words("read every file"),
        &mut Vec::new(),
    );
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
        retire(&mut history, run, &words("read every file"), &mut steps);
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
