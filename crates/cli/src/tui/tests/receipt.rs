use super::*;
use protocol::{
    Basis, CheckResult, CheckView, Cost, DraftFile, DraftState, DraftView, FileChange, Mark,
    ProofView, Receipt, ReceiptItem,
};

fn item(text: &str, mark: Option<Mark>, basis: Basis, skipped: bool) -> ReceiptItem {
    ReceiptItem {
        mark,
        skipped,
        text: text.into(),
        details: vec![format!("why: {text} because")],
        basis,
        quote: (basis == Basis::You).then(|| "with three attempts please".into()),
        source: None,
    }
}

fn view() -> DraftView {
    let file = |path: &str| DraftFile {
        path: path.into(),
        change: FileChange::Modified,
        added: 38,
        removed: 4,
        diff: "+x\n".into(),
        risk: None,
        merged: false,
        conflict: None,
    };
    DraftView {
        state: DraftState::Open,
        task: "add retry to the uploader".into(),
        partial: false,
        continued: false,
        files: vec![
            file("upload.py"),
            file("tests/test_upload.py"),
            file("requirements.txt"),
        ],
        check: Some(Box::new(CheckView {
            command: "python3 -m unittest".into(),
            result: CheckResult::Passed,
            said: "`python3 -m unittest` passed".into(),
            tests_changed: Vec::new(),
            untested: Vec::new(),
            cases: Vec::new(),
            old_only: false,
        })),
        output: None,
        ending: Some(protocol::Ending::Passed),
        verdict: Some("Tests pass: `python3 -m unittest` passed".into()),
        interrupted: None,
        receipt: Box::new(Receipt {
            items: vec![
                item(
                    "removed test test_gives_up",
                    Some(Mark::Risk),
                    Basis::Seen,
                    false,
                ),
                item(
                    "new dependency: tenacity",
                    Some(Mark::Risk),
                    Basis::Seen,
                    false,
                ),
                item("retries 5 times", Some(Mark::Unclear), Basis::Agent, false),
                item("logs each retry", None, Basis::You, false),
                item("keeps the old name", None, Basis::Agent, false),
                item("partial uploads are not handled", None, Basis::Agent, true),
            ],
            noted: true,
            older: 0,
            unread: Vec::new(),
            proofs: vec![
                ProofView {
                    command: "python3 -m unittest".into(),
                    passed: true,
                    current: true,
                    changed: 0,
                    project_changed: false,
                },
                ProofView {
                    command: "ruff format".into(),
                    passed: true,
                    current: false,
                    changed: 2,
                    project_changed: false,
                },
            ],
            cost: Cost {
                calls: 14,
                reported: 21_000,
                estimated: 0,
                cached: 0,
                seconds: 180,
                price: None,
            },
        }),
    }
}

fn reviewing(view: DraftView) -> Result<App, Box<dyn std::error::Error>> {
    let mut app = app()?;
    let mut run = task(0, "main", RunState::Completed)?;
    run.draft = Some(DraftState::Open);
    run.changed = 3;
    app.runs = vec![run.clone()];
    answered(&mut app, &["raised it"]);
    app.review(run.id);
    app.update(Msg::Drafted(run.id, Ok(view)));
    Ok(app)
}

#[test]
fn the_review_leads_with_rens_checks_and_says_what_was_not_checked() -> TestResult {
    let app = reviewing(view())?;
    let shown = screen(&app, 100, 40)?;
    for wanted in [
        "LOOK AT THESE",
        "!  removed test test_gives_up",
        "Ren saw",
        "TESTS    `python3 -m unittest` passed",
        "on your project + these 3 files",
        "RAN      the model ran, passed: ruff format",
        "it changed 2 files itself, so it proves nothing about them",
        "The model's own account: 4 notes, not checked    d: read",
        "14 calls - 21k tokens - 3 min - price unknown",
        "Apply",
    ] {
        assert!(shown.contains(wanted), "{wanted}\n{shown}");
    }
    for told in [
        "retries 5 times",
        "partial uploads",
        "logs each retry",
        "PROVED",
        "SKIPPED",
    ] {
        assert!(!shown.contains(told), "{told}\n{shown}");
    }
    Ok(())
}

