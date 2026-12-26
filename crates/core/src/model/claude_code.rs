use super::{
    ModelError, ModelProvider, ModelRequest, ModelResponse, Role,
    anthropic::Stream,
    app::{App, Folder, SHORT, clipped, confirmed, fits, in_time, output},
};
use protocol::{AppSignIn, Price, RemoteModel, ServerKind, SignIn};
use serde_json::{Value, json};
use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    task::JoinSet,
    time,
};

const NAME: &str = "Claude Code";
const TESTED: &str = "2.1.";
const PREFIX: &str = "mcp__ren__";
const MODELS: [(&str, &str); 4] = [
    ("sonnet", "Claude Sonnet"),
    ("opus", "Claude Opus"),
    ("haiku", "Claude Haiku"),
    ("fable", "Claude Fable"),
];
const MAX_HEAD: u64 = 16 * 1024;
const MAX_CALL: usize = 1024 * 1024;
const ASK: &str = "The conversation so far, as JSON. The last entry is the newest. Reply as the \
                   assistant with your next turn only: answer in plain text, or call tools. Never \
                   write JSON entries yourself.\n\n";

#[derive(Debug)]
pub struct ClaudeCodeModel {
    pub(crate) program: PathBuf,
    pub(crate) data_dir: PathBuf,
    pub(crate) name: String,
    pub(crate) sign_in: Option<SignIn>,
}

impl ClaudeCodeModel {
    pub(crate) const PROGRAM: &str = "claude";
}

fn unusable() -> ModelError {
    ModelError::Interrupted("Claude Code sent something Ren cannot read".to_owned())
}

fn sign_in(status: &Value) -> Result<AppSignIn, ModelError> {
    if status["loggedIn"] != true {
        return Err(ModelError::Terminal(
            "Claude Code is not signed in. Run `claude auth login` in another terminal, sign in \
             there, then try again"
                .to_owned(),
        ));
    }
    let first_party = status["apiProvider"] == "firstParty";
    let plan = status["subscriptionType"].as_str();
    let (kind, label) = match status["authMethod"].as_str() {
        Some("claude.ai") if first_party && plan.is_some() => (
            SignIn::Plan,
            format!(
                "Claude Code is signed in as {}, on the {} plan",
                status["email"].as_str().unwrap_or("an unnamed account"),
                plan.unwrap_or_default()
            ),
        ),
        Some("oauth_token") if first_party => (
            SignIn::Plan,
            "Claude Code is signed in with a long-lived sign-in for a Claude plan".to_owned(),
        ),
        Some("api_key" | "api_key_helper") if first_party => (
            SignIn::ApiKey,
            match status["apiKeySource"].as_str() {
                Some(from) => format!(
                    "Claude Code is using an API key from {}: every reply is billed to it",
                    clipped(from)
                ),
                None => "Claude Code is using an API key: every reply is billed to it".to_owned(),
            },
        ),
        _ => (
            SignIn::Other,
            "Claude Code is signed in another way, which may charge you for every reply".to_owned(),
        ),
    };
    Ok(AppSignIn { kind, label })
}

async fn signed_in(program: &Path, folder: &Folder) -> Result<AppSignIn, ModelError> {
    let status = output(NAME, program, &["auth", "status"], folder).await?;
    sign_in(&serde_json::from_slice(&status).map_err(|_| unusable())?)
}

fn conversation(request: &ModelRequest) -> (String, String) {
    let mut rules = String::new();
    let mut entries = Vec::new();
    for message in &request.messages {
        match message.role {
            Role::System => rules.push_str(&message.content),
            Role::User => entries.push(json!({ "user": message.content })),
            Role::Assistant => {
                let calls: Vec<Value> = message
                    .tool_calls
                    .iter()
                    .map(
                        |call| json!({ "id": call.id, "tool": call.name, "input": call.arguments }),
                    )
                    .collect();
                entries.push(json!({ "assistant": message.content, "tool_calls": calls }));
            }
            Role::Tool => {
                entries.push(json!({ "tool_result": message.content, "for": message.tool_call_id }))
            }
        }
    }
    (rules, format!("{ASK}{}", Value::Array(entries)))
}

struct Tools {
    address: String,
    _serving: JoinSet<()>,
}

