use super::*;
use crate::tui::tasks::NOT_FINISHED;
use protocol::{ModelName, Permission, SignIn};

fn ended(app: &mut App, run: protocol::RunView, tools: &[&str]) {
    app.conversation = vec![MessageView {
        run: run.id,
        run_status: run.status,
        role: Role::Assistant,
        content: "All set.".into(),
        report: None,
        tools: tools.iter().map(|tool| (*tool).to_owned()).collect(),
        failed: Vec::new(),
        unfinished: Vec::new(),
        incomplete: false,
    }];
    app.runs = vec![run];
}

fn claude(sign_in: SignIn) -> Result<ModelSettings, &'static str> {
    let endpoint = Endpoint::try_from("https://api.anthropic.com/v1".to_owned())?;
    let name = ModelName::try_from("sonnet".to_owned())?;
    let mut model = ModelSettings::openai(name, endpoint, None);
    if let ModelSettings::OpenaiCompatible {
        server,
        sign_in: agreed,
        ..
    } = &mut model
    {
        *server = ServerKind::ClaudeCode;
        *agreed = Some(sign_in);
    }
    Ok(model)
}

fn budget(sent: &[Effect]) -> Option<protocol::Budget> {
    match submitted(sent) {
        Some(Request::Submit { objective, .. }) => *objective,
        _ => None,
    }
}

fn tested(app: &mut App) -> TestResult {
    app.workspace.as_mut().ok_or("no workspace")?.test = Some("cargo test".to_owned());
    Ok(())
}

fn goal_card(app: &mut App) {
    type_text(app, "/goal build a page");
    press(app, KeyCode::Enter);
}

#[test]
fn a_goal_from_the_card_stops_at_review() -> TestResult {
    let mut app = app()?;
    goal_card(&mut app);
    let shown = screen(&app, 100, 30)?;
    assert!(shown.contains("until you apply"), "{shown}");
    assert!(!shown.contains("WRITES WITHOUT REVIEW"), "{shown}");
    let sent = press(&mut app, KeyCode::Enter);
    assert_eq!(budget(&sent).map(|b| b.edits), Some(false), "{sent:?}");
    Ok(())
}

#[test]
fn a_goal_writes_without_review_only_after_the_card_says_so() -> TestResult {
    let mut app = app()?;
    goal_card(&mut app);
    alt(&mut app, 'w');
    let shown = screen(&app, 80, 30)?;
    assert!(shown.contains("needs a test command"), "{shown}");
    assert!(!shown.contains("WRITES WITHOUT REVIEW"), "{shown}");
    tested(&mut app)?;
    press(&mut app, KeyCode::Char('w'));
    assert!(!screen(&app, 80, 30)?.contains("WRITES WITHOUT REVIEW"));
    alt(&mut app, 'w');
    for width in [80, 110] {
        let shown = screen(&app, width, 30)?;
        assert!(shown.contains("WRITES WITHOUT REVIEW"), "{shown}");
        assert!(shown.contains("every part"), "{shown}");
    }
    let sent = press(&mut app, KeyCode::Enter);
    assert_eq!(budget(&sent).map(|b| b.edits), Some(true), "{sent:?}");
    Ok(())
}

#[test]
fn an_agent_set_to_edit_without_asking_says_it_writes_without_review() -> TestResult {
    let mut app = app()?;
    app.runs = vec![task(1, "main", RunState::Completed)?];
    assert!(!screen(&app, 80, 24)?.contains("without review"));
    app.agents[0].edits = Permission::Allow;
    goal_card(&mut app);
    let shown = screen(&app, 100, 30)?;
    assert!(shown.contains("wait for you"), "{shown}");
    assert!(!shown.contains("WRITES WITHOUT REVIEW"), "{shown}");
    press(&mut app, KeyCode::Esc);
    tested(&mut app)?;
    for width in [60, 72, 80, 90, 110] {
        let shown = screen(&app, width, 24)?;
        assert!(shown.contains("writes without review"), "{shown}");
    }
    goal_card(&mut app);
    let shown = screen(&app, 100, 30)?;
    assert!(shown.contains("WRITES WITHOUT REVIEW"), "{shown}");
    assert!(!shown.contains("until you apply"), "{shown}");
    Ok(())
}

