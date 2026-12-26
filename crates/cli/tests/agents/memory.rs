use super::*;

#[test]
fn delegated_file_evidence_can_propose_a_connection_without_an_extra_model_call() -> TestResult {
    let (endpoint, requests) = fake_model(vec![
        Some(
            json!({"tool_calls":[{"id":"read", "type":"function","function":
            {"name":"read_file","arguments":"{\"path\":\"storage.toml\"}"}}]}),
        ),
        Some(json!({"content":"Finished reading."})),
    ])?;
    let ren = Ren::new()?;
    use_endpoint(&ren, &endpoint)?;
    fs::write(ren.work().join("storage.toml"), "Gateway uses SQLite.\n")?;
    ren.ok(&["new", "sora", "Reads project notes."])?;
    ren.ok(&["memory", "learning", "on"])?;
    ren.ok(&["ask", "@sora", "inspect", "--from", "main"])?;
    requests.recv_timeout(DEADLINE)?;
    requests.recv_timeout(DEADLINE)?;
    let deadline = Instant::now() + DEADLINE;
    while !ren
        .ok(&["memory", "learning"])?
        .contains("1 suggested connections")
    {
        assert!(
            Instant::now() < deadline,
            "no connection from the delegated read"
        );
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        requests.try_recv().is_err(),
        "delegated extraction used a model call"
    );
    let notes = ren.json(&["memory", "search", "SQLite", "--json"])?;
    let proposal = notes["memories"]
        .as_array()
        .and_then(|notes| notes.iter().find(|note| note["status"] == "proposed"))
        .ok_or("no proposal")?;
    assert_eq!(proposal["owner"], "sora");
    let id = proposal["id"].as_str().ok_or("proposal id")?;
    ren.ok(&["permissions", "sora", "read_file", "deny"])?;
    assert_ne!(ren.code(&["memory", "accept", id])?, Some(0));
    assert!(
        ren.ok(&["memory", "connections", "Gateway", "--agent", "sora"])?
            .contains("no matching connections")
    );
    Ok(())
}

#[test]
fn prose_connections_stay_private_until_review_and_survive_restart() -> TestResult {
    let reply = json!({"memories": [], "relations": [
        {"subject":"Gateway","predicate":"depends_on","object":"Identity",
         "quote":"Identity is required by Gateway."},
        {"subject":"Gateway","predicate":"uses","object":"Ghost",
         "quote":"Gateway uses Ghost."}
    ]});
    let (endpoint, requests) = fake_model(vec![
        Some(json!({"content": "noted"})),
        Some(json!({"content": reply.to_string()})),
    ])?;
    let ren = Ren::new()?;
    use_endpoint(&ren, &endpoint)?;
    ren.ok(&["new", "sora", "Checks evidence."])?;
    ren.ok(&["memory", "learning", "on"])?;
    ren.ok(&["Gateway uses SQLite. Identity is required by Gateway. Gateway will use Oracle."])?;
    requests.recv_timeout(DEADLINE)?;
    let learning = requests.recv_timeout(DEADLINE)?;
    assert!(learning["tools"].is_null(), "{learning}");
    let deadline = Instant::now() + DEADLINE;
    while !ren
        .ok(&["memory", "learning"])?
        .contains("2 suggested connections")
    {
        assert!(
            Instant::now() < deadline,
            "connection proposals never published"
        );
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        ren.ok(&["memory", "connections", "Gateway"])?
            .contains("no matching connections")
    );
    ren.kill_daemon()?;
    let found = ren.json(&["memory", "search", "Identity", "--history", "--json"])?;
    let note = found["memories"]
        .as_array()
        .and_then(|notes| {
            notes
                .iter()
                .find(|note| note["status"] == "proposed" && note["kind"] == "fact")
        })
        .ok_or("no durable connection proposal")?;
    let id = note["id"].as_str().ok_or("proposal has no id")?;
    ren.ok(&["memory", "accept", id])?;
    assert_ne!(ren.code(&["memory", "accept", id])?, Some(0));
    assert!(
        ren.ok(&["memory", "inspect", id])?
            .contains("Identity is required by Gateway.")
    );
    let deadline = Instant::now() + DEADLINE;
    loop {
        let graph = ren.ok(&["memory", "connections", "Gateway"])?;
        if graph.contains("Identity") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "accepted relationship was not projected"
        );
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        ren.ok(&["memory", "connections", "Gateway", "--agent", "sora"])?
            .contains("no matching connections")
    );
    ren.ok(&["memory", "forget", id, "--yes"])?;
    ren.kill_daemon()?;
    assert!(
        ren.ok(&["memory", "connections", "Gateway"])?
            .contains("no matching connections")
    );
    Ok(())
}

