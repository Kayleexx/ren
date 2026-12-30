use percent_encoding::percent_decode_str;
use regex::bytes::Regex;
use std::{collections::HashSet, sync::LazyLock};

pub(crate) const NOT_SENT: &str = "not sent: ";
const SEARCH_CHARS: usize = 400;
const ADDRESS_CHARS: usize = 2000;
const COPIED: usize = 32;
const WHOLE: usize = 24;
const SPLIT_KEY: usize = 8;
pub(crate) const HELD_KEY: &str = "it holds what looks like a password or key";

static KEY_START: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?-u)\b(?:(?:A3T[A-Z0-9]|AKIA|ASIA|ABIA|ACCA)[A-Z0-9]{16}",
        r"|(?:gh[pousr]_|github_pat_|glpat-|xox[abposr]-|(?:sk|rk)_(?:test|live|prod)_|AIza|whsec_",
        r"|sk-(?:(?:ant|proj|or|svcacct)-(?:(?:api[0-9]+|v[0-9]+|admin[0-9]*)-)?)?)",
        r"[A-Za-z0-9]{16})"
    ))
    .ok()
});

pub(crate) fn keyed(text: &str) -> bool {
    let spaced = text.replace('+', " ");
    let forms = [
        text.into(),
        percent_decode_str(text).decode_utf8_lossy(),
        percent_decode_str(&spaced).decode_utf8_lossy(),
    ];
    forms.iter().any(|form| {
        KEY_START
            .as_ref()
            .is_some_and(|key| key.is_match(form.as_bytes()))
    })
}

pub(crate) struct Outgoing<'a> {
    pub(crate) text: &'a str,
    pub(crate) search: bool,
    pub(crate) given: bool,
    pub(crate) keys: &'a [String],
    pub(crate) read: &'a [String],
    pub(crate) typed: &'a [String],
}

pub(crate) fn refusal(out: &Outgoing<'_>, hidden: impl Fn(&str) -> bool) -> Option<&'static str> {
    let decoded = percent_decode_str(out.text).decode_utf8_lossy();
    let spaced = percent_decode_str(&out.text.replace('+', " "))
        .decode_utf8_lossy()
        .into_owned();
    let joined = letters(&spaced);
    let split = |key: &String| {
        let key = letters(key);
        key.len() >= SPLIT_KEY && joined.windows(key.len()).any(|w| w == key)
    };
    let secret = [out.text, &decoded, &spaced]
        .into_iter()
        .any(|form| hidden(form) || out.keys.iter().any(|key| form.contains(key.as_str())));
    if secret || keyed(out.text) || out.keys.iter().any(split) {
        return Some(HELD_KEY);
    }
    let linked = !out.search && out.read.iter().any(|read| read.contains(out.text));
    if !out.given && !linked && copied(&spaced, out.read, out.typed) {
        return Some(
            "it copies a long piece of a file; say it shortly in your own words, without quoting",
        );
    }
    let longest = if out.search {
        SEARCH_CHARS
    } else {
        ADDRESS_CHARS
    };
    (out.text.chars().count() > longest).then_some("it is too long to send")
}

fn letters(text: &str) -> Vec<u8> {
    let kept: String = text.chars().filter(|c| c.is_alphanumeric()).collect();
    kept.to_lowercase().into_bytes()
}

fn copied(out: &str, read: &[String], typed: &[String]) -> bool {
    let out = letters(out);
    let holds = |text: &[u8], part: &[u8]| text.windows(part.len()).any(|w| w == part);
    let typed: Vec<Vec<u8>> = typed.iter().map(|text| letters(text)).collect();
    let read: Vec<Vec<u8>> = read.iter().map(|text| letters(text)).collect();
    if out.len() >= WHOLE
        && !typed.iter().any(|text| holds(text, &out))
        && read.iter().any(|text| holds(text, &out))
    {
        return true;
    }
    let mut wanted: HashSet<&[u8]> = out.windows(COPIED).collect();
    for text in &typed {
        for window in text.windows(COPIED) {
            wanted.remove(window);
        }
    }
    !wanted.is_empty()
        && read
            .iter()
            .any(|text| text.windows(COPIED).any(|w| wanted.contains(w)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(text: &str, read: &str, typed: &str) -> bool {
        let out = Outgoing {
            text,
            search: true,
            given: false,
            keys: &["k-12345678".to_owned()],
            read: &[read.to_owned()],
            typed: &[typed.to_owned()],
        };
        refusal(&out, |form| form.contains("hunter2")).is_some()
    }

    #[test]
    fn keys_secrets_and_copied_lines_are_refused_however_they_are_spaced() {
        let line = "def total(items): return sum(item.price * item.count for item in items)";
        assert!(refused("why k%2D12345678", "", ""));
        assert!(refused("is hunter2 safe", "", ""));
        assert!(refused(
            "def+total(items):+return+sum(item.price+*+item.count+for+item",
            line,
            ""
        ));
        assert!(refused(&line.replace(' ', "/"), line, ""));
        assert!(!refused(line, line, &format!("search for {line}")));
        assert!(!refused("python sum of prices in a list", line, ""));
        let body =
            "if code == \"TEN\":\n        return total - total * 10 // 100\n    return total";
        assert!(refused(body, &format!("def discount():\n    {body}\n"), ""));
        assert!(refused(
            "if code == HALF: return total // 2 then return total",
            "    if code == \"HALF\":\n        return total // 2\n    then return total\n",
            ""
        ));
        assert!(refused("is k 1234 5678 valid", "", ""));
        let short = "return sum(i[\"price\"] * i[\"qty\"] for i in items)";
        assert!(refused(
            short,
            &format!("def subtotal(items):\n    {short}\n"),
            ""
        ));
        assert!(!refused(
            "sqlalchemy IntegrityError meaning",
            "sqlalchemy.exc.IntegrityError",
            ""
        ));
        assert!(refused(&"a b".repeat(200), "", ""));
    }

    #[test]
    fn ordinary_searches_that_look_a_little_like_keys_still_go_out() {
        for query in [
            "sk-spinner-three-bounce-child css",
            "task-runner-configuration-options reference",
            "ghp_ personal access token format",
            "what does the AKIA prefix mean in AWS",
            "gh_pages deploy action",
            "risk-assessment-framework disk-usage-analyzer",
            "whsec_ webhook secret rotation",
            "ASIA pacific regions list",
            "sk-proj key format openai",
            "github_pat_ scopes",
        ] {
            assert!(!refused(query, "", ""), "{query}");
        }
    }
}
