use super::*;
use std::path::Path;

fn copies(folder: &Path) -> TestResult<Vec<PathBuf>> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(folder)?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            let name = path.file_name().map(|name| name.to_string_lossy());
            name.is_some_and(|name| name.starts_with("backup-") || name.starts_with("damaged-"))
        })
        .collect();
    found.sort();
    Ok(found)
}

fn holds(file: &Path, word: &str) -> TestResult<bool> {
    let bytes = std::fs::read(file)?;
    Ok(bytes.windows(word.len()).any(|at| at == word.as_bytes()))
}

async fn delete(client: &Client, run: RunId) -> TestResult<protocol::Erased> {
    match client.call(Request::DeleteTask { run }).await? {
        Response::Forgotten(erased) => Ok(erased),
        other => Err(format!("{other:?}").into()),
    }
}

#[tokio::test]
async fn deleting_replaces_the_backups_and_says_when_it_could_not() -> TestResult {
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), json!([{ "reply": reply("ok") }]))?;
    let client = fixture.start().await?;
    let mut runs = Vec::new();
    for word in ["saffron", "tulip", "friday"] {
        let run = client.submit("main", word).await?;
        client.finished(run).await?;
        runs.push(run);
    }
    let old = fixture.data().join("backup-5.db");
    let damaged = fixture.data().join("damaged-5.db");
    std::fs::write(&old, "saffron")?;
    std::fs::write(&damaged, "saffron")?;

    assert_eq!(delete(&client, runs[0]).await?.left, None);
    let kept = copies(&fixture.data())?;
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert!(!holds(&kept[0], "saffron")? && holds(&kept[0], "tulip")?);

    let blocked = fixture.data().join("unfinished-backup.db");
    std::fs::create_dir(&blocked)?;
    let left = delete(&client, runs[1]).await?.left;
    assert!(left.is_some_and(|why| why.contains("unfinished-backup")));
    assert_eq!(copies(&fixture.data())?, kept, "the good backup was lost");
    assert!(holds(&kept[0], "tulip")?);
    std::fs::remove_dir(&blocked)?;
    client.runtime.shutdown().await;
    drop(client);

    let client = fixture.start().await?;
    let deadline = Instant::now() + DEADLINE;
    while copies(&fixture.data())? == kept || copies(&fixture.data())?.len() != 1 {
        assert!(Instant::now() < deadline, "it never tried again");
        sleep(Duration::from_millis(20)).await;
    }
    let now = copies(&fixture.data())?;
    assert!(!holds(&now[0], "tulip")? && holds(&now[0], "friday")?);
    client.runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn deletes_asked_at_the_same_time_each_leave_one_clean_backup() -> TestResult {
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), json!([{ "reply": reply("ok") }]))?;
    let client = fixture.start().await?;
    let mut runs = Vec::new();
    for word in ["saffron", "tulip"] {
        let run = client.submit("main", word).await?;
        client.finished(run).await?;
        runs.push(run);
    }
    let (one, two) = tokio::join!(delete(&client, runs[0]), delete(&client, runs[1]));
    assert_eq!((one?.left, two?.left), (None, None));
    let kept = copies(&fixture.data())?;
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert!(!holds(&kept[0], "saffron")? && !holds(&kept[0], "tulip")?);
    client.runtime.shutdown().await;
    Ok(())
}
