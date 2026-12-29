use super::*;

#[test]
fn renders_draft_memory_offline_and_sanitizes_output() -> TestResult {
    let mut app = app()?;
    let empty = screen(&app, 80, 24)?;
    assert!(empty.contains("what are we working on?") && empty.contains("mock (not a live model)"));

    let run = RunId::new(Uuid::from_u128(1));
    app.update(Msg::Snapshot(Ok(Box::new(Snapshot {
        workspace: None,
        activity: None,
        agent: AgentName::main(),
        agents: app.agents.clone(),
        runs: vec![protocol::RunView {
            goal: false,
            left_out: Vec::new(),
            unshown: false,
            cut: false,
            check: None,
            id: run,
            agent: AgentName::main(),
            input: "q".into(),
            status: RunState::Running,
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
            outdated: false,
            kept: None,
        }],
        conversation: Some(vec![MessageView {
            run,
            run_status: RunState::Running,
            role: Role::User,
            content: "evil \u{1b}[2J text".into(),
            report: None,
            tools: Vec::new(),
            failed: Vec::new(),
            unfinished: Vec::new(),
            incomplete: false,
        }]),
    }))));
    app.update(Msg::Update(
        run,
        Update::Draft {
            text: "half an answer".into(),
        },
    ));
    let shown = screen(&app, 80, 24)?;
    assert!(shown.contains("not finished yet") && shown.contains("half an answer"));
    assert!(!shown.contains('\u{1b}'));
    let cancel = control(&mut app, 'c');
    assert!(matches!(
        cancel.as_slice(),
        [Effect::Send(Request::Cancel { .. })]
    ));

    app.offline = true;
    assert!(screen(&app, 80, 24)?.contains("lost touch"));
    app.view = View::Memory;
    assert!(screen(&app, 80, 24)?.contains("looking it up"));
    // Tiny terminals must not panic.
    app.onboard();
    screen(&app, 20, 6)?;
    screen(&app, 4, 2)?;
    Ok(())
}

#[test]
fn essential_controls_stay_visible_at_every_size() -> TestResult {
    let mut app = app()?;
    for (width, height) in [(120, 40), (80, 24), (60, 18), (44, 14), (34, 10), (30, 8)] {
        let shown = screen(&app, width, height)?;
        for expected in ["work", "@main", "Message"] {
            assert!(
                shown.contains(expected),
                "{width}x{height} {expected}\n{shown}"
            );
        }
    }
    app.composer = "one\ntwo\nthree".into();
    assert!(screen(&app, 40, 12)?.contains("three"));
    app.view = View::Team;
    app.team_index = 2;
    assert!(screen(&app, 40, 12)?.contains("+ new agent"));
    app.onboard();
    let small = screen(&app, 40, 12)?;
    assert!(
        small.contains("Explore first") && small.contains("enter"),
        "{small}"
    );
    Ok(())
}

#[test]
fn screens_use_the_whole_terminal() -> TestResult {
    let mut app = app()?;
    for (width, height) in [(80, 24), (120, 40), (160, 50), (300, 70)] {
        for setup in [false, true] {
            if setup {
                app.onboard();
            } else {
                app.overlay = None;
            }
            let shown = screen(&app, width, height)?;
            let rows: Vec<&str> = shown.lines().collect();
            // The header reaches the right edge and the footer sits on the last row.
            let header = rows
                .iter()
                .find(|r| r.contains("ren."))
                .ok_or("no header")?;
            let used = header.trim_end().chars().count();
            assert!(used + 5 >= usize::from(width), "{width}x{height}\n{shown}");
            let last = rows.last().ok_or("no rows")?;
            assert!(!last.trim().is_empty(), "{width}x{height}\n{shown}");
        }
    }
    Ok(())
}

#[test]
fn menus_and_settings_stay_usable_on_a_tiny_terminal() -> TestResult {
    let mut app = app()?;
    control(&mut app, 'k');
    assert!(screen(&app, 30, 9)?.contains("new "));
    type_text(&mut app, "settings");
    press(&mut app, KeyCode::Enter);
    for _ in 0..7 {
        press(&mut app, KeyCode::Down);
    }
    let shown = screen(&app, 30, 9)?;
    assert!(shown.contains("animations"), "{shown}");
    Ok(())
}

