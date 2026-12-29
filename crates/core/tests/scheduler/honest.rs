use super::*;
use protocol::{CheckResult, DraftState, DraftView};
use serde_json::Value;

const APP: &str = "one\ntwo\n";

fn step(id: &str, name: &str, arguments: Value) -> Value {
    json!({ "times": 1, "reply": { "response": { "finish_reason": "tool_calls",
        "tool_calls": [{ "id": id, "name": name, "arguments": arguments }] } } })
}

fn said(text: &str) -> Value {
    json!({ "times": 1, "reply": reply(text) })
}

fn late(text: &str, delay: u64) -> Value {
    let mut rule = said(text);
    rule["delay_ms"] = json!(delay);
    rule
}

fn read(id: &str) -> Value {
    step(id, "read_file", json!({ "path": "app.txt" }))
}

fn edit(id: &str, old: &str, new: &str) -> Value {
    step(
        id,
        "edit_file",
        json!({ "path": "app.txt", "old": old, "new": new }),
    )
}

fn noted(id: &str, item: Value) -> Value {
    step(id, "progress", json!({ "updates": [item] }))
}

fn goal(edits: bool) -> Budget {
    Budget {
        tokens: 1_000_000,
        calls: Some(30),
        active_secs: 600,
        deadline: None,
        helpers: 1,
        review: false,
        grows: false,
        edits,
    }
}

fn boxed() -> bool {
    std::path::Path::new("/usr/bin/bwrap").exists()
        || std::env::var_os("REN_SANDBOX_REQUIRED").is_some()
}

struct Project {
    fixture: Fixture,
    client: Client,
}

impl Project {
    async fn new(steps: Vec<Value>, check: Option<&str>) -> TestResult<Self> {
        let fixture = Fixture::new(Machine::with(4, 8 * GIB), Value::Array(steps))?;
        std::fs::write(fixture.temp.path().join("work/app.txt"), APP)?;
        let client = fixture.start().await?;
        let project = Self { fixture, client };
        project.check(check).await?;
        Ok(project)
    }

    async fn check(&self, command: Option<&str>) -> TestResult {
        self.client
            .call(Request::SetTestCommand {
                workspace: self.client.workspace,
                command: command.map(str::to_owned),
            })
            .await?;
        Ok(())
    }

    fn text(&self) -> TestResult<String> {
        Ok(std::fs::read_to_string(
            self.fixture.temp.path().join("work/app.txt"),
        )?)
    }

    async fn draft(&self, run: RunId) -> TestResult<DraftView> {
        match self.client.call(Request::Draft { run }).await? {
            Response::Draft(view) => Ok(*view),
            other => Err(format!("{other:?}").into()),
        }
    }

    async fn apply(&self, run: RunId, partial: bool) -> TestResult<Response> {
        let keep_mine = false;
        self.client
            .call(Request::Apply {
                run,
                keep_mine,
                partial,
            })
            .await
    }
}

fn passed(check: Option<&protocol::CheckView>) -> bool {
    check.is_some_and(|check| check.result == CheckResult::Passed)
}

#[tokio::test]
async fn a_pass_expires_when_a_later_task_changes_the_draft() -> TestResult {
    if !boxed() {
        return Ok(());
    }
    let on = |mut rule: Value, role: &str, matches: Value| {
        rule["times"] = json!(null);
        rule["role"] = json!(role);
        for (key, value) in matches.as_object().into_iter().flatten() {
            rule[key] = value.clone();
        }
        rule
    };
    let steps = vec![
        on(read("r2"), "user", json!({ "contains": "again" })),
        on(
            said("done again"),
            "tool",
            json!({ "seen": "again", "contains": "changed " }),
        ),
        on(edit("e2", "two", "TWO"), "tool", json!({ "seen": "again" })),
        on(said("done"), "tool", json!({ "contains": "changed " })),
        on(edit("e1", "one", "ONE"), "tool", json!({})),
        on(read("r1"), "user", json!({})),
    ];
    let project = Project::new(steps, Some("grep -q ONE app.txt")).await?;
    let first = project.client.submit("main", "shout").await?;
    let report = project.client.finished(first).await?;
    assert!(passed(report.run.check.as_deref()), "{report:?}");

    project.check(None).await?;
    let second = project.client.submit("main", "again").await?;
    project.client.finished(second).await?;

    let draft = project.draft(first).await?;
    assert!(draft.files[0].diff.contains("+TWO"), "{draft:?}");
    assert!(!passed(draft.check.as_deref()), "{draft:?}");
    let report = project.client.inspect(first).await?;
    assert!(!passed(report.run.check.as_deref()), "{report:?}");
    Ok(())
}

