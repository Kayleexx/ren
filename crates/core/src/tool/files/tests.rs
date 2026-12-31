use super::*;
use std::{fs, os::unix::fs::symlink};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn kernel_folders_are_never_offered() {
    for path in [
        "/proc/self/environ",
        "/proc/self/status",
        "/sys/class",
        "/dev/shm",
    ] {
        assert_eq!(place_of(Path::new(path)), None, "{path}");
    }
}

#[test]
fn settings_files_are_read_as_written_and_source_files_are_not_mistaken_for_them() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("work");
    fs::create_dir_all(root.join(".secrets"))?;
    fs::write(root.join("credentials.rs"), "pub token: SecretString,\n")?;
    fs::write(
        root.join(".env"),
        "A_TOKEN=\"abc12345XY\" # prod\nB = sp4ced-value-99\n",
    )?;
    fs::write(
        root.join(".secrets/credentials"),
        "key = in1-hidden-folder\n",
    )?;
    let text = "let t: SecretString; abc12345XY sp4ced-value-99 in1-hidden-folder\n";
    fs::write(root.join("app.rs"), text)?;
    let sandbox = Sandbox::new(root, temp.path().join("data"));
    let shown = sandbox.read("app.rs", None, None, None, 4096)?;
    assert!(shown.contains("SecretString"), "{shown}");
    for secret in ["abc12345XY", "sp4ced-value", "in1-hidden"] {
        assert!(!shown.contains(secret), "{shown}");
    }
    Ok(())
}

#[test]
fn a_failed_search_never_satisfies_a_check() {
    assert!(!crate::tool::matched("no matches", "matches"));
    assert!(crate::tool::matched("a.rs:1: two matches here", "matches"));
}

#[test]
fn search_skips_what_the_project_ignores_unless_you_name_it() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("work");
    for directory in ["vendor/dep", "src/out", "docs"] {
        fs::create_dir_all(root.join(directory))?;
    }
    fs::write(
        root.join(".gitignore"),
        "# build\nvendor/**\n*.log\n!keep.log\n/notes.txt\n",
    )?;
    fs::write(root.join("src/.gitignore"), "out/**\n")?;
    for file in [
        "vendor/dep/a.rs",
        "trace.log",
        "keep.log",
        "notes.txt",
        "docs/notes.txt",
        "src/out/b.rs",
        "src/c.rs",
    ] {
        fs::write(root.join(file), "needle")?;
    }
    let sandbox = Sandbox::new(root, temp.path().join("data"));
    let found = sandbox.search("needle", ".")?;
    let mut files: Vec<&str> = found.lines().filter_map(|l| l.split(':').next()).collect();
    files.sort_unstable();
    assert_eq!(files, ["docs/notes.txt", "keep.log", "src/c.rs"], "{found}");
    assert!(
        sandbox
            .search("needle", "vendor")?
            .contains("vendor/dep/a.rs")
    );
    let hidden = sandbox.search("no such text", ".")?;
    assert!(hidden.contains("were not searched"), "{hidden}");
    Ok(())
}

#[test]
fn a_lowercase_search_finds_any_case_and_capitals_stay_exact() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("work");
    fs::create_dir(&root)?;
    fs::write(root.join("a.py"), "TIMEOUT_SECONDS = 7\nÜber = 1\n")?;
    let sandbox = Sandbox::new(root, temp.path().join("data"));
    assert!(sandbox.search("timeout", ".")?.contains("a.py:1:"));
    assert!(sandbox.search("über", ".")?.contains("a.py:2:"));
    assert!(sandbox.search("TIMEOUT", ".")?.contains("a.py:1:"));
    assert_eq!(sandbox.search("Timeout", ".")?, "no matches");
    Ok(())
}

#[test]
fn search_covers_thousands_of_files_and_keeps_one_order() -> TestResult {
    let temp = tempfile::tempdir()?;
    for folder in 0..70 {
        let directory = temp.path().join(format!("d{folder:02}"));
        fs::create_dir(&directory)?;
        for file in 0..100 {
            let text = match (folder, file) {
                (0, 99) => "only here",
                _ if file % 50 == 0 => "a marker here",
                _ => "nothing",
            };
            fs::write(directory.join(format!("f{file:02}")), text)?;
        }
    }
    let sandbox = Sandbox::new(temp.path().to_path_buf(), temp.path().join("data"));
    let first = sandbox.search("marker", ".")?;
    assert_eq!(first.lines().count(), MAX_MATCHES + 1, "{first}");
    for _ in 0..5 {
        assert_eq!(sandbox.search("marker", ".")?, first);
    }
    assert_eq!(sandbox.search("only here", ".")?, "d00/f99:1: only here");
    Ok(())
}

