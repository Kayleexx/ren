use crate::storage::needle;

const MOST_CELLS: usize = 64 << 20;
const ENOUGH_LINES: usize = 3;

fn lines(text: &str) -> Vec<String> {
    text.lines()
        .map(needle)
        .filter(|line| !line.is_empty())
        .collect()
}

fn without_notes(text: &str) -> &str {
    let mut rest = text;
    while let Some((first, after)) = rest.split_once('\n')
        && first.starts_with('[')
        && first.contains(' ')
    {
        rest = after;
    }
    rest.split("\n[truncated: ").next().unwrap_or(rest)
}

fn common(old: &[String], new: &[String]) -> usize {
    if old.is_empty() || new.is_empty() {
        return 0;
    }
    let mut row = vec![0_u32; old.len() + 1];
    for line in new {
        let mut corner = 0;
        for (at, other) in old.iter().enumerate() {
            let above = row[at + 1];
            row[at + 1] = if line == other {
                corner + 1
            } else {
                above.max(row[at])
            };
            corner = above;
        }
    }
    row[old.len()] as usize
}

fn spans(old: &[String], quoted: &str) -> Vec<std::ops::Range<usize>> {
    (0..old.len())
        .filter_map(|from| {
            let mut rest = quoted;
            for (to, line) in old.iter().enumerate().skip(from) {
                rest = rest.strip_prefix(line.as_str())?;
                if rest.is_empty() {
                    return Some(from..to + 1);
                }
            }
            None
        })
        .collect()
}

pub(crate) fn in_place(before: &str, now: &str, quoted: &[&str], middle: bool) -> bool {
    let (old, new) = (lines(without_notes(before)), lines(now));
    if middle {
        return old.len() >= ENOUGH_LINES
            && new.windows(old.len()).filter(|part| *part == old).count() == 1;
    }
    let start = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let left = old.len().min(new.len()) - start;
    let ends = old.iter().rev().zip(new.iter().rev()).take(left);
    let end = ends.take_while(|(a, b)| a == b).count();
    let changed = start..old.len() - end;
    let (part, new) = (&old[changed.clone()], &new[start..new.len() - end]);
    if part.len().saturating_mul(new.len()) > MOST_CELLS {
        return false;
    }
    let most = common(part, new);
    quoted.iter().all(|quoted| {
        let found = spans(&old, quoted);
        !found.is_empty()
            && found
                .into_iter()
                .filter(|span| span.start < changed.end && span.end > changed.start)
                .all(|span| {
                    let from = span.start.max(changed.start) - start;
                    let to = span.end.min(changed.end) - start;
                    let rest = [&part[..from], &part[to..]].concat();
                    common(&rest, new) + (to - from) == most
                })
    })
}

pub(crate) fn in_order(before: &str, now: &str, quoted: &[&str]) -> bool {
    let file = |line: &&str| line.split_once(": ").map(|(file, _)| needle(file));
    let files: Vec<_> = before
        .lines()
        .filter(|line| quoted.contains(&needle(line).as_str()))
        .map(|line| file(&line))
        .collect();
    let of = |text: &str| -> Vec<String> {
        let kept = text.lines().filter(|line| files.contains(&file(line)));
        kept.map(needle).collect()
    };
    let (old, new) = (of(before), of(now));
    let mut rest = new.iter();
    old.iter().all(|line| rest.any(|other| other == line))
}
