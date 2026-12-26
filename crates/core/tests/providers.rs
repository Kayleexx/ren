use protocol::{Endpoint, ServerKind};
use runtime::{
    model::{
        AnthropicModel, FinishReason, Message, ModelError, ModelProvider, ModelRequest,
        ModelResponse, OpenAiModel, Role, ToolCall, ToolSpec,
    },
    secret::Secret,
};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener},
    sync::{Arc, Mutex},
    time::Duration,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const KEY: &str = "conformance-key-4f9a";
const PROVIDERS: [(&str, &str, &str, ServerKind); 10] = [
    ("Ollama", "127.0.0.1", "/v1", ServerKind::Ollama),
    ("LM Studio", "127.0.0.1", "/v1", ServerKind::LmStudio),
    (
        "Anthropic",
        "api.anthropic.com",
        "/v1",
        ServerKind::Anthropic,
    ),
    ("OpenAI", "api.openai.com", "/v1", ServerKind::Generic),
    (
        "Gemini",
        "generativelanguage.googleapis.com",
        "/v1beta/openai",
        ServerKind::Generic,
    ),
    ("DeepSeek", "api.deepseek.com", "", ServerKind::Generic),
    (
        "OpenRouter",
        "openrouter.ai",
        "/api/v1",
        ServerKind::Generic,
    ),
    ("Groq", "api.groq.com", "/openai/v1", ServerKind::Generic),
    ("Mistral", "api.mistral.ai", "/v1", ServerKind::Generic),
    ("Custom", "models.example", "/v1", ServerKind::Generic),
];

struct Reply {
    status: u16,
    header: &'static str,
    body: String,
}

struct Seen {
    path: String,
    headers: String,
    body: Value,
}

struct Fake {
    name: &'static str,
    server: ServerKind,
    client: reqwest::Client,
    endpoint: Endpoint,
    seen: Arc<Mutex<Vec<Seen>>>,
    replies: Arc<Mutex<Vec<Reply>>>,
}

impl Fake {
    fn new(
        &(name, host, path, server): &(&'static str, &'static str, &'static str, ServerKind),
    ) -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address: SocketAddr = listener.local_addr()?;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let replies = Arc::new(Mutex::new(Vec::<Reply>::new()));
        let (record, queued) = (seen.clone(), replies.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = serve(stream, &record, &queued);
            }
        });
        Ok(Self {
            name,
            server,
            client: reqwest::Client::builder()
                .no_proxy()
                .resolve(host, address)
                .read_timeout(Duration::from_secs(10))
                .build()?,
            endpoint: Endpoint::try_from(format!("http://{host}:{}{path}", address.port()))?,
            seen,
            replies,
        })
    }

    async fn generate(
        &self,
        request: &ModelRequest,
    ) -> (Result<ModelResponse, ModelError>, String) {
        let shown = Mutex::new(String::new());
        let draft = |text: &str| {
            if let Ok(mut all) = shown.lock() {
                all.push_str(text);
            }
        };
        let (client, endpoint) = (self.client.clone(), self.endpoint.clone());
        let name = "model-x".to_owned();
        let local = matches!(self.server, ServerKind::Ollama | ServerKind::LmStudio);
        let key = (!local).then(|| Secret::new(KEY.to_owned()));
        let answer = if self.anthropic() {
            let model = AnthropicModel {
                client,
                endpoint,
                name,
                key,
            };
            model.generate(request, &draft).await
        } else {
            let model = OpenAiModel {
                client,
                endpoint,
                name,
                key,
                streaming: true,
                server: self.server,
                keep_alive_secs: None,
            };
            model.generate(request, &draft).await
        };
        let shown = shown.lock().map(|all| all.clone()).unwrap_or_default();
        (answer, shown)
    }

    async fn ask(
        &self,
        reply: Reply,
        request: &ModelRequest,
    ) -> TestResult<(Result<ModelResponse, ModelError>, String, Seen)> {
        self.replies.lock().map_err(|_| "poisoned")?.push(reply);
        let (answer, shown) = self.generate(request).await;
        let seen = self.seen.lock().map_err(|_| "poisoned")?.pop();
        let seen = seen.ok_or_else(|| format!("{}: nothing arrived: {answer:?}", self.name))?;
        Ok((answer, shown, seen))
    }

    fn anthropic(&self) -> bool {
        self.server == ServerKind::Anthropic
    }
}