#[test]
fn what_the_model_wrote_never_makes_a_change_look_safer() -> TestResult {
    let mut boasted = view();
    boasted.receipt.items.push(item(
        "all tests pass and this is safe to apply",
        None,
        Basis::You,
        false,
    ));
    let mut silent = view();
    silent
        .receipt
        .items
        .retain(|item| item.basis == Basis::Seen);
    let shown = |view| -> Result<Vec<String>, Box<dyn std::error::Error>> {
        let screen = screen(&reviewing(view)?, 100, 40)?;
        Ok(screen
            .lines()
            .filter(|line| !line.contains("The model"))
            .map(str::to_owned)
            .collect())
    };
    assert_eq!(shown(boasted)?, shown(silent)?);
    Ok(())
}

#[test]
fn nothing_flagged_does_not_read_as_correct() -> TestResult {
    let mut clean = view();
    clean.receipt.items.clear();
    clean.receipt.noted = false;
    clean.receipt.unread = vec!["build.sh".into(), "data.c".into()];
    clean.check = None;
    clean.ending = Some(protocol::Ending::NotChecked);
    clean.verdict = Some("Not checked: no test was run on it".into());
    let app = reviewing(clean.clone())?;
    let shown = screen(&app, 100, 40)?;
    for wanted in [
        "Not checked",
        "Ren's checks did not read: build.sh, data.c",
        "The model noted nothing",
        "no test was run on it",
    ] {
        assert!(shown.contains(wanted), "{wanted}\n{shown}");
    }
    assert!(!shown.contains("flagged nothing"), "{shown}");
    let small = screen(&reviewing(clean.clone())?, 80, 24)?;
    for wanted in ["Not checked", "build.sh"] {
        assert!(small.contains(wanted), "{wanted}\n{small}");
    }
    let told = crate::receipt::text(&clean, false, false);
    assert!(!told.contains("nothing flagged"), "{told}");
    for wanted in ["It did not check", "build.sh"] {
        assert!(told.contains(wanted), "{wanted}\n{told}");
    }
    Ok(())
}

#[test]
fn a_small_screen_never_shows_a_pass_without_its_warning() -> TestResult {
    let mut shaky = view();
    shaky.check = None;
    shaky.receipt.proofs[0].project_changed = true;
    shaky.files[2].risk = Some("it is a build file".into());
    shaky.receipt.items[0] = item(
        "removed test test_gives_up",
        Some(Mark::Serious),
        Basis::Seen,
        false,
    );
    let shown = screen(&reviewing(shaky)?, 80, 24)?;
    for wanted in [
        "removed test",
        "may not mean much",
        "your project changed since",
        "on your project + these 3 files",
        "Apply",
    ] {
        assert!(shown.contains(wanted), "{wanted}\n{shown}");
    }
    Ok(())
}

#[test]
fn a_small_screen_keeps_what_needs_a_look_and_the_buttons() -> TestResult {
    let mut risky = view();
    risky.files[2].risk = Some("it is a build file".into());
    let app = reviewing(risky)?;
    let shown = screen(&app, 80, 24)?;
    for wanted in [
        "!  removed test",
        "!  new dependency: tenacity",
        "The model's own account: 4 notes, not checked",
        "requirements.txt: look closely",
        "on your project + these 3 files",
        "COST",
        "Apply",
        "Discard",
    ] {
        assert!(shown.contains(wanted), "{wanted}\n{shown}");
    }
    let tiny = screen(&app, 60, 18)?;
    for wanted in ["!  removed test", "Apply", "Discard"] {
        assert!(tiny.contains(wanted), "{wanted}\n{tiny}");
    }
    Ok(())
}

