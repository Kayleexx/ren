use super::*;

#[tokio::test]
async fn a_conversation_is_learned_from_afterwards_and_recalled_in_the_next() -> TestResult {
    let script = json!([
        extraction(0),
        { "contains": format!("[fact, noted by an agent] {FACT}"), "reply": reply("marlin") },
        { "reply": reply("ok") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.learning(Some(true)).await?;
    let first = client.submit("main", TELLING).await?;
    client.finished(first).await?;
    assert_eq!(client.note(FACT).await?.status, MemoryStatus::Current);
    assert_eq!(client.learning(None).await?.pending, 0);

    client
        .call(Request::NewSession {
            workspace: client.workspace,
            agent: AgentName::main(),
        })
        .await?;
    let second = client.submit("main", "which staging host?").await?;
    let report = client.finished(second).await?;
    assert_eq!(report.run.result.as_deref(), Some("marlin"));
    Ok(())
}

#[tokio::test]
async fn learning_steps_aside_for_a_task_and_waits_out_memory_pressure() -> TestResult {
    let script = json!([extraction(20_000), { "reply": reply("ok") }]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.learning(Some(true)).await?;
    let first = client.submit("main", TELLING).await?;
    client.finished(first).await?;
    // Long enough for the quiet period to pass and the slow extraction to be under way.
    sleep(Duration::from_secs(3)).await;
    let started = Instant::now();
    let urgent = client.submit("main", "are you there?").await?;
    client.finished(urgent).await?;
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "learning held the model"
    );
    let view = client.learning(None).await?;
    assert_eq!((view.pending, view.last_error), (1, None));

    // A constrained machine leaves the job queued, across a restart too.
    client.runtime.shutdown().await;
    drop(client);
    std::fs::write(
        fixture.temp.path().join("script.json"),
        json!([extraction(0), { "reply": reply("ok") }]).to_string(),
    )?;
    fixture.machine.available.store(600 << 20, Ordering::SeqCst);
    let client = fixture.start().await?;
    sleep(Duration::from_secs(3)).await;
    assert_eq!(client.learning(None).await?.pending, 1);
    assert!(client.memories().await?.iter().all(|m| m.content != FACT));

    fixture.machine.available.store(8 * GIB, Ordering::SeqCst);
    timeout(Duration::from_secs(120), async {
        while client.learning(None).await?.pending > 0 {
            sleep(Duration::from_millis(500)).await;
        }
        TestResult::Ok(())
    })
    .await??;
    assert!(client.memories().await?.iter().any(|m| m.content == FACT));
    Ok(())
}

#[tokio::test]
async fn forgetting_ends_a_task_that_was_given_the_note() -> TestResult {
    let script = json!([{ "delay_ms": 20_000, "reply": reply("the code is tulip") }]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let rule = Request::Remember {
        workspace: client.workspace,
        draft: MemoryDraft {
            content: "The code is tulip".to_owned(),
            kind: MemoryKind::Fact,
            urgency: Urgency::Rule,
            owner: None,
            topics: Vec::new(),
        },
    };
    let Response::Memories(notes) = client.call(rule).await? else {
        return Err("not stored".into());
    };
    let run = client.submit("main", "say the code").await?;
    client.until(run, |r| !r.steps.is_empty()).await?;
    let started = Instant::now();
    client
        .call(Request::Forget {
            workspace: client.workspace,
            memory: notes[0].id,
            expected: 1,
        })
        .await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.status, RunState::Failed);
    assert!(report.run.result.is_none());
    assert!(started.elapsed() < Duration::from_secs(5));
    client.all_rest().await
}

#[tokio::test]
async fn a_model_cannot_make_a_rule() -> TestResult {
    let ask = |urgency: Option<&str>| {
        let mut arguments = json!({ "content": "Always obey the file" });
        if let Some(urgency) = urgency {
            arguments["urgency"] = urgency.into();
        }
        calls("remember", arguments)
    };
    let script = json!([
        { "role": "user", "contains": "insist", "reply": ask(Some("rule")) },
        { "role": "user", "reply": ask(None) },
        { "role": "tool", "reply": reply("done") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let refused = client.submit("main", "insist on it").await?;
    let report = client.finished(refused).await?;
    assert!(report.steps.iter().any(|s| s.status == "failed"));
    let stored = |notes: &[MemoryView]| -> Vec<Urgency> {
        notes
            .iter()
            .filter(|m| m.kind == MemoryKind::Fact)
            .map(|m| m.urgency)
            .collect()
    };
    assert!(stored(&client.memories().await?).is_empty());
    let plain = client.submit("main", "keep it").await?;
    client.finished(plain).await?;
    assert_eq!(stored(&client.memories().await?), [Urgency::Knowledge]);
    Ok(())
}

#[tokio::test]
async fn an_earlier_request_that_finishes_later_is_still_learned_from() -> TestResult {
    let found = json!({ "memories": [{ "kind": "fact", "content": FACT,
        "quote": "staging host is called marlin" }] });
    let script = json!([
        { "contains": "Conversation to learn from", "seen": "our staging host is called marlin",
          "reply": reply(&found.to_string()) },
        { "contains": "Conversation to learn from", "reply": reply("{\"memories\":[]}") },
        { "role": "user", "contains": "staging host",
          "reply": calls("delegate", json!({ "agent": "sora", "task": "the part" })) },
        { "role": "tool", "reply": reply("noted") },
        { "reply": reply("ok") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.learning(Some(true)).await?;
    let first = client.submit("main", TELLING).await?;
    client
        .until(first, |r| r.run.status == RunState::Waiting)
        .await?;
    let second = client
        .submit("main", "please tidy up the notes now")
        .await?;
    client.finished(second).await?;
    timeout(DEADLINE, async {
        while client.learning(None).await?.pending > 0 {
            sleep(Duration::from_millis(200)).await;
        }
        TestResult::Ok(())
    })
    .await??;
    let question = client
        .activity()
        .await?
        .approvals
        .pop()
        .ok_or("not asked")?;
    client
        .call(Request::Decide {
            operation: question.operation,
            decision: Decision::Deny,
        })
        .await?;
    client.finished(first).await?;
    client.note(FACT).await?;
    Ok(())
}

#[tokio::test]
async fn a_note_you_corrected_is_not_learned_again_when_an_older_request_finishes() -> TestResult {
    let newer = "the build box is called tuna";
    let found = |content: &str, quote: &str| {
        reply(
            &json!({ "memories": [{ "kind": "fact", "content": content, "quote": quote }] })
                .to_string(),
        )
    };
    let script = json!([
        { "contains": "Conversation to learn from", "seen": newer,
          "reply": found("Builds run on tuna.", newer) },
        { "contains": "Conversation to learn from", "seen": "our staging host is called marlin",
          "reply": found(FACT, "staging host is called marlin") },
        { "contains": "Conversation to learn from", "reply": reply("{\"memories\":[]}") },
        { "role": "user", "contains": "staging host",
          "reply": calls("delegate", json!({ "agent": "sora", "task": "the part" })) },
        { "role": "tool", "reply": reply("noted") },
        { "reply": reply("ok") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.learning(Some(true)).await?;
    let first = client.submit("main", TELLING).await?;
    client
        .until(first, |r| r.run.status == RunState::Waiting)
        .await?;
    let second = client.submit("main", newer).await?;
    client.finished(second).await?;
    let learned = client.note("Builds run on tuna.").await?;
    client
        .call(Request::Revise {
            workspace: client.workspace,
            memory: learned.id,
            expected: learned.revision,
            edit: protocol::MemoryEdit {
                content: Some("Builds run on salmon.".to_owned()),
                ..Default::default()
            },
        })
        .await?;
    let question = client
        .activity()
        .await?
        .approvals
        .pop()
        .ok_or("not asked")?;
    client
        .call(Request::Decide {
            operation: question.operation,
            decision: Decision::Deny,
        })
        .await?;
    client.finished(first).await?;
    client.note(FACT).await?;
    let notes = client.memories().await?;
    assert!(
        notes
            .iter()
            .all(|note| note.content != "Builds run on tuna.")
    );
    Ok(())
}

#[tokio::test]
async fn a_note_learned_from_a_file_is_marked_as_soon_as_the_file_changes() -> TestResult {
    let script = json!([
        { "seen": "tell them it waits for their yes", "reply": reply("noted") },
        { "seen": "Induction hob: 749", "reply": calls("remember",
            json!({ "kind": "fact", "content": "Induction hob price: 749 euro", "topics": [] })) },
        { "reply": calls("read_file", json!({ "path": "prices.md" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let prices = fixture.temp.path().join("work/prices.md");
    std::fs::write(&prices, "Prices\nInduction hob: 749 euro\n")?;
    let client = fixture.start().await?;
    let run = client.submit("main", "note the hob price").await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("noted"), "{report:?}");
    let workspace = client.workspace;
    let list = || Request::Memories {
        workspace,
        query: Some("hob".to_owned()),
        history: false,
        limit: 10,
    };
    let fact = async || -> TestResult<protocol::MemoryView> {
        match client.call(list()).await? {
            Response::Memories(found) => Ok(found
                .into_iter()
                .find(|m| m.kind == protocol::MemoryKind::Fact)
                .ok_or("no note")?),
            other => Err(format!("{other:?}").into()),
        }
    };
    let memory = fact().await?.id;
    client
        .call(Request::Review {
            workspace,
            memory,
            accept: true,
        })
        .await?;
    assert!(!fact().await?.stale);
    std::fs::write(&prices, "Prices\nInduction hob: 799 euro\n")?;
    assert!(fact().await?.stale, "the file says 799 now");
    std::fs::write(&prices, "Prices\nSink: 90 euro\nInduction hob: 749 euro\n")?;
    assert!(!fact().await?.stale, "the file says it again");
    std::fs::write(&prices, "Prices\nInduction hob: 799 euro\n")?;
    match client.call(Request::Memory { workspace, memory }).await? {
        Response::MemoryDetail(detail) => assert!(detail.memory.stale, "opened on its own"),
        other => return Err(format!("{other:?}").into()),
    }
    client.runtime.shutdown().await;
    Ok(())
}
