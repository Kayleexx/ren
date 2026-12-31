use super::*;

#[test]
fn learning_publishes_once_and_only_quoted_claims_become_current() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    let run = spoke(&mut db, workspace, "our staging host is called marlin", 1)?;
    let job = db.next_learn_job()?.ok_or("nothing queued")?;
    let found = [
        candidate(
            "The staging host is marlin",
            "staging host is called marlin",
            None,
        ),
        candidate("The team likes Fridays", "we love fridays", None),
    ];
    assert_eq!(db.publish_learned(&job, &found)?, Published::Done(2));
    // The same job again, as after a crash before it was marked done in memory.
    assert_eq!(db.publish_learned(&job, &found)?, Published::Stale);
    assert!(db.next_learn_job()?.is_none());

    let notes = listed(&db, workspace)?;
    let status = |text: &str| notes.iter().find(|m| m.content == text).map(|m| m.status);
    assert_eq!(
        status("The staging host is marlin"),
        Some(MemoryStatus::Current)
    );
    // Nothing said it, so it waits for the user.
    assert_eq!(
        status("The team likes Fridays"),
        Some(MemoryStatus::Proposed)
    );
    let learned = notes.iter().find(|m| m.status == MemoryStatus::Current);
    let detail = db.memory(workspace, learned.ok_or("none")?.id)?;
    assert!(notes.iter().all(|m| m.urgency == Urgency::Knowledge));
    assert!(detail.memory.owner.is_some(), "learned notes are private");
    assert!(
        detail.evidence.iter().all(|e| e.run == Some(run.run)),
        "{detail:?}"
    );

    // Saying it again adds evidence, not a second note.
    spoke(
        &mut db,
        workspace,
        "remember the staging host is called marlin",
        2,
    )?;
    let job = db.next_learn_job()?.ok_or("nothing queued")?;
    assert_eq!(db.publish_learned(&job, &found[..1])?, Published::Done(0));
    Ok(())
}

#[test]
fn a_learning_problem_is_gone_once_learning_works_again() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    another(&mut db, workspace, "sora", 90)?;
    spoke(&mut db, workspace, "the api listens on port 8000", 1)?;
    for _ in 0..3 {
        let job = db.next_learn_job()?.ok_or("nothing queued")?;
        db.learn_failed(&job, "the model did not reply with JSON")?;
    }
    assert!(db.learning(workspace)?.last_error.is_some());

    let run = started(&mut db, workspace, "sora", "we deploy on fridays", 2)?;
    answered(&mut db, &run, "understood")?;
    let job = db.next_learn_job()?.ok_or("nothing queued")?;
    db.publish_learned(&job, &[])?;
    assert_eq!(db.learning(workspace)?.last_error, None);
    Ok(())
}

#[test]
fn a_late_or_overreaching_job_cannot_overwrite_what_the_user_holds() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    spoke(&mut db, workspace, "the api listens on port 8000", 1)?;
    let job = db.next_learn_job()?.ok_or("nothing queued")?;
    db.publish_learned(
        &job,
        &[candidate(
            "The API port is 8000",
            "listens on port 8000",
            None,
        )],
    )?;

    spoke(&mut db, workspace, "the api now listens on port 9000", 2)?;
    let slow = db.next_learn_job()?.ok_or("nothing queued")?;
    let note: MemoryId = parse_id(slow.known[0].id.clone())?;
    // The user corrects it while the model is still thinking.
    db.revise(workspace, note, 1, &edit("The API port is 9443"))?;
    let update = [candidate("The API port is 9000", "port 9000", Some(0))];
    assert_eq!(db.publish_learned(&slow, &update)?, Published::Stale);
    assert_eq!(
        db.memory(workspace, note)?.memory.content,
        "The API port is 9443"
    );

    // Even on the current revision, a model only proposes a change to the user's words.
    let fresh = db.next_learn_job()?.ok_or("nothing queued")?;
    assert_eq!(db.publish_learned(&fresh, &update)?, Published::Done(1));
    assert_eq!(
        db.memory(workspace, note)?.memory.content,
        "The API port is 9443"
    );
    let proposal = listed(&db, workspace)?
        .into_iter()
        .find(|m| m.status == MemoryStatus::Proposed)
        .ok_or("no proposal")?;
    assert_eq!(proposal.replaces, Some(note));
    db.review(workspace, proposal.id, true)?;
    let now = db.memory(workspace, note)?;
    assert_eq!(now.memory.content, "The API port is 9000");
    assert_eq!(now.revisions.len(), 3);
    Ok(())
}