/// `cargo test --release -p cli redraw_cost -- --ignored --nocapture`
#[test]
#[ignore = "benchmark"]
fn redraw_cost() -> TestResult {
    let mut app = app()?;
    // As much conversation as the daemon will ever send, with no two blocks alike.
    let plain: Vec<String> = (0..50)
        .map(|n| {
            (0..380)
                .map(|l| format!("- answer {n} line {l}\n"))
                .collect()
        })
        .collect();
    let rich: Vec<String> = (0..50)
        .map(|n| {
            (0..30)
                .map(|p| {
                    format!(
                        "## part {n}.{p}\n\nsome **words** and `code` here\n\n- one\n- two\n\n\
                         ```rust\nlet x = {n}{p}; // y\n```\n\n"
                    )
                })
                .collect()
        })
        .collect();
    for (name, contents) in [("plain", plain), ("markdown", rich)] {
        let contents: Vec<&str> = contents.iter().map(String::as_str).collect();
        answered(&mut app, &contents);
        let theme = Theme::detect(app.prefs.theme, false, |_| None);
        let mut terminal = Terminal::new(TestBackend::new(120, 40))?;
        let mut time = |app: &App| -> Result<_, Box<dyn std::error::Error>> {
            let start = std::time::Instant::now();
            theme.next_frame();
            terminal.draw(|frame| draw(app, &theme, frame))?;
            Ok(start.elapsed())
        };
        let cold = time(&app)?;
        let mut warm = std::time::Duration::ZERO;
        for _ in 0..50 {
            warm += time(&app)?;
        }
        let held = theme.cache.borrow().held();
        println!(
            "{name:<9} first draw {cold:?}  later {:?}  cached lines {held}",
            warm / 50
        );
        assert!(warm / 50 < std::time::Duration::from_millis(20));
    }

    app.conversation.truncate(1);
    app.conversation[0].run_status = RunState::Running;
    let run = app.conversation[0].run;
    let theme = Theme::detect(app.prefs.theme, false, |_| None);
    let mut terminal = Terminal::new(TestBackend::new(120, 40))?;
    let start = std::time::Instant::now();
    for n in 0..2_000 {
        let text = if n % 40 == 39 { "end.\n\n" } else { "word " };
        app.update(Msg::Update(run, Update::Draft { text: text.into() }));
        theme.next_frame();
        terminal.draw(|frame| draw(&app, &theme, frame))?;
    }
    let held = theme.cache.borrow().held();
    println!(
        "stream    per token {:?}  cached lines {held}",
        start.elapsed() / 2_000
    );

    app.conversation.clear();
    app.show(View::Team);
    for count in [1, 10, 100, 1_000] {
        app.agents = (0..count)
            .map(|n| agent(&format!("a{n}")))
            .collect::<Result<_, _>>()?;
        let start = std::time::Instant::now();
        for _ in 0..100 {
            theme.next_frame();
            terminal.draw(|frame| draw(&app, &theme, frame))?;
        }
        println!("team      {count:>4} agents {:?}", start.elapsed() / 100);
    }

    app.show(View::Work);
    answered(&mut app, &["a short answer"]);
    let mut wide = Terminal::new(TestBackend::new(140, 40))?;
    for count in [3, 1_000] {
        app.agents = (0..count)
            .map(|n| agent(&format!("a{n}")))
            .collect::<Result<_, _>>()?;
        wide.draw(|frame| draw(&app, &theme, frame))?;
        let start = std::time::Instant::now();
        for _ in 0..100 {
            theme.next_frame();
            wide.draw(|frame| draw(&app, &theme, frame))?;
        }
        println!("work+list {count:>4} agents {:?}", start.elapsed() / 100);
    }
    Ok(())
}

#[test]
fn every_size_draws_with_many_agents_helpers_wide_text_and_the_gauge_on() -> TestResult {
    let mut app = app()?;
    app.prefs.usage = true;
    app.agents.extend(
        (0..30)
            .map(|n| agent(&format!("worker{n}")))
            .collect::<Result<Vec<_>, _>>()?,
    );
    let mut parent = task(1, "worker1", RunState::Running)?;
    parent.input = "調査 🦀 e\u{301}e\u{301} ".repeat(40);
    let mut helper = task(2, "worker2", RunState::Waiting)?;
    helper.parent = Some(parent.id);
    helper.input = "\u{1b}[31mred\u{1b}]52;c;AAAA\u{7} 😀😀😀".into();
    app.runs = vec![parent, helper];
    answered(
        &mut app,
        &["日本語の答え 🦀 with\u{200d}joiners and \u{1b}[2J escapes\n\n```rust\nlet x = 1;\n```"],
    );
    for width in (1..=170).step_by(3) {
        for height in (1..=60).step_by(3) {
            let shown = screen(&app, width, height)?;
            assert!(!shown.contains('\u{1b}'), "{width}x{height}");
        }
    }
    Ok(())
}

