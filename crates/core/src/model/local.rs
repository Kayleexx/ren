//! Discovery and verification of local inference servers. Nothing is installed here.

use super::{Message, ModelError, ModelProvider, ModelRequest, OpenAiModel, Role, remote};
use crate::secret::Secret;
use protocol::{
    Discovery, Endpoint, HostedProvider, LocalModel, LocalServer, ModelReport, ModelSettings,
    Price, ServerKind,
};
use reqwest::{Client, header};
use serde_json::{Value, json};
use std::time::Duration;

/// No model is given more than this, however much it reports.
const CONTEXT_CEILING: u32 = 128_000;
/// What a hosted model gets unless more is configured: every token of history is billed.
pub(super) const HOSTED_CONTEXT: u32 = 32_768;
const REASONING_OUTPUT: u32 = 16_000;

const DISCOVERY_TIMEOUT: Duration = Duration::from_millis(1500);
const LOAD_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_LISTED: usize = 40;
const DEFAULT_ENDPOINTS: [(ServerKind, &str); 2] = [
    (ServerKind::Ollama, "http://127.0.0.1:11434/v1"),
    (ServerKind::LmStudio, "http://127.0.0.1:1234/v1"),
];

/// The client shared by every request, so connections are reused.
pub fn client() -> Result<Client, reqwest::Error> {
    client_with(|name| std::env::var(name).ok())
}

fn client_with(env: impl Fn(&str) -> Option<String>) -> Result<Client, reqwest::Error> {
    let find = |names: &[&str]| {
        names
            .iter()
            .find_map(|name| env(name).filter(|v| !v.is_empty()))
    };
    let builder = Client::builder()
        .connect_timeout(Duration::from_secs(10))
        // Idle time between chunks; local models can be slow to produce the first one.
        .read_timeout(Duration::from_secs(600))
        // A redirect must not carry prompts or credentials to another host.
        .redirect(reqwest::redirect::Policy::none());
    // Loopback never goes through a proxy, or local inference would not be local.
    let names = [
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ];
    match find(&names) {
        Some(proxy) => {
            let excluded = find(&["NO_PROXY", "no_proxy"]).unwrap_or_default();
            let excluded = format!("localhost,127.0.0.0/8,::1,{excluded}");
            let proxy =
                reqwest::Proxy::all(proxy)?.no_proxy(reqwest::NoProxy::from_string(&excluded));
            builder.proxy(proxy).build()
        }
        None => builder.no_proxy().build(),
    }
}

/// The server's native API lives beside its `/v1` compatibility API.
fn native(endpoint: &Endpoint, path: &str) -> String {
    let base = endpoint.url().as_str().trim_end_matches('/');
    format!("{}/{path}", base.strip_suffix("/v1").unwrap_or(base))
}

async fn json_call(
    client: &Client,
    url: String,
    body: Option<Value>,
    key: Option<&Secret>,
    timeout: Duration,
) -> Result<Value, ModelError> {
    let mut request = match body {
        Some(body) => client
            .post(&url)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_string()),
        None => client.get(&url),
    }
    .timeout(timeout);
    if let Some(key) = key {
        request = request.bearer_auth(key.expose());
    }
    let unreachable = |_| ModelError::transient(format!("cannot reach {url}"));
    let response = request.send().await.map_err(unreachable)?;
    let status = response.status();
    let text = response.text().await.map_err(unreachable)?;
    if !status.is_success() {
        let text: String = text.chars().take(300).collect();
        let text = crate::secret::redact(&text, key.map(Secret::expose));
        return Err(super::transport::classify(status, &text, None));
    }
    serde_json::from_str(&text).map_err(|_| {
        ModelError::Terminal(format!("{url} did not return JSON; incompatible server"))
    })
}

/// Loads a model (or refreshes its retention) without generating.
pub(super) async fn ollama_load(
    client: &Client,
    endpoint: &Endpoint,
    model: &str,
    keep_alive_secs: Option<u32>,
) -> Result<(), ModelError> {
    let mut body = json!({ "model": model, "stream": false });
    if let Some(seconds) = keep_alive_secs {
        body["keep_alive"] = json!(seconds);
    }
    let url = native(endpoint, "api/generate");
    json_call(client, url, Some(body), None, LOAD_TIMEOUT)
        .await
        .map(|_| ())
}

