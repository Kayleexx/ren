use super::*;

#[test]
fn one_claim_wins_and_an_expired_worker_cannot_write_or_revive() -> TestResult {
    let (_temp, _lock, mut database, workspace, clock) = timed()?;
    let (run, agent) = database.submit(workspace, &AgentName::main(), &task("q")?, request(1))?;
    let first = database.claim(run)?.ok_or("not claimed")?;
    assert!(database.claim(run)?.is_none(), "two owners");
    assert!(matches!(database.next_run(agent)?, Next::Leased(_)));
    assert!(database.heartbeat(&first)?);
    let invocation = begin(&mut database, &first)?.ok_or("revoked")?;

    // A paused worker, or a clock that jumped forward.
    clock.set(Timestamp(10_000_000));
    assert!(!database.heartbeat(&first)?, "an expired lease was revived");
    assert!(matches!(
        database.complete(&first, invocation, &answer("late", Vec::new())),
        Err(StorageError::Superseded)
    ));
    let second = database.claim(run)?.ok_or("not reclaimed")?;
    assert!(second.fence > first.fence);
    // Even a clock that jumps back cannot give the old owner its rights again.
    clock.set(Timestamp(1_001));
    assert!(!database.heartbeat(&first)?);
    assert!(matches!(
        database.complete(&first, invocation, &answer("late", Vec::new())),
        Err(StorageError::Superseded)
    ));
    assert!(matches!(
        database.fail(&first, "mine"),
        Err(StorageError::Superseded)
    ));
    assert_eq!(database.run(run)?.status, RunState::Running);
    Ok(())
}

#[test]
fn a_clean_stop_is_not_counted_as_a_crash() -> TestResult {
    let (_temp, _lock, mut database, workspace) = configured()?;
    let (run, _) = database.submit(workspace, &AgentName::main(), &task("q")?, request(1))?;
    for _ in 0..12 {
        assert!(database.claim(run)?.is_some());
        database.release_claims()?;
    }
    assert_eq!(database.inspect_run(run)?.recoveries, 0);
    finish_run(&mut database, run, "done")?;
    assert_eq!(database.run(run)?.status, RunState::Completed);
    Ok(())
}

#[test]
fn delegation_waits_releases_the_claim_and_returns_the_answer_once() -> TestResult {
    let (_temp, _lock, mut database, workspace) = configured()?;
    another(&mut database, workspace, "sora", 100)?;
    let main = AgentName::main();
    let (parent, parent_agent) = database.submit(workspace, &main, &task("big")?, request(1))?;
    let ask = call(
        "delegate",
        serde_json::json!({"agent": "sora", "task": "part"}),
    );
    let (execution, operations) = turn(&mut database, parent, &[(&ask, Effect::Internal)])?;
    assert_eq!(
        database.authorize(&execution, operations[0], "delegate")?,
        Authorization::Asked
    );
    assert!(database.suspend(&execution)?);
    assert!(database.needs_user(parent)?);
    database.decide(operations[0], Decision::AllowOnce)?;
    // A second answer, as from another terminal, changes nothing.
    assert!(database.decide(operations[0], Decision::Deny).is_err());

    let execution = database.claim(parent)?.ok_or("not resumed")?;
    assert_eq!(
        database.authorize(&execution, operations[0], "delegate")?,
        Authorization::Allowed
    );
    assert_eq!(
        database.delegate(&execution, operations[0], &to_helper("sora", "part"))?,
        Ok(())
    );
    // A retry after a crash finds the same child instead of making another.
    assert_eq!(
        database.delegate(&execution, operations[0], &to_helper("sora", "part"))?,
        Ok(())
    );
    assert!(database.suspend(&execution)?);
    let report = database.inspect_run(parent)?;
    assert_eq!(report.children.len(), 1);
    let child = report.children[0].id;
    assert_eq!(
        database.run(parent)?.waiting.as_deref(),
        Some("waiting on other agents")
    );
    assert_eq!(database.next_run(parent_agent)?, Next::Idle);
    // Delegated work never becomes the agent's conversation.
    assert!(database.conversation(workspace, &name("sora")?)?.is_empty());

    finish_run(&mut database, child, "42")?;
    let execution = database.claim(parent)?.ok_or("not resumed")?;
    let last = database
        .transcript(&execution, usize::MAX)?
        .pop()
        .ok_or("empty")?;
    assert_eq!(last.message.content, "@sora answered:\n42");
    assert!(!database.suspend(&execution)?);
    Ok(())
}

