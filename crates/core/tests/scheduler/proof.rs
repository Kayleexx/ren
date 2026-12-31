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
async fn your_own_edit_beside_it_does_not_turn_not_checked_into_checked() -> TestResult {
    let fixture = Fixture::new(
        Machine::with(4, 8 * GIB),
        fix(NEW_TEST, reply("it is fine")),
    )?;
    let work = fixture.temp.path().join("work");
    std::fs::write(work.join("app.py"), APP)?;
    std::fs::write(work.join("test_app.py"), OLD_TEST)?;
    let client = fixture.start().await?;
    let run = client.submit("main", "fix the total").await?;
    let report = client.finished(run).await?;
    let Some(view) = report.run.check.clone() else {
        return Err(format!("{report:?}").into());
    };
    if view.said.contains("sandbox") || view.said.contains("bubblewrap") {
        return Ok(());
    }
    std::fs::write(work.join("app.py"), format!("import os\n\n\n{APP}"))?;
    let draft = match client.call(Request::Draft { run }).await? {
        Response::Draft(view) => *view,
        other => return Err(format!("{other:?}").into()),
    };
    let check = draft.check.ok_or("no check")?;
    assert_eq!(check.result, CheckResult::NotChecked, "{check:?}");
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

#[tokio::test]
async fn a_program_that_now_refuses_every_run_did_not_work() -> TestResult {
    let main = "import sys\n\nif __name__ == \"__main__\":\n    print(1)\n";
    let script = json!([
        { "role": "user", "contains": "Ren checked your change", "reply": reply("done") },
        { "role": "tool", "contains": "changed main.py", "reply": reply("done") },
        { "role": "tool", "contains": "__name__",
          "reply": edit("e1", "main.py", "print(1)", "sys.exit(\"--tip-percent must be a number\")") },
        { "role": "user", "reply": step("r1", "read_file", json!({ "path": "main.py" })) }
    ]);
    let project = [
        ("main.py", main),
        (
            "test_app.py",
            "import unittest\n\n\nclass T(unittest.TestCase):\n    def test_there(self):\n        pass\n",
        ),
    ];
    let Some((view, report)) = asked(&project, script).await? else {
        return Ok(());
    };
    assert_eq!(view.result, CheckResult::Failing, "{report:?}");
    assert_eq!(
        view.said, "the program no longer starts: --tip-percent must be a number",
        "{report:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_feature_with_no_test_of_its_own_is_not_checked() -> TestResult {
    let app = "def tip(bill):\n    return bill\n";
    let script = json!([
        { "role": "user", "contains": "Ren checked your change", "reply": reply("done") },
        { "role": "tool", "contains": "changed app.py", "reply": reply("done") },
        { "role": "tool", "contains": "def tip",
          "reply": edit("e1", "app.py", "return bill", "return bill * float('nan')") },
        { "role": "user", "reply": step("r1", "read_file", json!({ "path": "app.py" })) }
    ]);
    let test = "import unittest\nimport app\n\n\nclass T(unittest.TestCase):\n    def test_there(self):\n        self.assertTrue(app.tip)\n";
    let project = [("app.py", app), ("test_app.py", test)];
    let Some((view, report)) = asked(&project, script).await? else {
        return Ok(());
    };
    assert_eq!(view.result, CheckResult::NotChecked, "{report:?}");
    assert_eq!(view.said, "no test was added for this change", "{report:?}");
    Ok(())
}

#[tokio::test]
async fn the_test_is_asked_for_before_the_first_change() -> TestResult {
    let script = json!([
        { "role": "user", "seen": "needs a new or changed test that fails without it",
          "reply": reply("asked at the start") },
        { "role": "user", "reply": reply("not asked") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client
        .permit("main", "edit_files", Permission::Allow)
        .await?;
    let run = client.submit("main", "fix the total").await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("asked at the start"));
    Ok(())
}

#[tokio::test]
async fn a_test_that_accepts_a_wrong_number_leaves_the_part_not_tested() -> TestResult {
    let app = "def hit(hits):\n    return hits\n";
    let fixed = "def hit(hits):\n    return hits + 1\n";
    let weak = "import unittest\nimport app\n\n\nclass T(unittest.TestCase):\n    def test_counts(self):\n        self.assertTrue(app.hit(0) > 0)\n";
    let script = json!([
        { "role": "user", "contains": "Ren checked your change", "reply": reply("as it is") },
        { "role": "tool", "contains": "created test_hit.py", "reply": reply("counts now") },
        { "role": "tool", "contains": "changed app.py",
          "reply": step("n1", "create_file", json!({ "path": "test_hit.py", "content": weak })) },
        { "role": "tool", "contains": "def hit", "reply": edit("e1", "app.py", app, fixed) },
        { "role": "user", "reply": step("r1", "read_file", json!({ "path": "app.py" })) }
    ]);
    let old = OLD_TEST.replace("app.total", "app.hit");
    let project = [("app.py", app), ("test_app.py", old.as_str())];
    let Some((view, report)) = asked(&project, script).await? else {
        return Ok(());
    };
    assert_eq!(view.result, CheckResult::Passed, "{report:?}");
    assert_eq!(
        report.run.verdict().as_deref(),
        Some("Tests pass, 1 part not tested: `return hits + 1` also passes as `return hits + 2`"),
        "{report:?}"
    );
    Ok(())
}

const EDGES: &str = "```python\nimport unittest\nimport app\n\n\nclass E(unittest.TestCase):\n    def test_total__nothing_gives_zero(self):\n        self.assertEqual(app.total([]), 0)\n\n    def test_total__one_number_is_itself(self):\n        self.assertEqual(app.total([7]), 7)\n\n    def test_open__total__text_is_refused(self):\n        with self.assertRaises(ValueError):\n            app.total(\"ab\")\n```";

#[tokio::test]
async fn edge_cases_written_without_the_solution_are_run_and_named() -> TestResult {
    let script = json!([
        { "role": "user", "contains": "How to call the code", "reply": reply(EDGES) },
        { "role": "tool", "contains": "created test_sum.py", "reply": reply("fixed total") },
        { "role": "tool", "contains": "changed app.py",
          "reply": step("n1", "create_file", json!({ "path": "test_sum.py", "content": NEW_TEST })) },
        { "role": "tool", "contains": "def total", "reply": edit("e1", "app.py", "return sum(xs) - 1", "return sum(xs)") },
        { "role": "user", "reply": step("r1", "read_file", json!({ "path": "app.py" })) }
    ]);
    let app = "def total(xs):\n    return sum(xs) - 1\n";
    let project = [("app.py", app), ("test_app.py", OLD_TEST)];
    let Some((view, report)) = asked(&project, script).await? else {
        return Ok(());
    };
    assert_eq!(view.result, CheckResult::Passed, "{report:?}");
    let cases = serde_json::to_value(&view)?["cases"].clone();
    assert_eq!(
        cases,
        json!([
            "total: nothing gives zero, one number is itself",
            "open question, total: text is refused (it does not do that)"
        ]),
        "{report:?}"
    );
    assert!(
        !report
            .run
            .files
            .iter()
            .any(|file| file.contains("ren_edges")),
        "{report:?}"
    );
    Ok(())
}
