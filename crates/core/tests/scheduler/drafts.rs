use super::*;
use protocol::{CheckResult, DraftState, DraftView, FileChange, UndoView};

const APP: &str = "one\ntwo\nthree\nfour\nfive\n";

fn step(id: &str, name: &str, arguments: serde_json::Value) -> serde_json::Value {
    json!({ "response": { "finish_reason": "tool_calls",
        "tool_calls": [{ "id": id, "name": name, "arguments": arguments }] } })
}

fn changing(old: &str, new: &str) -> serde_json::Value {
    let change = json!({ "path": "app.txt", "old": old, "new": new });
    json!([
        { "role": "tool", "contains": "changed ", "reply": step("r2", "read_file", json!({ "path": "app.txt" })) },
        { "role": "tool", "seen": "changed app.txt", "reply": reply("done") },
        { "role": "tool", "reply": step("e1", "edit_file", change) },
        { "role": "user", "reply": step("r1", "read_file", json!({ "path": "app.txt" })) }
    ])
}

fn apply(run: RunId) -> Request {
    Request::Apply {
        run,
        keep_mine: false,
        partial: false,
    }
}

struct Project {
    fixture: Fixture,
    client: Client,
}

impl Project {
    async fn new(script: serde_json::Value) -> TestResult<Self> {
        let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
        std::fs::write(fixture.temp.path().join("work/app.txt"), APP)?;
        let client = fixture.start().await?;
        Ok(Self { fixture, client })
    }

    fn text(&self) -> TestResult<String> {
        Ok(std::fs::read_to_string(
            self.fixture.temp.path().join("work/app.txt"),
        )?)
    }

    fn write(&self, text: &str) -> TestResult {
        std::fs::write(self.fixture.temp.path().join("work/app.txt"), text)?;
        Ok(())
    }

    async fn done(&self) -> TestResult<RunReport> {
        let run = self.client.submit("main", "shout").await?;
        self.client.finished(run).await
    }

    async fn draft(&self, run: RunId) -> TestResult<DraftView> {
        match self.client.call(Request::Draft { run }).await? {
            Response::Draft(view) => Ok(*view),
            other => Err(format!("{other:?}").into()),
        }
    }

    async fn moved(&self, request: Request) -> TestResult<UndoView> {
        match self.client.call(request).await? {
            Response::Undone(view) => Ok(view),
            other => Err(format!("{other:?}").into()),
        }
    }
}

#[tokio::test]
async fn asking_keeps_changes_in_a_draft_until_they_are_applied() -> TestResult {
    let project = Project::new(changing("one", "ONE")).await?;
    let report = project.done().await?;
    let run = report.run.id;
    assert!(report.approvals.is_empty());
    assert_eq!(report.run.draft, Some(DraftState::Open), "{report:?}");
    assert_eq!(report.run.changed, 1);
    assert_eq!(project.text()?, APP, "nothing is written before apply");
    let seen = project.client.activity().await?.reviews;
    assert_eq!(seen.iter().map(|r| r.id).collect::<Vec<_>>(), [run]);
    let draft = project.draft(run).await?;
    assert_eq!(draft.files.len(), 1);
    assert_eq!(draft.files[0].change, FileChange::Modified);
    assert!(draft.files[0].diff.contains("-one\n+ONE\n"), "{draft:?}");

    let applied = project.moved(apply(run)).await?;
    assert_eq!(applied.undone, ["app.txt"], "{applied:?}");
    assert_eq!(project.text()?, APP.replace("one", "ONE"));
    assert_eq!(project.draft(run).await?.state, DraftState::Applied);
    assert!(project.client.activity().await?.reviews.is_empty());

    let undone = project.moved(Request::Undo { run }).await?;
    assert_eq!(undone.undone, ["app.txt"], "{undone:?}");
    assert_eq!(project.text()?, APP);
    assert_eq!(project.draft(run).await?.state, DraftState::Undone);
    Ok(())
}

#[tokio::test]
async fn without_asking_the_draft_applies_itself() -> TestResult {
    let project = Project::new(changing("one", "ONE")).await?;
    project
        .client
        .permit("main", "edit_files", Permission::Allow)
        .await?;
    let report = project.done().await?;
    assert_eq!(report.run.draft, Some(DraftState::Applied), "{report:?}");
    assert_eq!(project.text()?, APP.replace("one", "ONE"));
    Ok(())
}

#[tokio::test]
async fn your_own_edits_are_merged_and_the_same_line_is_never_overwritten() -> TestResult {
    let project = Project::new(changing("one", "ONE")).await?;
    let run = project.done().await?.run.id;
    project.write(&APP.replace("five", "FIVE"))?;
    let draft = project.draft(run).await?;
    assert!(draft.files[0].merged, "{draft:?}");
    project.moved(apply(run)).await?;
    assert_eq!(
        project.text()?,
        APP.replace("one", "ONE").replace("five", "FIVE")
    );

    let project = Project::new(changing("one", "ONE")).await?;
    let run = project.done().await?.run.id;
    let mine = APP.replace("one", "uno");
    project.write(&mine)?;
    let refused = project.moved(apply(run)).await?;
    assert!(refused.undone.is_empty(), "{refused:?}");
    assert!(refused.left[0].why.contains("line 1"), "{refused:?}");
    assert_eq!(project.text()?, mine);
    let keep = Request::Apply {
        run,
        keep_mine: true,
        partial: false,
    };
    let kept = project.moved(keep).await?;
    assert!(kept.undone.is_empty() && kept.left.len() == 1, "{kept:?}");
    assert_eq!(project.text()?, mine);
    assert_eq!(project.draft(run).await?.state, DraftState::Discarded);
    Ok(())
}

