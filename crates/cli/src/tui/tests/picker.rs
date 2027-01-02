use super::*;
use crate::tui::setup::PROVIDERS;

fn gateway(model: &str) -> Result<ModelSettings, &'static str> {
    Ok(ModelSettings::openai(
        model.to_owned().try_into()?,
        Endpoint::try_from("https://ai-gateway.vercel.sh/v1".to_owned())?,
        Some("AI_GATEWAY_API_KEY".to_owned().try_into()?),
    ))
}

fn offered(id: &str, tools: Option<bool>) -> RemoteModel {
    RemoteModel {
        id: id.into(),
        name: None,
        context_tokens: None,
        max_output_tokens: None,
        tools,
        price: Price::Unknown,
    }
}

fn picking() -> Result<App, Box<dyn std::error::Error>> {
    let mut app = app()?;
    if let Some(workspace) = &mut app.workspace {
        workspace.model = gateway("z/current")?;
    }
    app.prefs.models = vec![gateway("z/current")?, gateway("y/before")?];
    type_text(&mut app, "/model");
    let asked = press(&mut app, KeyCode::Enter);
    let provider = asked.iter().find_map(|effect| match effect {
        Effect::Connect { provider, key, .. } if key.0.is_empty() => Some(*provider),
        _ => None,
    });
    let provider = provider.ok_or("the current provider was not asked")?;
    assert_eq!(PROVIDERS[provider].name, "Vercel AI Gateway");
    let access = HostedProvider {
        endpoint: Endpoint::try_from("https://ai-gateway.vercel.sh/v1".to_owned())?,
        server: ServerKind::Generic,
        api_key_env: Some("AI_GATEWAY_API_KEY".to_owned().try_into()?),
        stored_key: false,
    };
    let list = ModelList {
        models: vec![
            offered("a/chat-only", Some(false)),
            offered("b/silent", None),
            offered("c/tools", Some(true)),
            offered("y/before", Some(true)),
            offered("z/current", Some(true)),
        ],
        fetched_at: 0,
        sign_in: None,
    };
    app.update(Msg::Listed(Ok((access, list))));
    Ok(app)
}

fn chosen(app: &mut App) -> Option<String> {
    match press(app, KeyCode::Enter).as_slice() {
        [Effect::Probe(ModelSettings::OpenaiCompatible { name, .. })] => {
            Some(name.as_str().to_owned())
        }
        _ => None,
    }
}

#[test]
fn models_in_use_come_first_then_recent_then_able_and_the_rest_wait() -> TestResult {
    let mut app = picking()?;
    let shown = screen(&app, 100, 36)?;
    let at = |text: &str| shown.find(text).ok_or(format!("{text}\n{shown}"));
    assert!(at("z/current")? < at("y/before")? && at("y/before")? < at("c/tools")?);
    assert!(at("in use now")? < at("used before")?);
    assert!(at("c/tools")? < at("Show 2 more")?);
    assert!(
        !shown.contains("chat-only") && !shown.contains("b/silent"),
        "{shown}"
    );
    press(&mut app, KeyCode::End);
    assert_eq!(chosen(&mut app), None);
    let all = screen(&app, 100, 36)?;
    assert!(
        all.contains("a/chat-only") && all.contains("b/silent"),
        "{all}"
    );
    assert!(all.contains("cannot read files or act"), "{all}");
    for word in ["context ?", "tools ?", "not published"] {
        assert!(!all.contains(word), "{all}");
    }
    let mut app = picking()?;
    assert_eq!(chosen(&mut app).as_deref(), Some("z/current"));
    Ok(())
}

#[test]
fn search_looks_through_every_model_and_an_exact_name_can_be_typed() -> TestResult {
    let mut app = picking()?;
    type_text(&mut app, "chat");
    assert!(screen(&app, 100, 36)?.contains("a/chat-only"));
    assert_eq!(chosen(&mut app).as_deref(), Some("a/chat-only"));
    let mut app = picking()?;
    type_text(&mut app, "new/model-9");
    let shown = screen(&app, 100, 36)?;
    assert!(
        shown.contains("Use \"new/model-9\"") && shown.contains("not in the list"),
        "{shown}"
    );
    assert_eq!(chosen(&mut app).as_deref(), Some("new/model-9"));
    Ok(())
}

#[test]
fn a_provider_that_says_nothing_about_its_models_shows_them_all() -> TestResult {
    let mut app = picking()?;
    let access = HostedProvider {
        endpoint: Endpoint::try_from("https://api.openai.com/v1".to_owned())?,
        server: ServerKind::Generic,
        api_key_env: None,
        stored_key: true,
    };
    press(&mut app, KeyCode::F(5));
    let list = ModelList {
        models: vec![offered("a/one", None), offered("b/two", None)],
        fetched_at: 0,
        sign_in: None,
    };
    app.update(Msg::Listed(Ok((access, list))));
    let shown = screen(&app, 100, 36)?;
    assert!(
        shown.contains("a/one") && shown.contains("b/two") && !shown.contains("more"),
        "{shown}"
    );
    Ok(())
}

#[test]
fn a_model_that_was_set_up_is_remembered_once_and_first() -> TestResult {
    let mut app = app()?;
    for name in ["a", "b", "a", "c", "d", "e", "f"] {
        let mut workspace = app.workspace.clone().ok_or("no workspace")?;
        workspace.model = gateway(name)?;
        let effects = app.update(Msg::Resolved(Ok(workspace)));
        assert!(effects.iter().any(|e| matches!(e, Effect::SavePrefs)));
    }
    let names: Vec<String> = app.prefs.models.iter().map(|m| m.describe()).collect();
    assert_eq!(names.len(), 5, "{names:?}");
    assert!(
        names[0].contains('f') && names[4].contains('a'),
        "{names:?}"
    );
    Ok(())
}

#[test]
fn changing_a_local_model_lists_the_one_in_use_first_and_switches_nothing_by_itself() -> TestResult
{
    let mut app = app()?;
    let mut used = ModelSettings::openai(
        "used:4b".to_owned().try_into()?,
        Endpoint::try_from("http://127.0.0.1:11434/v1".to_owned())?,
        None,
    );
    if let ModelSettings::OpenaiCompatible { server, .. } = &mut used {
        *server = protocol::ServerKind::Ollama;
    }
    if let Some(workspace) = &mut app.workspace {
        workspace.model = used;
    }
    let mut discovery = found(None);
    let mut second = discovery.servers[0].models[0].clone();
    second.name = "used:4b".into();
    second.recommended = false;
    discovery.servers[0].models.push(second);
    type_text(&mut app, "/model");
    press(&mut app, KeyCode::Enter);
    app.update(Msg::Discovered(Ok(discovery)));
    let shown = screen(&app, 100, 36)?;
    assert!(!shown.contains("hey, i'm ren."), "{shown}");
    let used = shown.find("used:4b").ok_or(shown.clone())?;
    assert!(used < shown.find("tiny:latest").ok_or(shown.clone())?);
    assert!(shown.contains("in use now"), "{shown}");
    Ok(())
}
