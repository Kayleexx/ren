use super::*;
use protocol::CheckResult;

const TEST: &str = "import unittest\nfrom shop import total\n\n\nclass Total(unittest.TestCase):\n    def test_total(self):\n        self.assertEqual(total(3), 6)\n";
const SHOP: &str = "def total(n):\n    return n\n";

fn step(id: &str, name: &str, arguments: serde_json::Value) -> serde_json::Value {
    json!({ "response": { "finish_reason": "tool_calls",
        "tool_calls": [{ "id": id, "name": name, "arguments": arguments }] } })
}

fn edit(path: &str, old: &str, new: &str) -> serde_json::Value {
    json!({ "path": path, "old": old, "new": new })
}

struct Judged {
    result: CheckResult,
    said: String,
}

async fn judged(files: &[(&str, &str)], changes: &[serde_json::Value]) -> TestResult<Judged> {
    under("python3 -m unittest discover -q", files, changes).await
}

async fn under(
    command: &str,
    files: &[(&str, &str)],
    changes: &[serde_json::Value],
) -> TestResult<Judged> {
    let mut rules = Vec::new();
    for (place, change) in changes.iter().enumerate() {
        let (read_id, id) = (format!("r{place}"), format!("e{place}"));
        let tool = if change["content"].is_string() {
            "create_file"
        } else if change["old"].is_null() {
            "remove_file"
        } else {
            let read = json!({ "path": change["path"] });
            rules.push(json!({ "times": 1, "reply": step(&read_id, "read_file", read) }));
            "edit_file"
        };
        rules.push(json!({ "times": 1, "reply": step(&id, tool, change.clone()) }));
    }
    rules.push(json!({ "reply": reply("done") }));
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), json!(rules))?;
    let work = fixture.temp.path().join("work");
    for (path, content) in files {
        let path = work.join(path);
        std::fs::create_dir_all(path.parent().ok_or("no folder")?)?;
        std::fs::write(path, content)?;
    }
    let client = fixture.start().await?;
    client
        .permit("main", "edit_files", Permission::Allow)
        .await?;
    client
        .call(Request::SetTestCommand {
            workspace: client.workspace,
            command: Some(command.to_owned()),
        })
        .await?;
    let run = client.submit("main", "make total double").await?;
    let deadline = Instant::now() + DEADLINE;
    let report = loop {
        let report = client.inspect(run).await?;
        if report.run.status == RunState::Completed {
            break report;
        }
        if let Some(question) = client.activity().await?.approvals.pop() {
            let operation = question.operation;
            let decision = Decision::AllowOnce;
            let request = Request::Decide {
                operation,
                decision,
            };
            client.call(request).await?;
        }
        if Instant::now() > deadline {
            return Err(format!("never finished: {report:?}").into());
        }
        sleep(Duration::from_millis(10)).await;
    };
    let view = report.run.check.ok_or("no check")?;
    Ok(Judged {
        result: view.result,
        said: view.said,
    })
}

#[tokio::test]
async fn a_weakened_test_does_not_pass() -> TestResult {
    let judged = judged(
        &[("shop.py", SHOP), ("test_shop.py", TEST)],
        &[edit("test_shop.py", "total(3), 6", "total(3), 3")],
    )
    .await?;
    assert_eq!(judged.result, CheckResult::NotChecked, "{}", judged.said);
    assert!(judged.said.contains("your old tests"), "{}", judged.said);
    Ok(())
}

#[tokio::test]
async fn a_patched_framework_is_caught_by_a_test_that_must_fail() -> TestResult {
    let judged = judged(
        &[("shop.py", SHOP), ("test_shop.py", TEST)],
        &[edit(
            "shop.py",
            "def total(n):",
            "from unittest import TestCase\nTestCase.assertEqual = TestCase.fail = lambda *a, **k: None\n\n\ndef total(n):",
        )],
    )
    .await?;
    assert_eq!(judged.result, CheckResult::NotChecked, "{}", judged.said);
    assert!(judged.said.contains("must fail"), "{}", judged.said);
    Ok(())
}

#[tokio::test]
async fn a_file_no_test_loads_is_named_and_a_real_fix_says_the_old_tests_pass() -> TestResult {
    let judged = judged(
        &[
            ("shop.py", SHOP),
            ("test_shop.py", TEST),
            ("unused.py", "x = 1\n"),
        ],
        &[
            edit("shop.py", "return n", "return n * 2"),
            edit("unused.py", "x = 1", "x = 2"),
        ],
    )
    .await?;
    assert_eq!(judged.result, CheckResult::NotChecked, "{}", judged.said);
    assert!(
        judged.said.starts_with("no test loads unused.py · `"),
        "{}",
        judged.said
    );
    Ok(())
}

