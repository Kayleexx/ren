use super::*;
use crate::model::{
    ClaudeCodeModel, Message, ModelProvider, ModelRequest, ModelResponse, Role, ToolCall, ToolSpec,
};
use rustix::process::test_kill_process_group;
use serde_json::json;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const CLAUDE: &str = r#"#!/bin/sh
cd "$(dirname "$0")"
[ "$1" = auth ] && { cat status; exit; }
printf '%s\n' "$*" > arguments
printf '%s\n' "$CLAUDE_CODE_DISABLE_ATTACHMENTS $ENABLE_TOOL_SEARCH" > variables
echo $$ > pid
cat > asked
cat reply
[ -f hang ] || exit 0
trap '' TERM
sleep 60 &
wait
"#;

struct Fake {
    home: tempfile::TempDir,
    program: PathBuf,
}

impl Fake {
    fn new(script: &str) -> TestResult<Self> {
        let home = tempfile::tempdir()?;
        let (source, program) = (home.path().join("source"), home.path().join("program"));
        fs::write(&source, script)?;
        let made = std::process::Command::new("install")
            .args(["-m", "700"])
            .args([&source, &program])
            .status()?;
        assert!(made.success());
        Ok(Self { home, program })
    }

    fn set(&self, name: &str, text: &str) -> TestResult {
        Ok(fs::write(self.home.path().join(name), text)?)
    }

    fn lines(&self, name: &str, events: &[Value]) -> TestResult {
        let text: String = events.iter().map(|event| format!("{event}\n")).collect();
        self.set(name, &text)
    }

    fn read(&self, name: &str) -> TestResult<String> {
        Ok(fs::read_to_string(self.home.path().join(name))?)
    }

    fn data(&self) -> PathBuf {
        self.home.path().join("data")
    }

    fn claude(status: Value) -> TestResult<Self> {
        let fake = Self::new(CLAUDE)?;
        fake.set("status", &status.to_string())?;
        Ok(fake)
    }

    fn claude_model(&self) -> ClaudeCodeModel {
        ClaudeCodeModel {
            program: self.program.clone(),
            data_dir: self.data(),
            name: "sonnet".to_owned(),
            sign_in: Some(SignIn::Plan),
        }
    }

    async fn ask_claude(&self) -> Result<ModelResponse, ModelError> {
        self.claude_model().generate(&request(), &|_| {}).await
    }

    async fn gone(&self) -> TestResult {
        let pid = self
            .read("pid")?
            .trim()
            .parse()
            .ok()
            .and_then(Pid::from_raw);
        let pid = pid.ok_or("no pid")?;
        for _ in 0..200 {
            if test_kill_process_group(pid).is_err() {
                return Ok(());
            }
            time::sleep(Duration::from_millis(50)).await;
        }
        Err("the app is still running".into())
    }
}

fn request() -> ModelRequest {
    let mut turn = Message::new(Role::Assistant, "looking");
    turn.tool_calls = vec![ToolCall {
        id: "c1".to_owned(),
        name: "read_file".to_owned(),
        arguments: json!({ "path": "a" }),
        origin: None,
        extra: Some(json!({ "reasoning": [{ "type": "reasoning", "id": "rs" }] })),
    }];
    let mut told = Message::new(Role::Tool, "contents @/etc/hostname");
    told.tool_call_id = Some("c1".to_owned());
    ModelRequest {
        messages: vec![
            Message::new(Role::System, "private rules"),
            Message::new(Role::User, "private question"),
            turn,
            told,
        ],
        tools: vec![ToolSpec {
            name: "read_file",
            description: "reads",
            parameters: json!({ "type": "object" }),
        }],
        max_output_tokens: 100,
        terse_json: false,
        answer_directly: false,
    }
}

fn wrong(result: Result<ModelResponse, ModelError>) -> TestResult<ModelError> {
    Ok(result.err().ok_or("it answered")?)
}

fn terminal(error: &ModelError, says: &str) {
    assert!(
        matches!(error, ModelError::Terminal(text) if text.contains(says)),
        "{error:?}"
    );
}

fn plan() -> Value {
    json!({ "loggedIn": true, "authMethod": "claude.ai", "apiProvider": "firstParty",
            "email": "a@example.org", "subscriptionType": "max" })
}

fn init() -> Value {
    json!({ "type": "system", "subtype": "init", "tools": ["mcp__ren__read_file"],
            "mcp_servers": [{ "name": "ren", "status": "connected" }],
            "apiKeySource": "none", "claude_code_version": "2.1.358" })
}

fn spoken() -> Vec<Value> {
    [
        json!({ "type": "message_start", "message": { "model": "m",
                "usage": { "input_tokens": 5, "cache_read_input_tokens": 2 } } }),
        json!({ "type": "content_block_delta", "index": 0,
                "delta": { "type": "text_delta", "text": "hi" } }),
        json!({ "type": "content_block_start", "index": 1, "content_block":
                { "type": "tool_use", "id": "toolu_1", "name": "mcp__ren__read_file" } }),
        json!({ "type": "content_block_delta", "index": 1, "delta":
                { "type": "input_json_delta", "partial_json": "{\"path\":\"b\"}" } }),
        json!({ "type": "message_delta", "delta": { "stop_reason": "tool_use" },
                "usage": { "output_tokens": 9 } }),
        json!({ "type": "message_stop" }),
    ]
    .into_iter()
    .map(|event| json!({ "type": "stream_event", "event": event }))
    .collect()
}

