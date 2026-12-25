use super::memory::{another_task, listed_notes, propose, set_mode};
use super::*;
use protocol::{LearningMode, MemoryStatus};

type Outcome = Result<(), Box<dyn std::error::Error>>;

#[test]
fn dreaming_waits_for_enough_new_work_and_only_suggests() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    set_mode(&mut db, workspace, LearningMode::On)?;
    for n in 0..4 {
        another_task(
            &mut db,
            workspace,
            "main",
            "the staging host is marlin today",
            n,
        )?;
    }
    assert!(db.next_dream_job()?.is_none(), "dreamed about too little");
    another_task(&mut db, workspace, "main", "our cache lives in redis", 5)?;
    let job = db.next_dream_job()?.ok_or("nothing to dream about")?;
    assert!(
        job.transcript.contains("cache lives in redis"),
        "{}",
        job.transcript
    );
    assert_eq!(
        db.next_dream_job()?.map(|j| j.transcript),
        Some(job.transcript.clone())
    );

    let found = [
        propose("The staging host is marlin", "staging host is marlin"),
        propose("Everything runs on Fridays", "nobody said this"),
    ];
    db.publish_learned(&job, &found)?;
    let notes = listed_notes(&db, workspace)?;
    let status = |text: &str| notes.iter().find(|m| m.content == text).map(|m| m.status);
    assert_eq!(
        status("The staging host is marlin"),
        Some(MemoryStatus::Proposed)
    );
    assert_eq!(
        status("Everything runs on Fridays"),
        None,
        "no quote, no suggestion"
    );
    assert!(
        db.next_dream_job()?.is_none(),
        "the same work was dreamed about twice"
    );
    assert_eq!(db.learning(workspace)?.dream_suggestions, 1);
    Ok(())
}

#[test]
fn a_dream_reads_only_its_own_agent_and_respects_the_mode() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    another(&mut db, workspace, "sora", 90)?;
    set_mode(&mut db, workspace, LearningMode::Manual)?;
    for n in 0..5 {
        another_task(&mut db, workspace, "main", "main keeps the deploy notes", n)?;
        another_task(
            &mut db,
            workspace,
            "sora",
            "sora keeps a private diary",
            10 + n,
        )?;
    }
    assert!(db.next_dream_job()?.is_none(), "manual mode ran by itself");
    db.dream(workspace, false, false)?;
    let first = db.next_dream_job()?.ok_or("asked for and not run")?;
    assert!(
        first.transcript.contains("sora") != first.transcript.contains("deploy notes"),
        "two agents in one dream: {}",
        first.transcript
    );
    db.set_learning(workspace, Some(LearningMode::Off), None)?;
    assert!(db.next_dream_job()?.is_none());
    Ok(())
}

#[test]
fn a_deep_dream_goes_through_older_work_in_batches_and_can_be_stopped() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    set_mode(&mut db, workspace, LearningMode::On)?;
    for n in 0..25 {
        another_task(
            &mut db,
            workspace,
            "main",
            &format!("record number {n:02} of the build"),
            n,
        )?;
    }
    for _ in 0..3 {
        let waiting = db.next_dream_job()?.ok_or("nothing")?;
        db.publish_learned(&waiting, &[])?;
    }
    assert!(db.next_dream_job()?.is_none());

    db.dream(workspace, true, false)?;
    let mut batches = Vec::new();
    while let Some(job) = db.next_dream_job()? {
        batches.push(job.transcript.clone());
        db.publish_learned(&job, &[])?;
        assert!(batches.len() < 10, "it never finished");
    }
    assert_eq!(batches.len(), 3);
    assert!(batches[0].contains("number 00") && batches[2].contains("number 24"));

    db.dream(workspace, true, false)?;
    db.dream(workspace, false, true)?;
    assert!(db.next_dream_job()?.is_none(), "stopping did not stop it");
    Ok(())
}

#[test]
fn asking_once_does_not_leave_anything_to_run_later_unasked() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    set_mode(&mut db, workspace, LearningMode::Manual)?;
    another_task(&mut db, workspace, "main", "our staging host is marlin", 1)?;
    db.dream(workspace, false, false)?;
    let asked = db.next_learn_job()?.ok_or("asked for")?;
    db.publish_learned(&asked, &[])?;
    let dreamed = db.next_dream_job()?.ok_or("asked for")?;
    db.publish_learned(&dreamed, &[])?;
    another_task(&mut db, workspace, "main", "our cache lives in redis", 2)?;
    assert!(
        db.next_learn_job()?.is_none(),
        "learned without being asked again"
    );
    assert!(db.next_dream_job()?.is_none());
    Ok(())
}

