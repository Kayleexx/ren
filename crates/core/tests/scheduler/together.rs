use super::*;
use protocol::{CheckResult, DraftState, DraftView};
use serde_json::Value;

fn step(id: &str, name: &str, arguments: Value) -> Value {
    json!({ "response": { "finish_reason": "tool_calls",
        "tool_calls": [{ "id": id, "name": name, "arguments": arguments }] } })
}

fn helper(name: &str, change: Value, after: Option<&str>) -> Vec<Value> {
    let task = format!("task-{name}");
    let finished = reply(&format!("{name}-finished"));
    let read = step("r", "read_file", json!({ "path": "app.txt" }));
    let edit = change["tool"].as_str().unwrap_or("edit_file").to_owned();
    let mut arguments = change.clone();
    if let Some(fields) = arguments.as_object_mut() {
        fields.remove("tool");
    }
    let mut rules = vec![
        json!({ "role": "tool", "seen": task, "contains": "changed ", "reply": finished }),
        json!({ "role": "tool", "seen": task, "contains": "moved ", "reply": finished }),
        json!({ "role": "tool", "seen": task, "contains": "deleted ", "reply": finished }),
        json!({ "role": "tool", "seen": task, "contains": "read it again", "reply": read }),
        json!({ "role": "tool", "seen": task, "contains": "error:", "reply": finished }),
    ];
    if let Some(seen) = after {
        let mut again = arguments.clone();
        again["old"] = change["old"].clone();
        rules.push(json!({ "role": "tool", "seen": task, "contains": seen,
            "reply": step("e2", &edit, again) }));
    }
    rules.extend([
        json!({ "role": "tool", "seen": task, "contains": "one",
            "reply": step("e1", &edit, arguments) }),
        json!({ "role": "tool", "seen": task, "reply": finished }),
        json!({ "role": "user", "contains": task, "reply": read }),
    ]);
    rules
}

fn team(first: Vec<Value>, second: Vec<Value>) -> Value {
    let ask = |id: &str, agent: &str, task: &str| {
        json!({ "id": id, "name": "delegate",
            "arguments": { "agent": agent, "task": task } })
    };
    let mut rules = vec![
        json!({ "role": "tool", "contains": "-finished", "reply": reply("all finished") }),
        json!({ "role": "user", "contains": "split it", "reply":
            { "response": { "finish_reason": "tool_calls", "tool_calls":
                [ask("d1", "sora", "task-alpha"), ask("d2", "mika", "task-beta")] } } }),
    ];
    rules.extend(first);
    rules.extend(second);
    Value::Array(rules)
}

struct Team {
    fixture: Fixture,
    client: Client,
}

impl Team {
    async fn new(script: Value, check: Option<&str>) -> TestResult<Self> {
        let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
        std::fs::write(fixture.temp.path().join("work/app.txt"), "one\nmid\ntwo\n")?;
        let client = fixture.start().await?;
        client.agent("sora").await?;
        client.agent("mika").await?;
        client.permit("main", "delegate", Permission::Allow).await?;
        client
            .call(Request::SetTestCommand {
                workspace: client.workspace,
                command: check.map(str::to_owned),
            })
            .await?;
        Ok(Self { fixture, client })
    }

    fn at(&self, path: &str) -> std::path::PathBuf {
        self.fixture.temp.path().join("work").join(path)
    }

    async fn done(&self) -> TestResult<RunReport> {
        let run = self.client.submit("main", "split it").await?;
        self.client.finished(run).await
    }

    async fn draft(&self, run: RunId) -> TestResult<DraftView> {
        match self.client.call(Request::Draft { run }).await? {
            Response::Draft(view) => Ok(*view),
            other => Err(format!("{other:?}").into()),
        }
    }