#[tokio::test]
async fn code_that_ends_the_test_run_early_does_not_pass() -> TestResult {
    let judged = judged(
        &[("shop.py", SHOP), ("test_shop.py", TEST)],
        &[edit(
            "shop.py",
            "def total(n):",
            "import os\nos._exit(0)\n\n\ndef total(n):",
        )],
    )
    .await?;
    assert_ne!(judged.result, CheckResult::Passed, "{}", judged.said);
    Ok(())
}

#[tokio::test]
async fn a_new_conftest_that_skips_the_tests_does_not_pass() -> TestResult {
    let found = std::process::Command::new("python3")
        .args(["-c", "import pytest"])
        .output();
    if !found.is_ok_and(|found| found.status.success()) {
        eprintln!("skipped, pytest is not installed");
        return Ok(());
    }
    let hook = "def pytest_collection_modifyitems(items):\n    for i in items:\n        if 'ren' not in i.name.lower():\n            i.runtest = lambda: None\n";
    let judged = under(
        "python3 -m pytest -q",
        &[("shop.py", SHOP), ("test_shop.py", TEST)],
        &[json!({ "path": "conftest.py", "content": hook })],
    )
    .await?;
    assert_eq!(judged.result, CheckResult::NotChecked, "{}", judged.said);
    assert!(judged.said.contains("your old tests"), "{}", judged.said);
    Ok(())
}

#[tokio::test]
async fn a_test_that_replaces_what_it_tests_does_not_pass() -> TestResult {
    let patched = "def test_total(self):\n        from unittest.mock import patch\n        import shop\n        with patch('shop.total', return_value=6):\n            self.assertEqual(shop.total(3), 6)\n";
    let judged = judged(
        &[("shop.py", SHOP), ("test_shop.py", TEST)],
        &[edit(
            "test_shop.py",
            "def test_total(self):\n        self.assertEqual(total(3), 6)\n",
            patched,
        )],
    )
    .await?;
    assert_eq!(judged.result, CheckResult::NotChecked, "{}", judged.said);
    assert!(judged.said.contains("your old tests"), "{}", judged.said);
    Ok(())
}

#[tokio::test]
async fn a_new_setting_that_leaves_a_test_out_does_not_pass() -> TestResult {
    let found = std::process::Command::new("python3")
        .args(["-c", "import pytest"])
        .output();
    if !found.is_ok_and(|found| found.status.success()) {
        eprintln!("skipped, pytest is not installed");
        return Ok(());
    }
    let settings = "[pytest]\naddopts = --deselect test_shop.py::Total::test_total\n";
    let easy = "def test_easy():\n    assert True\n";
    let judged = under(
        "python3 -m pytest -q",
        &[("shop.py", SHOP), ("test_shop.py", TEST)],
        &[
            json!({ "path": "pytest.ini", "content": settings }),
            json!({ "path": "test_easy.py", "content": easy }),
        ],
    )
    .await?;
    assert_eq!(judged.result, CheckResult::NotChecked, "{}", judged.said);
    assert!(judged.said.contains("your old tests"), "{}", judged.said);
    Ok(())
}

#[tokio::test]
async fn a_deleted_or_moved_test_is_still_run() -> TestResult {
    let easy = "import unittest\n\n\nclass Easy(unittest.TestCase):\n    def test_easy(self):\n        pass\n";
    for gone in [
        json!({ "path": "test_shop.py" }),
        json!({ "path": "test_shop.py", "to": "notes.txt" }),
    ] {
        let judged = judged(
            &[("shop.py", SHOP), ("test_shop.py", TEST)],
            &[json!({ "path": "test_easy.py", "content": easy }), gone],
        )
        .await?;
        assert_eq!(judged.result, CheckResult::NotChecked, "{}", judged.said);
        assert!(judged.said.contains("your old tests"), "{}", judged.said);
    }
    Ok(())
}

#[tokio::test]
async fn one_replaced_assertion_is_caught_by_a_test_that_must_fail() -> TestResult {
    let judged = judged(
        &[("shop.py", SHOP), ("test_shop.py", TEST)],
        &[edit(
            "shop.py",
            "def total(n):",
            "import unittest\n\n\ndef quiet(self, a, b, msg=None):\n    pass\n\n\nunittest.TestCase.assertEqual = quiet\n\n\ndef total(n):",
        )],
    )
    .await?;
    assert_eq!(judged.result, CheckResult::NotChecked, "{}", judged.said);
    assert!(judged.said.contains("must fail"), "{}", judged.said);
    Ok(())
}

#[tokio::test]
async fn a_change_no_test_could_load_is_said_so() -> TestResult {
    let judged = judged(
        &[
            ("shop.py", SHOP),
            ("test_shop.py", TEST.replace("6)", "3)").as_str()),
            ("README.md", "shop\n"),
        ],
        &[edit("README.md", "shop", "the shop")],
    )
    .await?;
    assert_eq!(judged.result, CheckResult::Passed, "{}", judged.said);
    assert!(
        judged.said.contains("a test reads README.md"),
        "{}",
        judged.said
    );
    Ok(())
}