#[test]
fn a_graph_claim_reaches_the_model_as_bounded_context() -> TestResult {
    let (endpoint, requests) = fake_model(vec![Some(json!({"content": "COBALT"}))])?;
    let ren = Ren::new()?;
    use_endpoint(&ren, &endpoint)?;
    ren.ok(&["memory", "learning", "off"])?;
    ren.ok(&[
        "memory",
        "add",
        "graph: gateway=Gateway | uses | cobalt=COBALT",
    ])?;
    assert!(ren.ok(&["What does Gateway use?"])?.contains("COBALT"));
    let body = requests.recv_timeout(DEADLINE)?;
    let prompt = body["messages"]
        .as_array()
        .and_then(|messages| messages.last())
        .and_then(|message| message["content"].as_str())
        .ok_or("missing user prompt")?;
    assert!(prompt.contains("Gateway uses COBALT"), "{prompt}");
    assert!(!prompt.contains("graph: "), "{prompt}");
    assert!(requests.try_recv().is_err());
    Ok(())
}

#[test]
fn file_and_git_graph_evidence_are_recorded_snapshots() -> TestResult {
    let ren = Ren::new()?;
    use_mock(&ren)?;
    let git = |args: &[&str]| -> TestResult<String> {
        let path = std::env::var_os("PATH").ok_or("PATH is missing")?;
        let run = Command::new("git")
            .env_clear()
            .env("PATH", path)
            .env("HOME", ren.temp.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(ren.work())
            .args(args)
            .output()?;
        if !run.status.success() {
            return Err(String::from_utf8_lossy(&run.stderr).into_owned().into());
        }
        Ok(String::from_utf8(run.stdout)?)
    };
    git(&["init", "-q"])?;
    let path = ren.work().join("storage.toml");
    fs::write(&path, "database = 'postgresql'\n")?;
    git(&["add", "storage.toml"])?;
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-qm",
        "storage snapshot",
    ])?;
    let commit = git(&["rev-parse", "HEAD"])?;
    let saved = ren.json(&[
        "memory",
        "add",
        "graph: storage | primary_store | postgres=PostgreSQL\ngraph-evidence: file storage.toml",
        "--json",
    ])?;
    let file_id = saved["memories"][0]["id"].as_str().ok_or("file note id")?;
    let file_detail = ren.json(&["memory", "inspect", file_id, "--json"])?;
    let snapshot_time = |detail: &Value| -> TestResult<String> {
        let evidence = detail["memory"]["evidence"]
            .as_array()
            .ok_or("missing evidence")?;
        let point = evidence
            .iter()
            .find(|item| {
                item["source"]
                    .as_str()
                    .is_some_and(|source| source.contains("sha256"))
            })
            .ok_or("missing snapshot digest")?;
        Ok(point["observed_at"]
            .as_i64()
            .ok_or("missing observation time")?
            .to_string())
    };
    let file_time = snapshot_time(&file_detail)?;
    fs::write(&path, "database = 'sqlite'\n")?;
    let historical = format!(
        "graph: storage | primary_store | postgres=PostgreSQL\ngraph-evidence: git {} storage.toml",
        commit.trim()
    );
    let saved = ren.json(&["memory", "add", &historical, "--json"])?;
    let git_id = saved["memories"][0]["id"].as_str().ok_or("Git note id")?;
    let git_time = snapshot_time(&ren.json(&["memory", "inspect", git_id, "--json"])?)?;
    let current = ren.json(&["memory", "connections", "storage", "--json"])?;
    assert_eq!(current["connections"]["claims"], json!([]));
    let wait = |when: &str, id: &str| -> TestResult<Value> {
        let cutoff = Instant::now() + DEADLINE;
        loop {
            let view = ren.json(&[
                "memory",
                "connections",
                "storage",
                "--valid-at",
                when,
                "--json",
            ])?;
            if let Some(claim) = view["connections"]["claims"]
                .as_array()
                .and_then(|claims| claims.iter().find(|claim| claim["memory"] == id))
            {
                return Ok(claim.clone());
            }
            assert!(
                Instant::now() < cutoff,
                "evidence did not become queryable: {view}"
            );
            thread::sleep(Duration::from_millis(40));
        }
    };
    let original = wait(&file_time, file_id)?;
    let pinned = wait(&git_time, git_id)?;
    assert_eq!(original["evidence"]["sha256"], pinned["evidence"]["sha256"]);
    assert!(
        pinned["evidence"]["locator"]
            .as_str()
            .ok_or("missing locator")?
            .contains(commit.trim())
    );
    assert!(
        ren.code(&[
            "memory",
            "add",
            "graph: storage | uses | hidden\ngraph-evidence: file .git/config"
        ])? != Some(0)
    );
    Ok(())
}