    async fn landed(&self, report: &RunReport, agent: &str) -> TestResult<bool> {
        for child in &report.children {
            let found = self.client.inspect(child.id).await?;
            if found.run.agent.as_str() == agent {
                return Ok(found.steps.iter().any(|step| {
                    (step.label.starts_with("edit_file") || step.label.starts_with("remove_file"))
                        && step.status == "succeeded"
                }));
            }
        }
        Err("no such helper".into())
    }

    async fn applied(&self, run: RunId) -> TestResult {
        let keep_mine = false;
        self.client
            .call(Request::Apply {
                run,
                keep_mine,
                partial: false,
            })
            .await?;
        Ok(())
    }
}

#[tokio::test]
async fn two_helpers_change_different_lines_and_the_result_is_tested_together() -> TestResult {
    let alpha = json!({ "path": "app.txt", "old": "one", "new": "ONE" });
    let beta = json!({ "path": "app.txt", "old": "two", "new": "TWO" });
    let script = team(
        helper("alpha", alpha, None),
        helper("beta", beta, Some("ONE")),
    );
    let both = "grep -q ONE app.txt && grep -q TWO app.txt";
    let team = Team::new(script, Some(both)).await?;
    let report = team.done().await?;
    let run = report.run.id;
    assert_eq!(
        report.run.result.as_deref(),
        Some("all finished"),
        "{report:?}"
    );
    assert_eq!(report.run.draft, Some(DraftState::Open), "{report:?}");
    assert_eq!(report.run.changed, 1, "{report:?}");
    assert_eq!(
        std::fs::read_to_string(team.at("app.txt"))?,
        "one\nmid\ntwo\n"
    );
    if let Some(check) = report.run.check.as_deref()
        && (std::env::var_os("REN_SANDBOX_REQUIRED").is_some()
            || std::path::Path::new("/usr/bin/bwrap").exists())
    {
        assert_eq!(check.result, CheckResult::Passed, "{}", check.said);
    } else {
        assert!(
            !std::path::Path::new("/usr/bin/bwrap").exists(),
            "never checked"
        );
    }
    team.applied(run).await?;
    assert_eq!(
        std::fs::read_to_string(team.at("app.txt"))?,
        "ONE\nmid\nTWO\n"
    );
    Ok(())
}

#[tokio::test]
async fn a_clash_on_the_same_line_goes_back_to_the_helper_that_hit_it() -> TestResult {
    let alpha = json!({ "path": "app.txt", "old": "one", "new": "uno" });
    let beta = json!({ "path": "app.txt", "old": "one", "new": "eins" });
    let team = Team::new(
        team(helper("alpha", alpha, None), helper("beta", beta, None)),
        None,
    )
    .await?;
    let report = team.done().await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("all finished"),
        "{report:?}"
    );
    let draft = team.draft(report.run.id).await?;
    assert_eq!(draft.files.len(), 1, "{draft:?}");
    let first = team.landed(&report, "sora").await?;
    assert_ne!(first, team.landed(&report, "mika").await?, "{draft:?}");
    let (won, lost) = if first {
        ("+uno", "eins")
    } else {
        ("+eins", "uno")
    };
    let (diff, left) = draft.files[0]
        .diff
        .split_once("left out, by @")
        .ok_or("the lost change is not listed")?;
    assert!(diff.contains(won) && !diff.contains(lost), "{draft:?}");
    assert!(left.contains(lost), "{draft:?}");
    team.applied(report.run.id).await?;
    let now = std::fs::read_to_string(team.at("app.txt"))?;
    assert!(now.contains(&won[1..]) && !now.contains(lost), "{now}");
    Ok(())
}

