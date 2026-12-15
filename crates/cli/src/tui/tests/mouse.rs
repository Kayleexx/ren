use super::*;
use crate::tui::{app::Click, clicked};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

fn draw_targets(app: &App) -> Result<Theme, Box<dyn std::error::Error>> {
    let theme = Theme::detect(app.prefs.theme, true, |_| None);
    let mut terminal = Terminal::new(TestBackend::new(120, 40))?;
    terminal.draw(|frame| draw(app, &theme, frame))?;
    Ok(theme)
}

fn click_on(theme: &Theme, click: &Click) -> Option<(u16, u16)> {
    theme
        .targets
        .borrow()
        .iter()
        .find(|(_, wanted)| wanted == click)
        .map(|(rect, _)| (rect.x, rect.y))
}

fn tap(theme: &Theme, at: (u16, u16)) -> Option<Msg> {
    let mut pressed = None;
    clicked(
        mouse(MouseEventKind::Down(MouseButton::Left), at.0, at.1),
        &mut pressed,
        theme,
    );
    clicked(
        mouse(MouseEventKind::Up(MouseButton::Left), at.0, at.1),
        &mut pressed,
        theme,
    )
}

#[test]
fn a_click_acts_only_on_release_over_the_same_cell() -> TestResult {
    let app = populated()?;
    let theme = draw_targets(&app)?;
    let tab = click_on(&theme, &Click::View(View::Memory)).ok_or("no memory tab")?;
    assert!(matches!(
        tap(&theme, tab),
        Some(Msg::Click(Click::View(View::Memory)))
    ));

    let mut pressed = None;
    let down = mouse(MouseEventKind::Down(MouseButton::Left), tab.0, tab.1);
    assert!(clicked(down, &mut pressed, &theme).is_none());
    let away = mouse(MouseEventKind::Up(MouseButton::Left), tab.0 + 3, tab.1 + 4);
    assert!(
        clicked(away, &mut pressed, &theme).is_none(),
        "a drag is not a click"
    );
    let stray = mouse(MouseEventKind::Up(MouseButton::Left), tab.0, tab.1);
    assert!(
        clicked(stray, &mut pressed, &theme).is_none(),
        "a release without its press"
    );
    Ok(())
}

#[test]
fn a_target_that_changed_between_press_and_release_is_not_clicked() -> TestResult {
    let app = populated()?;
    let theme = draw_targets(&app)?;
    let tab = click_on(&theme, &Click::View(View::Memory)).ok_or("no memory tab")?;
    let mut pressed = None;
    let down = mouse(MouseEventKind::Down(MouseButton::Left), tab.0, tab.1);
    assert!(clicked(down, &mut pressed, &theme).is_none());
    theme.targets.borrow_mut().push((
        ratatui::layout::Rect::new(tab.0, tab.1, 1, 1),
        Click::View(View::Runs),
    ));
    let up = mouse(MouseEventKind::Up(MouseButton::Left), tab.0, tab.1);
    assert!(clicked(up, &mut pressed, &theme).is_none());
    Ok(())
}

#[test]
fn clicking_tabs_and_journal_entries_does_what_the_keys_do() -> TestResult {
    let mut app = populated()?;
    app.home = true;
    let theme = draw_targets(&app)?;
    let tab = click_on(&theme, &Click::View(View::Runs)).ok_or("no activity tab")?;
    let Some(Msg::Click(click)) = tap(&theme, tab) else {
        return Err("tab did not click".into());
    };
    app.update(Msg::Click(click));
    assert_eq!(app.view, View::Runs);

    app.show(View::Work);
    let theme = draw_targets(&app)?;
    let spot = click_on(&theme, &Click::Entry(0)).ok_or("no journal entry")?;
    let Some(Msg::Click(click)) = tap(&theme, spot) else {
        return Err("entry did not click".into());
    };
    let by_mouse = app.update(Msg::Click(click));
    assert!(matches!(by_mouse.as_slice(), [Effect::Open(_)]));

    app.entry = None;
    press(&mut app, KeyCode::Down);
    let by_key = press(&mut app, KeyCode::Enter);
    assert!(matches!(by_key.as_slice(), [Effect::Open(_)]));
    Ok(())
}

#[test]
fn approval_buttons_answer_once_and_nothing_else_does() -> TestResult {
    let mut app = app()?;
    asked(&mut app)?;
    let operation = protocol::OperationId::new(Uuid::from_u128(9));
    app.update(Msg::Click(Click::Answer(operation)));
    let theme = draw_targets(&app)?;
    let allow = click_on(&theme, &Click::Key(KeyCode::Char('o'))).ok_or("no allow button")?;
    let deny = click_on(&theme, &Click::Key(KeyCode::Char('d'))).ok_or("no deny button")?;
    assert_eq!(allow.1, deny.1);
    assert!(allow.0 < deny.0);

    let empty = (allow.0, allow.1.saturating_sub(2));
    assert!(
        tap(&theme, empty).is_none()
            || !matches!(tap(&theme, empty), Some(Msg::Click(Click::Key(_))))
    );

    let Some(Msg::Click(click)) = tap(&theme, deny) else {
        return Err("deny did not click".into());
    };
    let effects = app.update(Msg::Click(click));
    assert!(matches!(
        effects.as_slice(),
        [Effect::Send(Request::Decide {
            decision: protocol::Decision::Deny,
            ..
        })]
    ));
    Ok(())
}

