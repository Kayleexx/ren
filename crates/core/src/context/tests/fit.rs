use crate::{
    context::{estimate, fit::*, tokens},
    model::{Message, Role, ToolCall},
    storage::Entry,
};
use protocol::RunId;
use uuid::Uuid;

pub(super) fn entry(run: u128, text: &str) -> Entry {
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
fn a_cut_inside_one_long_line_does_not_promise_that_a_line_range_shows_it() {
    let mut text = "x".repeat(20_000);
    shorten(&mut text, 1_000);
    assert!(text.contains("[truncated: ") && text.contains("inside line 1"));
    assert!(!text.contains("read_file with offset"), "{text}");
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

pub(super) fn reads(turns: usize) -> Vec<Entry> {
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
        let folds = evict(
            &mut history,
            run,
            room,
            &keep,
            &words("read every file"),
            &mut steps,
        );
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
fn evidence_cited_for_many_requirements_cannot_fill_the_context() {
    let run = RunId::new(Uuid::from_u128(1));
    let mut history = reads(60);
    let keep: Vec<String> = (0..60).map(|turn| format!("c{turn}")).collect();
    let folds = evict(
        &mut history,
        run,
        12_000,
        &keep,
        &words("read every file"),
        &mut Vec::new(),
    );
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
    assert!(stub(&call, "", &asked).starts_with("[result omitted"));
    let blind = words("remember what matters");
    let log = "INFO tick 1\n".repeat(80) + "ERROR disk 7 failed\n" + &"INFO tick 2\n".repeat(80);
    assert!(stub(&call, &log, &blind).contains("ERROR disk 7 failed"));
    let kept = stub(&call, &format!("{result}\n"), &blind);
    assert!(kept.contains("value: "), "{kept}");
    let prose = "First line says why.\nThen how it is done.\nAnd at last who did it.";
    assert!(stub(&call, prose, &blind).contains("First line says why."));
}

#[test]
fn any_number_of_helper_reports_fits_and_what_the_user_said_stays() {
    let mut history = vec![entry(1, "coordinate the work")];
    history.push(entry(
        1,
        "Added while you were working: keep the constraint ORCHID",
    ));
    let mut steps = Vec::new();
    for n in 0..600 {
        let mut asked = Message::new(Role::Assistant, "");
        asked.tool_calls = vec![ToolCall {
            id: format!("d{n}"),
            name: "delegate".to_owned(),
            arguments: serde_json::json!({ "agent": "sora", "task": format!("part {n}") }),
            origin: None,
            extra: None,
        }];
        let mut assigned = Message::new(Role::Tool, "assigned to @sora");
        assigned.tool_call_id = Some(format!("d{n}"));
        let report = format!(
            "Report from @sora (cite it as d{n}):\n{}",
            "a finding ".repeat(30)
        );
        for message in [asked, assigned, Message::new(Role::User, report)] {
            let mut next = entry(1, "");
            next.seq = history.len() as i64;
            next.message = message;
            history.push(next);
        }
        let run = history[0].run;
        evict(
            &mut history,
            run,
            6_000,
            &[],
            &words("coordinate"),
            &mut steps,
        );
        let size: usize = history.iter().map(|e| tokens(&e.message)).sum();
        assert!(size <= 6_000, "{size} after {n}");
    }
    assert!(history.iter().any(|e| e.message.content.contains("ORCHID")));
    assert!(
        steps.iter().any(|s| s.contains("part 7\"")),
        "what was assigned stays known"
    );
    assert!(
        steps
            .iter()
            .any(|s| s.starts_with("Report from @sora (cite it as d7): a finding"))
    );
}
