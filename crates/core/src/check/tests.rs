use super::*;
use std::{error::Error, net::TcpListener};

type Outcome = Result<(), Box<dyn Error>>;

struct Fixture {
    home: tempfile::TempDir,
    data: tempfile::TempDir,
    project: PathBuf,
}

impl Fixture {
    fn new() -> Result<Self, Box<dyn Error>> {
        let home = tempfile::tempdir()?;
        let project = home.path().join("project");
        fs::create_dir(&project)?;
        fs::write(home.path().join("private.txt"), "home-secret")?;
        fs::write(project.join("app.txt"), "original")?;
        fs::write(project.join(".env"), "TOKEN=env-secret")?;
        fs::create_dir(project.join(".git"))?;
        fs::write(project.join(".git/config"), "url = https://git-secret@host")?;
        fs::write(project.join(".npmrc"), "_authToken=npm-secret")?;
        Ok(Self {
            home,
            data: tempfile::tempdir()?,
            project,
        })
    }

    async fn run(&self, command: &str, limits: Limits) -> Ran {
        let place = Place {
            project: &self.project,
            data_dir: self.data.path(),
            home: Some(self.home.path()),
            overrides: &[],
            pinned: &[],
        };
        run(command, place, limits).await
    }

    fn leftovers(&self) -> usize {
        fs::read_dir(self.data.path().join(FOLDERS)).map_or(0, Iterator::count)
    }
}

async fn sandbox_works() -> Result<bool, Box<dyn Error>> {
    let ran = Fixture::new()?.run("true", Limits::default()).await;
    let Some(why) = ran.unrun else {
        return Ok(true);
    };
    assert!(
        std::env::var_os("REN_SANDBOX_REQUIRED").is_none(),
        "the sandbox is required here: {why}"
    );
    eprintln!("skipped, no sandbox on this computer: {why}");
    Ok(false)
}

fn quick() -> Limits {
    Limits {
        time: Duration::from_secs(20),
        ..Limits::default()
    }
}

#[tokio::test]
async fn the_command_sees_the_project_and_nothing_it_writes_stays() -> Outcome {
    if !sandbox_works().await? {
        return Ok(());
    }
    let fixture = Fixture::new()?;
    let ran = fixture
        .run(
            "cat app.txt; echo changed > app.txt; touch new.txt; mkdir -p d/e; chmod 000 d; \
             rm -f .env; echo x > ../outside; echo done",
            quick(),
        )
        .await;
    assert!(ran.passed(), "{ran:?}");
    assert!(ran.output.starts_with("original"), "{ran:?}");
    assert!(!ran.disturbed);
    assert_eq!(
        fs::read_to_string(fixture.project.join("app.txt"))?,
        "original"
    );
    assert!(!fixture.project.join("new.txt").exists());
    assert!(!fixture.project.join("d").exists());
    assert!(fixture.project.join(".env").exists());
    assert!(!fixture.home.path().join("outside").exists());
    assert_eq!(fixture.leftovers(), 0);
    Ok(())
}

#[tokio::test]
async fn home_secrets_network_and_system_are_out_of_reach() -> Outcome {
    if !sandbox_works().await? {
        return Ok(());
    }
    let fixture = Fixture::new()?;
    let server = TcpListener::bind("127.0.0.1:0")?;
    let port = server.local_addr()?.port();
    let command = format!(
        "cat ../private.txt; cat .env .git/config .npmrc; cat {home}/private.txt; \
         ls /run /var /root; \
         env; (exec 3<>/dev/tcp/127.0.0.1/{port}) && echo CONNECTED; \
         bash -c 'echo >/dev/tcp/127.0.0.1/{port}' && echo CONNECTED; \
         touch /usr/x && echo WROTE; touch /etc/x && echo WROTE; \
         unshare -Ur true && echo NESTED; echo end",
        home = fixture.home.path().display(),
    );
    let ran = fixture.run(&command, quick()).await;
    assert!(ran.output.ends_with("end\n"), "{ran:?}");
    for leaked in ["home-secret", "env-secret", "CONNECTED", "WROTE", "NESTED"] {
        let said = ran
            .output
            .lines()
            .any(|line| line == leaked || line.contains("-secret"));
        assert!(!said, "{leaked}: {}", ran.output);
    }
    Ok(())
}

