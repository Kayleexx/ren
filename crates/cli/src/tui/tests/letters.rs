use super::*;
use crate::tui::tasks::TaskPage;

fn quiet(effects: &[Effect]) -> bool {
    effects.iter().all(|effect| {
        !matches!(
            effect,
            Effect::Send(_)
                | Effect::Keep(..)
                | Effect::Permissions {
                    change: Some(_),
                    ..
                }
                | Effect::Context(..)
        )
    })
}

fn waiting(app: &mut App) -> Result<protocol::OperationId, Box<dyn std::error::Error>> {
    app.runs = vec![task(1, "main", RunState::Waiting)?];
    asked(app)?;
    let first = app.attention.approvals().first().map(|a| a.operation);
    first.ok_or("nothing asked".into())
}

fn every_letter() -> impl Iterator<Item = char> {
    ('a'..='z').chain('A'..='Z')
}

#[test]
fn a_letter_on_activity_searches_and_never_acts() -> TestResult {
    for letter in every_letter() {
        let mut app = app()?;
        app.runs = vec![task(1, "main", RunState::Running)?];
        app.show(View::Runs);
        assert!(quiet(&press(&mut app, KeyCode::Char(letter))), "{letter}");
        match &app.overlay {
            Some(Overlay::History { query, .. }) => assert_eq!(*query, letter.to_string()),
            _ => return Err(format!("{letter} did something else").into()),
        }
    }
    let mut app = app()?;
    app.runs = vec![task(1, "main", RunState::Running)?];
    app.show(View::Runs);
    let effects = alt(&mut app, 's');
    assert!(effects.iter().any(|e| matches!(e, Effect::Open(_))));
    Ok(())
}

#[test]
fn a_letter_on_memory_searches_and_never_acts() -> TestResult {
    for letter in every_letter() {
        let mut app = app()?;
        app.show(View::Memory);
        let effects = press(&mut app, KeyCode::Char(letter));
        let changes =
            |effect: &Effect| matches!(effect, Effect::Memory(ask) if ask.change.is_some());
        assert!(quiet(&effects) && !effects.iter().any(changes), "{letter}");
        assert!(app.overlay.is_none(), "{letter}");
        let shown = screen(&app, 100, 30)?;
        assert!(
            shown.contains(&format!("search {letter}")),
            "{letter}\n{shown}"
        );
    }
    Ok(())
}

#[test]
fn a_letter_on_a_task_page_or_the_team_page_only_says_how_shortcuts_work() -> TestResult {
    for letter in every_letter() {
        for state in [RunState::Running, RunState::Completed, RunState::Cancelled] {
            let mut app = app()?;
            app.overlay = Some(Overlay::Task(TaskPage::new(report(task(
                1, "main", state,
            )?))));
            assert!(
                press(&mut app, KeyCode::Char(letter)).is_empty(),
                "{letter}"
            );
            assert!(press(&mut app, KeyCode::Enter).is_empty(), "{letter}");
            assert!(matches!(app.overlay, Some(Overlay::Task(_))), "{letter}");
            assert!(press(&mut app, KeyCode::Char(letter)).is_empty());
            let said = app.notice.clone().unwrap_or_default();
            assert!(said.contains("hold alt"), "{letter}: {said}");
            assert!(screen(&app, 100, 30)?.contains(&said), "{letter}: {said}");
        }
        let mut app = app()?;
        app.show(View::Team);
        assert!(quiet(&press(&mut app, KeyCode::Char(letter))), "{letter}");
        assert!(app.overlay.is_none() && app.view == View::Team, "{letter}");
    }
    let mut app = app()?;
    app.overlay = Some(Overlay::Task(TaskPage::new(report(task(
        1,
        "main",
        RunState::Running,
    )?))));
    assert!(screen(&app, 100, 30)?.contains("hold alt: c what it was given"));
    alt(&mut app, 's');
    assert!(matches!(
        press(&mut app, KeyCode::Enter).as_slice(),
        [Effect::Send(Request::Cancel { .. })]
    ));
    Ok(())
}

#[test]
fn a_letter_never_answers_a_question() -> TestResult {
    for letter in every_letter() {
        let mut app = app()?;
        let operation = waiting(&mut app)?;
        app.overlay = Some(Overlay::Question(operation, 0));
        let effects = press(&mut app, KeyCode::Char(letter));
        assert!(quiet(&effects), "{letter}");
        assert!(
            matches!(app.overlay, Some(Overlay::Question(..))),
            "{letter}"
        );
    }
    let mut app = app()?;
    let operation = waiting(&mut app)?;
    app.overlay = Some(Overlay::Question(operation, 0));
    assert!(matches!(
        alt(&mut app, 'd').as_slice(),
        [Effect::Send(Request::Decide { .. })]
    ));
    Ok(())
}

#[test]
fn a_letter_in_the_local_model_list_searches_it() -> TestResult {
    for letter in ['r', 'f', 'd'] {
        let mut app = app()?;
        app.onboard();
        press(&mut app, KeyCode::Enter);
        app.update(Msg::Discovered(Ok(found(None))));
        assert!(
            press(&mut app, KeyCode::Char(letter)).is_empty(),
            "{letter}"
        );
        let shown = screen(&app, 100, 34)?;
        assert!(shown.contains(&format!("search  {letter}")), "{shown}");
    }
    Ok(())
}

#[test]
fn a_letter_on_home_is_always_typed() -> TestResult {
    for letter in every_letter() {
        let mut app = app()?;
        app.runs = vec![task(1, "main", RunState::Completed)?];
        answered(&mut app, &["", "done"]);
        app.conversation[1].tools = vec!["read_file {\"path\":\"a\"}".into()];
        screen(&app, 100, 30)?;
        control(&mut app, 'o');
        press(&mut app, KeyCode::Char(letter));
        assert_eq!(app.composer.to_string(), letter.to_string());
    }
    Ok(())
}