#[tokio::test]
async fn a_discarded_draft_never_reaches_the_files() -> TestResult {
    let project = Project::new(changing("one", "ONE")).await?;
    let run = project.done().await?.run.id;
    project.client.call(Request::Discard { run }).await?;
    let report = project.client.inspect(run).await?;
    assert_eq!(report.run.draft, Some(DraftState::Discarded));
    assert_eq!(report.run.changed, 0);
    assert!(project.moved(apply(run)).await.is_err());
    assert_eq!(project.text()?, APP);
    Ok(())
}

#[tokio::test]
async fn two_agents_editing_one_file_both_land_or_the_second_is_stopped() -> TestResult {
    let script = json!([
        { "role": "tool", "contains": "changed ", "reply": reply("done") },
        { "role": "tool", "seen": "be first", "reply": step("e1", "edit_file", json!({ "path": "app.txt", "old": "one", "new": "ONE" })) },
        { "role": "tool", "seen": "be second", "reply": step("e2", "edit_file", json!({ "path": "app.txt", "old": "five", "new": "FIVE" })) },
        { "role": "tool", "seen": "be third", "reply": step("e3", "edit_file", json!({ "path": "app.txt", "old": "one", "new": "uno" })) },
        { "role": "user", "reply": step("r1", "read_file", json!({ "path": "app.txt" })) }
    ]);
    let project = Project::new(script).await?;
    for name in ["sora", "kai"] {
        project.client.agent(name).await?;
    }
    let mut runs = Vec::new();
    for (agent, task) in [
        ("main", "be first"),
        ("sora", "be second"),
        ("kai", "be third"),
    ] {
        let run = project.client.submit(agent, task).await?;
        project.client.finished(run).await?;
        runs.push(run);
    }
    for run in &runs[..2] {
        let applied = project.moved(apply(*run)).await?;
        assert!(applied.left.is_empty(), "{applied:?}");
    }
    let third = project.moved(apply(runs[2])).await?;
    assert!(third.left[0].why.contains("both changed"), "{third:?}");
    assert_eq!(
        project.text()?,
        APP.replace("one", "ONE").replace("five", "FIVE")
    );
    Ok(())
}

#[tokio::test]
async fn a_draft_can_move_and_delete_files_and_undo_brings_them_back() -> TestResult {
    let steps = [
        step("l0", "list_files", json!({})),
        step(
            "m1",
            "remove_file",
            json!({ "path": "app.txt", "to": "src/new.txt" }),
        ),
        step("d1", "remove_file", json!({ "path": "old.txt" })),
        step("l1", "list_files", json!({})),
        reply("done"),
    ];
    let script: Vec<_> = steps
        .iter()
        .map(|reply| json!({ "times": 1, "reply": reply }))
        .collect();
    let project = Project::new(json!(script)).await?;
    let work = project.fixture.temp.path().join("work");
    std::fs::write(work.join("old.txt"), "gone\n")?;
    let report = project.done().await?;
    let run = report.run.id;
    assert_eq!(report.run.draft, Some(DraftState::Open), "{report:?}");
    assert_eq!(report.redone, 0, "its own moves are not news to it");
    assert!(work.join("app.txt").exists() && work.join("old.txt").exists());
    assert!(!work.join("src").exists());
    let draft = project.draft(run).await?;
    let files: Vec<_> = draft.files.iter().map(|f| (&*f.path, f.change)).collect();
    assert_eq!(
        files,
        [
            ("app.txt", FileChange::Deleted),
            ("old.txt", FileChange::Deleted),
            ("src/new.txt", FileChange::Added),
        ]
    );
    project.moved(apply(run)).await?;
    assert!(!work.join("app.txt").exists() && !work.join("old.txt").exists());
    assert_eq!(std::fs::read_to_string(work.join("src/new.txt"))?, APP);
    let undone = project.moved(Request::Undo { run }).await?;
    assert!(undone.left.is_empty(), "{undone:?}");
    assert_eq!(project.text()?, APP);
    assert_eq!(std::fs::read_to_string(work.join("old.txt"))?, "gone\n");
    assert!(!work.join("src/new.txt").exists());
    Ok(())
}

