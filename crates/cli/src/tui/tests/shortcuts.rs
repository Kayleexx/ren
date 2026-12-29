use super::*;
use crate::tui::{app::named, finder::Item, permissions::Permissions, tasks::TaskPage};
use protocol::{
    EditView, Holding, KeptItem, KeptView, ObjectiveStop, ObjectiveView, OperationId, Permission,
    PermissionView,
};

type Made = Result<App, Box<dyn std::error::Error>>;

fn on(view: View, mut app: App) -> Made {
    app.view = view;
    screen(&app, 150, 44)?;
    Ok(app)
}

fn over(open: Overlay, mut app: App) -> Made {
    app.overlay = Some(open);
    screen(&app, 150, 44)?;
    Ok(app)
}

fn steps() -> Made {
    let mut app = app()?;
    app.runs = vec![task(0, "main", RunState::Completed)?];
    answered(&mut app, &["done"]);
    app.conversation[0].tools = vec!["read_file {\"path\":\"a\"}".into()];
    screen(&app, 150, 44)?;
    control(&mut app, 'o');
    Ok(app)
}

fn typed() -> Made {
    let mut app = app()?;
    type_text(&mut app, "two words");
    Ok(app)
}

fn team(state: RunState) -> Made {
    let mut app = app()?;
    app.runs = vec![task(1, "main", state)?];
    on(View::Team, app)
}

fn past_the_team() -> Made {
    let mut app = team(RunState::Completed)?;
    app.team_index = app.agents.len();
    Ok(app)
}

fn runs(state: RunState) -> Made {
    let mut app = app()?;
    app.runs = vec![task(1, "main", state)?];
    on(View::Runs, app)
}

fn needed() -> Made {
    let mut app = app()?;
    app.runs = vec![task(1, "main", RunState::Waiting)?];
    asked(&mut app)?;
    on(View::Runs, app)
}

fn notes(status: MemoryStatus) -> Made {
    let mut app = on(View::Memory, app()?)?;
    remembered(&mut app, status)?;
    screen(&app, 150, 44)?;
    Ok(app)
}

fn open_note() -> Made {
    let mut app = notes(MemoryStatus::Proposed)?;
    press(&mut app, KeyCode::Enter);
    Ok(app)
}

fn learning_off() -> Made {
    let mut app = notes(MemoryStatus::Current)?;
    let loaded = app.memory.loaded.as_mut().ok_or("no notes")?;
    loaded.learning.mode = protocol::LearningMode::Off;
    Ok(app)
}

fn connections() -> Made {
    let mut app = notes(MemoryStatus::Current)?;
    app.memory.go(crate::tui::memory::Mode::Connections);
    Ok(app)
}

fn page(state: RunState) -> Made {
    over(
        Overlay::Task(TaskPage::new(report(task(1, "main", state)?))),
        app()?,
    )
}

fn helper_page() -> Made {
    let mut run = task(2, "sora", RunState::Running)?;
    run.parent = Some(RunId::new(Uuid::from_u128(1)));
    over(Overlay::Task(TaskPage::new(report(run))), app()?)
}

fn changed_page() -> Made {
    let mut done = report(task(1, "main", RunState::Completed)?);
    done.edits = vec![EditView {
        path: "a".to_owned(),
        added: 1,
        removed: 0,
        creates: true,
        risk: None,
        undone: false,
    }];
    over(Overlay::Task(TaskPage::new(done)), app()?)
}

fn watched_page(holding: Holding) -> Made {
    let mut done = report(task(1, "main", RunState::Completed)?);
    done.kept = Some(KeptView {
        run: done.run.id,
        agent: AgentName::main(),
        input: "job 1".to_owned(),
        holding,
        items: vec![KeptItem {
            id: "1".to_owned(),
            text: "the port is 80".to_owned(),
            holding,
            changed: Vec::new(),
            quote: None,
            by: Vec::new(),
        }],
        checked_at: Timestamp(0),
        unwatched: false,
        auto: false,
        blocked: None,
        unread: None,
    });
    over(Overlay::Task(TaskPage::new(done)), app()?)
}