#[tokio::test]
async fn a_fork_bomb_endless_output_and_a_hang_all_end() -> Outcome {
    if !sandbox_works().await? {
        return Ok(());
    }
    let fixture = Fixture::new()?;
    let limits = Limits {
        time: Duration::from_secs(4),
        processes: 64,
        ..Limits::default()
    };
    let started = Instant::now();
    let bomb = fixture.run("f() { f | f & }; f; sleep 60", limits).await;
    assert!(!bomb.passed(), "{bomb:?}");
    let noisy = fixture.run("yes", limits).await;
    assert_eq!(noisy.code, None, "{:?}", noisy.code);
    assert!(noisy.output.len() <= KEPT_OUTPUT, "{}", noisy.output.len());
    let hung = fixture.run("sleep 60", limits).await;
    assert_eq!((hung.code, hung.unrun), (None, None));
    let closed = fixture.run("exec >&- 2>&-; sleep 60", limits).await;
    assert_eq!(closed.code, None);
    assert!(
        started.elapsed() < Duration::from_secs(40),
        "{:?}",
        started.elapsed()
    );
    let orphan = fixture.run("sleep 60 & echo left", limits).await;
    assert!(orphan.passed(), "{orphan:?}");
    assert_eq!(fixture.leftovers(), 0);
    Ok(())
}

fn room_for(folder: &Path, bytes: u64) -> Result<u64, Box<dyn Error>> {
    Ok(free(folder)
        .ok_or("free space unknown")?
        .saturating_sub(bytes))
}

fn stopped_for_room(why: Option<&str>) -> bool {
    why.is_some_and(|why| why.contains("the disk is nearly full"))
}

fn holds(folder: &Path, name: &str) -> bool {
    fs::read_dir(folder).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            entry.file_name() == name
                || entry.file_type().is_ok_and(|kind| kind.is_dir()) && holds(&entry.path(), name)
        })
    })
}

