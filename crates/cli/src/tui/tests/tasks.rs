use super::*;

#[test]
fn history_opens_a_finished_task_and_status_is_a_screen() -> TestResult {
    let mut app = app()?;
    let finished = protocol::RunView {
        id: RunId::new(Uuid::from_u128(7)),
        agent: AgentName::try_from("sora".to_owned())?,
        input: "old question".into(),
        status: RunState::Completed,
        result: None,
        error: None,
        created_at: protocol::Timestamp(0),
        parent: None,
        waiting: None,
        changed: 0,
        files: Vec::new(),
        undone: 0,
        ran: Vec::new(),
        web: Vec::new(),
        draft: None,
        repaired: false,
        unmet: false,
        left_out: Vec::new(),
        unshown: false,
        missing: Vec::new(),
        cut: false,
        check: None,
        outdated: false,
        kept: None,
    };
    app.runs = vec![finished.clone()];
    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "activity");
    press(&mut app, KeyCode::Enter);
    assert!(screen(&app, 80, 24)?.contains("old question"));
    let effects = press(&mut app, KeyCode::Enter);
    assert!(matches!(effects.as_slice(), [Effect::Open(id)] if *id == finished.id));
    app.update(Msg::Opened(Ok(report(protocol::RunView {
        result: Some("old answer".into()),
        ..finished
    }))));
    assert!(screen(&app, 80, 24)?.contains("old answer"));
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Esc);

    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "status");
    let effects = press(&mut app, KeyCode::Enter);
    assert!(matches!(effects.as_slice(), [Effect::Status]));
    app.update(Msg::Status(vec!["cpus            4".into()]));
    let shown = screen(&app, 80, 24)?;
    assert!(shown.contains("cpus") && shown.contains("u hide the live usage gauge"));
    let effects = alt(&mut app, 'u');
    assert!(matches!(effects.as_slice(), [Effect::SavePrefs]) && !app.prefs.usage);
    assert!(screen(&app, 80, 24)?.contains("u show the live usage gauge"));
    Ok(())
}

#[test]
fn any_task_is_found_read_and_stopped_without_typing_an_id() -> TestResult {
    let mut app = app()?;
    app.runs = vec![
        task(2, "sora", RunState::Running)?,
        task(1, "main", RunState::Completed)?,
    ];
    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "activity");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "sora working");
    let shown = screen(&app, 80, 24)?;
    assert!(
        shown.contains("job 2") && !shown.contains("job 1"),
        "{shown}"
    );
    let effects = press(&mut app, KeyCode::Enter);
    assert!(matches!(effects.as_slice(), [Effect::Open(id)] if *id == app.runs[0].id));

    let mut record = report(app.runs[0].clone());
    record.steps = vec![protocol::RunStep {
        label: "read_file {\"path\":\"Cargo.toml\"}".into(),
        status: "succeeded".into(),
        why: None,
    }];
    app.update(Msg::Opened(Ok(record.clone())));
    // Plain answer first, then what it did, then the raw record.
    let summary = screen(&app, 100, 30)?;
    assert!(summary.contains("No answer yet.") && !summary.contains("Cargo.toml"));
    press(&mut app, KeyCode::Char('?'));
    assert!(screen(&app, 100, 30)?.contains("ctrl+w ctrl+u"));
    press(&mut app, KeyCode::Esc);
    assert!(screen(&app, 100, 30)?.contains("No answer yet."));
    alt(&mut app, 'd');
    assert!(screen(&app, 100, 30)?.contains("read Cargo.toml"));
    alt(&mut app, 'd');
    assert!(screen(&app, 100, 30)?.contains("attempts 1"));

    // Stopping needs Enter after asking; anything else keeps the task.
    assert!(alt(&mut app, 's').is_empty());
    assert!(screen(&app, 100, 30)?.contains("enter stop"));
    assert!(alt(&mut app, 'y').is_empty());
    alt(&mut app, 's');
    // A newer record must not lose the question, and ctrl+c backs out of it.
    app.update(Msg::Opened(Ok(record)));
    assert!(control(&mut app, 'c').is_empty());
    alt(&mut app, 's');
    let effects = press(&mut app, KeyCode::Enter);
    assert!(matches!(
        effects.as_slice(),
        [Effect::Send(Request::Cancel { run })] if *run == app.runs[0].id
    ));

    // A reply that arrives after the page was closed opens nothing.
    press(&mut app, KeyCode::Esc);
    app.update(Msg::Opened(Ok(report(app.runs[1].clone()))));
    assert!(app.overlay.is_none());
    // Reading a small terminal still shows the keys.
    app.overlay = Some(Overlay::History {
        query: String::new(),
        index: 0,
    });
    press(&mut app, KeyCode::Enter);
    app.update(Msg::Opened(Ok(report(app.runs[0].clone()))));
    assert!(screen(&app, 40, 12)?.contains("s stop"));
    Ok(())
}

