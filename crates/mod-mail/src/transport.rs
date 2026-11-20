//! The mail transport behind a trait (ADR 0022 §5): Resend in production, [`FakeTransport`] in tests.
//!
//! Semantics ported from `shared/resend_client.py`:
//! * a send (POST) is NEVER retried — a retry could deliver a second real mail;
//! * a definitive 4xx (not 429) = [`SendError::Failed`] → the caller marks the ledger `failed`;
//! * anything ambiguous (timeout, network, 429, 5xx, unparseable 2xx, 2xx without id) = [`SendError::Unknown`]
//!   → the caller leaves the claim `pending` and never resends;
//! * a read (GET /emails/{id}) may retry once, short and bounded.
//!
//! Cloudflare in front of api.resend.com answers a default library User-Agent with `403 error code: 1010`,
//! which reads like a dead key — every request sets a real User-Agent.

use base64::Engine;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

/// One file part. `content_id` = inline (the HTML refers to it as `cid:<id>`); `None` = a real attachment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutAttachment {
    pub filename: String,
    pub content: Vec<u8>,
    pub content_id: Option<String>,
}

/// One outgoing mail, fully rendered.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OutMail {
    pub from: String,
    pub to: String,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub reply_to: Option<String>,
    pub subject: String,
    pub text: String,
    pub html: Option<String>,
    pub attachments: Vec<OutAttachment>,
    /// Extra headers, e.g. `In-Reply-To` / `References`.
    pub headers: Vec<(String, String)>,
}

/// Why a send did not produce a provider id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendError {
    /// Definitive: the mail did not go out (4xx). Ledger → `failed`.
    Failed(String),
    /// The mail MAY have gone out. Ledger stays `pending` (claimed); never retried.
    Unknown(String),
}
impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SendError::Failed(m) => write!(f, "send failed: {m}"),
            SendError::Unknown(m) => write!(f, "outcome unknown: {m}"),
        }
    }
}
impl std::error::Error for SendError {}

/// The transport. `send` returns the provider's message id; `retrieve` one message's current state
/// (`{last_event, subject, …}`), read-only.
pub trait Transport: Send + Sync {
    fn send(&self, mail: &OutMail) -> Result<String, SendError>;
    fn retrieve(&self, message_id: &str) -> Result<Value, String>;
}

/// The only ids we build a request path from (no traversal, no query injection).
pub static MESSAGE_ID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_.:-]{0,127}$").unwrap());

/// The Resend JSON body for one mail (`attachments[].content` base64, `content_id` for inline parts).
pub fn resend_body(m: &OutMail) -> Value {
    let mut b = json!({"from": m.from, "to": [m.to], "subject": m.subject, "text": m.text});
    if !m.cc.is_empty() {
        b["cc"] = json!(m.cc);
    }
    if !m.bcc.is_empty() {
        b["bcc"] = json!(m.bcc);
    }
    if let Some(r) = m.reply_to.as_deref().filter(|s| !s.is_empty()) {
        b["reply_to"] = json!(r);
    }
    if let Some(h) = &m.html {
        b["html"] = json!(h);
    }
    if !m.attachments.is_empty() {
        b["attachments"] = Value::Array(
            m.attachments
                .iter()
                .map(|a| {
                    let mut o = json!({"filename": a.filename, "content": base64::engine::general_purpose::STANDARD.encode(&a.content)});
                    if let Some(cid) = &a.content_id {
                        o["content_id"] = json!(cid);
                    }
                    o
                })
                .collect(),
        );
    }
    if !m.headers.is_empty() {
        b["headers"] = Value::Object(m.headers.iter().map(|(k, v)| (k.clone(), json!(v))).collect());
    }
    b
}

/// Classify one POST outcome: `status` None = no HTTP answer at all (network error / timeout).
pub fn classify_send(status: Option<u16>, body: &str) -> Result<String, SendError> {
    let detail: String = body.chars().take(400).collect();
    match status {
        None => Err(SendError::Unknown(format!("network: {detail}"))),
        Some(s) if (200..300).contains(&s) => {
            let v: Value = serde_json::from_str(body).map_err(|_| SendError::Unknown(format!("malformed response body: {:?}", body.chars().take(200).collect::<String>())))?;
            match v.get("id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                Some(id) => Ok(id.to_string()),
                None => Err(SendError::Unknown("provider accepted the request but returned no message id".into())),
            }
        }
        Some(s) if s == 429 || (500..600).contains(&s) => Err(SendError::Unknown(format!("HTTP {s}: {detail}"))),
        Some(s) => Err(SendError::Failed(format!("HTTP {s}: {detail}"))),
    }
}

