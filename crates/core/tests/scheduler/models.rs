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