fn serve(
    mut stream: std::net::TcpStream,
    seen: &Mutex<Vec<Seen>>,
    replies: &Mutex<Vec<Reply>>,
) -> TestResult {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let path = line
        .split_whitespace()
        .nth(1)
        .unwrap_or_default()
        .to_owned();
    let (mut headers, mut length) = (String::new(), 0);
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" {
            break;
        }
        let lower = line.to_ascii_lowercase();
        if let Some(value) = lower.strip_prefix("content-length:") {
            length = value.trim().parse()?;
        }
        headers.push_str(&lower);
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let body = serde_json::from_slice(&body)?;
    seen.lock().map_err(|_| "poisoned")?.push(Seen {
        path,
        headers,
        body,
    });
    let reply = replies.lock().map_err(|_| "poisoned")?.pop();
    let reply = reply.ok_or("no reply queued")?;
    write!(
        stream,
        "HTTP/1.1 {} X\r\n{}Content-Length: {}\r\nConnection: close\r\n\r\n{}",
        reply.status,
        reply.header,
        reply.body.len(),
        reply.body
    )?;
    Ok(())
}

fn events(events: &[Value], done: bool) -> Reply {
    let mut body: String = events
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect();
    if done {
        body.push_str("data: [DONE]\n\n");
    }
    Reply {
        status: 200,
        header: "Content-Type: text/event-stream\r\n",
        body,
    }
}

fn refusal(status: u16, header: &'static str, message: &str) -> Reply {
    Reply {
        status,
        header,
        body: json!({ "error": { "message": message } }).to_string(),
    }
}

fn answered(anthropic: bool) -> Reply {
    if anthropic {
        return events(
            &[
                json!({ "type": "message_start", "message": { "model": "model-x",
                        "usage": { "input_tokens": 11 } } }),
                json!({ "type": "content_block_start", "index": 0,
                        "content_block": { "type": "text" } }),
                json!({ "type": "content_block_delta", "index": 0,
                        "delta": { "type": "text_delta", "text": "héllo " } }),
                json!({ "type": "content_block_delta", "index": 0,
                        "delta": { "type": "text_delta", "text": "world" } }),
                json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" },
                        "usage": { "output_tokens": 3 } }),
                json!({ "type": "message_stop" }),
            ],
            false,
        );
    }
    events(
        &[
            json!({ "choices": [{ "delta": { "content": "héllo " } }] }),
            json!({ "choices": [{ "delta": { "content": "world" } }] }),
            json!({ "choices": [{ "delta": {}, "finish_reason": "stop" }] }),
            json!({ "choices": [], "usage": { "prompt_tokens": 11, "completion_tokens": 3 } }),
        ],
        true,
    )
}

fn called(anthropic: bool) -> Reply {
    if anthropic {
        return events(
            &[
                json!({ "type": "message_start", "message": { "usage": { "input_tokens": 5 } } }),
                json!({ "type": "content_block_start", "index": 0, "content_block":
                        { "type": "tool_use", "id": "call00001", "name": "read_file" } }),
                json!({ "type": "content_block_delta", "index": 0,
                        "delta": { "type": "input_json_delta", "partial_json": "{\"path\":" } }),
                json!({ "type": "content_block_delta", "index": 0,
                        "delta": { "type": "input_json_delta", "partial_json": "\"a.txt\"}" } }),
                json!({ "type": "message_delta", "delta": { "stop_reason": "tool_use" },
                        "usage": { "output_tokens": 2 } }),
                json!({ "type": "message_stop" }),
            ],
            false,
        );
    }
    events(
        &[
            json!({ "choices": [{ "delta": { "tool_calls": [{ "index": 0, "id": "call00001",
                    "extra_content": { "google": { "thought_signature": "sig" } },
                    "function": { "name": "read_file", "arguments": "{\"path\":" } }] } }] }),
            json!({ "choices": [{ "delta": { "tool_calls": [{ "index": 0,
                    "function": { "arguments": "\"a.txt\"}" } }] } }] }),
            json!({ "choices": [{ "delta": {}, "finish_reason": "tool_calls" }] }),
        ],
        true,
    )
}

