mod fit;
mod retire;

use super::*;
use crate::model::ToolCall;
use crate::storage::{Attached, Step};
use protocol::{AgentName, ModelSettings};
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

const ROOMY: Shape = Shape {
    reply: None,
    tight: 0,
    appends: true,
};

fn with(history: &[Entry]) -> Snapshot {
    Snapshot {
        history: history.to_vec(),
        ..Snapshot::default()
    }
}

fn config() -> RunConfig {
    RunConfig {
        model: ModelSettings::Mock { script: "x".into() },
        model_version: 1,
        root: "/".into(),
        agent: AgentName::main(),
        purpose: "test".into(),
        agent_config_version: 1,
    }
}

#[test]
fn carried_results_are_cut_but_the_original_request_is_not() -> Result<(), String> {
    let carried = |step: Option<&str>, content: String| Attached {
        reference: None,
        step: step.map(|arguments| Step {
            tool: "read_file".into(),
            arguments: arguments.into(),
        }),
        content,
    };
    let history = [entry(1, "continue")];
    let header = format!("original request: {}", "keep this ".repeat(200));
    let mut snapshot = with(&history);
    snapshot.files.push(carried(None, header.clone()));
    for n in 0..32 {
        let content = format!("start {n}\n{}\nend {n}", "x".repeat(4000));
        snapshot.files.push(carried(Some("{}"), content));
    }
    let (request, ..) = build(&config(), history[0].run, snapshot, Vec::new(), ROOMY)?;
    let sent = &request.messages[1].content;
    assert!(sent.contains(&header));
    assert!(
        sent.contains("start 31") && sent.contains("end 31"),
        "{sent}"
    );
    assert!(estimate(sent) < 12288);
    Ok(())
}

#[test]
fn drops_oldest_runs_but_never_the_current_one() -> Result<(), String> {
    // The mock budget is 12288 tokens, about 36 KB of text.
    let big = "x".repeat(15_000);
    let history = [
        entry(1, &big),
        entry(2, &big),
        entry(3, &big),
        entry(4, "now"),
    ];
    let run = history[3].run;
    let (request, _, blocks, _) = build(&config(), run, with(&history), Vec::new(), ROOMY)?;
    let kept: Vec<usize> = request.messages[1..]
        .iter()
        .map(|m| m.content.len())
        .collect();
    let asked = format!("{DATED}\n\nThe request:\nnow");
    assert_eq!(kept, [15_000, 15_000, asked.len()]);
    assert_eq!(request.messages[3].content, asked);
    let sent: Vec<&str> = blocks.iter().map(|b| b.kind).collect();
    assert_eq!(sent, ["instructions", "conversation", "request"]);
    let tight = Shape { tight: 2, ..ROOMY };
    let (request, ..) = build(&config(), run, with(&history), Vec::new(), tight)?;
    assert_eq!(request.messages.len(), 2);

    let huge = [entry(1, &"x".repeat(60_000))];
    let run = huge[0].run;
    assert!(build(&config(), run, with(&huge), Vec::new(), ROOMY).is_err());
    Ok(())
}

#[test]
fn rules_are_instructions_and_notes_are_background_that_gives_way() -> Result<(), String> {
    let note = |id: &str, text: String| crate::storage::Recalled {
        id: id.to_owned(),
        revision: 2,
        text,
        why: "",
        experience: false,
    };
    let recall = Recall {
        rules: vec![note("r", "[fact] Never push to main".to_owned())],
        notes: vec![
            note("a", "[fact] The database is SQLite".to_owned()),
            note("b", format!("[fact] {}", "x".repeat(10_000))),
        ],
    };
    let history = vec![entry(1, "which database")];
    let run = history[0].run;
    let snapshot = Snapshot {
        recall: recall.clone(),
        ..with(&history)
    };
    let (request, record, blocks, _) = build(&config(), run, snapshot, Vec::new(), ROOMY)?;
    assert!(
        request.messages[0]
            .content
            .ends_with("\n- Never push to main")
    );
    assert!(
        request.messages[1]
            .content
            .contains("The database is SQLite")
    );
    assert!(request.messages[1].content.ends_with("which database"));
    assert!(!request.messages[0].content.contains("SQLite"));
    // The oversized note did not fit its share and was left out.
    let supplied: Vec<&str> = blocks
        .iter()
        .filter(|b| b.kind == "rule" || b.kind == "note")
        .map(|b| b.source.as_str())
        .collect();
    assert_eq!(supplied.len(), 2, "{supplied:?}");
    // The stored record points at notes and rules without copying their words.
    for note in recall.rules.iter().chain(&recall.notes) {
        let said = note.text.split_once("] ").map_or(&*note.text, |(_, s)| s);
        let stored = serde_json::to_string(&record).map_err(|e| e.to_string())?;
        assert!(!stored.contains(said), "{stored}");
    }
    Ok(())
}

