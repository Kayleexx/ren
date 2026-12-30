use super::*;

#[test]
fn ren_is_greeted_by_key_or_click() -> TestResult {
    let mut app = app()?;
    app.runs = vec![task(1, "main", RunState::Completed)?];
    for removed in ["pat", "feed", "boop", "dance", "sleep"] {
        assert!(app.actions(removed).iter().all(|a| a.0 != removed));
    }
    let theme = Theme::detect(app.prefs.theme, true, |_| None);
    let mut terminal = Terminal::new(TestBackend::new(120, 40))?;
    terminal.draw(|frame| draw(&app, &theme, frame))?;
    let seat = theme.seat.get().ok_or("no mascot to click")?;
    assert!(seat.width > 0 && seat.height > 0);

    answered(&mut app, &["text worth selecting"]);
    app.pet.now += std::time::Duration::from_secs(10);
    assert!(control(&mut app, 'g').is_empty(), "greeting is cosmetic");
    Ok(())
}

#[test]
fn avatars_follow_records_hide_with_the_mascot_and_stop_for_reduced_motion() -> TestResult {
    let mut app = app()?;
    app.agents = (0..1_000)
        .map(|n| agent(&format!("a{n}")))
        .collect::<Result<_, _>>()?;
    app.show(View::Team);
    let theme = Theme::detect(app.prefs.theme, true, |name| {
        (name == "LANG").then(|| "C.UTF-8".to_owned())
    });
    let mut terminal = Terminal::new(TestBackend::new(120, 40))?;
    theme.next_frame();
    terminal.draw(|frame| draw(&app, &theme, frame))?;
    let idle = theme.due.get().ok_or("resting avatars still blink")?;
    assert!(idle >= 100, "{idle}");
    app.pet.now += std::time::Duration::from_secs(3_600);
    theme.next_frame();
    terminal.draw(|frame| draw(&app, &theme, frame))?;
    assert!(theme.due.get().is_none(), "nobody there: nothing moves");

    app.runs = vec![protocol::RunView {
        id: RunId::new(Uuid::from_u128(1)),
        agent: app.agents[0].name.clone(),
        input: "job".into(),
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
        left_out: Vec::new(),
        unshown: false,
        missing: Vec::new(),
        cut: false,
        check: None,
        outdated: false,
        kept: None,
    }];
    theme.next_frame();
    terminal.draw(|frame| draw(&app, &theme, frame))?;
    assert!(theme.due.get().is_some());
    app.pet.still = true;
    theme.next_frame();
    terminal.draw(|frame| draw(&app, &theme, frame))?;
    assert!(theme.due.get().is_none(), "reduced motion");

    // Without a UTF-8 locale the creatures are drawn as text faces.
    assert!(screen(&app, 120, 40)?.contains("=o.o="));
    app.prefs.mascot = false;
    assert!(!screen(&app, 120, 40)?.contains("=o.o="));
    Ok(())
}

#[test]
fn a_conversation_names_the_greeting_key_until_it_is_used() -> TestResult {
    let mut app = app()?;
    answered(&mut app, &["hello there"]);
    assert!(screen(&app, 140, 40)?.contains("ctrl+g says hi"));
    control(&mut app, 'g');
    app.pet.now += std::time::Duration::from_secs(60);
    assert!(!screen(&app, 140, 40)?.contains("ctrl+g says hi"));
    Ok(())
}

#[test]
fn work_shows_the_creature_of_the_agent_being_talked_to() -> TestResult {
    let mut app = app()?;
    app.agents = vec![agent("main")?, agent("sky")?];
    app.agents[1].avatar.creature = 5;
    app.runs = vec![task(1, "main", RunState::Completed)?];
    app.pet.still = true;
    let theme = Theme::detect(app.prefs.theme, true, |name| {
        (name == "LANG").then(|| "C.UTF-8".to_owned())
    });
    let mut terminal = Terminal::new(TestBackend::new(120, 40))?;
    let mut shown = |app: &App| -> Result<_, Box<dyn std::error::Error>> {
        theme.next_frame();
        terminal.draw(|frame| draw(app, &theme, frame))?;
        let cells = terminal.backend().buffer().content.clone();
        // The upper rows hold the creature, not the composer that names the agent.
        Ok(cells[..120 * 25]
            .iter()
            .map(|c| c.symbol())
            .collect::<String>())
    };
    let ren = shown(&app)?;
    app.selected = app.agents[1].name.clone();
    assert_ne!(shown(&app)?, ren);
    Ok(())
}

#[test]
fn every_creature_in_the_sidebar_is_drawn_exactly_as_it_is_elsewhere() -> TestResult {
    let mut app = app()?;
    app.prefs.rail = true;
    app.pet.still = true;
    app.selected = AgentName::try_from("sora".to_owned())?;
    answered(&mut app, &["done."]);
    let theme = unicode(&app);
    let mut terminal = Terminal::new(TestBackend::new(160, 80))?;
    terminal.draw(|frame| draw(&app, &theme, frame))?;
    let buffer = terminal.backend().buffer();
    for agent in &app.agents {
        let art = if agent.name == app.selected {
            theme.figure(crate::tui::view::companion(&app))
        } else {
            crate::tui::lounge::portrait(&app, &theme, agent)
        };
        let pixels: Vec<_> = art
            .iter()
            .enumerate()
            .flat_map(|(y, line)| {
                line.spans
                    .iter()
                    .flat_map(|span| span.content.chars().map(|c| (c, span.style)))
                    .enumerate()
                    .filter(|(_, (c, _))| "█▀▄".contains(*c))
                    .map(move |(x, (c, style))| (x as u16, y as u16, c.to_string(), style))
            })
            .collect();
        assert!(!pixels.is_empty());
        let intact = (0..40).any(|left| {
            (0..70).any(|top| {
                pixels.iter().all(|(x, y, symbol, style)| {
                    let cell = &buffer[(left + x, top + y)];
                    cell.symbol() == symbol
                        && style.fg.is_none_or(|fg| cell.fg == fg)
                        && style.bg.is_none_or(|bg| cell.bg == bg)
                })
            })
        });
        assert!(intact, "@{} was altered by the sidebar", agent.name);
    }
    for (width, height) in [(106, 10), (106, 18), (112, 24), (250, 66)] {
        screen(&app, width, height)?;
    }
    Ok(())
}
