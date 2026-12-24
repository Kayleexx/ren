use super::{
    memory::{draft, edit, private, started},
    *,
};

type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;

#[test]
fn crossing_a_validity_boundary_rejects_a_result_without_any_new_write() -> Outcome {
    let (temp, lock) = data()?;
    let clock = Arc::new(ManualClock::new(Timestamp(10)));
    let (mut db, _) = Database::open_with(
        &lock,
        Box::new(SequentialIds::default()),
        Box::new(Shared(clock.clone())),
    )?;
    let workspace = db
        .setup(
            temp.path(),
            &ModelSettings::Mock {
                script: "/s".into(),
            },
            false,
        )?
        .id;
    db.remember(workspace, &private(
        "graph: gateway | primary_store | amber | 1 | 20\ngraph: gateway | primary_store | cobalt | 20", "main",
    )?, request(1))?;
    assert!(db.project_connections()?);
    let run = started(&mut db, workspace, "main", "gateway", 2)?;
    let (invocation, before) = graph_context(&mut db, &run)?;
    assert!(before.connections[0].text.contains("amber"));
    clock.set(Timestamp(20));
    assert_eq!(
        db.complete(&run, invocation, &answer("amber", vec![]))?,
        Committed::Outdated("a knowledge connection changed")
    );
    let (_, after) = graph_context(&mut db, &run)?;
    assert!(after.connections[0].text.contains("cobalt"));
    Ok(())
}

#[test]
fn a_failed_projection_batch_leaves_durable_work_for_restart() -> Outcome {
    let (_temp, lock, mut db, workspace) = configured()?;
    for (i, line) in [
        "graph: gateway | uses | identity",
        "graph: identity | uses | keys",
    ]
    .into_iter()
    .enumerate()
    {
        db.remember(workspace, &private(line, "main")?, request(i as u128 + 1))?;
    }
    db.connection.execute_batch(
        "CREATE TEMP TRIGGER fail_second_edge BEFORE INSERT ON knowledge_edges
         WHEN (SELECT count(*) FROM knowledge_edges) = 1 BEGIN SELECT RAISE(ABORT, 'injected interruption'); END;",
    )?;
    assert!(db.project_connections().is_err());
    assert_eq!(count(&db, "SELECT count(*) FROM knowledge_edges")?, 0);
    assert_eq!(count(&db, "SELECT count(*) FROM knowledge_pending")?, 2);
    drop(db);
    let (mut db, _) = Database::open(&lock)?;
    assert!(db.project_connections()?);
    assert!(!db.project_connections()?);
    assert_eq!(count(&db, "SELECT count(*) FROM knowledge_edges")?, 2);
    Ok(())
}

#[test]
fn a_cyclic_neighborhood_stops_at_two_hops_and_ignores_another_project() -> Outcome {
    let (temp, _lock, mut db, workspace) = configured()?;
    for (index, line) in [
        "graph: gateway | depends_on | identity",
        "graph: identity | depends_on | gateway",
        "graph: identity | depends_on | tokens",
        "graph: tokens | depends_on | unrelated",
    ]
    .iter()
    .enumerate()
    {
        db.remember(
            workspace,
            &private(line, "main")?,
            request(20 + index as u128),
        )?;
    }
    assert!(db.project_connections()?);
    let run = started(
        &mut db,
        workspace,
        "main",
        "describe the system and explain how gateway works",
        1,
    )?;
    let (invocation, snapshot) = graph_context(&mut db, &run)?;
    assert_eq!(snapshot.connections.len(), 3);
    assert!(
        snapshot
            .connections
            .iter()
            .all(|claim| !claim.text.contains("unrelated"))
    );
    let path = temp.path().join("project-b");
    std::fs::create_dir(&path)?;
    let other = db.resolve(&path, true)?.id;
    db.remember(
        other,
        &draft("graph: gateway | depends_on | another-project"),
        request(9),
    )?;
    assert_eq!(
        db.complete(&run, invocation, &answer("identity", vec![]))?,
        Committed::Accepted
    );
    Ok(())
}

#[test]
fn graph_budget_interrupts_a_read_without_poisoning_the_transaction() -> Outcome {
    let (_temp, _lock, mut db, _) = configured()?;
    db.write(|tx| {
        let limited = super::super::graph::bounded(tx, || Ok(tx.query_row(
            "WITH RECURSIVE counter(n) AS (VALUES (0) UNION ALL SELECT n + 1 FROM counter WHERE n < 1000000)
             SELECT sum(n) FROM counter",
            [], |row| row.get::<_, i64>(0),
        )?))?;
        assert!(limited.is_none());
        let after: i64 = tx.query_row("SELECT 1", [], |row| row.get(0))?;
        assert_eq!(after, 1);
        Ok(())
    })?;
    Ok(())
}