#[test]
fn learning_is_off_unless_asked_and_skips_questions() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    let off = started(&mut db, workspace, "main", "our staging host is marlin", 1)?;
    answered(&mut db, &off, "ok")?;
    assert!(
        !db.learning(workspace)?.enabled,
        "a mock never learns by itself"
    );
    assert!(db.next_learn_job()?.is_none());

    spoke(&mut db, workspace, "what is the staging host?", 2)?;
    spoke(&mut db, workspace, "thanks a lot", 3)?;
    assert!(db.next_learn_job()?.is_none());

    // Switching it off drops what was waiting.
    spoke(&mut db, workspace, "the staging host is marlin", 4)?;
    let waiting = db.learning(workspace)?;
    assert_eq!(waiting.pending, 1);
    assert_eq!(waiting.agents, [AgentName::try_from("main".to_owned())?]);
    db.set_learning(workspace, Some(LearningMode::Off), None)?;
    assert_eq!(db.learning(workspace)?.pending, 0);
    Ok(())
}

#[test]
fn upgrading_keeps_conversations_and_starts_with_no_notes() -> Outcome {
    let (_temp, lock) = data()?;
    let mut old = rusqlite::Connection::open(lock.directory().database_path())?;
    migrate::apply(&mut old, &migrate::MIGRATIONS[..5])?;
    old.execute_batch("INSERT INTO workspaces (id, root, created_at) VALUES ('w', '/w', 0);")?;
    drop(old);
    let (database, migration) = Database::open(&lock)?;
    assert_eq!(
        migration,
        Migration::Upgraded {
            from: 5,
            to: SCHEMA_VERSION
        }
    );
    assert_eq!(count(&database, "SELECT count(*) FROM workspaces")?, 1);
    assert_eq!(count(&database, "SELECT count(*) FROM memories")?, 0);
    Ok(())
}

#[test]
#[ignore = "benchmark; run in release before a release gate"]
fn memory_cost() -> Outcome {
    // On the build disk, so a commit costs what it really costs.
    let temp = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../target"))?;
    let lock = DataDir::resolve(Some(temp.path().join("data")), |_| None)?.lock()?;
    let (mut db, _) = Database::open(&lock)?;
    let model = ModelSettings::Mock {
        script: "/s".into(),
    };
    let workspace = db.setup(temp.path(), &model, false)?.id;
    let words = [
        "storage", "network", "deploy", "billing", "search", "cache", "auth", "queue",
    ];
    let timed = |label: &str, work: &mut dyn FnMut(u128) -> Outcome| -> Outcome {
        let mut samples = Vec::new();
        for n in 0..21 {
            let start = std::time::Instant::now();
            work(n)?;
            samples.push(start.elapsed());
        }
        samples.sort();
        println!("  {label:<34} {:?}", samples[samples.len() / 2]);
        Ok(())
    };
    let mut made = 0;
    for size in [100, 1_000, 10_000, 100_000] {
        while made < size {
            let text = format!(
                "note {made}: the {} service uses the {} layer for project {}",
                words[made % 8],
                words[(made / 8) % 8],
                made % 97
            );
            db.remember(workspace, &private(&text, "main")?, request(made as u128))?;
            made += 1;
        }
        println!("{size} notes");
        let run = started(
            &mut db,
            workspace,
            "main",
            "how does the cache layer work",
            size as u128 + 1_000_000,
        )?;
        timed("recall, every note matches a word", &mut |_| {
            recalled(&mut db, &run).map(drop)
        })?;
        answered(&mut db, &run, "done")?;
        let run = started(
            &mut db,
            workspace,
            "main",
            "zebra migration",
            size as u128 + 2_000_000,
        )?;
        timed("recall, nothing matches", &mut |_| {
            recalled(&mut db, &run).map(drop)
        })?;
        answered(&mut db, &run, "done")?;
        db.remember(
            workspace,
            &private(&format!("singularmark{size}"), "main")?,
            request(size as u128 + 6_000_000),
        )?;
        let run = started(
            &mut db,
            workspace,
            "main",
            &format!("singularmark{size}"),
            size as u128 + 7_000_000,
        )?;
        timed("recall, one note matches", &mut |_| {
            recalled(&mut db, &run).map(drop)
        })?;
        answered(&mut db, &run, "done")?;
        let run = started(
            &mut db,
            workspace,
            "main",
            "check the cache layer",
            size as u128 + 4_000_000,
        )?;
        recalled(&mut db, &run)?;
        timed("commit check, nothing changed", &mut |_| {
            db.write(|tx| crate::storage::freshness::assess(tx, run.run))?;
            Ok(())
        })?;
        for n in 0..100 {
            let text = format!("late {size} {n}");
            db.remember(
                workspace,
                &private(&text, "main")?,
                request(5_000_000 + size as u128 * 1_000 + n),
            )?;
        }
        timed("commit check, 100 writes since", &mut |_| {
            db.write(|tx| crate::storage::freshness::assess(tx, run.run))?;
            Ok(())
        })?;
        db.cancel(run.run)?;
        timed("search from the Memory view", &mut |_| {
            db.memories(workspace, Some("billing"), false, 100)?;
            Ok(())
        })?;
        timed("list from the Memory view", &mut |_| {
            db.memories(workspace, None, false, 100)?;
            Ok(())
        })?;
        timed("write one note", &mut |n| {
            let text = format!("extra {size} {n} about deploy");
            db.remember(
                workspace,
                &private(&text, "main")?,
                request(3_000_000 + size as u128 * 100 + n),
            )?;
            Ok(())
        })?;
    }
    let pages: i64 = db
        .connection
        .query_row("PRAGMA page_count", [], |r| r.get(0))?;
    let size: i64 = db
        .connection
        .query_row("PRAGMA page_size", [], |r| r.get(0))?;
    println!(
        "database {} KiB for about {made} notes",
        pages * size / 1024
    );
    Ok(())
}

