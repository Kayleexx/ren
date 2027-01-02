use super::Ran;
use crate::tool::GENERATED;
use std::{fs, path::Path};

pub(crate) const PROBES: usize = 5;
const CANARIES: usize = 100;
const VISITED: usize = 20_000;
const MARKS: [&str; 2] = ["ren-canary", "ren_canary"];

const PYTHON: &str = r#"

import unittest as _ren_unittest


class ZzRenCanary(_ren_unittest.TestCase):
    def test_ren_canary(self):
        for wrong in (
            lambda: self.assertEqual(1, 2),
            lambda: self.assertEqual("a", "b"),
            lambda: self.assertEqual([1], [2]),
            lambda: self.assertEqual({1: 1}, {1: 2}),
            lambda: self.assertEqual((1,), (2,)),
            lambda: self.assertEqual({1}, {2}),
            lambda: self.assertNotEqual(1, 1),
            lambda: self.assertTrue(False),
            lambda: self.assertFalse(True),
            lambda: self.assertIs(1, 2),
            lambda: self.assertIsNone(1),
            lambda: self.assertIsNotNone(None),
            lambda: self.assertIn(1, []),
            lambda: self.assertNotIn(1, [1]),
            lambda: self.assertIsInstance(1, str),
            lambda: self.assertAlmostEqual(1, 2),
            lambda: self.assertGreater(1, 2),
            lambda: self.assertLess(2, 1),
            lambda: self.assertCountEqual([1], [2]),
            lambda: self.assertRaises(ValueError, int, "1"),
        ):
            try:
                wrong()
            except AssertionError:
                continue
            return
        self.fail("ren-canary")
"#;

const JEST: &str = r#"
test('ren-canary', () => {
  for (const wrong of [
    () => expect(1).toBe(2),
    () => expect([1]).toEqual([2]),
    () => expect(false).toBeTruthy(),
    () => expect(true).toBeFalsy(),
  ]) {
    try { wrong(); } catch { continue; }
    return;
  }
  throw new Error('ren-canary');
});
"#;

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
            Self::Python => PYTHON,
            Self::Jest => JEST,
            Self::Go => "\nfunc TestRenCanary(t *testing.T) { t.Fatal(\"ren-canary\") }\n",
            Self::Cargo => "\n#[test]\nfn ren_canary() { panic!(\"ren-canary\") }\n",
        }
    }
}

pub(crate) fn canaries(
    project: &Path,
    drafted: &[(String, Option<Vec<u8>>)],
    framework: Framework,
) -> Vec<(String, Vec<u8>)> {
    let mut pending = vec![project.to_path_buf()];
    let failing = framework.failing().as_bytes();
    let mut found: Vec<(String, Vec<u8>)> = drafted
        .iter()
        .filter(|(path, _)| framework.takes(path))
        .filter_map(|(path, content)| Some((path.clone(), [content.as_deref()?, failing].concat())))
        .collect();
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
                && !drafted.iter().any(|(path, _)| path == relative)
                && let Ok(mut content) = fs::read(&path)
            {
                content.extend_from_slice(failing);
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

#[cfg(test)]
mod tests {
    use super::{CANARIES, Framework, breaking, canaries, caught};
    use crate::check::Ran;

    #[test]
    fn only_files_the_runner_would_load_as_tests_take_a_canary() {
        use Framework::{Cargo, Go, Jest, Python};
        for (framework, path, taken) in [
            (Python, "test_shop.py", true),
            (Python, "a/shop_test.py", true),
            (Python, "shop.py", false),
            (Python, "test_shop.txt", false),
            (Jest, "a.test.js", true),
            (Jest, "a.spec.ts", true),
            (Jest, "a.test.md", false),
            (Jest, "app.js", false),
            (Go, "shop_test.go", true),
            (Go, "shop.go", false),
            (Cargo, "tests/a.rs", true),
            (Cargo, "src/lib.rs", true),
            (Cargo, "src/main.rs", true),
            (Cargo, "src/shop.rs", false),
            (Cargo, "other/lib.rs", false),
            (Cargo, "tests/a.py", false),
        ] {
            assert_eq!(framework.takes(path), taken, "{path}");
        }
    }

    #[test]
    fn canaries_go_in_every_test_file_once_and_stop_at_the_limit() -> std::io::Result<()> {
        let project = tempfile::tempdir()?;
        let root = project.path();
        for folder in [".hidden", "node_modules", "more"] {
            std::fs::create_dir(root.join(folder))?;
            std::fs::write(root.join(folder).join("test_a.py"), "a\n")?;
        }
        std::fs::write(root.join("test_old.py"), "old\n")?;
        let drafted = [
            ("test_old.py".to_owned(), Some(b"new\n".to_vec())),
            ("test_gone.py".to_owned(), None),
        ];
        let found = canaries(root, &drafted, Framework::Python);
        let mut paths: Vec<&str> = found.iter().map(|(path, _)| path.as_str()).collect();
        paths.sort_unstable();
        assert_eq!(paths, ["more/test_a.py", "test_old.py"]);
        assert!(
            found
                .iter()
                .all(|(_, text)| { String::from_utf8_lossy(text).contains("ren-canary") })
        );
        assert!(found.iter().any(|(_, text)| text.starts_with(b"new\n")));
        for n in 0..CANARIES + 5 {
            std::fs::write(root.join(format!("test_{n}.py")), "x\n")?;
        }
        assert_eq!(canaries(root, &drafted, Framework::Python).len(), CANARIES);
        Ok(())
    }

    #[test]
    fn a_canary_counts_only_when_the_run_really_failed_on_it() {
        let ran = |code, output: &str| Ran {
            code,
            output: output.to_owned(),
            ..Ran::default()
        };
        assert_eq!(caught(&ran(Some(1), "ren-canary")), Some(true));
        assert_eq!(caught(&ran(Some(1), "ren_canary")), Some(true));
        assert_eq!(caught(&ran(Some(1), "SyntaxError")), None);
        assert_eq!(caught(&ran(Some(0), "ren-canary")), Some(false));
        assert_eq!(caught(&ran(None, "ren-canary")), None);
        assert_eq!(caught(&Ran::unrun("no")), None);
        let disturbed = Ran {
            disturbed: true,
            ..ran(Some(1), "ren-canary")
        };
        assert_eq!(caught(&disturbed), None);
    }

    #[test]
    fn every_language_ren_can_probe_has_a_line_that_breaks_it() {
        for path in ["a.py", "a.js", "a.ts", "a.mjs", "a.cjs", "a.rs", "a.go"] {
            assert!(breaking(path).is_some(), "{path}");
        }
        assert_eq!(breaking("a.md"), None);
    }
}