#[test]
fn graph_history_rebuild_and_forget_follow_the_source() -> Outcome {
    use protocol::{ConnectionQuery, Timestamp};
    let (_temp, _lock, mut db, workspace) = configured()?;
    another(&mut db, workspace, "sora", 90)?;
    let main = name("main")?;
    let sora = name("sora")?;
    let note = db.remember(
        workspace,
        &private(
            "Backend evidence\ngraph: production=Production | uses | postgres=PostgreSQL | 10",
            "main",
        )?,
        request(1),
    )?;
    let mut query = ConnectionQuery {
        memory: Some(note.id),
        ..ConnectionQuery::default()
    };
    assert!(db.connections(workspace, &main, &query)?.lagging);
    assert!(!db.connections(workspace, &sora, &query)?.lagging);
    assert!(db.project_connections()?);
    let old = db.connections(workspace, &main, &query)?;
    assert_eq!(old.claims[0].object, "postgres");
    assert!(db.connections(workspace, &sora, &query)?.claims.is_empty());
    let note = db.revise(workspace, note.id, note.revision, &edit(
        "Migration confirmed\ngraph: production=Production | uses | postgres=PostgreSQL | 10 | 20\ngraph: production=Production | uses | sqlite=SQLite | 20",
    ))?;
    let behind = db.connections(workspace, &main, &query)?;
    assert!(behind.claims.is_empty() && behind.lagging);
    assert!(db.project_connections()?);
    let current = db.connections(workspace, &main, &query)?;
    assert_eq!(current.claims[0].object, "sqlite");
    query.valid_at = Some(Timestamp(19));
    assert_eq!(
        db.connections(workspace, &main, &query)?.claims[0].object,
        "postgres"
    );
    query.valid_at = Some(Timestamp(25));
    query.recorded_through = Some(old.claims[0].recorded_sequence);
    assert_eq!(
        db.connections(workspace, &main, &query)?.claims[0].object,
        "postgres"
    );
    db.connection.execute("DELETE FROM knowledge_edges", [])?;
    db.rebuild_connections()?;
    while db.project_connections()? {}
    assert_eq!(db.connections(workspace, &main, &query)?.claims, old.claims);
    db.forget(workspace, note.id, note.revision)?;
    assert!(db.connections(workspace, &main, &query)?.claims.is_empty());
    assert_eq!(
        db.connection
            .query_row("SELECT count(*) FROM knowledge_annotations", [], |r| r
                .get::<_, i64>(0))?,
        0
    );
    Ok(())
}

fn graph_context(db: &mut Database, execution: &Execution) -> Outcome<(InvocationId, Snapshot)> {
    match db.begin_invocation(execution, usize::MAX, |snapshot| {
        Ok((snapshot, "{}".to_owned(), Vec::new(), Vec::new()))
    })? {
        Begin::Ready(invocation, snapshot) => Ok((invocation, snapshot)),
        _ => Err("expected a prepared call".into()),
    }
}

#[test]
fn a_graph_query_that_was_empty_rejects_a_new_match_before_projection() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    let run = started(&mut db, workspace, "main", "gateway", 1)?;
    let (invocation, snapshot) = graph_context(&mut db, &run)?;
    assert!(snapshot.connections.is_empty());
    let fact = db.remember(
        workspace,
        &private(
            "graph: gateway=Gateway | verifies_with | identity=Identity",
            "main",
        )?,
        request(2),
    )?;
    assert!(db.connections_pending()?);
    assert_eq!(
        db.complete(&run, invocation, &answer("no verifier", vec![]))?,
        Committed::Outdated("a knowledge connection changed")
    );
    let (invocation, snapshot) = graph_context(&mut db, &run)?;
    assert_eq!(snapshot.connections[0].id, fact.id.to_string());
    assert!(snapshot.connections[0].text.contains("Identity"));
    assert!(db.project_connections()?);
    assert_eq!(
        db.complete(&run, invocation, &answer("Identity", vec![]))?,
        Committed::Accepted
    );
    Ok(())
}