/// Running servers and their models, plus what could be downloaded. Works offline.
pub(crate) async fn offers(client: &Client, data_dir: &std::path::Path) -> Discovery {
    let servers = discover(client).await;
    let ollama = servers.iter().find(|s| s.server == ServerKind::Ollama);
    let installed: Vec<String> = ollama
        .into_iter()
        .flat_map(|s| s.models.iter().map(|m| m.name.clone()))
        .collect();
    let version = match ollama {
        Some(_) => ollama_version(client).await,
        None => None,
    };
    let downloads = super::catalog::downloads(data_dir, &installed, version.as_deref());
    Discovery { servers, downloads }
}

/// Downloads a listed model through the local Ollama.
pub(crate) async fn pull(
    client: &Client,
    data_dir: &std::path::Path,
    model: &str,
    report: impl FnMut(protocol::PullProgress),
) -> Result<(), ModelError> {
    let version = ollama_version(client)
        .await
        .ok_or_else(|| ModelError::transient("Ollama is not running"))?;
    let base = ollama_base();
    super::catalog::pull(client, &base, model, Some(&version), data_dir, report).await
}

fn ollama_base() -> String {
    DEFAULT_ENDPOINTS[0].1.trim_end_matches("/v1").to_owned()
}

async fn ollama_version(client: &Client) -> Option<String> {
    let url = format!("{}/api/version", ollama_base());
    let reply = json_call(client, url, None, None, DISCOVERY_TIMEOUT).await;
    reply.ok()?["version"].as_str().map(str::to_owned)
}

/// Running servers on their default ports, each with the models it reports.
pub async fn discover(client: &Client) -> Vec<LocalServer> {
    let mut servers = Vec::new();
    for (server, address) in DEFAULT_ENDPOINTS {
        let Ok(endpoint) = Endpoint::try_from(address.to_owned()) else {
            continue;
        };
        let listed = match server {
            ServerKind::Ollama => ollama_models(client, &endpoint).await,
            // Anthropic is never probed for locally; the default list holds neither of these.
            ServerKind::LmStudio
            | ServerKind::Generic
            | ServerKind::Anthropic
            | ServerKind::Chatgpt
            | ServerKind::ClaudeCode => lm_studio_models(client, &endpoint).await,
        };
        // An unreachable port just means that server is not running.
        if let Ok(mut models) = listed {
            recommend(&mut models, crate::resource::sample().memory_total);
            servers.push(LocalServer {
                server,
                endpoint: address.to_owned(),
                models,
            });
        }
    }
    servers
}

async fn ollama_models(
    client: &Client,
    endpoint: &Endpoint,
) -> Result<Vec<LocalModel>, ModelError> {
    let get = |path| {
        json_call(
            client,
            native(endpoint, path),
            None,
            None,
            DISCOVERY_TIMEOUT,
        )
    };
    let tags = get("api/tags").await?;
    let running = get("api/ps").await.unwrap_or_default();
    let mut models = Vec::new();
    for entry in tags["models"]
        .as_array()
        .into_iter()
        .flatten()
        .take(MAX_LISTED)
    {
        let Some(name) = entry["name"].as_str() else {
            continue;
        };
        let show = json_call(
            client,
            native(endpoint, "api/show"),
            Some(json!({ "model": name })),
            None,
            DISCOVERY_TIMEOUT,
        )
        .await
        .ok();
        models.push(LocalModel {
            name: name.to_owned(),
            size_bytes: entry["size"].as_u64(),
            tools: show.as_ref().and_then(ollama_tools),
            loaded: running_entry(&running, name).is_some(),
            remote: entry["remote_host"].is_string() || entry["remote_model"].is_string(),
            recommended: false,
            note: None,
        });
    }
    Ok(models)
}