#[tokio::test]
async fn a_stopped_tasks_draft_is_partial_and_needs_a_second_yes() -> TestResult {
    let steps = vec![
        read("r1"),
        edit("e1", "one", "ONE"),
        late("never said", 60_000),
    ];
    let project = Project::new(steps, None).await?;
    let run = project.client.submit("main", "shout").await?;
    project
        .client
        .until(run, |r| {
            r.steps
                .iter()
                .any(|s| s.label.starts_with("edit_file") && s.status == "succeeded")
        })
        .await?;
    project.client.call(Request::Cancel { run }).await?;
    project.client.finished(run).await?;

    assert!(project.draft(run).await?.partial);
    let refused = project.apply(run, false).await;
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(project.text()?, APP);

    project.apply(run, true).await?;
    assert_eq!(project.text()?, APP.replace("one", "ONE"));
    assert_eq!(project.draft(run).await?.state, DraftState::Applied);
    Ok(())
}

#[tokio::test]
async fn writing_without_review_needs_a_test_command() -> TestResult {
    let project = Project::new(vec![said("done")], None).await?;
    let refused = project
        .client
        .start("main", "shout", Some(goal(true)))
        .await;
    let why = refused.err().map(|error| error.to_string());
    assert!(
        why.as_deref()
            .is_some_and(|why| why.contains("test command")),
        "{why:?}"
    );
    project
        .client
        .start("main", "shout", Some(goal(false)))
        .await?;
    Ok(())
}

fn item(state: &str) -> Value {
    json!({ "id": "r1", "text": "shout the first line", "state": state,
        "evidence": ["none"], "note": "did it" })
}

fn shouting(extra: Vec<Value>) -> Vec<Value> {
    let mut steps = vec![
        read("r1"),
        edit("e1", "one", "ONE"),
        noted("p1", item("done")),
    ];
    steps.extend(extra);
    steps.push(late("done", 1500));
    steps
}

#[tokio::test]
async fn a_goal_writes_itself_only_when_every_item_is_checked() -> TestResult {
    if !boxed() {
        return Ok(());
    }
    let test = "grep -q ONE app.txt";
    for tied in [false, true] {
        let project = Project::new(shouting(Vec::new()), Some(test)).await?;
        let run = project
            .client
            .start("main", "shout", Some(goal(true)))
            .await?;
        project
            .client
            .until(run, |r| {
                r.steps
                    .iter()
                    .any(|s| s.label.starts_with("progress") && s.status == "succeeded")
            })
            .await?;
        if tied {
            project
                .client
                .objective(
                    run,
                    ObjectiveAction::Tie {
                        id: "r1".to_owned(),
                    },
                )
                .await?;
        }
        let report = project.client.finished(run).await?;
        assert!(passed(report.run.check.as_deref()), "{report:?}");
        let (state, now) = match tied {
            true => (DraftState::Applied, APP.replace("one", "ONE")),
            false => (DraftState::Open, APP.to_owned()),
        };
        assert_eq!(report.run.draft, Some(state), "tied {tied}: {report:?}");
        assert_eq!(project.text()?, now, "tied {tied}");
    }
    Ok(())
}