/// Resend over HTTPS. The API key is read at call time — `RESEND_API_KEY` from the environment, else the
/// `RESEND_API_KEY=` line of `env_file` (the vault `.env`) — never at construction, never logged.
pub struct ResendTransport {
    pub api_base: String,
    pub env_file: PathBuf,
}

const USER_AGENT: &str = "tower-mod-mail/0.1 (+https://zeitwerk-home.de)";
const SEND_TIMEOUT: Duration = Duration::from_secs(30);
const READ_TIMEOUT: Duration = Duration::from_secs(15);

impl Default for ResendTransport {
    fn default() -> Self {
        ResendTransport {
            api_base: std::env::var("RESEND_API_BASE").unwrap_or_else(|_| "https://api.resend.com".into()).trim_end_matches('/').to_string(),
            env_file: PathBuf::from(std::env::var("MAIL_RESEND_ENV_FILE").unwrap_or_else(|_| "/home/julian/cmd-center/.env".into())),
        }
    }
}

impl ResendTransport {
    fn key(&self) -> Result<String, String> {
        if let Ok(k) = std::env::var("RESEND_API_KEY")
            && !k.trim().is_empty()
        {
            return Ok(k.trim().to_string());
        }
        let txt = std::fs::read_to_string(&self.env_file).map_err(|_| format!("RESEND_API_KEY not found (env or {})", self.env_file.display()))?;
        txt.lines()
            .find_map(|l| l.strip_prefix("RESEND_API_KEY=").map(|k| k.trim().to_string()))
            .filter(|k| !k.is_empty())
            .ok_or_else(|| format!("RESEND_API_KEY not found (env or {})", self.env_file.display()))
    }
    fn agent(timeout: Duration) -> ureq::Agent {
        ureq::Agent::config_builder().timeout_global(Some(timeout)).http_status_as_error(false).build().into()
    }
}

impl Transport for ResendTransport {
    fn send(&self, mail: &OutMail) -> Result<String, SendError> {
        // no key = nothing left the box: a definitive failure, not an unknown
        let key = self.key().map_err(SendError::Failed)?;
        let body = resend_body(mail).to_string();
        let r = Self::agent(SEND_TIMEOUT)
            .post(&format!("{}/emails", self.api_base))
            .header("Authorization", &format!("Bearer {key}"))
            .header("User-Agent", USER_AGENT)
            .content_type("application/json")
            .send(body.as_bytes());
        match r {
            Ok(mut resp) => {
                let status = resp.status().as_u16();
                let text = resp.body_mut().read_to_string().unwrap_or_default();
                classify_send(Some(status), &text)
            }
            Err(e) => classify_send(None, &e.to_string()),
        }
    }

    fn retrieve(&self, message_id: &str) -> Result<Value, String> {
        let id = message_id.trim();
        if !MESSAGE_ID_RE.is_match(id) {
            return Err(format!("rejected an unsafe message id: {:?}", id.chars().take(40).collect::<String>()));
        }
        let key = self.key()?;
        let agent = Self::agent(READ_TIMEOUT);
        let mut last = String::new();
        for attempt in 0..2 {
            if attempt > 0 {
                std::thread::sleep(Duration::from_secs(2));
            }
            match agent.get(&format!("{}/emails/{id}", self.api_base)).header("Authorization", &format!("Bearer {key}")).header("User-Agent", USER_AGENT).call() {
                Ok(mut resp) => {
                    let s = resp.status().as_u16();
                    let text = resp.body_mut().read_to_string().unwrap_or_default();
                    if (200..300).contains(&s) {
                        return serde_json::from_str(&text).map_err(|_| format!("malformed response body: {:?}", text.chars().take(200).collect::<String>()));
                    }
                    last = format!("HTTP {s}: {}", text.chars().take(400).collect::<String>());
                    if !(s == 429 || (500..600).contains(&s)) {
                        return Err(last);
                    }
                }
                Err(e) => last = format!("network: {e}"),
            }
        }
        Err(last)
    }
}

/// Test transport: records every mail, answers from a script (default: `Ok("fake-<n>")`), never touches the
/// network. `events` maps a message id to what `retrieve` returns.
#[derive(Default)]
pub struct FakeTransport {
    pub sent: Mutex<Vec<OutMail>>,
    pub script: Mutex<VecDeque<Result<String, SendError>>>,
    pub events: Mutex<HashMap<String, Result<Value, String>>>,
    pub retrieved: Mutex<Vec<String>>,
}

