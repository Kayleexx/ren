use super::*;
use protocol::SessionChange;

type Outcome = Result<(), Box<dyn std::error::Error>>;

fn titles(
    db: &Database,
    ws: WorkspaceId,
    query: Option<&str>,
) -> Result<Vec<String>, StorageError> {
    Ok(db
        .sessions(ws, query, false)?
        .into_iter()
        .map(|s| s.title)
        .collect())
}

#[test]
fn conversations_are_listed_searched_renamed_reopened_and_archived() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let main = AgentName::main();
    let (first, _) = db.submit(ws, &main, &task("plan the storage layer")?, request(1))?;
    finish_run(&mut db, first, "use sqlite with a write-ahead log")?;
    db.new_session(ws, &main)?;
    assert_eq!(titles(&db, ws, None)?, ["plan the storage layer"]);
    db.submit(ws, &main, &task("100% unrelated")?, request(2))?;

    let found = db.sessions(ws, Some("write-ahead"), false)?;
    assert_eq!(found.len(), 1);
    assert!(!found[0].current);
    assert!(
        found[0]
            .excerpt
            .as_deref()
            .is_some_and(|e| e.contains("write-ahead"))
    );
    assert_eq!(titles(&db, ws, Some("0%"))?, ["100% unrelated"]);
    assert_eq!(db.search_runs(ws, "sqlite")?.len(), 1);

    let storage = found[0].id;
    db.change_session(
        ws,
        storage,
        &SessionChange::Rename {
            title: "storage".to_owned(),
        },
    )?;
    db.change_session(ws, storage, &SessionChange::Open)?;
    let said = db.conversation(ws, &main)?;
    assert!(said.iter().any(|m| m.content.contains("write-ahead")));
    db.change_session(ws, storage, &SessionChange::Archive { archived: true })?;
    assert_eq!(titles(&db, ws, None)?, ["100% unrelated"]);
    assert_eq!(db.sessions(ws, None, true)?.len(), 1);
    assert!(db.sessions(ws, None, false)?[0].current);

    let other = WorkspaceId::new(uuid::Uuid::from_u128(9));
    assert!(
        db.change_session(other, storage, &SessionChange::Open)
            .is_err()
    );
    Ok(())
}
