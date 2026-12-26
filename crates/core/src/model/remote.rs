//! What hosted providers say about their own models. Nothing is filled in when they do not say.

use super::{ModelError, anthropic, transport::exchange};
use crate::secret::Secret;
use protocol::{HostedProvider, ModelList, Price, RemoteModel, ServerKind};
use reqwest::Client;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    time::{Duration, UNIX_EPOCH},
};

/// Provider metadata only; no credential is ever written here.
const CACHE: &str = "models.json";
const TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) fn price_of(data_dir: &Path, endpoint: &str, model: &str) -> Price {
    cached(data_dir)
        .remove(endpoint)
        .and_then(|list| list.models.into_iter().find(|m| m.id == model))
        .map_or(Price::Unknown, |m| m.price)
}

fn cached(data_dir: &Path) -> BTreeMap<String, ModelList> {
    fs::read(data_dir.join(CACHE))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// The provider's models: from cache, unless there is none or `refresh` is set.
pub(crate) async fn list(
    client: &Client,
    provider: &HostedProvider,
    key: Option<&Secret>,
    data_dir: &Path,
    refresh: bool,
) -> Result<ModelList, ModelError> {
    let name = provider.endpoint.url().to_string();
    let plan = provider.server == ServerKind::Chatgpt;
    if !refresh
        && !plan
        && let Some(list) = cached(data_dir).remove(&name)
    {
        return Ok(list);
    }
    // OpenRouter lists models without a key, so only this call proves the key works.
    if provider.endpoint.url().host_str() == Some("openrouter.ai") {
        get(client, provider, key, "key").await?;
    }
    let path = listing(provider.server);
    let list = ModelList {
        models: parse(&get(client, provider, key, path).await?),
        fetched_at: UNIX_EPOCH.elapsed().map_or(0, |t| t.as_millis() as u64),
        sign_in: None,
    };
    if plan {
        return Ok(list);
    }
    let mut all = cached(data_dir);
    all.insert(name, list.clone());
    match serde_json::to_vec(&all) {
        Ok(bytes) => {
            if let Err(error) = fs::write(data_dir.join(CACHE), bytes) {
                tracing::warn!(%error, "could not cache the model list");
            }
        }
        Err(error) => tracing::warn!(%error, "could not cache the model list"),
    }
    Ok(list)
}

pub(crate) async fn serves(
    client: &Client,
    provider: &HostedProvider,
    key: Option<&Secret>,
    name: &str,
) -> Result<bool, ModelError> {
    let models = parse(&get(client, provider, key, listing(provider.server)).await?);
    let tagged = format!("{name}:latest");
    Ok(models.is_empty() || models.iter().any(|m| m.id == name || m.id == tagged))
}

const NOT_CHAT: [&str; 9] = [
    "video",
    "image",
    "transcription",
    "speech",
    "evaluation",
    "embedding",
    "realtime",
    "reranking",
    "extraction",
];

fn listing(server: ServerKind) -> &'static str {
    if server == ServerKind::Anthropic {
        "models?limit=1000"
    } else {
        "models"
    }
}

async fn get(
    client: &Client,
    provider: &HostedProvider,
    key: Option<&Secret>,
    path: &str,
) -> Result<Value, ModelError> {
    let call = client.get(provider.endpoint.join(path)).timeout(TIMEOUT);
    let call = match (provider.server, key) {
        (ServerKind::Anthropic, key) => anthropic::authorize(call, key),
        (_, Some(key)) => call.bearer_auth(key.expose()),
        (_, None) => call,
    };
    let body = exchange(call, &provider.endpoint, key, |_| Ok(())).await?;
    serde_json::from_slice(&body)
        .map_err(|_| ModelError::Terminal("the server sent an unreadable model list".to_owned()))
}

/// Reads the fields the various providers publish, under whichever names they use.
fn parse(body: &Value) -> Vec<RemoteModel> {
    if let Some(offered) = body["models"].as_array() {
        return offered
            .iter()
            .filter(|entry| entry["visibility"] == "list")
            .filter_map(|entry| {
                Some(RemoteModel {
                    id: entry["slug"].as_str()?.to_owned(),
                    name: entry["display_name"].as_str().map(str::to_owned),
                    context_tokens: None,
                    max_output_tokens: None,
                    tools: None,
                    price: Price::Plan,
                })
            })
            .collect();
    }
    let number = |entry: &Value, names: &[&str]| {
        names
            .iter()
            .find_map(|name| entry.pointer(name)?.as_u64())
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0)
    };
    let mut models: Vec<RemoteModel> = body["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| entry["capabilities"]["completion_chat"] != Value::Bool(false))
        .filter(|entry| {
            entry["type"]
                .as_str()
                .is_none_or(|kind| !NOT_CHAT.contains(&kind))
        })
        .filter(|entry| {
            let outputs = entry["architecture"]["output_modalities"].as_array();
            outputs.is_none_or(|kinds| kinds.iter().any(|kind| kind == "text"))
        })
        .filter_map(|entry| {
            let id = entry["id"].as_str()?;
            let parameters = entry["supported_parameters"].as_array();
            Some(RemoteModel {
                id: id.strip_prefix("models/").unwrap_or(id).to_owned(),
                name: None,
                context_tokens: number(
                    entry,
                    &[
                        "/context_length",
                        "/context_window",
                        "/max_context_length",
                        "/max_input_tokens",
                    ],
                ),
                max_output_tokens: number(
                    entry,
                    &[
                        "/top_provider/max_completion_tokens",
                        "/max_completion_tokens",
                        "/max_tokens",
                    ],
                ),
                tools: parameters
                    .map(|all| all.iter().any(|p| p == "tools"))
                    .or_else(|| entry["capabilities"]["function_calling"].as_bool())
                    .or_else(|| {
                        let tags = entry["tags"].as_array()?;
                        tags.iter().any(|tag| tag == "tool-use").then_some(true)
                    }),
                price: price(&entry["pricing"]),
            })
        })
        .collect();
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models.dedup_by(|a, b| a.id == b.id);
    models
}

