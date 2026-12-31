use super::*;
use crate::model::{
    ChatGptModel, FinishReason, Message, ModelProvider, ModelRequest, Role, ToolSpec,
};
use aws_lc_rs::{
    rand::SystemRandom,
    rsa::KeySize,
    signature::{KeyPair, RSA_PKCS1_SHA256, RsaKeyPair},
};
use serde_json::json;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    sync::{Arc, Mutex as Shared},
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
type Replies = Shared<Vec<(&'static str, u16, String)>>;

struct Fake {
    plan: Arc<ChatGpt>,
    client: Client,
    seen: Arc<Shared<Vec<(String, String, String)>>>,
    replies: Arc<Replies>,
    signer: RsaKeyPair,
    keyring: tempfile::TempDir,
    base: Endpoint,
}

async fn serve(
    mut stream: TcpStream,
    seen: Arc<Shared<Vec<(String, String, String)>>>,
    replies: Arc<Replies>,
) -> Option<()> {
    let mut read = Vec::new();
    let (head, length) = loop {
        let mut chunk = [0; 4096];
        let count = stream.read(&mut chunk).await.ok()?;
        read.extend_from_slice(chunk.get(..count).filter(|part| !part.is_empty())?);
        let text = String::from_utf8_lossy(&read).to_string();
        if let Some((head, _)) = text.split_once("\r\n\r\n") {
            let length = head
                .to_lowercase()
                .split("content-length: ")
                .nth(1)
                .and_then(|rest| rest.split("\r\n").next()?.parse::<usize>().ok());
            break (head.to_owned(), length.unwrap_or(0));
        }
    };
    while read.len() < head.len() + 4 + length {
        let mut chunk = [0; 4096];
        let count = stream.read(&mut chunk).await.ok()?;
        read.extend_from_slice(chunk.get(..count).filter(|part| !part.is_empty())?);
    }
    let body = String::from_utf8_lossy(&read[head.len() + 4..]).to_string();
    let path = head.split(' ').nth(1)?.to_owned();
    let (status, reply) = {
        let mut replies = replies.lock().ok()?;
        let at = replies.iter().position(|(end, ..)| path.ends_with(end));
        at.map_or((404, String::new()), |at| {
            let (_, status, body) = replies.remove(at);
            (status, body)
        })
    };
    seen.lock().ok()?.push((path, head, body));
    let reply = format!(
        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
        reply.len()
    );
    stream.write_all(reply.as_bytes()).await.ok()
}

fn query(address: &str, name: &str) -> String {
    Url::parse(address)
        .ok()
        .and_then(|url| {
            let found = url.query_pairs().find(|(key, _)| key == name);
            found.map(|(_, value)| value.into_owned())
        })
        .unwrap_or_default()
}

fn form(body: &str, name: &str) -> String {
    query(&format!("http://form.invalid/?{body}"), name)
}

impl Fake {
    async fn new() -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let base = Endpoint::try_from(format!("http://{}", listener.local_addr()?))?;
        let (seen, replies) = (Arc::default(), Arc::<Replies>::default());
        let (record, queued) = (Arc::clone(&seen), Arc::clone(&replies));
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                serve(stream, Arc::clone(&record), Arc::clone(&queued)).await;
            }
        });
        let keyring = tempfile::tempdir()?;
        let program = keyring.path().join("keyring");
        fs::write(&program, credential::tests::FAKE)?;
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700))?;
        let client = Client::builder().no_proxy().build()?;
        let mut fake = Self {
            plan: Arc::new(ChatGpt::at(
                client.clone(),
                String::new(),
                base.clone(),
                base.clone(),
            )),
            client,
            seen,
            replies,
            signer: RsaKeyPair::generate(KeySize::Rsa2048)?,
            keyring,
            base,
        };
        fake.restart()?;
        Ok(fake)
    }

    fn restart(&mut self) -> TestResult {
        let program = self.keyring.path().join("keyring");
        let api = Endpoint::try_from(self.base.join("v1"))?;
        self.plan = Arc::new(ChatGpt::at(
            self.client.clone(),
            program.to_str().ok_or("path")?.to_owned(),
            self.base.clone(),
            api,
        ));
        Ok(())
    }

    fn reply(&self, path: &'static str, status: u16, body: impl ToString) {
        if let Ok(mut replies) = self.replies.lock() {
            replies.push((path, status, body.to_string()));
        }
    }

    fn sent(&self, end: &str) -> Vec<(String, String)> {
        self.seen.lock().map_or_else(
            |_| Vec::new(),
            |seen| {
                seen.iter()
                    .filter(|(path, ..)| path.ends_with(end))
                    .map(|(_, head, body)| (head.clone(), body.clone()))
                    .collect()
            },
        )
    }

    fn tokens(&self, access: &str, refresh: &str, lasts: u64) -> Value {
        json!({ "access_token": access, "refresh_token": refresh, "expires_in": lasts,
                "scope": SCOPE })
    }

    fn id(&self, change: impl FnOnce(&mut Value), nonce: &str) -> TestResult<String> {
        let mut claims = json!({ "iss": self.base.url().as_str(), "aud": "oaiapp_1",
            "sub": "user-1", "email": "a@example.com", "nonce": nonce, "exp": now() + 600 });
        change(&mut claims);
        let head = URL_SAFE_NO_PAD.encode(json!({ "alg": "RS256", "kid": "k" }).to_string());
        let signed = format!("{head}.{}", URL_SAFE_NO_PAD.encode(claims.to_string()));
        let mut signature = vec![0; self.signer.public_modulus_len()];
        self.signer.sign(
            &RSA_PKCS1_SHA256,
            &SystemRandom::new(),
            signed.as_bytes(),
            &mut signature,
        )?;
        Ok(format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature)))
    }

    fn published(&self) -> Value {
        let key = self.signer.public_key().as_ref();
        json!({ "keys": [{ "kid": "k", "kty": "RSA", "e": "AQAB",
                           "n": URL_SAFE_NO_PAD.encode(&key[9..265]) }] })
    }

    async fn sign_in(
        &self,
        change: impl FnOnce(&mut Value),
        scope: &str,
    ) -> TestResult<(Result<PlanView, String>, String)> {
        let address = Shared::new(String::new());
        let failure = Shared::new(None);
        let show = async |link: String| {
            let mut tokens = self.tokens("access-1", "refresh-1", 3600);
            tokens["scope"] = json!(scope);
            match self.id(change, &query(&link, "nonce")) {
                Ok(id) => tokens["id_token"] = json!(id),
                Err(error) => {
                    if let Ok(mut failure) = failure.lock() {
                        *failure = Some(error.to_string());
                    }
                }
            }
            self.reply("/oauth/token", 200, tokens);
            self.reply("/jwks.json", 200, self.published());
            let back = query(&link, "redirect_uri");
            let state = query(&link, "state");
            let client = self.client.clone();
            tokio::spawn(async move {
                for visit in [
                    format!("{back}?code=evil&state=wrong&client_id=oaiapp_9"),
                    back.replace(CALLBACK, "/favicon.ico"),
                    format!("{back}?code=code-1&state={state}&client_id=oaiapp_1"),
                ] {
                    let _ = client.get(visit).send().await;
                }
            });
            if let Ok(mut address) = address.lock() {
                *address = link;
            }
        };
        let result = self.plan.sign_in(show).await;
        if let Some(error) = failure.into_inner().map_err(|_| "lock")? {
            return Err(error.into());
        }
        Ok((result, address.into_inner().map_err(|_| "lock")?))
    }
}