fn asking_page() -> Made {
    let mut app = app()?;
    asked(&mut app)?;
    let mut waiting = report(task(1, "main", RunState::Waiting)?);
    waiting.approvals = app.attention.approvals().to_vec();
    over(Overlay::Task(TaskPage::new(waiting)), app)
}

fn goal(state: RunState, stop: Option<ObjectiveStop>) -> Made {
    let mut opened = report(task(1, "main", state)?);
    opened.objective = Some(ObjectiveView {
        run: opened.run.id,
        goal: "ship it".to_owned(),
        revision: 1,
        goal_revision: 1,
        history: Vec::new(),
        budget: protocol::Preset::Quick.budget(&ModelSettings::Mock {
            script: "/s".into(),
        }),
        spent: protocol::Spent::default(),
        stop,
        stop_detail: None,
        requirements: vec![protocol::RequirementView {
            reviewed: false,
            id: "r1".to_owned(),
            text: "every module listed".to_owned(),
            state: protocol::RequirementState::Pending,
            support: None,
            evidence: Vec::new(),
            note: None,
            revision: 1,
            check: None,
            tied: false,
            removed: false,
            after: Vec::new(),
            waits: Vec::new(),
            assignee: None,
        }],
        helpers: Vec::new(),
        confirmed: false,
        models: Vec::new(),
        review: None,
    });
    over(Overlay::Task(TaskPage::new(opened)), app()?)
}

fn plan(removing: bool) -> Made {
    let mut app = goal(RunState::Running, None)?;
    alt(&mut app, 'e');
    if removing {
        alt(&mut app, 'x');
    }
    Ok(app)
}

fn given() -> Made {
    let mut app = page(RunState::Completed)?;
    app.update(Msg::Context(Ok(Box::new(protocol::ContextView {
        run: RunId::new(Uuid::from_u128(1)),
        agent: AgentName::main(),
        call: 1,
        calls: 1,
        redone: 0,
        budget: 1,
        reserved_output: 0,
        estimated: 1,
        reported_input: None,
        cached_input: None,
        status: RunState::Completed,
        reason: None,
        blocks: Vec::new(),
    }))));
    Ok(app)
}

fn linked() -> Made {
    let mut app = connections()?;
    let claim = |object: &str| protocol::ConnectionClaim {
        memory: MemoryId::new(Uuid::from_u128(7)),
        subject: "gateway".to_owned(),
        subject_label: "Gateway".to_owned(),
        predicate: "depends_on".to_owned(),
        object: object.to_owned(),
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
    for last in [false, true] {
        let ask = app.memory.ask(None);
        let graph = protocol::ConnectionsView {
            claims: vec![claim("identity"), claim("billing")],
            lagging: false,
            limited: true,
            next: Some(4),
        };
        let mut loaded = app.memory.loaded.take().ok_or("nothing loaded")?;
        loaded.graph = ask.graph.map(|sent| (sent, Box::new(graph)));
        app.memory.receive(loaded);
        if !last {
            alt(&mut app, 'h');
        }
    }
    Ok(app)
}

fn used_note() -> Made {
    let mut app = notes(MemoryStatus::Current)?;
    let detail = app.memory.loaded.as_mut().and_then(|l| l.detail.as_mut());
    detail.ok_or("no note")?.used_by = vec![protocol::UseView {
        run: RunId::new(Uuid::from_u128(1)),
        agent: AgentName::main(),
        input: "job 1".to_owned(),
        refreshed: 0,
    }];
    press(&mut app, KeyCode::Enter);
    Ok(app)
}

fn answered_note() -> Made {
    let mut app = notes(MemoryStatus::Proposed)?;
    alt(&mut app, 'y');
    Ok(app)
}

fn signing_in() -> Made {
    let mut app = app()?;
    app.onboard();
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    type_text(&mut app, "chatgpt");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Enter);
    app.update(Msg::SigningIn("https://auth.example/x".to_owned()));
    Ok(app)
}