/// Prices are dollars per token as text; negative means it varies by request.
fn price(pricing: &Value) -> Price {
    let gateway = pricing["prompt"].is_null() && pricing["input"].is_string();
    let (prompt, completion) = if gateway {
        ("input", "output")
    } else {
        ("prompt", "completion")
    };
    let read = |field: &str| {
        pricing[field]
            .as_str()
            .and_then(|text| text.parse::<f64>().ok())
            .filter(|value| *value >= 0.0)
    };
    let extra = |field: &str| pricing[field].is_null() || read(field).is_some();
    let fees = ["request", "image", "web_search"]
        .iter()
        .any(|field| read(field).unwrap_or(0.0) > 0.0)
        && !gateway;
    if !extra("input_cache_write") || !extra("internal_reasoning") || fees {
        return Price::Unknown;
    }
    match (read(prompt), read(completion)) {
        (Some(input), Some(output)) if input == 0.0 && output == 0.0 => {
            let charged = [
                "input_cache_write",
                "input_cache_read",
                "internal_reasoning",
            ]
            .iter()
            .any(|field| read(field).unwrap_or(0.0) > 0.0);
            if charged { Price::Unknown } else { Price::Free }
        }
        (Some(input), Some(output)) => Price::Paid {
            input: (input.max(read("input_cache_write").unwrap_or(0.0)) * 1e12).round() as u64,
            output: (output.max(read("internal_reasoning").unwrap_or(0.0)) * 1e12).round() as u64,
        },
        _ => Price::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_gateway_list_keeps_chat_models_with_their_prices_and_abilities() {
        let models = parse(&json!({ "data": [
            { "id": "a/film", "type": "video", "context_window": 0,
              "modalities": { "output": ["video"] } },
            { "id": "a/vectors", "type": "embedding", "modalities": { "output": ["text"] } },
            { "id": "b/chat", "type": "language", "context_window": 131_072,
              "modalities": { "output": ["text"] }, "tags": ["tool-use"],
              "supported_parameters": ["tools"],
              "pricing": { "input": "0.0000001", "output": "0.0000005",
                           "input_cache_write": "0.0000002", "web_search": "35" } },
            { "id": "c/tagged", "type": "language", "tags": ["tool-use"], "pricing": {} },
        ]}));
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["b/chat", "c/tagged"]);
        assert_eq!(models[0].tools, Some(true));
        assert_eq!(models[1].tools, Some(true));
        assert_eq!(
            models[0].price,
            Price::Paid {
                input: 200_000,
                output: 500_000
            }
        );
        assert_eq!(models[1].price, Price::Unknown);
    }

    #[test]
    fn only_published_facts_are_reported() {
        let models = parse(&json!({ "data": [
            { "id": "a/free", "context_length": 1000, "supported_parameters": ["tools"],
              "pricing": { "prompt": "0", "completion": "0" },
              "top_provider": { "max_completion_tokens": 100 } },
            { "id": "b/paid", "pricing": { "prompt": "0.000002", "completion": "0.00001" } },
            { "id": "c/router", "pricing": { "prompt": "-1", "completion": "-1" } },
            { "id": "d/embed", "capabilities": { "completion_chat": false } },
            { "id": "e/music", "architecture": { "output_modalities": ["audio"] } },
            { "id": "models/gemini-x" },
            { "id": "f", "max_context_length": 8, "capabilities": { "function_calling": false } },
        ]}));
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["a/free", "b/paid", "c/router", "f", "gemini-x"]);
        assert_eq!(models[0].price, Price::Free);
        assert_eq!(
            (models[0].tools, models[0].max_output_tokens),
            (Some(true), Some(100))
        );
        assert_eq!(
            models[1].price,
            Price::Paid {
                input: 2_000_000,
                output: 10_000_000
            }
        );
        assert_eq!(models[2].price, Price::Unknown);
        let bound = |pricing: Value| price(&pricing);
        assert_eq!(
            bound(json!({ "prompt": "0.000001", "completion": "0.000002",
                          "input_cache_write": "0.0000015", "internal_reasoning": "0.000003" })),
            Price::Paid {
                input: 1_500_000,
                output: 3_000_000
            }
        );
        assert_eq!(
            bound(json!({ "prompt": "0.000001", "completion": "0.000002", "request": "0.01" })),
            Price::Unknown
        );
        assert_eq!(
            bound(json!({ "prompt": "0", "completion": "0", "input_cache_read": "0.000001" })),
            Price::Unknown
        );
        assert_eq!(models[3].tools, Some(false));
        assert_eq!((models[4].tools, models[4].context_tokens), (None, None));
    }
}