#[test]
fn nothing_is_learned_until_the_user_turns_it_on() -> Outcome {
    let (_temp, _lock, db, workspace) = configured()?;
    let view = db.learning(workspace)?;
    assert_eq!(view.mode, LearningMode::Off);
    assert!(!view.enabled);
    Ok(())
}

#[test]
fn history_names_who_made_each_change() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    let run = started(&mut db, workspace, "main", "the port is 8080", 1)?;
    answered(&mut db, &run, "noted")?;
    let note = listed(&db, workspace)?.pop().ok_or("no note")?;
    assert_eq!(note.author, protocol::Author::Agent);
    let shared = MemoryEdit {
        owner: Some(None),
        ..MemoryEdit::default()
    };
    db.revise(workspace, note.id, note.revision, &shared)?;
    let authors: Vec<protocol::Author> = db
        .memory(workspace, note.id)?
        .revisions
        .iter()
        .map(|revision| revision.author)
        .collect();
    assert!(authors.contains(&protocol::Author::User), "{authors:?}");
    assert!(authors.contains(&protocol::Author::Agent), "{authors:?}");
    Ok(())
}

#[test]
fn a_correction_is_found_among_many_notes_that_share_its_words() -> Outcome {
    let temp = tempfile::tempdir()?;
    let lock = DataDir::resolve(Some(temp.path().join("data")), |_| None)?.lock()?;
    let (mut db, _) = Database::open(&lock)?;
    let model = ModelSettings::Mock {
        script: "/s".into(),
    };
    let workspace = db.setup(temp.path(), &model, false)?.id;
    let old = "the cache port of the billing service in the north region is 8080";
    let kept = db.remember(workspace, &private(old, "main")?, request(1))?;
    for n in 0..40 {
        let near = format!("{}{n}", "cache port ".repeat(10));
        db.remember(workspace, &private(&near, "main")?, request(100 + n))?;
    }
    let new = old.replace("8080", "9090");
    db.remember(workspace, &private(&new, "main")?, request(2))?;
    let now = db.memory_view(&kept.id.to_string())?;
    assert_eq!(now.status, MemoryStatus::Superseded);
    Ok(())
}

#[test]
fn a_correction_is_found_however_the_index_shortens_its_words() -> Outcome {
    let temp = tempfile::tempdir()?;
    let lock = DataDir::resolve(Some(temp.path().join("data")), |_| None)?.lock()?;
    let (mut db, _) = Database::open(&lock)?;
    let model = ModelSettings::Mock {
        script: "/s".into(),
    };
    let workspace = db.setup(temp.path(), &model, false)?.id;
    let words = "liveness business harness candidates preferences references duplicates \
                 differences bus buses proxies classes entries copies indexes status analysis";
    let mut missed = Vec::new();
    for (at, word) in words.split_whitespace().enumerate() {
        let old = format!("the {word} port of zone{at}x is 8080");
        let id = 10 * at as u128 + 1;
        let kept = db.remember(workspace, &private(&old, "main")?, request(id))?;
        let new = old.replace("8080", "9090");
        db.remember(workspace, &private(&new, "main")?, request(id + 1))?;
        if db.memory_view(&kept.id.to_string())?.status != MemoryStatus::Superseded {
            missed.push(word);
        }
    }
    assert!(missed.is_empty(), "{missed:?}");
    Ok(())
}