#[test]
fn actions_offer_only_what_can_be_done_and_open_from_any_page() -> TestResult {
    let mut app = app()?;
    assert!(app.actions("").iter().all(|(name, _)| *name != "cancel"));
    app.runs = vec![task(1, "main", RunState::Running)?];
    assert!(
        app.actions("stop")
            .iter()
            .any(|(name, _)| *name == "cancel")
    );
    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "settings");
    press(&mut app, KeyCode::Enter);
    control(&mut app, 'k');
    assert!(matches!(app.overlay, Some(Overlay::Palette { .. })));
    assert!(screen(&app, 80, 24)?.contains("type an action, or anything you want to find"));
    Ok(())
}

#[test]
fn reading_older_text_stays_put_while_more_arrives_and_through_a_resize() -> TestResult {
    let mut app = app()?;
    let numbered: String = (0..80).map(|n| format!("- line {n:02}\n")).collect();
    answered(&mut app, &[&numbered]);
    assert!(screen(&app, 90, 30)?.contains("line 79"));
    press(&mut app, KeyCode::PageUp);
    press(&mut app, KeyCode::PageUp);
    let first_line = |shown: &str| {
        let at = shown.find("line ").map_or(0, |at| at + 5);
        shown[at..at + 2].to_owned()
    };
    let before = screen(&app, 90, 30)?;
    assert!(!before.contains("line 79"), "{before}");
    let top = first_line(&before);

    let more = format!("{numbered}- line 80\n- line 81\n");
    answered(&mut app, &[&more, "a newer answer"]);
    let after = screen(&app, 90, 30)?;
    assert_eq!(first_line(&after), top, "{after}");
    assert_eq!(first_line(&screen(&app, 60, 30)?), top);

    // Another view and back.
    press(&mut app, KeyCode::Tab);
    screen(&app, 90, 30)?;
    press(&mut app, KeyCode::BackTab);
    assert_eq!(first_line(&screen(&app, 90, 30)?), top);

    for _ in 0..20 {
        press(&mut app, KeyCode::PageDown);
    }
    assert!(screen(&app, 90, 30)?.contains("a newer answer"));
    assert!(app.reading.anchor.get().is_none(), "back to following");
    Ok(())
}

#[test]
fn answers_and_code_blocks_are_copied_as_written_and_raw_is_a_toggle() -> TestResult {
    let mut app = app()?;
    let answer = "## Run it\n\n```sh\n\tcargo test  \n```\n";
    answered(&mut app, &["older", answer]);
    assert!(!screen(&app, 90, 30)?.contains("## Run it"));
    control(&mut app, 'r');
    assert!(screen(&app, 90, 30)?.contains("## Run it"));
    control(&mut app, 'r');

    control(&mut app, 'y');
    assert!(screen(&app, 90, 30)?.contains("code sh  cargo test"));
    let whole = press(&mut app, KeyCode::Enter);
    assert!(matches!(whole.as_slice(), [Effect::Copy(text)] if text == answer));
    control(&mut app, 'y');
    press(&mut app, KeyCode::Down);
    let code = press(&mut app, KeyCode::Enter);
    assert!(matches!(code.as_slice(), [Effect::Copy(text)] if text == "\tcargo test  \n"));
    Ok(())
}

