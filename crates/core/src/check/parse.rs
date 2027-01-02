const MAX_NAMES: usize = 100;

#[derive(Debug, Default)]
pub(super) struct Tally {
    pub started: bool,
    pub tests: Option<u32>,
    pub failed: Vec<String>,
}

fn before(line: &str, word: &str) -> Option<u32> {
    let words: Vec<&str> = line
        .split(|c: char| c.is_whitespace() || ",;:()=".contains(c))
        .filter(|w| !w.is_empty())
        .collect();
    let at = words.iter().position(|w| *w == word)?;
    words.get(at.checked_sub(1)?)?.parse().ok()
}

fn after(line: &str, word: &str) -> Option<u32> {
    let rest = line.split_once(word)?.1;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

impl Tally {
    pub(super) fn line(&mut self, line: &str) {
        if line == super::STARTED.trim_end() {
            self.started = true;
            return;
        }
        let line = line.trim();
        if line.starts_with("test result:") {
            let ran = before(line, "passed")
                .unwrap_or(0)
                .saturating_add(before(line, "failed").unwrap_or(0));
            self.add(ran);
        } else if let Some(rest) = line.strip_prefix("test ")
            && let Some(name) = rest.strip_suffix(" ... FAILED")
        {
            self.name(name);
        } else if let Some(rest) = line.strip_prefix("Ran ")
            && (rest.contains(" test in ") || rest.contains(" tests in "))
        {
            self.add(
                rest.split(' ')
                    .next()
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(0),
            );
        } else if line.starts_with("OK (") || line.starts_with("FAILED (") {
            let skipped = after(line, "skipped=").unwrap_or(0);
            self.tests = self.tests.map(|ran| ran.saturating_sub(skipped));
        } else if let Some(name) = line
            .strip_prefix("FAIL: ")
            .or_else(|| line.strip_prefix("ERROR: "))
            .or_else(|| line.strip_prefix("--- FAIL: "))
        {
            self.name(name);
        } else if let Some(rest) = line.strip_prefix("FAILED ")
            && rest.contains("::")
        {
            self.name(rest.split(" - ").next().unwrap_or(rest));
        } else if line.starts_with("--- PASS: ") {
            self.add(1);
        } else if line.starts_with("Tests:") && line.ends_with("total") {
            let ran = before(line, "passed")
                .unwrap_or(0)
                .saturating_add(before(line, "failed").unwrap_or(0));
            self.add(ran);
        } else if (line.contains(" passed") || line.contains(" failed"))
            && line.contains(" in ")
            && line.trim_end_matches(['=', ' ']).ends_with('s')
        {
            let ran = before(line.trim_matches('='), "passed")
                .unwrap_or(0)
                .saturating_add(before(line.trim_matches('='), "failed").unwrap_or(0));
            self.add(ran);
        }
    }

    fn add(&mut self, ran: u32) {
        self.tests = Some(self.tests.unwrap_or(0).saturating_add(ran));
    }

    fn name(&mut self, name: &str) {
        let name: String = name.trim().chars().take(120).collect();
        if self.failed.len() < MAX_NAMES && !self.failed.contains(&name) {
            self.failed.push(name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Tally;

    fn read(output: &str) -> (Option<u32>, Vec<String>) {
        let mut tally = Tally::default();
        output.lines().for_each(|line| tally.line(line));
        (tally.tests, tally.failed)
    }

    #[test]
    fn counts_and_failed_names_are_read_from_common_runners() {
        let cargo = "test a::b ... ok\ntest a::c ... FAILED\n\
            test result: FAILED. 1 passed; 1 failed; 2 ignored; 0 measured\n\
            test result: ok. 3 passed; 0 failed; 0 ignored";
        assert_eq!(read(cargo), (Some(5), vec!["a::c".to_owned()]));
        let unittest = "FAIL: test_total (test_cart.CartTest.test_total)\n\
            Ran 4 tests in 0.001s\n\nFAILED (failures=1, skipped=1)";
        assert_eq!(
            read(unittest),
            (
                Some(3),
                vec!["test_total (test_cart.CartTest.test_total)".to_owned()]
            )
        );
        let pytest = "FAILED tests/test_a.py::test_b - assert 1 == 2\n\
            ==== 1 failed, 6 passed, 2 skipped in 0.12s ====";
        assert_eq!(
            read(pytest),
            (Some(7), vec!["tests/test_a.py::test_b".to_owned()])
        );
        assert_eq!(read("Ran 0 tests in 0.000s").0, Some(0));
        assert_eq!(read("Tests:       1 failed, 3 passed, 4 total").0, Some(4));
        assert_eq!(read("all good\n3 files passed lint").0, None);
    }

    #[test]
    fn lines_that_only_look_like_results_are_not_counted() {
        for line in [
            "FAILED to build the project",
            "12 MB total",
            "Tests: 3 pending",
            "2 warnings",
        ] {
            assert_eq!(read(line), (None, Vec::new()), "{line}");
        }
    }

    #[test]
    fn a_failed_name_is_kept_once_and_the_list_is_bounded() {
        assert_eq!(read("--- FAIL: TestA\n--- FAIL: TestA").1, ["TestA"]);
        let many: String = (0..=super::MAX_NAMES)
            .map(|n| format!("--- FAIL: Test{n}\n"))
            .collect();
        assert_eq!(read(&many).1.len(), super::MAX_NAMES);
    }
}