fn request() -> ModelRequest {
    ModelRequest {
        messages: vec![
            Message::new(Role::System, "be kind"),
            Message::new(Role::User, "hi"),
        ],
        tools: vec![ToolSpec {
            name: "read_file",
            description: "reads",
            parameters: json!({ "type": "object" }),
        }],
        max_output_tokens: 64,
        terse_json: false,
        answer_directly: false,
    }
}

fn events(events: &[Value]) -> String {
    events
        .iter()
        .map(|event| format!("event: x\ndata: {event}\n\n"))
        .collect()
}

#[tokio::test]
async fn signing_in_checks_the_reply_and_saves_it_only_in_the_keyring() -> TestResult {
    let mut fake = Fake::new().await?;
    assert!(!fake.plan.status().await?.signed_in);
    let (plan, address) = fake.sign_in(|_| {}, SCOPE).await?;
    let plan = plan?;
    assert!(plan.signed_in);
    assert_eq!(plan.account.as_deref(), Some("a@example.com"));
    assert_eq!(plan.access.server, ServerKind::Chatgpt);
    assert_eq!(query(&address, "client_id"), NEW_CLIENT);
    assert_eq!(query(&address, "agent_name_hint"), "Ren");
    assert!(query(&address, "redirect_uri").starts_with("http://127.0.0.1:"));

    let [(_, sent)] = fake.sent("/oauth/token").try_into().map_err(|_| "calls")?;
    assert_eq!(form(&sent, "code"), "code-1");
    assert_eq!(form(&sent, "client_id"), "oaiapp_1");
    let verifier = form(&sent, "code_verifier");
    assert_eq!(
        URL_SAFE_NO_PAD.encode(Sha256::digest(verifier)),
        query(&address, "code_challenge")
    );
    let arguments = fs::read_to_string(fake.keyring.path().join("args"))?;
    assert!(!arguments.contains("access-1") && !arguments.contains("refresh-1"));

    fake.restart()?;
    assert_eq!(fake.plan.token().await?.expose(), "access-1");
    fake.reply("/oauth/revoke", 200, "");
    assert!(fake.plan.sign_out().await?);
    assert_eq!(form(&fake.sent("/oauth/revoke")[0].1, "token"), "refresh-1");
    fake.restart()?;
    assert!(!fake.plan.status().await?.signed_in);
    let (_, address) = fake.sign_in(|_| {}, SCOPE).await?;
    assert_eq!(query(&address, "client_id"), "oaiapp_1");
    assert_eq!(query(&address, "agent_name_hint"), "");
    Ok(())
}