async fn ended_after_starting(fixture: &Fixture, command: &str) -> Result<Ran, Box<dyn Error>> {
    let command = format!("echo > began; sync; sleep 0.2; {command}");
    let scratch = fixture.data.path().join(FOLDERS);
    for _ in 0..10 {
        let limits = Limits {
            spare: room_for(fixture.data.path(), 50_000_000)?,
            ..quick()
        };
        let run = fixture.run(&command, limits);
        tokio::pin!(run);
        let mut began = false;
        let ran = loop {
            tokio::select! {
                ran = &mut run => break ran,
                () = tokio::time::sleep(Duration::from_millis(10)) => {
                    began = began || holds(&scratch, "began");
                }
            }
        };
        if began {
            return Ok(ran);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Err("the command never started".into())
}

#[tokio::test]
async fn a_nearly_full_disk_stops_a_command_however_it_filled_it() -> Outcome {
    if !sandbox_works().await? {
        return Ok(());
    }
    let fixture = Fixture::new()?;
    let stopped = format!("{NEARLY_FULL} stopped");
    for fill in [
        "for i in $(seq 1 30); do head -c 20000000 /dev/urandom > f$i; sync; sleep 0.2; done",
        "for i in $(seq 1 30); do mkdir d$i; for j in $(seq 1 200); do \
         head -c 100000 /dev/urandom > d$i/$j; done; sync; sleep 0.2; done",
        "exec 3>held; rm held; \
         for i in $(seq 1 30); do head -c 20000000 /dev/urandom >&3; sync; sleep 0.2; done",
    ] {
        let ran = ended_after_starting(&fixture, fill).await?;
        assert_eq!(ran.unrun.as_ref(), Some(&stopped), "{fill}: {ran:?}");
    }
    assert_eq!(fixture.leftovers(), 0);
    Ok(())
}

#[tokio::test]
async fn nothing_is_started_on_a_disk_that_is_already_nearly_full() -> Outcome {
    if !sandbox_works().await? {
        return Ok(());
    }
    let fixture = Fixture::new()?;
    for copy in [false, true] {
        let limits = Limits {
            copy,
            spare: u64::MAX,
            ..quick()
        };
        let ran = fixture.run("true", limits).await;
        assert!(stopped_for_room(ran.unrun.as_deref()), "{ran:?}");
    }
    assert_eq!(fixture.leftovers(), 0);
    Ok(())
}

#[tokio::test]
async fn another_program_writing_does_not_stop_a_command() -> Outcome {
    if !sandbox_works().await? {
        return Ok(());
    }
    let fixture = Fixture::new()?;
    let limits = Limits {
        file: 32 * 1024 * 1024,
        spare: free(fixture.data.path()).ok_or("free space unknown")? / 2,
        ..quick()
    };
    let noise = fixture.data.path().join("noise");
    fs::create_dir(&noise)?;
    let other = std::thread::spawn(move || {
        (0..10).try_for_each(|part| {
            std::thread::sleep(Duration::from_millis(100));
            fs::write(noise.join(part.to_string()), vec![1; 20_000_000])
        })
    });
    let ran = fixture.run("sleep 2", limits).await;
    other.join().map_err(|_| "the other writer stopped")??;
    assert!(ran.passed(), "{ran:?}");
    Ok(())
}

#[tokio::test]
async fn one_huge_file_is_capped_and_holes_cost_nothing() -> Outcome {
    if !sandbox_works().await? {
        return Ok(());
    }
    let fixture = Fixture::new()?;
    let capped = Limits {
        file: 32 * 1024 * 1024,
        ..quick()
    };
    let ran = fixture
        .run("head -c 100000000 /dev/zero > big; stat -c %s big", capped)
        .await;
    assert_eq!(ran.output.lines().last(), Some("33554432"), "{ran:?}");
    let limits = Limits {
        spare: room_for(fixture.data.path(), 500_000_000)?,
        ..quick()
    };
    let ran = fixture
        .run("truncate -s 3000000000 holes && sleep 1.5", limits)
        .await;
    assert!(ran.passed(), "{ran:?}");
    Ok(())
}

#[tokio::test]
async fn a_missing_program_or_a_project_that_is_your_home_is_not_run() -> Outcome {
    if !sandbox_works().await? {
        return Ok(());
    }
    let mut fixture = Fixture::new()?;
    let missing = fixture.run("no-such-program --version", quick()).await;
    assert!(
        missing
            .unrun
            .as_deref()
            .is_some_and(|why| why.contains("not inside")),
        "{missing:?}"
    );
    fixture.project = fixture.home.path().to_path_buf();
    let whole = fixture.run("true", quick()).await;
    assert!(
        whole
            .unrun
            .as_deref()
            .is_some_and(|why| why.contains("home folder")),
        "{whole:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_file_saved_while_it_runs_throws_the_result_away() -> Outcome {
    if !sandbox_works().await? {
        return Ok(());
    }
    let fixture = Fixture::new()?;
    let path = fixture.project.join("app.txt");
    let saver = tokio::spawn(async move {
        time::sleep(Duration::from_millis(800)).await;
        fs::write(path, "saved by the user meanwhile")
    });
    let ran = fixture.run("sleep 2", quick()).await;
    saver.await??;
    assert!(ran.disturbed, "{ran:?}");
    Ok(())
}

#[tokio::test]
async fn without_overlays_a_copy_is_used_and_the_project_stays_as_it_was() -> Outcome {
    if !sandbox_works().await? {
        return Ok(());
    }
    let fixture = Fixture::new()?;
    fs::write(fixture.project.join("api_token.txt"), "token-secret")?;
    for copy in [false, true] {
        let limits = Limits { copy, ..quick() };
        let command = "cat app.txt .env api_token.txt; echo changed > app.txt";
        let ran = fixture.run(command, limits).await;
        assert_eq!(ran.code, Some(0), "{copy}: {ran:?}");
        assert!(ran.output.contains("original"), "{copy}: {}", ran.output);
        assert!(!ran.output.contains("secret"), "{copy}: {}", ran.output);
        let kept = fs::read_to_string(fixture.project.join("app.txt"))?;
        assert_eq!(kept, "original");
        assert_eq!(fixture.leftovers(), 0);
    }
    Ok(())
}

#[tokio::test]
async fn a_command_is_boxed_the_same_way_and_starts_fast() -> Outcome {
    if !sandbox_works().await? || !overlays().await {
        return Ok(());
    }
    let fixture = Fixture::new()?;
    let server = TcpListener::bind("127.0.0.1:0")?;
    let port = server.local_addr()?.port();
    let run = async |line: &str, limits: Limits| {
        let place = Place {
            project: &fixture.project,
            data_dir: fixture.data.path(),
            home: Some(fixture.home.path()),
            overrides: &[],
            pinned: &[],
        };
        command(line, place, limits, None, |_, _| None).await
    };
    let mut fastest = Duration::MAX;
    for _ in 0..3 {
        let started = Instant::now();
        assert!(run("true", quick()).await?.ran.passed());
        fastest = fastest.min(started.elapsed());
    }
    eprintln!("a command starts and ends in {fastest:?}");
    assert!(fastest < Duration::from_millis(500), "{fastest:?}");
    let prying = format!(
        "cat .env .git/config .npmrc ../private.txt; \
         bash -c 'echo >/dev/tcp/127.0.0.1/{port}' && echo CONNECTED; echo end"
    );
    let pried = run(&prying, quick()).await?;
    assert!(pried.ran.output.ends_with("end\n"), "{pried:?}");
    let said = &pried.ran.output;
    assert!(
        !said.contains("-secret") && !said.lines().any(|line| line == "CONNECTED"),
        "{said}"
    );
    assert!(pried.made.is_empty(), "{pried:?}");
    let limits = Limits {
        time: Duration::from_secs(4),
        processes: 64,
        ..Limits::default()
    };
    let bomb = run("echo x > half.txt; f() { f | f & }; f; sleep 60", limits).await?;
    assert!(!bomb.ran.passed(), "{bomb:?}");
    let hung = run("echo x > half.txt; sleep 60", limits).await?;
    assert_eq!((hung.ran.code, hung.made.len()), (None, 0), "{hung:?}");
    let full = run(
        "for i in $(seq 1 40); do head -c 20000000 /dev/urandom > f$i; sync; sleep 0.2; done",
        Limits {
            spare: room_for(fixture.data.path(), 50_000_000)?,
            ..limits
        },
    )
    .await;
    assert!(
        stopped_for_room(full.as_ref().err().map(String::as_str)),
        "{full:?}"
    );
    assert!(!fixture.project.join("half.txt").exists());
    assert_eq!(fixture.leftovers(), 0);
    Ok(())
}

type Listing = Vec<(PathBuf, u32, Vec<u8>)>;

fn everything(folder: &Path) -> Result<Listing, Box<dyn Error>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(folder)? {
        let path = entry?.path();
        let mode = fs::symlink_metadata(&path)?.permissions().mode();
        if path.is_dir() {
            found.push((path.clone(), mode, Vec::new()));
            found.extend(everything(&path)?);
        } else {
            found.push((path.clone(), mode, fs::read(&path)?));
        }
    }
    found.sort();
    Ok(found)
}

#[tokio::test]
async fn deleted_and_renamed_files_are_checked_without_copying_the_project() -> Outcome {
    if !sandbox_works().await? || !overlays().await {
        return Ok(());
    }
    let fixture = Fixture::new()?;
    for (path, content) in [
        ("keep.txt", "kept"),
        ("gone.txt", "g"),
        ("name.txt", "moved"),
        ("old/a.txt", "a"),
        ("old/deep/b.txt", "b"),
        ("file", "f"),
        ("folder/x.txt", "x"),
        ("tool.sh", "#!/bin/sh\necho before\n"),
    ] {
        let at = fixture.project.join(path);
        fs::create_dir_all(at.parent().ok_or("no parent")?)?;
        fs::write(at, content)?;
    }
    fs::set_permissions(
        fixture.project.join("tool.sh"),
        fs::Permissions::from_mode(0o755),
    )?;
    let overrides: Vec<(String, Option<Vec<u8>>)> = [
        ("app.txt", Some("changed")),
        ("file", None),
        ("file/inside.txt", Some("inside")),
        ("folder", Some("now-a-file")),
        ("folder/x.txt", None),
        ("gone.txt", None),
        ("name.txt", None),
        ("never/there.txt", None),
        ("old/a.txt", None),
        ("old/deep/b.txt", None),
        ("renamed/name.txt", Some("moved")),
        ("tool.sh", Some("#!/bin/sh\necho after\n")),
    ]
    .into_iter()
    .map(|(path, content)| (path.to_owned(), content.map(|c| c.as_bytes().to_vec())))
    .collect();
    let line = "for f in app.txt keep.txt renamed/name.txt file/inside.txt folder; do \
                cat $f; echo; done; ./tool.sh; \
                for f in gone.txt name.txt old/a.txt old/deep/b.txt folder/x.txt never; do \
                test -e $f && echo LEFT $f; done; \
                (echo w > app.txt) 2>/dev/null && echo WROTE; stat -f -c %T .";
    let seen = "changed\nkept\nmoved\ninside\nnow-a-file\nafter\n";
    let before = everything(&fixture.project)?;
    let place = || Place {
        project: &fixture.project,
        data_dir: fixture.data.path(),
        home: Some(fixture.home.path()),
        overrides: &overrides,
        pinned: &[],
    };
    let checked = run(line, place(), quick()).await;
    assert_eq!(
        checked.output,
        format!("{seen}WROTE\noverlayfs\n"),
        "{checked:?}"
    );
    let commanded = command(line, place(), quick(), None, |_, _| None).await?;
    let said = &commanded.ran.output;
    assert_eq!(said, &format!("{seen}WROTE\noverlayfs\n"), "{commanded:?}");
    let copied = Limits {
        copy: true,
        ..quick()
    };
    let checked = run(line, place(), copied).await;
    assert!(checked.output.starts_with(seen), "{checked:?}");
    assert!(!checked.output.contains("LEFT"), "{checked:?}");
    assert_eq!(everything(&fixture.project)?, before);
    assert_eq!(fixture.leftovers(), 0);
    Ok(())
}

#[tokio::test]
async fn a_working_memory_limit_is_remembered_and_a_failure_never_is() -> Outcome {
    if !sandbox_works().await? {
        return Ok(());
    }
    let fixture = Fixture::new()?;
    let tools = tempfile::tempdir()?;
    let script = tools.path().join("scope.sh");
    fs::write(
        &script,
        "cd \"$(dirname \"$0\")\"\n\
         for last; do :; done\n\
         while [ \"$1\" != -- ]; do shift; done; shift\n\
         echo \"$1\" >> calls\n\
         [ -e broken ] && { echo 'no user manager' >&2; exit 1; }\n\
         if [ \"$last\" != /usr/bin/true ] && [ -e once ]; then rm once; exit 1; fi\n\
         exec \"$@\"\n",
    )?;
    let script: &'static str = script.to_str().ok_or("path")?.to_owned().leak();
    let scope: &'static Scope = Box::leak(Box::new(Scope {
        program: Box::leak(Box::new(["/bin/sh", script])),
        works: AtomicBool::new(false),
    }));
    let limits = Limits { scope, ..quick() };
    let calls = || -> Result<Vec<bool>, Box<dyn Error>> {
        let said = fs::read_to_string(tools.path().join("calls"))?;
        fs::remove_file(tools.path().join("calls"))?;
        Ok(said.lines().map(|line| line == "/usr/bin/true").collect())
    };
    let (probe, start) = (true, false);
    let ran_once = async |expected: &[bool], unlimited: bool| -> Outcome {
        let ran = fixture.run("echo ran", limits).await;
        assert_eq!(ran.output, "ran\n", "{ran:?}");
        assert_eq!(ran.unlimited, unlimited, "{ran:?}");
        assert_eq!(calls()?, expected);
        Ok(())
    };
    ran_once(&[probe, start], false).await?;
    ran_once(&[start], false).await?;
    fs::write(tools.path().join("broken"), [])?;
    ran_once(&[start, probe], true).await?;
    ran_once(&[probe], true).await?;
    fs::remove_file(tools.path().join("broken"))?;
    ran_once(&[probe, start], false).await?;
    fs::write(tools.path().join("once"), [])?;
    ran_once(&[start, probe, start], false).await?;
    Ok(())
}

