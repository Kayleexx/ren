use super::*;
use protocol::{DraftState, DraftView, FileChange};

fn step(id: &str, name: &str, arguments: serde_json::Value) -> serde_json::Value {
    json!({ "response": { "finish_reason": "tool_calls",
        "tool_calls": [{ "id": id, "name": name, "arguments": arguments }] } })
}

fn command(id: &str, line: &str) -> serde_json::Value {
    step(id, "run_command", json!({ "command": line }))
}

fn boxed() -> bool {
    let there = std::path::Path::new("/usr/bin/bwrap").exists();
    if !there && std::env::var_os("REN_SANDBOX_REQUIRED").is_none() {
        eprintln!("skipped, no sandbox on this computer");
        return false;
    }
    true
}

struct Project {
    fixture: Fixture,
    client: Client,
}

impl Project {
    async fn new(script: serde_json::Value, files: &[(&str, &str)]) -> TestResult<Self> {
        let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
        for (path, content) in files {
            std::fs::write(fixture.temp.path().join("work").join(path), content)?;
        }
        let client = fixture.start().await?;
        Ok(Self { fixture, client })
    }

    fn at(&self, path: &str) -> std::path::PathBuf {
        self.fixture.temp.path().join("work").join(path)
    }

    fn text(&self, path: &str) -> TestResult<String> {
        Ok(std::fs::read_to_string(self.at(path))?)
    }

    async fn done(&self) -> TestResult<RunReport> {
        let run = self.client.submit("main", "work on it").await?;
        self.client.finished(run).await
    }

    async fn draft(&self, run: RunId) -> TestResult<DraftView> {
        match self.client.call(Request::Draft { run }).await? {
            Response::Draft(view) => Ok(*view),
            other => Err(format!("{other:?}").into()),
        }
    }

    async fn files(&self, run: RunId) -> TestResult<Vec<(String, FileChange)>> {
        let draft = self.draft(run).await?;
        Ok(draft
            .files
            .into_iter()
            .map(|file| (file.path, file.change))
            .collect())
    }
}

#[tokio::test]
async fn what_a_command_changes_waits_for_review() -> TestResult {
    if !boxed() {
        return Ok(());
    }
    let line = "echo two >> app.txt && mkdir sub && echo made > sub/new.txt && mv old.txt moved.txt \
                && rm dead.txt && echo ran";
    let script = json!([
        { "role": "tool", "contains": "ran", "reply": reply("done") },
        { "role": "user", "reply": command("c1", line) }
    ]);
    let files = [
        ("app.txt", "one\n"),
        ("old.txt", "old\n"),
        ("dead.txt", "x\n"),
    ];
    let project = Project::new(script, &files).await?;
    let report = project.done().await?;
    let run = report.run.id;
    assert_eq!(report.run.result.as_deref(), Some("done"), "{report:?}");
    assert_eq!(report.run.draft, Some(DraftState::Open), "{report:?}");
    assert_eq!(report.run.ran, [line], "{report:?}");
    assert_eq!(project.text("app.txt")?, "one\n");
    assert!(project.at("old.txt").exists() && project.at("dead.txt").exists());
    assert!(!project.at("sub").exists() && !project.at("moved.txt").exists());
    let expected = [
        ("app.txt", FileChange::Modified),
        ("dead.txt", FileChange::Deleted),
        ("moved.txt", FileChange::Added),
        ("old.txt", FileChange::Deleted),
        ("sub/new.txt", FileChange::Added),
    ];
    let expected: Vec<_> = expected
        .map(|(path, change)| (path.to_owned(), change))
        .into();
    assert_eq!(project.files(run).await?, expected);
    project
        .client
        .call(Request::Apply {
            run,
            keep_mine: false,
            partial: false,
        })
        .await?;
    assert_eq!(project.text("app.txt")?, "one\ntwo\n");
    assert_eq!(project.text("sub/new.txt")?, "made\n");
    assert_eq!(project.text("moved.txt")?, "old\n");
    assert!(!project.at("old.txt").exists() && !project.at("dead.txt").exists());
    Ok(())
}