impl Tools {
    async fn serve(request: &ModelRequest) -> io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let path = format!("/{}", uuid::Uuid::now_v7());
        let address = format!("http://{}{path}", listener.local_addr()?);
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                json!({ "name": tool.name, "description": tool.description,
                        "inputSchema": tool.parameters })
            })
            .collect();
        let shared = Arc::new((path, Value::Array(tools)));
        let mut serving = JoinSet::new();
        serving.spawn(async move {
            let mut open = JoinSet::new();
            while let Ok((stream, _)) = listener.accept().await {
                let shared = Arc::clone(&shared);
                open.spawn(async move {
                    let _ = answer(stream, &shared.0, &shared.1).await;
                });
                while open.try_join_next().is_some() {}
            }
        });
        Ok(Self {
            address,
            _serving: serving,
        })
    }
}

async fn answer(stream: TcpStream, path: &str, tools: &Value) -> io::Result<()> {
    let mut stream = BufReader::new(stream);
    loop {
        let mut first = String::new();
        let mut length = 0;
        let mut head = (&mut stream).take(MAX_HEAD);
        if head.read_line(&mut first).await? == 0 {
            return Ok(());
        }
        loop {
            let mut line = String::new();
            if head.read_line(&mut line).await? == 0 {
                return Ok(());
            }
            if line.trim().is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().unwrap_or(usize::MAX);
            }
        }
        if length > MAX_CALL {
            return Ok(());
        }
        let mut body = vec![0; length];
        stream.read_exact(&mut body).await?;
        let mut words = first.split(' ');
        let (method, asked) = (words.next(), words.next());
        let (status, reply) = match (method, asked == Some(path)) {
            (Some("POST"), true) => respond(&body, tools),
            (_, true) => ("405 Method Not Allowed", String::new()),
            (_, false) => ("404 Not Found", String::new()),
        };
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            reply.len()
        );
        stream.write_all(head.as_bytes()).await?;
        stream.write_all(reply.as_bytes()).await?;
        stream.flush().await?;
    }
}

fn respond(body: &[u8], tools: &Value) -> (&'static str, String) {
    let Ok(call) = serde_json::from_slice::<Value>(body) else {
        return ("400 Bad Request", String::new());
    };
    if call["id"].is_null() {
        return ("202 Accepted", String::new());
    }
    let result = match call["method"].as_str() {
        Some("initialize") => json!({
            "protocolVersion": call["params"]["protocolVersion"],
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "ren", "version": env!("CARGO_PKG_VERSION") },
        }),
        Some("tools/list") => json!({ "tools": tools }),
        Some("ping") => json!({}),
        _ => {
            let error = json!({ "code": -32601, "message": "Ren runs its tools itself" });
            let reply = json!({ "jsonrpc": "2.0", "id": call["id"], "error": error });
            return ("200 OK", reply.to_string());
        }
    };
    let reply = json!({ "jsonrpc": "2.0", "id": call["id"], "result": result });
    ("200 OK", reply.to_string())
}

fn arguments(name: &str, rules: &Path, tools: &str) -> Vec<String> {
    let servers = json!({ "mcpServers": { "ren": { "type": "http", "url": tools } } });
    let deny = json!({ "permissions": { "deny": ["Read", "Edit", "Bash"] } });
    [
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--model",
        name,
        "--no-session-persistence",
        "--tools",
        "",
        "--strict-mcp-config",
        "--mcp-config",
        &servers.to_string(),
        "--setting-sources",
        "",
        "--settings",
        &deny.to_string(),
        "--disable-slash-commands",
        "--permission-prompts",
        "none",
        "--system-prompt-file",
        &rules.display().to_string(),
        "--max-turns",
        "1",
    ]
    .map(str::to_owned)
    .to_vec()
}