#[tokio::test]
async fn the_check_may_write_your_changes_but_not_what_it_swapped_in() -> Outcome {
    if !sandbox_works().await? {
        return Ok(());
    }
    let fixture = Fixture::new()?;
    let overrides: Vec<(String, Option<Vec<u8>>)> = [
        ("data.txt", "one\n"),
        ("code.py", "x = 1\n"),
        ("test_old.py", "old\n"),
    ]
    .into_iter()
    .map(|(path, content)| (path.to_owned(), Some(content.as_bytes().to_vec())))
    .collect();
    let pinned = ["test_old.py".to_owned()];
    for copy in [false, true] {
        let place = || Place {
            project: &fixture.project,
            data_dir: fixture.data.path(),
            home: Some(fixture.home.path()),
            overrides: &overrides,
            pinned: &pinned,
        };
        let limits = Limits { copy, ..quick() };
        let line = "echo one > data.txt && echo 'x = 1' > code.py && echo ok";
        let ran = run(line, place(), limits).await;
        assert!(ran.passed() && !ran.disturbed, "{copy}: {ran:?}");
        assert_eq!(ran.output, "ok\n", "{copy}: {ran:?}");
        let ran = run("echo 'x = 2' > code.py", place(), limits).await;
        assert!(ran.passed() && ran.disturbed, "{copy}: {ran:?}");
        if !copy {
            let line = "(echo y > test_old.py) 2>/dev/null && echo WROTE; true";
            let ran = run(line, place(), limits).await;
            assert_eq!(ran.output, "", "{ran:?}");
        }
    }
    Ok(())
}