#[test]
fn every_screen_fits_every_size_with_awkward_text() -> TestResult {
    let mut app = populated()?;
    let plain = Theme::detect(app.prefs.theme, true, |_| None);
    let fancy = unicode(&app);
    let sizes = [
        (1, 1),
        (20, 6),
        (40, 12),
        (76, 24),
        (112, 36),
        (160, 44),
        (250, 66),
    ];
    let check = |app: &App| -> TestResult {
        for theme in [&plain, &fancy] {
            for (width, height) in sizes {
                let shown = drawn(app, theme, width, height)?;
                assert!(!shown.contains('\u{1b}'), "{width}x{height}\n{shown}");
            }
        }
        Ok(())
    };
    for view in [View::Work, View::Memory, View::Team, View::Runs] {
        app.show(view);
        check(&app)?;
    }
    let finished = app.runs[2].clone();
    app.show(View::Runs);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    app.update(Msg::Opened(Ok(report(finished))));
    assert!(matches!(app.overlay, Some(Overlay::Task(_))));
    check(&app)?;
    for overlay in [
        Overlay::Help(0),
        Overlay::Question(protocol::OperationId::new(Uuid::nil()), 0),
        Overlay::Settings { index: 0 },
        Overlay::History {
            query: String::new(),
            index: 1,
        },
    ] {
        app.overlay = Some(overlay);
        check(&app)?;
    }
    app.overlay = None;
    app.runs.clear();
    app.conversation.clear();
    for view in [View::Work, View::Memory, View::Team, View::Runs] {
        app.show(view);
        check(&app)?;
    }
    Ok(())
}

#[test]
fn three_tabs_cycle_and_keep_drafts_and_selections() -> TestResult {
    let mut app = populated()?;
    type_text(&mut app, "half a thought");
    for expected in [View::Memory, View::Runs, View::Work] {
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.view, expected);
    }
    press(&mut app, KeyCode::BackTab);
    assert_eq!(app.view, View::Runs);
    press(&mut app, KeyCode::Down);
    for (width, height) in [(40, 12), (250, 66)] {
        screen(&app, width, height)?;
    }
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::BackTab);
    assert_eq!(app.run_index, 1);
    app.show(View::Work);
    assert_eq!(app.composer, "half a thought");
    Ok(())
}

#[test]
fn stillness_and_low_memory_stop_sampling_and_an_unchanged_reading_is_not_redrawn() -> TestResult {
    let mut app = populated()?;
    app.prefs.rail = true;
    screen(&app, 140, 36)?;
    assert!(app.pulsing());
    app.pet.still = true;
    assert!(!app.pulsing());
    app.pet.still = false;
    app.pet.strained = true;
    assert!(!app.pulsing() && app.sample_usage().is_none());
    app.pet.strained = false;
    assert!(app.sample_usage().is_some());

    let now = std::time::Instant::now();
    let sample = |seconds| {
        Msg::Usage(Ok(crate::tui::usage::Sampled {
            pid: 9,
            tui: crate::tui::usage::Reading {
                ticks: 0,
                rss_kb: 2048,
                at: now + std::time::Duration::from_secs(seconds),
            },
            daemon: None,
        }))
    };
    app.update(sample(0));
    assert!(!app.quiet, "the first numbers are new");
    let mut settled = false;
    for n in 1..80 {
        app.update(sample(n * 2));
        settled |= app.quiet;
    }
    assert!(settled, "a flat reading changes nothing on screen");
    Ok(())
}