#[test]
fn graph_context_carried_by_history_is_checked_and_a_stale_summary_is_omitted() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    let fact = db.remember(
        workspace,
        &private(
            "graph: gateway=Gateway | verifies_with | amber=Amber",
            "main",
        )?,
        request(1),
    )?;
    assert!(db.project_connections()?);
    let first = started(&mut db, workspace, "main", "gateway", 2)?;
    let (invocation, snapshot) = graph_context(&mut db, &first)?;
    assert_eq!(snapshot.connections.len(), 1);
    assert_eq!(
        db.complete(&first, invocation, &answer("Amber", vec![]))?,
        Committed::Accepted
    );
    let next = started(&mut db, workspace, "main", "continue the report", 3)?;
    let (invocation, carried) = graph_context(&mut db, &next)?;
    assert!(carried.history.iter().any(|entry| entry.run == first.run));
    assert!(carried.earlier.iter().any(|entry| entry.run == first.run));
    assert!(carried.connections.is_empty());
    db.revise(
        workspace,
        fact.id,
        fact.revision,
        &edit("graph: gateway=Gateway | verifies_with | cobalt=Cobalt"),
    )?;
    assert_eq!(
        db.complete(&next, invocation, &answer("Amber", vec![]))?,
        Committed::Outdated("a knowledge connection changed")
    );
    let (_, repaired) = graph_context(&mut db, &next)?;
    assert!(repaired.history.iter().all(|entry| entry.run != first.run));
    assert!(repaired.earlier.iter().all(|entry| entry.run != first.run));
    Ok(())
}

#[test]
fn aliases_and_graph_paths_cannot_bridge_private_and_shared_scopes() -> Outcome {
    use protocol::ConnectionQuery;
    let (_temp, _lock, mut db, workspace) = configured()?;
    another(&mut db, workspace, "sora", 90)?;
    for agent in ["main", "sora"] {
        db.set_permission(workspace, &name(agent)?, "shared_memory", Permission::Allow)?;
    }
    db.remember(
        workspace,
        &draft("graph: gateway=Gateway | depends_on | identity=Identity"),
        request(1),
    )?;
    db.remember(
        workspace,
        &private(
            "graph: identity=Identity | depends_on | secret=Restricted",
            "sora",
        )?,
        request(2),
    )?;
    db.remember(
        workspace,
        &private("graph: shadow=Identity | depends_on | vault=Vault", "sora")?,
        request(3),
    )?;
    assert!(db.project_connections()?);
    let query = ConnectionQuery {
        alias: Some("IDENTITY".into()),
        ..ConnectionQuery::default()
    };
    let main = db.connections(workspace, &name("main")?, &query)?;
    assert_eq!(main.claims.len(), 1);
    assert!(!main.lagging && !main.limited && !main.claims[0].private);
    let run = started(&mut db, workspace, "main", "gateway", 4)?;
    let (_, context) = graph_context(&mut db, &run)?;
    assert_eq!(context.connections.len(), 1);
    assert!(!context.connections[0].text.contains("Restricted"));
    assert_eq!(
        db.connections(workspace, &name("sora")?, &query)?
            .claims
            .len(),
        3
    );
    db.set_permission(workspace, &name("main")?, "shared_memory", Permission::Deny)?;
    let historical = ConnectionQuery {
        recorded_through: Some(main.claims[0].recorded_sequence),
        ..query
    };
    assert!(
        db.connections(workspace, &name("main")?, &historical)?
            .claims
            .is_empty()
    );
    Ok(())
}

#[test]
fn a_question_with_no_filter_lists_recent_claims_the_reader_may_see() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    another(&mut db, workspace, "sora", 90)?;
    db.remember(
        workspace,
        &private("graph: rend | primary_store | sqlite=SQLite", "main")?,
        request(1),
    )?;
    db.remember(
        workspace,
        &private("graph: vault=Vault | part_of | secret=Restricted", "sora")?,
        request(2),
    )?;
    assert!(db.project_connections()?);
    let everything = protocol::ConnectionQuery::default();
    let main = db.connections(workspace, &name("main")?, &everything)?;
    assert_eq!(main.claims.len(), 1);
    assert_eq!(main.claims[0].object_label, "SQLite");
    let sora = db.connections(workspace, &name("sora")?, &everything)?;
    assert_eq!(sora.claims.len(), 1);
    assert_eq!(sora.claims[0].object_label, "Restricted");
    for n in 3..90 {
        db.remember(
            workspace,
            &private(&format!("graph: node{n} | part_of | ren=Ren"), "main")?,
            request(n),
        )?;
    }
    assert!(db.project_connections()?);
    let then = protocol::ConnectionQuery {
        recorded_through: Some(main.claims[0].recorded_sequence),
        ..everything
    };
    let earlier = db.connections(workspace, &name("main")?, &then)?;
    assert_eq!(earlier.claims.len(), 1);
    assert_eq!(earlier.claims[0].object_label, "SQLite");
    Ok(())
}