#[tokio::test]
async fn a_reply_for_someone_else_or_without_plan_use_is_refused() -> TestResult {
    let fake = Fake::new().await?;
    let changes: [(&str, Value); 4] = [
        ("nonce", json!("other")),
        ("aud", json!("oaiapp_2")),
        ("iss", json!("https://evil.example")),
        ("exp", json!(1)),
    ];
    for (name, value) in changes {
        let (plan, _) = fake.sign_in(|claims| claims[name] = value, SCOPE).await?;
        assert!(plan.is_err(), "{name}");
    }
    let (plan, _) = fake.sign_in(|_| {}, "openid email").await?;
    assert!(plan.is_err_and(|error| error.contains("did not allow")));
    assert!(!fake.plan.status().await?.signed_in);

    let mut forged = fake.id(|_| {}, "n")?;
    let last = forged.pop();
    forged.pop();
    forged.push_str(if last == Some('A') { "BB" } else { "AA" });
    let issuer = fake.base.url().as_str();
    let good = fake.id(|_| {}, "n")?;
    assert!(claims(&good, &fake.published(), issuer, "oaiapp_1", "n").is_ok());
    assert!(claims(&forged, &fake.published(), issuer, "oaiapp_1", "n").is_err());
    Ok(())
}

#[tokio::test]
async fn a_token_is_renewed_once_and_an_ended_sign_in_is_cleared() -> TestResult {
    let mut fake = Fake::new().await?;
    fake.sign_in(|_| {}, SCOPE).await?.0?;
    let first = fake.plan.token().await?;
    fake.plan.refused(&first).await;
    fake.reply("/oauth/token", 503, "");
    assert!(matches!(
        fake.plan.token().await,
        Err(ModelError::Transient { .. })
    ));
    fake.reply(
        "/oauth/token",
        200,
        fake.tokens("access-2", "refresh-2", 3600),
    );
    let (one, two) = tokio::join!(fake.plan.token(), fake.plan.token());
    assert_eq!((one?.expose(), two?.expose()), ("access-2", "access-2"));
    assert_eq!(fake.sent("/oauth/token").len(), 3);

    fake.restart()?;
    let second = fake.plan.token().await?;
    assert_eq!(second.expose(), "access-2");
    fake.plan.refused(&second).await;
    fake.reply(
        "/oauth/token",
        400,
        json!({ "error": "refresh_token_expired" }),
    );
    let ended = fake.plan.token().await.err().ok_or("still signed in")?;
    assert_eq!(ended, ModelError::Terminal(SIGN_IN_AGAIN.to_owned()));
    assert!(!fake.plan.status().await?.signed_in);
    let last = fake.sent("/oauth/token").pop().ok_or("no call")?;
    assert_eq!(form(&last.1, "refresh_token"), "refresh-2");
    Ok(())
}