#[test]
fn a_long_running_task_keeps_only_its_latest_steps() -> TestResult {
    let mut app = app()?;
    answered(&mut app, &["working"]);
    app.conversation[0].run_status = RunState::Running;
    let run = app.conversation[0].run;
    app.runs = vec![task(0, "main", RunState::Running)?];
    for n in 0..1_000 {
        app.update(Msg::Update(
            run,
            Update::Tool {
                call: format!("read file{n}"),
                status: protocol::ToolStatus::Succeeded,
            },
        ));
    }
    let live = app.live.get(&run).ok_or("no live record")?;
    assert_eq!((live.activity.len(), live.earlier), (200, 800));
    assert_eq!(
        live.activity.back().map(String::as_str),
        Some("✓ read file999")
    );
    assert!(screen(&app, 100, 30)?.contains("file999"));
    Ok(())
}

#[test]
fn one_tool_step_opens_without_opening_the_others() -> TestResult {
    let mut app = app()?;
    answered(&mut app, &["done."]);
    app.conversation[0].tools = vec![
        r#"read_file {"path":"first.txt"}"#.into(),
        r#"calculate {"expression":"6*7"}"#.into(),
    ];
    let shown = screen(&app, 140, 36)?;
    assert!(!shown.contains("path: first.txt"), "{shown}");

    control(&mut app, 'o');
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Enter);
    let shown = screen(&app, 140, 36)?;
    assert!(shown.contains("path: first.txt"), "{shown}");
    assert!(!shown.contains("expression: 6*7"), "{shown}");

    type_text(&mut app, "hi");
    assert!(
        screen(&app, 140, 36)?.contains("> hi"),
        "typing leaves the steps"
    );
    Ok(())
}

#[test]
fn a_repair_is_shown_from_the_record_and_a_redone_helper_is_listed_once() -> TestResult {
    let mut app = app()?;
    app.agents.push(agent("mori")?);
    let mut parent = task(0, "main", RunState::Running)?;
    parent.input = "write the guide".into();
    let mut first = task(2, "sora", RunState::Completed)?;
    first.parent = Some(parent.id);
    let mut again = task(3, "sora", RunState::Running)?;
    again.parent = Some(parent.id);
    again.input = first.input.clone();
    again.created_at = protocol::Timestamp(first.created_at.0 + 1);
    app.runs = vec![parent.clone(), first, again.clone()];
    assert_eq!(crate::tui::sidebar::helpers(&app, parent.id), [&again]);

    answered(&mut app, &["working"]);
    app.conversation[0].run = parent.id;
    let step = |label: &str, action| protocol::RepairStep {
        kind: "helper".into(),
        label: label.into(),
        action,
    };
    let report = protocol::RunReport {
        incomplete: None,
        diffs: Vec::new(),
        test_output: None,
        edits: Vec::new(),
        kept: None,
        run: parent,
        attempts: 1,
        recoveries: 0,
        steps: Vec::new(),
        children: vec![again],
        approvals: Vec::new(),
        redone: 1,
        reason: Some("a file it read has changed".into()),
        failures: Vec::new(),
        repairs: vec![protocol::RepairView {
            generation: 1,
            reason: "a file it read has changed".into(),
            from_start: false,
            changed: vec!["storage.txt".into()],
            kept_calls: 5,
            kept_tokens: 900,
            dropped_calls: 3,
            dropped_tokens: 400,
            steps: vec![
                step("@mori: document auth", protocol::StepAction::Kept),
                step("@sora: document storage", protocol::StepAction::Redone),
                step("@mori: document network", protocol::StepAction::Kept),
            ],
        }],
        spent: protocol::Spend::default(),
        objective: None,
    };
    let theme = Theme::detect(app.prefs.theme, true, |_| None);
    let drawn: Vec<String> = crate::tui::execution::tree(&app, &theme, &report, 80)
        .iter()
        .map(ToString::to_string)
        .collect();
    let at = |text: &str| drawn.iter().position(|l| l.contains(text));
    let row = |text: &str| at(text).map(|at| drawn[at].clone()).unwrap_or_default();
    assert!(row("document auth").contains("kept"), "{drawn:?}");
    assert!(
        row("document storage  ").is_empty() && row("document network").contains("kept"),
        "a step kept after a redone one still says kept: {drawn:?}"
    );
    assert!(
        drawn
            .iter()
            .any(|l| l.contains("running again") && l.contains("document storage")),
        "{drawn:?}"
    );
    assert!(
        at("document auth") < at("running again") && at("running again") < at("document network"),
        "steps stay in the order they first ran: {drawn:?}"
    );
    assert!(!drawn.iter().any(|l| l.contains("boundary")), "{drawn:?}");

    app.inspected = Some(Box::new(crate::tui::inspector::Inspected {
        report: Box::new(report),
        context: None,
    }));
    let shown = screen(&app, 140, 36)?;
    assert!(shown.contains("Repairing - storage.txt changed"), "{shown}");
    assert!(shown.contains("running again"), "{shown}");
    Ok(())
}

