use super::*;

const JARGON: [&str; 24] = [
    "token",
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
        Overlay::Goal {
            goal: "ship it".into(),
            preset: 0,
            review: false,
        },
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
fn a_goal_shows_a_cost_only_when_the_price_is_known() -> TestResult {
    let mut app = app()?;
    let card = |app: &mut App| -> Result<String, Box<dyn std::error::Error>> {
        app.overlay = Some(Overlay::Goal {
            goal: "ship it".into(),
            preset: 0,
            review: false,
        });
        screen(app, 130, 40)
    };
    hosted(&mut app, Price::Unknown)?;
    let unknown = card(&mut app)?;
    assert!(
        !unknown.contains('$') && !unknown.contains("cost"),
        "{unknown}"
    );
    let price = Price::Paid {
        input: 1_000_000,
        output: 2_000_000,
    };
    hosted(&mut app, price)?;
    let model = app.workspace.clone().ok_or("no workspace")?.model;
    let budget = protocol::Preset::ALL[0].budget(&model);
    let most = format!("${:.2}", budget.tokens as f64 * 2.0 / 1e6);
    let known = card(&mut app)?;
    assert!(
        known.contains(&most) && known.contains("estimate"),
        "{most}\n{known}"
    );
    Ok(())
}