fn ollama_tools(show: &Value) -> Option<bool> {
    let capabilities = show["capabilities"].as_array()?;
    Some(capabilities.iter().any(|c| c.as_str() == Some("tools")))
}

fn running_entry<'a>(running: &'a Value, name: &str) -> Option<&'a Value> {
    running["models"]
        .as_array()?
        .iter()
        .find(|m| m["name"].as_str() == Some(name))
}

async fn lm_studio_models(
    client: &Client,
    endpoint: &Endpoint,
) -> Result<Vec<LocalModel>, ModelError> {
    let url = native(endpoint, "api/v0/models");
    let list = json_call(client, url, None, None, DISCOVERY_TIMEOUT).await?;
    Ok(list["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| entry["type"].as_str() != Some("embeddings"))
        .take(MAX_LISTED)
        .filter_map(|entry| {
            Some(LocalModel {
                name: entry["id"].as_str()?.to_owned(),
                size_bytes: None,
                tools: entry["capabilities"]
                    .as_array()
                    .map(|all| all.iter().any(|c| c.as_str() == Some("tool_use"))),
                loaded: entry["state"].as_str() == Some("loaded"),
                remote: false,
                recommended: false,
                note: None,
            })
        })
        .collect())
}

/// Marks the largest tool-capable local model that leaves room for the rest of the system.
fn recommend(models: &mut [LocalModel], memory: Option<u64>) {
    let Some(memory) = memory else { return };
    let comfortable = memory / 10 * 6;
    for model in models.iter_mut() {
        if model.remote {
            model.note = Some("runs in the cloud, not on this machine".to_owned());
        } else if model.size_bytes.is_some_and(|size| size > comfortable) {
            model.note = Some("may be too large for this machine's memory".to_owned());
        } else if model.tools == Some(false) {
            model.note = Some("cannot use tools, so it cannot read files".to_owned());
        }
    }
    if let Some(best) = models
        .iter_mut()
        .filter(|m| m.note.is_none() && m.tools == Some(true) && m.size_bytes.is_some())
        .max_by_key(|m| m.size_bytes)
    {
        best.recommended = true;
    }
}

/// Checks that the configured model exists and can serve, adjusting limits to what is real.
pub async fn verify(
    client: &Client,
    settings: &ModelSettings,
    key: Option<Secret>,
    data_dir: &std::path::Path,
) -> Result<ModelReport, ModelError> {
    if settings.app().is_some() {
        return super::app::verify(settings, data_dir).await;
    }
    let mut settings = settings.clone();
    let ModelSettings::OpenaiCompatible {
        name,
        endpoint,
        tools,
        context_tokens,
        max_output_tokens,
        server,
        keep_alive_secs,
        streaming,
        api_key_env,
        stored_key,
        ..
    } = &mut settings
    else {
        return Ok(ModelReport {
            settings,
            findings: vec!["scripted mock: not a live model".to_owned()],
        });
    };
    let mut findings = Vec::new();
    let wanted = name.as_str().to_owned();
    let plan = *server == ServerKind::Chatgpt;
    let local = !plan && endpoint.is_loopback();
    let mut effective = None;

    if *server == ServerKind::Ollama && local {
        let mut models = ollama_models(client, endpoint).await?;
        recommend(&mut models, crate::resource::sample().memory_total);
        let found = models
            .iter()
            .find(|m| m.name == wanted || m.name == format!("{wanted}:latest"))
            .ok_or_else(|| missing(&wanted, &models))?;
        if found.remote {
            return Err(ModelError::Terminal(format!(
                "`{wanted}` is an Ollama cloud model: prompts would leave this machine. \
                 Pick an installed local model, or configure it as a custom endpoint."
            )));
        }
        if found.tools == Some(false) {
            *tools = false;
            findings.push("no tool support: file tools are turned off".to_owned());
        }
        if let Some(note) = &found.note {
            findings.push(format!("warning: {note}"));
        }
        ollama_load(client, endpoint, &wanted, *keep_alive_secs).await?;
        let running = json_call(
            client,
            native(endpoint, "api/ps"),
            None,
            None,
            DISCOVERY_TIMEOUT,
        )
        .await?;
        if let Some(entry) = running_entry(&running, &found.name) {
            effective = entry["context_length"].as_u64();
            if let (Some(size), Some(vram)) = (entry["size"].as_u64(), entry["size_vram"].as_u64())
            {
                let percent = vram.saturating_mul(100) / size.max(1);
                findings.push(format!("loaded on this machine, {percent}% on the GPU"));
                if percent < 50 {
                    findings.push(
                        "warning: mostly on the CPU, so replies will be slow; \
                         a smaller model or a provider would be faster"
                            .to_owned(),
                    );
                }
            }
        }
    } else {
        let provider = HostedProvider {
            endpoint: endpoint.clone(),
            server: *server,
            api_key_env: api_key_env.clone(),
            stored_key: *stored_key,
        };
        let list = remote::list(client, &provider, key.as_ref(), data_dir, true).await?;
        let found = list.models.iter().find(|m| m.id == wanted);
        if found.is_none() && !list.models.is_empty() {
            let offered: Vec<&str> = list.models.iter().map(|m| m.id.as_str()).take(10).collect();
            return Err(ModelError::Terminal(format!(
                "the server does not offer `{wanted}`; it offers: {}",
                offered.join(", ")
            )));
        }
        if plan {
            *context_tokens = HOSTED_CONTEXT;
            findings.push("signed in, and your plan offers this model".to_owned());
            findings.push(
                "uses your ChatGPT plan and its limits, never an API key; see your usage at \
                 https://chatgpt.com/settings/usage"
                    .to_owned(),
            );
        } else {
            findings.push("server reachable and the model is listed".to_owned());
        }
        if let Some(model) = found {
            effective = model.context_tokens.map(|reported| {
                let wanted = if local {
                    CONTEXT_CEILING
                } else {
                    HOSTED_CONTEXT
                };
                u64::from(reported.min(wanted.max(*context_tokens)))
            });
            // Thinking counts against this limit on Anthropic's models.
            if *server == ServerKind::Anthropic {
                *max_output_tokens = REASONING_OUTPUT;
            }
            *max_output_tokens =
                (*max_output_tokens).min(model.max_output_tokens.unwrap_or(u32::MAX));
            match model.tools {
                Some(false) => {
                    *tools = false;
                    findings.push("no tool support: file tools are turned off".to_owned());
                }
                Some(true) => findings.push("tool calls: the provider says supported".to_owned()),
                None => findings.push("tool calls: the provider does not say".to_owned()),
            }
            if !local {
                findings.push(cost(model.price));
                findings.push(
                    if plan {
                        "unverified: Ren has not been tested with a real ChatGPT plan"
                    } else {
                        "unverified: Ren has not tested this provider with a key"
                    }
                    .to_owned(),
                );
            }
        }
    }

    if local && *server != ServerKind::Anthropic {
        let model = OpenAiModel {
            client: client.clone(),
            endpoint: endpoint.clone(),
            name: wanted.clone(),
            key,
            streaming: *streaming,
            server: *server,
            keep_alive_secs: None,
        };
        let request = ModelRequest {
            messages: vec![Message::new(Role::User, "Reply with: ok")],
            tools: Vec::new(),
            max_output_tokens: 16,
            terse_json: false,
            answer_directly: false,
        };
        // Any complete response proves generation works; reasoning models may stop at the limit.
        let response = model.generate(&request, &|_| {}).await?;
        findings.push(format!(
            "generated a reply as `{}`",
            response.model.as_deref().unwrap_or("(server did not say)")
        ));
        if *tools {
            if super::probe::edits(&model).await? {
                findings.push("passed a test file edit".to_owned());
            } else {
                let url = endpoint.join("models");
                let list = json_call(client, url, None, None, DISCOVERY_TIMEOUT).await;
                let list = list.unwrap_or_default();
                let others: Vec<&str> = list["data"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|entry| entry["id"].as_str())
                    .collect();
                let instead = super::probe::better(&wanted, &others)
                    .map_or(String::new(), |name| {
                        format!("; `{name}`, which you have, is bigger")
                    });
                findings.push(format!(
                    "warning: failed a simple file edit, so long jobs will likely fail{instead}"
                ));
            }
        }
        if *server == ServerKind::LmStudio {
            let url = native(endpoint, "api/v0/models");
            let list = json_call(client, url, None, None, DISCOVERY_TIMEOUT).await?;
            effective = list["data"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|entry| entry["id"].as_str() == Some(&wanted))
                .and_then(|entry| entry["loaded_context_length"].as_u64());
        }
    } else {
        findings.push(
            if plan {
                "generation and tool support not tested: it would use your plan"
            } else {
                "generation and tool support not tested: it could cost money"
            }
            .to_owned(),
        );
    }

    let effective = effective.map(|tokens| tokens.min(u64::from(CONTEXT_CEILING)));
    match effective.and_then(|tokens| u32::try_from(tokens).ok()) {
        Some(tokens) => {
            *context_tokens = tokens;
            *max_output_tokens = (*max_output_tokens).min(tokens / 4).max(1);
            findings.push(format!("context window used: {tokens} tokens"));
        }
        None => findings.push(format!(
            "context window not reported; assuming {context_tokens} tokens"
        )),
    }
    Ok(ModelReport { settings, findings })
}

/// What the provider's own price list says, or that it says nothing.
fn cost(price: Price) -> String {
    let dollars = |micro: u64| micro as f64 / 1e6;
    match price {
        Price::Free => "price: free according to the provider, within its limits".to_owned(),
        Price::Plan => "price: part of your ChatGPT plan".to_owned(),
        Price::Paid { input, output } => format!(
            "price: ${:.2} in, ${:.2} out per million tokens",
            dollars(input),
            dollars(output)
        ),
        Price::Unknown => "price: not published by this API; assume it is billed".to_owned(),
    }
}

fn missing(wanted: &str, models: &[LocalModel]) -> ModelError {
    let installed: Vec<&str> = models.iter().map(|m| m.name.as_str()).take(10).collect();
    ModelError::Terminal(format!(
        "`{wanted}` is not installed. Installed: {}. Pick one under settings, or download it there.",
        if installed.is_empty() {
            "none".to_owned()
        } else {
            installed.join(", ")
        }
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn loopback_requests_ignore_the_proxy() -> Result<(), Box<dyn std::error::Error>> {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}/", listener.local_addr()?);
        let server = std::thread::spawn(move || -> std::io::Result<()> {
            let (mut stream, _) = listener.accept()?;
            let _ = stream.read(&mut [0; 1024])?;
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
        });
        // Nothing listens on port 1, so going through the proxy would fail.
        let client =
            client_with(|name| name.ends_with("PROXY").then(|| "http://127.0.0.1:1".into()))?;
        let response = client.get(url).send().await?;
        assert!(response.status().is_success());
        server.join().map_err(|_| "server thread")??;
        Ok(())
    }

    fn model(name: &str, size: u64, tools: bool, remote: bool) -> LocalModel {
        LocalModel {
            name: name.into(),
            size_bytes: Some(size),
            tools: Some(tools),
            loaded: false,
            remote,
            recommended: false,
            note: None,
        }
    }

    #[test]
    fn recommends_the_largest_fitting_local_tool_model() {
        let mut models = vec![
            model("small", 2, true, false),
            model("mid", 5, true, false),
            model("huge", 9, true, false),
            model("no-tools", 5, false, false),
            model("cloud", 1, true, true),
        ];
        recommend(&mut models, Some(10));
        let chosen: Vec<&str> = models
            .iter()
            .filter(|m| m.recommended)
            .map(|m| m.name.as_str())
            .collect();
        assert_eq!(chosen, ["mid"]);
        assert!(models[2].note.is_some() && models[4].note.is_some());
    }

    #[test]
    fn native_api_sits_beside_v1() -> Result<(), &'static str> {
        let endpoint = Endpoint::try_from("http://127.0.0.1:11434/v1/".to_owned())?;
        assert_eq!(
            native(&endpoint, "api/tags"),
            "http://127.0.0.1:11434/api/tags"
        );
        Ok(())
    }
}
