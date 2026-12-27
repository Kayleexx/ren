use super::{
    stalls::{budget, stopped},
    *,
};
use protocol::{AgentView, OwnModel};

fn own(fixture: &Fixture, name: &str, script: serde_json::Value) -> TestResult<ModelSettings> {
    let path = fixture.temp.path().join(name);
    std::fs::write(&path, script.to_string())?;
    Ok(ModelSettings::Mock { script: path })
}

async fn give(client: &Client, agent: &str, model: Option<OwnModel>) -> TestResult<AgentView> {
    let request = Request::AgentModel {
        workspace: client.workspace,
        name: AgentName::try_from(agent.to_owned())?,
        model,
    };
    match client.call(request).await? {
        Response::Agent(agent) => Ok(*agent),
        other => Err(format!("{other:?}").into()),
    }
}

fn coordinator() -> serde_json::Value {
    json!([
        { "seen": "from the other model", "reply": reply("combined") },
        { "seen": "has not allowed work to pass", "reply": reply("did it alone") },
        { "contains": "Helpers still working", "reply": reply("waiting") },
        { "contains": "secret question", "reply": reply("answered by the workspace model") },
        { "reply": calls("delegate", json!({ "agent": "sora", "task": "look inside" })) }
    ])
}

#[tokio::test]
async fn work_passes_between_model_servers_only_where_the_user_allowed_it() -> TestResult {
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), coordinator())?;
    let mut client = fixture.start().await?;
    client.agent("sora").await?;
    client.allow_delegation("main").await?;
    let settings = own(
        &fixture,
        "sora.json",
        json!([{ "reply": reply("from the other model") }]),
    )?;
    for (allowed, expected) in [(false, "did it alone"), (true, "combined")] {
        let model = OwnModel {
            settings: settings.clone(),
            takes_outside_work: allowed,
        };
        let agent = give(&client, "sora", Some(model.clone())).await?;
        assert_eq!(agent.model, Some(model));
        client.runtime.shutdown().await;
        drop(client);
        client = fixture.start().await?;
        client.new_conversation("main").await?;
        let run = client.start("main", "coordinate", Some(budget())).await?;
        let report = client.until(run, stopped).await?;
        assert_eq!(report.run.result.as_deref(), Some(expected), "{report:?}");
        let models = report.objective.ok_or("no objective")?.models;
        let used = models.iter().filter(|m| m.calls > 0).count();
        assert_eq!(used, 1 + usize::from(allowed), "{models:?}");
    }
    let direct = client.submit("sora", "a direct question").await?;
    let report = client.finished(direct).await?;
    assert_eq!(report.run.result.as_deref(), Some("from the other model"));
    Ok(())
}

#[tokio::test]
async fn an_agent_without_its_own_model_does_not_follow_a_helpers_model_server() -> TestResult {
    let workspace = json!([{ "reply": reply("unused") }]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), workspace)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.agent("kai").await?;
    client.allow_delegation("sora").await?;
    let settings = own(
        &fixture,
        "sora.json",
        json!([
            { "seen": "has not allowed work to pass", "reply": reply("did it alone") },
            { "contains": "look inside", "reply": reply("kai ran on the other server") },
            { "seen": "kai ran on the other server", "reply": reply("combined") },
            { "reply": calls("delegate", json!({ "agent": "kai", "task": "look inside" })) }
        ]),
    )?;
    let model = OwnModel {
        settings,
        takes_outside_work: false,
    };
    give(&client, "sora", Some(model)).await?;
    let run = client.submit("sora", "get help").await?;
    let report = client.finished(run).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("did it alone"),
        "{report:?}"
    );
    assert!(report.children.is_empty(), "{report:?}");
    Ok(())
}

