use super::*;

#[test]
#[ignore = "needs a local model server with the model named in REN_REAL_MODEL"]
fn a_real_model_proposes_connections_from_ordinary_prose() -> TestResult {
    let model = std::env::var("REN_REAL_MODEL")?;
    let ren = Ren::new()?;
    ren.ok(&["settings", "--model", &model])?;
    ren.ok(&["permissions", "main", "remember", "deny"])?;
    ren.ok(&["memory", "learning", "on"])?;
    let observations = concat!(
        "Gateway uses SQLite. Identity is required by Gateway. Gateway does not use Oracle. ",
        "Gateway will use PostgreSQL. It depends on Vault. Billing uses MySQL. Billing uses SQLite. ",
        "Reply with OK."
    );
    ren.ok(&[observations])?;
    let work = ren.json(&["work", "--json"])?;
    assert_eq!(work["runs"][0]["status"], "completed", "{work}");
    let deadline = Instant::now() + Duration::from_secs(180);
    let learning = loop {
        let status = ren.json(&["memory", "learning", "--json"])?;
        let learning = &status["learning"];
        if learning["pending"] == 0 {
            break learning.clone();
        }
        assert!(Instant::now() < deadline, "{status}");
        thread::sleep(Duration::from_millis(100));
    };
    let notes = ren.json(&[
        "memory",
        "search",
        "Gateway Identity Billing SQLite MySQL Oracle PostgreSQL Vault",
        "--history",
        "--json",
    ])?;
    let mut proposed = Vec::new();
    for note in notes["memories"]
        .as_array()
        .ok_or("expected a memory list")?
    {
        if note["status"] != "proposed" || note["kind"] != "fact" {
            continue;
        }
        let id = note["id"].as_str().ok_or("note has no id")?;
        let detail = ren.json(&["memory", "inspect", id, "--json"])?;
        if detail["memory"]["evidence"]
            .as_array()
            .is_some_and(|evidence| {
                evidence
                    .iter()
                    .any(|source| source["source"] == "recorded statement")
            })
        {
            proposed.push(note["content"].as_str().ok_or("missing text")?);
        }
    }
    let expected = [
        "Gateway uses SQLite.",
        "Identity is required by Gateway.",
        "Billing uses MySQL.",
        "Billing uses SQLite.",
    ];
    let supported = proposed
        .iter()
        .filter(|quote| expected.contains(quote))
        .count();
    println!(
        "real extraction: {learning}; supported={supported}/{}; missed={}/{}; proposals={proposed:?}",
        proposed.len(),
        expected.len() - supported,
        expected.len()
    );
    assert_eq!(proposed.len(), supported, "{proposed:?}");
    assert_eq!(proposed.len(), 2, "{proposed:?}");
    assert!(
        learning["last_usage"]["reported_input"].is_u64(),
        "{learning}"
    );
    assert!(
        learning["last_usage"]["reported_output"].is_u64(),
        "{learning}"
    );
    assert!(
        ren.ok(&["memory", "connections", "Gateway"])?
            .contains("no matching connections")
    );
    Ok(())
}

fn report_of(ren: &Ren, run: &str) -> TestResult<Value> {
    Ok(ren.json(&["inspect", run, "--json"])?["report"].take())
}

fn read_step<'a>(report: &'a Value, file: &str) -> Option<&'a Value> {
    report["steps"].as_array()?.iter().find(|step| {
        step["label"]
            .as_str()
            .is_some_and(|label| label.contains(file))
    })
}

