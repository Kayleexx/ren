use crate::{
    model::ToolCall,
    storage::{Claim, Kept, Read, needle, unlabelled},
    tool::{self, Sandbox},
};
use protocol::{Holding, KeptItem, KeptView, Timestamp};
use std::collections::BTreeMap;

const LIMIT: usize = 32 * 1024;

fn run(sandbox: &Sandbox, name: &str, arguments: serde_json::Value, limit: usize) -> String {
    let call = ToolCall {
        id: String::new(),
        name: name.to_owned(),
        arguments,
        origin: None,
        extra: None,
    };
    tool::execute(sandbox, &call, limit).unwrap_or_else(|error| format!("error: {error}"))
}

fn source(read: &Read) -> String {
    let arguments: serde_json::Value = serde_json::from_str(&read.arguments).unwrap_or_default();
    let text = |key| arguments.get(key).and_then(|value| value.as_str());
    match (text("path").or(text("url")), text("query")) {
        (Some(place), _) if place != "." => place.to_owned(),
        (_, Some(query)) => format!("the search for “{query}”"),
        (place, None) => place.unwrap_or(".").to_owned(),
    }
}

fn now(sandbox: &Sandbox, read: &Read, limit: usize) -> String {
    let arguments = serde_json::from_str(&read.arguments).unwrap_or_default();
    run(sandbox, &read.tool, arguments, limit)
}

pub(crate) fn reachable(sandbox: &Sandbox, arguments: &str) -> bool {
    let arguments: serde_json::Value = serde_json::from_str(arguments).unwrap_or_default();
    arguments
        .get("path")
        .and_then(|p| p.as_str())
        .is_none_or(|path| sandbox.reaches(path))
}

pub(crate) fn readable(sandbox: &Sandbox, kept: &Kept) -> bool {
    kept.reads
        .iter()
        .all(|read| reachable(sandbox, &read.arguments))
}

pub(crate) fn pages(kept: &Kept) -> impl Iterator<Item = &Read> {
    kept.reads.iter().filter(|read| read.tool == "web_fetch")
}

pub(crate) fn still_says(sandbox: &Sandbox, arguments: &str, quote: &str) -> bool {
    let arguments = serde_json::from_str(arguments).unwrap_or_default();
    let now = run(sandbox, tool::Tool::ReadFile.name(), arguments, LIMIT);
    needle(&now).contains(&needle(quote))
}

fn judge(sandbox: &Sandbox, claim: &Claim, reads: &[(&Read, String)]) -> KeptItem {
    let cited: Vec<&(&Read, String)> = reads
        .iter()
        .filter(|(read, _)| {
            claim.cited.contains(&read.call)
                || read
                    .under
                    .as_ref()
                    .is_some_and(|under| claim.cited.contains(under))
        })
        .collect();
    let mut changed: Vec<String> = cited
        .iter()
        .filter(|(read, now)| read.before != *now)
        .map(|(read, _)| source(read))
        .collect();
    changed.dedup();
    let holding = if let Some((path, contains)) = &claim.check {
        let shown = run(
            sandbox,
            "search_files",
            serde_json::json!({ "path": path, "query": contains }),
            LIMIT,
        );
        if !tool::matched(&shown, contains) {
            changed.push(path.clone());
            Holding::Broken
        } else {
            Holding::Holds
        }
    } else if cited.is_empty() {
        Holding::Unproven
    } else if changed.is_empty() {
        Holding::Holds
    } else {
        let was: Vec<String> = cited.iter().map(|(read, _)| needle(&read.before)).collect();
        let noted = claim.noted.iter().filter(|quote| {
            let quote = needle(quote);
            was.iter().any(|result| result.contains(&quote))
        });
        let quotes: Vec<[String; 2]> = claim
            .quotes
            .iter()
            .chain(noted)
            .map(|quote| [needle(quote), needle(unlabelled(quote).unwrap_or(quote))])
            .filter(|[whole, _]| !whole.is_empty())
            .collect();
        let results: Vec<String> = cited.iter().map(|(_, now)| needle(now)).collect();
        if quotes.is_empty() {
            Holding::Changed
        } else if quotes.iter().all(|quote| {
            let shown = |form: &String| results.iter().any(|result| result.contains(form));
            quote.iter().any(shown)
        }) {
            Holding::Holds
        } else {
            Holding::Broken
        }
    };
    KeptItem {
        id: claim.id.clone(),
        text: claim.text.clone(),
        holding,
        changed,
        quote: claim
            .quotes
            .iter()
            .chain(&claim.noted)
            .next()
            .map(|quote| unlabelled(quote).unwrap_or(quote).to_owned()),
    }
}

pub(crate) type Seen = BTreeMap<(usize, String, String), String>;

pub(crate) fn check(sandbox: &Sandbox, kept: Kept, seen: &mut Seen, at: Timestamp) -> KeptView {
    let reads: Vec<(&Read, String)> = kept
        .reads
        .iter()
        .map(|read| {
            let result = seen
                .entry((kept.limit, read.tool.clone(), read.arguments.clone()))
                .or_insert_with(|| now(sandbox, read, kept.limit));
            (read, result.clone())
        })
        .collect();
    let items: Vec<KeptItem> = if kept.claims.is_empty() {
        let mut changed: Vec<String> = reads
            .iter()
            .filter(|(read, now)| read.before != *now)
            .map(|(read, _)| source(read))
            .collect();
        changed.dedup();
        let holding = match (reads.is_empty(), changed.is_empty()) {
            (true, _) => Holding::Unproven,
            (false, true) => Holding::Holds,
            (false, false) => Holding::Changed,
        };
        vec![KeptItem {
            id: "answer".to_owned(),
            text: kept.input.clone(),
            holding,
            changed,
            quote: None,
        }]
    } else {
        kept.claims
            .iter()
            .map(|claim| judge(sandbox, claim, &reads))
            .collect()
    };
    KeptView {
        run: kept.run,
        agent: kept.agent,
        input: kept.input,
        holding: items
            .iter()
            .map(|item| item.holding)
            .max()
            .unwrap_or(Holding::Unproven),
        items,
        unwatched: false,
        auto: false,
        blocked: None,
        checked_at: at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_changed_page_is_named_by_its_address() {
        let read = Read {
            call: "c1".to_owned(),
            under: None,
            tool: "web_fetch".to_owned(),
            arguments: r#"{"url":"http://example.org/release"}"#.to_owned(),
            before: String::new(),
        };
        assert_eq!(source(&read), "http://example.org/release");

        let search = |arguments: &str| {
            source(&Read {
                arguments: arguments.to_owned(),
                ..read.clone()
            })
        };
        assert_eq!(search(r#"{"query":"timeout"}"#), "the search for “timeout”");
        assert_eq!(search(r#"{"query":"x","path":"."}"#), "the search for “x”");
        assert_eq!(search(r#"{"query":"x","path":"src"}"#), "src");
    }
}