#[tokio::test]
async fn a_file_with_spaces_and_non_english_letters_survives_apply_and_undo() -> TestResult {
    const NAME: &str = "notes café 测试.txt";
    let seen = format!("changed {NAME}");
    let script = json!([
        { "role": "tool", "contains": "changed ", "reply": step("r2", "read_file", json!({ "path": NAME })) },
        { "role": "tool", "seen": seen, "reply": reply("done") },
        { "role": "tool", "reply": step("e1", "edit_file", json!({ "path": NAME, "old": "one", "new": "ONE" })) },
        { "role": "user", "reply": step("r1", "read_file", json!({ "path": NAME })) }
    ]);
    let project = Project::new(script).await?;
    let path = project.fixture.temp.path().join("work").join(NAME);
    std::fs::write(&path, APP)?;

    let report = project.done().await?;
    let run = report.run.id;
    assert_eq!(report.run.draft, Some(DraftState::Open), "{report:?}");
    assert_eq!(
        std::fs::read_to_string(&path)?,
        APP,
        "nothing is written before apply"
    );
    let draft = project.draft(run).await?;
    assert_eq!(draft.files.len(), 1, "{draft:?}");
    assert_eq!(&*draft.files[0].path, NAME, "{draft:?}");
    assert_eq!(draft.files[0].change, FileChange::Modified, "{draft:?}");

    let applied = project.moved(apply(run)).await?;
    assert_eq!(applied.undone, [NAME], "{applied:?}");
    assert_eq!(std::fs::read_to_string(&path)?, APP.replace("one", "ONE"));

    let undone = project.moved(Request::Undo { run }).await?;
    assert_eq!(undone.undone, [NAME], "{undone:?}");
    assert!(undone.left.is_empty(), "{undone:?}");
    assert_eq!(std::fs::read_to_string(&path)?, APP);
    assert_eq!(project.draft(run).await?.state, DraftState::Undone);
    Ok(())
}

#[tokio::test]
async fn a_move_never_lands_on_a_file_that_is_there() -> TestResult {
    let script = json!([
        { "role": "tool", "contains": "already exists", "reply": reply("refused") },
        { "role": "user", "reply": step("m1", "remove_file", json!({ "path": "app.txt", "to": "old.txt" })) }
    ]);
    let project = Project::new(script).await?;
    let work = project.fixture.temp.path().join("work");
    std::fs::write(work.join("old.txt"), "keep\n")?;
    let report = project.done().await?;
    assert_eq!(report.run.result.as_deref(), Some("refused"), "{report:?}");
    assert_eq!(report.run.draft, None);
    Ok(())
}

#[tokio::test]
async fn nothing_in_a_draft_can_point_outside_what_may_be_edited() -> TestResult {
    let calls: Vec<serde_json::Value> = [
        json!({ "path": "app.txt", "to": ".git/hooks/pre-commit" }),
        json!({ "path": "app.txt", "to": "../out.txt" }),
        json!({ "path": "app.txt", "to": ".env" }),
        json!({ "path": "app.txt", "to": "link/out.txt" }),
        json!({ "path": ".secret" }),
        json!({ "path": "link/kept.txt" }),
    ]
    .into_iter()
    .enumerate()
    .map(|(n, arguments)| json!({ "id": format!("h{n}"), "name": "remove_file", "arguments": arguments }))
    .collect();
    let script = json!([
        { "role": "tool", "reply": reply("done") },
        { "role": "user", "reply": { "response": { "finish_reason": "tool_calls", "tool_calls": calls } } }
    ]);
    let project = Project::new(script).await?;
    let work = project.fixture.temp.path().join("work");
    let outside = project.fixture.temp.path().join("elsewhere");
    std::fs::create_dir(&outside)?;
    std::fs::write(outside.join("kept.txt"), "kept\n")?;
    std::fs::write(work.join(".secret"), "x\n")?;
    std::os::unix::fs::symlink(&outside, work.join("link"))?;
    let report = project.done().await?;
    assert_eq!(report.run.draft, None, "{report:?}");
    assert_eq!(project.text()?, APP);
    assert_eq!(std::fs::read_dir(&outside)?.count(), 1);
    assert!(!work.join(".git").exists() && !work.join(".env").exists());
    Ok(())
}

fn in_turn(steps: &[serde_json::Value]) -> serde_json::Value {
    let once = |reply| json!({ "times": 1, "reply": reply });
    json!(steps.iter().map(once).collect::<Vec<_>>())
}

#[tokio::test]
async fn a_change_you_kept_is_never_counted_as_applied() -> TestResult {
    let script = in_turn(&[
        step("r1", "read_file", json!({ "path": "app.txt" })),
        step(
            "e1",
            "edit_file",
            json!({ "path": "app.txt", "old": "one", "new": "ONE" }),
        ),
        step(
            "c1",
            "create_file",
            json!({ "path": "b.txt", "content": "b\n" }),
        ),
        reply("done"),
    ]);
    let project = Project::new(script).await?;
    let run = project.done().await?.run.id;
    project.write(&APP.replace("one", "uno"))?;
    let keep = Request::Apply {
        run,
        keep_mine: true,
        partial: false,
    };
    project.moved(keep).await?;
    let shown = project.draft(run).await?;
    let noted: Vec<_> = shown
        .files
        .iter()
        .map(|file| (file.path.as_str(), file.conflict.is_some()))
        .collect();
    assert_eq!(noted, [("app.txt", true), ("b.txt", false)], "{shown:?}");
    let report = project.client.inspect(run).await?;
    assert_eq!(report.run.files, ["b.txt"], "{report:?}");
    assert_eq!(report.run.changed, 1);
    assert_eq!(report.run.left_out, ["app.txt"], "{report:?}");
    assert_eq!(report.edits.len(), 1, "{report:?}");
    project.moved(Request::Undo { run }).await?;
    let report = project.client.inspect(run).await?;
    assert_eq!((report.run.changed, report.run.undone), (0, 1));
    Ok(())
}

