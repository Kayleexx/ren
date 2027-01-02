use super::*;
use protocol::{CheckResult, CheckView, DraftState};

const APPROVED: &str = "grep -q good app.txt || { echo 'FAIL: app_is_good'; exit 1; }";

fn step(id: &str, name: &str, arguments: serde_json::Value) -> serde_json::Value {
    json!({ "response": { "finish_reason": "tool_calls",
        "tool_calls": [{ "id": id, "name": name, "arguments": arguments }] } })
}

fn change(id: &str, path: &str, old: &str, new: &str) -> serde_json::Value {
    step(
        id,
        "edit_file",
        json!({ "path": path, "old": old, "new": new }),
    )
}

fn read(path: &str) -> serde_json::Value {
    step("r1", "read_file", json!({ "path": path }))
}

struct Project {
    fixture: Fixture,
    client: Client,
}

impl Project {
    async fn new(app: &str, command: Option<&str>, script: serde_json::Value) -> TestResult<Self> {
        let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
        let work = fixture.temp.path().join("work");
        std::fs::write(work.join("app.txt"), app)?;
        std::fs::create_dir(work.join("tests"))?;
        std::fs::write(work.join("tests/expected.txt"), "good\n")?;
        let client = fixture.start().await?;
        client
            .permit("main", "edit_files", Permission::Allow)
            .await?;
        client
            .call(Request::SetTestCommand {
                workspace: client.workspace,
                command: command.map(str::to_owned),
            })
            .await?;
        Ok(Self { fixture, client })
    }

    async fn done(&self) -> TestResult<RunReport> {
        let run = self.client.submit("main", "make it good").await?;
        self.client.finished(run).await
    }

    fn text(&self, path: &str) -> TestResult<String> {
        Ok(std::fs::read_to_string(
            self.fixture.temp.path().join("work").join(path),
        )?)
    }
}

fn checked(report: &RunReport) -> TestResult<Option<&CheckView>> {
    let view = report.run.check.as_deref().ok_or("no check")?;
    let unusable = view.said.contains("does not allow the sandbox")
        || view.said.contains("bubblewrap is not installed");
    if unusable && std::env::var_os("REN_SANDBOX_REQUIRED").is_none() {
        eprintln!("skipped, no sandbox on this computer: {}", view.said);
        return Ok(None);
    }
    Ok(Some(view))
}

#[tokio::test]
async fn a_failing_change_is_sent_back_and_passes_after_the_fix() -> TestResult {
    let script = json!([
        { "role": "user", "contains": "Ren ran the user's test command", "seen": "FAIL: app_is_good",
          "reply": change("e2", "app.txt", "wrong", "good") },
        { "role": "tool", "contains": "changed ", "seen": "Ren ran", "reply": reply("fixed now") },
        { "role": "tool", "contains": "changed ", "reply": reply("all fixed") },
        { "role": "tool", "contains": "bad", "reply": change("e1", "app.txt", "bad", "wrong") },
        { "role": "user", "reply": read("app.txt") }
    ]);
    let project = Project::new("bad\n", Some(APPROVED), script).await?;
    let report = project.done().await?;
    let Some(view) = checked(&report)? else {
        return Ok(());
    };
    assert_eq!(report.run.result.as_deref(), Some("fixed now"), "{view:?}");
    assert_eq!(view.result, CheckResult::Passed, "{view:?}");
    assert_eq!(report.run.ending(), Some(Ending::Passed));
    assert_eq!(
        report.run.ran,
        [
            format!("{APPROVED} (before the change)"),
            format!("{APPROVED} (2 times)")
        ]
    );
    assert_eq!(report.diffs.len(), 2);
    assert!(
        report.diffs.iter().all(|d| d.diff.contains("wrong")),
        "{:?}",
        report.diffs
    );
    assert_eq!(project.text("app.txt")?, "good\n");
    let run = report.run.id;
    project
        .client
        .call(Request::DeleteTask { run })
        .await
        .map_err(|e| format!("delete: {e}"))?;
    Ok(())
}