#[tokio::test]
async fn a_goal_whose_test_command_was_removed_waits_for_you() -> TestResult {
    let project = Project::new(shouting(Vec::new()), Some("true")).await?;
    let run = project
        .client
        .start("main", "shout", Some(goal(true)))
        .await?;
    project.check(None).await?;
    let report = project.client.finished(run).await?;
    assert_eq!(report.run.draft, Some(DraftState::Open), "{report:?}");
    assert_eq!(project.text()?, APP);
    Ok(())
}

#[tokio::test]
async fn a_model_cannot_drop_reword_or_weaken_an_item() -> TestResult {
    let checked = json!({ "id": "r1", "text": "shout the first line", "state": "pending",
        "check": { "path": "app.txt", "contains": "ONE" } });
    let dropped = json!({ "id": "r1", "state": "dropped", "note": "not needed" });
    let reworded = json!({ "id": "r1", "text": "do nothing", "state": "pending" });
    let weaker = json!({ "id": "r1", "state": "pending",
        "check": { "path": "app.txt", "contains": "o" } });
    let steps = vec![
        noted("p1", checked),
        noted("p2", dropped),
        noted("p3", reworded),
        noted("p4", weaker),
        said("done"),
        said("still done"),
        said("still done"),
        said("still done"),
    ];
    let project = Project::new(steps, None).await?;
    let run = project
        .client
        .start("main", "shout", Some(goal(false)))
        .await?;
    let report = project
        .client
        .until(run, |r| {
            r.steps
                .iter()
                .filter(|s| s.label.starts_with("progress") && s.status != "intent")
                .count()
                == 4
        })
        .await?;
    let failed = report
        .steps
        .iter()
        .filter(|s| s.label.starts_with("progress") && s.status == "failed")
        .count();
    assert_eq!(failed, 3, "{report:?}");
    let report = project.client.inspect(run).await?;
    let view = report.objective.ok_or("not a goal")?;
    let [kept] = view.requirements.as_slice() else {
        return Err(format!("{view:?}").into());
    };
    assert_eq!(kept.text, "shout the first line");
    assert_eq!(kept.state, RequirementState::Pending);
    assert_eq!(kept.check.as_deref(), Some("app.txt contains \"ONE\""));
    Ok(())
}

#[tokio::test]
async fn every_named_test_command_must_pass() -> TestResult {
    if !boxed() {
        return Ok(());
    }
    let mut steps = vec![read("r1"), edit("e1", "one", "ONE")];
    steps.extend((0..5).map(|_| said("done")));
    let project = Project::new(steps, Some("grep -q ONE app.txt")).await?;
    project
        .check(Some("letters: grep -q THREE app.txt"))
        .await?;
    project.check(Some("lines: grep -q two app.txt")).await?;
    let run = project.client.submit("main", "shout").await?;
    let report = project.client.finished(run).await?;
    let check = report.run.check.ok_or("never checked")?;
    assert_eq!(check.result, CheckResult::Failing, "{}", check.said);
    for said in ["grep -q ONE app.txt", "`letters` failed", "`lines` passed"] {
        assert!(check.said.contains(said), "{said}: {}", check.said);
    }
    Ok(())
}

#[tokio::test]
async fn changing_the_test_commands_expires_an_open_drafts_pass() -> TestResult {
    if !boxed() {
        return Ok(());
    }
    let steps = vec![read("r1"), edit("e1", "one", "ONE"), said("done")];
    let project = Project::new(steps, Some("grep -q ONE app.txt")).await?;
    let run = project.client.submit("main", "shout").await?;
    project.client.finished(run).await?;
    assert!(passed(project.draft(run).await?.check.as_deref()));
    project.check(Some("letters: grep -q ONE app.txt")).await?;
    let view = project.draft(run).await?;
    assert!(!passed(view.check.as_deref()), "{:?}", view.check);
    Ok(())
}