fn locked(start: &Value, request: &ModelRequest, kind: SignIn) -> Result<(), ModelError> {
    let version = start["claude_code_version"].as_str().unwrap_or("unknown");
    if !version.starts_with(TESTED) {
        return Err(ModelError::Terminal(format!(
            "this is Claude Code {}, and Ren has only checked that it can switch off its own \
             tools in version {TESTED}x, so Ren stopped it",
            clipped(version)
        )));
    }
    let offered: Vec<&str> = start["tools"]
        .as_array()
        .ok_or_else(unusable)?
        .iter()
        .map(|tool| tool.as_str().unwrap_or_default())
        .collect();
    let mine = |tool: &&str| {
        tool.strip_prefix(PREFIX)
            .is_some_and(|name| request.tools.iter().any(|known| known.name == name))
    };
    let servers = start["mcp_servers"].as_array().ok_or_else(unusable)?;
    if let Some(other) = offered.iter().find(|tool| !mine(tool)) {
        return Err(ModelError::Terminal(format!(
            "Claude Code kept a tool of its own ({}), so Ren stopped it",
            clipped(other)
        )));
    }
    if servers.iter().any(|server| server["name"] != "ren") {
        return Err(ModelError::Terminal(
            "Claude Code kept an add-on of its own, so Ren stopped it".to_owned(),
        ));
    }
    if offered.len() != request.tools.len() {
        return Err(ModelError::transient(
            "Claude Code started without all of Ren's tools",
        ));
    }
    let keyless = start["apiKeySource"] == "none";
    if kind == SignIn::Plan && !keyless {
        return Err(ModelError::Terminal(
            "Claude Code said it uses your plan but started with an API key, so Ren stopped it"
                .to_owned(),
        ));
    }
    Ok(())
}

fn limit(kind: SignIn, said: &str) -> ModelError {
    let used = ServerKind::ClaudeCode.paid_by(kind);
    let said = match said.is_empty() {
        true => String::new(),
        false => format!(" Claude Code says: {}.", clipped(said)),
    };
    ModelError::Terminal(format!(
        "{used} has reached its usage limit.{said} Ren does not switch to anything else. Wait, or \
         pick another model with /model"
    ))
}

fn failed(sign_in: SignIn, kind: &str, status: Option<u64>, text: &str, begun: bool) -> ModelError {
    let shown = clipped(text);
    match (kind, status) {
        ("authentication_failed" | "oauth_org_not_allowed", _) | (_, Some(401 | 403)) => {
            ModelError::Terminal(if text.contains("Not logged in") {
                "Claude Code says you are signed in but ignored that sign-in for this reply. It \
                 may have switched to its bare mode, which does not use a Claude plan; Ren cannot \
                 use this version"
                    .to_owned()
            } else {
                "Claude Code's sign-in is no longer accepted; run `claude auth login` in \
                 another terminal, then try again"
                    .to_owned()
            })
        }
        ("rate_limit" | "billing_error", _) | (_, Some(402 | 429)) => limit(sign_in, text),
        ("invalid_request" | "model_not_found", _) | (_, Some(400 | 404 | 413)) => {
            match text.to_lowercase().contains("too long") {
                true => ModelError::ContextOverflow(shown),
                false => ModelError::Terminal(format!("Claude Code refused the request: {shown}")),
            }
        }
        _ if begun => ModelError::Interrupted(format!("Claude Code was cut off: {shown}")),
        _ => ModelError::transient(format!("Claude Code could not answer: {shown}")),
    }
}

async fn reply(
    app: &mut App,
    request: &ModelRequest,
    kind: SignIn,
    draft: &(dyn Fn(&str) + Send + Sync),
) -> Result<ModelResponse, ModelError> {
    let mut stream = Stream::default();
    let (mut checked, mut begun, mut blamed) = (false, false, String::new());
    loop {
        let next = match checked {
            true => app.event().await?,
            false => time::timeout(SHORT, app.event())
                .await
                .map_err(|_| ModelError::transient("Claude Code did not start in time"))??,
        };
        let Some(event) = next else {
            return Err(ModelError::Interrupted(
                "Claude Code stopped before the reply was finished".to_owned(),
            ));
        };
        draft("");
        match (
            event["type"].as_str().unwrap_or_default(),
            event["subtype"].as_str().unwrap_or_default(),
        ) {
            ("system", "init") => {
                locked(&event, request, kind)?;
                checked = true;
            }
            ("system", "api_retry") => {
                let reason = event["error"].as_str().unwrap_or_default();
                let status = event["error_status"].as_u64();
                return Err(match (reason, status) {
                    ("rate_limit", _) | (_, Some(429)) if !begun => {
                        ModelError::transient("Claude is busy")
                    }
                    _ => failed(kind, reason, status, "the service is busy", begun),
                });
            }
            ("rate_limit_event", _) => {
                let info = &event["rate_limit_info"];
                if info["status"] == "rejected" {
                    return Err(limit(kind, ""));
                }
                if kind == SignIn::Plan && info["isUsingOverage"] == true {
                    return Err(ModelError::Terminal(
                        "your Claude plan is used up and Claude Code moved to paid extra usage, \
                         so Ren stopped it"
                            .to_owned(),
                    ));
                }
            }
            ("stream_event", _) if !checked => {
                return Err(ModelError::Terminal(
                    "Claude Code began before saying which tools it has, so Ren stopped it"
                        .to_owned(),
                ));
            }
            ("stream_event", _) => {
                begun = true;
                stream.event(&event["event"], draft)?;
                fits(&stream.content)?;
                if stream.done {
                    return finished(stream);
                }
            }
            ("assistant", _) => {
                if let Some(error) = event["error"].as_str() {
                    error.clone_into(&mut blamed);
                }
            }
            ("result", _) => {
                let status = event["api_error_status"].as_u64();
                let text = event["result"].as_str().unwrap_or("no reason given");
                return Err(failed(kind, &blamed, status, text, begun));
            }
            _ => {}
        }
    }
}