#[test]
fn delegation_is_bounded_acyclic_and_cancelled_with_its_parent() -> TestResult {
    let (_temp, _lock, mut database, workspace) = configured()?;
    for (n, who) in ["a", "b", "c"].into_iter().enumerate() {
        another(&mut database, workspace, who, 100 + n as u128)?;
    }
    let main = AgentName::main();
    let (root, _) = database.submit(workspace, &main, &task("big")?, request(1))?;
    let calls: Vec<ToolCall> = (0..6)
        .map(|n| ToolCall {
            id: format!("d{n}"),
            ..call("delegate", serde_json::json!({}))
        })
        .collect();
    let asked: Vec<(&ToolCall, Effect)> = calls.iter().map(|c| (c, Effect::Internal)).collect();
    let (execution, operations) = turn(&mut database, root, &asked)?;
    // Itself, and an unknown name.
    assert!(
        database
            .delegate(&execution, operations[0], &to_helper("main", "x"))?
            .is_err()
    );
    assert!(
        database
            .delegate(&execution, operations[0], &to_helper("nobody", "x"))?
            .is_err()
    );
    for operation in &operations[..4] {
        assert_eq!(
            database.delegate(&execution, *operation, &to_helper("a", "x"))?,
            Ok(())
        );
    }
    assert!(
        database
            .delegate(&execution, operations[4], &to_helper("b", "x"))?
            .is_err(),
        "fan-out"
    );
    assert!(database.suspend(&execution)?);

    let child = database.inspect_run(root)?.children[0].id;
    let (execution, operations) = turn(&mut database, child, &asked[..2])?;
    // Waiting agents upstream would never answer.
    assert!(
        database
            .delegate(&execution, operations[0], &to_helper("main", "x"))?
            .is_err()
    );
    assert_eq!(
        database.delegate(&execution, operations[0], &to_helper("b", "y"))?,
        Ok(())
    );
    assert!(database.suspend(&execution)?);
    let grandchild = database.inspect_run(child)?.children[0].id;
    let deepest = database.claim(grandchild)?.ok_or("not claimed")?;
    assert!(database.delegates(&deepest)?.is_empty(), "depth");

    database.cancel(root)?;
    for run in [root, child, grandchild] {
        assert_eq!(database.run(run)?.status, RunState::Cancelled);
    }
    assert!(matches!(database.heartbeat(&deepest), Ok(false)));
    assert_eq!(
        count(
            &database,
            "SELECT count(*) FROM runs WHERE status != 'cancelled'"
        )?,
        0
    );
    Ok(())
}

#[test]
fn agents_waiting_on_each_other_still_take_delegated_work() -> TestResult {
    let (_temp, _lock, mut database, workspace) = configured()?;
    another(&mut database, workspace, "sora", 100)?;
    let (main_run, main) =
        database.submit(workspace, &AgentName::main(), &task("a")?, request(1))?;
    let (sora_run, sora) = database.submit(workspace, &name("sora")?, &task("b")?, request(2))?;
    for (run, other) in [(main_run, "sora"), (sora_run, "main")] {
        let ask = call("delegate", serde_json::json!({}));
        let (execution, operations) = turn(&mut database, run, &[(&ask, Effect::Internal)])?;
        assert_eq!(
            database.delegate(&execution, operations[0], &to_helper(other, "help"))?,
            Ok(())
        );
        assert!(database.suspend(&execution)?);
    }
    // Later user tasks queue behind the waiting one; delegated ones do not.
    database.submit(workspace, &AgentName::main(), &task("later")?, request(3))?;
    let Next::Run(for_main) = database.next_run(main)? else {
        return Err("deadlock".into());
    };
    assert!(database.run(for_main)?.parent.is_some());
    finish_run(&mut database, for_main, "helped")?;
    // That resumes sora's own task, which goes first; then the work delegated to sora.
    assert!(matches!(database.next_run(sora)?, Next::Run(run) if run == sora_run));
    finish_run(&mut database, sora_run, "done")?;
    let Next::Run(for_sora) = database.next_run(sora)? else {
        return Err("deadlock".into());
    };
    finish_run(&mut database, for_sora, "helped")?;
    assert!(matches!(database.next_run(main)?, Next::Run(run) if run == main_run));
    Ok(())
}

