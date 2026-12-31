use super::*;
use crate::storage::Permit;
use std::os::unix::fs::symlink;

type Outcome = Result<(), Box<dyn std::error::Error>>;

struct Project {
    temp: tempfile::TempDir,
    sandbox: Sandbox,
}

impl Project {
    fn new() -> Result<Self, std::io::Error> {
        let temp = tempfile::tempdir()?;
        std::fs::create_dir_all(temp.path().join("work/src"))?;
        std::fs::create_dir(temp.path().join("other"))?;
        let sandbox = Sandbox::new(temp.path().join("work"), temp.path().join("data"));
        Ok(Self { temp, sandbox })
    }

    fn at(&self, path: &str) -> PathBuf {
        self.temp.path().join("work").join(path)
    }

    fn spare(&self) -> PathBuf {
        self.at("src").join(SPARE)
    }
}

const SPARE: &str = ".ren-1";
const FILE: &str = "src/a.rs";

#[test]
fn an_edit_keeps_permissions_and_undo_brings_every_byte_back() -> Outcome {
    let project = Project::new()?;
    let file = project.at(FILE);
    for (was, old, new, becomes) in [
        ("a\nb\nc\n", "b", "B\nB", "a\nB\nB\nc\n"),
        ("a\r\nb\r\n", "a\nb", "x\ny\nz", "x\r\ny\r\nz\r\n"),
        ("no end", "end", "end\n", "no end\n"),
        ("caf\u{e9} \u{1f600}\n", "\u{1f600}", "", "caf\u{e9} \n"),
    ] {
        std::fs::write(&file, was)?;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640))?;
        let staged = project.sandbox.stage_edit(FILE, old, new)?;
        assert_eq!(std::fs::read_to_string(&file)?, was, "staging wrote");
        assert_eq!(project.sandbox.write(&staged.change, SPARE)?, Written::Done);
        assert_eq!(std::fs::read_to_string(&file)?, becomes);
        assert_eq!(
            std::fs::metadata(&file)?.permissions().mode() & 0o7777,
            0o640
        );
        assert_eq!(
            project
                .sandbox
                .undo(Permit::for_tests(), &staged.change, SPARE)?,
            Written::Done
        );
        assert_eq!(std::fs::read_to_string(&file)?, was);
        assert!(!project.spare().exists());
    }
    Ok(())
}

#[test]
fn the_shown_change_is_the_one_that_is_written() -> Outcome {
    let project = Project::new()?;
    let was: String = (1..=12).map(|n| format!("line {n}\n")).collect();
    std::fs::write(project.at(FILE), &was)?;
    let staged =
        project
            .sandbox
            .stage_edit(FILE, "line 5\nline 6\nline 7\n", "line 5\nsix\nline 7\n")?;
    assert_eq!((staged.first, staged.added, staged.removed), (3, 1, 1));
    assert_eq!(
        staged.diff,
        " line 3\n line 4\n line 5\n-line 6\n+six\n line 7\n line 8\n line 9\n"
    );
    let staged = project.sandbox.stage_edit(FILE, "line 5\n", "")?;
    assert_eq!((staged.added, staged.removed), (0, 1));
    let staged = project.sandbox.stage_create("src/new.rs", "one\ntwo")?;
    assert_eq!(staged.diff, "+one\n+two\n\\no newline at the end\n");
    Ok(())
}

#[test]
fn nothing_outside_the_project_or_hidden_is_ever_changed() -> Outcome {
    let project = Project::new()?;
    let outside = project.temp.path().join("other/a.rs");
    std::fs::write(&outside, "keep\n")?;
    std::fs::create_dir_all(project.at("vendor/.git/hooks"))?;
    std::fs::write(project.at("vendor/.git/config"), "keep\n")?;
    std::fs::write(project.at("server.pem"), "keep\n")?;
    std::fs::write(project.at(FILE), "keep\n")?;
    symlink(&outside, project.at("link.rs"))?;
    symlink(project.temp.path().join("other"), project.at("linked"))?;
    std::fs::hard_link(&outside, project.at("hard.rs"))?;
    let absolute = outside.to_string_lossy().into_owned();
    for path in [
        "../other/a.rs",
        "src/../../other/a.rs",
        absolute.as_str(),
        "~/a.rs",
        "link.rs",
        "linked/a.rs",
        "hard.rs",
        "vendor/.git/config",
        ".git/hooks/pre-commit",
        ".env",
        "server.pem",
        "credentials.json",
        ".",
        "src",
    ] {
        assert!(
            project.sandbox.stage_edit(path, "keep", "x").is_err(),
            "{path}"
        );
    }
    for path in [
        "../other/new.rs",
        "linked/new.rs",
        "link.rs",
        ".git/hooks/pre-commit",
        "vendor/.git/x",
        "src/.env",
        "id_rsa.pub",
        FILE,
        "src/a.rs/b.rs",
        "a\nb.rs",
    ] {
        assert!(project.sandbox.stage_create(path, "x").is_err(), "{path}");
    }
    assert_eq!(std::fs::read_to_string(outside)?, "keep\n");
    let inside = Sandbox::new(project.at("vendor/.git"), project.temp.path().join("data"));
    assert!(inside.stage_create("notes", "x").is_err());
    Ok(())
}

