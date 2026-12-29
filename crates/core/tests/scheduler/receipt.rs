use super::*;
use protocol::{Basis, Mark, ProofView, Receipt, RunId};
use rusqlite::Connection;

const APP: &str = "one\n";

fn step(id: &str, name: &str, arguments: serde_json::Value) -> serde_json::Value {
    json!({ "response": { "finish_reason": "tool_calls",
        "tool_calls": [{ "id": id, "name": name, "arguments": arguments }] } })
}

fn work(fixture: &Fixture, path: &str) -> PathBuf {
    fixture.temp.path().join("work").join(path)
}

fn rows(fixture: &Fixture, sql: &str) -> TestResult<Vec<String>> {
    let connection = Connection::open(fixture.data().join("ren.db"))?;
    let mut statement = connection.prepare(sql)?;
    let columns = statement.column_count();
    let found = statement
        .query_map([], |row| {
            let mut parts = Vec::new();
            for column in 0..columns {
                let part: Option<String> = row.get(column)?;
                parts.push(part.unwrap_or_else(|| "-".to_owned()));
            }
            Ok(parts.join("|"))
        })?
        .collect::<Result<_, _>>()?;
    Ok(found)
}

async fn started(script: serde_json::Value) -> TestResult<(Fixture, Client)> {
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    std::fs::write(work(&fixture, "app.txt"), APP)?;
    std::fs::write(
        work(&fixture, "AGENTS.md"),
        "Rules\n- Never add a new dependency here.\n",
    )?;
    let client = fixture.start().await?;
    Ok((fixture, client))
}

async fn done(client: &Client, task: &str) -> TestResult<RunReport> {
    let run = client.submit("main", task).await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.status, RunState::Completed, "{report:?}");
    Ok(report)
}

#[tokio::test]
async fn ren_decides_the_basis_and_hashes_only_files_the_task_saw() -> TestResult {
    let choice = |choice: &str, quote: &str| json!({ "choice": choice, "quote": quote });
    let noted = json!({ "choices": [
        { "choice": "retry three times", "why": "asked", "quote": "With three attempts, please!",
          "files": ["app.txt", "ghost.txt"], "relied_on": ["app.txt", "note.txt"] },
        choice("made up", "use a fancy backoff curve"),
        choice("no dependency", "never add a new dependency"),
        choice("saved", "keep every message short"),
        choice("fenced", "always log every failure"),
        choice("tiny", "three"),
        { "choice": "partial uploads", "skipped": true, "unclear": true,
          "instead_of": "handle them", "why": "not asked" }
    ] });
    let change = json!({ "path": "app.txt", "old": "one", "new": "ONE" });
    let script = json!([
        { "role": "tool", "contains": "changed ", "reply": reply("done") },
        { "role": "tool", "contains": "noted", "reply": step("e1", "edit_file", change) },
        { "role": "tool", "contains": "one", "reply": step("n1", "note_decision", noted) },
        { "role": "user", "reply": step("r1", "read_file", json!({ "path": "app.txt" })) }
    ]);
    let (fixture, client) = started(script).await?;
    client
        .call(Request::Remember {
            workspace: client.workspace,
            draft: MemoryDraft {
                content: "Keep every message short".to_owned(),
                kind: MemoryKind::Fact,
                urgency: Urgency::Rule,
                owner: None,
                topics: Vec::new(),
            },
        })
        .await?;
    let task = "retry the upload with three attempts please\n```\nalways log every failure\n```";
    let run = done(&client, task).await?.run.id;
    let shown: Vec<String> = super::replies::said(&client)
        .await?
        .into_iter()
        .flat_map(|message| message.tools)
        .collect();
    assert_eq!(shown.len(), 2, "{shown:?}");
    let steps = client.inspect(run).await?.steps;
    assert!(
        steps
            .iter()
            .all(|step| !step.label.starts_with("note_decision")),
        "{steps:?}"
    );
    let found = rows(
        &fixture,
        "SELECT choice, kind, basis, quote,
             CASE source WHEN run_id THEN 'task' ELSE
                 CASE WHEN source IN (SELECT id FROM memories) THEN 'saved' ELSE source END END,
             CAST(unclear AS TEXT)
         FROM decisions ORDER BY place",
    )?;
    assert_eq!(
        found,
        [
            "retry three times|decided|user|With three attempts, please!|task|0",
            "made up|decided|agent|-|-|0",
            "no dependency|decided|rule|never add a new dependency|AGENTS.md|0",
            "saved|decided|rule|-|saved|0",
            "fenced|decided|agent|-|-|0",
            "tiny|decided|agent|-|-|0",
            "partial uploads|skipped|agent|-|-|1",
        ]
    );
    let files = rows(
        &fixture,
        "SELECT path, CAST(covers AS TEXT), CAST(length(hash) AS TEXT) FROM decision_files
         ORDER BY covers, path",
    )?;
    assert_eq!(files, ["app.txt|0|64", "app.txt|1|64"]);
    let report = client.inspect(run).await?;
    assert!(report.approvals.is_empty(), "{report:?}");
    client.call(Request::DeleteTask { run }).await?;
    let left = "SELECT CAST(count(*) AS TEXT) FROM decisions
         UNION ALL SELECT CAST(count(*) AS TEXT) FROM decision_files";
    assert_eq!(rows(&fixture, left)?, ["0", "0"]);
    Ok(())
}