#[test]
fn a_value_from_a_hidden_settings_file_is_masked_wherever_it_shows_up() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("work");
    fs::create_dir_all(root.join("service"))?;
    fs::write(
        root.join("service/.env"),
        "HANDLE=\"zq9-internal-handle-77\"\nMODE=production\nPORT=8080\n",
    )?;
    let text = "let a = \"zq9-internal-handle-77\";\n// production, port 8080\n";
    fs::write(root.join("app.rs"), text)?;
    let sandbox = Sandbox::new(root, temp.path().join("data"));
    let whole = sandbox.read("app.rs", None, None, None, 4096)?;
    assert!(!whole.contains("internal-handle"), "{whole}");
    assert!(whole.contains("production, port 8080"), "{whole}");
    let part = sandbox.read("app.rs", None, None, Some(14), 4096)?;
    assert!(!part.contains("handle-77"), "{part}");
    assert_eq!(sandbox.search("zq9-", "app.rs")?, "no matches");
    assert!(sandbox.search("let a", "app.rs")?.contains("****"));
    Ok(())
}

#[test]
fn no_read_or_search_returns_a_credential_from_any_position() -> TestResult {
    let temp = tempfile::tempdir()?;
    let key = concat!("AKIA", "IOSFODNN7ABCDEFG");
    let body = "MIIEowIBAAKCAQEAu1SU1LfVLPHCozMxH2Mo\n".repeat(4);
    let text = format!(
        "setting\nid = {key}\n-----BEGIN RSA PRIVATE KEY-----\n{body}-----END RSA PRIVATE KEY-----\nend\n"
    );
    fs::write(temp.path().join("config.txt"), &text)?;
    let sandbox = Sandbox::new(temp.path().to_path_buf(), temp.path().join("data"));
    let whole = sandbox.read("config.txt", None, None, None, 4096)?;
    assert!(whole.starts_with(mask::NOTE) && !whole.contains(&key[4..]));
    assert!(!whole.contains("MIIEow") && whole.ends_with("end\n"));
    let at = text.find(key).ok_or("no key")? + 6;
    let middle = sandbox.read("config.txt", None, None, Some(at as u64), 4096)?;
    assert!(!middle.contains(&key[8..]), "{middle}");
    let inside = text.find("AAKCAQ").ok_or("no body")?;
    let tail = sandbox.read("config.txt", None, None, Some(inside as u64), 4096)?;
    assert!(!tail.contains("AAKCAQ"), "{tail}");
    for guess in [&key[..6], "AAKCAQ"] {
        assert_eq!(sandbox.search(guess, "config.txt")?, "no matches");
    }
    let lead = 64 * 1024 - 19;
    let long = format!("{}\"{key}\"{}", "x".repeat(lead - 1), "y".repeat(100));
    fs::write(temp.path().join("min.js"), long)?;
    let split = sandbox.search(&key[..4], "min.js")?;
    assert_eq!(split, "no matches");
    let around = sandbox.search("xxxx", "min.js")?;
    assert!(!around.contains(&key[..8]), "{around}");
    let line = sandbox.search("id =", "config.txt")?;
    assert!(line.contains("id = ****"), "{line}");
    Ok(())
}

#[test]
fn reads_inside_and_refuses_every_escape() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("work");
    fs::create_dir_all(root.join("sub"))?;
    fs::create_dir_all(root.join("data"))?;
    fs::write(temp.path().join("outside.txt"), "secret outside")?;
    fs::write(root.join("sub/a.txt"), "one\ntwo needle\nthree")?;
    fs::write(root.join(".env"), "KEY=needle")?;
    fs::write(root.join("server.pem"), "needle")?;
    fs::write(root.join("data/ren.db"), "needle")?;
    symlink(temp.path().join("outside.txt"), root.join("link"))?;
    symlink(temp.path(), root.join("linkdir"))?;
    symlink(".env", root.join("visible"))?;
    let sandbox = Sandbox::new(root.clone(), root.join("data"));

    assert_eq!(
        sandbox.read("sub/a.txt", Some(2), Some(1), None, 4096)?,
        "two needle"
    );
    let absolute = root.join("sub/a.txt");
    assert!(
        sandbox
            .read(&absolute.to_string_lossy(), None, None, None, 4096)
            .is_ok()
    );
    for path in [
        "../outside.txt",
        "sub/../../outside.txt",
        "/etc/passwd",
        "link",
        "linkdir/outside.txt",
        "visible",
        ".env",
        "server.pem",
        "data/ren.db",
        "sub",
    ] {
        assert!(
            sandbox.read(path, None, None, None, 4096).is_err(),
            "{path}"
        );
    }
    assert_eq!(sandbox.list(".")?, "sub/");
    assert_eq!(sandbox.search("needle", ".")?, "sub/a.txt:2: two needle");
    assert_eq!(
        sandbox.search("needle", "sub/a.txt")?,
        "sub/a.txt:2: two needle"
    );
    Ok(())
}