#[test]
fn a_folder_swapped_for_a_link_after_approval_is_not_followed() -> Outcome {
    let project = Project::new()?;
    let staged = project.sandbox.stage_create("src/new.rs", "x\n")?;
    std::fs::remove_dir(project.at("src"))?;
    symlink(project.temp.path().join("other"), project.at("src"))?;
    assert!(project.sandbox.write(&staged.change, SPARE).is_err());
    assert_eq!(
        std::fs::read_dir(project.temp.path().join("other"))?.count(),
        0
    );
    Ok(())
}

#[test]
fn unusual_text_files_and_modes_are_refused_with_a_reason() -> Outcome {
    let project = Project::new()?;
    let file = project.at(FILE);
    for bytes in [&b"a\0b"[..], &[b'a', 0xff, b'b']] {
        std::fs::write(&file, bytes)?;
        assert!(project.sandbox.stage_edit(FILE, "a", "x").is_err());
    }
    std::fs::write(&file, "one one\npassword = Sup3rS3cret99\n")?;
    for (old, new) in [
        ("one", "x"),
        ("missing", "x"),
        ("", "x"),
        ("password", "word"),
        ("one one", "one\u{202e} one"),
        ("one one", "\u{1b}[2J"),
    ] {
        assert!(project.sandbox.stage_edit(FILE, old, new).is_err(), "{old}");
    }
    std::fs::write(&file, "x".repeat(MAX_CHANGE) + "\n")?;
    let long = "y".repeat(MAX_CHANGE + 1);
    assert!(project.sandbox.stage_edit(FILE, "x\n", &long).is_err());
    assert!(project.sandbox.stage_create("src/b.rs", &long).is_err());
    std::fs::write(&file, "one\n")?;
    for mode in [0o444, 0o4755] {
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode))?;
        assert!(project.sandbox.stage_edit(FILE, "one", "x").is_err());
    }
    Ok(())
}

#[test]
fn a_later_change_is_never_overwritten_by_a_write_or_an_undo() -> Outcome {
    let project = Project::new()?;
    let file = project.at(FILE);
    std::fs::write(&file, "one\n")?;
    let staged = project.sandbox.stage_edit(FILE, "one", "two")?;
    std::fs::write(&file, "one\nmine\n")?;
    assert!(matches!(
        project.sandbox.write(&staged.change, SPARE)?,
        Written::Left(_)
    ));
    assert_eq!(std::fs::read_to_string(&file)?, "one\nmine\n");
    std::fs::write(&file, "one\n")?;
    project.sandbox.write(&staged.change, SPARE)?;
    std::fs::write(&file, "two\nmine\n")?;
    assert!(matches!(
        project
            .sandbox
            .undo(Permit::for_tests(), &staged.change, SPARE)?,
        Written::Left(_)
    ));
    assert_eq!(std::fs::read_to_string(&file)?, "two\nmine\n");

    let made = project.sandbox.stage_create("src/deep/er/new.rs", "x\n")?;
    project.sandbox.write(&made.change, SPARE)?;
    assert_eq!(
        project
            .sandbox
            .undo(Permit::for_tests(), &made.change, SPARE)?,
        Written::Done
    );
    assert!(!project.at("src/deep/er/new.rs").exists());
    project.sandbox.write(&made.change, SPARE)?;
    std::fs::write(project.at("src/deep/er/new.rs"), "mine\n")?;
    assert!(matches!(
        project
            .sandbox
            .undo(Permit::for_tests(), &made.change, SPARE)?,
        Written::Left(_)
    ));
    assert!(matches!(
        project.sandbox.write(&made.change, SPARE)?,
        Written::Left(_)
    ));
    assert_eq!(
        std::fs::read_to_string(project.at("src/deep/er/new.rs"))?,
        "mine\n"
    );
    Ok(())
}

