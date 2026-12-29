use std::{
    collections::BTreeSet,
    error::Error,
    fs,
    path::{Path, PathBuf},
};

const PROJECT: &str = "core/src/tool/files/edit/place.rs";

const OWN_DATA: &[&str] = &[
    "cli/src/tui/attention.rs",
    "cli/src/tui/mod.rs",
    "cli/src/tui/prefs.rs",
    "core/src/check.rs",
    "core/src/check/command.rs",
    "core/src/credential.rs",
    "core/src/model/app.rs",
    "core/src/model/catalog.rs",
    "core/src/model/remote.rs",
    "core/src/paths.rs",
    "core/src/storage/backup.rs",
    "core/src/storage/mod.rs",
    "daemon/src/main.rs",
    "daemon/src/server.rs",
];

const CHANGES_FILES: &[&str] = &[
    "renameat",
    "unlinkat",
    "mkdirat",
    "symlinkat",
    "linkat(",
    "ftruncate",
    "OFlags::WRONLY",
    "OFlags::RDWR",
    "OFlags::CREATE",
    "fs::write",
    "fs::rename",
    "fs::remove",
    "fs::create_dir",
    "fs::copy",
    "fs::hard_link",
    "fs::set_permissions",
    "File::create",
    "OpenOptions",
    "symlink(",
    "set_len",
    "write_all_at",
    "DirBuilder",
];

const STARTS_PROGRAMS: &[&str] = &[
    "cli/src/client.rs",
    "cli/src/doctor.rs",
    "cli/src/tui/clipboard.rs",
    "cli/src/tui/mod.rs",
    "core/src/check.rs",
    "core/src/credential.rs",
    "core/src/model/app.rs",
    "core/src/tool/evidence.rs",
    "daemon/src/forward.rs",
];

fn sources(folder: &Path, found: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let path = entry?.path();
        let test = path
            .file_stem()
            .is_some_and(|name| name == "tests" || name == "test");
        if test {
            continue;
        }
        if path.is_dir() {
            sources(&path, found)?;
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }
    Ok(())
}

fn shipped() -> Result<Vec<(String, String)>, Box<dyn Error>> {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut paths = Vec::new();
    for name in ["cli", "core", "daemon", "protocol"] {
        sources(&crates.join(name).join("src"), &mut paths)?;
    }
    paths
        .into_iter()
        .map(|path| {
            let text = fs::read_to_string(&path)?;
            let inline = text.match_indices("#[cfg(test)]\nmod ").find(|(at, mark)| {
                text[at + mark.len()..]
                    .lines()
                    .next()
                    .is_some_and(|line| line.ends_with('{'))
            });
            let text = match inline {
                Some((at, _)) => text[..at].to_owned(),
                None => text,
            };
            let name = path.strip_prefix(&crates)?.display().to_string();
            Ok((name, text))
        })
        .collect()
}

fn holding<'a>(files: &'a [(String, String)], words: &[&str]) -> BTreeSet<&'a str> {
    files
        .iter()
        .filter(|(_, text)| words.iter().any(|word| text.contains(word)))
        .map(|(name, _)| name.as_str())
        .collect()
}

#[test]
fn only_the_gated_module_and_ren_own_data_change_files() -> Result<(), Box<dyn Error>> {
    let files = shipped()?;
    let mut allowed: BTreeSet<&str> = OWN_DATA.iter().copied().collect();
    allowed.insert(PROJECT);
    assert_eq!(holding(&files, CHANGES_FILES), allowed);
    assert_eq!(
        holding(&files, &["Command::new"]),
        STARTS_PROGRAMS.iter().copied().collect()
    );
    Ok(())
}

#[test]
fn only_the_gate_makes_a_permit_and_every_project_write_asks_for_one() -> Result<(), Box<dyn Error>>
{
    let files = shipped()?;
    assert_eq!(
        holding(&files, &["Permit(())", "Self(())"]),
        BTreeSet::from(["core/src/storage/permit.rs"])
    );
    let writer = files
        .iter()
        .find_map(|(name, text)| (name == PROJECT).then_some(text))
        .ok_or("the writer moved")?;
    for signature in writer.split("fn ").skip(1) {
        let signature = signature.split('{').next().unwrap_or(signature);
        let changes = ["rename(", "remove(", "fill(", "swap(", "made(", "confirm("]
            .iter()
            .any(|name| signature.starts_with(name));
        assert!(!changes || signature.contains("Permit"), "{signature}");
    }
    Ok(())
}

#[test]
fn ren_never_calls_a_change_correct() -> Result<(), Box<dyn Error>> {
    let claims = |line: &str| {
        line.to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .any(|word| matches!(word, "correct" | "correctly" | "correctness"))
    };
    let edits_a_note =
        |name: &str| name.starts_with("cli/src/tui/memory") || name == "cli/src/tui/app/actions.rs";
    for (name, text) in shipped()? {
        for line in text
            .lines()
            .filter(|line| line.contains('"') && claims(line))
        {
            assert!(edits_a_note(&name), "{name}: {line}");
        }
    }
    Ok(())
}