#[test]
fn the_context_of_a_task_is_shown_as_recorded_until_forgotten() -> TestResult {
    let (endpoint, requests) = fake_model(vec![Some(json!({"content": "marlin"}))])?;
    let ren = Ren::new()?;
    use_endpoint(&ren, &endpoint)?;
    ren.ok(&["memory", "learning", "off"])?;
    ren.ok(&["memory", "add", "The staging host is marlin"])?;
    ren.ok(&["which staging host do we use?"])?;
    let sent = requests.recv_timeout(DEADLINE)?;
    let run = ren.json(&["work", "--json"])?["runs"][0]["id"]
        .as_str()
        .ok_or("no run")?
        .to_owned();

    let view = ren.json(&["inspect", &run, "--context", "--json"])?["context"].clone();
    assert_eq!(view["call"], 1);
    assert_eq!(view["reserved_output"], sent["max_tokens"]);
    let kinds: Vec<&str> = view["blocks"]
        .as_array()
        .ok_or("no blocks")?
        .iter()
        .filter_map(|block| block["kind"].as_str())
        .collect();
    assert_eq!(kinds, ["instructions", "tools", "note", "request"]);
    assert_eq!(view["blocks"][2]["why"], "shares words with the request");
    assert!(
        ren.ok(&["inspect", &run, "--context"])?
            .contains("host is marlin")
    );

    let found = ren.json(&["memory", "search", "marlin", "--json"])?;
    let id = found["memories"]
        .as_array()
        .and_then(|notes| notes.iter().find(|n| n["kind"] == "fact"))
        .and_then(|note| note["id"].as_str())
        .ok_or("not found")?;
    ren.ok(&["memory", "forget", &id[id.len() - 8..], "--yes"])?;
    let after = ren.json(&["inspect", &run, "--context", "--json"])?["context"].clone();
    assert_eq!(after["blocks"][2]["state"], "withdrawn");
    assert!(!after.to_string().contains("host is marlin"), "{after}");
    Ok(())
}

#[test]
fn an_attached_file_is_sent_rechecked_and_resent_when_it_changes() -> TestResult {
    let answer = json!({"content": "noted"});
    let (endpoint, requests) = fake_model(vec![None, Some(answer.clone()), Some(answer)])?;
    let ren = Ren::new()?;
    fs::write(
        ren.work().join("note.toml"),
        "first\nvalue = \"original\"\nlast",
    )?;
    use_endpoint(&ren, &endpoint)?;

    for refused in [
        "read @note.toml#9",
        "read @.env.local",
        "read @../outside.txt",
    ] {
        let output = ren.run(&[refused])?;
        assert_eq!(output.status.code(), Some(2), "{refused}");
        assert!(String::from_utf8(output.stderr)?.contains("cannot attach"));
    }
    ren.ok(&["run", "main", "explain @note.toml#2", "--detach"])?;
    let first = requests.recv_timeout(DEADLINE)?.to_string();
    assert!(
        first.contains("original") && !first.contains("above-the-range"),
        "{first}"
    );
    ren.kill_daemon()?;
    fs::write(
        ren.work().join("note.toml"),
        "first\nvalue = \"changed\"\nlast",
    )?;
    ren.ok(&["work"])?;
    let second = requests.recv_timeout(DEADLINE)?.to_string();
    assert!(second.contains("original"), "{second}");
    let third = requests.recv_timeout(DEADLINE)?.to_string();
    assert!(
        third.contains("changed") && !third.contains("original"),
        "{third}"
    );
    Ok(())
}

