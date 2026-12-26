use crate::{
    credential::{self, CredentialError},
    model::ModelError,
    secret::Secret,
};
use aws_lc_rs::{
    rand,
    signature::{RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use protocol::{Endpoint, HostedProvider, PlanView, ServerKind};
use reqwest::{Client, StatusCode, Url, header};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    future::Future,
    time::{Duration, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::Mutex,
    time,
};

const ISSUER: &str = "https://auth.openai.com";
const API: &str = "https://api.openai.com/v1";
const TEST_SERVER: &str = "REN_CHATGPT_TEST_SERVER";
const NEW_CLIENT: &str = "dynamic_agent_client";
const PLAN_USE: &str = "chatgpt.tokens.use.direct";
const SCOPE: &str = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const CALLBACK: &str = "/auth/callback";
const SIGN_IN_TIME: Duration = Duration::from_secs(10 * 60);
const CALL_TIME: Duration = Duration::from_secs(30);
const VISIT_TIME: Duration = Duration::from_secs(5);
const EARLY: u64 = 5 * 60;
const CLOCK_SKEW: u64 = 60;
const MAX_REQUEST: usize = 16 * 1024;
const MAX_REPLY: usize = 256 * 1024;
const SIGN_IN_AGAIN: &str = "sign in to ChatGPT again: open /model and pick ChatGPT plan";
const ENDED: [&str; 6] = [
    "invalid_grant",
    "invalid_refresh_token",
    "token_expired",
    "refresh_token_expired",
    "refresh_token_invalidated",
    "refresh_token_reused",
];

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    host: String,
    client: Option<String>,
    subject: Option<String>,
    account: Option<String>,
    access: Option<String>,
    refresh: Option<String>,
    expires_at: u64,
}

impl std::fmt::Debug for Saved {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("[redacted]")
    }
}

#[derive(Debug)]
pub(crate) struct ChatGpt {
    client: Client,
    keyring: String,
    issuer: Endpoint,
    api: Endpoint,
    saved: Mutex<Option<Saved>>,
}

#[derive(Deserialize)]
struct Tokens {
    access_token: String,
    refresh_token: String,
    #[serde(default)]
    id_token: Option<String>,
    #[serde(default)]
    expires_in: u64,
    #[serde(default)]
    scope: Option<String>,
}

#[derive(Default)]
struct Callback {
    code: Option<String>,
    state: Option<String>,
    client: Option<String>,
    error: Option<String>,
}

enum Refused {
    Ended,
    Other(ModelError),
}

fn now() -> u64 {
    UNIX_EPOCH.elapsed().map_or(0, |time| time.as_secs())
}

fn random() -> Result<String, String> {
    let mut bytes = [0; 32];
    rand::fill(&mut bytes).map_err(|_| "no secure random numbers are available".to_owned())?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn encoded(fields: &[(&str, &str)]) -> String {
    let mut form = reqwest::Url::parse("http://form.invalid/").ok();
    form.as_mut()
        .map(|url| {
            url.query_pairs_mut().extend_pairs(fields);
            url.query().unwrap_or_default().to_owned()
        })
        .unwrap_or_default()
}

fn part(token: &str, index: usize) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(token.split('.').nth(index)?).ok()
}

