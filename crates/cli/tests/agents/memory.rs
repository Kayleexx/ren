use super::*;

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

    ren.ok(&["our staging host is called marlin"])?;
    let first = requests.recv_timeout(DEADLINE)?;
    let system = first["messages"][0]["content"].as_str().ok_or("system")?;
    assert!(system.contains("Always answer briefly"), "{system}");
    // A local model learns by itself afterwards, with no tools.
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