#[test]
fn withdrawing_a_permission_wakes_only_dependents_and_blocks_without_the_notice() -> TestResult {
    let (_temp, lock, mut database, workspace) = configured()?;
    let main = AgentName::main();
    another(&mut database, workspace, "sora", 100)?;
    let (reader, _) = database.submit(workspace, &main, &task("a")?, request(1))?;
    let (other, _) = database.submit(workspace, &name("sora")?, &task("b")?, request(2))?;
    let read = call("read_file", serde_json::json!({"path": "x"}));
    let (execution, operations) = turn(&mut database, reader, &[(&read, Effect::ReadOnly)])?;
    assert_eq!(
        database.authorize(&execution, operations[0], "read_file")?,
        Authorization::Allowed
    );
    database.finish_tool(&execution, operations[0], &read.id, true, "contents")?;
    let invocation = begin(&mut database, &execution)?.ok_or("revoked")?;
    let bystander = database.claim(other)?.ok_or("not claimed")?;

    let affected = database.set_permission(workspace, &main, "read_file", Permission::Deny)?;
    assert_eq!(affected, [reader], "only runs that used it are named");
    // The notice is dropped and the daemon restarts: the commit still refuses.
    drop(database);
    let (mut database, _) = Database::open(&lock)?;
    database.complete(&execution, invocation, &answer("secret", Vec::new()))?;
    let view = database.run(reader)?;
    assert_eq!(view.status, RunState::Failed);
    assert!(view.result.is_none());
    assert!(view.error.is_some_and(|e| e.contains("read_file")));
    assert!(begin(&mut database, &bystander)?.is_some());

    // Another tool is not run for a task whose earlier input was withdrawn.
    database.set_permission(workspace, &main, "read_file", Permission::Allow)?;
    let (late, _) = database.submit(workspace, &main, &task("d")?, request(4))?;
    let sum = call("calculator", serde_json::json!({"expression": "1+1"}));
    let both = [(&read, Effect::ReadOnly), (&sum, Effect::Pure)];
    let (execution, operations) = turn(&mut database, late, &both)?;
    database.authorize(&execution, operations[0], "read_file")?;
    database.set_permission(workspace, &main, "read_file", Permission::Deny)?;
    assert_eq!(
        database.authorize(&execution, operations[1], "calculator")?,
        Authorization::Revoked
    );
    assert_eq!(database.run(late)?.status, RunState::Failed);

    // A later call is refused outright, and the tool is no longer offered.
    let (next, _) = database.submit(workspace, &main, &task("c")?, request(3))?;
    let (execution, operations) = turn(&mut database, next, &[(&read, Effect::ReadOnly)])?;
    assert_eq!(
        database.authorize(&execution, operations[0], "read_file")?,
        Authorization::Denied
    );
    assert!(!database.offered(&execution)?.0.contains(&Tool::ReadFile));
    Ok(())
}

#[test]
fn an_unknown_external_outcome_is_never_replayed() -> TestResult {
    let (_temp, _lock, mut database, workspace) = configured()?;
    let (run, agent) =
        database.submit(workspace, &AgentName::main(), &task("send")?, request(1))?;
    // No shipped tool is external; this stands in for one.
    let send = call("send_message", serde_json::json!({"to": "someone"}));
    let (execution, operations) = turn(&mut database, run, &[(&send, Effect::External)])?;

    // The daemon dies after the intent and before the outcome.
    database.recover()?;
    assert!(database.claim(run)?.is_none());
    assert_eq!(database.run(run)?.status, RunState::Waiting);
    assert_eq!(database.next_run(agent)?, Next::Idle);
    assert!(matches!(
        database.finish_tool(&execution, operations[0], &send.id, true, "x"),
        Err(StorageError::Superseded)
    ));
    let question = database
        .inspect_run(run)?
        .approvals
        .pop()
        .ok_or("not asked")?;
    assert_eq!(question.kind, ApprovalKind::Outcome);
    assert!(database.decide(operations[0], Decision::AllowOnce).is_err());
    database.decide(operations[0], Decision::Happened)?;
    let execution = database.claim(run)?.ok_or("not resumed")?;
    let last = database
        .transcript(&execution, usize::MAX)?
        .pop()
        .ok_or("empty")?;
    assert!(last.message.content.contains("did happen"));
    assert_eq!(count(&database, "SELECT count(*) FROM tool_operations")?, 1);

    // Cancelling keeps saying the action may have happened.
    let (run, _) = database.submit(workspace, &AgentName::main(), &task("again")?, request(2))?;
    database.cancel(execution.run)?;
    turn(&mut database, run, &[(&send, Effect::External)])?;
    database.cancel(run)?;
    assert_eq!(
        count(
            &database,
            "SELECT count(*) FROM tool_operations WHERE status = 'needs_resolution'"
        )?,
        1
    );
    Ok(())
}