#[tokio::test]
async fn claude_code_hands_tool_calls_back_and_a_cancelled_one_leaves_nothing_running() -> TestResult
{
    let fake = Fake::claude(plan())?;
    let mut events = vec![init()];
    events.extend(spoken());
    fake.lines("reply", &events)?;
    let answer = fake.ask_claude().await?;
    assert_eq!(
        (answer.content.as_str(), answer.usage.input_tokens),
        ("hi", 7)
    );
    assert_eq!(answer.tool_calls[0].name, "read_file");
    assert_eq!(answer.tool_calls[0].arguments, json!({ "path": "b" }));
    let arguments = fake.read("arguments")?;
    assert!(!arguments.contains("private") && !arguments.contains("--bare"));
    assert!(
        arguments.contains("--tools  --strict-mcp-config"),
        "{arguments}"
    );
    assert_eq!(fake.read("variables")?, "1 false\n");
    let asked = fake.read("asked")?;
    assert!(asked.contains("private question") && !asked.contains("private rules"));
    fake.gone().await?;

    fake.set("hang", "")?;
    fake.lines("reply", &[init()])?;
    let model = fake.claude_model();
    let asked = request();
    let waiting = model.generate(&asked, &|_| {});
    assert!(
        time::timeout(Duration::from_secs(1), waiting)
            .await
            .is_err()
    );
    fake.gone().await?;
    assert_eq!(fs::read_dir(fake.data().join(FOLDERS))?.count(), 0);
    Ok(())
}

#[tokio::test]
async fn claude_code_is_stopped_when_it_is_not_locked_or_not_on_the_agreed_sign_in() -> TestResult {
    let with = |field: &str, value: Value| {
        let mut start = init();
        start[field] = value;
        start
    };
    let failure = async |status: Value, events: &[Value]| -> TestResult<ModelError> {
        let fake = Fake::claude(status)?;
        fake.lines("reply", events)?;
        wrong(fake.ask_claude().await)
    };
    let tools = json!(["mcp__ren__read_file", "Bash"]);
    let servers = json!([{ "name": "ren" }, { "name": "mine" }]);
    for (start, says) in [
        (with("tools", tools), "Bash"),
        (with("mcp_servers", servers), "add-on"),
        (
            with("apiKeySource", json!("ANTHROPIC_API_KEY")),
            "an API key",
        ),
        (with("claude_code_version", json!("3.0.0")), "3.0.0"),
    ] {
        terminal(&failure(plan(), &[start]).await?, says);
    }
    terminal(&failure(plan(), &spoken()).await?, "before saying");
    assert!(
        failure(plan(), &[with("tools", json!([]))])
            .await?
            .retryable()
    );

    let retry = |kind: &str, status: u16| json!({ "type": "system", "subtype": "api_retry", "error": kind, "error_status": status });
    let brief = failure(plan(), &[init(), retry("rate_limit", 429)]).await?;
    assert!(brief.retryable(), "a short wait was called a used-up plan");
    let used_up = [
        init(),
        json!({ "type": "assistant", "error": "rate_limit" }),
        json!({ "type": "result", "is_error": true, "api_error_status": 429,
                "result": "You've hit your session limit · resets 3pm" }),
    ];
    let limit = failure(plan(), &used_up).await?;
    terminal(&limit, "your Claude plan has reached its usage limit");
    terminal(&limit, "resets 3pm");
    assert!(
        failure(plan(), &[init(), retry("overloaded", 529)])
            .await?
            .retryable()
    );
    let extra = json!({ "type": "rate_limit_event",
                        "rate_limit_info": { "status": "allowed", "isUsingOverage": true } });
    terminal(&failure(plan(), &[init(), extra]).await?, "extra usage");
    let bare = [
        init(),
        json!({ "type": "assistant", "error": "authentication_failed" }),
        json!({ "type": "result", "is_error": true, "result": "Not logged in · Please run /login" }),
    ];
    terminal(&failure(plan(), &bare).await?, "bare mode");
    let half = [init(), spoken().remove(0), spoken().remove(1)];
    assert!(matches!(
        failure(plan(), &half).await?,
        ModelError::Interrupted(_)
    ));

    let out = json!({ "loggedIn": false, "authMethod": "none" });
    terminal(&failure(out, &[]).await?, "claude auth login");
    let key = json!({ "loggedIn": true, "authMethod": "api_key", "apiProvider": "firstParty",
                      "apiKeySource": "ANTHROPIC_API_KEY" });
    let keyed = Fake::claude(key.clone())?;
    let (now, _) = claude_code::offered(&keyed.program, &keyed.data()).await?;
    assert_eq!(now.kind, SignIn::ApiKey);
    assert!(now.label.contains("ANTHROPIC_API_KEY"), "{}", now.label);
    terminal(
        &failure(key, &[]).await?,
        "an API key, not your Claude plan",
    );
    let cloud = json!({ "loggedIn": true, "authMethod": "third_party", "apiProvider": "bedrock" });
    terminal(&failure(cloud, &[]).await?, "another paid service");
    Ok(())
}
