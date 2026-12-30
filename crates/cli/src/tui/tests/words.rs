use super::*;

const JARGON: [&str; 23] = [
    "keyring",
    "model call",
    "$EDITOR",
    "vim",
    "mascot",
    "detach",
    "unverified",
    "evidence",
    "provider's cache",
    "endpoint",
    "inference",
    "recorded progress",
    "all periods",
    "every period",
    "competing claim",
    "bounded",
    "neighborhood",
    " owner",
    "Deny",
    "stay as they are",
    "may be old",
    "redo by itself",
    "daemon",
];

fn plain(place: &str, shown: &str) -> TestResult {
    let low = shown.to_lowercase();
    for word in JARGON {
        assert!(
            !low.contains(&word.to_lowercase()),
            "{place}: {word}\n{shown}"
        );
    }
    Ok(())
}

fn hosted(app: &mut App, price: Price) -> TestResult {
    let workspace = app.workspace.as_mut().ok_or("no workspace")?;
    workspace.model = ModelSettings::openai(
        "some/model".to_owned().try_into()?,
        Endpoint::try_from("https://ai-gateway.vercel.sh/v1".to_owned())?,
        None,
    );
    workspace.price = price;
    Ok(())
}

#[test]
fn everyday_screens_use_everyday_words() -> TestResult {
    let mut app = app()?;
    hosted(&mut app, Price::Unknown)?;
    app.runs = vec![task(1, "main", RunState::Completed)?];
    app.runs[0].outdated = true;
    for view in [View::Work, View::Team, View::Runs, View::Memory] {
        app.view = view;
        plain(&format!("{view:?}"), &screen(&app, 130, 40)?)?;
    }
    for open in [
        Overlay::Help(0),
        Overlay::Settings { index: 0 },
        Overlay::Palette(Box::default()),
        Overlay::Task(crate::tui::tasks::TaskPage::new(report(task(
            1,
            "main",
            RunState::Completed,
        )?))),
    ] {
        app.overlay = Some(open);
        plain("overlay", &screen(&app, 130, 44)?)?;
    }
    remembered(&mut app, MemoryStatus::Current)?;
    app.overlay = None;
    app.view = View::Memory;
    plain("a note", &screen(&app, 130, 44)?)?;
    app.onboard();
    plain("setup", &screen(&app, 130, 44)?)?;
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    type_text(&mut app, "vercel");
    press(&mut app, KeyCode::Enter);
    plain("key", &screen(&app, 130, 44)?)
}

#[test]
fn a_working_task_on_a_hosted_model_looks_up_a_missing_price_once() -> TestResult {
    let asked = |effects: &[Effect]| {
        let prices = |effect: &&Effect| matches!(effect, Effect::Prices(..));
        effects.iter().filter(prices).count()
    };
    for (price, looked) in [(Price::Unknown, 1), (Price::Free, 0), (Price::Plan, 0)] {
        let mut app = super::app()?;
        hosted(&mut app, price)?;
        app.runs = vec![task(1, "main", RunState::Running)?];
        let tick = |app: &mut App| app.update(Msg::Priced(false));
        assert_eq!(asked(&tick(&mut app)), looked, "{price:?}");
        assert_eq!(asked(&tick(&mut app)), 0, "{price:?}");
    }
    Ok(())
}