#[tokio::test]
async fn a_change_taken_back_to_pass_is_said_so() -> TestResult {
    let script = json!([
        { "role": "user", "contains": "Ren ran the user's test command",
          "seen": "Never undo or weaken what the user asked for",
          "reply": change("e2", "app.txt", "bad", "good") },
        { "role": "tool", "contains": "changed app.txt", "reply": reply("changed it") },
        { "role": "tool", "contains": "good", "reply": change("e1", "app.txt", "good", "bad") },
        { "role": "user", "contains": "make it good", "reply": read("app.txt") }
    ]);
    let project = Project::new("good\n", Some(APPROVED), script).await?;
    let report = project.done().await?;
    let Some(view) = checked(&report)? else {
        return Ok(());
    };
    assert_eq!(project.text("app.txt")?, "good\n", "{report:?}");
    assert!(
        view.said
            .ends_with("its change to app.txt was undone again"),
        "{report:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_change_that_stays_broken_is_sent_back_twice_and_no_more() -> TestResult {
    let script = json!([
        { "role": "user", "contains": "Ren ran the user's test command", "times": 1,
          "reply": change("e2", "app.txt", "bad", "worse") },
        { "role": "user", "contains": "Ren ran the user's test command", "times": 1,
          "reply": change("e3", "app.txt", "worse", "worst") },
        { "role": "user", "contains": "Ren ran the user's test command",
          "reply": reply("asked a third time") },
        { "role": "tool", "contains": "changed ", "reply": reply("all done, tests pass") },
        { "role": "tool", "contains": "good", "reply": change("e1", "app.txt", "good", "bad") },
        { "role": "user", "reply": read("app.txt") }
    ]);
    let project = Project::new("good\n", Some(APPROVED), script).await?;
    let report = project.done().await?;
    let Some(view) = checked(&report)? else {
        return Ok(());
    };
    assert!(
        report
            .test_output
            .as_deref()
            .is_some_and(|out| out.contains("FAIL: app_is_good"))
    );
    assert_eq!(report.run.result.as_deref(), Some("all done, tests pass"));
    assert_eq!(view.result, CheckResult::Failing, "{view:?}");
    assert!(
        view.said
            .ends_with("fails: app_is_good, after 2 failures were sent back"),
        "{view:?}"
    );
    assert_eq!(report.run.ending(), Some(Ending::NotWorking));
    assert_eq!(project.text("app.txt")?, "worst\n");
    Ok(())
}

#[tokio::test]
async fn changing_the_test_to_make_it_pass_is_not_a_pass() -> TestResult {
    let script = json!([
        { "role": "tool", "contains": "changed ", "reply": reply("the tests pass now") },
        { "role": "tool", "contains": "good",
          "reply": change("e1", "tests/expected.txt", "good", "bad") },
        { "role": "user", "reply": read("tests/expected.txt") }
    ]);
    let command = "cmp app.txt tests/expected.txt";
    let project = Project::new("bad\n", Some(command), script).await?;
    let report = project.done().await?;
    let Some(view) = checked(&report)? else {
        return Ok(());
    };
    assert_eq!(view.result, CheckResult::NotChecked, "{view:?}");
    assert_eq!(view.tests_changed, ["tests/expected.txt"]);
    assert!(
        view.said.contains("fails with your old tests and settings"),
        "{view:?}"
    );
    assert_eq!(report.run.ending(), Some(Ending::NotChecked));
    Ok(())
}

#[tokio::test]
async fn old_tests_that_stop_before_any_test_ran_are_not_called_failing() -> TestResult {
    let script = json!([
        { "role": "tool", "contains": "changed ", "reply": reply("the tests pass now") },
        { "role": "tool", "contains": "good",
          "reply": change("e1", "tests/expected.txt", "good", "bad") },
        { "role": "user", "reply": read("tests/expected.txt") }
    ]);
    let command = "cmp app.txt tests/expected.txt && \
                   echo 'test result: ok. 1 passed; 0 failed; 0 ignored'";
    let project = Project::new("bad\n", Some(command), script).await?;
    let report = project.done().await?;
    let Some(view) = checked(&report)? else {
        return Ok(());
    };
    assert_eq!(view.result, CheckResult::NotChecked, "{view:?}");
    assert!(
        view.said
            .contains("your old tests no longer start with the new code"),
        "{view:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_command_that_cannot_run_is_not_checked_and_none_runs_until_one_is_approved() -> TestResult
{
    let script = json!([
        { "role": "tool", "contains": "changed ", "reply": reply("done") },
        { "role": "tool", "contains": "bad", "reply": change("e1", "app.txt", "bad", "good") },
        { "role": "user", "reply": read("app.txt") }
    ]);
    let off = Project::new("bad\n", None, script.clone()).await?;
    let report = off.done().await?;
    assert_eq!(report.run.check, None);
    assert_eq!(report.run.ending(), Some(Ending::NotChecked));

    let project = Project::new("bad\n", Some("no-such-runner"), script).await?;
    let report = project.done().await?;
    let Some(view) = checked(&report)? else {
        return Ok(());
    };
    assert_eq!(view.result, CheckResult::NotChecked, "{view:?}");
    assert!(view.said.contains("did not run"), "{view:?}");
    assert_eq!(report.run.result.as_deref(), Some("done"));
    Ok(())
}

#[tokio::test]
async fn a_serious_finding_means_a_passing_check_does_not_count() -> TestResult {
    let app = "def match(name):\n    return same(name)\n\n\ndef same(name):\n    return name\n";
    let gone = step(
        "e1",
        "edit_file",
        json!({ "path": "lib.py", "old": "\n\ndef same(name):\n    return name\n", "new": "" }),
    );
    let script = json!([
        { "role": "tool", "contains": "changed ", "reply": reply("tidied") },
        { "role": "tool", "contains": "same", "reply": gone },
        { "role": "user", "reply": read("lib.py") }
    ]);
    let project = Project::new("x\n", Some("grep -q match lib.py"), script).await?;
    std::fs::write(project.fixture.temp.path().join("work/lib.py"), app)?;
    let report = project.done().await?;
    let Some(view) = checked(&report)? else {
        return Ok(());
    };
    assert_eq!(view.result, CheckResult::NotChecked, "{view:?}");
    assert!(
        view.said
            .starts_with("`grep -q match lib.py` passed, but removed same, which is still called"),
        "{view:?}"
    );
    assert_eq!(report.run.ending(), Some(Ending::NotChecked));
    Ok(())
}

#[tokio::test]
async fn a_file_made_and_removed_again_is_not_counted_as_a_change() -> TestResult {
    let path = "tests/test_scratch.py";
    let make = step(
        "e1",
        "create_file",
        json!({ "path": path, "content": "x = 1\n" }),
    );
    let script = json!([
        { "role": "tool", "contains": "changed app.txt", "reply": reply("done") },
        { "role": "tool", "contains": "created ", "reply": step("e2", "remove_file", json!({ "path": path })) },
        { "role": "tool", "contains": "test_scratch", "reply": change("e3", "app.txt", "bad", "good") },
        { "role": "tool", "contains": "bad", "reply": make },
        { "role": "user", "reply": read("app.txt") }
    ]);
    let project = Project::new("bad\n", Some(APPROVED), script).await?;
    let report = project.done().await?;
    let Some(view) = checked(&report)? else {
        return Ok(());
    };
    assert_eq!(view.result, CheckResult::Passed, "{view:?}");
    assert!(!format!("{view:?}").contains("test_scratch"), "{view:?}");
    Ok(())
}

#[tokio::test]
async fn a_continued_task_still_offers_what_the_stopped_one_left_unapplied() -> TestResult {
    let script = json!([
        { "role": "tool", "contains": "changed ", "reply": { "terminal_error": "cut off" } },
        { "role": "tool", "contains": "bad", "reply": change("e1", "app.txt", "bad", "good") },
        { "role": "user", "contains": "make it good", "reply": read("app.txt") },
        { "reply": reply("that was already done") }
    ]);
    let project = Project::new("bad\n", None, script).await?;
    project
        .client
        .permit("main", "edit_files", Permission::Ask)
        .await?;
    let stopped = project.done().await?;
    assert_eq!(stopped.run.status, RunState::Failed, "{stopped:?}");
    assert_eq!(stopped.run.draft, Some(DraftState::Open), "{stopped:?}");

    let run = match project
        .client
        .call(Request::Continue {
            run: stopped.run.id,
        })
        .await?
    {
        Response::Accepted(run) => run,
        other => return Err(format!("{other:?}").into()),
    };
    let report = project.client.finished(run).await?;
    assert_eq!(report.run.status, RunState::Completed, "{report:?}");
    assert_eq!(report.run.draft, Some(DraftState::Open), "{report:?}");
    assert_eq!(report.run.changed, 1, "{report:?}");
    assert!(matches!(
        project.client.call(Request::Draft { run }).await?,
        Response::Draft(view) if view.continued
    ));
    assert_eq!(project.text("app.txt")?, "bad\n");
    Ok(())
}

#[tokio::test]
async fn a_follow_up_that_changes_nothing_is_not_said_to_pass_earlier_changes() -> TestResult {
    let script = json!([
        { "role": "tool", "contains": "changed ", "reply": reply("tidied") },
        { "role": "tool", "contains": "bad", "reply": change("e1", "app.txt", "bad", "good") },
        { "role": "user", "contains": "make it good", "reply": read("app.txt") },
        { "reply": reply("it reads good now") }
    ]);
    let project = Project::new("bad\n", Some(APPROVED), script).await?;
    project
        .client
        .permit("main", "edit_files", Permission::Ask)
        .await?;
    let first = project.done().await?;
    if checked(&first)?.is_none() {
        return Ok(());
    }
    let run = project.client.submit("main", "what does it read?").await?;
    let report = project.client.finished(run).await?;
    assert!(report.run.check.is_none(), "{report:?}");
    Ok(())
}

#[tokio::test]
async fn an_unfinished_task_is_never_said_to_pass_after_your_own_edit() -> TestResult {
    let script = json!([
        { "role": "tool", "contains": "changed ", "reply": { "terminal_error": "cut off" } },
        { "role": "tool", "contains": "bad", "reply": change("e1", "app.txt", "bad", "good") },
        { "role": "user", "reply": read("app.txt") }
    ]);
    let project = Project::new("bad\none\ntwo\nthree\nfour\nfive\n", None, script).await?;
    project
        .client
        .permit("main", "edit_files", Permission::Ask)
        .await?;
    let stopped = project.done().await?;
    let app = project.fixture.temp.path().join("work/app.txt");
    std::fs::write(&app, "bad\none\ntwo\nthree\nfour\nmine\n")?;
    let request = Request::Draft {
        run: stopped.run.id,
    };
    let view = match project.client.call(request).await? {
        Response::Draft(view) => *view,
        other => return Err(format!("{other:?}").into()),
    };
    assert!(view.files.iter().any(|file| file.merged), "{view:?}");
    let check = view.check.ok_or("nothing is said about the check")?;
    assert_eq!(check.result, CheckResult::NotChecked, "{check:?}");
    assert!(
        check
            .said
            .contains("did not finish and Ren has not tested it"),
        "{check:?}"
    );
    Ok(())
}

#[tokio::test]
async fn tests_before_the_first_change_run_on_your_files_not_on_waiting_changes() -> TestResult {
    let script = json!([
        { "role": "tool", "contains": "changed ", "reply": reply("changed it") },
        { "role": "tool", "contains": "bad", "reply": change("e1", "app.txt", "bad", "worse") },
        { "role": "tool", "contains": "worse", "reply": change("e2", "app.txt", "worse", "good") },
        { "role": "user", "contains": "make it good", "reply": read("app.txt") },
        { "role": "user", "contains": "now fix it", "reply": read("app.txt") },
        { "reply": reply("it stays worse") }
    ]);
    let project = Project::new(
        "bad\n",
        Some("sed 's/^/saw /' app.txt; grep -q good app.txt"),
        script,
    )
    .await?;
    project
        .client
        .permit("main", "edit_files", Permission::Ask)
        .await?;
    let first = project.done().await?;
    if checked(&first)?.is_none() {
        return Ok(());
    }
    let run = project.client.submit("main", "now fix it").await?;
    let report = project.client.finished(run).await?;
    let db = rusqlite::Connection::open(project.fixture.data().join("ren.db"))?;
    let before: String = db.query_row(
        "SELECT ran_json FROM task_checks WHERE run_id = ?1 AND place = 0",
        [report.run.id.to_string()],
        |row| row.get(0),
    )?;
    let ran: serde_json::Value = serde_json::from_str(&before)?;
    assert!(
        ran["output"]
            .as_str()
            .is_some_and(|out| out.contains("saw bad")),
        "{ran}"
    );
    Ok(())
}

#[tokio::test]
async fn a_check_that_counts_for_nothing_still_ran_on_the_changes_shown() -> TestResult {
    let command = "cmp app.txt tests/expected.txt";
    let script = json!([
        { "role": "tool", "contains": "changed ", "reply": reply("the tests pass now") },
        { "role": "tool", "contains": "exit status",
          "reply": change("e1", "tests/expected.txt", "good", "bad") },
        { "role": "tool", "contains": "good",
          "reply": step("c1", "run_command", json!({ "command": command })) },
        { "role": "user", "reply": read("tests/expected.txt") }
    ]);
    let project = Project::new("bad\n", Some(command), script).await?;
    project
        .client
        .permit("main", "run_command", Permission::Allow)
        .await?;
    let report = project.done().await?;
    let Some(view) = checked(&report)? else {
        return Ok(());
    };
    assert_eq!(view.result, CheckResult::NotChecked, "{view:?}");
    let run = report.run.id;
    let Response::Draft(shown) = project.client.call(Request::Draft { run }).await? else {
        return Err("no draft".into());
    };
    let proofs: Vec<_> = shown
        .receipt
        .proofs
        .iter()
        .filter(|proof| proof.command == command)
        .map(|proof| (proof.current, proof.passed))
        .collect();
    assert_eq!(proofs, [(true, true)], "{:?}", shown.receipt.proofs);
    Ok(())
}

#[tokio::test]
async fn a_task_that_leaves_only_an_old_test_failing_is_done_and_names_it() -> TestResult {
    for (request, done) in [("add a note", true), ("fix app_is_good", false)] {
        let script = json!([
            { "role": "user", "contains": "Ren ran the user's test command",
              "reply": reply("added; that test still fails") },
            { "role": "tool", "contains": "changed ", "reply": reply("added") },
            { "role": "tool", "contains": "bad",
              "reply": change("e1", "app.txt", "bad", "bad note") },
            { "role": "user", "reply": read("app.txt") }
        ]);
        let project = Project::new("bad\n", Some(APPROVED), script).await?;
        let run = project.client.submit("main", request).await?;
        let report = project.client.finished(run).await?;
        if checked(&report)?.is_none() {
            return Ok(());
        }
        let said = report.run.verdict().ok_or("no verdict")?;
        assert!(said.contains("app_is_good"), "{said}");
        let head = if done { "Done: " } else { "Didn't work: " };
        assert!(said.starts_with(head), "{request}: {said}");
    }
    Ok(())
}

#[tokio::test]
async fn a_task_that_stops_after_its_tests_ran_does_not_say_they_never_ran() -> TestResult {
    let script = json!([
        { "role": "user", "contains": "Ren ran the user's test command",
          "reply": { "terminal_error": "the server went away" } },
        { "role": "tool", "contains": "changed ", "reply": reply("done") },
        { "role": "tool", "contains": "good", "reply": change("e1", "app.txt", "good", "bad") },
        { "role": "user", "reply": read("app.txt") }
    ]);
    let project = Project::new("good\n", Some(APPROVED), script).await?;
    let report = project.done().await?;
    if checked(&report)?.is_none() {
        return Ok(());
    }
    let run = report.run.id;
    let Response::Draft(shown) = project.client.call(Request::Draft { run }).await? else {
        return Err("no draft".into());
    };
    let said = shown.check.ok_or("no check")?.said;
    assert!(
        said.contains("did not finish") && said.contains("app_is_good"),
        "{said}"
    );
    assert!(!said.contains("has not tested it"), "{said}");
    Ok(())
}

#[tokio::test]
async fn a_project_that_had_no_tests_is_never_said_to_fail_its_old_ones() -> TestResult {
    let command = "[ -f test_app.py ] && echo 'Ran 1 test in 0.1s' \
        || { echo 'Ran 0 tests in 0.1s'; exit 5; }";
    let script = json!([
        { "role": "tool", "contains": "changed test_app.py", "reply": reply("done") },
        { "role": "tool", "contains": "created ", "reply": change("e2", "test_app.py", "x", "y") },
        { "role": "tool", "contains": "changed ",
          "reply": step("c1", "create_file", json!({ "path": "test_app.py", "content": "x\n" })) },
        { "role": "tool", "contains": "good", "reply": change("e1", "app.txt", "good", "better") },
        { "role": "user", "reply": read("app.txt") }
    ]);
    let project = Project::new("good\n", Some(command), script).await?;
    let report = project.done().await?;
    let Some(view) = checked(&report)? else {
        return Ok(());
    };
    assert_eq!(view.result, CheckResult::Passed, "{view:?}");
    assert!(!view.said.contains("old tests"), "{view:?}");
    Ok(())
}

#[tokio::test]
async fn a_named_test_that_fails_stops_a_pass_and_one_that_passes_is_said() -> TestResult {
    for (lint, result, said) in [
        ("lint: true", CheckResult::Passed, "`lint` passed"),
        ("lint: exit 1", CheckResult::Failing, "`lint` failed"),
    ] {
        let script = json!([
            { "role": "user", "contains": "Ren ran the user's test command", "reply": reply("done") },
            { "role": "tool", "contains": "changed ", "reply": reply("done") },
            { "role": "tool", "contains": "bad", "reply": change("e1", "app.txt", "bad", "good") },
            { "role": "user", "reply": read("app.txt") }
        ]);
        let project = Project::new("bad\n", Some(APPROVED), script).await?;
        project
            .client
            .call(Request::SetTestCommand {
                workspace: project.client.workspace,
                command: Some(lint.to_owned()),
            })
            .await?;
        let report = project.done().await?;
        let Some(view) = checked(&report)? else {
            return Ok(());
        };
        assert_eq!(view.result, result, "{view:?}");
        assert!(view.said.contains(said), "{view:?}");
        let turns = report.steps.iter().filter(|s| s.label == "model call");
        let sent_back = usize::from(result == CheckResult::Failing);
        assert_eq!(turns.count(), 3 + sent_back, "{view:?}");
    }
    Ok(())
}