#[test]
fn runs_lists_by_state_previews_the_chosen_task_and_follows_ctrl_l() -> TestResult {
    let mut app = populated()?;
    let effects = control(&mut app, 'l');
    assert_eq!(app.view, View::Runs);
    let shown_run = app.conversation[0].run;
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Open(run) if *run == shown_run)),
        "{effects:?}"
    );
    app.update(Msg::Opened(Ok(report(app.runs[0].clone()))));
    assert!(matches!(&app.overlay, Some(Overlay::Task(page)) if page.report.run.id == shown_run));
    press(&mut app, KeyCode::Esc);
    assert_eq!((app.view, app.overlay.is_none()), (View::Runs, true));

    let listed = screen(&app, 140, 36)?;
    let at = |text: &str| listed.find(text);
    assert!(
        at("WORKING") < at("EARLIER") && at("EARLIER") < at("job 3"),
        "{listed}"
    );
    press(&mut app, KeyCode::Down);
    let asked = press(&mut app, KeyCode::Down);
    let chosen = app.runs[2].id;
    assert!(
        asked
            .iter()
            .any(|e| matches!(e, Effect::Open(run) if *run == chosen)),
        "{asked:?}"
    );
    app.update(Msg::Opened(Ok(report(app.runs[2].clone()))));
    assert!(app.overlay.is_none(), "a preview takes no focus");
    let preview = screen(&app, 140, 36)?;
    assert!(preview.contains("enter opens this task"), "{preview}");
    assert!(alt(&mut app, 's').is_empty(), "finished");
    press(&mut app, KeyCode::Char('/'));
    assert!(matches!(app.overlay, Some(Overlay::History { .. })));
    Ok(())
}

#[test]
fn the_task_list_says_which_work_was_redone_or_has_gone_stale() -> TestResult {
    let mut app = app()?;
    let run = |n: u128, repaired, outdated| protocol::RunView {
        id: RunId::new(Uuid::from_u128(n)),
        agent: AgentName::main(),
        input: format!("job {n}"),
        status: RunState::Completed,
        result: None,
        error: None,
        created_at: protocol::Timestamp(0),
        parent: None,
        waiting: None,
        changed: 0,
        files: Vec::new(),
        undone: 0,
        ran: Vec::new(),
        web: Vec::new(),
        draft: None,
        repaired,
        unmet: false,
        left_out: Vec::new(),
        unshown: false,
        missing: Vec::new(),
        cut: false,
        check: None,
        outdated,
        kept: None,
    };
    app.runs = vec![
        run(1, true, false),
        run(2, false, true),
        run(3, false, false),
    ];
    app.show(View::Runs);
    let shown = screen(&app, 120, 30)?;
    assert!(shown.contains("redone  @main"), "{shown}");
    assert!(shown.contains("out of date?  @main"), "{shown}");
    Ok(())
}