fn confirming() -> Made {
    let mut app = models()?;
    press(&mut app, KeyCode::Enter);
    app.update(Msg::Probed(Ok(protocol::ModelReport {
        settings: ModelSettings::Mock {
            script: "/s".into(),
        },
        findings: vec![],
    })));
    Ok(app)
}

fn rules(tool: &str) -> Made {
    let mut rules = Permissions::new(AgentName::main());
    rules.rules = Some(vec![PermissionView {
        tool: tool.to_owned(),
        permission: Permission::Ask,
    }]);
    rules.index = 1;
    over(Overlay::Permissions(rules), app()?)
}

fn question(kind: protocol::ApprovalKind) -> Made {
    let mut app = app()?;
    app.runs = vec![task(1, "main", RunState::Waiting)?];
    asked(&mut app)?;
    let activity = app.attention.activity.as_mut().ok_or("no activity")?;
    activity.approvals[0].kind = kind;
    over(
        Overlay::Question(OperationId::new(Uuid::from_u128(9)), 0),
        app,
    )
}

fn models() -> Made {
    let mut app = app()?;
    app.onboard();
    press(&mut app, KeyCode::Enter);
    app.update(Msg::Discovered(Ok(found(None))));
    Ok(app)
}

type Case = (&'static str, fn() -> Made, &'static str);

fn screens() -> Vec<Case> {
    use protocol::ApprovalKind::{Outcome, Permission as Allowed};
    vec![
        ("home", || Ok(app()?), ""),
        ("steps", steps, "a"),
        ("typed", typed, "bf"),
        ("team, busy", || team(RunState::Running), "cdempst"),
        ("team, free", || team(RunState::Completed), "cdempt"),
        ("team, new", past_the_team, "cd"),
        ("activity, busy", || runs(RunState::Running), "cs"),
        ("activity, done", || runs(RunState::Completed), "c"),
        ("activity, asked", needed, "cls"),
        ("empty memory", || on(View::Memory, app()?), "aov"),
        ("notes", || notes(MemoryStatus::Current), "Dadeflotpuv"),
        (
            "suggested",
            || notes(MemoryStatus::Proposed),
            "Dadeflnotpuvy",
        ),
        ("open note", open_note, "efnptuy"),
        ("learning off", learning_off, "adeflotpuv"),
        ("connections", connections, "Dadhlostv"),
        ("task, busy", || page(RunState::Running), "cdos"),
        ("task, done", || page(RunState::Completed), "cdokx"),
        ("task, stopped", || page(RunState::Cancelled), "cdoux"),
        ("task of a helper", helper_page, "cds"),
        ("task with changes", changed_page, "cdokxz"),
        ("status", || over(Overlay::Status(vec![], 0), app()?), "u"),
        ("a folder", || rules("folder:/x"), "a"),
        ("edits", || rules("edit_files"), "b"),
        ("a tool", || rules("calculate"), ""),
        ("asked", || question(Allowed), "ado"),
        ("unsure", || question(Outcome), "ny"),
        ("models", models, "fr"),
        ("signing in", signing_in, "c"),
        ("model check", confirming, "d"),
        ("watched", || watched_page(Holding::Holds), "acdokx"),
        ("broken", || watched_page(Holding::Broken), "acdokrx"),
        ("task asking", asking_page, "acdos"),
        ("goal", || goal(RunState::Running, None), "cdeoprs"),
        (
            "stopped goal",
            || goal(RunState::Waiting, Some(ObjectiveStop::Stalled)),
            "cdeoprs",
        ),
        (
            "goal at its limit",
            || goal(RunState::Waiting, Some(ObjectiveStop::Budget)),
            "cdeors",
        ),
        ("done goal", || goal(RunState::Completed, None), "cdokxy"),
        ("goal parts", || plan(false), "tx"),
        ("goal part going", || plan(true), "x"),
        ("what it was given", given, "c"),
        ("linked", linked, "Dabdghloqstv"),
        ("used note", used_note, "efgptu"),
        ("answered note", answered_note, "Dadeflnotpuvy"),
    ]
}