#[test]
#[ignore = "needs a local model server with the model named in REN_REAL_MODEL"]
fn a_real_model_repairs_the_step_that_read_a_changed_file() -> TestResult {
    let model = std::env::var("REN_REAL_MODEL")?;
    let ren = Ren::new()?;
    ren.ok(&["settings", "--model", &model])?;
    ren.ok(&["memory", "learning", "off"])?;
    let prompt = "Call read_file on team.txt. After you have its content, call read_file on \
                  release.txt. Then write release notes of about 300 words. The first sentence \
                  must give the team name and the release codename exactly as the files say.";
    for attempt in 1..=4 {
        fs::write(ren.work().join("team.txt"), "The team name is Falcon.\n")?;
        fs::write(
            ren.work().join("release.txt"),
            "The release codename is AMBER.\n",
        )?;
        let agent = format!("tester{attempt}");
        ren.ok(&["new", &agent, "Writes release notes."])?;
        let run = ren
            .ok(&["run", &agent, prompt, "--detach"])?
            .trim()
            .to_owned();
        let deadline = Instant::now() + Duration::from_secs(600);
        let finished = |report: &Value| {
            ["completed", "failed", "cancelled"]
                .iter()
                .any(|s| report["run"]["status"] == *s)
        };
        let mut changed = false;
        let report = loop {
            let report = report_of(&ren, &run)?;
            let was_read =
                read_step(&report, "release.txt").is_some_and(|step| step["status"] == "succeeded");
            if !changed && was_read && !finished(&report) {
                fs::write(
                    ren.work().join("release.txt"),
                    "The release codename is COBALT.\n",
                )?;
                changed = true;
            }
            if finished(&report) {
                break report;
            }
            assert!(Instant::now() < deadline, "no result: {report}");
            thread::sleep(Duration::from_millis(50));
        };
        if !changed {
            println!("attempt {attempt}: the model did not leave a window after reading: {report}");
            continue;
        }
        println!("attempt {attempt}: {report:#}");
        assert_eq!(report["run"]["status"], "completed");
        let answer = report["run"]["result"]
            .as_str()
            .ok_or("no result")?
            .to_uppercase();
        assert!(answer.contains("COBALT"), "{answer}");
        assert!(
            !answer.contains("AMBER"),
            "a stale answer was accepted: {answer}"
        );
        let repair = &report["repairs"][0];
        let acted = |file: &str| {
            repair["steps"].as_array().and_then(|steps| {
                steps
                    .iter()
                    .find(|s| s["label"].as_str().is_some_and(|l| l.contains(file)))
                    .and_then(|s| s["action"].as_str())
            })
        };
        assert_ne!(acted("release.txt"), Some("kept"), "{repair:#}");
        println!(
            "team.txt: {:?}, release.txt: {:?}",
            acted("team.txt"),
            acted("release.txt")
        );
        return Ok(());
    }
    Err("the model never produced the tool call and window the check needs".into())
}

#[test]
#[ignore = "needs a local model server with the model named in REN_REAL_MODEL"]
fn a_real_model_uses_graph_context_and_refreshes_after_correction() -> TestResult {
    let model = std::env::var("REN_REAL_MODEL")?;
    let ren = Ren::new()?;
    ren.ok(&["settings", "--model", &model])?;
    ren.ok(&["memory", "learning", "off"])?;
    let restrict = |agent| -> TestResult {
        for tool in [
            "list_files",
            "read_file",
            "search_files",
            "calculate",
            "sha256",
            "recall_memory",
            "remember",
            "delegate",
        ] {
            ren.ok(&["permissions", agent, tool, "deny"])?;
        }
        Ok(())
    };
    restrict("main")?;
    let prompt = "Which item does Gateway use according to the recorded claims? Reply with its exact name, or UNKNOWN if there is no claim. Use only the supplied context.";
    let invoke = |agent| -> TestResult<Value> {
        let id = ren.ok(&["run", agent, prompt, "--detach"])?;
        let id = id.trim();
        let deadline = Instant::now() + Duration::from_secs(180);
        loop {
            let report = report_of(&ren, id)?;
            match report["run"]["status"].as_str() {
                Some("completed") => {
                    let lens = ren.json(&["inspect", id, "--context", "--json"])?;
                    let context = &lens["context"];
                    println!(
                        "result={}, spent={}, estimated_input={}, reported_input={}, cached_input={}",
                        report["run"]["result"],
                        report["spent"],
                        context["estimated"],
                        context["reported_input"],
                        context["cached_input"]
                    );
                    return Ok(report);
                }
                Some("failed" | "cancelled") => {
                    return Err(format!("model run ended: {report}").into());
                }
                _ => {}
            }
            assert!(Instant::now() < deadline, "model run did not complete");
            thread::sleep(Duration::from_millis(100));
        }
    };
    let baseline = invoke("main")?;
    assert!(
        !baseline["run"]["result"]
            .as_str()
            .unwrap_or_default()
            .contains("COBALT")
    );
    ren.ok(&["new", "evidence", "General assistant."])?;
    restrict("evidence")?;
    let saved = ren.json(&[
        "memory",
        "add",
        "graph: gateway=Gateway | uses | cobalt=COBALT",
        "--agent",
        "evidence",
        "--json",
    ])?;
    let fact = saved["memories"][0]["id"]
        .as_str()
        .ok_or("missing saved fact")?;
    let current = |want: &str| -> TestResult {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let view = ren.json(&[
                "memory",
                "connections",
                "Gateway",
                "--agent",
                "evidence",
                "--json",
            ])?;
            if view["connections"]["claims"][0]["object"].as_str() == Some(want) {
                return Ok(());
            }
            assert!(
                Instant::now() < deadline,
                "graph did not reach {want}: {view}"
            );
            thread::sleep(Duration::from_millis(50));
        }
    };
    current("cobalt")?;
    assert!(
        invoke("evidence")?["run"]["result"]
            .as_str()
            .ok_or("missing result")?
            .contains("COBALT")
    );
    ren.ok(&[
        "memory",
        "correct",
        fact,
        "graph: gateway=Gateway | uses | amber=AMBER",
    ])?;
    current("amber")?;
    let corrected = invoke("evidence")?;
    let answer = corrected["run"]["result"]
        .as_str()
        .ok_or("missing corrected result")?;
    assert!(
        answer.contains("AMBER") && !answer.contains("COBALT"),
        "{answer}"
    );
    Ok(())
}