#[tokio::test]
async fn words_from_a_helpers_task_are_not_yours_and_deleting_the_source_drops_the_quote()
-> TestResult {
    let noted = |quote: &str| {
        step(
            "n1",
            "note_decision",
            json!({ "choices": [{ "choice": "picked", "quote": quote }] }),
        )
    };
    let script = json!([
        { "role": "tool", "contains": "noted", "reply": reply("done") },
        { "role": "user", "contains": "gamma", "reply": noted("use the gamma method here") },
        { "role": "tool", "contains": "done", "reply": reply("done") },
        { "role": "user", "contains": "ask the helper",
          "reply": step("d1", "delegate", json!({ "agent": "sora", "task": "use the gamma method here" })) },
        { "role": "user", "contains": "say hello", "reply": reply("hello") },
        { "role": "user", "contains": "follow up", "reply": noted("prefer the small fix") }
    ]);
    let (fixture, client) = started(script).await?;
    client.agent("sora").await?;
    client.allow_delegation("main").await?;
    done(&client, "ask the helper").await?;
    let first = done(&client, "say hello and prefer the small fix").await?;
    done(&client, "follow up").await?;
    let sql = "SELECT basis, quote FROM decisions ORDER BY rowid";
    assert_eq!(
        rows(&fixture, sql)?,
        ["agent|-", "user|prefer the small fix"]
    );
    client
        .call(Request::DeleteTask { run: first.run.id })
        .await?;
    assert_eq!(rows(&fixture, sql)?, ["agent|-", "agent|-"]);
    Ok(())
}

#[tokio::test]
async fn a_command_proof_names_the_draft_it_started_on() -> TestResult {
    if !std::path::Path::new("/usr/bin/bwrap").exists()
        && std::env::var_os("REN_SANDBOX_REQUIRED").is_none()
    {
        return Ok(());
    }
    let command = |id: &str, line: &str| step(id, "run_command", json!({ "command": line }));
    let script = json!([
        { "role": "tool", "contains": "third", "reply": reply("done") },
        { "role": "tool", "contains": "waiting for review", "reply": command("c3", "echo third") },
        { "role": "tool", "contains": "first", "reply": command("c2", "echo two >> app.txt") },
        { "role": "user", "reply": command("c1", "echo first") }
    ]);
    let (fixture, client) = started(script).await?;
    let run = done(&client, "work on it").await?.run.id;
    let found = rows(
        &fixture,
        "SELECT command, CAST(code AS TEXT), CAST(changed AS TEXT),
             CAST(length(project_mark) > 0 AS TEXT),
             CASE WHEN ran_on = (SELECT ran_on FROM proofs ORDER BY rowid LIMIT 1)
                 THEN 'start' ELSE 'later' END
         FROM proofs ORDER BY rowid",
    )?;
    assert_eq!(
        found,
        [
            "echo first|0|0|1|start",
            "echo two >> app.txt|0|1|1|start",
            "echo third|0|0|1|later",
        ]
    );
    client.call(Request::DeleteTask { run }).await?;
    assert_eq!(rows(&fixture, "SELECT command FROM proofs")?, [""; 0]);
    Ok(())
}

async fn receipt(client: &Client, run: RunId) -> TestResult<Receipt> {
    match client.call(Request::Draft { run }).await? {
        Response::Draft(view) => Ok(*view.receipt),
        other => Err(format!("no review: {other:?}").into()),
    }
}