#[test]
fn every_older_claim_is_reachable_page_by_page_without_splitting_a_note() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    let mut expected = std::collections::BTreeSet::new();
    for number in 0..90 {
        let line = format!("graph: service-{number} | uses | sqlite");
        let note = db.remember(workspace, &private(&line, "main")?, request(number + 1))?;
        expected.insert(note.id.to_string());
    }
    while db.project_connections()? {}
    let agent = AgentName::try_from("main".to_owned())?;
    let mut query = protocol::ConnectionQuery::default();
    let mut seen = std::collections::BTreeSet::new();
    let mut pages = 0;
    loop {
        let view = db.connections(workspace, &agent, &query)?;
        assert!(view.claims.len() <= 16);
        assert_eq!(view.next.is_some(), view.limited);
        for claim in &view.claims {
            assert!(seen.insert(claim.memory.to_string()));
        }
        pages += 1;
        match view.next {
            Some(next) => query.before = Some(next),
            None => break,
        }
    }
    assert!(pages > 5);
    assert_eq!(seen, expected);
    Ok(())
}

#[test]
fn part_of_a_name_finds_only_what_the_reader_may_see() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    db.create_agent(
        workspace,
        &AgentName::try_from("sora".to_owned())?,
        &Purpose::try_from("test".to_owned())?,
        request(1),
    )?;
    let mine = "graph: gateway | primary_store | sqlite\ngraph: gateway | uses | sqlparser";
    db.remember(workspace, &private(mine, "main")?, request(2))?;
    db.remember(
        workspace,
        &private("graph: vault | uses | sqlcipher", "sora")?,
        request(3),
    )?;
    for number in 0..200 {
        let line = format!("graph: hub-{number} | uses | sqlite");
        db.remember(workspace, &private(&line, "main")?, request(100 + number))?;
    }
    while db.project_connections()? {}
    let main = AgentName::try_from("main".to_owned())?;
    let found = db.entities(workspace, &main, "SQL")?;
    let names: Vec<_> = found.matches.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["sqlite", "sqlparser"]);
    assert!(!found.more);
    let hubs = db.entities(workspace, &main, "hub-")?;
    assert_eq!(hubs.matches.len(), 8);
    assert!(hubs.more);
    assert!(db.entities(workspace, &main, "cipher")?.matches.is_empty());
    assert!(db.entities(workspace, &main, "").is_err());
    Ok(())
}

#[test]
fn periods_from_separate_notes_read_together_and_only_overlaps_are_disputed() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    let main = AgentName::try_from("main".to_owned())?;
    let mut lines = vec![
        "graph: prod | primary_store | postgres | 10 | 20".to_owned(),
        "graph: prod | primary_store | sqlite | 20".to_owned(),
        "graph: prod | uses | rust".to_owned(),
    ];
    for (number, line) in lines.iter().enumerate() {
        db.remember(
            workspace,
            &private(line, "main")?,
            request(number as u128 + 1),
        )?;
    }
    while db.project_connections()? {}
    let mut query = protocol::ConnectionQuery {
        entity: Some("prod".to_owned()),
        ..Default::default()
    };
    let now = db.connections(workspace, &main, &query)?;
    assert_eq!(now.claims.len(), 2);
    assert!(now.claims.iter().all(|claim| !claim.conflicting));
    query.periods = true;
    let all = db.connections(workspace, &main, &query)?;
    assert_eq!(all.claims.len(), 3);
    assert!(all.claims.iter().all(|claim| !claim.conflicting));
    lines = vec!["graph: prod | primary_store | mysql".to_owned()];
    lines.extend((0..20).map(|n| format!("graph: prod | uses | library-{n}")));
    for (number, line) in lines.iter().enumerate() {
        db.remember(
            workspace,
            &private(line, "main")?,
            request(number as u128 + 50),
        )?;
    }
    while db.project_connections()? {}
    let first = db.connections(workspace, &main, &query)?;
    query.before = first.next;
    let second = db.connections(workspace, &main, &query)?;
    let disputed: Vec<_> = first
        .claims
        .iter()
        .chain(&second.claims)
        .filter(|claim| claim.conflicting)
        .map(|claim| claim.object.as_str())
        .collect();
    assert_eq!(disputed, ["mysql", "sqlite"]);
    Ok(())
}

#[test]
fn a_connection_note_is_found_by_the_words_written_in_it() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    let note = private(
        "graph: gateway=Edge Gateway | depends_on | cache=Cache",
        "main",
    )?;
    let note = db.remember(workspace, &note, request(1))?;
    for query in ["Edge Gateway", "cache", "depends_on"] {
        let found = db.memories(workspace, Some(query), false, 10)?;
        assert_eq!(found.len(), 1, "{query}");
        assert_eq!(found[0].id, note.id, "{query}");
    }
    assert!(
        db.memories(workspace, Some("nowhere"), false, 10)?
            .is_empty()
    );
    Ok(())
}

#[test]
fn a_badly_written_connection_is_told_how_to_write_one() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    let refused = db
        .remember(
            workspace,
            &private("graph: gateway uses identity", "main")?,
            request(1),
        )
        .err()
        .ok_or("a bad connection was accepted")?;
    assert!(
        refused.to_string().contains("a connection is written like"),
        "{refused}"
    );
    Ok(())
}