#[test]
fn toolchains_kept_elsewhere_are_used_for_your_own_home_only() {
    let home = Path::new("/home/someone");
    let set = Some(OsString::from("/data/rustup"));
    let own = Some(OsString::from("/home/someone"));
    let found = placed(set.clone(), own.clone(), home, ".rustup");
    assert_eq!(found, Path::new("/data/rustup"));
    for folder in ["/home/someone", "/home", "/"] {
        let found = placed(Some(folder.into()), own.clone(), home, ".rustup");
        assert_eq!(found, home.join(".rustup"), "{folder}");
    }
    for (set, own) in [(set, Some(OsString::from("/elsewhere"))), (None, own)] {
        assert_eq!(placed(set, own, home, ".rustup"), home.join(".rustup"));
    }
}

#[tokio::test]
async fn only_the_toolchains_are_shown_from_the_rustup_folder() -> Outcome {
    if !sandbox_works().await? {
        return Ok(());
    }
    let fixture = Fixture::new()?;
    let rustup = fixture.home.path().join(".rustup");
    fs::create_dir_all(rustup.join("toolchains"))?;
    fs::write(rustup.join("settings.toml"), "default = 'stable'")?;
    fs::write(rustup.join("credentials.toml"), "token = 'registry-secret'")?;
    let line =
        "cd ~/.rustup && test -d toolchains && cat settings.toml; cat credentials.toml; exit 1";
    let said = fixture.run(line, Limits::default()).await.output;
    assert!(said.contains("default = 'stable'"), "{said}");
    assert!(!said.contains("registry-secret"), "{said}");
    Ok(())
}