fn state(app: &App, effects: &[Effect]) -> Result<String, Box<dyn std::error::Error>> {
    let sent = format!("{effects:?}");
    let sent: String = sent
        .split("RequestId(")
        .map(|s| s.get(38..).unwrap_or(s))
        .collect();
    Ok(format!(
        "{sent}\n{:?} {:?} {:?}\n{}",
        app.composer,
        app.memory.owner,
        app.notice,
        screen(app, 150, 44)?
    ))
}

fn choose(app: &mut App, key: KeyCode) -> Result<Vec<Effect>, Box<dyn std::error::Error>> {
    control(app, 'k');
    let Some(Overlay::Palette(finder)) = &app.overlay else {
        return Err("no menu".into());
    };
    let is = |item: &Item| matches!(item, Item::Key((code, _)) if *code == key);
    let at = finder.items(app).iter().position(is);
    for _ in 0..at.ok_or(format!("{key:?} is not in the menu"))? {
        press(app, KeyCode::Down);
    }
    Ok(press(app, KeyCode::Enter))
}

#[test]
fn every_alt_shortcut_is_in_the_menu_and_does_the_same_there() -> TestResult {
    for (name, made, letters) in screens() {
        let settled = || -> Made {
            let mut app = made()?;
            app.update(Msg::Priced(false));
            Ok(app)
        };
        let still = state(&settled()?, &[])?;
        let listed = settled()?.shortcuts();
        let all = ('a'..='z').chain('A'..='Z').map(KeyCode::Char);
        for code in all.chain([KeyCode::Enter, KeyCode::Backspace]) {
            let expected = match code {
                KeyCode::Char(c) => letters.contains(c),
                _ => listed.iter().any(|(key, _)| *key == code),
            };
            assert_eq!(
                listed.iter().any(|(key, _)| *key == code),
                expected,
                "{name} {}: {listed:?}",
                named(code)
            );
            let leaves = matches!(
                name,
                "steps" | "status" | "goal part going" | "answered note"
            );
            let shifted = matches!(code, KeyCode::Char(c) if c.is_uppercase());
            if !expected && (leaves || shifted || !matches!(code, KeyCode::Char(_))) {
                continue;
            }
            let mut held = settled()?;
            let direct = held.update(Msg::Key(KeyEvent::new(code, KeyModifiers::ALT)));
            let direct = state(&held, &direct)?;
            if !expected {
                assert!(
                    direct == still,
                    "{name} {} works but is not in the menu: {:?}",
                    named(code),
                    direct.lines().zip(still.lines()).find(|(a, b)| a != b)
                );
                continue;
            }
            let mut picked = settled()?;
            let menu = choose(&mut picked, code).map_err(|e| format!("{name}: {e}"))?;
            let menu = state(&picked, &menu)?;
            assert!(
                menu == direct,
                "{name} {} differs in the menu: {:?}",
                named(code),
                menu.lines().zip(direct.lines()).find(|(a, b)| a != b)
            );
        }
    }
    Ok(())
}

#[test]
fn the_menu_opens_over_a_page_and_leaves_it_as_it_was() -> TestResult {
    let mut app = page(RunState::Running)?;
    alt(&mut app, 'd');
    let before = screen(&app, 150, 44)?;
    for close in [KeyCode::Esc, KeyCode::Backspace] {
        control(&mut app, 'k');
        control(&mut app, 'k');
        let open = screen(&app, 150, 44)?;
        let first = open.lines().position(|l| l.contains("what it was given"));
        let action = open.lines().position(|l| l.contains("/model"));
        assert!(first.is_some() && first < action, "{open}");
        assert!(open.contains("alt+s"), "{open}");
        press(&mut app, close);
        assert_eq!(screen(&app, 150, 44)?, before);
    }
    control(&mut app, 'k');
    type_text(&mut app, "alt+s");
    press(&mut app, KeyCode::Enter);
    assert!(matches!(
        press(&mut app, KeyCode::Enter).as_slice(),
        [Effect::Send(Request::Cancel { .. })]
    ));
    control(&mut app, 'k');
    type_text(&mut app, "settings");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Esc);
    assert!(app.overlay.is_none());
    Ok(())
}