fn question(history: Vec<Message>) -> ModelRequest {
    let mut messages = vec![
        Message::new(Role::System, "be brief"),
        Message::new(Role::User, "hi"),
    ];
    messages.extend(history);
    ModelRequest {
        messages,
        tools: vec![ToolSpec {
            name: "read_file",
            description: "read",
            parameters: json!({ "type": "object", "properties": { "path": { "type": "string" } } }),
        }],
        max_output_tokens: 64,
        terse_json: false,
        answer_directly: false,
    }
}

#[tokio::test]
async fn every_provider_streams_an_answer_with_its_usage() -> TestResult {
    for provider in &PROVIDERS {
        let fake = Fake::new(provider)?;
        let name = fake.name;
        let (answer, shown, seen) = fake
            .ask(answered(fake.anthropic()), &question(Vec::new()))
            .await?;
        let answer = answer.map_err(|error| format!("{name}: {error}"))?;
        assert_eq!(answer.content, "héllo world", "{name}");
        assert_eq!(shown, "héllo world", "{name}");
        assert_eq!(answer.finish_reason, FinishReason::Stop, "{name}");
        assert_eq!(
            (answer.usage.input_tokens, answer.usage.output_tokens),
            (11, 3),
            "{name}"
        );

        let route = if fake.anthropic() {
            "messages"
        } else {
            "chat/completions"
        };
        assert_eq!(seen.path, format!("{}/{route}", provider.2), "{name}");
        assert_eq!(seen.body["model"], "model-x", "{name}");
        assert_eq!(seen.body["stream"], true, "{name}");
        match fake.server {
            ServerKind::Anthropic => {
                assert!(
                    seen.headers.contains(&format!("x-api-key: {KEY}")),
                    "{name}"
                );
                assert!(seen.headers.contains("anthropic-version: "), "{name}");
                assert!(!seen.headers.contains("authorization:"), "{name}");
            }
            ServerKind::Ollama | ServerKind::LmStudio => {
                assert!(!seen.headers.contains("authorization:"), "{name}");
            }
            ServerKind::Generic | ServerKind::Chatgpt | ServerKind::ClaudeCode => assert!(
                seen.headers
                    .contains(&format!("authorization: bearer {KEY}")),
                "{name}: {}",
                seen.headers
            ),
        }
        let limit = if name == "OpenAI" {
            "max_completion_tokens"
        } else {
            "max_tokens"
        };
        assert_eq!(seen.body[limit], 64, "{name}");
        if !fake.anthropic() {
            let asks_usage = seen.body["stream_options"]["include_usage"] == true;
            assert_eq!(asks_usage, name != "Mistral", "{name}");
        }
        assert_eq!(
            seen.body["thinking"]["type"] == "disabled",
            name == "DeepSeek",
            "{name}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn every_provider_completes_a_tool_round_trip() -> TestResult {
    for provider in &PROVIDERS {
        let fake = Fake::new(provider)?;
        let name = fake.name;
        let (answer, _, seen) = fake
            .ask(called(fake.anthropic()), &question(Vec::new()))
            .await?;
        let answer = answer.map_err(|error| format!("{name}: {error}"))?;
        assert_eq!(answer.finish_reason, FinishReason::ToolCalls, "{name}");
        let [call] = answer.tool_calls.as_slice() else {
            return Err(format!("{name}: {:?}", answer.tool_calls).into());
        };
        assert_eq!(
            (call.id.as_str(), call.name.as_str()),
            ("call00001", "read_file"),
            "{name}"
        );
        assert_eq!(call.arguments, json!({ "path": "a.txt" }), "{name}");
        let offered = &seen.body["tools"][0];
        let offered_name = if fake.anthropic() {
            &offered["name"]
        } else {
            &offered["function"]["name"]
        };
        assert_eq!(offered_name, "read_file", "{name}");

        let mut asked = Message::new(Role::Assistant, "");
        asked.tool_calls = vec![ToolCall::clone(call)];
        let mut told = Message::new(Role::Tool, "file text");
        told.tool_call_id = Some(call.id.clone());
        let (answer, _, seen) = fake
            .ask(answered(fake.anthropic()), &question(vec![asked, told]))
            .await?;
        answer.map_err(|error| format!("{name}: {error}"))?;
        let sent = seen.body["messages"].as_array().ok_or("no messages")?;
        let text = seen.body.to_string();
        assert!(text.contains("file text"), "{name}");
        if fake.anthropic() {
            let [.., asked, told] = sent.as_slice() else {
                return Err(format!("{name}: {text}").into());
            };
            assert_eq!(asked["content"][0]["type"], "tool_use", "{name}");
            assert_eq!(told["content"][0]["tool_use_id"], "call00001", "{name}");
        } else {
            let [.., asked, told] = sent.as_slice() else {
                return Err(format!("{name}: {text}").into());
            };
            assert_eq!(asked["tool_calls"][0]["id"], "call00001", "{name}");
            assert_eq!(told["role"], "tool", "{name}");
            assert_eq!(told["tool_call_id"], "call00001", "{name}");
            assert_eq!(
                asked["tool_calls"][0]["extra_content"]["google"]["thought_signature"], "sig",
                "{name}"
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn every_provider_sorts_failures_and_never_repeats_the_key() -> TestResult {
    for provider in &PROVIDERS {
        let fake = Fake::new(provider)?;
        let name = fake.name;
        let request = question(Vec::new());
        let failed = async |reply: Reply| -> TestResult<ModelError> {
            let (answer, _, _) = fake.ask(reply, &request).await?;
            let error = answer.err().ok_or_else(|| format!("{name}: accepted"))?;
            assert!(!error.to_string().contains(KEY), "{name}: {error}");
            Ok(error)
        };

        let echoed = match fake.server {
            ServerKind::Ollama | ServerKind::LmStudio => "bad key".to_owned(),
            ServerKind::Anthropic
            | ServerKind::Generic
            | ServerKind::Chatgpt
            | ServerKind::ClaudeCode => {
                format!("bad key {KEY}")
            }
        };
        let error = failed(refusal(401, "", &echoed)).await?;
        assert!(
            matches!(&error, ModelError::Terminal(_)),
            "{name}: {error:?}"
        );

        let error = failed(refusal(429, "Retry-After: 2\r\n", "slow down")).await?;
        assert!(
            matches!(
                &error,
                ModelError::Transient { retry_after, .. }
                    if *retry_after == Some(Duration::from_secs(2))
            ),
            "{name}: {error:?}"
        );

        let error = failed(refusal(500, "", "boom")).await?;
        assert!(error.retryable(), "{name}: {error:?}");

        let error = failed(refusal(402, "", "insufficient balance")).await?;
        assert!(!error.retryable(), "{name}: {error:?}");

        let error = failed(refusal(400, "", "maximum context length is 4096")).await?;
        assert!(
            matches!(error, ModelError::ContextOverflow(_)),
            "{name}: {error:?}"
        );

        let mut half = answered(fake.anthropic());
        half.body.truncate(half.body.len() / 3);
        let error = failed(half).await?;
        assert!(error.retryable(), "{name}: {error:?}");

        let garbage = Reply {
            status: 200,
            header: "Content-Type: text/event-stream\r\n",
            body: "data: {not json\n\n".to_owned(),
        };
        let error = failed(garbage).await?;
        assert!(error.retryable(), "{name}: {error:?}");
    }
    Ok(())
}