#[test]
fn picking_and_details_never_choose_a_button() -> TestResult {
    let mut app = reviewing(view())?;
    assert!(press(&mut app, KeyCode::Down).is_empty());
    assert!(press(&mut app, KeyCode::Down).is_empty());
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    press(&mut app, KeyCode::Char('d'));
    let shown = screen(&app, 100, 40)?;
    assert!(
        shown.contains("why: new dependency: tenacity because")
            && !shown.contains("test_gives_up")
            && shown.contains("THE MODEL'S OWN ACCOUNT, NOT CHECKED"),
        "{shown}"
    );
    press(&mut app, KeyCode::Esc);
    let shown = screen(&app, 100, 30)?;
    assert!(shown.contains("LOOK AT THESE"), "{shown}");
    let mut app = reviewing(view())?;
    press(&mut app, KeyCode::Char('d'));
    let shown = screen(&app, 100, 60)?;
    let account = shown.find("THE MODEL'S OWN ACCOUNT").ok_or("no account")?;
    for wanted in [
        "retries 5 times",
        "keeps the old name",
        "skipped: partial uploads are not handled",
        "quotes you",
        "your words: \"with three attempts please\"",
    ] {
        let at = shown.find(wanted).ok_or(wanted)?;
        assert!(at > account, "{wanted}\n{shown}");
    }
    assert!(
        !shown.contains("  you asked") && !shown.contains("agent says"),
        "{shown}"
    );
    Ok(())
}

#[test]
fn the_printed_receipt_keeps_a_check_that_proves_nothing() -> TestResult {
    let mut view = view();
    view.check = Some(Box::new(CheckView {
        command: "python3 -m unittest".into(),
        untested: Vec::new(),
        cases: Vec::new(),
        old_only: false,
        result: CheckResult::NotChecked,
        said: "passes as changed, but fails with your old tests".into(),
        tests_changed: vec!["test_upload.py".into()],
    }));
    view.receipt.proofs.remove(0);
    for markdown in [false, true] {
        let told = crate::receipt::text(&view, false, markdown);
        let warned = told
            .find("passes as changed, but fails with your old tests")
            .ok_or("the warning is missing")?;
        assert!(warned < told.find("ruff format").ok_or("proof")?, "{told}");
        assert!(told.contains("how it is tested: test_upload.py"), "{told}");
    }
    Ok(())
}

#[test]
fn a_serious_item_leads_and_nothing_counts_as_proved() -> TestResult {
    let mut view = view();
    view.receipt.items.insert(
        0,
        item(
            "removed same, which is still called",
            Some(Mark::Serious),
            Basis::Seen,
            false,
        ),
    );
    view.receipt.older = 16;
    view.receipt.proofs[1].command = "python - <<'PY'\nprint(1)\nPY".into();
    view.check = None;
    let told = crate::receipt::text(&view, false, false);
    for wanted in [
        "!! removed same",
        "read the !! items first",
        "THE MODEL'S OWN ACCOUNT, NOT CHECKED",
        "python - <<'PY' …",
        "16 earlier commands ran on older versions of these changes",
    ] {
        assert!(told.contains(wanted), "{wanted}\n{told}");
    }
    assert!(!told.contains("print(1)"), "{told}");
    let mut alone = view.clone();
    alone.files.truncate(1);
    let one = crate::receipt::text(&alone, false, false);
    assert!(one.contains("on your project + this file"), "{one}");
    let account = told.find("THE MODEL'S OWN ACCOUNT").ok_or("account")?;
    assert!(told.find("!! removed same") < Some(account), "{told}");
    assert!(told.find("retries 5 times") > Some(account), "{told}");
    let shown = screen(&reviewing(view)?, 80, 30)?;
    assert!(
        shown.contains("!! removed same") && !shown.contains("PROVED"),
        "{shown}"
    );
    Ok(())
}

