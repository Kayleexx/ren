use super::*;

#[tokio::test]
async fn an_answer_from_a_folder_allowed_once_is_not_called_outdated_later() -> TestResult {
    let outer = tempfile::Builder::new().prefix("shared").tempdir()?;
    let file = outer.path().canonicalize()?.join("ports.txt");
    std::fs::write(&file, "billing port 9443\n")?;
    let script = json!([
        { "role": "user", "seen": "[outdated", "reply": reply("flagged") },
        { "role": "user", "contains": "read the port", "times": 1,
          "reply": calls("read_file", json!({ "path": file.to_string_lossy() })) },
        { "role": "tool", "reply": reply("the port is 9443") },
        { "role": "user", "reply": reply("plain") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.submit("main", "read the port").await?;
    let asked = first_question(&client).await?;
    assert_eq!(unfinished(&client).await?, [0], "nothing has been read yet");
    client
        .call(Request::Decide {
            operation: asked.operation,
            decision: Decision::AllowOnce,
        })
        .await?;
    client.finished(run).await?;
    assert_eq!(unfinished(&client).await?, [0usize; 0]);
    let later = client.submit("main", "thanks").await?;
    let report = client.finished(later).await?;
    assert_eq!(report.run.result.as_deref(), Some("plain"));
    assert!(!marked(&client, run).await?);
    client.runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn a_folder_outside_the_project_is_asked_about_read_watched_and_closed() -> TestResult {
    let outer = tempfile::Builder::new().prefix("shared").tempdir()?;
    let notes = outer.path().canonicalize()?;
    let file = notes.join("ports.txt");
    let line = "billing port 9443 heliotrope\n";
    std::fs::write(&file, line)?;
    std::fs::write(notes.join(".env"), "heliotrope secret\n")?;
    let script = json!([
        { "seen": "recorded r1", "reply": reply("the port is 9443") },
        { "seen": "heliotrope", "reply": call("p2", "progress", json!({ "updates": [
            { "id": "r1", "text": "the billing port", "state": "done",
              "evidence": ["billing port 9443 heliotrope"] } ] })) },
        { "reply": call("p1", "search_files",
            json!({ "query": "heliotrope", "path": notes.to_string_lossy() })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client
        .start("main", "find the billing port", Some(budget(8)))
        .await?;
    let asked = loop {
        let request = Request::Activity {
            workspace: client.workspace,
            after: protocol::EventCursor::START,
        };
        let Response::Activity(view) = client.call(request).await? else {
            return Err("no activity".into());
        };
        if let Some(asked) = view.approvals.first() {
            break asked.clone();
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };
    assert_eq!(asked.folder.as_deref(), notes.to_str());
    client
        .call(Request::Decide {
            operation: asked.operation,
            decision: protocol::Decision::AllowAlways,
        })
        .await?;
    let report = client.finished(run).await?;
    let shown = format!("{:?}", report.steps);
    assert!(!shown.contains("secret"), "{shown}");
    broken(&client, 0).await?;

    std::fs::write(&file, "billing port 8000 heliotrope\n")?;
    broken(&client, 1).await?;
    assert!(marked(&client, run).await?, "the task list says so");
    std::fs::write(&file, line)?;
    broken(&client, 0).await?;
    assert!(!marked(&client, run).await?);

    client
        .call(Request::SetPermission {
            workspace: client.workspace,
            agent: protocol::AgentName::main(),
            tool: format!("folder:{}", notes.display()),
            permission: protocol::Permission::Deny,
        })
        .await?;
    std::fs::write(&file, "nothing\n")?;
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    let view = checked(&client, run).await?;
    assert_eq!(
        view.holding,
        Holding::Unproven,
        "a closed folder is not read"
    );
    assert_eq!(view.unread.as_deref(), notes.to_str());
    assert!(!format!("{view:?}").contains("9443"), "{view:?}");
    broken(&client, 0).await?;
    client
        .call(Request::SetPermission {
            workspace: client.workspace,
            agent: protocol::AgentName::main(),
            tool: format!("folder:{}", notes.display()),
            permission: protocol::Permission::Ask,
        })
        .await?;
    let Response::Permissions(rules) = client
        .call(Request::Permissions {
            workspace: client.workspace,
            agent: protocol::AgentName::main(),
        })
        .await?
    else {
        return Err("no permissions".into());
    };
    assert!(
        !rules.iter().any(|rule| rule.tool.starts_with("folder:")),
        "asking again forgets the rule: {rules:?}"
    );
    Ok(())
}

#[tokio::test]
async fn allowing_once_covers_only_what_was_asked() -> TestResult {
    let outer = tempfile::Builder::new().prefix("shared").tempdir()?;
    let notes = outer.path().canonicalize()?;
    let (ports, pay) = (notes.join("ports.txt"), notes.join("pay.txt"));
    std::fs::write(&ports, "billing port 9443 heliotrope\n")?;
    std::fs::write(&pay, "salary 90000\n")?;
    let read = |id: &str, path: &std::path::Path| {
        call(id, "read_file", json!({ "path": path.to_string_lossy() }))
    };
    let script = json!([
        { "role": "tool", "contains": "salary", "reply": reply("leaked") },
        { "role": "tool", "contains": "denied", "reply": reply("the port is 9443") },
        { "role": "tool", "contains": "heliotrope", "times": 1, "reply": read("p2", &ports) },
        { "role": "tool", "contains": "heliotrope", "times": 1, "reply": read("p3", &pay) },
        { "reply": read("p1", &ports) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.submit("main", "find the billing port").await?;
    let asked = first_question(&client).await?;
    assert_eq!(asked.target.as_deref(), ports.to_str());
    let answer = |operation, decision| {
        client.call(Request::Decide {
            operation,
            decision,
        })
    };
    answer(asked.operation, Decision::AllowOnce).await?;
    let again = first_question(&client).await?;
    assert_eq!(again.target.as_deref(), pay.to_str());
    answer(again.operation, Decision::Deny).await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("the port is 9443"));

    client.submit("main", "find the billing port again").await?;
    let later = first_question(&client).await?;
    assert_eq!(later.target, asked.target, "a new task asks again");
    client.runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn a_file_swapped_for_a_link_while_ren_waits_is_asked_about_again() -> TestResult {
    let outer = tempfile::Builder::new().prefix("shared").tempdir()?;
    let base = outer.path().canonicalize()?;
    let (notes, private) = (base.join("notes"), base.join("private"));
    std::fs::create_dir_all(&notes)?;
    std::fs::create_dir_all(&private)?;
    std::fs::write(notes.join("a.txt"), "harmless\n")?;
    std::fs::write(private.join("a.txt"), "salary 90000\n")?;
    for (swap, decision) in [
        ("file", Decision::AllowOnce),
        ("folder", Decision::AllowOnce),
        ("folder", Decision::AllowAlways),
    ] {
        let script = json!([
            { "role": "tool", "contains": "salary", "reply": reply("leaked") },
            { "role": "tool", "reply": reply("stopped") },
            { "reply": call("p1", "read_file",
                json!({ "path": notes.join("a.txt").to_string_lossy() })) }
        ]);
        let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
        let client = fixture.start().await?;
        let run = client.submit("main", "read the note").await?;
        let asked = first_question(&client).await?;
        assert_eq!(asked.folder.as_deref(), notes.to_str());
        let (from, aside, to) = match swap {
            "file" => (
                notes.join("a.txt"),
                base.join("aside"),
                private.join("a.txt"),
            ),
            _ => (notes.clone(), base.join("aside"), private.clone()),
        };
        std::fs::rename(&from, &aside)?;
        std::os::unix::fs::symlink(&to, &from)?;
        client
            .call(Request::Decide {
                operation: asked.operation,
                decision,
            })
            .await?;
        let again = first_question(&client).await?;
        assert_eq!(again.folder.as_deref(), private.to_str(), "{swap}");
        client
            .call(Request::Decide {
                operation: again.operation,
                decision: Decision::Deny,
            })
            .await?;
        let report = client.finished(run).await?;
        assert_eq!(report.run.result.as_deref(), Some("stopped"), "{swap}");
        client.runtime.shutdown().await;
        std::fs::remove_file(&from)?;
        std::fs::rename(&aside, &from)?;
    }
    Ok(())
}

#[tokio::test]
async fn a_goal_tool_called_by_a_helper_is_refused_not_fatal() -> TestResult {
    for name in ["progress", "stop_helper"] {
        let script = json!([
            { "role": "tool", "contains": "only for a goal", "reply": reply("carried on") },
            { "role": "tool", "contains": "carried on", "reply": reply("done") },
            { "role": "user", "contains": "assist",
              "reply": calls(name, json!({ "call": "x", "updates": [
                { "id": "r1", "text": "t", "state": "pending" } ] })) },
            { "role": "user", "reply": calls("delegate",
                json!({ "agent": "sora", "task": "assist" })) }
        ]);
        let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
        let client = fixture.start().await?;
        client.agent("sora").await?;
        client
            .permit("main", "delegate", protocol::Permission::Allow)
            .await?;
        let run = client.submit("main", "hello").await?;
        let report = client.finished(run).await?;
        assert_eq!(report.run.result.as_deref(), Some("done"), "{report:?}");
        client.runtime.shutdown().await;
    }
    Ok(())
}

#[tokio::test]
async fn an_agent_searches_and_opens_only_addresses_it_was_given() -> TestResult {
    let base = site()?;
    let script = json!([
        { "seen": "private network", "reply": reply("release heliotrope is 4.2") },
        { "seen": "denied this action", "reply": call("w4", "web_fetch",
            json!({ "url": format!("{base}/moved") })) },
        { "seen": "heliotrope 4.2", "reply": call("w3", "web_fetch",
            json!({ "url": "http://127.0.0.1:1/a?data=private" })) },
        { "seen": "title: Release", "reply": call("w2", "web_fetch",
            json!({ "url": format!("{base}/release") })) },
        { "reply": call("w1", "web_search", json!({ "query": "newest release" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let service = Some(base);
    client.call(Request::SetWebSearch { service }).await?;
    let run = client
        .start("main", "what is the newest release", None)
        .await?;
    client
        .until(run, |r| r.run.status == RunState::Waiting)
        .await?;
    let asked = client
        .activity()
        .await?
        .approvals
        .pop()
        .ok_or("not asked")?;
    let private = Some("http://127.0.0.1:1/a?data=private");
    assert_eq!(asked.target.as_deref(), private, "{asked:?}");
    let refuse = Request::Decide {
        operation: asked.operation,
        decision: Decision::Deny,
    };
    client.call(refuse).await?;
    let report = client.finished(run).await?;
    let shown = format!("{:?}", report.steps);
    assert_eq!(report.run.status, RunState::Completed, "{shown}");
    assert_eq!(shown.matches("web_fetch").count(), 3, "{shown}");
    Ok(())
}