#[test]
fn memory_survives_a_killed_daemon_and_is_managed_from_the_command_line() -> TestResult {
    let learned = json!({"memories": [{"kind": "fact", "content": "The staging host is marlin",
        "quote": "staging host is called marlin", "topics": ["deploy"]}]});
    let (endpoint, requests) = fake_model(vec![
        Some(json!({"content": "noted"})),
        Some(json!({"content": learned.to_string()})),
        Some(json!({"content": "marlin"})),
    ])?;
    let ren = Ren::new()?;
    use_endpoint(&ren, &endpoint)?;
    ren.ok(&["memory", "add", "--rule", "Always answer briefly"])?;

    let before = ren.ok(&["memory", "learning"])?;
    assert!(before.starts_with("learning off"), "{before}");
    ren.ok(&["memory", "learning", "on"])?;
    ren.ok(&["our staging host is called marlin"])?;
    let first = requests.recv_timeout(DEADLINE)?;
    let system = first["messages"][0]["content"].as_str().ok_or("system")?;
    assert!(system.contains("Always answer briefly"), "{system}");
    // Once switched on, it learns by itself afterwards, with no tools.
    let extraction = requests.recv_timeout(DEADLINE)?;
    assert!(extraction["tools"].is_null(), "{extraction}");

    let deadline = Instant::now() + DEADLINE;
    while !ren.ok(&["memory"])?.contains("The staging host is marlin") {
        assert!(Instant::now() < deadline, "never learned");
        thread::sleep(Duration::from_millis(50));
    }
    ren.kill_daemon()?;
    ren.ok(&["which staging host do we use?"])?;
    let later = requests.recv_timeout(DEADLINE)?;
    let asked = later["messages"]
        .as_array()
        .and_then(|m| m.last())
        .and_then(|m| m["content"].as_str())
        .ok_or("no question")?;
    assert!(
        asked.contains("[fact, noted by an agent] The staging host is marlin"),
        "{asked}"
    );

    let found = ren.json(&["memory", "search", "marlin", "--json"])?;
    let note = found["memories"]
        .as_array()
        .and_then(|notes| notes.iter().find(|n| n["kind"] == "fact"))
        .ok_or("not found")?;
    let id = note["id"].as_str().ok_or("no id")?;
    let short = &id[id.len() - 8..];
    ren.ok(&["memory", "correct", short, "The staging host is tuna"])?;
    let detail = ren.ok(&["memory", "inspect", short])?;
    assert!(detail.contains("staging host is called marlin"), "{detail}");
    assert!(detail.contains("The staging host is tuna"), "{detail}");
    // Nothing is erased without being told twice.
    assert_eq!(ren.code(&["memory", "forget", short])?, Some(2));
    ren.ok(&["memory", "forget", short, "--yes"])?;
    let left = ren.ok(&["memory", "search", "tuna marlin", "--history"])?;
    assert!(!left.contains("staging host is"), "{left}");
    assert!(ren.ok(&["memory", "learning"])?.starts_with("learning on"));
    assert!(
        ren.ok(&["memory", "learning", "off"])?
            .starts_with("learning off")
    );
    Ok(())
}

#[test]
fn repeated_kills_during_projection_lose_no_connection_and_duplicate_none() -> TestResult {
    let ren = Ren::new()?;
    use_mock(&ren)?;
    let total = 60;
    let mut ids = Vec::new();
    for number in 0..total {
        let line = format!("graph: hub=Hub | uses | leaf{number}=Leaf{number:02}");
        let saved = ren.json(&["memory", "add", &line, "--json"])?;
        ids.push(
            saved["memories"][0]["id"]
                .as_str()
                .ok_or("note id")?
                .to_owned(),
        );
        if number % 20 == 10 {
            ren.kill_daemon()?;
        }
    }
    for pause in [0, 15, 60] {
        thread::sleep(Duration::from_millis(pause));
        ren.kill_daemon()?;
    }
    let cutoff = Instant::now() + DEADLINE;
    for (number, id) in ids.iter().enumerate() {
        let leaf = format!("Leaf{number:02}");
        let claim = loop {
            let view = ren.json(&["memory", "connections", &leaf, "--json"])?;
            let claims = view["connections"]["claims"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if !claims.is_empty() {
                break claims;
            }
            assert!(Instant::now() < cutoff, "{leaf} never became a connection");
            thread::sleep(Duration::from_millis(40));
        };
        assert_eq!(claim.len(), 1, "{leaf} was published more than once");
        assert_eq!(claim[0]["memory"].as_str(), Some(id.as_str()));
    }
    ren.kill_daemon()?;
    let lock = DataDir::resolve(Some(ren.data()), |_| None)?.lock()?;
    Database::open(&lock)?;
    Ok(())
}