impl FakeTransport {
    pub fn new() -> Self {
        Self::default()
    }
    /// Queue the outcome of the next send.
    pub fn then(&self, r: Result<String, SendError>) -> &Self {
        self.script.lock().unwrap().push_back(r);
        self
    }
    pub fn sent_count(&self) -> usize {
        self.sent.lock().unwrap().len()
    }
}

impl Transport for FakeTransport {
    fn send(&self, mail: &OutMail) -> Result<String, SendError> {
        let mut s = self.sent.lock().unwrap();
        s.push(mail.clone());
        let n = s.len();
        drop(s);
        self.script.lock().unwrap().pop_front().unwrap_or_else(|| Ok(format!("fake-{n}")))
    }
    fn retrieve(&self, message_id: &str) -> Result<Value, String> {
        self.retrieved.lock().unwrap().push(message_id.to_string());
        self.events.lock().unwrap().get(message_id).cloned().unwrap_or_else(|| Ok(json!({"id": message_id, "last_event": "sent"})))
    }
}

/// The sandbox transport (`<APP>_MAIL_FAKE=on`): accepts every mail with a unique `fake-<pid>-<n>` id and never
/// touches the network; provider reads answer `sent`. For a dev server on a DB copy only.
#[derive(Default)]
pub struct SandboxTransport {
    pub inner: FakeTransport,
}
impl Transport for SandboxTransport {
    fn send(&self, mail: &OutMail) -> Result<String, SendError> {
        self.inner.send(mail).map(|id| format!("fake-{}-{}", std::process::id(), id.trim_start_matches("fake-")))
    }
    fn retrieve(&self, message_id: &str) -> Result<Value, String> {
        self.inner.retrieve(message_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_splits_failed_unknown_ok() {
        assert_eq!(classify_send(Some(200), r#"{"id":"abc"}"#), Ok("abc".into()));
        assert!(matches!(classify_send(Some(200), r#"{"id":""}"#), Err(SendError::Unknown(_))));
        assert!(matches!(classify_send(Some(200), "not json"), Err(SendError::Unknown(_))));
        assert!(matches!(classify_send(Some(422), r#"{"message":"bad to"}"#), Err(SendError::Failed(m)) if m.contains("422")));
        assert!(matches!(classify_send(Some(403), "error code: 1010"), Err(SendError::Failed(_))));
        assert!(matches!(classify_send(Some(429), "slow down"), Err(SendError::Unknown(_))));
        assert!(matches!(classify_send(Some(502), ""), Err(SendError::Unknown(_))));
        assert!(matches!(classify_send(None, "timeout"), Err(SendError::Unknown(_))));
    }

    #[test]
    fn resend_body_shape() {
        let m = OutMail {
            from: "A <a@x.de>".into(),
            to: "b@y.de".into(),
            cc: vec!["c@y.de".into()],
            reply_to: Some("a@x.de".into()),
            subject: "S".into(),
            text: "T".into(),
            html: Some("<p>T</p>".into()),
            attachments: vec![OutAttachment { filename: "logo.png".into(), content: b"PNG".to_vec(), content_id: Some("logo.png".into()) }, OutAttachment { filename: "a.pdf".into(), content: b"PDF".to_vec(), content_id: None }],
            headers: vec![("In-Reply-To".into(), "<m@x>".into())],
            ..Default::default()
        };
        let b = resend_body(&m);
        assert_eq!(b["to"], json!(["b@y.de"]));
        assert_eq!(b["cc"], json!(["c@y.de"]));
        assert!(b.get("bcc").is_none());
        assert_eq!(b["attachments"][0], json!({"filename": "logo.png", "content": "UE5H", "content_id": "logo.png"}));
        assert!(b["attachments"][1].get("content_id").is_none());
        assert_eq!(b["headers"]["In-Reply-To"], "<m@x>");
    }

    #[test]
    fn retrieve_refuses_unsafe_ids_before_any_request() {
        // api_base points nowhere routable and no key is needed: the id check runs first
        let t = ResendTransport { api_base: "http://127.0.0.1:9".into(), env_file: "/nonexistent".into() };
        assert!(t.retrieve("../domains").unwrap_err().contains("unsafe"));
        assert!(t.retrieve("a?x=1").unwrap_err().contains("unsafe"));
    }
}