#[test]
fn the_budget_card_and_an_objective_page_fit_every_size_and_say_what_they_mean() -> TestResult {
    let mut app = populated()?;
    let plain = Theme::detect(app.prefs.theme, true, |_| None);
    let fancy = unicode(&app);
    let goal = "audit every module ✨ and list exports 名前 ".repeat(6);
    app.overlay = Some(Overlay::Goal {
        goal: goal.clone(),
        preset: 1,
        review: true,
        direct: true,
    });
    for theme in [&plain, &fancy] {
        for (width, height) in [(1, 1), (20, 6), (40, 12), (76, 24), (160, 44)] {
            let shown = drawn(&app, theme, width, height)?;
            assert!(!shown.contains('\u{1b}'), "{width}x{height}\n{shown}");
        }
    }
    let shown = drawn(&app, &plain, 120, 40)?;
    assert!(shown.contains("another agent checks the result"), "{shown}");
    assert!(shown.contains("enter start"), "{shown}");

    let run = app.runs[2].clone();
    let mut opened = report(run.clone());
    opened.objective = Some(protocol::ObjectiveView {
        run: run.id,
        goal,
        revision: 2,
        goal_revision: 2,
        history: vec!["revision 2: you changed r1".to_owned()],
        budget: protocol::Preset::Standard.budget(&protocol::ModelSettings::Mock {
            script: "/s".into(),
        }),
        spent: protocol::Spent {
            tokens: 120_000,
            cached_tokens: 80_000,
            uncertain_tokens: 4_096,
            calls: 14,
            active_secs: 600,
            ..protocol::Spent::default()
        },
        stop: Some(protocol::ObjectiveStop::Stalled),
        stop_detail: Some("stopped: the last 6 model turns found nothing new".to_owned()),
        requirements: vec![protocol::RequirementView {
            reviewed: false,
            id: "r1".to_owned(),
            text: "every module listed".to_owned(),
            state: protocol::RequirementState::Done,
            support: Some(protocol::Support::Evidenced),
            evidence: vec!["c4".to_owned()],
            note: None,
            revision: 1,
            check: None,
            tied: false,
            removed: false,
            after: vec!["r0".to_owned()],
            waits: Vec::new(),
            assignee: None,
        }],
        helpers: Vec::new(),
        confirmed: false,
        models: Vec::new(),
        review: Some("supported by c4".to_owned()),
    });
    if let Some(view) = &opened.objective {
        let mut waiting = run.clone();
        waiting.status = protocol::state::RunState::Waiting;
        let lines = crate::tui::objective::lines(view, &waiting, &plain, 40);
        assert!(lines.iter().all(|line| line.width() <= 40), "{lines:?}");
        let mut direct = view.clone();
        direct.budget.edits = true;
        let text = |view| {
            let lines = crate::tui::objective::lines(view, &waiting, &plain, 80);
            format!("{lines:?}")
        };
        assert!(!text(view).contains("without review"), "{}", text(view));
        assert!(
            text(&direct).contains("without review"),
            "{}",
            text(&direct)
        );
    }
    app.overlay = Some(Overlay::Task(crate::tui::tasks::TaskPage::new(opened)));
    for theme in [&plain, &fancy] {
        for (width, height) in [(1, 1), (20, 6), (40, 12), (76, 24), (160, 44)] {
            let shown = drawn(&app, theme, width, height)?;
            assert!(!shown.contains('\u{1b}'), "{width}x{height}\n{shown}");
        }
    }
    let shown = drawn(&app, &plain, 120, 60)?;
    assert!(
        shown.contains("changed  revision 2: you changed r1"),
        "{shown}"
    );
    for expected in [
        "found nothing new",
        "earlier goal",
        "advice, not proof",
        "read and wrote about",
    ] {
        assert!(shown.contains(expected), "{expected}\n{shown}");
    }
    assert!(!shown.contains("cost"), "{shown}");
    Ok(())
}

#[test]
fn help_and_status_scroll_on_a_small_screen_and_say_there_is_more() -> TestResult {
    let mut app = populated()?;
    for open in [
        Overlay::Help(0),
        Overlay::Status((1..40).map(|n| format!("line {n}")).collect(), 0),
    ] {
        app.overlay = Some(open);
        let top = screen(&app, 40, 14)?;
        assert!(top.contains("more below"), "{top}");
        for _ in 0..80 {
            press(&mut app, KeyCode::Down);
        }
        let end = screen(&app, 40, 14)?;
        assert!(!end.contains("more below"), "{end}");
        assert!(end.contains("ctrl+d") || end.contains("line 39"), "{end}");
        press(&mut app, KeyCode::PageUp);
        assert!(app.overlay.is_some(), "scrolling closed it");
        press(&mut app, KeyCode::Esc);
        assert!(app.overlay.is_none());
    }
    Ok(())
}

#[test]
fn a_goal_card_that_does_not_fit_still_says_how_to_start() -> TestResult {
    let mut app = populated()?;
    app.overlay = Some(Overlay::Goal {
        goal: "check every log line".to_owned(),
        preset: 0,
        review: false,
        direct: false,
    });
    for (width, height) in [(40, 14), (60, 16), (100, 30)] {
        let shown = screen(&app, width, height)?;
        assert!(shown.contains("enter start"), "{width}x{height}\n{shown}");
        assert!(
            shown.contains("page. Runs") || !shown.contains("plans the work"),
            "a sentence is cut off\n{shown}"
        );
    }
    Ok(())
}

#[test]
fn a_step_already_in_the_conversation_is_not_listed_a_second_time() -> TestResult {
    let mut app = app()?;
    let run = RunId::new(Uuid::from_u128(1));
    let call = r#"read_file {"path":"note.txt"}"#;
    answered(&mut app, &["", ""]);
    app.conversation.truncate(2);
    app.conversation.remove(0);
    app.conversation[0].run_status = RunState::Running;
    app.conversation[0].tools = vec![call.to_owned()];
    app.runs = vec![task(1, "main", RunState::Running)?];
    for _ in 0..2 {
        app.update(Msg::Update(
            run,
            Update::Tool {
                call: call.to_owned(),
                status: protocol::ToolStatus::Succeeded,
            },
        ));
    }
    let shown = screen(&app, 80, 24)?;
    assert_eq!(shown.matches("read note.txt").count(), 2, "{shown}");
    Ok(())
}