#[test]
fn a_change_that_slips_in_at_the_swap_is_put_back() -> Outcome {
    let project = Project::new()?;
    let file = project.at(FILE);
    std::fs::write(&file, "one\n")?;
    let place = project.sandbox.place(FILE, None)?;
    let read = place.read("a.rs")?.ok_or("missing")?;
    std::fs::write(&file, "mine\n")?;
    let done = place.swap(
        Permit::for_tests(),
        Some(&read),
        Some(b"two\n"),
        None,
        SPARE,
    )?;
    assert!(matches!(done, Written::Left(_)));
    assert_eq!(std::fs::read_to_string(&file)?, "mine\n");
    assert!(matches!(
        place.swap(Permit::for_tests(), Some(&read), None, None, SPARE)?,
        Written::Left(_)
    ));
    assert_eq!(std::fs::read_to_string(&file)?, "mine\n");
    assert!(!project.spare().exists());
    Ok(())
}

fn writer(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new().append(true).open(path)
}

#[test]
fn a_file_a_program_has_open_for_writing_is_left_alone() -> Outcome {
    let project = Project::new()?;
    let file = project.at(FILE);
    std::fs::write(&file, "one\n")?;
    let staged = project.sandbox.stage_edit(FILE, "one", "two")?;
    let held = writer(&file)?;
    let done = project.sandbox.write(&staged.change, SPARE)?;
    assert!(
        matches!(&done, Written::Left(why) if why.contains("open for writing")),
        "{done:?}"
    );
    let gone =
        project
            .sandbox
            .transfer(Permit::for_tests(), FILE, Some(b"one\n"), None, None, SPARE);
    assert!(gone.is_err_and(|why| why.contains("open for writing")));
    assert_eq!(std::fs::read_to_string(&file)?, "one\n");
    assert!(!project.spare().exists());
    drop(held);
    let reader = std::fs::File::open(&file)?;
    assert_eq!(project.sandbox.write(&staged.change, SPARE)?, Written::Done);
    assert_eq!(std::fs::read_to_string(&file)?, "two\n");
    drop(reader);
    let held = writer(&file)?;
    assert!(matches!(
        project
            .sandbox
            .undo(Permit::for_tests(), &staged.change, SPARE)?,
        Written::Left(_)
    ));
    assert_eq!(std::fs::read_to_string(&file)?, "two\n");
    drop(held);
    assert_eq!(
        project
            .sandbox
            .undo(Permit::for_tests(), &staged.change, SPARE)?,
        Written::Done
    );
    Ok(())
}

#[test]
fn a_program_that_still_holds_the_old_file_after_the_swap_keeps_it() -> Outcome {
    let project = Project::new()?;
    let (file, spare) = (project.at(FILE), project.spare());
    std::fs::write(&file, "two\n")?;
    std::fs::write(&spare, "one\n")?;
    let held = writer(&spare)?;
    let place = project.sandbox.place(FILE, None)?;
    let was = place.read(SPARE)?.ok_or("missing")?;
    let done = place.confirm(Permit::for_tests(), &was, Some(b"two\n"), SPARE)?;
    assert!(
        matches!(&done, Written::Left(why) if why.contains("open for writing")),
        "{done:?}"
    );
    assert_eq!(std::fs::read_to_string(&file)?, "one\n");
    assert!(!spare.exists());
    std::fs::write(&file, "two\n")?;
    std::fs::write(&spare, "one\n")?;
    let late = writer(&spare)?;
    let found = project.sandbox.standing(
        Permit::for_tests(),
        FILE,
        Some(&digest(b"one\n")),
        Some(&digest(b"two\n")),
        SPARE,
    )?;
    assert_eq!(found, Standing::Changed);
    assert_eq!(std::fs::read_to_string(&file)?, "one\n");
    drop((held, late));
    Ok(())
}

#[test]
fn what_was_written_is_read_back() -> Outcome {
    let project = Project::new()?;
    let (file, spare) = (project.at(FILE), project.spare());
    std::fs::write(&file, "theirs\n")?;
    std::fs::write(&spare, "one\n")?;
    let place = project.sandbox.place(FILE, None)?;
    let was = place.read(SPARE)?.ok_or("missing")?;
    let done = place.confirm(Permit::for_tests(), &was, Some(b"two\n"), SPARE)?;
    assert!(
        matches!(&done, Written::Left(why) if why.contains("just after")),
        "{done:?}"
    );
    assert_eq!(std::fs::read_to_string(&file)?, "theirs\n");
    assert!(!spare.exists());
    Ok(())
}

