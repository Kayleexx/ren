use super::Ran;
use crate::tool::GENERATED;
use std::{fs, path::Path};

pub(crate) const PROBES: usize = 5;
const CANARIES: usize = 100;
const VISITED: usize = 20_000;
const MARKS: [&str; 2] = ["ren-canary", "ren_canary"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Framework {
    Python,
    Jest,
    Go,
    Cargo,
}

pub(crate) fn framework(command: &str) -> Option<Framework> {
    let named = |words: &[&str]| words.iter().any(|word| command.contains(word));
    if named(&["unittest", "pytest"]) {
        Some(Framework::Python)
    } else if named(&["jest"]) {
        Some(Framework::Jest)
    } else if named(&["go test"]) {
        Some(Framework::Go)
    } else if named(&["cargo test", "cargo nextest"]) {
        Some(Framework::Cargo)
    } else {
        None
    }
}

impl Framework {
    fn takes(self, path: &str) -> bool {
        let name = path.rsplit('/').next().unwrap_or(path);
        let folder = path.rsplit('/').nth(1);
        match self {
            Self::Python => {
                name.ends_with(".py") && (name.starts_with("test_") || name.ends_with("_test.py"))
            }
            Self::Jest => {
                [".js", ".ts", ".mjs", ".cjs"]
                    .iter()
                    .any(|end| name.ends_with(end))
                    && [".test.", ".spec."].iter().any(|mark| name.contains(mark))
            }
            Self::Go => name.ends_with("_test.go"),
            Self::Cargo => {
                name.ends_with(".rs")
                    && (folder == Some("tests")
                        || (folder == Some("src") && matches!(name, "lib.rs" | "main.rs")))
            }
        }
    }

    const fn failing(self) -> &'static str {
        match self {
            Self::Python => {
                "\n\nimport unittest as _ren_unittest\n\n\nclass ZzRenCanary(_ren_unittest.TestCase):\n    def test_ren_canary(self):\n        self.fail(\"ren-canary\")\n"
            }
            Self::Jest => "\ntest('ren-canary', () => { throw new Error('ren-canary'); });\n",
            Self::Go => "\nfunc TestRenCanary(t *testing.T) { t.Fatal(\"ren-canary\") }\n",
            Self::Cargo => "\n#[test]\nfn ren_canary() { panic!(\"ren-canary\") }\n",
        }
    }
}

pub(crate) fn canaries(project: &Path, framework: Framework) -> Vec<(String, Vec<u8>)> {
    let mut pending = vec![project.to_path_buf()];
    let mut found = Vec::new();
    let mut visited = 0;
    while let Some(folder) = pending.pop() {
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited > VISITED || found.len() >= CANARIES {
                return found;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if !name.starts_with('.') && !GENERATED.contains(&&*name) {
                    pending.push(entry.path());
                }
                continue;
            }
            let path = entry.path();
            let Some(relative) = path.strip_prefix(project).ok().and_then(Path::to_str) else {
                continue;
            };
            if kind.is_file()
                && framework.takes(relative)
                && let Ok(mut content) = fs::read(&path)
            {
                content.extend_from_slice(framework.failing().as_bytes());
                found.push((relative.to_owned(), content));
            }
        }
    }
    found
}

pub(crate) fn caught(ran: &Ran) -> Option<bool> {
    if ran.unrun.is_some() || ran.disturbed || ran.code.is_none() {
        None
    } else if ran.passed() {
        Some(false)
    } else {
        MARKS
            .iter()
            .any(|mark| ran.output.contains(mark))
            .then_some(true)
    }
}

pub(crate) fn breaking(path: &str) -> Option<&'static str> {
    let end = path.rsplit('.').next()?;
    Some(match end {
        "py" => "\nraise RuntimeError(\"ren-probe\")\n",
        "js" | "ts" | "mjs" | "cjs" => "\nthrow new Error(\"ren-probe\");\n",
        "rs" => "\ncompile_error!(\"ren-probe\");\n",
        "go" => "\nvar _ = renProbe\n",
        _ => return None,
    })
}
