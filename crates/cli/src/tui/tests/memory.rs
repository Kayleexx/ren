use super::*;

#[test]
fn memory_changes_name_the_revision_on_screen_and_forgetting_needs_enter() -> TestResult {
    let mut app = app()?;
    app.show(View::Memory);
    let opened = app.update(Msg::Tick);
    assert!(opened.iter().any(|e| matches!(e, Effect::Memory(_))));
    remembered(&mut app, MemoryStatus::Current)?;
    let list = screen(&app, 100, 30)?;
    assert!(list.contains("The database is SQLite"), "{list}");
    assert!(
        list.contains("learning on") && !list.contains('\u{1b}'),
        "{list}"
    );
    if let Some(loaded) = &mut app.memory.loaded {
        loaded.learning.agents = vec![AgentName::main(), AgentName::try_from("sora".to_owned())?];
    }
    for width in [80, 100, 160] {
        let drawn = screen(&app, width, 30)?;
        assert!(
            drawn.contains("to learn from: @main @sora"),
            "{width}: {drawn}"
        );
    }
    if let Some(loaded) = &mut app.memory.loaded {
        loaded.learning.hosted = true;
        loaded.learning.mode = protocol::LearningMode::Auto;
    }
    for width in [80, 100, 160] {
        let drawn = screen(&app, width, 30)?;
        assert!(
            drawn.contains("not with an online model"),
            "{width}: {drawn}"
        );
    }

    press(&mut app, KeyCode::Enter);
    assert!(screen(&app, 100, 30)?.contains("you wrote this"));
    press(&mut app, KeyCode::Char('e'));
    type_text(&mut app, "!");
    let sent = press(&mut app, KeyCode::Enter);
    assert!(
        matches!(change(&sent), Some(Request::Revise { expected: 3, edit, .. })
            if edit.content.as_deref().is_some_and(|c| c.ends_with('!'))),
        "{sent:?}"
    );
    // Nothing on screen changes until the daemon has answered.
    assert!(!screen(&app, 100, 30)?.contains("SQLite]0;x!"));

    let asked = press(&mut app, KeyCode::Char('p'));
    assert!(change(&asked).is_none(), "sharing is confirmed first");
    let shared = press(&mut app, KeyCode::Enter);
    assert!(matches!(
        change(&shared),
        Some(Request::Revise { edit, .. }) if edit.owner == Some(None)
    ));

    // Neither pasted text nor any other key confirms forgetting.
    press(&mut app, KeyCode::Char('f'));
    assert!(change(&app.update(Msg::Paste("\ny\n".to_owned()))).is_none());
    assert!(change(&press(&mut app, KeyCode::Char('y'))).is_none());
    press(&mut app, KeyCode::Char('f'));
    assert!(screen(&app, 100, 30)?.contains("Forget this?"));
    let gone = press(&mut app, KeyCode::Enter);
    assert!(matches!(
        change(&gone),
        Some(Request::Forget { expected: 3, .. })
    ));
    Ok(())
}

#[test]
fn memory_search_and_review_stay_in_the_view() -> TestResult {
    let mut app = app()?;
    app.show(View::Memory);
    remembered(&mut app, MemoryStatus::Proposed)?;
    // Letters typed into a search are not commands, and tab does not leave the view.
    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "al");
    assert!(change(&press(&mut app, KeyCode::Tab)).is_none());
    assert_eq!(app.view, View::Memory);
    let searched = press(&mut app, KeyCode::Enter);
    assert!(
        searched
            .iter()
            .any(|e| matches!(e, Effect::Memory(a) if a.query == "al"))
    );

    remembered(&mut app, MemoryStatus::Proposed)?;
    press(&mut app, KeyCode::Enter);
    assert!(screen(&app, 80, 30)?.contains("y accept"));
    assert!(change(&press(&mut app, KeyCode::Char('y'))).is_none());
    assert!(screen(&app, 80, 30)?.contains("u undo"));
    assert!(change(&press(&mut app, KeyCode::Char('u'))).is_none());
    assert!(screen(&app, 80, 30)?.contains("y accept"), "undone");
    assert!(change(&press(&mut app, KeyCode::Char('n'))).is_none());
    assert!(screen(&app, 80, 30)?.contains("rejected"));
    // Escape steps back out: the note, then the search, then the view.
    let rejected = press(&mut app, KeyCode::Esc);
    assert!(matches!(
        change(&rejected),
        Some(Request::Review { accept: false, .. })
    ));
    press(&mut app, KeyCode::Esc);
    assert_eq!((app.view, app.memory.query.as_str()), (View::Memory, ""));
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.view, View::Work);
    // The composer never received any of it.
    assert_eq!(app.composer, "");
    for (width, height) in [(30, 9), (44, 18), (80, 24), (160, 50)] {
        app.show(View::Memory);
        screen(&app, width, height)?;
    }
    Ok(())
}