fn claims(
    token: &str,
    keys: &Value,
    issuer: &str,
    client: &str,
    nonce: &str,
) -> Result<Value, &'static str> {
    let unreadable = "the sign-in reply could not be read";
    let json = |index| -> Option<Value> { serde_json::from_slice(&part(token, index)?).ok() };
    let head = json(0).ok_or(unreadable)?;
    let claims = json(1).ok_or(unreadable)?;
    let signature = part(token, 2).ok_or(unreadable)?;
    if token.split('.').count() != 3 || head["alg"] != "RS256" {
        return Err(unreadable);
    }
    let key = keys["keys"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|key| key["kid"] == head["kid"] && key["kty"] == "RSA")
        .ok_or("the sign-in reply was signed with an unknown key")?;
    let number = |name: &str| URL_SAFE_NO_PAD.decode(key[name].as_str()?).ok();
    let (n, e) = number("n").zip(number("e")).ok_or(unreadable)?;
    let signed = token.rsplit_once('.').map_or("", |(signed, _)| signed);
    RsaPublicKeyComponents { n: &n, e: &e }
        .verify(&RSA_PKCS1_2048_8192_SHA256, signed.as_bytes(), &signature)
        .map_err(|_| "the sign-in reply is not signed by OpenAI")?;
    let audience = match &claims["aud"] {
        Value::Array(all) => all.iter().any(|one| one == client),
        one => one == client,
    };
    let from = claims["iss"].as_str().unwrap_or_default();
    if !audience || from.trim_end_matches('/') != issuer.trim_end_matches('/') {
        return Err("the sign-in reply was meant for another app");
    }
    if claims["nonce"] != nonce {
        return Err("the sign-in reply belongs to another sign-in");
    }
    if claims["exp"].as_u64().unwrap_or(0) + CLOCK_SKEW <= now() {
        return Err("the sign-in reply has expired; check this computer's clock");
    }
    if claims["sub"].as_str().is_none_or(str::is_empty) {
        return Err(unreadable);
    }
    Ok(claims)
}

async fn answer(stream: &mut TcpStream, status: &str, text: &str) {
    let page = format!("<!doctype html><meta charset=utf-8><title>Ren</title><p>{text}</p>");
    let reply = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{page}",
        page.len()
    );
    let _ = stream.write_all(reply.as_bytes()).await;
    let _ = stream.shutdown().await;
}

async fn asked(stream: &mut TcpStream) -> Option<Callback> {
    let mut read = Vec::new();
    while !read.windows(4).any(|end| end == b"\r\n\r\n") {
        let mut chunk = [0; 2048];
        let count = stream.read(&mut chunk).await.ok()?;
        if count == 0 || read.len() + count > MAX_REQUEST {
            return None;
        }
        read.extend_from_slice(&chunk[..count]);
    }
    let request = String::from_utf8_lossy(&read);
    let target = request.strip_prefix("GET ")?.split(' ').next()?;
    let url = Url::parse("http://127.0.0.1/").ok()?.join(target).ok()?;
    if url.path() != CALLBACK {
        return None;
    }
    let mut callback = Callback::default();
    for (name, value) in url.query_pairs() {
        let field = match name.as_ref() {
            "code" => &mut callback.code,
            "state" => &mut callback.state,
            "client_id" => &mut callback.client,
            "error" => &mut callback.error,
            _ => continue,
        };
        *field = Some(value.into_owned());
    }
    Some(callback)
}

async fn returned(listener: &TcpListener, state: &str) -> Result<Callback, String> {
    loop {
        let (mut stream, _) = listener.accept().await.map_err(|error| error.to_string())?;
        let asked = time::timeout(VISIT_TIME, asked(&mut stream)).await;
        let Some(callback) = asked.ok().flatten() else {
            answer(&mut stream, "404 Not Found", "Nothing here.").await;
            continue;
        };
        if callback.state.as_deref() != Some(state) {
            answer(
                &mut stream,
                "400 Bad Request",
                "This sign-in link is old. Start again from Ren.",
            )
            .await;
            continue;
        }
        let text = if callback.error.is_some() {
            "ChatGPT was not connected. You can close this tab."
        } else {
            "Go back to Ren to finish. You can close this tab."
        };
        answer(&mut stream, "200 OK", text).await;
        return Ok(callback);
    }
}

fn test_server() -> Option<(Endpoint, Endpoint)> {
    let base = Endpoint::try_from(std::env::var(TEST_SERVER).ok()?).ok()?;
    let api = Endpoint::try_from(base.join("v1")).ok()?;
    base.is_loopback().then_some((base, api))
}

