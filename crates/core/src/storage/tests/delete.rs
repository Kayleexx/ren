use super::context::{call_model, finish_with, start};
use super::*;
use crate::storage::copies;

type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn done(db: &mut Database, ws: WorkspaceId, text: &str, id: u128) -> Outcome<Execution> {
    let (_, execution) = start(db, ws, text, id)?;
    let invocation = begin(db, &execution)?.ok_or("revoked")?;
    finish_with(db, &execution, invocation)?;
    Ok(execution)
}

fn holds(file: &std::path::Path, word: &str) -> Outcome<bool> {
    let bytes = std::fs::read(file)?;
    Ok(bytes.windows(word.len()).any(|at| at == word.as_bytes()))
}

#[test]
fn a_deleted_task_leaves_no_text_here_or_in_saved_copies() -> Outcome {
    let (_temp, lock, mut db, workspace) = configured()?;
    let secret = done(&mut db, workspace, "my locker word is saffron", 1)?;
    let kept = done(&mut db, workspace, "we ship on friday", 2)?;
    let path = lock.directory().database_path();
    crate::storage::keep_copy(&db.connection, &path, 1)?;
    let copy = copies(&path).pop().ok_or("no copy")?;
    let before = std::fs::read(&copy)?;
    assert!(holds(&copy, "saffron")?);

    db.delete_task(secret.run)?;
    assert!(db.run(secret.run).is_err());
    assert_eq!(db.run(kept.run)?.input, "we ship on friday");
    for file in [&path, &copy] {
        assert!(!holds(file, "saffron")?, "{}", file.display());
        assert!(holds(file, "we ship on friday")?, "{}", file.display());
    }
    assert!(
        db.memories(workspace, Some("saffron"), true, 10)?
            .is_empty()
    );

    std::fs::write(&copy, before)?;
    db.connection.execute(
        "INSERT INTO deleted_runs VALUES (?1)",
        [secret.run.to_string()],
    )?;
    drop(db);
    let (_db, _) = Database::open(&lock)?;
    assert!(!holds(&copy, "saffron")?, "a crash left the word in a copy");
    Ok(())
}

#[test]
fn a_task_is_deleted_with_its_helpers_and_only_once_it_has_ended() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    db.create_agent(
        workspace,
        &name("sora")?,
        &"helps".to_owned().try_into()?,
        request(9),
    )?;
    let (run, _) = db.ask_helper(
        workspace,
        &name("main")?,
        &name("sora")?,
        &task("look")?,
        request(1),
    )?;
    assert!(db.delete_task(run).is_err(), "it has not ended");
    db.cancel(run)?;
    db.delete_task(run)?;
    let left: u32 = db
        .connection
        .query_row("SELECT count(*) FROM runs", [], |row| row.get(0))?;
    assert_eq!(left, 0);
    Ok(())
}

#[test]
fn deleting_keeps_the_notes_the_user_wrote_and_later_answers_still_work() -> Outcome {
    let (_temp, lock, mut db, workspace) = configured()?;
    let first = done(&mut db, workspace, "the port is 8080", 1)?;
    let note = db
        .memories(workspace, None, false, 10)?
        .pop()
        .ok_or("no note")?;
    let edit = protocol::MemoryEdit {
        content: Some("We use port 8080".to_owned()),
        ..protocol::MemoryEdit::default()
    };
    db.revise(workspace, note.id, note.revision, &edit)?;
    let (_, working) = start(&mut db, workspace, "and the host", 2)?;
    assert!(db.delete_task(first.run).is_err(), "the chat is being read");
    call_model(&mut db, &working)?;
    db.cancel(working.run)?;
    db.delete_task(first.run)?;
    let notes = db.memories(workspace, None, false, 10)?;
    assert!(
        notes.iter().any(|note| note.content == "We use port 8080"),
        "{notes:?}"
    );
    assert!(!holds(
        &lock.directory().database_path(),
        "the port is 8080"
    )?);
    done(&mut db, workspace, "anything else", 3)?;
    Ok(())
}