#[test]
fn activity_reports_only_what_happened_since_the_cursor() -> TestResult {
    let (_temp, _lock, mut database, workspace) = configured()?;
    let main = AgentName::main();
    let (old, _) = database.submit(workspace, &main, &task("old")?, request(1))?;
    finish_run(&mut database, old, "x")?;
    let seen = database.activity(workspace, EventCursor::START)?;
    assert!(seen.items.is_empty());
    assert!(database.activity(workspace, seen.cursor)?.items.is_empty());
    let (done, _) = database.submit(workspace, &main, &task("new")?, request(2))?;
    finish_run(&mut database, done, "y")?;
    let (asking, _) = database.submit(workspace, &main, &task("ask")?, request(3))?;
    let ask = call("delegate", serde_json::json!({}));
    let (execution, operations) = turn(&mut database, asking, &[(&ask, Effect::Internal)])?;
    database.authorize(&execution, operations[0], "delegate")?;
    database.suspend(&execution)?;
    let news = database.activity(workspace, seen.cursor)?;
    let told: Vec<(ActivityKind, RunId)> = news.items.iter().map(|i| (i.kind, i.run.id)).collect();
    assert_eq!(
        told,
        [
            (ActivityKind::Waiting, asking),
            (ActivityKind::Completed, done)
        ]
    );
    assert_eq!(news.approvals.len(), 1);
    Ok(())
}

#[test]
fn a_full_queue_refuses_new_work_without_dropping_accepted_work() -> TestResult {
    let (_temp, _lock, mut database, workspace) = configured()?;
    let main = AgentName::main();
    let mut accepted = Vec::new();
    let refused = loop {
        let n = accepted.len() as u128 + 1;
        match database.submit(workspace, &main, &task("q")?, request(n)) {
            Ok((run, _)) => accepted.push(run),
            Err(error) => break error,
        }
        assert!(accepted.len() <= 100, "unbounded");
    };
    assert!(refused.to_string().contains("32 unfinished"), "{refused}");
    // Resubmitting an accepted request still finds it, and finishing one makes room.
    let (again, _) = database.submit(workspace, &main, &task("q")?, request(1))?;
    assert_eq!(again, accepted[0]);
    finish_run(&mut database, accepted[0], "done")?;
    database.submit(workspace, &main, &task("q")?, request(500))?;
    for run in &accepted[1..] {
        assert_eq!(database.run(*run)?.status, RunState::Queued);
    }
    Ok(())
}

#[test]
fn a_change_names_only_the_unfinished_runs_that_used_that_input() -> TestResult {
    let (_temp, _lock, mut database, workspace) = configured()?;
    let main = AgentName::main();
    let (storage, _) = database.submit(workspace, &main, &task("a")?, request(1))?;
    let (network, _) = database.submit(workspace, &main, &task("b")?, request(2))?;
    // Keys shaped like later inputs: the mechanism does not care what they name.
    database.write(|tx| {
        notice::depend(tx, storage, "topic:storage")?;
        notice::depend(tx, network, "topic:network")
    })?;
    let told = database.write(|tx| notice::advance(tx, "topic:storage"))?;
    assert_eq!(told, [storage]);
    // Using it again does not hide that it moved, and several changes stay one pending entry.
    database.write(|tx| {
        notice::advance(tx, "topic:storage")?;
        notice::depend(tx, storage, "topic:storage")
    })?;
    let pending = database.write(|tx| notice::changed(tx, storage))?;
    assert_eq!(pending, [("topic:storage".to_owned(), 2)]);
    assert!(
        database
            .write(|tx| notice::changed(tx, network))?
            .is_empty()
    );
    // A search scope that moved is recorded, not fatal; an input nobody can check blocks the run.
    assert!(!database.enforce(storage)?);
    database.write(|tx| {
        notice::depend(tx, storage, "unknown:input")?;
        notice::advance(tx, "unknown:input")
    })?;
    assert!(database.enforce(storage).is_err());
    database.cancel(storage)?;
    assert!(
        database
            .write(|tx| notice::advance(tx, "topic:storage"))?
            .is_empty()
    );
    Ok(())
}

#[test]
fn delegation_to_an_agent_with_a_full_queue_is_refused_plainly() -> TestResult {
    let (_temp, _lock, mut database, workspace) = configured()?;
    another(&mut database, workspace, "sora", 1000)?;
    let sora = name("sora")?;
    let mut n = 0;
    while database
        .submit(workspace, &sora, &task("q")?, request(n + 1))
        .is_ok()
    {
        n += 1;
        assert!(n <= 100, "unbounded");
    }
    let (run, _) = database.submit(workspace, &AgentName::main(), &task("a")?, request(2000))?;
    let ask = call("delegate", serde_json::json!({}));
    let (execution, operations) = turn(&mut database, run, &[(&ask, Effect::Internal)])?;
    let refused = database.delegate(&execution, operations[0], &to_helper("sora", "more"))?;
    assert_eq!(
        refused,
        Err("@sora has too much unfinished work".to_owned())
    );
    assert!(database.inspect_run(run)?.children.is_empty());
    Ok(())
}