#[test]
fn a_path_wrong_only_in_capitals_is_found_and_reported() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("work");
    fs::create_dir_all(root.join("Docs"))?;
    fs::create_dir_all(root.join("data"))?;
    fs::write(root.join("Docs/README.md"), "one\ntwo")?;
    fs::write(root.join("twin.txt"), "lower")?;
    fs::write(root.join("TWIN.txt"), "upper")?;
    fs::write(root.join("data/ren.db"), "x")?;
    fs::write(root.join("Credentials.txt"), "x")?;
    fs::write(temp.path().join("outside.txt"), "x")?;
    symlink(temp.path().join("outside.txt"), root.join("Link"))?;
    let sandbox = Sandbox::new(root.clone(), root.join("data"));

    let read = sandbox.read("docs/readme.md", Some(2), None, None, 4096)?;
    assert_eq!(read, "[no `docs/readme.md`; this is `Docs/README.md`]\ntwo");
    assert!(sandbox.list("docs")?.ends_with("README.md"));
    assert_eq!(sandbox.search("two", "DOCS")?, "Docs/README.md:2: two");
    // An exact name wins, and two candidates are named instead of guessed between.
    assert_eq!(sandbox.read("twin.txt", None, None, None, 4096)?, "lower");
    let unsure = sandbox
        .read("Twin.txt", None, None, None, 4096)
        .err()
        .unwrap_or_default();
    assert!(unsure.contains("TWIN.txt, twin.txt"), "{unsure}");
    // Looking again never reaches what could not be read directly.
    for path in ["link", "credentials.TXT", "DATA/ren.db", "missing.md"] {
        assert!(
            sandbox.read(path, None, None, None, 4096).is_err(),
            "{path}"
        );
    }
    Ok(())
}

#[test]
fn references_are_paths_with_optional_lines() {
    let found = references("see @src/a.rs#3-9, @b.md and @sky or mail a@b.com @x#2.");
    let labels: Vec<String> = found.iter().map(Reference::label).collect();
    assert_eq!(labels, ["src/a.rs lines 3-9", "b.md", "x line 2"]);
}

#[test]
fn a_large_file_and_a_long_line_are_read_in_bounded_pieces() -> TestResult {
    let temp = tempfile::tempdir()?;
    let sandbox = Sandbox::new(temp.path().to_owned(), temp.path().join("data"));
    let mut big: String = (1..=200_000).map(|n| format!("row {n}\n")).collect();
    big.push_str(&"é".repeat(2_000_000));
    big.push_str("needle-in-a-long-line");
    big.push_str(&"x".repeat(100_000));
    big.push_str("\nlast\n");
    std::fs::write(temp.path().join("big.log"), &big)?;

    let head = sandbox.read("big.log", None, None, None, 4096)?;
    assert!(head.len() <= 4096, "{}", head.len());
    assert!(
        head.contains("row 1\n") && head.contains("continues"),
        "{head}"
    );
    let ranged = sandbox.read("big.log", Some(150_000), Some(2), None, 4096)?;
    assert!(
        ranged.contains("lines 150000-150001") && ranged.ends_with("row 150000\nrow 150001\n"),
        "{ranged}"
    );

    let found = sandbox.search("needle-in-a-long-line", "big.log")?;
    assert!(found.len() < 600, "{}", found.len());
    assert!(found.contains("big.log:200001 (byte "), "{found}");
    let at: u64 = found
        .split("(byte ")
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .ok_or("no byte")?
        .parse()?;
    let around = sandbox.read("big.log", None, None, Some(at), 4096)?;
    assert!(around.contains("needle-in-a-long-line"), "{around}");
    let odd = sandbox.read("big.log", None, None, Some(at - 1), 4096)?;
    assert!(!odd.contains('\u{fffd}'), "{odd}");

    std::fs::write(
        temp.path().join("blob"),
        [vec![b'a'; 3_000_000], vec![0]].concat(),
    )?;
    std::fs::write(
        temp.path().join("early"),
        [vec![0], vec![b'a'; 3_000_000]].concat(),
    )?;
    assert!(sandbox.read("early", None, None, None, 4096).is_err());
    assert!(
        sandbox
            .read("blob", None, None, Some(2_999_000), 4096)
            .is_err()
    );
    Ok(())
}