#[tokio::test]
async fn moving_or_deleting_a_file_another_helper_edits_loses_nothing_silently() -> TestResult {
    let moved = json!({ "tool": "remove_file", "path": "app.txt", "to": "moved.txt" });
    let deleted = json!({ "tool": "remove_file", "path": "app.txt" });
    for alpha in [moved, deleted] {
        let beta = json!({ "path": "app.txt", "old": "two", "new": "TWO" });
        let script = team(
            helper("alpha", alpha.clone(), None),
            helper("beta", beta, None),
        );
        let team = Team::new(script, None).await?;
        let report = team.done().await?;
        assert_eq!(
            report.run.result.as_deref(),
            Some("all finished"),
            "{report:?}"
        );
        assert!(team.landed(&report, "sora").await?, "{report:?}");
        let edited = team.landed(&report, "mika").await?;
        team.applied(report.run.id).await?;
        assert!(!team.at("app.txt").exists());
        if alpha.get("to").is_some() {
            let now = std::fs::read_to_string(team.at("moved.txt"))?;
            assert_eq!(now.contains("TWO"), edited, "{now}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_helper_of_an_agent_that_may_not_edit_changes_nothing() -> TestResult {
    let alpha = json!({ "path": "app.txt", "old": "one", "new": "ONE" });
    let beta = json!({ "path": "app.txt", "old": "two", "new": "TWO" });
    let team = Team::new(
        team(helper("alpha", alpha, None), helper("beta", beta, None)),
        None,
    )
    .await?;
    team.client
        .permit("main", "edit_files", Permission::Deny)
        .await?;
    let report = team.done().await?;
    assert_eq!(report.run.draft, None, "{report:?}");
    assert_eq!(report.run.changed, 0, "{report:?}");
    Ok(())
}

fn alone(task: &str) -> Value {
    json!([
        { "role": "tool", "contains": "-finished", "reply": reply("all finished") },
        { "role": "user", "contains": "split it", "reply":
            calls("delegate", json!({ "agent": "sora", "task": task })) },
        { "role": "tool", "seen": task, "contains": "changed ",
            "reply": reply("alpha-finished") },
        { "role": "tool", "seen": task, "contains": "read it again",
            "reply": step("r2", "read_file", json!({ "path": "app.txt" })) },
        { "role": "tool", "seen": task, "contains": "mine", "reply":
            step("e2", "edit_file", json!({ "path": "app.txt", "old": "one", "new": "ONE" })) },
        { "role": "tool", "seen": task, "contains": "one", "delay_ms": 1500, "reply":
            step("e1", "edit_file", json!({ "path": "app.txt", "old": "one", "new": "ONE" })) },
        { "role": "user", "contains": task, "reply":
            step("r1", "read_file", json!({ "path": "app.txt" })) }
    ])
}

#[tokio::test]
async fn work_you_hand_over_yourself_is_tested_and_applied_like_your_own() -> TestResult {
    if !std::path::Path::new("/usr/bin/bwrap").exists() {
        return Ok(());
    }
    let team = Team::new(alone("task-alpha"), Some("grep -q ONE app.txt")).await?;
    team.client
        .permit("main", "edit_files", Permission::Allow)
        .await?;
    let Response::Accepted(run) = team
        .client
        .call(Request::Delegate {
            workspace: team.client.workspace,
            agent: AgentName::main(),
            helper: AgentName::try_from("sora".to_owned())?,
            text: TaskText::try_from("task-alpha".to_owned())?,
        })
        .await?
    else {
        return Err("not accepted".into());
    };
    let report = team.client.finished(run).await?;
    let check = report.run.check.as_deref().ok_or("never checked")?;
    assert_eq!(check.result, CheckResult::Passed, "{}", check.said);
    assert_eq!(report.run.draft, Some(DraftState::Applied), "{report:?}");
    assert_eq!(
        std::fs::read_to_string(team.at("app.txt"))?,
        "ONE\nmid\ntwo\n"
    );
    Ok(())
}

#[tokio::test]
async fn a_file_you_changed_under_a_helper_waits_for_you() -> TestResult {
    let team = Team::new(alone("task-alpha"), None).await?;
    team.client
        .permit("main", "edit_files", Permission::Allow)
        .await?;
    let run = team.client.submit("main", "split it").await?;
    let mine = "one\nmid\ntwo\nmine\n";
    loop {
        let report = team.client.inspect(run).await?;
        if let Some(child) = report.children.first() {
            let steps = team.client.inspect(child.id).await?.steps;
            if steps.iter().any(|step| step.label.starts_with("read_file")) {
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    std::fs::write(team.at("app.txt"), mine)?;
    let report = team.client.finished(run).await?;
    assert_eq!(report.run.draft, Some(DraftState::Open), "{report:?}");
    assert_eq!(std::fs::read_to_string(team.at("app.txt"))?, mine);
    Ok(())
}

#[tokio::test]
async fn what_a_helper_left_half_done_is_never_ready_to_apply() -> TestResult {
    let alpha = json!({ "path": "app.txt", "old": "one", "new": "ONE" });
    let mut script = team(
        helper("alpha", alpha, None),
        vec![json!({ "role": "user", "contains": "task-beta",
            "reply": { "terminal_error": "broke" } })],
    );
    let rules = script.as_array_mut().ok_or("rules")?;
    let gone = json!({ "role": "tool", "contains": "did not finish",
        "reply": reply("all finished") });
    rules.insert(0, gone);
    let team = Team::new(script, None).await?;
    team.client
        .permit("main", "edit_files", Permission::Allow)
        .await?;
    let report = team.done().await?;
    assert_eq!(report.run.draft, Some(DraftState::Open), "{report:?}");
    let draft = team.draft(report.run.id).await?;
    let check = draft.check.ok_or("no warning")?;
    assert_eq!(check.result, CheckResult::NotChecked);
    assert!(check.said.contains("helper"), "{}", check.said);
    Ok(())
}

fn after_the_other(last: &str, arguments: Value) -> Vec<Value> {
    let read = step("r", "read_file", json!({ "path": "app.txt" }));
    let change = step("c", last, arguments);
    let done = reply("beta-finished");
    vec![
        json!({ "role": "tool", "seen": "task-beta", "contains": "changed ", "reply": done }),
        json!({ "role": "tool", "seen": "task-beta", "contains": "deleted ", "reply": done }),
        json!({ "role": "tool", "seen": "task-beta", "contains": "read it again", "reply": read }),
        json!({ "role": "tool", "seen": "task-beta", "contains": "first-way", "reply": change }),
        json!({ "role": "tool", "seen": "task-beta", "delay_ms": 300, "reply": read }),
        json!({ "role": "user", "contains": "task-beta", "reply": read }),
    ]
}

fn hand(id: &str, agent: &str, task: &str) -> Value {
    step(id, "delegate", json!({ "agent": agent, "task": task }))
}

fn in_turn(first: Vec<Value>, second: Vec<Value>) -> Value {
    let mut rules = first;
    rules.extend(second);
    rules.extend([
        json!({ "role": "tool", "contains": "beta-finished", "reply": reply("all finished") }),
        json!({ "role": "tool", "contains": "alpha-finished",
            "reply": hand("d2", "mika", "task-beta") }),
        json!({ "role": "user", "contains": "split it",
            "reply": hand("d1", "sora", "task-alpha") }),
    ]);
    Value::Array(rules)
}

#[tokio::test]
async fn one_helper_undoing_what_another_did_is_said_on_the_review() -> TestResult {
    let alpha = json!({ "path": "app.txt", "old": "one", "new": "first-way" });
    let replaced = json!({ "path": "app.txt", "old": "first-way", "new": "second-way" });
    let deleted = json!({ "path": "app.txt" });
    for (tool, arguments, said) in [
        ("edit_file", replaced, "@mika replaced what @sora wrote"),
        ("remove_file", deleted, "@mika deletes a file @sora changed"),
    ] {
        let script = in_turn(
            helper("alpha", alpha.clone(), None),
            after_the_other(tool, arguments),
        );
        let team = Team::new(script, None).await?;
        team.client
            .permit("main", "edit_files", Permission::Allow)
            .await?;
        let report = team.done().await?;
        assert_eq!(report.run.draft, Some(DraftState::Open), "{report:?}");
        let draft = team.draft(report.run.id).await?;
        let risk = draft.files[0].risk.clone().unwrap_or_default();
        assert!(risk.contains(said), "{draft:?}");
    }
    Ok(())
}

#[tokio::test]
async fn an_agent_that_may_not_run_or_download_cannot_get_it_done_by_a_helper() -> TestResult {
    if !std::path::Path::new("/usr/bin/bwrap").exists() {
        return Ok(());
    }
    let line = "echo x > made.txt";
    for (never, arguments) in [
        ("run_command", json!({ "command": line })),
        (
            "install_packages",
            json!({ "command": line, "packages": true }),
        ),
    ] {
        let script = json!([
            { "role": "tool", "contains": "-finished", "reply": reply("all finished") },
            { "role": "user", "contains": "split it", "reply":
                calls("delegate", json!({ "agent": "sora", "task": "task-alpha" })) },
            { "role": "tool", "seen": "task-alpha", "reply": reply("alpha-finished") },
            { "role": "user", "contains": "task-alpha", "reply":
                step("c", "run_command", arguments) }
        ]);
        let team = Team::new(script, None).await?;
        team.client.permit("main", never, Permission::Deny).await?;
        let report = team.done().await?;
        assert_eq!(report.run.draft, None, "{never}: {report:?}");
        assert_eq!(
            report.run.result.as_deref(),
            Some("all finished"),
            "{never}"
        );
    }
    Ok(())
}

fn costly(page: usize) -> serde_json::Value {
    json!({ "response": { "finish_reason": "tool_calls",
        "usage": { "input_tokens": 59_000, "output_tokens": 100 },
        "tool_calls": [{ "id": format!("p{page}"), "name": "read_file",
            "arguments": { "path": format!("f{page}.txt") } }] } })
}

const PAGES: usize = 32;

fn reading(first: &str, mut rules: Vec<serde_json::Value>) -> serde_json::Value {
    for page in (0..PAGES).rev() {
        rules.push(json!({ "role": "tool", "contains": format!("page {page}."),
            "reply": costly(page + 1) }));
    }
    rules.push(json!({ "role": "user", "contains": first, "reply": costly(0) }));
    rules.push(json!({ "role": "user", "contains": "split it", "reply":
        calls("delegate", json!({ "agent": "sora", "task": "survey part" })) }));
    json!(rules)
}

async fn pages(script: serde_json::Value) -> TestResult<(Fixture, Client)> {
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    for page in 0..=PAGES {
        std::fs::write(
            fixture.temp.path().join(format!("work/f{page}.txt")),
            format!("page {page}."),
        )?;
    }
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.allow_delegation("main").await?;
    Ok((fixture, client))
}

#[tokio::test]
async fn helpers_leave_the_agent_that_asked_enough_to_answer() -> TestResult {
    let script = reading(
        "survey part",
        vec![
            json!({ "role": "tool", "contains": "partial survey", "reply": reply("answered") }),
            json!({ "role": "tool", "seen": "answer now with what you have",
                "reply": reply("partial survey") }),
        ],
    );
    let (_fixture, client) = pages(script).await?;
    let run = client.submit("main", "split it").await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("answered"), "{report:?}");
    assert_eq!(report.children[0].status, RunState::Completed, "{report:?}");
    assert!(report.run.cut, "{report:?}");
    Ok(())
}

#[tokio::test]
async fn an_agent_near_the_budget_is_told_to_answer_with_no_tools() -> TestResult {
    let script = reading(
        "read every page",
        vec![
            json!({ "role": "tool", "contains": "heliotrope", "reply": reply("went on") }),
            json!({ "role": "user", "contains": "continue", "seen": "answered from the reserve",
                "reply": calls("read_file", json!({ "path": "note.txt" })) }),
            json!({ "role": "tool", "seen": "answer now with what you have",
                "reply": reply("answered from the reserve") }),
        ],
    );
    let (_fixture, client) = pages(script).await?;
    let run = client.submit("main", "read every page").await?;
    let report = client.finished(run).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("answered from the reserve"),
        "{report:?}"
    );
    assert_eq!(report.run.ending(), Some(Ending::NotChecked), "{report:?}");

    let next = client.submit("main", "continue").await?;
    let report = client.finished(next).await?;
    assert_eq!(report.run.result.as_deref(), Some("went on"), "{report:?}");
    assert_eq!(
        report.run.ending(),
        Some(Ending::NothingChanged),
        "{report:?}"
    );
    Ok(())
}

fn late(mut rule: Value) -> Value {
    rule["delay_ms"] = json!(1500);
    rule
}

fn beta_after_alpha(steps: Vec<Value>) -> Vec<Value> {
    let read = step("r", "read_file", json!({ "path": "app.txt" }));
    let done = reply("beta-finished");
    let mut rules =
        vec![json!({ "role": "tool", "seen": "task-beta", "contains": "changed ", "reply": done })];
    rules.extend(steps);
    rules.extend([
        json!({ "role": "tool", "seen": "task-beta", "reply": done }),
        late(json!({ "role": "user", "contains": "task-beta", "reply": read })),
    ]);
    rules
}

#[tokio::test]
async fn a_helper_does_not_see_what_its_sibling_is_doing_and_both_changes_land() -> TestResult {
    let alpha = json!({ "path": "app.txt", "old": "one", "new": "uno" });
    let edit = |new: &str| {
        step(
            "e",
            "edit_file",
            json!({ "path": "app.txt", "old": "two", "new": new }),
        )
    };
    let beta = beta_after_alpha(vec![
        json!({ "role": "tool", "seen": "task-beta", "contains": "uno", "reply": edit("leaked") }),
        json!({ "role": "tool", "seen": "task-beta", "contains": "one", "reply": edit("dos") }),
    ]);
    let team = Team::new(team(helper("alpha", alpha, None), beta), None).await?;
    let report = team.done().await?;
    team.applied(report.run.id).await?;
    assert_eq!(
        std::fs::read_to_string(team.at("app.txt"))?,
        "uno\nmid\ndos\n"
    );
    Ok(())
}

fn redoes(name: &str, mine: &str, theirs: &str) -> Vec<Value> {
    let task = format!("task-{name}");
    let done = reply(&format!("{name}-finished"));
    let read = step("r", "read_file", json!({ "path": "app.txt" }));
    let edit = |id: &str, old: &str| {
        step(
            id,
            "edit_file",
            json!({ "path": "app.txt", "old": old, "new": mine }),
        )
    };
    vec![
        json!({ "role": "tool", "seen": task, "contains": "changed ", "reply": done }),
        json!({ "role": "tool", "seen": task, "contains": "read it again", "reply": read }),
        json!({ "role": "tool", "seen": task, "contains": theirs, "reply": edit("e2", theirs) }),
        json!({ "role": "tool", "seen": task, "contains": "one", "reply": edit("e1", "one") }),
        json!({ "role": "tool", "seen": task, "reply": done }),
        json!({ "role": "user", "contains": task, "reply": read }),
    ]
}

#[tokio::test]
async fn a_clash_that_is_redone_is_no_longer_listed() -> TestResult {
    let script = team(
        redoes("alpha", "uno", "eins"),
        redoes("beta", "eins", "uno"),
    );
    let team = Team::new(script, None).await?;
    let report = team.done().await?;
    let draft = team.draft(report.run.id).await?;
    let diff = &draft.files[0].diff;
    assert!(!diff.contains("left out"), "{draft:?}");
    assert!(diff.contains("+uno") || diff.contains("+eins"), "{draft:?}");
    assert_eq!(draft.files[0].added, 1, "{draft:?}");
    Ok(())
}

#[tokio::test]
async fn a_command_that_clashes_with_a_helper_is_listed() -> TestResult {
    if !std::path::Path::new("/usr/bin/bwrap").exists() {
        return Ok(());
    }
    let alpha = json!({ "path": "app.txt", "old": "one", "new": "uno" });
    let command = json!({ "command": "sed -i s/one/eins/ app.txt" });
    let beta = vec![
        json!({ "role": "tool", "seen": "task-beta", "reply": reply("beta-finished") }),
        json!({ "role": "user", "contains": "task-beta",
            "reply": step("c", "run_command", command) }),
    ];
    let team = Team::new(team(helper("alpha", alpha, None), beta), None).await?;
    for agent in ["main", "sora", "mika"] {
        team.client
            .permit(agent, "run_command", Permission::Allow)
            .await?;
    }
    let report = team.done().await?;
    let draft = team.draft(report.run.id).await?;
    let (diff, left) = draft.files[0]
        .diff
        .split_once("left out, by @")
        .ok_or_else(|| format!("not listed: {draft:?}"))?;
    let (won, lost) = if diff.contains("+uno") {
        ("+uno", "+eins")
    } else {
        ("+eins", "+uno")
    };
    assert!(diff.contains(won) && left.contains(lost), "{draft:?}");
    Ok(())
}

#[tokio::test]
async fn a_helper_sees_what_its_own_helper_changed() -> TestResult {
    let read = step("r", "read_file", json!({ "path": "app.txt" }));
    let edit = |old: &str, new: &str| {
        step(
            "e",
            "edit_file",
            json!({ "path": "app.txt", "old": old, "new": new }),
        )
    };
    let alpha = |contains: &str, then: Value| json!({ "role": "tool", "seen": "task-alpha", "contains": contains, "reply": then });
    let rules = json!([
        json!({ "role": "tool", "contains": "alpha-finished", "reply": reply("all finished") }),
        alpha("changed ", reply("alpha-finished")),
        alpha("beta-finished", read.clone()),
        alpha("uno", edit("uno", "UNO")),
        json!({ "role": "user", "contains": "task-alpha",
            "reply": hand("d2", "mika", "task-beta") }),
        json!({ "role": "tool", "seen": "task-beta", "contains": "changed ",
            "reply": reply("beta-finished") }),
        json!({ "role": "tool", "seen": "task-beta", "contains": "one",
            "reply": edit("one", "uno") }),
        json!({ "role": "user", "contains": "task-beta", "reply": read }),
        json!({ "role": "user", "contains": "split it",
            "reply": hand("d1", "sora", "task-alpha") }),
    ]);
    let team = Team::new(rules, None).await?;
    team.client
        .permit("sora", "delegate", Permission::Allow)
        .await?;
    let report = team.done().await?;
    let draft = team.draft(report.run.id).await?;
    assert!(draft.files[0].diff.contains("+UNO"), "{report:?} {draft:?}");
    Ok(())
}

fn apart() -> Value {
    let change = |old: &str, new: &str| json!({ "path": "app.txt", "old": old, "new": new });
    let mut script = team(
        helper("alpha", change("one", "ONE"), None),
        helper("beta", change("two", "TWO"), Some("changed since")),
    );
    if let Some(rules) = script.as_array_mut() {
        rules.push(json!({ "reply": reply("all finished") }));
    }
    script
}

#[tokio::test]
async fn without_a_test_command_the_review_says_helpers_were_not_tested_together() -> TestResult {
    let project = Team::new(apart(), None).await?;
    let report = project.done().await?;
    let draft = project.draft(report.run.id).await?;
    let said = "the helpers' changes were not tested together";
    assert!(
        draft.receipt.items.iter().any(|item| item.text == said),
        "{draft:?}"
    );
    Ok(())
}