#[test]
fn a_menu_blocks_clicks_on_what_it_covers_and_a_resize_rebuilds_targets() -> TestResult {
    let mut app = populated()?;
    app.home = true;
    let theme = draw_targets(&app)?;
    assert!(click_on(&theme, &Click::Entry(0)).is_some());

    control(&mut app, 'k');
    let theme = draw_targets(&app)?;
    assert!(
        click_on(&theme, &Click::Entry(0)).is_none(),
        "click-through"
    );
    assert!(click_on(&theme, &Click::View(View::Memory)).is_some());

    let mut small = Terminal::new(TestBackend::new(60, 20))?;
    small.draw(|frame| draw(&app, &theme, frame))?;
    assert!(click_on(&theme, &Click::View(View::Memory)).is_some());
    Ok(())
}

fn with_report(app: &mut App) -> Result<(RunId, RunId), Box<dyn std::error::Error>> {
    let parent = RunId::new(Uuid::from_u128(1));
    let helper_run = RunId::new(Uuid::from_u128(2));
    app.conversation = vec![said(
        parent,
        Some(protocol::ReportView {
            helper: AgentName::try_from("sora".to_owned())?,
            run: helper_run,
            outdated: false,
        }),
    )];
    app.view = View::Work;
    app.home = false;
    Ok((parent, helper_run))
}

#[test]
fn report_buttons_click_like_their_keys_and_never_send() -> TestResult {
    let mut app = populated()?;
    let (parent, _) = with_report(&mut app)?;
    let theme = draw_targets(&app)?;
    let talk = click_on(&theme, &Click::Follow(parent, 2)).ok_or("no talk button")?;
    let Some(Msg::Click(click)) = tap(&theme, talk) else {
        return Err("button did not click".into());
    };
    app.update(Msg::Click(click));
    assert_eq!(app.selected.as_str(), "sora");

    let mut app = populated()?;
    let (parent, _) = with_report(&mut app)?;
    let theme = draw_targets(&app)?;
    let sum = click_on(&theme, &Click::Follow(parent, 1)).ok_or("no sum-up button")?;
    let Some(Msg::Click(click)) = tap(&theme, sum) else {
        return Err("button did not click".into());
    };
    let effects = app.update(Msg::Click(click));
    assert!(submitted(&effects).is_none(), "{effects:?}");
    assert!(app.composer.to_string().contains("@sora"));
    Ok(())
}

#[test]
fn following_a_report_into_activity_keeps_the_draft_and_comes_back() -> TestResult {
    let mut app = populated()?;
    let (parent, helper_run) = with_report(&mut app)?;
    let effects = app.click(Click::Follow(parent, 4));
    assert_eq!(app.view, View::Runs);
    assert!(matches!(effects.as_slice(), [Effect::Open(run)] if *run == helper_run));
    press(&mut app, KeyCode::Esc);
    app.click(Click::View(View::Work));
    assert_eq!(app.view, View::Work);
    assert_eq!(app.conversation.len(), 1);
    Ok(())
}

#[test]
fn a_stale_or_blocked_report_click_does_nothing() -> TestResult {
    let mut app = populated()?;
    let (parent, _) = with_report(&mut app)?;
    let other = RunId::new(Uuid::from_u128(99));
    assert!(app.click(Click::Follow(other, 2)).is_empty());
    assert_eq!(app.selected.as_str(), "main");
    type_text(&mut app, "half a thought");
    assert!(app.click(Click::Follow(parent, 2)).is_empty());
    assert_eq!(app.selected.as_str(), "main");
    assert_eq!(app.composer.to_string(), "half a thought");
    Ok(())
}

#[test]
fn an_inline_permission_button_answers_only_the_request_it_was_drawn_for() -> TestResult {
    let mut app = populated()?;
    app.conversation = vec![said(RunId::new(Uuid::from_u128(1)), None)];
    app.view = View::Work;
    app.home = false;
    asked(&mut app)?;
    let theme = draw_targets(&app)?;
    let operation = protocol::OperationId::new(Uuid::from_u128(9));
    let deny = click_on(&theme, &Click::Decide(operation, 2)).ok_or("no deny button")?;
    let Some(Msg::Click(click)) = tap(&theme, deny) else {
        return Err("button did not click".into());
    };
    let other = Click::Decide(protocol::OperationId::new(Uuid::from_u128(10)), 0);
    assert!(app.click(other).is_empty(), "a different request");
    let effects = app.update(Msg::Click(click));
    assert!(matches!(
        effects.as_slice(),
        [Effect::Send(Request::Decide {
            decision: protocol::Decision::Deny,
            ..
        })]
    ));
    Ok(())
}