fn finished(stream: Stream) -> Result<ModelResponse, ModelError> {
    let mut response = stream.finish()?;
    for call in &mut response.tool_calls {
        call.extra = None;
        call.name = call
            .name
            .strip_prefix(PREFIX)
            .unwrap_or(&call.name)
            .to_owned();
    }
    Ok(response)
}

impl ModelProvider for ClaudeCodeModel {
    async fn generate(
        &self,
        request: &ModelRequest,
        draft: &(dyn Fn(&str) + Send + Sync),
    ) -> Result<ModelResponse, ModelError> {
        let folder = Folder::new(&self.data_dir)?;
        let now = signed_in(&self.program, &folder).await?;
        confirmed(ServerKind::ClaudeCode, self.sign_in, &now)?;
        let (rules, text) = conversation(request);
        let rules = folder.write("rules.txt", &rules)?;
        let tools = Tools::serve(request).await.map_err(|error| {
            ModelError::transient(format!("cannot offer Ren's tools to Claude Code: {error}"))
        })?;
        let mut app = App::start(
            NAME,
            &self.program,
            &arguments(&self.name, &rules, &tools.address),
            &[
                ("ENABLE_TOOL_SEARCH", "false"),
                ("CLAUDE_CODE_DISABLE_ATTACHMENTS", "1"),
            ],
            &folder,
        )?;
        in_time(NAME, app.send(&text)).await?;
        app.close();
        reply(&mut app, request, now.kind, draft).await
    }
}

pub(super) async fn offered(
    program: &Path,
    data_dir: &Path,
) -> Result<(AppSignIn, Vec<RemoteModel>), ModelError> {
    let sign_in = signed_in(program, &Folder::new(data_dir)?).await?;
    let models = MODELS
        .iter()
        .map(|(id, name)| RemoteModel {
            id: (*id).to_owned(),
            name: Some((*name).to_owned()),
            context_tokens: Some(200_000),
            max_output_tokens: None,
            tools: Some(true),
            price: match sign_in.kind {
                SignIn::Plan => Price::Plan,
                SignIn::ApiKey | SignIn::Other => Price::Unknown,
            },
        })
        .collect();
    Ok((sign_in, models))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Message, ToolSpec};

    #[tokio::test]
    async fn the_tool_list_is_offered_on_a_private_address_and_nothing_can_be_run_there()
    -> Result<(), Box<dyn std::error::Error>> {
        let request = ModelRequest {
            messages: vec![Message::new(Role::User, "hi")],
            tools: vec![ToolSpec {
                name: "read_file",
                description: "reads",
                parameters: json!({ "type": "object" }),
            }],
            max_output_tokens: 100,
            terse_json: false,
            answer_directly: false,
        };
        let tools = Tools::serve(&request).await?;
        let client = super::super::local::client()?;
        let ask = async |address: &str, method: &str| {
            let body = json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": {} });
            let call = client.post(address).body(body.to_string());
            let reply = call.send().await?;
            let status = reply.status().as_u16();
            Ok::<_, reqwest::Error>((status, reply.text().await?))
        };
        let (_, listed) = ask(&tools.address, "tools/list").await?;
        let listed: Value = serde_json::from_str(&listed)?;
        assert_eq!(listed["result"]["tools"][0]["name"], "read_file");
        assert!(listed["result"]["tools"][0]["inputSchema"].is_object());
        let (_, run) = ask(&tools.address, "tools/call").await?;
        assert!(run.contains("-32601"), "{run}");
        let guessed = format!("{}x", tools.address);
        assert_eq!(ask(&guessed, "tools/list").await?.0, 404);
        assert_eq!(client.get(&tools.address).send().await?.status(), 405);
        Ok(())
    }
}