#[test]
fn a_late_decision_follows_the_work_without_rewriting_what_came_before() -> Result<(), String> {
    let mut history = vec![entry(1, "plan it"), entry(1, "working")];
    history[1].seq = 2;
    history[1].message.role = Role::Assistant;
    let run = history[0].run;
    let late = crate::storage::Recalled {
        id: "d".to_owned(),
        revision: 1,
        text: "[decision] Ship on Fridays".to_owned(),
        why: "",
        experience: false,
    };
    let snapshot = |changes| Snapshot {
        changes,
        ..with(&history)
    };
    let (before, ..) = build(&config(), run, snapshot(Vec::new()), Vec::new(), ROOMY)?;
    let added = snapshot(vec![(2, late.clone())]);
    let (after, ..) = build(&config(), run, added, Vec::new(), ROOMY)?;
    assert_eq!(after.messages[..3], before.messages[..]);
    assert!(after.messages[3].content.contains("Ship on Fridays"));
    let rebuilt = Shape {
        appends: false,
        ..ROOMY
    };
    let added = snapshot(vec![(2, late)]);
    let (after, ..) = build(&config(), run, added, Vec::new(), rebuilt)?;
    assert_eq!(after.messages.len(), 3);
    assert!(after.messages[1].content.contains("Ship on Fridays"));
    assert!(after.messages[1].content.ends_with("plan it"));
    Ok(())
}

#[test]
fn another_models_tool_traffic_is_not_replayed() {
    let turn = |run: u128, origin: &str, extra: bool| {
        let mut asked = entry(run, "");
        asked.message.role = Role::Assistant;
        asked.message.tool_calls = vec![ToolCall {
            id: "call_0".to_owned(),
            name: "read_file".to_owned(),
            arguments: serde_json::json!({}),
            origin: Some(origin.to_owned()),
            extra: extra.then(|| serde_json::json!({ "opaque": 1 })),
        }];
        let mut result = entry(run, "contents");
        result.message.role = Role::Tool;
        [asked, result]
    };
    let mut history = Vec::new();
    history.extend(turn(1, "other", false));
    history.extend(turn(2, "this", false));
    history.extend(turn(3, "this", true));
    // A run cut off before its tool answered.
    history.extend(turn(4, "this", false).into_iter().take(1));
    history.extend(turn(5, "other", true));
    let current = RunId::new(uuid::Uuid::from_u128(5));
    let runs: Vec<i64> = portable(history, current, "this")
        .iter()
        .map(|e| e.seq)
        .collect();
    assert_eq!(runs, [2, 2, 5, 5]);
}

#[test]
fn dense_text_is_not_mistaken_for_prose() {
    assert!(estimate(&"1234567890 ".repeat(100)) >= 1_000);
    assert!(estimate(&"12.5,900,7\n".repeat(100)) >= 950);
    assert!(estimate(&"9f86d081884c7d659a2feaa0c55ad015".repeat(10)) >= 320);
    assert!(estimate(&"the quick brown fox ".repeat(100)) <= 700);
}

#[test]
fn the_date_is_told_in_calendar_terms() {
    for (seconds, expected) in [
        (0, "Thu 1970-01-01"),
        (951_782_400, "Tue 2000-02-29"),
        (1_798_070_400, "Thu 2026-12-24"),
        (1_798_761_599, "Thu 2026-12-31"),
        (1_798_761_600, "Fri 2027-01-01"),
    ] {
        let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
        assert_eq!(super::today(at), expected);
    }
}

#[test]
fn an_agent_that_can_run_commands_is_not_told_it_cannot() {
    let told = |tools: &[Tool]| {
        let specs: Vec<_> = tools.iter().map(|tool| tool.spec()).collect();
        instructions(&config(), &specs)
    };
    let reads = told(&[Tool::ReadFile]);
    assert!(
        reads.contains("no changes or commands or network"),
        "{reads}"
    );
    let runs = told(&[Tool::ReadFile, Tool::RunCommand]);
    assert!(
        runs.contains("run_command") && !runs.contains("no changes or commands"),
        "{runs}"
    );
    assert!(!runs.contains("or run something"), "{runs}");
    let both = told(&[Tool::ReadFile, Tool::EditFile, Tool::RunCommand]);
    assert!(!both.contains("say first that you can't"), "{both}");
    assert!(both.contains("never say they are applied"), "{both}");
    assert!(!reads.contains("never say they are applied"), "{reads}");
}