#[test]
fn memory_keeps_three_views_and_says_when_counts_are_capped() -> TestResult {
    let mut app = app()?;
    app.show(View::Memory);
    remembered(&mut app, MemoryStatus::Current)?;
    let list = screen(&app, 120, 40)?;
    assert!(list.contains("all 1 "), "{list}");
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    let connected = screen(&app, 120, 40)?;
    assert!(
        connected.contains("CAME FROM") && connected.contains("GIVEN TO"),
        "{connected}"
    );
    if let Some(loaded) = &mut app.memory.loaded {
        let note = loaded.notes[0].clone();
        loaded.notes = vec![note; crate::tui::memory_view::LIMIT];
    }
    let full = screen(&app, 120, 40)?;
    assert!(full.contains("all 100+"), "{full}");
    Ok(())
}

#[test]
fn connections_open_on_everything_known_whatever_note_is_selected() -> TestResult {
    let mut app = app()?;
    app.show(View::Memory);
    remembered(&mut app, MemoryStatus::Current)?;
    screen(&app, 120, 30)?;
    press(&mut app, KeyCode::Right);
    let asked = press(&mut app, KeyCode::Right);
    assert!(
        asked.iter().any(|e| matches!(e, Effect::Memory(ask)
            if matches!(&ask.graph, Some((_, query)) if *query == protocol::ConnectionQuery::default()))),
        "{asked:?}"
    );
    Ok(())
}

#[test]
fn typing_a_name_asks_once_at_a_time_and_enter_follows_the_suggestion() -> TestResult {
    let mut app = app()?;
    app.show(View::Memory);
    remembered(&mut app, MemoryStatus::Current)?;
    screen(&app, 120, 30)?;
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Char('/'));
    let asked = |effects: &[Effect]| -> Vec<String> {
        effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Names(_, text) => Some(text.clone()),
                _ => None,
            })
            .collect()
    };
    assert_eq!(asked(&press(&mut app, KeyCode::Char('s'))), ["s"]);
    assert!(asked(&press(&mut app, KeyCode::Char('q'))).is_empty());
    let found = protocol::EntitiesView {
        matches: vec![protocol::EntityMatch {
            entity: "sqlite".into(),
            name: "SQLite".into(),
            private: true,
        }],
        more: false,
    };
    let late = app.update(Msg::Names("s".into(), Ok(found.clone())));
    assert_eq!(asked(&late), ["sq"]);
    assert!(app.memory.suggestions().is_empty());
    assert!(app.update(Msg::Names("sq".into(), Ok(found))).is_empty());
    assert!(screen(&app, 120, 30)?.contains("SQLite - private"));
    let followed = press(&mut app, KeyCode::Enter);
    assert!(followed.iter().any(|e| matches!(e, Effect::Memory(ask)
        if matches!(&ask.graph, Some((_, query)) if query.entity.as_deref() == Some("sqlite")))));
    Ok(())
}