#[tokio::test]
async fn a_command_sees_the_draft_and_nothing_private() -> TestResult {
    if !boxed() {
        return Ok(());
    }
    let line = "head -n1 app.txt; cat .env; echo x >> .env; echo y > .hidden; ln -s /etc/passwd link; \
                echo z > note.tmp; test \"$(wc -l < /proc/net/route)\" -le 1 && echo NONET";
    let change = json!({ "path": "app.txt", "old": "one", "new": "ONE" });
    let script = json!([
        { "role": "tool", "contains": "hunter2", "reply": reply("it read the secret") },
        { "role": "tool", "contains": "NONET", "seen": "ONE\n", "reply": reply("boxed") },
        { "role": "tool", "contains": "changed app.txt", "reply": command("c1", line) },
        { "role": "tool", "contains": "one", "reply": step("e1", "edit_file", change) },
        { "role": "user", "reply": step("r1", "read_file", json!({ "path": "app.txt" })) }
    ]);
    let files = [
        ("app.txt", "one\n"),
        (".env", "KEY=hunter2\n"),
        (".gitignore", "*.tmp\n"),
    ];
    let project = Project::new(script, &files).await?;
    let report = project.done().await?;
    assert_eq!(report.run.result.as_deref(), Some("boxed"), "{report:?}");
    assert_eq!(
        project.files(report.run.id).await?,
        [("app.txt".to_owned(), FileChange::Modified)]
    );
    assert_eq!(project.text(".env")?, "KEY=hunter2\n");
    assert!(!project.at(".hidden").exists() && !project.at("link").exists());
    Ok(())
}

#[tokio::test]
async fn a_stopped_command_leaves_nothing_behind() -> TestResult {
    if !boxed() {
        return Ok(());
    }
    let script = json!([
        { "role": "user", "reply": command("c1", "echo partial > new.txt; sleep 600") }
    ]);
    let project = Project::new(script, &[]).await?;
    let run = project.client.submit("main", "work on it").await?;
    project
        .client
        .until(run, |r| {
            r.steps.iter().any(|s| s.label.starts_with("run_command"))
        })
        .await?;
    sleep(Duration::from_millis(500)).await;
    project.client.call(Request::Cancel { run }).await?;
    let report = project.client.finished(run).await?;
    assert_eq!(report.run.draft, None, "{report:?}");
    let stopped = "echo partial > new.txt; sleep 600 (stopped)";
    assert_eq!(report.run.ran, [stopped], "{report:?}");
    assert!(!project.at("new.txt").exists());
    let boxes = project.fixture.temp.path().join("data/checks");
    let deadline = Instant::now() + DEADLINE;
    while std::fs::read_dir(&boxes).is_ok_and(|mut left| left.next().is_some()) {
        assert!(Instant::now() < deadline, "the box was left behind");
        sleep(Duration::from_millis(20)).await;
    }
    Ok(())
}

#[tokio::test]
async fn an_agent_that_may_not_edit_keeps_nothing_from_a_command() -> TestResult {
    if !boxed() {
        return Ok(());
    }
    let script = json!([
        { "role": "tool", "contains": "not kept", "reply": reply("said so") },
        { "role": "user", "reply": command("c1", "echo made > new.txt") }
    ]);
    let project = Project::new(script, &[]).await?;
    project
        .client
        .permit("main", "edit_files", Permission::Deny)
        .await?;
    let report = project.done().await?;
    assert_eq!(report.run.result.as_deref(), Some("said so"), "{report:?}");
    assert_eq!(report.run.draft, None);
    assert!(!project.at("new.txt").exists());
    Ok(())
}

#[tokio::test]
async fn package_downloads_ask_first() -> TestResult {
    let asked = step(
        "c1",
        "run_command",
        json!({ "command": "echo made > new.txt", "packages": true }),
    );
    let script = json!([
        { "role": "tool", "contains": "has asked the user", "reply": reply("nothing else to do") },
        { "role": "user", "contains": "refused the package download", "reply": reply("kept off") },
        { "role": "user", "reply": asked }
    ]);
    let project = Project::new(script, &[]).await?;
    let run = project.client.submit("main", "work on it").await?;
    project
        .client
        .until(run, |r| r.run.status == RunState::Waiting)
        .await?;
    let question = project
        .client
        .activity()
        .await?
        .approvals
        .pop()
        .ok_or("not asked")?;
    assert!(question.arguments.contains("new.txt"), "{question:?}");
    project
        .client
        .permit("main", "run_command", Permission::Allow)
        .await?;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(project.client.activity().await?.approvals.len(), 1);
    project
        .client
        .call(Request::Decide {
            operation: question.operation,
            decision: protocol::Decision::Deny,
        })
        .await?;
    let report = project.client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("kept off"), "{report:?}");
    assert_eq!((report.run.draft, report.run.ran), (None, Vec::new()));
    Ok(())
}

#[tokio::test]
async fn a_failed_command_is_marked_and_told_how_to_get_packages() -> TestResult {
    if !boxed() {
        return Ok(());
    }
    let line = "echo getaddrinfo EAI_AGAIN registry.npmjs.org; exit 1";
    let script = json!([
        { "role": "tool", "contains": "packages set to true", "reply": reply("told") },
        { "role": "tool", "reply": reply("not told") },
        { "role": "user", "reply": command("c1", line) }
    ]);
    let project = Project::new(script, &[]).await?;
    let report = project.done().await?;
    assert_eq!(report.run.result.as_deref(), Some("told"), "{report:?}");
    assert_eq!(report.run.ran, [format!("{line} (failed)")]);
    Ok(())
}