#[tokio::test]
async fn the_review_says_what_was_chosen_seen_proved_and_spent() -> TestResult {
    if !std::path::Path::new("/usr/bin/bwrap").exists()
        && std::env::var_os("REN_SANDBOX_REQUIRED").is_none()
    {
        return Ok(());
    }
    let noted = json!({ "choices": [{ "choice": "retries 5 times", "unclear": true,
        "why": "no number was given", "files": ["requirements.txt"] }] });
    let file = json!({ "path": "requirements.txt", "content": "tenacity\n" });
    let script = json!([
        { "role": "tool", "contains": "ran", "reply": reply("done") },
        { "role": "tool", "contains": "noted",
          "reply": step("c1", "create_file", file) },
        { "role": "tool", "contains": "requirements.txt",
          "reply": step("c2", "run_command", json!({ "command": "echo ran" })) },
        { "role": "user", "reply": step("n1", "note_decision", noted) }
    ]);
    let (fixture, client) = started(script).await?;
    let run = done(&client, "retry the upload").await?.run.id;
    let found = receipt(&client, run).await?;
    let items: Vec<_> = found
        .items
        .iter()
        .map(|item| (item.text.as_str(), item.mark, item.basis))
        .collect();
    assert_eq!(
        items,
        [
            ("new dependency: tenacity", Some(Mark::Risk), Basis::Seen),
            ("retries 5 times", Some(Mark::Unclear), Basis::Agent),
        ]
    );
    assert!(found.noted);
    assert_eq!(
        found.proofs,
        [ProofView {
            command: "echo ran".to_owned(),
            passed: true,
            current: true,
            changed: 0,
            project_changed: false,
        }]
    );
    assert_eq!(found.cost.calls, 5);
    assert_eq!(found.cost.price, Some(0), "{:?}", found.cost);
    Connection::open(fixture.data().join("ren.db"))?
        .execute("UPDATE proofs SET unlimited = 1", [])?;
    let told = receipt(&client, run).await?;
    let limit = "a command ran without a memory limit: systemd-run does not work here";
    assert!(told.items.iter().any(|item| item.text == limit), "{told:?}");
    std::fs::write(work(&fixture, "app.txt"), "changed by you\n")?;
    let found = receipt(&client, run).await?;
    assert!(found.proofs[0].project_changed, "{found:?}");
    Ok(())
}

#[tokio::test]
async fn an_agent_that_may_not_edit_is_not_offered_the_note() -> TestResult {
    let script = json!([
        { "role": "user", "seen": "note_decision", "reply": reply("offered") },
        { "role": "user", "reply": reply("not offered") }
    ]);
    let (_fixture, client) = started(script).await?;
    assert_eq!(
        done(&client, "hello").await?.run.result.as_deref(),
        Some("offered")
    );
    client
        .permit("main", "edit_files", Permission::Deny)
        .await?;
    assert_eq!(
        done(&client, "hello again").await?.run.result.as_deref(),
        Some("not offered")
    );
    Ok(())
}

#[tokio::test]
async fn files_a_command_leaves_are_flagged_and_caches_are_not() -> TestResult {
    if !std::path::Path::new("/usr/bin/bwrap").exists()
        && std::env::var_os("REN_SANDBOX_REQUIRED").is_none()
    {
        return Ok(());
    }
    let command = |id: &str, line: &str| step(id, "run_command", json!({ "command": line }));
    let messy = "mkdir -p .pytest_cache __pycache__ && echo a > .pytest_cache/b \
                 && echo c > __pycache__/d.pyc && echo junk > left.tmp \
                 && mkdir dist && echo r > dist/rates.json";
    let file = json!({ "path": "mine.txt", "content": "made on purpose\n" });
    let script = json!([
        { "role": "tool", "contains": "created mine.txt", "reply": reply("done") },
        { "role": "tool", "contains": "left.tmp", "reply": step("e1", "create_file", file) },
        { "role": "tool", "contains": "first", "reply": command("c2", messy) },
        { "role": "user", "reply": command("c1", "echo first") }
    ]);
    let (_fixture, client) = started(script).await?;
    let run = done(&client, "tidy up").await?.run.id;
    let found = receipt(&client, run).await?;
    let items: Vec<_> = found
        .items
        .iter()
        .map(|item| (item.text.as_str(), item.mark))
        .collect();
    assert_eq!(
        items,
        [
            ("a command left a new file: left.tmp", Some(Mark::Risk)),
            (
                "a command made files that were not kept: dist/ (build output)",
                Some(Mark::Risk)
            )
        ]
    );
    assert_eq!(found.proofs, [], "both ran before the last change");
    assert_eq!(found.older, 2);
    Ok(())
}