#[test]
fn connections_never_act_on_a_note_they_do_not_show() -> TestResult {
    let mut app = app()?;
    app.show(View::Memory);
    remembered(&mut app, MemoryStatus::Current)?;
    screen(&app, 120, 30)?;
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.memory.open, None);
    press(&mut app, KeyCode::Char('f'));
    assert!(!app.memory.confirming);

    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Left);
    remembered(&mut app, MemoryStatus::Current)?;
    press(&mut app, KeyCode::Enter);
    assert!(app.memory.open.is_some());
    app.memory.go(crate::tui::memory::Mode::Connections);
    assert_eq!(app.memory.open, None);
    Ok(())
}

#[test]
fn a_narrow_window_shows_the_note_being_written() -> TestResult {
    let mut app = app()?;
    app.show(View::Memory);
    remembered(&mut app, MemoryStatus::Current)?;
    screen(&app, 48, 20)?;
    press(&mut app, KeyCode::Char('a'));
    type_text(&mut app, "written blind");
    let shown = screen(&app, 48, 20)?;
    assert!(shown.contains("written blind"), "{shown}");
    Ok(())
}

#[test]
fn a_filtered_list_says_how_to_come_back_and_a_note_answers_the_help_key() -> TestResult {
    let mut app = app()?;
    app.show(View::Memory);
    app.update(Msg::Tick);
    remembered(&mut app, MemoryStatus::Current)?;
    press(&mut app, KeyCode::Char('v'));
    press(&mut app, KeyCode::Char('v'));
    let narrowed = screen(&app, 100, 30)?;
    assert!(narrowed.contains("esc shows all"), "{narrowed}");
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.memory.kind, 0);

    press(&mut app, KeyCode::Enter);
    assert!(app.memory.open.is_some());
    press(&mut app, KeyCode::Char('?'));
    assert!(
        matches!(app.overlay, Some(Overlay::Help(_))),
        "? did nothing"
    );
    Ok(())
}

#[test]
fn a_short_screen_still_lists_the_notes() -> TestResult {
    let mut app = app()?;
    app.show(View::Memory);
    remembered(&mut app, MemoryStatus::Proposed)?;
    if let Some(loaded) = app.memory.loaded.as_mut() {
        loaded.learning.mode = protocol::LearningMode::On;
        loaded.learning.review_first = true;
        loaded.learning.last_error = Some("the model did not answer".to_owned());
    }
    let shown = screen(&app, 34, 12)?;
    assert!(shown.contains("The database is"), "{shown}");
    assert!(shown.contains("1 to review"), "{shown}");
    assert!(shown.contains("y n"), "{shown}");
    Ok(())
}

#[test]
fn a_long_learning_problem_wraps_instead_of_being_cut() -> TestResult {
    let mut app = app()?;
    app.show(View::Memory);
    remembered(&mut app, MemoryStatus::Current)?;
    if let Some(loaded) = app.memory.loaded.as_mut() {
        loaded.learning.mode = protocol::LearningMode::On;
        loaded.learning.last_error =
            Some(format!("{}then restart", "the model was busy ".repeat(5)));
    }
    let shown = screen(&app, 80, 30)?;
    assert!(shown.contains("then restart"), "{shown}");
    Ok(())
}

#[test]
fn the_connections_date_is_typed_as_a_date() -> TestResult {
    let mut app = app()?;
    app.show(View::Memory);
    remembered(&mut app, MemoryStatus::Current)?;
    app.memory.go(crate::tui::memory::Mode::Connections);

    press(&mut app, KeyCode::Char('t'));
    let asked = screen(&app, 120, 30)?;
    assert!(asked.contains("When was it true?"), "{asked}");
    type_text(&mut app, "yesterdy");
    press(&mut app, KeyCode::Enter);
    let refused = screen(&app, 120, 30)?;
    assert!(refused.contains("Try yesterday"), "{refused}");

    press(&mut app, KeyCode::Char('t'));
    type_text(&mut app, "2024-02-29");
    press(&mut app, KeyCode::Enter);
    let shown = screen(&app, 120, 30)?;
    assert!(shown.contains("As of 2024-02-29"), "{shown}");

    press(&mut app, KeyCode::Char('t'));
    press(&mut app, KeyCode::Down);
    assert!(
        matches!(&app.memory.typing, Some((_, text)) if text == "yesterday"),
        "{:?}",
        app.memory.typing
    );
    Ok(())
}