#[test]
fn moving_the_cargo_cache_keeps_the_programs_you_had() -> Outcome {
    let home = tempfile::tempdir()?;
    let usual = home.path().join(".cargo/bin");
    let moved = home.path().join("cache");
    fs::create_dir_all(&usual)?;
    fs::create_dir_all(&moved)?;
    assert_eq!(programs(&moved, home.path()), vec![usual.clone()]);
    fs::create_dir_all(moved.join("bin"))?;
    assert_eq!(
        programs(&moved, home.path()),
        vec![moved.join("bin"), usual.clone()]
    );
    let same = home.path().join(".cargo");
    assert_eq!(programs(&same, home.path()), vec![usual]);
    Ok(())
}

#[test]
fn a_toolchain_folder_that_resolves_to_your_home_is_ignored() -> Outcome {
    let home = tempfile::tempdir()?;
    let real = home.path().canonicalize()?;
    fs::create_dir(real.join(".cargo"))?;
    std::os::unix::fs::symlink(&real, real.join("alias"))?;
    let own = Some(real.clone().into_os_string());
    for set in [real.join(".cargo/.."), real.join("alias")] {
        let found = placed(Some(set.clone().into()), own.clone(), &real, ".cargo");
        assert_eq!(found, real.join(".cargo"), "{set:?}");
    }
    Ok(())
}