#[tokio::test]
async fn an_agents_own_model_outlives_an_edit_and_a_workspace_switch_until_it_is_removed()
-> TestResult {
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), coordinator())?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    let settings = own(&fixture, "sora.json", json!([{ "reply": reply("own") }]))?;
    let model = OwnModel {
        settings,
        takes_outside_work: false,
    };
    let given = give(&client, "sora", Some(model.clone())).await?;
    let edit = Request::EditAgent {
        workspace: client.workspace,
        name: AgentName::try_from("sora".to_owned())?,
        purpose: Some(Purpose::try_from("something else".to_owned())?),
        expected: given.version,
        avatar: None,
    };
    let Response::Agent(edited) = client.call(edit).await? else {
        return Err("no agent".into());
    };
    assert_eq!(
        (edited.model, edited.purpose.as_str()),
        (Some(model), "something else")
    );
    let run = client.submit("sora", "a secret question").await?;
    assert_eq!(
        client.finished(run).await?.run.result.as_deref(),
        Some("own")
    );

    assert_eq!(give(&client, "sora", None).await?.model, None);
    let run = client.submit("sora", "a secret question").await?;
    let answer = client.finished(run).await?.run.result;
    assert_eq!(answer.as_deref(), Some("answered by the workspace model"));
    let refused = give(&client, "main", None).await;
    assert!(refused.is_err_and(|e| e.to_string().contains("workspace model")));
    Ok(())
}

#[tokio::test]
async fn learning_never_shows_a_conversation_to_a_model_that_did_not_have_it() -> TestResult {
    let wrong = json!([
        { "contains": "Friday", "reply": { "terminal_error": "asked the wrong model" } },
        { "reply": reply("ok") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), wrong)?;
    let client = fixture.start().await?;
    client.learning(Some(true)).await?;
    client.agent("sora").await?;
    let right = json!([extraction(0), { "reply": reply("ok") }]);
    let model = OwnModel {
        settings: own(&fixture, "sora.json", right)?,
        takes_outside_work: false,
    };
    give(&client, "sora", Some(model)).await?;
    let run = client.submit("sora", TELLING).await?;
    client.finished(run).await?;
    assert_eq!(client.note(FACT).await?.status, MemoryStatus::Current);

    client.new_conversation("sora").await?;
    client.learning(Some(false)).await?;
    client.learning(Some(true)).await?;
    let run = client.submit("sora", TELLING).await?;
    client.finished(run).await?;
    let elsewhere = own(
        &fixture,
        "third.json",
        json!([{ "reply": { "terminal_error": "was shown the conversation" } }]),
    )?;
    let model = OwnModel {
        settings: elsewhere,
        takes_outside_work: false,
    };
    give(&client, "sora", Some(model)).await?;
    timeout(DEADLINE, async {
        while client.learning(None).await?.pending > 0 {
            sleep(Duration::from_millis(100)).await;
        }
        TestResult::Ok(())
    })
    .await??;
    assert_eq!(client.learning(None).await?.last_error, None);
    Ok(())
}

#[tokio::test]
async fn withdrawing_outside_work_stops_a_helper_that_was_already_working() -> TestResult {
    let mut script = coordinator();
    let rules = script.as_array_mut().ok_or("no rules")?;
    rules.insert(
        0,
        json!({ "seen": "was withdrawn", "reply": reply("finished without it") }),
    );
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.allow_delegation("main").await?;
    let settings = own(
        &fixture,
        "sora.json",
        json!([{ "delay_ms": 1500, "reply": reply("from the other model") }]),
    )?;
    let allowed = |takes_outside_work| {
        Some(OwnModel {
            settings: settings.clone(),
            takes_outside_work,
        })
    };
    give(&client, "sora", allowed(true)).await?;
    let run = client.start("main", "coordinate", Some(budget())).await?;
    client
        .until(run, |r| {
            r.children.iter().any(|c| c.status == RunState::Running)
        })
        .await?;
    give(&client, "sora", allowed(false)).await?;
    let report = client.until(run, stopped).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("finished without it"),
        "{report:?}"
    );
    let helper = report.children.first().ok_or("no helper")?;
    assert_eq!(helper.status, RunState::Failed, "{helper:?}");
    assert!(
        helper
            .error
            .as_deref()
            .is_some_and(|e| e.contains("cannot be taken back")),
        "{helper:?}"
    );
    assert_eq!(helper.result, None);
    Ok(())
}

