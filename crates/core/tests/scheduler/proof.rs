use super::*;
use protocol::{CheckResult, CheckView};

const APP: &str =
    "def total(xs):\n    return sum(xs) - 1\n\n\ndef mean(xs):\n    return sum(xs) / len(xs)\n";
const FIXED: &str = "def total(xs):\n    return sum(xs)\n";
const MEAN: &str =
    "def total(xs):\n    return sum(xs)\n\n\ndef mean(xs):\n    return sum(xs) / len(xs)\n";
const OLD_TEST: &str = "import unittest\nimport app\n\n\nclass T(unittest.TestCase):\n    def test_there(self):\n        self.assertTrue(app.total)\n";
const NEW_TEST: &str = "import unittest\nimport app\n\n\nclass T(unittest.TestCase):\n    def test_sum(self):\n        self.assertEqual(app.total([1, 2]), 3)\n";

fn step(id: &str, name: &str, arguments: serde_json::Value) -> serde_json::Value {
    json!({ "response": { "finish_reason": "tool_calls",
        "tool_calls": [{ "id": id, "name": name, "arguments": arguments }] } })
}

fn edit(id: &str, path: &str, old: &str, new: &str) -> serde_json::Value {
    step(
        id,
        "edit_file",
        json!({ "path": path, "old": old, "new": new }),
    )
}

fn fix(test: &str, after_feedback: serde_json::Value) -> serde_json::Value {
    json!([
        { "role": "user", "contains": "Ren checked your change", "times": 1,
          "reply": after_feedback },
        { "role": "tool", "contains": "changed app.py", "seen": "Ren checked",
          "reply": reply("restored it") },
        { "role": "tool", "contains": "created test_sum.py", "reply": reply("fixed total") },
        { "role": "tool", "contains": "changed app.py",
          "reply": step("n1", "create_file", json!({ "path": "test_sum.py", "content": test })) },
        { "role": "tool", "contains": "def total", "reply": edit("e1", "app.py", APP, FIXED) },
        { "role": "user", "reply": step("r1", "read_file", json!({ "path": "app.py" })) }
    ])
}

async fn asked(
    files: &[(&str, &str)],
    script: serde_json::Value,
) -> TestResult<Option<(CheckView, RunReport)>> {
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    for (path, content) in files {
        std::fs::write(fixture.temp.path().join("work").join(path), content)?;
    }
    let client = fixture.start().await?;
    let run = client.submit("main", "fix the total").await?;
    let report = client.finished(run).await?;
    let view = report
        .run
        .check
        .clone()
        .ok_or_else(|| format!("{report:?}"))?;
    let unusable = view.said.contains("does not allow the sandbox")
        || view.said.contains("bubblewrap is not installed");
    if unusable && std::env::var_os("REN_SANDBOX_REQUIRED").is_none() {
        eprintln!("skipped, no sandbox on this computer: {}", view.said);
        return Ok(None);
    }
    Ok(Some((*view, report)))
}

#[tokio::test]
async fn a_removal_nothing_covers_goes_back_and_the_restored_change_is_checked() -> TestResult {
    let restore = edit("e2", "app.py", FIXED, MEAN);
    let project = [("app.py", APP), ("test_app.py", OLD_TEST)];
    let Some((view, report)) = asked(&project, fix(NEW_TEST, restore)).await? else {
        return Ok(());
    };
    assert_eq!(view.command, "python3 -m unittest", "{report:?}");
    assert_eq!(view.result, CheckResult::Passed, "{report:?}");
    assert_eq!(report.run.result.as_deref(), Some("restored it"));
    Ok(())
}

#[tokio::test]
async fn a_removal_that_stays_uncovered_is_named() -> TestResult {
    let project = [("app.py", APP), ("test_app.py", OLD_TEST)];
    let script = fix(NEW_TEST, reply("it is fine"));
    let Some((view, report)) = asked(&project, script).await? else {
        return Ok(());
    };
    assert_eq!(view.result, CheckResult::NotChecked, "{report:?}");
    assert_eq!(view.said, "no test covers removing `mean`", "{report:?}");
    Ok(())
}

#[tokio::test]
async fn a_test_that_passes_without_the_change_proves_nothing() -> TestResult {
    let app = "def total(xs):\n    return sum(xs) - 1\n";
    let script = json!([
        { "role": "user", "contains": "Ren checked your change", "reply": reply("as it is") },
        { "role": "tool", "contains": "created test_sum.py", "reply": reply("fixed total") },
        { "role": "tool", "contains": "changed app.py",
          "reply": step("n1", "create_file", json!({ "path": "test_sum.py", "content": OLD_TEST })) },
        { "role": "tool", "contains": "def total", "reply": edit("e1", "app.py", app, FIXED) },
        { "role": "user", "reply": step("r1", "read_file", json!({ "path": "app.py" })) }
    ]);
    let project = [("app.py", app), ("test_app.py", OLD_TEST)];
    let Some((view, report)) = asked(&project, script).await? else {
        return Ok(());
    };
    assert_eq!(view.result, CheckResult::NotChecked, "{report:?}");
    assert_eq!(
        view.said, "the tests pass without the change too",
        "{report:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_program_that_no_longer_starts_did_not_work() -> TestResult {
    let main = "import app\n\nif __name__ == \"__main__\":\n    print(app.total([1]))\n";
    let script = json!([
        { "role": "user", "contains": "Ren checked your change", "reply": reply("done") },
        { "role": "tool", "contains": "changed main.py", "reply": reply("done") },
        { "role": "tool", "contains": "__name__",
          "reply": edit("e1", "main.py", "app.total([1])", "totl([1])") },
        { "role": "user", "reply": step("r1", "read_file", json!({ "path": "main.py" })) }
    ]);
    let project = [
        ("app.py", APP),
        ("main.py", main),
        ("test_app.py", OLD_TEST),
    ];
    let Some((view, report)) = asked(&project, script).await? else {
        return Ok(());
    };
    assert_eq!(view.result, CheckResult::Failing, "{report:?}");
    assert!(
        view.said
            .starts_with("the program no longer starts: NameError"),
        "{report:?}"
    );
    assert_eq!(report.run.ending(), Some(Ending::NotWorking));
    Ok(())
}