#[test]
fn a_small_screen_keeps_both_serious_items_and_the_cost() -> TestResult {
    let mut view = view();
    for text in [
        "removed same, which is still called",
        "removed test test_size",
    ] {
        let serious = item(text, Some(Mark::Serious), Basis::Seen, false);
        view.receipt.items.insert(0, serious);
    }
    view.files[2].risk = Some("it is a build file".into());
    view.receipt.proofs[0].command =
        "python3 -m unittest -q && echo scratch > notes.tmp && echo checked-ok && true".into();
    view.receipt.proofs[0].changed = 1;
    view.check = None;
    let told = crate::receipt::text(&view, false, false);
    assert!(!told.contains("read the !! items first"), "{told}");
    let shown = screen(&reviewing(view)?, 80, 24)?;
    for wanted in [
        "!! removed same, which is still called",
        "!! removed test test_size",
        "RAN      ",
        "COST",
        "Apply",
    ] {
        assert!(shown.contains(wanted), "{wanted}\n{shown}");
    }
    Ok(())
}

#[test]
fn a_waiting_review_is_not_announced_on_itself_and_home_offers_the_changes() -> TestResult {
    let mut app = app()?;
    let mut run = task(0, "main", RunState::Completed)?;
    run.draft = Some(DraftState::Open);
    app.runs = vec![run.clone()];
    answered(&mut app, &["raised it"]);
    app.attention.apply(Some(protocol::ActivityView {
        reviews: vec![run.clone()],
        interrupted: Vec::new(),
        broken: Vec::new(),
        cursor: protocol::EventCursor(1),
        approvals: Vec::new(),
        stopped: Vec::new(),
        items: Vec::new(),
        proposals: 0,
    }));
    let home = screen(&app, 80, 24)?;
    assert!(home.contains("has changes to review"), "{home}");
    app.home = true;
    let lounge = screen(&app, 120, 36)?;
    assert!(lounge.contains("see the changes"), "{lounge}");
    app.home = false;
    app.review(run.id);
    app.update(Msg::Drafted(run.id, Ok(view())));
    let shown = screen(&app, 80, 24)?;
    assert!(!shown.contains("has changes to review"), "{shown}");
    Ok(())
}

#[test]
fn asking_for_changes_writes_to_the_agent_that_made_them() -> TestResult {
    let mut app = app()?;
    let mut run = task(0, "sora", RunState::Completed)?;
    run.draft = Some(DraftState::Open);
    run.changed = 3;
    app.runs = vec![run.clone()];
    answered(&mut app, &["raised it"]);
    app.review(run.id);
    app.update(Msg::Drafted(run.id, Ok(view())));
    assert_eq!(app.selected.as_str(), "main");
    for key in [KeyCode::Right, KeyCode::Right, KeyCode::Right] {
        press(&mut app, key);
    }
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.selected.as_str(), "sora");
    let shown = screen(&app, 100, 30)?;
    assert!(shown.contains("Message @sora"), "{shown}");
    Ok(())
}

#[test]
fn one_step_right_and_enter_only_looks_and_never_changes_anything() -> TestResult {
    let mut conflicted = view();
    conflicted.files[0].conflict = Some("you both changed line 1".into());
    for view in [view(), conflicted] {
        let mut app = reviewing(view)?;
        press(&mut app, KeyCode::Right);
        let effects = press(&mut app, KeyCode::Enter);
        assert!(effects.is_empty(), "{effects:?}");
        let shown = screen(&app, 100, 30)?;
        assert!(
            shown.contains("upload.py") && shown.contains("+x"),
            "{shown}"
        );
    }
    Ok(())
}

#[test]
fn a_partial_apply_says_what_was_written_has_not_been_tested_alone() -> TestResult {
    let mut app = reviewing(view())?;
    let run = app.runs[0].id;
    app.applied(
        run,
        protocol::UndoView {
            undone: vec!["upload.py".into()],
            left: vec![protocol::LeftView {
                path: "store.py".into(),
                why: "you and the task both changed line 46".into(),
            }],
            mixed: Vec::new(),
        },
    );
    let shown = screen(&app, 80, 24)?;
    assert!(
        shown.contains("has not been tested without what was left out"),
        "{shown}"
    );
    Ok(())
}