#[test]
fn the_footer_names_who_really_pays() -> TestResult {
    let mut app = app()?;
    let Some(workspace) = &mut app.workspace else {
        return Err("no workspace".into());
    };
    workspace.model = claude(SignIn::Plan)?;
    let shown = screen(&app, 120, 30)?;
    assert!(shown.contains("your Claude plan"), "{shown}");

    let mut refused = task(1, "main", RunState::Failed)?;
    refused.error = Some(
        "Claude Code now uses an API key, not your Claude plan as you agreed; nothing was sent. \
         Open /model and choose it again if that is what you want"
            .into(),
    );
    app.runs = vec![refused];
    let shown = screen(&app, 120, 30)?;
    assert!(shown.contains("Claude Code now uses an API key"), "{shown}");
    assert!(!shown.contains("your Claude plan"), "{shown}");

    if let Some(workspace) = &mut app.workspace {
        workspace.model = claude(SignIn::ApiKey)?;
    }
    let shown = screen(&app, 120, 30)?;
    assert!(!shown.contains("now uses"), "{shown}");
    assert!(shown.contains("an API key"), "{shown}");
    Ok(())
}

#[test]
fn deleting_a_task_asks_first_and_says_what_goes() -> TestResult {
    let mut app = app()?;
    app.runs = vec![task(1, "main", RunState::Completed)?];
    app.update(Msg::Opened(Ok(report(app.runs[0].clone()))));
    let run = app.runs[0].id;
    app.open(run, false);
    app.update(Msg::Opened(Ok(report(app.runs[0].clone()))));
    assert!(screen(&app, 140, 30)?.contains("x delete"));
    assert!(alt(&mut app, 'x').is_empty());
    let shown = screen(&app, 100, 30)?;
    for text in ["Delete this task", "saved copies", "stay as they are"] {
        assert!(shown.contains(text), "{text}: {shown}");
    }
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    let sent = press(&mut app, KeyCode::Enter);
    assert!(format!("{sent:?}").contains("Delete"), "{sent:?}");

    let mut working = task(2, "main", RunState::Running)?;
    working.input = "still going".into();
    app.runs = vec![working.clone()];
    app.open(working.id, false);
    app.update(Msg::Opened(Ok(report(working))));
    assert!(!screen(&app, 140, 30)?.contains("x delete"));
    Ok(())
}

#[test]
fn a_typed_key_is_held_back_until_the_user_says_so() -> TestResult {
    let mut app = app()?;
    let typed = format!("use sk-{} please", "a1B2c3D4e5F6g7H8i9J0k1L2");
    app.composer.set(typed.clone());
    assert!(submitted(&press(&mut app, KeyCode::Enter)).is_none());
    assert!(screen(&app, 100, 30)?.contains("looks like a key or password"));
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.composer.to_string(), typed);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    let sent = press(&mut app, KeyCode::Enter);
    assert_eq!(sent_text(&sent), Some(typed));
    let mut app = self::app()?;
    app.composer.set("explain the api key setting".to_owned());
    assert!(submitted(&press(&mut app, KeyCode::Enter)).is_some());
    Ok(())
}

fn sent_text(effects: &[Effect]) -> Option<String> {
    sent(submitted(effects)).map(|(_, _, text)| text.to_owned())
}

#[test]
fn learning_and_tidying_memory_ask_before_they_use_the_model() -> TestResult {
    let mut app = app()?;
    app.show(View::Memory);
    remembered(&mut app, MemoryStatus::Current)?;
    if let Some(loaded) = &mut app.memory.loaded {
        loaded.learning.hosted = true;
        loaded.learning.daily_limit = 50_000;
    }
    assert!(change(&alt(&mut app, 'd')).is_none());
    let shown = screen(&app, 100, 30)?;
    assert!(shown.contains("uses your online model"), "{shown}");
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    let asked = press(&mut app, KeyCode::Enter);
    assert!(matches!(change(&asked), Some(Request::Dream { .. })));

    let off = alt(&mut app, 'l');
    assert!(matches!(
        change(&off),
        Some(Request::Learning {
            set: Some(protocol::LearningMode::Off),
            ..
        })
    ));
    if let Some(loaded) = &mut app.memory.loaded {
        loaded.learning.mode = protocol::LearningMode::Off;
    }
    assert!(change(&alt(&mut app, 'l')).is_none());
    let shown = screen(&app, 100, 30)?;
    assert!(shown.contains("50k tokens a day"), "{shown}");
    press(&mut app, KeyCode::Esc);
    assert!(app.overlay.is_none() && app.view == View::Memory);
    Ok(())
}