#[tokio::test]
async fn a_change_that_is_undone_again_leaves_nothing_to_review() -> TestResult {
    if !boxed() {
        return Ok(());
    }
    let script = json!([
        { "role": "tool", "contains": "back", "reply": reply("done") },
        { "role": "tool", "contains": "waiting", "reply":
            command("c2", "echo one > app.txt; echo back") },
        { "role": "user", "reply": command("c1", "echo two > app.txt") }
    ]);
    let project = Project::new(script, &[("app.txt", "one\n")]).await?;
    let report = project.done().await?;
    assert_eq!(report.run.result.as_deref(), Some("done"), "{report:?}");
    assert_eq!(
        (report.run.draft, report.run.changed),
        (None, 0),
        "{report:?}"
    );
    assert!(report.run.files.is_empty());
    assert!(project.client.activity().await?.reviews.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_secret_a_command_prints_is_masked_like_one_that_is_read() -> TestResult {
    if !boxed() {
        return Ok(());
    }
    let key = &format!("sk-{}-{}", "proj", "Zx8Qm2Lp9Rt4Vb7Nc1Kd5Hf3Wg6Ys0AjEu");
    let held = "plainlonghiddenvalue42";
    let script = json!([
        { "role": "tool", "contains": key, "reply": reply("leaked") },
        { "role": "tool", "contains": held, "reply": reply("leaked") },
        { "role": "tool", "contains": "notes end", "reply": reply("safe") },
        { "role": "user", "reply": command("c1", "cat notes.txt && echo notes end") }
    ]);
    let notes = format!("api_key = {key}\nseen {held} here\n");
    let files = [
        ("notes.txt", notes.as_str()),
        (".env", "SERVICE_TOKEN=plainlonghiddenvalue42\n"),
    ];
    let project = Project::new(script, &files).await?;
    let report = project.done().await?;
    assert_eq!(report.run.result.as_deref(), Some("safe"), "{report:?}");
    Ok(())
}

#[tokio::test]
async fn a_command_never_overwrites_what_you_saved_while_it_ran() -> TestResult {
    if !boxed() {
        return Ok(());
    }
    let line = "was=$(cat app.txt); sleep 2; printf '%s\\nagent\\n' \"$was\" > app.txt; echo ran";
    let script = json!([
        { "role": "tool", "contains": "ran", "reply": reply("done") },
        { "role": "user", "reply": command("c1", line) }
    ]);
    let project = Project::new(script, &[("app.txt", "one\n")]).await?;
    project
        .client
        .permit("main", "edit_files", Permission::Allow)
        .await?;
    let run = project.client.submit("main", "work on it").await?;
    tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
    std::fs::write(project.at("app.txt"), "one\nmine\n")?;
    let report = project.client.finished(run).await?;
    assert_eq!(project.text("app.txt")?, "one\nmine\n", "{report:?}");
    let draft = match project.client.call(Request::Draft { run }).await? {
        Response::Draft(view) => view,
        other => return Err(format!("{other:?}").into()),
    };
    let diff = &draft.files.first().ok_or("nothing is listed")?.diff;
    assert!(diff.contains("left out, by @main"), "{draft:?}");
    assert!(diff.contains("+agent"), "{draft:?}");
    Ok(())
}

#[tokio::test]
async fn a_line_you_saved_while_a_command_changed_another_is_merged() -> TestResult {
    if !boxed() {
        return Ok(());
    }
    let line = "was=$(cat app.txt); sleep 2; printf '%s\\n' \"$was\" | sed s/one/ONE/ > app.txt; \
                echo ran";
    let script = json!([
        { "role": "tool", "contains": "ran", "reply": reply("done") },
        { "role": "user", "reply": command("c1", line) }
    ]);
    let project = Project::new(script, &[("app.txt", "one\nmid\ntwo\n")]).await?;
    project
        .client
        .permit("main", "edit_files", Permission::Allow)
        .await?;
    let run = project.client.submit("main", "work on it").await?;
    tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
    std::fs::write(project.at("app.txt"), "one\nmid\nmine\n")?;
    let report = project.client.finished(run).await?;
    let apply = Request::Apply {
        run,
        keep_mine: false,
        partial: false,
    };
    let _ = project.client.call(apply).await;
    assert_eq!(project.text("app.txt")?, "ONE\nmid\nmine\n", "{report:?}");
    Ok(())
}

#[tokio::test]
async fn a_file_you_saved_during_a_task_is_not_rewritten_from_memory() -> TestResult {
    if !boxed() {
        return Ok(());
    }
    let script = json!([
        { "role": "tool", "contains": "first", "delay_ms": 1500,
          "reply": command("c2", "printf 'one\\nagent\\n' > app.txt; echo second") },
        { "role": "tool", "contains": "second", "delay_ms": 0,
          "reply": step("d1", "remove_file", json!({ "path": "other.txt" })) },
        { "role": "tool", "reply": reply("done") },
        { "role": "user", "reply": command("c1", "cat app.txt other.txt; echo first") }
    ]);
    let files = [("app.txt", "one\n"), ("other.txt", "x\n")];
    let project = Project::new(script, &files).await?;
    let run = project.client.submit("main", "work on it").await?;
    project
        .client
        .until(run, |r| {
            r.steps
                .iter()
                .any(|s| s.label.starts_with("run_command") && s.status == "succeeded")
        })
        .await?;
    std::fs::write(project.at("app.txt"), "one\nmine\n")?;
    std::fs::write(project.at("other.txt"), "x\nmine\n")?;
    let report = project.client.finished(run).await?;
    let apply = Request::Apply {
        run,
        keep_mine: false,
        partial: false,
    };
    let _ = project.client.call(apply).await;
    assert_eq!(project.text("app.txt")?, "one\nmine\n", "{report:?}");
    assert_eq!(project.text("other.txt")?, "x\nmine\n", "{report:?}");
    Ok(())
}

#[tokio::test]
async fn a_large_file_a_command_made_can_be_applied() -> TestResult {
    if !boxed() {
        return Ok(());
    }
    let line = "head -c 3000000 /dev/zero | tr '\\0' a > big.txt; echo ran";
    let script = json!([
        { "role": "tool", "contains": "ran", "reply": reply("done") },
        { "role": "user", "reply": command("c1", line) }
    ]);
    let project = Project::new(script, &[]).await?;
    project
        .client
        .permit("main", "run_command", Permission::Allow)
        .await?;
    let run = project.client.submit("main", "work on it").await?;
    project.client.finished(run).await?;
    let apply = Request::Apply {
        run,
        keep_mine: false,
        partial: false,
    };
    project.client.call(apply).await?;
    assert_eq!(project.text("big.txt")?.len(), 3_000_000);
    Ok(())
}

#[tokio::test]
async fn a_file_past_the_disk_quota_is_refused_and_said() -> TestResult {
    if !boxed() {
        return Ok(());
    }
    let line = "truncate -s 600M huge.bin; echo small > small.txt; echo ran";
    let script = json!([
        { "role": "tool", "contains": "may take 500 MiB", "reply": reply("told") },
        { "role": "user", "reply": command("c1", line) }
    ]);
    let project = Project::new(script, &[]).await?;
    project
        .client
        .permit("main", "run_command", Permission::Allow)
        .await?;
    let run = project.client.submit("main", "work on it").await?;
    let report = project.client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("told"), "{report:?}");
    assert_eq!(report.run.changed, 1, "{report:?}");
    Ok(())
}

#[tokio::test]
#[ignore = "writes a 270 MiB file; run by hand"]
async fn a_large_file_rewritten_is_counted_once_against_the_quota() -> TestResult {
    if !boxed() {
        return Ok(());
    }
    let script = json!([
        { "role": "tool", "contains": "two", "reply": reply("done") },
        { "role": "tool", "contains": "one",
          "reply": command("c2", "printf x >> big.bin; echo two") },
        { "role": "user", "reply": command("c1", "truncate -s 270M big.bin; echo one") }
    ]);
    let project = Project::new(script, &[]).await?;
    project
        .client
        .permit("main", "run_command", Permission::Allow)
        .await?;
    let run = project.client.submit("main", "work on it").await?;
    project.client.finished(run).await?;
    let apply = Request::Apply {
        run,
        keep_mine: false,
        partial: false,
    };
    project.client.call(apply).await?;
    let size = std::fs::metadata(project.at("big.bin"))?.len();
    assert_eq!(size, 270 * 1024 * 1024 + 1);
    Ok(())
}

#[tokio::test]
async fn the_result_says_when_a_command_made_something_that_was_not_kept() -> TestResult {
    if !boxed() {
        return Ok(());
    }
    for (line, told) in [
        ("echo made > new.txt && ln -s /etc/hosts link", true),
        (
            "echo made > new.txt && mkdir dist && echo out > dist/a.js",
            false,
        ),
    ] {
        let script = json!([
            { "role": "tool", "contains": "waiting for review", "reply": reply("done") },
            { "role": "user", "reply": command("c1", line) }
        ]);
        let project = Project::new(script, &[]).await?;
        let report = project.done().await?;
        let shown = report.run.ran_line();
        assert_eq!(shown.contains("(not all files kept)"), told, "{shown}");
    }
    Ok(())
}