#[test]
fn after_a_crash_the_files_themselves_say_what_happened() -> Outcome {
    let project = Project::new()?;
    let (one, two) = (digest(b"one"), digest(b"two"));
    for (now, spare, wanted, left) in [
        (Some("one"), None, Standing::Before, Some("one")),
        (Some("one"), Some("tw"), Standing::Before, Some("one")),
        (Some("two"), Some("one"), Standing::After, Some("two")),
        (Some("two"), None, Standing::After, Some("two")),
        (Some("two"), Some("mine"), Standing::Changed, Some("mine")),
        (Some("mine"), Some("two"), Standing::Changed, Some("mine")),
        (Some("mine"), Some("one"), Standing::Unknown, Some("mine")),
        (Some("mine"), None, Standing::Unknown, Some("mine")),
        (None, None, Standing::Unknown, None),
    ] {
        for (path, text) in [(project.at(FILE), now), (project.spare(), spare)] {
            match text {
                Some(text) => std::fs::write(path, text)?,
                None => {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
        let found =
            project
                .sandbox
                .standing(Permit::for_tests(), FILE, Some(&one), Some(&two), SPARE)?;
        assert_eq!(found, wanted, "{now:?} {spare:?}");
        assert_eq!(
            std::fs::read_to_string(project.at(FILE)).ok().as_deref(),
            left
        );
        assert!(!project.spare().exists(), "{now:?} {spare:?}");
    }
    for (now, spare, wanted, left) in [
        (None, Some("tw"), Standing::Before, None),
        (Some("two"), None, Standing::After, Some("two")),
        (Some("mine"), Some("two"), Standing::Changed, Some("mine")),
    ] {
        for (path, text) in [(project.at(FILE), now), (project.spare(), spare)] {
            match text {
                Some(text) => std::fs::write(path, text)?,
                None => {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
        let found = project
            .sandbox
            .standing(Permit::for_tests(), FILE, None, Some(&two), SPARE)?;
        assert_eq!(found, wanted, "new: {now:?} {spare:?}");
        assert_eq!(
            std::fs::read_to_string(project.at(FILE)).ok().as_deref(),
            left
        );
    }
    std::fs::remove_file(project.at(FILE))?;
    std::fs::write(project.spare(), "mine")?;
    let found = project
        .sandbox
        .standing(Permit::for_tests(), FILE, Some(&two), None, SPARE)?;
    assert_eq!(found, Standing::Changed);
    assert_eq!(std::fs::read_to_string(project.at(FILE))?, "mine");
    Ok(())
}

#[test]
fn automatic_edits_stop_at_files_that_can_do_harm() -> Outcome {
    let project = Project::new()?;
    std::fs::write(project.at(".gitignore"), "local/\n*.log\n")?;
    for path in [
        "Cargo.toml",
        "src/package.json",
        "deep/config.yml",
        "Cargo.lock",
        "package-lock.json",
        "yarn.lock",
        "Makefile",
        "build.rs",
        "Dockerfile.dev",
        "vite.config.ts",
        "run.sh",
        "ci/check.py",
        "db/migrations/01.sql",
        "AGENTS.md",
        "docs/claude.md",
        "local/notes.txt",
        "out.log",
    ] {
        let staged = project.sandbox.stage_create(path, "x\n")?;
        assert!(staged.risk.is_some(), "{path}");
    }
    for path in ["src/new.rs", "README.md", "docs/guide.txt", "src/page.html"] {
        let staged = project.sandbox.stage_create(path, "x\n")?;
        assert_eq!(staged.risk, None, "{path}");
    }
    let text = |lines: usize| "line\n".repeat(lines);
    let secret = "const PASSWORD = \"Sup3rS3cret99\";\n";
    for (content, risky) in [
        (text(201), true),
        (text(200), false),
        ("#!/usr/bin/env python\n".to_owned(), true),
        (secret.to_owned(), true),
    ] {
        let staged = project.sandbox.stage_create("src/new.rs", &content)?;
        assert_eq!(staged.risk.is_some(), risky, "{}", staged.added);
    }
    let numbered: String = (0..30).map(|n| format!("{n}.\n")).collect();
    std::fs::write(project.at(FILE), &numbered)?;
    for (old, risky) in [
        (numbered.clone(), true),
        (numbered[..numbered.len() / 2 + 20].to_owned(), true),
        ("29.\n".to_owned(), false),
    ] {
        let staged = project.sandbox.stage_edit(FILE, &old, "")?;
        assert_eq!(staged.risk.is_some(), risky, "{:?}", staged.risk);
    }
    std::fs::set_permissions(project.at(FILE), std::fs::Permissions::from_mode(0o755))?;
    let staged = project.sandbox.stage_edit(FILE, "29.", "x")?;
    assert!(staged.risk.is_some());
    Ok(())
}

#[test]
fn a_python_cache_rewritten_by_a_command_is_not_a_change() -> Outcome {
    let project = Project::new()?;
    std::fs::create_dir_all(project.at("src/__pycache__"))?;
    let cached = "src/__pycache__/a.cpython-314.pyc";
    std::fs::write(project.at(cached), "old")?;
    let took = project
        .sandbox
        .taken(cached, Some(b"new".to_vec()), 0o644)?;
    assert!(matches!(took, super::command::Took::Ignored), "{took:?}");
    Ok(())
}