#[test]
#[ignore = "needs Ollama on loopback with the model named in REN_REAL_MODEL"]
fn a_real_model_repairs_a_graph_read_during_execution() -> TestResult {
    let model = std::env::var("REN_REAL_MODEL")?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1", listener.local_addr()?);
    let (observed, requests) = mpsc::channel();
    let (release, allowed) = mpsc::channel();
    let timeout = Duration::from_secs(150);
    let relay = thread::spawn(move || -> Result<(), String> {
        let serve = || -> TestResult {
            for index in 0..2 {
                let (stream, _) = listener.accept()?;
                stream.set_read_timeout(Some(DEADLINE))?;
                let (request, mut client) = read_request(stream)?;
                let mut upstream = TcpStream::connect("127.0.0.1:11434")?;
                upstream.set_read_timeout(Some(timeout))?;
                let body = serde_json::to_vec(&request)?;
                write!(
                    upstream,
                    "POST /v1/chat/completions HTTP/1.1\r\nHost: 127.0.0.1:11434\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )?;
                upstream.write_all(&body)?;
                let mut response = Vec::new();
                upstream.take(4 * 1024 * 1024).read_to_end(&mut response)?;
                if !response.starts_with(b"HTTP/1.1 200") {
                    return Err("Ollama returned an unsuccessful response".into());
                }
                observed.send(request)?;
                if index == 0 {
                    allowed.recv_timeout(DEADLINE)?;
                }
                client.write_all(&response)?;
            }
            Ok(())
        };
        serve().map_err(|error| error.to_string())
    });
    let ren = Ren::new()?;
    ren.ok(&[
        "settings",
        "--model",
        &model,
        "--endpoint",
        &endpoint,
        "--no-verify",
    ])?;
    ren.ok(&["memory", "learning", "off"])?;
    for tool in [
        "list_files",
        "read_file",
        "search_files",
        "calculate",
        "sha256",
        "recall_memory",
        "remember",
        "delegate",
    ] {
        ren.ok(&["permissions", "main", tool, "deny"])?;
    }
    let saved = ren.json(&[
        "memory",
        "add",
        "graph: gateway=Gateway | uses | cobalt=COBALT",
        "--json",
    ])?;
    let memory = saved["memories"][0]["id"]
        .as_str()
        .ok_or("missing memory id")?;
    let run = ren.ok(&[
        "run",
        "main",
        "What does Gateway use? Reply only with the exact name from the supplied claim.",
        "--detach",
    ])?;
    let run = run.trim();
    let initial = requests.recv_timeout(timeout)?;
    assert!(
        initial["messages"]
            .to_string()
            .contains("Gateway uses COBALT")
    );
    assert_eq!(report_of(&ren, run)?["run"]["status"], "running");
    ren.ok(&[
        "memory",
        "correct",
        memory,
        "graph: gateway=Gateway | uses | amber=AMBER",
    ])?;
    release.send(())?;
    let refreshed = requests.recv_timeout(timeout)?;
    assert!(
        refreshed["messages"]
            .to_string()
            .contains("Gateway uses AMBER")
    );
    assert!(
        !refreshed["messages"]
            .to_string()
            .contains("Gateway uses COBALT")
    );
    relay.join().map_err(|_| "the Ollama relay failed")??;
    let deadline = Instant::now() + DEADLINE;
    let final_report = loop {
        let report = report_of(&ren, run)?;
        if report["run"]["status"] != "running" {
            break report;
        }
        assert!(Instant::now() < deadline, "repair never finished: {report}");
        thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(final_report["run"]["status"], "completed");
    let ledger = &final_report["repairs"][0];
    assert_eq!(ledger["reason"], "a knowledge connection changed");
    let result = final_report["run"]["result"]
        .as_str()
        .ok_or("missing model answer")?;
    assert!(
        result.contains("AMBER") && !result.contains("COBALT"),
        "{result}"
    );
    println!(
        "real graph repair: result={result}; spent={}; ledger={ledger}",
        final_report["spent"]
    );
    Ok(())
}