#[test]
fn a_request_with_nothing_to_read_is_forgotten() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    set_mode(&mut db, workspace, LearningMode::On)?;
    db.dream(workspace, false, false)?;
    assert!(db.next_dream_job()?.is_none());
    another_task(&mut db, workspace, "main", "our staging host is marlin", 1)?;
    assert!(
        db.next_dream_job()?.is_none(),
        "one task was enough after an old request"
    );
    Ok(())
}

#[test]
fn waiting_work_that_cannot_run_does_not_block_work_that_can() -> Outcome {
    let (temp, _lock, mut db, workspace) = configured()?;
    set_mode(&mut db, workspace, LearningMode::Manual)?;
    for n in 0..20 {
        db.new_session(workspace, &name("main")?)?;
        another_task(&mut db, workspace, "main", "our staging host is marlin", n)?;
    }
    let model = ModelSettings::Mock {
        script: "/s".into(),
    };
    let elsewhere = temp.path().join("other");
    std::fs::create_dir(&elsewhere)?;
    let other = db.setup(&elsewhere, &model, false)?.id;
    set_mode(&mut db, other, LearningMode::On)?;
    another_task(&mut db, other, "main", "our cache lives in redis", 90)?;
    let job = db.next_learn_job()?.ok_or("starved")?;
    assert!(job.transcript.contains("redis"), "{}", job.transcript);
    Ok(())
}

#[test]
fn a_full_review_pile_says_why_nothing_is_dreamed() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    set_mode(&mut db, workspace, LearningMode::On)?;
    assert!(!db.learning(workspace)?.review_first);
    for round in 0..5 {
        for n in 0..5 {
            another_task(
                &mut db,
                workspace,
                "main",
                "the staging host is marlin and the cache is redis",
                round * 10 + n,
            )?;
        }
        let Some(job) = db.next_dream_job()? else {
            break;
        };
        let found: Vec<_> = (0..2)
            .map(|k| propose(&format!("Guess {round} {k}"), "staging host is marlin"))
            .collect();
        db.publish_learned(&job, &found)?;
    }
    assert!(db.learning(workspace)?.review_first);
    Ok(())
}

#[test]
fn learning_reads_every_word_in_parts_before_moving_on() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    set_mode(&mut db, workspace, LearningMode::Manual)?;
    let long = |from: usize, words: usize| {
        (from..from + words)
            .map(|n| format!("word{n:05}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    for (id, text) in [
        long(0, 500),
        long(500, 900),
        long(1400, 3000),
        long(4400, 5),
    ]
    .iter()
    .enumerate()
    {
        another_task(&mut db, workspace, "main", text, id as u128)?;
    }
    db.dream(workspace, false, false)?;
    let (mut shown, mut jobs) = (String::new(), 0);
    while let Some(job) = db.next_learn_job()? {
        jobs += 1;
        assert!(jobs < 10, "it never finished");
        assert!(job.transcript.len() < 13_000, "{}", job.transcript.len());
        if jobs == 2 {
            db.learn_failed(&job, "busy")?;
            let again = db.next_learn_job()?.ok_or("given up at once")?;
            assert_eq!(again.transcript, job.transcript);
        }
        shown.push_str(&job.transcript);
        db.publish_learned(&job, &[])?;
        if jobs < 3 {
            assert_eq!(
                db.publish_learned(&job, &[])?,
                crate::storage::Published::Stale
            );
        }
    }
    let missing: Vec<usize> = (0..4405)
        .filter(|n| !shown.contains(&format!("word{n:05}")))
        .collect();
    assert!(missing.is_empty(), "never shown: {}", missing.len());
    Ok(())
}

#[test]
fn every_waiting_record_is_dreamed_about_oldest_first() -> Outcome {
    for mode in [LearningMode::On, LearningMode::Manual] {
        let (_temp, _lock, mut db, workspace) = configured()?;
        set_mode(&mut db, workspace, mode)?;
        for n in 0..23 {
            let text = format!("record number {n:02} of the build");
            another_task(&mut db, workspace, "main", &text, n)?;
        }
        if mode == LearningMode::Manual {
            db.dream(workspace, false, false)?;
        } else {
            for n in 23..25 {
                let text = format!("record number {n:02} of the build");
                another_task(&mut db, workspace, "main", &text, n)?;
            }
        }
        let mut batches = Vec::new();
        while let Some(job) = db.next_dream_job()? {
            assert!(batches.len() < 10, "it never finished");
            db.publish_learned(&job, &[])?;
            batches.push(job.transcript);
        }
        let last = if mode == LearningMode::On { 25 } else { 23 };
        for n in 0..last {
            let wanted = format!("number {n:02}");
            let seen = batches.iter().filter(|b| b.contains(&wanted)).count();
            assert_eq!(seen, 1, "{mode:?} {wanted}");
        }
        assert_eq!(batches.len(), 3);
        assert!(batches[0].contains("number 00"));
    }
    Ok(())
}