#[tokio::test]
async fn a_hosted_agent_is_never_left_to_redo_by_itself() -> TestResult {
    let script = json!([{ "reply": reply("done") }]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    let run = client.start("sora", "say done", None).await?;
    client.finished(run).await?;
    assert_eq!(client.inspect(run).await?.run.kept, None);
    let keep = Request::Keep { run, on: true };
    client.call(keep).await?;
    let kept = client.inspect(run).await?.run.kept;
    assert!(kept.is_some(), "the screen is told it is kept");
    let hosted = OwnModel {
        settings: serde_json::from_value(json!({
            "provider": "openai-compatible",
            "name": "far",
            "endpoint": "https://api.example.com/v1",
        }))?,
        takes_outside_work: false,
    };
    give(&client, "sora", Some(hosted)).await?;
    let refused = client.call(Request::Auto { run, on: true }).await;
    assert!(
        format!("{refused:?}").contains("on this computer"),
        "{refused:?}"
    );
    Ok(())
}

fn price_list() -> TestResult<(String, std::sync::Arc<std::sync::atomic::AtomicUsize>)> {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let base = format!("http://0.0.0.0:{}/v1", listener.local_addr()?.port());
    let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = std::sync::Arc::clone(&asked);
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut request = String::new();
            if BufReader::new(&stream).read_line(&mut request).is_err() {
                continue;
            }
            let (status, body) = if request.starts_with("GET /v1/models") {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let pricing = json!({ "prompt": "0.000001", "completion": "0.000002" });
                let models = json!({ "data": [{ "id": "priced", "pricing": pricing }] });
                ("200 OK", models.to_string())
            } else {
                ("400 Bad Request", "{}".to_owned())
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    Ok((base, asked))
}

#[tokio::test]
async fn a_goal_learns_its_models_price_by_itself_and_asks_only_once() -> TestResult {
    let (endpoint, asked) = price_list()?;
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), json!([]))?;
    let older = json!({ &endpoint: { "models": [], "fetched_at": 0 } });
    std::fs::create_dir_all(fixture.data())?;
    std::fs::write(fixture.data().join("models.json"), older.to_string())?;
    let client = fixture.start().await?;
    let model = ModelSettings::openai("priced".to_owned().try_into()?, endpoint.try_into()?, None);
    client.agent("sora").await?;
    let own = OwnModel {
        settings: model,
        takes_outside_work: false,
    };
    assert_eq!(
        give(&client, "sora", Some(own)).await?.price,
        protocol::Price::Unknown
    );
    client.submit("sora", "a plain task").await?;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let count = || asked.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(count(), 0, "a plain task needs no price");

    let run = client.start("sora", "a goal", Some(budget())).await?;
    let paid = |report: &RunReport| {
        let models = report.objective.iter().flat_map(|goal| &goal.models);
        models.map(|model| model.price).any(|price| {
            price
                == protocol::Price::Paid {
                    input: 1_000_000,
                    output: 2_000_000,
                }
        })
    };
    let report = client.until(run, paid).await?;
    let goal = report.objective.ok_or("no goal")?;
    assert!(goal.cost_ceiling().is_some_and(|(_, most)| most > 0.0));
    assert_eq!(count(), 1);
    let Response::Agents(agents) = client
        .call(Request::ListAgents {
            workspace: client.workspace,
        })
        .await?
    else {
        return Err("no agents".into());
    };
    assert!(
        agents
            .iter()
            .any(|a| matches!(a.price, protocol::Price::Paid { .. }))
    );
    Ok(())
}