#[test]
fn a_task_page_passes_the_everyday_keys_through() -> TestResult {
    let mut app = app()?;
    let run = protocol::RunView {
        id: RunId::new(Uuid::from_u128(1)),
        agent: AgentName::main(),
        input: "job".to_owned(),
        status: RunState::Completed,
        result: Some("page answer\n\n```sh\nmake ship\n```".to_owned()),
        error: None,
        created_at: protocol::Timestamp(0),
        parent: None,
        waiting: None,
        changed: 0,
        files: Vec::new(),
        undone: 0,
        ran: Vec::new(),
        web: Vec::new(),
        draft: None,
        repaired: false,
        unmet: false,
        left_out: Vec::new(),
        unshown: false,
        missing: Vec::new(),
        cut: false,
        check: None,
        outdated: false,
        kept: None,
    };
    app.update(Msg::Opened(Ok(report(run.clone()))));
    app.overlay = Some(Overlay::Task(crate::tui::tasks::TaskPage::new(report(run))));

    control(&mut app, 'r');
    assert!(app.raw && matches!(app.overlay, Some(Overlay::Task(_))));

    control(&mut app, 'y');
    assert!(matches!(app.overlay, Some(Overlay::Copy { .. })));
    let copied = press(&mut app, KeyCode::Enter);
    assert!(
        matches!(&copied[..], [Effect::Copy(text)] if text.starts_with("page answer")),
        "{copied:?}"
    );
    assert!(matches!(app.overlay, Some(Overlay::Task(_))));
    control(&mut app, 'y');
    press(&mut app, KeyCode::Esc);
    assert!(matches!(app.overlay, Some(Overlay::Task(_))));

    let before = app.view;
    press(&mut app, KeyCode::Tab);
    assert!(app.overlay.is_none() && app.view != before);
    Ok(())
}