#[test]
fn a_search_also_narrows_the_connections_view() -> TestResult {
    let mut app = app()?;
    app.show(View::Memory);
    remembered(&mut app, MemoryStatus::Current)?;
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    app.memory.query = "identity".to_owned();
    let claim = |object: &str| protocol::ConnectionClaim {
        memory: MemoryId::new(Uuid::from_u128(7)),
        subject: "gateway".to_owned(),
        subject_label: "Gateway".to_owned(),
        predicate: "depends_on".to_owned(),
        object: object.to_lowercase(),
        object_label: object.to_owned(),
        private: false,
        valid_from: None,
        recorded_at: Timestamp(0),
        revision: 1,
        recorded_sequence: 1,
        valid_until: None,
        conflicting: false,
        evidence: None,
    };
    let ask = app.memory.ask(None);
    let graph = protocol::ConnectionsView {
        claims: vec![claim("Identity"), claim("Billing")],
        lagging: false,
        limited: false,
        next: None,
    };
    let mut loaded = app.memory.loaded.take().ok_or("nothing loaded")?;
    loaded.query = "identity".to_owned();
    loaded.graph = ask.graph.map(|sent| (sent, Box::new(graph)));
    app.memory.receive(loaded);
    let shown = screen(&app, 120, 40)?;
    assert!(
        shown.contains("Identity") && shown.contains("esc shows all"),
        "{shown}"
    );
    assert!(!shown.contains("Billing"), "{shown}");
    Ok(())
}

#[test]
fn a_long_connection_ends_in_an_ellipsis_and_the_chosen_one_is_whole() -> TestResult {
    let mut app = app()?;
    app.show(View::Memory);
    remembered(&mut app, MemoryStatus::Current)?;
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    let long = |end: &str| format!("{}{end}", "very-long-name ".repeat(6));
    let claim = |end: &str| protocol::ConnectionClaim {
        memory: MemoryId::new(Uuid::from_u128(7)),
        subject: "gateway".to_owned(),
        subject_label: "Gateway".to_owned(),
        predicate: "depends_on".to_owned(),
        object: long(end),
        object_label: long(end),
        private: false,
        valid_from: None,
        recorded_at: Timestamp(0),
        revision: 1,
        recorded_sequence: 1,
        valid_until: None,
        conflicting: false,
        evidence: None,
    };
    let ask = app.memory.ask(None);
    let graph = protocol::ConnectionsView {
        claims: vec![claim("first-end"), claim("second-end")],
        lagging: false,
        limited: false,
        next: None,
    };
    let mut loaded = app.memory.loaded.take().ok_or("nothing loaded")?;
    loaded.graph = ask.graph.map(|sent| (sent, Box::new(graph)));
    app.memory.receive(loaded);
    let shown = screen(&app, 60, 40)?;
    assert!(
        shown.contains("first-end") && !shown.contains("second-end"),
        "{shown}"
    );
    assert!(
        shown.lines().any(|line| line.trim_end().ends_with("...")),
        "{shown}"
    );
    Ok(())
}

#[test]
fn an_open_note_shows_a_connection_in_words_without_its_identifiers() -> TestResult {
    let mut app = app()?;
    app.show(View::Memory);
    remembered(&mut app, MemoryStatus::Current)?;
    let content = "Billing uses PostgreSQL.\ngraph: 019-a=Billing | depends_on | 019-b=PostgreSQL";
    if let Some(loaded) = &mut app.memory.loaded {
        loaded.notes[0].content = content.to_owned();
        if let Some(detail) = &mut loaded.detail {
            detail.memory.content = content.to_owned();
        }
    }
    press(&mut app, KeyCode::Enter);
    let shown = screen(&app, 100, 40)?;
    assert!(
        shown.contains("connects Billing depends on PostgreSQL"),
        "{shown}"
    );
    assert!(
        !shown.contains("graph:") && !shown.contains("019-"),
        "{shown}"
    );
    Ok(())
}