#[tokio::test]
async fn a_plan_reply_keeps_its_tools_and_a_limit_stops_without_another_try() -> TestResult {
    let fake = Fake::new().await?;
    let model = ChatGptModel {
        client: fake.client.clone(),
        plan: Arc::clone(&fake.plan),
        name: "gpt-x".to_owned(),
    };
    let signed_out = model.generate(&request(), &|_| {}).await;
    assert_eq!(
        signed_out,
        Err(ModelError::Terminal(SIGN_IN_AGAIN.to_owned()))
    );
    assert!(fake.sent("/responses").is_empty());
    fake.sign_in(|_| {}, SCOPE).await?.0?;

    let thought = json!({ "type": "reasoning", "id": "r", "encrypted_content": "sealed" });
    fake.reply(
        "/responses",
        200,
        events(&[
            json!({ "type": "response.output_text.delta", "delta": "Look" }),
            json!({ "type": "response.output_item.done", "item": thought }),
            json!({ "type": "response.output_item.done", "item": { "type": "function_call",
                "call_id": "c1", "name": "read_file", "namespace": "ren",
                "arguments": "{\"path\":\"a\"}" } }),
            json!({ "type": "response.completed", "response": { "model": "gpt-x-1", "usage": {
                "input_tokens": 9, "output_tokens": 4,
                "input_tokens_details": { "cached_tokens": 3 } } } }),
        ]),
    );
    let mut asked = request();
    let answer = model.generate(&asked, &|_| {}).await?;
    assert_eq!(answer.finish_reason, FinishReason::ToolCalls);
    assert_eq!(answer.content, "Look");
    assert_eq!(answer.usage.cached_input_tokens, Some(3));
    let (head, sent) = fake.sent("/responses").pop().ok_or("no call")?;
    assert!(head.to_lowercase().contains("bearer access-1"));
    let sent: Value = serde_json::from_str(&sent)?;
    assert_eq!(
        (&sent["store"], &sent["stream"]),
        (&json!(false), &json!(true))
    );
    assert_eq!(sent["instructions"], "be kind");
    assert_eq!(sent["tools"][0]["type"], "namespace");
    assert_eq!(sent["tools"][0]["tools"][0]["name"], "read_file");
    assert!(sent["max_output_tokens"].is_null());

    let mut turn = Message::new(Role::Assistant, answer.content);
    turn.tool_calls = answer.tool_calls;
    let mut told = Message::new(Role::Tool, "text");
    told.tool_call_id = Some("c1".to_owned());
    asked.messages.extend([turn, told]);
    let limit = "subscription_sharing_usage_limit_exceeded";
    fake.reply(
        "/responses",
        200,
        events(&[json!({ "type": "response.failed",
            "response": { "error": { "code": limit, "message": "limit" } } })]),
    );
    let stopped = model.generate(&asked, &|_| {}).await.err().ok_or("ok")?;
    assert!(!stopped.retryable() && stopped.to_string().contains("usage limit"));
    let (_, sent) = fake.sent("/responses").pop().ok_or("no call")?;
    let sent: Value = serde_json::from_str(&sent)?;
    assert_eq!(sent["input"][1], thought);
    assert_eq!(sent["input"][3]["namespace"], "ren");
    assert_eq!(sent["input"][4]["type"], "function_call_output");
    assert_eq!(sent["input"][4]["call_id"], "c1");

    fake.reply("/responses", 429, json!({ "error": { "code": limit } }));
    let stopped = model.generate(&asked, &|_| {}).await.err().ok_or("ok")?;
    assert!(!stopped.retryable());
    fake.reply(
        "/responses",
        200,
        events(&[json!({ "type": "response.output_text.delta", "delta": "half" })]),
    );
    assert!(matches!(
        model.generate(&asked, &|_| {}).await,
        Err(ModelError::Interrupted(_))
    ));
    fake.reply(
        "/responses",
        200,
        events(&[
            json!({ "type": "response.refusal.delta", "delta": "Not that." }),
            json!({ "type": "response.completed", "response": {} }),
        ]),
    );
    let declined = model.generate(&asked, &|_| {}).await;
    assert!(
        matches!(&declined, Err(ModelError::Terminal(said)) if said.ends_with("Not that.")),
        "{declined:?}"
    );
    fake.reply("/responses", 401, json!({ "error": { "message": "old" } }));
    let refused = model.generate(&asked, &|_| {}).await.err().ok_or("ok")?;
    assert!(refused.retryable());
    fake.reply(
        "/oauth/token",
        200,
        fake.tokens("access-2", "refresh-2", 3600),
    );
    assert_eq!(fake.plan.token().await?.expose(), "access-2");
    Ok(())
}