#[test]
fn each_answer_offers_to_be_kept_and_one_key_redoes_a_changed_one() -> TestResult {
    let mut app = app()?;
    answered(&mut app, &["first answer", "second answer"]);
    app.runs = vec![
        task(0, "main", RunState::Completed)?,
        task(1, "main", RunState::Completed)?,
    ];
    for turn in &mut app.conversation {
        turn.tools = vec![r#"read_file {"path":"a.txt"}"#.into()];
    }
    let shown = screen(&app, 80, 24)?;
    assert_eq!(
        shown.matches("Tell me if this changes").count(),
        1,
        "{shown}"
    );
    let last = RunId::new(Uuid::from_u128(1));
    assert!(
        press(&mut app, KeyCode::Enter).is_empty(),
        "nothing by chance"
    );
    press(&mut app, KeyCode::Right);
    let kept = press(&mut app, KeyCode::Enter);
    assert!(matches!(kept.as_slice(), [Effect::Keep(_, run)] if *run == last));

    app.runs[1].kept = Some(protocol::Holding::Holds);
    let shown = screen(&app, 80, 24)?;
    assert!(shown.contains("Watching") && shown.contains("quotes unchanged"));
    assert!(press(&mut app, KeyCode::Enter).is_empty());

    app.runs[1].kept = Some(protocol::Holding::Broken);
    let shown = screen(&app, 80, 24)?;
    assert!(
        shown.contains("no longer true") && shown.contains("Check again"),
        "{shown}"
    );
    let again = press(&mut app, KeyCode::Enter);
    assert!(matches!(again.as_slice(), [Effect::Again(_, run)] if *run == last));

    app.update(Msg::Again(
        last,
        Ok(vec![protocol::KeptView {
            run: last,
            agent: AgentName::main(),
            input: "job 1".to_owned(),
            holding: protocol::Holding::Broken,
            items: vec![protocol::KeptItem {
                id: "1".to_owned(),
                text: "the port is 80".to_owned(),
                holding: protocol::Holding::Broken,
                changed: Vec::new(),
                quote: None,
                by: Vec::new(),
            }],
            checked_at: Timestamp(0),
            unwatched: false,
            auto: false,
            blocked: None,
            unread: None,
        }]),
    ));
    assert!(app.overlay.is_none(), "one question is not a bigger job");
    let goal = app.composer.to_owned();
    assert!(
        goal.starts_with("job 1") && goal.ends_with("the port is 80"),
        "{goal}"
    );

    app.composer.clear();
    app.runs[1].kept = Some(protocol::Holding::Changed);
    app.update(Msg::Again(
        last,
        Ok(vec![protocol::KeptView {
            run: last,
            agent: AgentName::main(),
            input: "job 1".to_owned(),
            holding: protocol::Holding::Changed,
            items: vec![protocol::KeptItem {
                id: "answer".to_owned(),
                text: "job 1".to_owned(),
                holding: protocol::Holding::Changed,
                changed: vec!["note.txt".to_owned()],
                quote: None,
                by: Vec::new(),
            }],
            checked_at: Timestamp(0),
            unwatched: false,
            auto: false,
            blocked: None,
            unread: None,
        }]),
    ));
    assert!(app.overlay.is_none(), "one question is not a bigger job");
    let goal = app.composer.to_owned();
    assert_eq!(goal, "job 1", "the question is asked once, with no claim");
    Ok(())
}

#[test]
fn a_goal_not_all_done_is_named_and_what_ran_is_said() -> TestResult {
    let mut app = app()?;
    let mut goal = task(1, "main", RunState::Completed)?;
    for unmet in [true, false] {
        goal.unmet = unmet;
        app.runs = vec![goal.clone()];
        app.overlay = Some(Overlay::History {
            query: String::new(),
            index: 0,
        });
        press(&mut app, KeyCode::Enter);
        app.update(Msg::Opened(Ok(report(goal.clone()))));
        let shown = screen(&app, 100, 30)?;
        assert_eq!(shown.contains("not finished"), unmet, "{shown}");
    }
    app.overlay = None;
    app.runs = vec![task(0, "main", RunState::Completed)?];
    answered(&mut app, &["All tests passed."]);
    let shown = screen(&app, 100, 30)?;
    assert!(shown.contains("All tests passed."), "{shown}");
    assert!(shown.contains("Ran nothing"), "{shown}");
    Ok(())
}

#[test]
fn home_never_ticks_work_that_is_not_working_or_not_checked() -> TestResult {
    let mut app = app()?;
    for (unmet, unshown, changed) in [
        (true, false, 1),
        (false, true, 0),
        (false, false, 1),
        (false, false, 0),
    ] {
        let mut run = task(1, "main", RunState::Completed)?;
        (run.unmet, run.unshown, run.changed) = (unmet, unshown, changed);
        app.runs = vec![run];
        let ticked = !unmet && !unshown && changed == 0;
        for view in [View::Work, View::Team] {
            app.show(view);
            let shown = screen(&app, 100, 40)?;
            let lines: Vec<&str> = shown.lines().filter(|l| l.contains("job 1")).collect();
            assert!(!lines.is_empty(), "{view:?}\n{shown}");
            let marked = lines.iter().any(|line| line.contains("+ "));
            assert_eq!(marked, ticked, "{view:?} {lines:?}");
        }
    }
    Ok(())
}

#[test]
fn a_task_page_keeps_the_warnings_the_chat_shows() -> TestResult {
    let mut app = app()?;
    let mut run = task(1, "main", RunState::Completed)?;
    run.result = Some("All tests passed.".to_owned());
    run.changed = 1;
    run.check = Some(Box::new(protocol::CheckView {
        command: "make test".to_owned(),
        result: protocol::CheckResult::NotChecked,
        said: "`make test` ran no tests".to_owned(),
        tests_changed: Vec::new(),
        untested: Vec::new(),
        cases: Vec::new(),
        old_only: false,
    }));
    let mut failed = run.clone();
    failed.status = RunState::Failed;
    failed.result = None;
    for (run, wanted) in [
        (
            run.clone(),
            &["Ran nothing", "`make test` ran no tests"][..],
        ),
        (failed, &["did not finish", "`make test` ran no tests"][..]),
    ] {
        app.runs = vec![run.clone()];
        app.show(View::Work);
        app.overlay = Some(Overlay::History {
            query: String::new(),
            index: 0,
        });
        press(&mut app, KeyCode::Enter);
        app.update(Msg::Opened(Ok(report(run))));
        let shown = screen(&app, 160, 40)?;
        for text in wanted {
            assert!(shown.contains(text), "{text}\n{shown}");
        }
    }
    Ok(())
}

#[test]
fn a_task_with_parts_missing_can_be_continued_from_its_page() -> TestResult {
    for (missing, offered) in [(vec!["add tests".to_owned()], true), (Vec::new(), false)] {
        let mut app = app()?;
        let mut run = task(1, "main", RunState::Completed)?;
        run.missing = missing;
        app.runs = vec![run.clone()];
        app.show(View::Work);
        app.overlay = Some(Overlay::History {
            query: String::new(),
            index: 0,
        });
        press(&mut app, KeyCode::Enter);
        app.update(Msg::Opened(Ok(report(run))));
        let shown = screen(&app, 160, 40)?;
        assert_eq!(shown.contains("u continue"), offered, "{shown}");
    }
    Ok(())
}

#[test]
fn ctrl_c_never_stops_a_task_that_is_not_the_one_in_view() -> TestResult {
    let mut app = app()?;
    app.runs = vec![
        task(0, "main", RunState::Completed)?,
        task(1, "main", RunState::Running)?,
    ];
    for view in [View::Runs, View::Memory, View::Team] {
        app.show(view);
        for index in 0..2 {
            app.run_index = index;
            let effects = control(&mut app, 'c');
            assert!(
                !effects
                    .iter()
                    .any(|e| matches!(e, Effect::Send(Request::Cancel { .. }))),
                "{view:?} {index}"
            );
        }
    }
    app.show(View::Work);
    assert!(
        control(&mut app, 'c')
            .iter()
            .any(|e| matches!(e, Effect::Send(Request::Cancel { .. })))
    );
    Ok(())
}

#[test]
fn ctrl_c_stops_the_task_at_work_and_not_the_one_waiting_its_turn() -> TestResult {
    let mut app = app()?;
    let mut allowed = task(0, "main", RunState::Running)?;
    allowed.waiting = Some("next, after this agent's other task".to_owned());
    let working = task(1, "main", RunState::Running)?;
    let expected = working.id;
    for runs in [
        vec![working.clone(), allowed.clone()],
        vec![allowed, working],
    ] {
        app.runs = runs;
        let effects = control(&mut app, 'c');
        assert!(matches!(
            effects[..],
            [Effect::Send(Request::Cancel { run })] if run == expected
        ));
    }
    Ok(())
}

#[test]
fn a_task_page_beside_the_list_still_opens_what_needs_you() -> TestResult {
    let mut app = app()?;
    let done = task(1, "main", RunState::Completed)?;
    app.attention.apply(Some(protocol::ActivityView {
        reviews: vec![done.clone()],
        interrupted: Vec::new(),
        broken: Vec::new(),
        stopped: Vec::new(),
        proposals: 0,
        cursor: protocol::EventCursor(5),
        approvals: Vec::new(),
        items: Vec::new(),
    }));
    app.runs = vec![done.clone()];
    app.view = View::Runs;
    app.overlay = Some(Overlay::Task(crate::tui::tasks::TaskPage::new(report(
        done,
    ))));
    let shown = screen(&app, 110, 30)?;
    assert!(!shown.contains("enter open"), "{shown}");
    let effects = control(&mut app, 'a');
    assert!(
        matches!(&effects[..], [Effect::Draft(_)]),
        "{effects:?}\n{shown}"
    );
    Ok(())
}

#[test]
fn a_change_ren_was_stopped_half_way_through_is_on_home() -> TestResult {
    let mut app = app()?;
    let left = task(1, "main", RunState::Completed)?;
    app.runs = vec![left.clone()];
    app.attention.apply(Some(protocol::ActivityView {
        reviews: Vec::new(),
        interrupted: vec![left],
        broken: Vec::new(),
        stopped: Vec::new(),
        proposals: 0,
        cursor: protocol::EventCursor(5),
        approvals: Vec::new(),
        items: Vec::new(),
    }));
    app.show(View::Work);
    let shown = screen(&app, 110, 30)?;
    let banner = "@main stopped half way through a change - ctrl+a";
    assert!(shown.contains(banner), "{shown}");
    app.home = true;
    let shown = screen(&app, 110, 40)?;
    let listed = "stopped half way through a change:";
    assert!(shown.contains(listed), "{shown}");
    Ok(())
}