#[test]
fn a_check_that_writes_over_what_it_is_checking_is_noticed() -> Outcome {
    let written = tempfile::tempdir()?;
    let at = |name: &str| written.path().join(name);
    fs::write(at("app.py"), "new")?;
    fs::write(at("notes.md"), "new")?;
    fs::create_dir(at("folder.py"))?;
    let seen = |path: &str, content: Option<&str>, pinned: &[String]| {
        let overrides = [(
            path.to_owned(),
            content.map(|text| text.as_bytes().to_vec()),
        )];
        rewritten(written.path(), &overrides, pinned)
    };
    assert!(seen("app.py", Some("old"), &[]));
    assert!(seen("app.py", None, &[]));
    assert!(seen("folder.py", Some("old"), &[]));
    assert!(!seen("app.py", Some("new"), &[]));
    assert!(!seen("app.py", Some("old"), &["app.py".to_owned()]));
    assert!(!seen("notes.md", Some("old"), &[]));
    assert!(!seen("absent.py", Some("old"), &[]));
    assert!(!seen("folder.py", None, &[]));
    Ok(())
}

#[test]
fn removing_a_file_the_copy_never_had_is_not_a_failure() -> Outcome {
    let copy = tempfile::tempdir()?;
    rewrite(copy.path(), &[("gone.py".to_owned(), None)])?;
    Ok(())
}

#[tokio::test]
async fn a_copy_that_did_not_finish_is_not_checked() -> Outcome {
    let into = tempfile::tempdir()?;
    let missing = into.path().join("no such project");
    let copied = duplicate(&missing, &into.path().join("copy"), Duration::from_secs(5)).await;
    assert!(copied.is_err());
    Ok(())
}

#[test]
fn a_project_holding_rens_own_folder_is_never_run() -> Outcome {
    let project = tempfile::tempdir()?;
    let data = project.path().join("data");
    fs::create_dir(&data)?;
    let outside = tempfile::tempdir()?;
    let refused = |project: &Path, data_dir: &Path| {
        let place = Place {
            project,
            data_dir,
            home: None,
            overrides: &[],
            pinned: &[],
        };
        opened(&place, 0).err()
    };
    let said = Some("Ren's own folder is inside the project".to_owned());
    assert_eq!(refused(project.path(), &data), said);
    assert_eq!(refused(&data, project.path()), said);
    assert_eq!(refused(project.path(), outside.path()), None);
    Ok(())
}

#[tokio::test]
async fn a_saved_file_is_noticed_and_build_output_is_not() -> Outcome {
    let fixture = Fixture::new()?;
    let project = fixture.project.as_path();
    let mut before = mark(project).await.ok_or("no mark")?;
    assert_eq!(mark(project).await, Some(before));
    for (path, noticed) in [
        ("app.txt", true),
        ("src/deep/new.txt", true),
        (".env", true),
        (".github/workflows/ci.yml", true),
        ("target/out.o", false),
        ("node_modules/x/index.js", false),
        (".git/index", false),
    ] {
        let file = project.join(path);
        fs::create_dir_all(file.parent().ok_or("no parent")?)?;
        fs::write(&file, "a longer line than any written before it")?;
        let after = mark(project).await.ok_or("no mark")?;
        if noticed {
            assert_ne!(after, before, "{path}");
        }
        before = after;
        fs::write(&file, "changed again, to a different length than it was")?;
        let after = mark(project).await.ok_or("no mark")?;
        assert_eq!(after != before, noticed, "{path}");
        before = after;
    }
    Ok(())
}