#[tokio::test]
async fn keeping_yours_never_leaves_half_of_a_move() -> TestResult {
    for theirs in ["app.txt", "new.txt"] {
        let script = in_turn(&[
            step("l1", "list_files", json!({})),
            step(
                "m1",
                "remove_file",
                json!({ "path": "app.txt", "to": "new.txt" }),
            ),
            reply("done"),
        ]);
        let project = Project::new(script).await?;
        let run = project.done().await?.run.id;
        let work = project.fixture.temp.path().join("work");
        std::fs::write(work.join(theirs), "mine\n")?;
        let keep = Request::Apply {
            run,
            keep_mine: true,
            partial: false,
        };
        let kept = project.moved(keep).await?;
        assert!(kept.undone.is_empty(), "{theirs}: {kept:?}");
        assert_eq!(std::fs::read_to_string(work.join(theirs))?, "mine\n");
        assert!(work.join("app.txt").exists(), "{theirs}: the file is lost");
    }
    Ok(())
}

#[tokio::test]
async fn a_file_you_changed_during_the_task_waits_for_you() -> TestResult {
    let change = json!({ "path": "app.txt", "old": "one", "new": "ONE" });
    let read = step("r1", "read_file", json!({ "path": "app.txt" }));
    let ask = step("a1", "delegate", json!({ "agent": "sora", "task": "look" }));
    let script = json!([
        { "role": "tool", "contains": "changed app.txt", "reply": reply("done") },
        { "role": "tool", "contains": "read it again without offset or limit", "reply": read.clone() },
        { "role": "tool", "seen": "read it again", "reply": step("e2", "edit_file", change.clone()) },
        { "role": "tool", "contains": "denied", "reply": step("e1", "edit_file", change) },
        { "role": "tool", "reply": ask },
        { "role": "user", "reply": read }
    ]);
    let project = Project::new(script).await?;
    project.client.agent("sora").await?;
    project
        .client
        .permit("main", "edit_files", Permission::Allow)
        .await?;
    let run = project.client.submit("main", "shout").await?;
    let deadline = Instant::now() + DEADLINE;
    let operation = loop {
        if let Some(question) = project.client.activity().await?.approvals.pop() {
            break question.operation;
        }
        assert!(Instant::now() < deadline, "never asked");
        sleep(Duration::from_millis(10)).await;
    };
    let mine = APP.replace("five", "FIVE");
    project.write(&mine)?;
    let decision = Decision::Deny;
    let request = Request::Decide {
        operation,
        decision,
    };
    project.client.call(request).await?;
    let report = project.client.finished(run).await?;
    assert_eq!(report.run.draft, Some(DraftState::Open), "{report:?}");
    assert_eq!(project.text()?, mine);
    Ok(())
}