#[test]
fn the_cat_says_when_it_waits_for_the_user() -> TestResult {
    let mut app = app()?;
    ended(&mut app, task(1, "main", RunState::Waiting)?, &[]);
    asked(&mut app)?;
    let shown = screen(&app, 100, 40)?;
    assert!(shown.contains("waiting for your answer"), "{shown}");
    assert!(!shown.contains("still thinking") && !shown.contains("gpu"));
    Ok(())
}

#[test]
fn both_approval_cards_use_the_same_words_and_keys() -> TestResult {
    let mut app = app()?;
    ended(&mut app, task(1, "main", RunState::Waiting)?, &[]);
    asked(&mut app)?;
    let here = screen(&app, 100, 40)?;
    control(&mut app, 'a');
    let page = screen(&app, 100, 40)?;
    for shown in [&here, &page] {
        for text in ["Yes", "Always yes", "No", "left/right, then enter"] {
            assert!(shown.contains(text), "{text}: {shown}");
        }
    }
    press(&mut app, KeyCode::Left);
    let sent = press(&mut app, KeyCode::Enter);
    assert!(
        matches!(
            sent.as_slice(),
            [Effect::Send(Request::Decide {
                decision: protocol::Decision::Deny,
                ..
            })]
        ),
        "{sent:?}"
    );
    Ok(())
}

#[test]
fn memory_and_activity_stay_away_until_they_matter() -> TestResult {
    let mut app = app()?;
    app.prefs.everything = false;
    let header = |app: &App| -> Result<String, Box<dyn std::error::Error>> {
        Ok(screen(app, 100, 30)?.lines().take(3).collect())
    };
    let first = header(&app)?;
    assert!(!first.contains("memory") && !first.contains("activity"));
    press(&mut app, KeyCode::Char('/'));
    let menu = screen(&app, 100, 40)?;
    assert!(
        menu.contains("/goal") && !menu.contains("/context"),
        "{menu}"
    );
    app.composer.clear();
    press(&mut app, KeyCode::Tab);
    assert!(app.view == View::Work);
    assert!(screen(&app, 100, 30)?.contains("settings"));

    asked(&mut app)?;
    let waiting = header(&app)?;
    assert!(
        !waiting.contains("activity"),
        "one question is answered on home"
    );
    app.attention.activity = None;
    app.runs = (1..=5)
        .map(|id| task(id, "main", RunState::Completed))
        .collect::<Result<_, _>>()?;
    assert!(header(&app)?.contains("activity"));
    app.prefs.everything = true;
    let all = header(&app)?;
    assert!(all.contains("memory") && all.contains("activity"));
    Ok(())
}

