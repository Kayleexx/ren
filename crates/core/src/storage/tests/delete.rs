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

#[test]
fn deleting_and_forgetting_leave_nothing_behind_in_the_file() -> Outcome {
    let (_temp, lock, mut db, workspace) = configured()?;
    let path = lock.directory().database_path();
    let secret = done(&mut db, workspace, "saffron", 1)?;
    let shuffle = |db: &Database| -> Outcome {
        for text in ["saffron ".repeat(3000), "saffron".to_owned()] {
            db.connection.execute(
                "UPDATE runs SET input = ?2 WHERE id = ?1",
                rusqlite::params![secret.run.to_string(), text],
            )?;
        }
        Ok(())
    };
    shuffle(&db)?;
    crate::storage::keep_copy(&db.connection, &path, 1)?;
    let copy = copies(&path).pop().ok_or("no copy")?;

    db.delete_task(secret.run)?;
    for file in [&path, &copy] {
        assert!(!holds(file, "saffron")?, "{}", file.display());
    }
    Ok(())
}

#[test]
fn deleting_a_task_keeps_the_order_numbers_of_everything_else() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    let first = done(&mut db, workspace, "first", 1)?;
    for (at, text) in ["second", "third", "fourth"].into_iter().enumerate() {
        done(&mut db, workspace, text, at as u128 + 2)?;
    }
    let numbers = |db: &Database| -> Outcome<Vec<(String, i64, String)>> {
        let tables = "SELECT t.name, c.name FROM sqlite_schema t JOIN pragma_table_info(t.name) c
             WHERE t.type = 'table' AND t.sql LIKE '%PRIMARY KEY%' AND t.sql NOT LIKE '%WITHOUT ROWID%'
                 AND t.name NOT LIKE 'memory_text%' AND c.pk = 1
                 AND (SELECT count(*) FROM pragma_table_info(t.name) WHERE pk > 0) = 1";
        let mut statement = db.connection.prepare(tables)?;
        let tables = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<Vec<(String, String)>, _>>()?;
        let mut all = Vec::new();
        for (table, key) in tables {
            let query = format!("SELECT rowid, CAST({key} AS TEXT) FROM {table}");
            let mut statement = db.connection.prepare(&query)?;
            let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            for row in rows {
                let (number, id) = row?;
                all.push((table.clone(), number, id));
            }
        }
        Ok(all)
    };
    let before = numbers(&db)?;
    db.delete_task(first.run)?;
    let after = numbers(&db)?;
    let runs = |all: &[(String, i64, String)]| all.iter().filter(|r| r.0 == "runs").count();
    assert_eq!((runs(&before), runs(&after)), (4, 3));
    for row in after {
        let old = before.iter().find(|b| (&b.0, &b.2) == (&row.0, &row.2));
        assert!(old.is_none_or(|old| old.1 == row.1), "{row:?} was {old:?}");
    }
    Ok(())
}