#[test]
fn agents_made_before_avatars_get_one_and_keep_everything_else() -> TestResult {
    let (_temp, lock) = data()?;
    let path = lock.directory().database_path();
    let mut old = rusqlite::Connection::open(&path)?;
    migrate::apply(&mut old, &migrate::MIGRATIONS[..4])?;
    old.execute_batch(
        "INSERT INTO workspaces (id, root, created_at) VALUES ('w', '/w', 0);
         INSERT INTO agents (id, workspace_id, name, status, created_at)
             VALUES ('a', 'w', 'main', 'ready', 7), ('b', 'w', 'sora', 'resting', 8);",
    )?;
    drop(old);
    let read = |database: &Database| -> Result<Vec<(String, String, i64, u32)>, rusqlite::Error> {
        database
            .connection
            .prepare("SELECT name, status, created_at, avatar FROM agents ORDER BY rowid")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect()
    };
    let (database, migration) = Database::open(&lock)?;
    assert_eq!(
        migration,
        Migration::Upgraded {
            from: 4,
            to: SCHEMA_VERSION
        }
    );
    let upgraded = read(&database)?;
    let kept: Vec<_> = upgraded
        .iter()
        .map(|a| (a.0.as_str(), a.1.as_str(), a.2))
        .collect();
    assert_eq!(kept, [("main", "ready", 7), ("sora", "resting", 8)]);
    for (.., bits) in &upgraded {
        let look = protocol::Avatar::from_bits(*bits);
        assert!(look.creature < protocol::Avatar::CREATURES, "{look:?}");
        assert!(look.colour < protocol::Avatar::COLOURS, "{look:?}");
        assert!(look.face < protocol::Avatar::FACES, "{look:?}");
    }
    drop(database);
    assert_eq!(read(&Database::open(&lock)?.0)?, upgraded);
    Ok(())
}

#[test]
fn each_new_agent_gets_its_own_stored_look() -> TestResult {
    let (_temp, _lock, mut database, workspace) = configured()?;
    for n in 0..24 {
        database.create_agent(
            workspace,
            &name(&format!("a{n}"))?,
            &protocol::Purpose::try_from("p".to_owned())?,
            request(100 + n),
        )?;
    }
    let looks: std::collections::HashSet<u32> = database
        .list_agents(workspace)?
        .iter()
        .map(|a| a.avatar.bits())
        .collect();
    assert!(looks.len() > 8, "only {} looks", looks.len());
    let again = database.agent(workspace, &name("a0")?)?;
    assert_eq!(
        database.agent(workspace, &name("a0")?)?.avatar,
        again.avatar
    );
    Ok(())
}

#[test]
fn a_task_and_its_helpers_spend_from_one_budget() -> TestResult {
    let (_temp, _lock, mut database, workspace) = configured()?;
    another(&mut database, workspace, "sora", 100)?;
    let (parent, _) = database.submit(workspace, &AgentName::main(), &task("big")?, request(1))?;
    let ask = call(
        "delegate",
        serde_json::json!({"agent": "sora", "task": "part"}),
    );
    let (execution, operations) = turn(&mut database, parent, &[(&ask, Effect::Internal)])?;
    assert_eq!(
        database.authorize(&execution, operations[0], "delegate")?,
        Authorization::Asked
    );
    assert!(database.suspend(&execution)?);
    database.decide(operations[0], Decision::AllowOnce)?;
    let execution = database.claim(parent)?.ok_or("not resumed")?;
    database.authorize(&execution, operations[0], "delegate")?;
    assert_eq!(
        database.delegate(&execution, operations[0], &to_helper("sora", "part"))?,
        Ok(())
    );
    assert!(database.suspend(&execution)?);
    let child = database.inspect_run(parent)?.children[0].id;
    database.connection.execute(
        "UPDATE model_invocations SET reserved = (SELECT tokens - 1 FROM objectives)",
        [],
    )?;
    let helper = database.claim(child)?.ok_or("helper not claimed")?;
    let begun = database.begin_invocation(&helper, usize::MAX, |_| {
        Ok(((), "{}".to_owned(), Vec::new(), Vec::new()))
    })?;
    assert!(
        matches!(begun, Begin::Stopped(reason) if reason.contains("token budget")),
        "a helper had a budget of its own"
    );
    Ok(())
}