#[test]
fn done_undone_stopped_and_failed_read_differently() -> TestResult {
    let mut app = app()?;
    let mut run = task(1, "main", RunState::Completed)?;
    run.changed = 2;
    run.files = vec!["index.html".into(), "style.css".into()];
    ended(&mut app, run.clone(), &[]);
    let shown = screen(&app, 100, 30)?;
    assert!(
        shown
            .contains("Finished, not checked: no test check is set. Changed index.html, style.css"),
        "{shown}"
    );
    assert!(shown.contains("Undo its changes") && shown.contains("More"));
    assert!(!shown.contains("Tell me if this changes"), "{shown}");

    run.changed = 0;
    run.files.clear();
    run.undone = 2;
    ended(&mut app, run.clone(), &[]);
    let shown = screen(&app, 100, 30)?;
    assert!(shown.contains("Undone. 2 files are back"), "{shown}");
    assert_eq!(crate::tui::tasks::state(&run), "undone");
    assert!(!shown.contains("Finished") && !shown.contains("Undo its"));

    run.undone = 0;
    run.status = RunState::Cancelled;
    ended(&mut app, run.clone(), &[]);
    assert!(screen(&app, 100, 30)?.contains("Stopped"));

    run.status = RunState::Completed;
    ended(&mut app, run.clone(), &[r#"read_file {"path":"a.txt"}"#]);
    let shown = screen(&app, 100, 30)?;
    assert!(shown.contains("Tell me if this changes"));
    assert!(shown.contains("Answered. No files changed"), "{shown}");
    run.kept = Some(protocol::Holding::Holds);
    ended(&mut app, run.clone(), &[r#"read_file {"path":"a.txt"}"#]);
    let shown = screen(&app, 100, 30)?;
    assert!(shown.contains("Watching"), "{shown}");

    run.kept = Some(protocol::Holding::Unproven);
    ended(&mut app, run, &[r#"edit_file {"path":"a.txt"}"#]);
    for message in &mut app.conversation {
        message.failed = vec![protocol::FailedCall {
            at: 0,
            why: "the file is read-only".into(),
        }];
    }
    let shown = screen(&app, 100, 30)?;
    assert!(
        shown.contains("Nothing changed: the change was not made")
            && shown.contains("Watching the files"),
        "{shown}"
    );
    assert!(!shown.contains("can't check"), "{shown}");
    for message in &mut app.conversation {
        message.failed[0].why = "the user denied this action".into();
    }
    let shown = screen(&app, 100, 30)?;
    assert!(
        shown.contains("Nothing changed: you said no") && !shown.contains("Answered"),
        "{shown}"
    );
    assert!(!shown.contains("the user denied"), "{shown}");
    Ok(())
}

#[test]
fn an_agent_with_no_tasks_is_not_greeted_as_an_old_friend() -> TestResult {
    let mut app = app()?;
    app.runs = vec![task(1, "sora", RunState::Completed)?];
    assert!(!screen(&app, 120, 30)?.contains("you're back"));
    app.runs = vec![task(1, "main", RunState::Completed)?];
    assert!(screen(&app, 120, 30)?.contains("you're back"));
    Ok(())
}

#[test]
fn a_stopped_answer_keeps_its_words_and_says_it_is_not_finished() -> TestResult {
    let mut app = app()?;
    let run = task(1, "main", RunState::Cancelled)?;
    ended(&mut app, run.clone(), &[]);
    app.conversation[0].content = "Venus is the".into();
    app.conversation[0].incomplete = true;
    let shown = screen(&app, 100, 30)?;
    let note = shown.find(NOT_FINISHED).ok_or("no note")?;
    assert!(note < shown.find("Venus is the").ok_or("no words")?);
    assert!(
        shown.contains("Stopped") && !shown.contains("Answered"),
        "{shown}"
    );

    let mut report = *report(run);
    report.incomplete = Some("Venus is the".into());
    app.overlay = Some(Overlay::Task(crate::tui::tasks::TaskPage::new(Box::new(
        report,
    ))));
    let shown = screen(&app, 100, 30)?;
    assert!(
        shown.contains(NOT_FINISHED) && shown.contains("Venus is the"),
        "{shown}"
    );
    assert!(!shown.contains("No answer was recorded"), "{shown}");
    Ok(())
}

#[test]
fn a_tick_only_ever_means_answered_or_passed() -> Result<(), &'static str> {
    use protocol::{CheckResult, CheckView, Ending};
    let app = app()?;
    let theme = &Theme::detect(app.prefs.theme, true, |_| None);
    let states = [
        RunState::Queued,
        RunState::Running,
        RunState::Waiting,
        RunState::Completed,
        RunState::Failed,
        RunState::Cancelled,
    ];
    let results = [
        None,
        Some(CheckResult::Passed),
        Some(CheckResult::Failing),
        Some(CheckResult::NotChecked),
    ];
    for status in states {
        for result in results {
            for flags in 0u32..16 {
                let mut run = task(1, "main", status)?;
                run.unmet = flags & 1 != 0;
                run.unshown = flags & 2 != 0;
                run.changed = u32::from(flags & 4 != 0);
                run.undone = u32::from(flags & 8 != 0);
                run.check = result.map(|result| {
                    Box::new(CheckView {
                        command: "true".into(),
                        result,
                        said: "said".into(),
                        tests_changed: Vec::new(),
                    })
                });
                let good = status == RunState::Completed
                    && !crate::tui::tasks::undone(&run)
                    && matches!(run.ending(), Some(Ending::Passed | Ending::NothingChanged));
                let (mark, _) = crate::tui::sidebar::helper_mark(&app, theme, &run, 0);
                assert!(good || mark != theme.glyphs.done, "{run:?}");
                if let Some((said, _)) = crate::tui::inline::ended(&app, theme, &run) {
                    assert!(good || !said.contains(theme.glyphs.done), "{said} {run:?}");
                    assert!(said.contains("Ran nothing"), "{said}");
                }
            }
        }
    }
    Ok(())
}

#[test]
fn what_ran_is_said_without_a_wall_of_commands() -> Result<(), &'static str> {
    let mut run = task(1, "main", RunState::Completed)?;
    assert_eq!(run.ran_line(), "Ran nothing");
    run.ran = vec!["make test (2 times)".into(), "make lint".into()];
    assert_eq!(run.ran_line(), "Ran: make test (2 times), make lint");
    run.ran = (1..=20).map(|n| format!("step {n}")).collect();
    run.ran.push("odd (not all files kept)".into());
    assert_eq!(
        run.ran_line(),
        "Ran: step 1, step 2, step 3 and 18 more (not all files kept)"
    );
    Ok(())
}

#[test]
fn a_tab_or_task_is_not_ticked_when_unchecked_or_out_of_date() -> TestResult {
    let mut app = app()?;
    let mut run = task(0, "main", RunState::Completed)?;
    run.outdated = true;
    app.runs = vec![run.clone()];
    let theme = Theme::detect(app.prefs.theme, true, |_| None);
    let mark = |app: &crate::tui::app::App, run: &protocol::RunView| {
        crate::tui::sidebar::helper_mark(app, &theme, run, 0).0
    };
    assert_ne!(mark(&app, &run), theme.glyphs.done);
    app.open(run.id, false);
    app.update(Msg::Opened(Ok(report(run.clone()))));
    let shown = screen(&app, 100, 30)?;
    assert!(shown.contains("out of date?"), "{shown}");
    run.outdated = false;
    run.changed = 1;
    run.check = Some(Box::new(protocol::CheckView {
        command: "make test".into(),
        result: protocol::CheckResult::NotChecked,
        said: "no test was run".into(),
        tests_changed: Vec::new(),
    }));
    let agent = app.agents[0].clone();
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    run.created_at = protocol::Timestamp(since.map_or(0, |d| d.as_millis() as i64));
    app.runs = vec![run];
    assert_ne!(app.mood(&agent), crate::tui::avatar::Mood::Done);
    Ok(())
}

#[test]
fn an_answer_cut_short_says_so_and_how_to_go_on() -> TestResult {
    let mut app = app()?;
    let mut run = task(1, "main", RunState::Completed)?;
    run.cut = true;
    ended(&mut app, run, &[]);
    let shown = screen(&app, 100, 30)?;
    assert!(
        shown.contains("Cut short by the budget") && shown.contains("Say continue to go on"),
        "{shown}"
    );
    assert!(!shown.contains("No files changed"), "{shown}");
    Ok(())
}

#[test]
fn a_new_user_is_shown_that_goals_exist() -> TestResult {
    let mut app = app()?;
    let home = screen(&app, 100, 30)?;
    assert!(home.contains("opens /goal"), "{home}");
    for _ in 0..3 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    assert_eq!(&*app.composer, "/goal ");

    let mut app = self::app()?;
    type_text(&mut app, "/");
    let listed = screen(&app, 100, 30)?;
    assert!(listed.contains("a bigger job: say yes once"), "{listed}");
    Ok(())
}

#[test]
fn activity_offers_stop_only_for_a_task_that_can_be_stopped() -> TestResult {
    let mut app = app()?;
    app.view = View::Runs;
    app.runs = vec![task(1, "main", RunState::Completed)?];
    let finished = screen(&app, 120, 30)?;
    assert!(!finished.contains("alt+s stop"), "{finished}");

    app.runs = vec![task(2, "main", RunState::Running)?];
    let working = screen(&app, 120, 30)?;
    assert!(working.contains("alt+s stop"), "{working}");
    Ok(())
}

#[test]
fn a_result_names_the_file_keeping_yours_left_out() -> TestResult {
    let mut app = app()?;
    let mut run = task(1, "main", RunState::Completed)?;
    run.draft = Some(protocol::DraftState::Applied);
    run.changed = 1;
    run.files = vec!["server.py".into()];
    run.left_out = vec!["store.py".into()];
    app.runs = vec![run.clone()];
    let theme = unicode(&app);
    let said = crate::tui::inline::ended(&app, &theme, &run).map(|(said, _)| said);
    assert!(
        said.as_ref()
            .is_some_and(|said| said.contains("Applied server.py. Not applied: store.py")),
        "{said:?}"
    );
    Ok(())
}
