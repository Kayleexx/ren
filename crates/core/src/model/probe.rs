use super::{Message, ModelError, ModelProvider, ModelRequest, Role};
use crate::tool::Tool;

const FILE: &str = "[settings]\nretries = 3\ncolour = \"teal\"\n";
const ASK: &str = "The file app.ini contains exactly:\n\n[settings]\nretries = 3\ncolour = \
                   \"teal\"\n\nChange retries to 5 by calling edit_file. Change nothing else.";

fn made(name: &str, arguments: &serde_json::Value) -> bool {
    let text = |key: &str| {
        arguments
            .get(key)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
    };
    let (old, new) = (text("old"), text("new"));
    name == Tool::EditFile.name()
        && text("path") == "app.ini"
        && !old.is_empty()
        && FILE.matches(old).count() == 1
        && FILE.replace(old, new) == FILE.replace("retries = 3", "retries = 5")
}

pub(super) async fn edits(model: &impl ModelProvider) -> Result<bool, ModelError> {
    let request = ModelRequest {
        messages: vec![Message::new(Role::User, ASK)],
        tools: vec![Tool::EditFile.spec()],
        max_output_tokens: 2048,
        terse_json: false,
        answer_directly: false,
    };
    let response = model.generate(&request, &|_| {}).await?;
    Ok(response
        .tool_calls
        .iter()
        .any(|call| made(&call.name, &call.arguments)))
}

pub(super) fn better<'a>(current: &str, others: &[&'a str]) -> Option<&'a str> {
    let size = |name: &str| {
        let name = name.to_ascii_lowercase();
        name.split(|c: char| !(c.is_ascii_digit() || c == '.' || c == 'b'))
            .filter_map(|part| part.strip_suffix('b')?.parse::<f32>().ok())
            .fold(0.0, f32::max)
    };
    let now = size(current);
    others
        .iter()
        .copied()
        .filter(|name| !name.contains("embed") && size(name) > now)
        .max_by(|a, b| size(a).total_cmp(&size(b)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_an_edit_that_changes_the_one_line_counts() {
        let call = |old: &str, new: &str| json!({ "path": "app.ini", "old": old, "new": new });
        assert!(made("edit_file", &call("retries = 3", "retries = 5")));
        assert!(made("edit_file", &call("retries = 3\n", "retries = 5\n")));
        assert!(!made("edit_file", &call("retries=3", "retries=5")));
        assert!(!made(
            "edit_file",
            &call("retries = 3\ncolour", "retries = 5\ncolor")
        ));
        assert!(!made("create_file", &call("retries = 3", "retries = 5")));
    }

    #[test]
    fn the_suggestion_is_a_bigger_model_already_there() {
        let there = [
            "qwen3.5:4b",
            "gemma:12b",
            "nomic-embed-text:137b",
            "qwen3.5-9b",
        ];
        assert_eq!(better("qwen3.5:4b", &there), Some("gemma:12b"));
        assert_eq!(better("gemma:12b", &there), None);
    }
}