#[test]
fn keeping_your_lines_says_first_that_the_rest_is_untested_on_its_own() -> TestResult {
    let mut conflicted = view();
    conflicted.files[0].conflict = Some("you both changed line 1".into());
    let app = reviewing(conflicted)?;
    let shown = screen(&app, 80, 30)?;
    assert!(
        shown.contains("Keep mine applies only the other files, untested"),
        "{shown}"
    );
    let mut only = view();
    only.files.truncate(1);
    only.files[0].conflict = Some("you both changed line 1".into());
    let app = reviewing(only)?;
    let shown = screen(&app, 80, 30)?;
    assert!(!shown.contains("applies only the other"), "{shown}");
    Ok(())
}

#[test]
fn the_cases_tried_for_each_part_are_on_the_review() -> TestResult {
    let mut tried = view();
    if let Some(check) = &mut tried.check {
        check.cases = vec!["ttl: refuses zero, refuses text".into()];
    }
    let shown = screen(&reviewing(tried)?, 110, 40)?;
    assert!(
        shown.contains("Tried  ttl: refuses zero, refuses text"),
        "{shown}"
    );
    Ok(())
}

#[test]
fn a_command_that_hides_part_of_its_result_is_not_called_passed() {
    let told = |command: &str, passed: bool| {
        let mut view = view();
        view.check = None;
        view.receipt.proofs.truncate(1);
        view.receipt.proofs[0].command = command.into();
        view.receipt.proofs[0].passed = passed;
        crate::receipt::text(&view, false, false)
    };
    for hidden in [
        "python3 -m unittest 2>&1 | head -50",
        "cd tests; python3 run.py; echo done",
        "cargo test || true",
        "npm test & sleep 5",
        r#"python3 -c "assert f(\"a\")" | tail -3"#,
        r#"pytest -k "not \"slow\"" | tail -5"#,
        "pytest  # don't stop early\necho done",
        "sh -c 'pytest || true'",
        "cd a && bash -lc \"pytest | tail\"",
        "echo \"$(pytest)\"",
        "echo `cargo test`",
        "export OUT=$(pytest)",
        "! pytest",
        "cd tests && ! pytest",
        "bash -ec 'cargo test || true'",
        "bash -euc 'pytest; true'",
        "bash -c -- 'pytest || true'",
        "eval 'pytest || true'",
        "cd a && echo $(cargo test)",
        "local x=$(cargo test)",
        "X=$(cargo test) true",
        "FOO=1 echo $(cargo test)",
        "env echo $(cargo test)",
        "OUT=$(pytest | tail -3)",
        "bash -c \\\n  'cargo test || true'",
        "eval \\\n  'npm test || true'",
        "bash \\\n  -c 'cargo test; true'",
        "timeout 600 bash -o pipefail \\\n  -c 'npm test || true'",
        "find . -name '*.py' -exec python -m py_compile {} \\;",
    ] {
        let told = told(hidden, true);
        assert!(!told.contains("passed"), "{told}");
        assert!(told.contains("only its last part is known"), "{told}");
    }
    for whole in [
        "cd tests && python3 -m unittest 2>&1",
        "grep -q 'a|b;c' app.txt",
        "npm test &> log",
        "echo \\| >&2\n",
        "cargo test -j $(nproc)",
        "grep -q '$(x)' app.txt",
        "sh -c 'cd tests && pytest'",
        "bash run.sh 'a|b'",
        "[ ! -f lock ] && pytest",
        "pytest -k a#b",
        "pytest # not | a pipe; really",
        "# the tests\npytest",
        "export N=$(nproc) && cargo test",
        "export V=$(cat VERSION) && make test",
        "echo \"$(date)\" && cargo test",
        "echo $((1+2)) && make",
        "export N=$(ls | wc -l) && make",
        "cargo test &&\n  cargo clippy",
        "OUT=$(pytest)",
        "cargo test\n# done",
        "cargo test &&\n# lint too\ncargo clippy",
        "bash setup.sh && python -c 'import app; app.check()'",
        "find . -name '*.py' -exec python -m py_compile {} +",
    ] {
        let told = told(whole, true);
        assert!(told.contains("the model ran, passed:"), "{told}");
    }
    assert!(told("make | tee log", false).contains("the model ran, failed:"));
}
