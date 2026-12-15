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