#[tokio::test]
async fn work_that_changed_files_is_asked_about_its_choices_once_at_the_end() -> TestResult {
    let change = json!({ "path": "app.txt", "old": "one", "new": "ONE" });
    let asked = json!({ "choices": [{ "choice": "shouted it", "files": ["app.txt"] }] });
    let script = json!([
        { "role": "user", "contains": "+ONE", "reply": step("q1", "note_decision", asked) },
        { "role": "tool", "contains": "changed ", "reply": reply("done") },
        { "role": "tool", "contains": "one", "reply": step("e1", "edit_file", change) },
        { "role": "user", "contains": "shout", "reply": step("r1", "read_file", json!({ "path": "app.txt" })) },
        { "role": "user", "reply": reply("hello") }
    ]);
    let (fixture, client) = started(script).await?;
    let quiet = done(&client, "say hello").await?.run.id;
    assert_eq!(receipt_calls(&fixture, quiet)?, 1);
    let report = done(&client, "shout the word").await?;
    assert_eq!(report.run.result.as_deref(), Some("done"));
    let found = receipt(&client, report.run.id).await?;
    let texts: Vec<_> = found.items.iter().map(|item| item.text.as_str()).collect();
    assert!(texts.contains(&"shouted it"), "{texts:?}");
    assert_eq!(found.cost.calls, 4);
    Ok(())
}

#[tokio::test]
async fn a_question_the_model_cannot_answer_does_not_fail_the_task() -> TestResult {
    let change = json!({ "path": "app.txt", "old": "one", "new": "ONE" });
    let script = json!([
        { "role": "user", "contains": "+ONE", "reply": { "terminal_error": "no" } },
        { "role": "tool", "contains": "changed ", "reply": reply("done") },
        { "role": "tool", "contains": "one", "reply": step("e1", "edit_file", change) },
        { "role": "user", "reply": step("r1", "read_file", json!({ "path": "app.txt" })) }
    ]);
    let (_fixture, client) = started(script).await?;
    let report = done(&client, "shout the word").await?;
    assert_eq!(report.run.result.as_deref(), Some("done"));
    assert!(!receipt(&client, report.run.id).await?.noted);
    Ok(())
}

fn receipt_calls(fixture: &Fixture, run: RunId) -> TestResult<usize> {
    let sql = format!(
        "SELECT i.id FROM model_invocations i JOIN attempts a ON a.id = i.attempt_id
         JOIN tasks t ON t.id = a.task_id WHERE t.run_id = '{run}'"
    );
    Ok(rows(fixture, &sql)?.len())
}

#[tokio::test]
async fn the_last_command_is_listed_even_when_it_wrote_files_itself() -> TestResult {
    if !std::path::Path::new("/usr/bin/bwrap").exists()
        && std::env::var_os("REN_SANDBOX_REQUIRED").is_none()
    {
        return Ok(());
    }
    let script = json!([
        { "role": "tool", "reply": reply("done") },
        { "role": "user", "contains": "tidy", "reply": step("c1", "run_command", json!({ "command": "echo a > made.txt" })) }
    ]);
    let (_fixture, client) = started(script).await?;
    let run = done(&client, "tidy up").await?.run.id;
    let found = receipt(&client, run).await?;
    let listed: Vec<_> = found
        .proofs
        .iter()
        .map(|p| (p.changed, p.current))
        .collect();
    assert_eq!((listed, found.older), (vec![(1, false)], 0), "{found:?}");
    Ok(())
}

#[tokio::test]
async fn two_files_a_command_leaves_are_named_together() -> TestResult {
    if !std::path::Path::new("/usr/bin/bwrap").exists()
        && std::env::var_os("REN_SANDBOX_REQUIRED").is_none()
    {
        return Ok(());
    }
    let line = json!({ "command": "echo a > one.tmp && echo b > two.tmp" });
    let file = json!({ "path": "mine.txt", "content": "made on purpose\n" });
    let script = json!([
        { "role": "tool", "contains": "created mine.txt", "reply": reply("done") },
        { "role": "tool", "reply": step("e1", "create_file", file) },
        { "role": "user", "reply": step("c1", "run_command", line) }
    ]);
    let (_fixture, client) = started(script).await?;
    let run = done(&client, "tidy up").await?.run.id;
    let found = receipt(&client, run).await?;
    let items: Vec<_> = found.items.iter().map(|item| item.text.as_str()).collect();
    assert_eq!(items, ["a command left new files: one.tmp, two.tmp"]);
    Ok(())
}

#[tokio::test]
async fn a_command_that_exits_with_an_error_is_a_failed_step_in_the_chat() -> TestResult {
    if !std::path::Path::new("/usr/bin/bwrap").exists()
        && std::env::var_os("REN_SANDBOX_REQUIRED").is_none()
    {
        return Ok(());
    }
    let script = json!([
        { "role": "tool", "reply": reply("it failed") },
        { "role": "user", "reply": step("c1", "run_command", json!({ "command": "exit 3" })) }
    ]);
    let (_fixture, client) = started(script).await?;
    done(&client, "try it").await?;
    let messages = super::replies::said(&client).await?;
    let failed: Vec<&str> = messages
        .iter()
        .flat_map(|message| &message.failed)
        .map(|call| call.why.as_str())
        .collect();
    assert_eq!(failed, ["exit status 3"]);
    Ok(())
}