#[tokio::test]
async fn a_tasks_own_waiting_changes_are_never_news_to_it() -> TestResult {
    let read = |id: &str, path: &str| step(id, "read_file", json!({ "path": path }));
    let moving = json!({ "path": "app.txt", "to": "new.txt" });
    let edit = json!({ "path": "new.txt", "old": "one", "new": "ONE" });
    let script = in_turn(&[
        step("l1", "list_files", json!({})),
        step("s1", "search_files", json!({ "query": "three" })),
        read("r1", "app.txt"),
        step("m1", "remove_file", moving),
        reply("moved"),
        step("l2", "list_files", json!({})),
        read("r2", "new.txt"),
        step("e1", "edit_file", edit),
        step("s2", "search_files", json!({ "query": "three" })),
        reply("done"),
    ]);
    let project = Project::new(script).await?;
    for task in ["rename it", "now shout in it"] {
        let run = project.client.submit("main", task).await?;
        let report = project.client.finished(run).await?;
        assert_eq!(
            (report.run.status, report.redone),
            (RunState::Completed, 0),
            "{task}: {report:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn every_turn_lists_what_apply_and_undo_would_really_change() -> TestResult {
    let create =
        |id: &str, path: &str| step(id, "create_file", json!({ "path": path, "content": "x\n" }));
    let script = json!([
        { "role": "tool", "contains": "created more.txt", "reply": reply("done") },
        { "role": "tool", "contains": "deleted gone.txt", "reply": create("c3", "more.txt") },
        { "role": "user", "contains": "change your mind",
          "reply": step("d1", "remove_file", json!({ "path": "gone.txt" })) },
        { "role": "tool", "contains": "created kept.txt", "reply": reply("made") },
        { "role": "tool", "contains": "created gone.txt", "reply": create("c2", "kept.txt") },
        { "role": "user", "reply": create("c1", "gone.txt") }
    ]);
    let project = Project::new(script).await?;
    let mut runs = Vec::new();
    for task in ["make two", "now change your mind"] {
        let run = project.client.submit("main", task).await?;
        project.client.finished(run).await?;
        runs.push(run);
    }
    let listed = async |expected: &[&str], undone: u32| -> TestResult {
        for run in &runs {
            let view = project.client.inspect(*run).await?.run;
            assert_eq!(view.files, expected, "{view:?}");
            assert_eq!(view.changed as usize, expected.len(), "{view:?}");
            assert_eq!(view.undone, undone, "{view:?}");
        }
        Ok(())
    };
    listed(&["kept.txt", "more.txt"], 0).await?;
    project.moved(apply(runs[1])).await?;
    listed(&["kept.txt", "more.txt"], 0).await?;
    project.moved(Request::Undo { run: runs[0] }).await?;
    listed(&[], 2).await?;
    Ok(())
}

#[tokio::test]
async fn a_goal_with_parts_left_waits_for_you() -> TestResult {
    let script = in_turn(&[
        step("r1", "read_file", json!({ "path": "app.txt" })),
        step(
            "e1",
            "edit_file",
            json!({ "path": "app.txt", "old": "one", "new": "ONE" }),
        ),
        step(
            "p1",
            "progress",
            json!({ "updates": [{ "id": "r1", "text": "all of it", "state": "blocked" }] }),
        ),
        reply("that is all I will do"),
    ]);
    let project = Project::new(script).await?;
    project
        .client
        .permit("main", "edit_files", Permission::Allow)
        .await?;
    let budget = Budget {
        tokens: 100_000,
        calls: Some(8),
        active_secs: 600,
        deadline: None,
        helpers: 1,
        review: false,
        grows: false,
    };
    let run = project
        .client
        .start("main", "shout all of it", Some(budget))
        .await?;
    let report = project.client.finished(run).await?;
    assert!(report.run.unmet, "{report:?}");
    assert_eq!(report.run.draft, Some(DraftState::Open), "{report:?}");
    assert_eq!(project.text()?, APP);
    let draft = project.draft(run).await?;
    let check = draft.check.ok_or("nothing said about it")?;
    assert_eq!(check.result, CheckResult::NotChecked, "{check:?}");
    Ok(())
}

#[tokio::test]
async fn a_file_you_change_after_looking_is_looked_at_again_before_it_is_applied() -> TestResult {
    if !std::path::Path::new("/usr/bin/bwrap").exists() {
        return Ok(());
    }
    let project = Project::new(changing("one", "ONE")).await?;
    let command = Some("! grep -q FIVE app.txt".to_owned());
    project
        .client
        .call(Request::SetTestCommand {
            workspace: project.client.workspace,
            command,
        })
        .await?;
    let run = project.done().await?.run.id;
    project.draft(run).await?;
    let mine = APP.replace("five", "FIVE");
    project.write(&mine)?;
    let refused = project.moved(apply(run)).await?;
    assert!(refused.undone.is_empty(), "{refused:?}");
    assert_eq!(refused.left[0].why, protocol::LOOK_AGAIN, "{refused:?}");
    assert_eq!(project.text()?, mine);

    let check = project.draft(run).await?.check.ok_or("never checked")?;
    assert_eq!(check.result, CheckResult::Failing, "{}", check.said);
    project.moved(apply(run)).await?;
    assert_eq!(project.text()?, mine.replace("one", "ONE"));
    let report = project.client.inspect(run).await?;
    let check = report.run.check.ok_or("the result was lost")?;
    assert_eq!(check.result, CheckResult::Failing, "{}", check.said);
    Ok(())
}

#[tokio::test]
async fn applying_without_looking_never_repeats_a_pass_from_before_your_change() -> TestResult {
    if !std::path::Path::new("/usr/bin/bwrap").exists() {
        return Ok(());
    }
    let project = Project::new(changing("one", "ONE")).await?;
    let command = Some("grep -q ONE app.txt".to_owned());
    project
        .client
        .call(Request::SetTestCommand {
            workspace: project.client.workspace,
            command,
        })
        .await?;
    let run = project.done().await?.run.id;
    project.write(&APP.replace("five", "FIVE"))?;
    project.moved(apply(run)).await?;
    let report = project.client.inspect(run).await?;
    let check = report.run.check.ok_or("never checked")?;
    assert_eq!(check.result, CheckResult::NotChecked, "{}", check.said);
    Ok(())
}

#[tokio::test]
async fn a_file_you_changed_is_not_deleted_on_the_strength_of_an_old_read() -> TestResult {
    let remove = json!({ "path": "app.txt" });
    let create = json!({ "path": "app.txt", "content": "ONE\n" });
    let script = json!([
        { "times": 1, "reply": step("r1", "read_file", remove.clone()) },
        { "times": 1, "delay_ms": 1500, "reply": step("d1", "remove_file", remove) },
        { "times": 1, "reply": step("c1", "create_file", create) },
        { "reply": reply("done") }
    ]);
    let project = Project::new(script).await?;
    project
        .client
        .permit("main", "edit_files", Permission::Allow)
        .await?;
    let run = project.client.submit("main", "shout").await?;
    project
        .client
        .until(run, |r| {
            r.steps
                .iter()
                .any(|s| s.label.starts_with("read_file") && s.status == "succeeded")
        })
        .await?;
    let mine = format!("{APP}mine\n");
    project.write(&mine)?;
    let report = project.client.finished(run).await?;
    assert_eq!(project.text()?, mine, "{report:?}");
    Ok(())
}

#[tokio::test]
async fn a_file_another_program_is_writing_holds_the_whole_apply_and_undo() -> TestResult {
    let script = json!([
        { "role": "tool", "contains": "created other.txt", "reply": reply("done") },
        { "role": "tool", "contains": "changed app.txt",
          "reply": step("e2", "create_file", json!({ "path": "other.txt", "content": "new\n" })) },
        { "role": "tool", "reply": step("e1", "edit_file",
          json!({ "path": "app.txt", "old": "one", "new": "ONE" })) },
        { "role": "user", "reply": step("r1", "read_file", json!({ "path": "app.txt" })) }
    ]);
    let project = Project::new(script).await?;
    let other = project.fixture.temp.path().join("work/other.txt");
    let app = project.fixture.temp.path().join("work/app.txt");
    let done = project.done().await?;
    assert_eq!(done.run.status, RunState::Completed, "{done:?}");
    let run = done.run.id;
    let held = std::fs::OpenOptions::new().append(true).open(&app)?;
    let refused = project.moved(apply(run)).await?;
    assert!(refused.undone.is_empty(), "{refused:?}");
    assert!(
        refused.left[0].why.contains("open for writing"),
        "{refused:?}"
    );
    assert_eq!(project.text()?, APP);
    assert!(!other.exists(), "nothing is written while one file is held");
    drop(held);
    let applied = project.moved(apply(run)).await?;
    assert_eq!(applied.undone, ["app.txt", "other.txt"], "{applied:?}");

    let held = std::fs::OpenOptions::new().append(true).open(&app)?;
    let kept = project.moved(Request::Undo { run }).await?;
    assert!(kept.left[0].why.contains("open for writing"), "{kept:?}");
    assert_eq!(project.text()?, APP.replace("one", "ONE"));
    drop(held);
    let undone = project.moved(Request::Undo { run }).await?;
    assert_eq!(undone.undone, ["app.txt"], "{undone:?}");
    assert_eq!(project.text()?, APP);
    Ok(())
}

async fn applied() -> TestResult<(Project, RunId)> {
    let project = Project::new(changing("one", "ONE")).await?;
    let run = project.done().await?.run.id;
    project.moved(apply(run)).await?;
    Ok((project, run))
}

#[tokio::test]
async fn undo_after_your_own_edit_takes_out_only_what_ren_wrote() -> TestResult {
    let (project, run) = applied().await?;
    project.write(&APP.replace("one", "ONE").replace("five", "FIVE"))?;
    let seen = project.moved(Request::UndoPreview { run }).await?;
    assert!(seen.undone.is_empty() && seen.left.is_empty(), "{seen:?}");
    assert_eq!(seen.mixed[0].path, "app.txt");
    assert!(seen.mixed[0].diff.contains("-ONE\n+one\n"), "{seen:?}");
    assert!(!seen.mixed[0].diff.contains("-FIVE"), "{seen:?}");
    let undone = project.moved(Request::Undo { run }).await?;
    assert_eq!(undone.undone, ["app.txt"], "{undone:?}");
    assert_eq!(project.text()?, APP.replace("five", "FIVE"));
    Ok(())
}

#[tokio::test]
async fn undo_leaves_a_file_where_you_changed_the_same_line() -> TestResult {
    let (project, run) = applied().await?;
    let mine = APP.replace("one", "uno");
    project.write(&mine)?;
    let seen = project.moved(Request::UndoPreview { run }).await?;
    assert!(seen.mixed.is_empty() && seen.left.len() == 1, "{seen:?}");
    let undone = project.moved(Request::Undo { run }).await?;
    assert!(undone.undone.is_empty(), "{undone:?}");
    assert_eq!(project.text()?, mine);
    Ok(())
}

#[tokio::test]
async fn lines_are_only_taken_out_of_the_file_you_were_shown() -> TestResult {
    let (project, run) = applied().await?;
    let mine = APP.replace("one", "ONE").replace("five", "FIVE");
    project.write(&mine)?;
    let unseen = project.moved(Request::Undo { run }).await?;
    assert_eq!(unseen.left[0].why, protocol::LOOK_AGAIN, "{unseen:?}");
    assert_eq!(project.text()?, mine);
    project.moved(Request::UndoPreview { run }).await?;
    let newer = mine.replace("three", "THREE");
    project.write(&newer)?;
    let stale = project.moved(Request::Undo { run }).await?;
    assert_eq!(stale.left[0].why, protocol::LOOK_AGAIN, "{stale:?}");
    assert_eq!(project.text()?, newer);

    project.moved(Request::UndoPreview { run }).await?;
    let app = project.fixture.temp.path().join("work/app.txt");
    let held = std::fs::OpenOptions::new().append(true).open(app)?;
    let busy = project.moved(Request::Undo { run }).await?;
    assert!(busy.left[0].why.contains("open for writing"), "{busy:?}");
    drop(held);
    let again = project.moved(Request::UndoPreview { run }).await?;
    assert!(again.mixed[0].diff.contains("-ONE\n+one\n"), "{again:?}");
    let undone = project.moved(Request::Undo { run }).await?;
    assert_eq!(undone.undone, ["app.txt"], "{undone:?}");
    assert_eq!(project.text()?, newer.replace("ONE", "one"));
    Ok(())
}

fn mode(at: &std::path::Path) -> TestResult<u32> {
    use std::os::unix::fs::PermissionsExt;
    Ok(std::fs::metadata(at)?.permissions().mode() & 0o777)
}

fn allow(at: &std::path::Path, mode: u32) -> TestResult {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(at, std::fs::Permissions::from_mode(mode))?;
    Ok(())
}

#[tokio::test]
async fn moving_deleting_and_undoing_keep_who_may_read_and_run_a_file() -> TestResult {
    let script = in_turn(&[
        step("l1", "list_files", json!({})),
        step(
            "m1",
            "remove_file",
            json!({ "path": "private.txt", "to": "kept/private.txt" }),
        ),
        step("d1", "remove_file", json!({ "path": "run.sh" })),
        reply("done"),
    ]);
    let project = Project::new(script).await?;
    let work = project.fixture.temp.path().join("work");
    for (name, bits) in [("private.txt", 0o600), ("run.sh", 0o755)] {
        std::fs::write(work.join(name), "secret\n")?;
        allow(&work.join(name), bits)?;
    }
    let run = project.done().await?.run.id;
    project.moved(apply(run)).await?;
    assert_eq!(mode(&work.join("kept/private.txt"))?, 0o600);
    project.moved(Request::Undo { run }).await?;
    assert_eq!(mode(&work.join("private.txt"))?, 0o600);
    assert_eq!(mode(&work.join("run.sh"))?, 0o755);
    Ok(())
}

#[tokio::test]
async fn a_command_cannot_set_permissions_and_is_told_so() -> TestResult {
    let line = "mv run.sh tool.sh && chmod +x other.sh && chmod 600 shared.txt";
    let told = "other.sh (a change of permissions), shared.txt (a change of permissions), \
                tool.sh (its run permission)";
    let script = json!([
        { "role": "tool", "contains": told, "reply": reply("told") },
        { "role": "tool", "reply": reply("not told") },
        { "role": "user", "reply": step("c1", "run_command", json!({ "command": line })) }
    ]);
    let project = Project::new(script).await?;
    project
        .client
        .permit("main", "run_command", Permission::Allow)
        .await?;
    let work = project.fixture.temp.path().join("work");
    for (name, bits) in [
        ("run.sh", 0o755),
        ("other.sh", 0o644),
        ("shared.txt", 0o644),
    ] {
        std::fs::write(work.join(name), "#!/bin/sh\n")?;
        allow(&work.join(name), bits)?;
    }
    let report = project.done().await?;
    assert_eq!(report.run.result.as_deref(), Some("told"), "{report:?}");
    project.moved(apply(report.run.id)).await?;
    assert_eq!(mode(&work.join("tool.sh"))? & 0o111, 0);
    project.moved(Request::Undo { run: report.run.id }).await?;
    assert_eq!(mode(&work.join("run.sh"))?, 0o755);
    Ok(())
}

async fn cut_short(project: &Project) -> TestResult<rusqlite::Connection> {
    let database = rusqlite::Connection::open(project.fixture.data().join("ren.db"))?;
    database.execute_batch(
        "CREATE TRIGGER cut BEFORE UPDATE OF step ON draft_files WHEN new.step = 'done'
         BEGIN SELECT RAISE(ABORT, 'disk is full'); END",
    )?;
    Ok(database)
}

#[tokio::test]
async fn an_apply_still_under_way_is_not_run_a_second_time() -> TestResult {
    let project = Project::new(changing("one", "ONE")).await?;
    let run = project.done().await?.run.id;
    let database = cut_short(&project).await?;
    assert!(project.moved(apply(run)).await.is_err());
    database.execute_batch("DROP TRIGGER cut; UPDATE runs SET status = 'waiting'")?;
    for request in [apply(run), Request::Discard { run }, Request::Undo { run }] {
        let refused = project.client.call(request).await;
        let said = format!("{refused:?}");
        assert!(said.contains("still working"), "{said}");
    }
    database.execute_batch("UPDATE runs SET status = 'completed'")?;
    Ok(())
}

#[tokio::test]
async fn an_undo_cut_short_is_finished_by_undoing_not_by_looking() -> TestResult {
    let (project, run) = applied().await?;
    let database = cut_short(&project).await?;
    assert!(project.moved(Request::Undo { run }).await.is_err());
    database.execute_batch("DROP TRIGGER cut")?;
    let looked = project.moved(Request::UndoPreview { run }).await?;
    assert_eq!(looked.undone, ["app.txt"], "{looked:?}");
    assert_eq!(project.draft(run).await?.state, DraftState::Applied);
    let undone = project.moved(Request::Undo { run }).await?;
    assert_eq!(undone.undone, ["app.txt"], "{undone:?}");
    assert_eq!(project.text()?, APP);
    assert_eq!(project.draft(run).await?.state, DraftState::Undone);
    Ok(())
}

#[tokio::test]
async fn keeping_yours_never_throws_away_what_only_cannot_be_written_yet() -> TestResult {
    let project = Project::new(changing("one", "ONE")).await?;
    let run = project.done().await?.run.id;
    let file = project.fixture.temp.path().join("work/app.txt");
    allow(&file, 0o444)?;
    let keep = Request::Apply {
        run,
        keep_mine: true,
        partial: false,
    };
    let held = project.moved(keep).await?;
    assert_eq!(held.left.len(), 1, "{held:?}");
    assert_eq!(project.draft(run).await?.state, DraftState::Open);
    allow(&file, 0o644)?;
    project.draft(run).await?;
    project.moved(apply(run)).await?;
    assert_eq!(project.text()?, APP.replace("one", "ONE"));
    Ok(())
}

#[tokio::test]
async fn an_apply_cut_short_is_finished_and_never_called_discarded() -> TestResult {
    let project = Project::new(changing("one", "ONE")).await?;
    let run = project.done().await?.run.id;
    let database = rusqlite::Connection::open(project.fixture.data().join("ren.db"))?;
    database.execute_batch(
        "CREATE TRIGGER cut BEFORE UPDATE OF step ON draft_files WHEN new.step = 'done'
         BEGIN SELECT RAISE(ABORT, 'disk is full'); END",
    )?;
    assert!(project.moved(apply(run)).await.is_err());
    let discarded = project.client.call(Request::Discard { run }).await;
    assert!(discarded.is_err(), "{discarded:?}");
    database.execute_batch("DROP TRIGGER cut")?;
    let discarded = project.client.call(Request::Discard { run }).await;
    assert!(discarded.is_err(), "{discarded:?}");
    assert_eq!(project.text()?, APP.replace("one", "ONE"));
    assert_eq!(project.draft(run).await?.state, DraftState::Applied);
    Ok(())
}

#[tokio::test]
async fn a_file_that_cannot_be_written_stops_the_apply_before_it_starts() -> TestResult {
    let script = in_turn(&[
        step("r1", "read_file", json!({ "path": "app.txt" })),
        step(
            "e1",
            "edit_file",
            json!({ "path": "app.txt", "old": "one", "new": "ONE" }),
        ),
        step("r2", "read_file", json!({ "path": "b.txt" })),
        step(
            "e2",
            "edit_file",
            json!({ "path": "b.txt", "old": "bee", "new": "BEE" }),
        ),
        reply("done"),
    ]);
    let project = Project::new(script).await?;
    let work = project.fixture.temp.path().join("work");
    std::fs::write(work.join("b.txt"), "bee\n")?;
    let run = project.done().await?.run.id;
    allow(&work.join("b.txt"), 0o444)?;
    let held = project.moved(apply(run)).await?;
    assert!(held.undone.is_empty(), "{held:?}");
    assert_eq!(project.text()?, APP);
    allow(&work.join("b.txt"), 0o644)?;
    let applied = project.moved(apply(run)).await?;
    assert_eq!(applied.undone, ["app.txt", "b.txt"], "{applied:?}");
    Ok(())
}

#[tokio::test]
async fn a_twice_moved_file_is_never_lost_to_a_locked_folder() -> TestResult {
    let script = in_turn(&[
        step("l1", "list_files", json!({})),
        step(
            "m1",
            "remove_file",
            json!({ "path": "app.txt", "to": "tmp.txt" }),
        ),
        step(
            "m2",
            "remove_file",
            json!({ "path": "tmp.txt", "to": "locked/final.txt" }),
        ),
        reply("done"),
    ]);
    let project = Project::new(script).await?;
    let work = project.fixture.temp.path().join("work");
    std::fs::create_dir(work.join("locked"))?;
    let run = project.done().await?.run.id;
    allow(&work.join("locked"), 0o555)?;
    let held = project.moved(apply(run)).await;
    allow(&work.join("locked"), 0o755)?;
    assert!(work.join("app.txt").exists(), "{held:?}");
    Ok(())
}

#[tokio::test]
async fn the_review_counts_the_time_after_the_last_thing_said() -> TestResult {
    let change = json!({ "path": "app.txt", "old": "one", "new": "ONE" });
    let cut = json!({ "response": { "content": "a very long", "finish_reason": "length",
        "usage": { "input_tokens": 100, "output_tokens": 50 } } });
    let script = json!([
        { "contains": "cut off", "delay_ms": 900, "reply": cut },
        { "role": "tool", "contains": "changed ", "delay_ms": 900, "reply": cut },
        { "role": "tool", "reply": step("e1", "edit_file", change) },
        { "role": "user", "reply": step("r1", "read_file", json!({ "path": "app.txt" })) }
    ]);
    let project = Project::new(script).await?;
    let run = project.done().await?.run.id;
    let cost = project.draft(run).await?.receipt.cost;
    assert!(cost.seconds >= 2, "{cost:?}");
    Ok(())
}