#[test]
fn a_missing_project_folder_has_nothing_to_watch() -> TestResult {
    let temp = tempfile::tempdir()?;
    let gone = Sandbox::new(temp.path().join("gone"), temp.path().join("data"));
    for path in [".", "a/b.txt"] {
        assert_eq!(
            gone.folders("search_files", path, 8),
            (Vec::new(), false),
            "{path}"
        );
    }
    Ok(())
}

#[test]
fn a_project_folder_swapped_for_a_link_is_not_followed() -> TestResult {
    let temp = tempfile::tempdir()?;
    let (root, other) = (temp.path().join("work"), temp.path().join("other"));
    for folder in [&root, &other] {
        fs::create_dir(folder)?;
        fs::write(folder.join("a.txt"), "plain\n")?;
    }
    let sandbox = Sandbox::new(root.clone(), temp.path().join("data"));
    assert!(sandbox.read("a.txt", None, None, None, 4096).is_ok());
    fs::remove_dir_all(&root)?;
    std::os::unix::fs::symlink(&other, &root)?;
    assert!(sandbox.read("a.txt", None, None, None, 4096).is_err());
    assert!(sandbox.list(".").is_err());
    Ok(())
}

#[test]
fn a_search_names_the_files_it_could_not_look_in() -> TestResult {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("work");
    fs::create_dir(&root)?;
    let sandbox = Sandbox::new(root, temp.path().join("data"));
    fs::write(sandbox.root.join("data.bin"), b"\0\x01owner")?;
    let closed = sandbox.root.join("closed.txt");
    fs::write(&closed, "owner = ann\n")?;
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o000))?;
    fs::create_dir(sandbox.root.join("dist"))?;
    fs::write(sandbox.root.join("dist/app.js"), "owner\n")?;
    let found = sandbox.search("owner", ".")?;
    for name in ["no matches", "data.bin", "dist"] {
        assert!(found.contains(name), "{found}");
    }
    if fs::read(&closed).is_err() {
        assert!(found.contains("closed.txt"), "{found}");
    }
    fs::write(sandbox.root.join("open.txt"), "owner = bob\n")?;
    let found = sandbox.search("owner", ".")?;
    assert!(!found.contains("data.bin"), "{found}");
    Ok(())
}

#[test]
fn settings_files_named_for_secrets_are_not_read_or_listed() -> TestResult {
    for name in [
        "Prod.ENV",
        "staging.env",
        "env.production",
        "env.local",
        "secrets.yaml",
        "secrets.prod.json",
        "client_secret.json",
        "service.jks",
        "vault.kdbx",
        "prod.pfx",
    ] {
        assert!(forbidden(name), "{name}");
    }
    for name in [
        "Prod.ENV",
        "env.production",
        "secrets.yaml",
        "client_secret.json",
    ] {
        assert!(known::holds_secrets(name), "{name}");
    }
    for name in [
        "environment.md",
        "env.rs",
        "env.example",
        "secret.rs",
        "secrets.md",
        "secret_test.py",
        "keys.ts",
        "environment.yml",
    ] {
        assert!(!forbidden(name), "{name}");
    }
    Ok(())
}

