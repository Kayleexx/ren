const COMPARED: usize = 20;
const SHOWN: usize = 8;
const WIDTH: usize = 200;

pub(super) fn nearest(text: &str, old: &str) -> Option<String> {
    let wanted: Vec<&str> = old.lines().map(str::trim).take(COMPARED).collect();
    let lines: Vec<&str> = text.lines().collect();
    let score = |at: usize| -> usize {
        let pairs = wanted.iter().zip(&lines[at..]);
        pairs.map(|(want, line)| alike(want, line.trim())).sum()
    };
    let (best, at) = (0..lines.len())
        .map(|at| (score(at), at))
        .max_by_key(|&(found, at)| (found, std::cmp::Reverse(at)))?;
    let length: usize = wanted.iter().map(|line| line.len()).sum();
    if best * 2 < length || best == 0 {
        return None;
    }
    let shown: Vec<&str> = lines[at..]
        .iter()
        .take(wanted.len().min(SHOWN))
        .map(|line| &line[..line.floor_char_boundary(WIDTH)])
        .collect();
    Some(format!("line {}:\n{}", at + 1, shown.join("\n")))
}

fn alike(want: &str, line: &str) -> usize {
    let (want, line) = (want.as_bytes(), line.as_bytes());
    let start = want.iter().zip(line).take_while(|(a, b)| a == b).count();
    let rest = want[start..].iter().rev().zip(line[start..].iter().rev());
    start + rest.take_while(|(a, b)| a == b).count()
}

#[cfg(test)]
mod tests {
    use super::nearest;

    #[test]
    fn the_nearest_lines_are_shown_only_when_they_are_close() {
        let text = "def a():\n    return 1\n\n\ndef b():\n    return 2\n";
        assert_eq!(
            nearest(text, "def b():\n\treturn 2").as_deref(),
            Some("line 5:\ndef b():\n    return 2")
        );
        assert_eq!(
            nearest(text, "    return 22").as_deref(),
            Some("line 6:\n    return 2")
        );
        assert_eq!(nearest(text, "class Missing:"), None);
        assert_eq!(nearest("", "x"), None);
    }
}
