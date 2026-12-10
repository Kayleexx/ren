use super::*;

/// Release-build baseline and regression ceilings. Ceilings are several times the recorded
/// baseline so that only real regressions fail.
///
/// `cargo test --release -p cli --test agents -- --ignored --nocapture`
#[test]
#[ignore = "benchmark; run in release before a release gate"]
fn performance_budgets() -> TestResult {
    const HISTORY: usize = 300;
    // On the build disk: /tmp is often memory-backed, which would hide the cost of fsync.
    let ren = Ren::at(tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR"))?)?;
    let timed = |arguments: &[&str]| -> TestResult<Duration> {
        let start = Instant::now();
        ren.ok(arguments)?;
        Ok(start.elapsed())
    };
    let median = |mut samples: Vec<Duration>| {
        samples.sort();
        samples[samples.len() / 2]
    };
    let repeat = |times: usize, arguments: &[&str]| -> TestResult<Duration> {
        let samples = (0..times)
            .map(|_| timed(arguments))
            .collect::<TestResult<Vec<_>>>()?;
        Ok(median(samples))
    };

    let mut cold = Vec::new();
    for _ in 0..10 {
        cold.push(timed(&["team", "list"]).or_else(|_| {
            use_mock(&ren)?;
            timed(&["team", "list"])
        })?);
        ren.kill_daemon()?;
    }
    let cold = median(cold);
    let warm = repeat(30, &["work"])?;

    let socket = ren.data().join("rend.sock");
    let status = protocol::encode(&protocol::RequestEnvelope {
        version: protocol::PROTOCOL_VERSION,
        request_id: "00000000-0000-0000-0000-000000000007".parse()?,
        request: protocol::Request::Status,
    })?;
    let mut round_trips = Vec::new();
    for _ in 0..500 {
        let start = Instant::now();
        let mut stream = std::os::unix::net::UnixStream::connect(&socket)?;
        stream.write_all(&status)?;
        BufReader::new(stream).read_until(b'\n', &mut Vec::new())?;
        round_trips.push(start.elapsed());
    }
    let ipc = median(round_trips);

    let task = "please note this ".repeat(60);
    let fresh = repeat(20, &[&task])?;
    for _ in 20..HISTORY {
        ren.ok(&[&task])?;
    }
    let long = repeat(20, &[&task])?;
    let listing = repeat(30, &["work", "--json"])?;
    let ask = |request: protocol::Request| -> TestResult<(Duration, serde_json::Value)> {
        let line = protocol::encode(&protocol::RequestEnvelope {
            version: protocol::PROTOCOL_VERSION,
            request_id: "00000000-0000-0000-0000-000000000008".parse()?,
            request,
        })?;
        let start = Instant::now();
        let mut stream = std::os::unix::net::UnixStream::connect(&socket)?;
        stream.write_all(&line)?;
        let mut reply = Vec::new();
        BufReader::new(stream).read_until(b'\n', &mut reply)?;
        Ok((start.elapsed(), serde_json::from_slice(&reply)?))
    };
    let (_, found) = ask(protocol::Request::Resolve {
        directory: ren.temp.path().to_path_buf(),
        explicit: false,
    })?;
    let workspace: protocol::WorkspaceId =
        serde_json::from_value(found["outcome"]["ok"]["value"]["id"].clone())
            .map_err(|e| format!("{e}: {found}"))?;
    let search = |query: &str| {
        ask(protocol::Request::Search {
            workspace,
            query: query.to_owned(),
            scope: protocol::SearchScope::Everything,
        })
    };
    let mut searches = Vec::new();
    let mut shelves = Vec::new();
    for _ in 0..20 {
        searches.push(search("note this")?.0);
        shelves.push(
            ask(protocol::Request::Sessions {
                workspace,
                query: Some("note".to_owned()),
                archived: false,
            })?
            .0,
        );
    }
    let (searching, shelving) = (median(searches), median(shelves));

    let pid = ren.pid()?.ok_or("no daemon")?;
    let proc = |file: &str| fs::read_to_string(format!("/proc/{pid}/{file}"));
    let field = |name: &str| -> TestResult<u64> {
        proc("status")?
            .lines()
            .find_map(|l| l.strip_prefix(name))
            .and_then(|rest| rest.split_whitespace().next()?.parse().ok())
            .ok_or_else(|| name.into())
    };
    let ticks = || -> TestResult<u64> {
        let stat = proc("stat")?;
        let fields = stat.rsplit(')').next().ok_or("stat")?;
        let mut fields = fields.split_whitespace().skip(11);
        let mut next = || fields.next().and_then(|f| f.parse::<u64>().ok());
        Ok(next().ok_or("utime")? + next().ok_or("stime")?)
    };
    let before = ticks()?;
    thread::sleep(Duration::from_secs(5));
    let idle_ticks = ticks()? - before;
    let (rss, peak, threads) = (field("VmRSS:")?, field("VmHWM:")?, field("Threads:")?);
    let database: u64 = ["ren.db", "ren.db-wal"]
        .iter()
        .filter_map(|name| fs::metadata(ren.data().join(name)).ok())
        .map(|m| m.len())
        .sum();

    // Many agents: scheduling cost with a model that takes no time, then the cost of rest.
    const AGENTS: usize = 100;
    for n in 0..AGENTS {
        ren.ok(&["new", &format!("agent{n}"), "waits"])?;
    }
    let rss_before = field("VmRSS:")?;
    let start = Instant::now();
    let mut last = String::new();
    for round in 0..3 {
        for n in 0..AGENTS {
            let agent = format!("agent{n}");
            last = ren.ok(&["run", &agent, "--detach", &format!("round {round}")])?;
        }
    }
    let submitted = start.elapsed();
    while ren.json(&["inspect", last.trim(), "--json"])?["report"]["run"]["status"] != "completed" {
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "scheduler stalled"
        );
        thread::sleep(Duration::from_millis(5));
    }
    let drained = start.elapsed();
    thread::sleep(Duration::from_secs(1));
    let wakeups = || -> TestResult<u64> {
        let mut total = 0;
        for task in fs::read_dir(format!("/proc/{pid}/task"))? {
            let status = fs::read_to_string(task?.path().join("status"))?;
            total += status
                .lines()
                .find_map(|l| l.strip_prefix("voluntary_ctxt_switches:"))
                .and_then(|rest| rest.trim().parse::<u64>().ok())
                .unwrap_or(0);
        }
        Ok(total)
    };
    let (ticks_before, wakes_before) = (ticks()?, wakeups()?);
    thread::sleep(Duration::from_secs(5));
    let (rest_ticks, rest_wakes) = (
        ticks()? - ticks_before,
        wakeups()?.saturating_sub(wakes_before),
    );
    println!(
        "{} tasks, {AGENTS} agents  submitted {submitted:?}, done {drained:?}",
        3 * AGENTS
    );
    println!(
        "rss before / at rest  {rss_before} / {} KiB",
        field("VmRSS:")?
    );
    println!("rest 5 s: ticks / wakeups  {rest_ticks} / {rest_wakes}");
    assert!(rest_ticks <= 1);

    println!("cold start            {cold:?}");
    println!("warm command          {warm:?}");
    println!("ipc round trip        {ipc:?}");
    println!("mock task, new        {fresh:?}");
    println!("mock task, {HISTORY} deep  {long:?}");
    println!("list runs             {listing:?}");
    println!("search, 320 tasks     {searching:?}");
    println!("conversation search   {shelving:?}");
    println!("rend rss / peak       {rss} / {peak} KiB");
    println!("rend threads          {threads}");
    println!("rend cpu ticks, 5 s   {idle_ticks}");
    println!("database              {} KiB", database / 1024);

    assert!(cold < Duration::from_millis(500));
    assert!(warm < Duration::from_millis(50));
    assert!(ipc < Duration::from_millis(5));
    assert!(long < Duration::from_millis(250));
    assert!(peak < 80 * 1024);
    assert!(idle_ticks <= 1);
    Ok(())
}