#[test]
fn a_granted_folder_is_reached_by_its_path_and_never_left() -> TestResult {
    let temp = tempfile::Builder::new().prefix("shared").tempdir()?;
    let base = temp.path().canonicalize()?;
    let (project, notes) = (base.join("project"), base.join("notes"));
    std::fs::create_dir_all(&project)?;
    std::fs::create_dir_all(&notes)?;
    std::fs::write(notes.join("a.txt"), "plain")?;
    std::fs::write(base.join("secret.txt"), "outside")?;
    std::os::unix::fs::symlink(&notes, base.join("shortcut"))?;
    std::os::unix::fs::symlink(base.join("secret.txt"), notes.join("out.txt"))?;
    let plain = Sandbox::new(project, base.join("data"));
    let granted = plain.allowing(Allowed {
        folders: vec![notes.clone()],
        once: Vec::new(),
    });
    let path = |tail: &str| format!("{}/{tail}", base.display());

    assert!(plain.mounted("read_file", &path("notes/a.txt")).is_none());
    let Some((_, rest, inner)) = granted.mounted("read_file", &path("shortcut/a.txt")) else {
        return Err("a link to the folder should reach it".into());
    };
    assert_eq!(
        (
            rest.as_str(),
            inner.read(&rest, None, None, None, 4096)?.contains("plain")
        ),
        ("a.txt", true)
    );
    assert!(granted.mounted("read_file", &path("secret.txt")).is_none());
    assert!(
        granted
            .mounted("read_file", &path("notes/out.txt"))
            .is_none()
    );
    assert!(
        granted
            .mounted("read_file", &path("notes/../secret.txt"))
            .is_none()
    );
    assert!(!granted.reaches("read_file", &path("secret.txt")));
    assert!(granted.reaches("read_file", "../notes/a.txt"));
    assert!(granted.mounted("read_file", "../notes/a.txt").is_some());
    assert!(granted.mounted("read_file", "../secret.txt").is_none());
    let asked = outside(&base.join("project"), r#"{"path":"../notes"}"#);
    assert_eq!(
        asked.map(|place| place.folder),
        notes.to_str().map(str::to_owned)
    );
    std::fs::rename(&notes, base.join("moved"))?;
    assert!(!granted.reaches("read_file", &path("notes/a.txt")));
    Ok(())
}

#[test]
fn a_project_folder_that_is_gone_says_so() -> TestResult {
    let temp = tempfile::tempdir()?;
    let project = temp.path().canonicalize()?.join("project");
    let sandbox = Sandbox::new(project.clone(), temp.path().join("data"));
    let said = sandbox.open(Path::new("a.txt")).err().ok_or("opened")?;
    assert!(said.contains("the project folder is gone"), "{said}");
    assert!(said.contains(&project.display().to_string()), "{said}");
    Ok(())
}

#[test]
fn a_search_reads_patterns_and_still_finds_the_plain_text() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("work");
    fs::create_dir(&root)?;
    fs::write(
        root.join("releases.txt"),
        "1.2.0\n7.0.0+\n01.4.7\nitems[0] = x(1\n42\r\n# TODO: a|b\ndef load\ndef save\n",
    )?;
    let sandbox = Sandbox::new(root, temp.path().join("data"));
    let lines = |query: &str| -> Result<Vec<String>, String> {
        let found = sandbox.search(query, ".")?;
        Ok(found
            .lines()
            .filter_map(|line| line.split(':').nth(1))
            .map(str::to_owned)
            .collect())
    };
    assert_eq!(lines("[^0-9A-Za-z.-]")?, ["2", "4", "6", "7", "8"]);
    assert_eq!(lines("^0[0-9]+\\.")?, ["3"]);
    assert_eq!(lines("^\\d+$")?, ["5"]);
    assert_eq!(lines("items[0]")?, ["4"]);
    assert_eq!(lines("def load\\|def save")?, ["7", "8"]);
    assert_eq!(lines("todo\\W")?, ["6"]);
    assert_eq!(lines("\\Adef s")?, ["8"]);
    assert_eq!(lines("42\\z")?, ["5"]);
    assert_eq!(lines("a\\|b")?, ["6", "7", "8"]);
    for pipes in [
        "\\|\\|",
        "\\|x\\|",
        "^\\|",
        "\\|$",
        "\\| name \\|",
        "\\|_\\|",
    ] {
        assert_eq!(lines(pipes)?, Vec::<String>::new(), "{pipes}");
    }
    for (pipes, found) in [
        ("^\\s*\\| Nothing", vec![]),
        ("\\s*\\|\\s*", vec!["6"]),
        (".*\\|.*", vec!["6"]),
    ] {
        assert_eq!(lines(pipes)?, found, "{pipes}");
    }
    let broken = sandbox.search("x(1", ".")?;
    assert!(broken.contains("releases.txt:4:"), "{broken}");
    assert!(broken.contains("not a valid pattern"), "{broken}");
    assert_eq!(sandbox.search("9.9.9", ".")?, "no matches");
    Ok(())
}

#[test]
fn a_file_with_more_matches_than_are_shown_says_the_list_is_cut() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("work");
    fs::create_dir(&root)?;
    fs::write(root.join("many.txt"), "needle\n".repeat(150))?;
    fs::write(root.join("exact.txt"), "needle\n".repeat(100))?;
    let sandbox = Sandbox::new(root, temp.path().join("data"));
    let cut = sandbox.search("needle", "many.txt")?;
    assert!(cut.contains("search stopped at its limit"), "{cut}");
    let whole = sandbox.search("needle", "exact.txt")?;
    assert!(!whole.contains("search stopped"), "{whole}");
    assert_eq!(whole.lines().count(), 100);
    Ok(())
}