#[test]
fn a_page_keeps_up_while_the_menu_covers_it() -> TestResult {
    let mut app = page(RunState::Running)?;
    control(&mut app, 'k');
    app.update(Msg::Opened(Ok(report(task(
        1,
        "main",
        RunState::Completed,
    )?))));
    let chosen = |app: &mut App| {
        type_text(app, "alt+s");
        press(app, KeyCode::Enter)
    };
    assert!(chosen(&mut app).is_empty());
    let shown = screen(&app, 150, 44)?;
    assert!(shown.contains("no longer possible"), "{shown}");
    assert!(matches!(app.overlay, Some(Overlay::Task(_))));

    let mut app = signing_in()?;
    control(&mut app, 'k');
    let menu = screen(&app, 150, 44)?;
    assert!(menu.contains("copy the sign-in link"), "{menu}");
    assert!(!menu.contains("/shutdown"), "{menu}");
    app.update(Msg::Listed(Err(ClientError::Timeout)));
    press(&mut app, KeyCode::Esc);
    assert!(matches!(app.overlay, Some(Overlay::Setup(_))));
    assert!(!screen(&app, 150, 44)?.contains("Finish signing in"));
    Ok(())
}

#[test]
fn leaving_through_the_menu_saves_an_answer_and_undoing_there_does_not() -> TestResult {
    let mut app = answered_note()?;
    assert!(change(&control(&mut app, 'k')).is_none());
    type_text(&mut app, "undo that");
    assert!(change(&press(&mut app, KeyCode::Enter)).is_none());
    assert!(change(&press(&mut app, KeyCode::Down)).is_none());

    for end in ["leave", "home"] {
        let mut app = answered_note()?;
        control(&mut app, 'k');
        type_text(&mut app, end);
        let effects = press(&mut app, KeyCode::Enter);
        assert!(
            matches!(change(&effects), Some(Request::Review { .. })),
            "{end}"
        );
    }
    let mut app = answered_note()?;
    control(&mut app, 'k');
    assert!(change(&control(&mut app, 'd')).is_some());
    Ok(())
}

#[test]
fn a_menu_over_a_page_fits_every_size() -> TestResult {
    for made in [
        signing_in,
        models,
        typed,
        || page(RunState::Running),
        linked,
    ] {
        let mut app = made()?;
        control(&mut app, 'k');
        for (width, height) in [(1, 1), (20, 6), (40, 12), (76, 24), (160, 44)] {
            screen(&app, width, height)?;
        }
    }
    Ok(())
}

#[test]
fn looking_for_the_test_check_finds_settings() -> TestResult {
    let mut app = app()?;
    control(&mut app, 'k');
    type_text(&mut app, "test");
    let shown = screen(&app, 110, 36)?;
    assert!(shown.contains("settings"), "{shown}");
    Ok(())
}

#[test]
fn a_goal_paused_mid_step_says_so_and_a_stopped_task_does_not_mention_an_answer() -> TestResult {
    let shown = screen(
        &goal(RunState::Running, Some(ObjectiveStop::Paused))?,
        120,
        40,
    )?;
    assert!(shown.contains("Pausing after this step."), "{shown}");
    let mut app = page(RunState::Running)?;
    let run = protocol::RunId::new(uuid::Uuid::from_u128(1));
    app.live.entry(run).or_default().waiting = Some("cannot connect to the model".into());
    let shown = screen(&app, 120, 40)?;
    assert!(shown.contains("cannot connect to the model"), "{shown}");
    let shown = screen(&page(RunState::Cancelled)?, 120, 40)?;
    assert!(!shown.contains("No answer was recorded"), "{shown}");
    Ok(())
}