impl ChatGpt {
    pub(crate) fn new(client: Client) -> Result<Self, &'static str> {
        let (issuer, api) = match test_server() {
            Some(test) => test,
            None => (
                Endpoint::try_from(ISSUER.to_owned())?,
                Endpoint::try_from(API.to_owned())?,
            ),
        };
        Ok(Self::at(
            client,
            credential::PROGRAM.to_owned(),
            issuer,
            api,
        ))
    }

    pub(crate) fn at(client: Client, keyring: String, issuer: Endpoint, api: Endpoint) -> Self {
        Self {
            client,
            keyring,
            issuer,
            api,
            saved: Mutex::default(),
        }
    }

    pub(crate) fn api(&self) -> &Endpoint {
        &self.api
    }

    async fn load(&self) -> Result<Saved, CredentialError> {
        let found = credential::lookup(&self.keyring, &self.issuer).await?;
        Ok(found
            .and_then(|text| serde_json::from_str(text.expose()).ok())
            .unwrap_or_default())
    }

    async fn store(&self, saved: &Saved) -> Result<(), CredentialError> {
        let text = serde_json::to_string(saved)
            .map_err(|error| CredentialError::Keyring(error.to_string()))?;
        credential::store(&self.keyring, &self.issuer, &Secret::new(text)).await
    }

    fn view(&self, saved: &Saved) -> PlanView {
        PlanView {
            access: HostedProvider {
                endpoint: self.api.clone(),
                server: ServerKind::Chatgpt,
                api_key_env: None,
                stored_key: false,
            },
            signed_in: saved.refresh.is_some(),
            account: saved.account.clone(),
        }
    }

    pub(crate) async fn status(&self) -> Result<PlanView, String> {
        let mut held = self.saved.lock().await;
        let saved = match held.take() {
            Some(saved) => saved,
            None => self.load().await.map_err(|error| error.to_string())?,
        };
        Ok(self.view(held.insert(saved)))
    }

    pub(crate) async fn token(&self) -> Result<Secret, ModelError> {
        let mut held = self.saved.lock().await;
        let mut saved = match held.take() {
            Some(saved) if saved.refresh.is_some() => saved,
            _ => self
                .load()
                .await
                .map_err(|error| ModelError::Terminal(error.to_string()))?,
        };
        let mut retried = false;
        loop {
            if let Some(access) = &saved.access
                && now() + EARLY < saved.expires_at
            {
                let access = Secret::new(access.clone());
                *held = Some(saved);
                return Ok(access);
            }
            let (Some(client), Some(refresh)) = (saved.client.clone(), saved.refresh.clone())
            else {
                return Err(ModelError::Terminal(SIGN_IN_AGAIN.to_owned()));
            };
            let fields = [
                ("grant_type", "refresh_token"),
                ("client_id", client.as_str()),
                ("refresh_token", refresh.as_str()),
                ("resource", self.api.url().as_str()),
            ];
            match self.exchange(&fields).await {
                Ok(tokens) => {
                    saved.expires_at = now() + tokens.expires_in.max(EARLY + 1);
                    saved.access = Some(tokens.access_token);
                    saved.refresh = Some(tokens.refresh_token);
                    if let Err(error) = self.store(&saved).await {
                        tracing::warn!(%error, "could not save the renewed ChatGPT sign-in");
                    }
                }
                Err(Refused::Ended) => {
                    let stored = self.load().await.unwrap_or_default();
                    if !retried && stored.refresh.is_some() && stored.refresh != Some(refresh) {
                        retried = true;
                        saved = stored;
                        continue;
                    }
                    (saved.access, saved.refresh) = (None, None);
                    if let Err(error) = self.store(&saved).await {
                        tracing::warn!(%error, "could not clear the ended ChatGPT sign-in");
                    }
                    return Err(ModelError::Terminal(SIGN_IN_AGAIN.to_owned()));
                }
                Err(Refused::Other(error)) => {
                    *held = Some(saved);
                    return Err(error);
                }
            }
        }
    }

    pub(crate) async fn refused(&self, token: &Secret) {
        if let Some(saved) = self.saved.lock().await.as_mut()
            && saved.access.as_deref() == Some(token.expose())
        {
            saved.expires_at = 0;
        }
    }

    pub(crate) async fn sign_in(&self, show: impl AsyncFnOnce(String)) -> Result<PlanView, String> {
        time::timeout(SIGN_IN_TIME, self.signing_in(show))
            .await
            .map_err(|_| "nobody finished the sign-in within 10 minutes; try again".to_owned())?
    }

    async fn signing_in(&self, show: impl AsyncFnOnce(String)) -> Result<PlanView, String> {
        let mut saved = self.load().await.map_err(|error| error.to_string())?;
        if saved.host.is_empty() {
            saved.host = format!("urn:uuid:{}", uuid::Uuid::now_v7());
            self.store(&saved)
                .await
                .map_err(|error| error.to_string())?;
        }
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|error| format!("cannot wait for the sign-in: {error}"))?;
        let port = listener
            .local_addr()
            .map_err(|error| error.to_string())?
            .port();
        let back = format!("http://127.0.0.1:{port}{CALLBACK}");
        let (state, nonce, verifier) = (random()?, random()?, random()?);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier));
        let mut fields = vec![
            ("client_id", saved.client.as_deref().unwrap_or(NEW_CLIENT)),
            ("ext_agent_host_id", &saved.host),
            ("response_type", "code"),
            ("redirect_uri", &back),
            ("scope", SCOPE),
            ("resource", self.api.url().as_str()),
            ("state", &state),
            ("nonce", &nonce),
            ("code_challenge_method", "S256"),
            ("code_challenge", &challenge),
        ];
        if saved.client.is_none() {
            fields.push(("agent_name_hint", "Ren"));
        }
        let address = self.issuer.join("api/accounts/authorize");
        show(format!("{address}?{}", encoded(&fields))).await;

        let callback = returned(&listener, &state).await?;
        match callback.error.as_deref() {
            None => {}
            Some("access_denied") => return Err("the ChatGPT sign-in was declined".to_owned()),
            Some(_) => return Err("ChatGPT refused the sign-in; try again".to_owned()),
        }
        let client = match (&saved.client, callback.client) {
            (Some(known), Some(sent)) if *known != sent => {
                return Err("the sign-in reply was meant for another app".to_owned());
            }
            (Some(known), _) => known.clone(),
            (None, Some(sent)) => sent,
            (None, None) => return Err("ChatGPT did not register Ren; try again".to_owned()),
        };
        let code = callback.code.ok_or("ChatGPT sent no sign-in code")?;
        let tokens = self
            .exchange(&[
                ("grant_type", "authorization_code"),
                ("client_id", &client),
                ("code", &code),
                ("code_verifier", &verifier),
                ("redirect_uri", &back),
                ("resource", self.api.url().as_str()),
            ])
            .await
            .map_err(|refused| match refused {
                Refused::Ended => "the sign-in code was refused; try again".to_owned(),
                Refused::Other(error) => error.to_string(),
            })?;
        let id = tokens.id_token.as_deref().unwrap_or_default();
        let keys = self.keys().await.map_err(|error| error.to_string())?;
        let claims = claims(id, &keys, self.issuer.url().as_str(), &client, &nonce)?;
        let scope = tokens.scope.as_deref().unwrap_or_default();
        if !scope.split(' ').any(|granted| granted == PLAN_USE) {
            return Err(
                "this ChatGPT account did not allow Ren to use its plan; nothing was saved"
                    .to_owned(),
            );
        }
        let text = |name: &str| claims[name].as_str().map(str::to_owned);
        let saved = Saved {
            host: saved.host,
            client: Some(client),
            subject: text("sub"),
            account: text("email").or_else(|| text("name")),
            access: Some(tokens.access_token),
            refresh: Some(tokens.refresh_token),
            expires_at: now() + tokens.expires_in,
        };
        let mut held = self.saved.lock().await;
        self.store(&saved)
            .await
            .map_err(|error| error.to_string())?;
        Ok(self.view(held.insert(saved)))
    }

    pub(crate) async fn sign_out(&self) -> Result<bool, String> {
        let mut held = self.saved.lock().await;
        let mut saved = match held.take() {
            Some(saved) => saved,
            None => self.load().await.map_err(|error| error.to_string())?,
        };
        saved.access = None;
        let refresh = saved.refresh.take();
        saved.account = None;
        saved.subject = None;
        self.store(&saved)
            .await
            .map_err(|error| error.to_string())?;
        let (Some(refresh), Some(client)) = (refresh, saved.client.as_deref()) else {
            return Ok(true);
        };
        let body = encoded(&[
            ("token", &refresh),
            ("token_type_hint", "refresh_token"),
            ("client_id", client),
        ]);
        let address = self.issuer.join("api/accounts/oauth/revoke");
        Ok(matches!(
            self.post(address, body).await,
            Ok((StatusCode::OK, _))
        ))
    }

    async fn post(&self, address: String, body: String) -> Result<(StatusCode, Vec<u8>), String> {
        let call = self
            .client
            .post(address)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(body);
        self.read(call.send()).await
    }

    async fn read(
        &self,
        sending: impl Future<Output = Result<reqwest::Response, reqwest::Error>>,
    ) -> Result<(StatusCode, Vec<u8>), String> {
        let lost = |error: reqwest::Error| match error.is_connect() {
            true => "cannot connect to ChatGPT".to_owned(),
            false => "lost the connection to ChatGPT".to_owned(),
        };
        let reading = async {
            let mut reply = sending.await.map_err(lost)?;
            let mut body = Vec::new();
            while let Some(chunk) = reply.chunk().await.map_err(lost)? {
                if body.len() + chunk.len() > MAX_REPLY {
                    return Err("ChatGPT sent too much".to_owned());
                }
                body.extend_from_slice(&chunk);
            }
            Ok((reply.status(), body))
        };
        time::timeout(CALL_TIME, reading)
            .await
            .map_err(|_| "ChatGPT did not answer in 30 seconds".to_owned())?
    }

    async fn exchange(&self, fields: &[(&str, &str)]) -> Result<Tokens, Refused> {
        let address = self.issuer.join("api/accounts/oauth/token");
        let transient = |message: String| Refused::Other(ModelError::transient(message));
        let (status, body) = self
            .post(address, encoded(fields))
            .await
            .map_err(transient)?;
        if status.is_success() {
            return serde_json::from_slice(&body)
                .map_err(|_| transient("ChatGPT sent an unreadable sign-in reply".to_owned()));
        }
        let said: Value = serde_json::from_slice(&body).unwrap_or_default();
        let code = [&said["error"]["code"], &said["error"], &said["code"]]
            .into_iter()
            .find_map(Value::as_str)
            .unwrap_or_default();
        if ENDED.contains(&code) {
            return Err(Refused::Ended);
        }
        let message = format!("ChatGPT refused the sign-in (HTTP {status})");
        Err(
            match status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
                true => transient(message),
                false => Refused::Other(ModelError::Terminal(message)),
            },
        )
    }

    async fn keys(&self) -> Result<Value, String> {
        let address = self.issuer.join(".well-known/jwks.json");
        let (status, body) = self.read(self.client.get(address).send()).await?;
        if !status.is_success() {
            return Err(format!("ChatGPT did not send its keys (HTTP {status})"));
        }
        serde_json::from_slice(&body).map_err(|_| "ChatGPT sent unreadable keys".to_owned())
    }
}

#[cfg(test)]
mod tests;
