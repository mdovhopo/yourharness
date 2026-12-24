//! A small, synchronous Slack Web API client: the calls a bot makes, `ok: false` as errors,
//! and HTTP 429 waited out per method (`Retry-After`), so a burst of `chat.update`s from one
//! thread doesn't hold up another's `chat.postMessage`.
//!
//! Every call blocks its caller: call from a worker thread, never the UI's.

use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::event::FileRef;
use crate::redact::{Secret, redact};

pub const DEFAULT_BASE_URL: &str = "https://slack.com/api/";

/// How many times a call that was rate limited is tried again before it gives up.
const RATE_LIMIT_RETRIES: u32 = 3;
/// The longest `Retry-After` waited out in a call; longer comes back as `RateLimited`.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(120);

pub enum SlackError {
    /// Slack answered `ok: false` (`error` is its code: `channel_not_found`, `invalid_auth`…).
    Api { method: String, error: String, response: Value },
    /// Still rate limited after the retries (or asked to wait longer than we would).
    RateLimited { method: String, retry_after: Duration },
    /// An HTTP status that isn't Slack's JSON (a proxy, an outage).
    Http { method: String, status: u16, body: String },
    /// The request didn't get through: DNS, TLS, a timeout.
    Transport { method: String, message: String },
    /// The answer isn't the JSON expected.
    Decode { method: String, message: String },
}

/// Slack's codes for a token that won't ever work again.
const AUTH_CODES: &[&str] = &["invalid_auth", "not_authed", "token_revoked", "token_expired", "account_inactive", "not_allowed_token_type"];

/// Whether an error's text (`auth.test: invalid_auth`) says the token itself is refused.
pub fn refuses_token(error: &str) -> bool {
    error.rsplit(": ").next().is_some_and(|c| AUTH_CODES.contains(&c.trim()))
}

impl SlackError {
    /// Slack's error code for `ok: false` answers.
    pub fn code(&self) -> Option<&str> {
        match self {
            SlackError::Api { error, .. } => Some(error),
            SlackError::RateLimited { .. } => Some("ratelimited"),
            _ => None,
        }
    }

    /// Retrying with this token won't ever help.
    pub fn is_auth(&self) -> bool {
        self.code().is_some_and(|c| AUTH_CODES.contains(&c))
    }
}

impl fmt::Display for SlackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            SlackError::Api { method, error, .. } => format!("{method}: {error}"),
            SlackError::RateLimited { method, retry_after } => {
                format!("{method}: rate limited, retry after {} s", retry_after.as_secs())
            }
            SlackError::Http { method, status, body } => {
                let body: String = body.chars().take(200).collect();
                format!("{method}: HTTP {status}: {body}")
            }
            SlackError::Transport { method, message } => format!("{method}: {message}"),
            SlackError::Decode { method, message } => format!("{method}: unexpected answer: {message}"),
        };
        f.write_str(&redact(&text))
    }
}

/// As `Display`: redacted, so `{:?}` in a log is as safe as `{}`.
impl fmt::Debug for SlackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SlackError({self})")
    }
}

impl std::error::Error for SlackError {}

pub type Result<T> = std::result::Result<T, SlackError>;

/// A request's arguments: JSON for Slack's write methods, a form for the rest (Slack's read
/// methods, `conversations.replies` and `users.info`, don't take JSON bodies).
#[derive(Clone)]
pub enum Args<'a> {
    Json(Value),
    Form(&'a [(&'a str, &'a str)]),
}

/// Per-method waits: until a `Retry-After` passes, and an optional spacing between calls.
#[derive(Default)]
struct Limiter {
    next: Mutex<HashMap<String, Instant>>,
    spacing: Mutex<HashMap<String, Duration>>,
}

impl Limiter {
    /// Waits for `method`'s turn, then takes it.
    fn wait(&self, method: &str) {
        loop {
            let now = Instant::now();
            let until = {
                let mut next = self.next.lock().unwrap();
                match next.get(method) {
                    Some(&until) if until > now => until,
                    _ => {
                        if let Some(&gap) = self.spacing.lock().unwrap().get(method) {
                            next.insert(method.to_string(), now + gap);
                        }
                        return;
                    }
                }
            };
            std::thread::sleep(until - now);
        }
    }

    fn hold(&self, method: &str, for_: Duration) {
        let until = Instant::now() + for_;
        let mut next = self.next.lock().unwrap();
        let e = next.entry(method.to_string()).or_insert(until);
        if *e < until {
            *e = until;
        }
    }
}

/// An agent session's state, as Slack shows it (`agents.sessions.setStatus`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionStatus {
    Active,
    Processing,
    Suspended,
    Closed,
}

impl SessionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            SessionStatus::Active => "active",
            SessionStatus::Processing => "processing",
            SessionStatus::Suspended => "suspended",
            SessionStatus::Closed => "closed",
        }
    }

    /// The older `assistant.threads.setStatus` takes a line of text; empty clears it.
    fn assistant_text(self) -> &'static str {
        match self {
            SessionStatus::Processing => "is working…",
            SessionStatus::Suspended => "is waiting for you…",
            SessionStatus::Active | SessionStatus::Closed => "",
        }
    }
}

/// Which method set a session status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusApi {
    /// `agents.sessions.setStatus`.
    AgentSessions,
    /// `assistant.threads.setStatus`, where agent sessions aren't available.
    AssistantThreads,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct AuthTest {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub team: String,
    #[serde(default)]
    pub user: String,
    pub team_id: String,
    pub user_id: String,
    #[serde(default)]
    pub bot_id: Option<String>,
}

/// Where a message went.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Posted {
    pub channel: String,
    pub ts: String,
}

/// Who a stream in a channel is for (Slack wants it outside DMs).
#[derive(Clone, Debug)]
pub struct Recipient {
    pub user_id: String,
    pub team_id: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HistoryMessage {
    pub ts: String,
    pub thread_ts: Option<String>,
    pub user: Option<String>,
    pub bot_id: Option<String>,
    pub subtype: Option<String>,
    pub text: String,
    pub files: Vec<FileRef>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Replies {
    pub messages: Vec<HistoryMessage>,
    /// Pass back for the next page; `None` on the last.
    pub next_cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserInfo {
    pub id: String,
    pub name: String,
    pub real_name: Option<String>,
    pub display_name: Option<String>,
    pub is_bot: bool,
    pub deleted: bool,
    pub tz: Option<String>,
}

pub struct WebClient {
    token: Secret,
    base: String,
    agent: ureq::Agent,
    limiter: Limiter,
    /// 0: not tried yet, 1: agent sessions, 2: assistant threads.
    status_api: AtomicU8,
    /// The token's scopes, as Slack's last answer said (`x-oauth-scopes`).
    scopes: std::sync::Mutex<Option<String>>,
}

impl fmt::Debug for WebClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebClient").field("token", &self.token).field("base", &self.base).finish()
    }
}

impl WebClient {
    /// A client for `https://slack.com/api/` with a bot (`xoxb-`) or app (`xapp-`) token.
    pub fn new(token: impl Into<Secret>) -> Self {
        Self::with_base_url(token, DEFAULT_BASE_URL)
    }

    /// A client for another base (the fake Slack in tests), ending in `/` or not.
    pub fn with_base_url(token: impl Into<Secret>, base: &str) -> Self {
        let mut base = base.to_string();
        if !base.ends_with('/') {
            base.push('/');
        }
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::NativeTls)
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .build();
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .tls_config(tls)
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_global(Some(Duration::from_secs(30)))
            .user_agent(concat!("YourHarness-yh-channels/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        Self { token: token.into(), base, agent, limiter: Limiter::default(), status_api: AtomicU8::new(0), scopes: Default::default() }
    }

    /// Spaces calls to `method` at least `gap` apart (on top of any `Retry-After`).
    pub fn set_min_interval(&self, method: &str, gap: Duration) {
        self.limiter.spacing.lock().unwrap().insert(method.to_string(), gap);
    }

    /// Calls `method` and returns Slack's whole answer, `ok: true` checked.
    pub fn call(&self, method: &str, args: Args<'_>) -> Result<Value> {
        let url = format!("{}{method}", self.base);
        let auth = format!("Bearer {}", self.token.expose());
        let (content_type, body) = match &args {
            Args::Json(v) => ("application/json; charset=utf-8", v.to_string()),
            Args::Form(pairs) => ("application/x-www-form-urlencoded", form_encode(pairs)),
        };
        let mut tries = 0;
        loop {
            self.limiter.wait(method);
            // Setup's calls (`oauth.v2.access`, `tooling.tokens.rotate`) carry their own
            // credentials in the form and no bearer token.
            let mut request = self.agent.post(&url).header("Content-Type", content_type);
            if !self.token.expose().is_empty() {
                request = request.header("Authorization", &auth);
            }
            let response = request.send(body.as_str());
            let mut response = match response {
                Ok(r) => r,
                Err(e) => return Err(SlackError::Transport { method: method.into(), message: e.to_string() }),
            };
            let status = response.status().as_u16();
            let retry_after = response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok())
                .map(Duration::from_secs);
            if let Some(scopes) = response.headers().get("x-oauth-scopes").and_then(|v| v.to_str().ok()) {
                *self.scopes.lock().unwrap() = Some(scopes.to_string());
            }
            let text = response
                .body_mut()
                .read_to_string()
                .map_err(|e| SlackError::Transport { method: method.into(), message: e.to_string() })?;
            let parsed: Option<Value> = serde_json::from_str(&text).ok();
            let limited =
                status == 429 || parsed.as_ref().and_then(|v| v.get("error")).and_then(Value::as_str) == Some("ratelimited");
            if limited {
                let wait = retry_after.unwrap_or(Duration::from_secs(1));
                self.limiter.hold(method, wait);
                if tries >= RATE_LIMIT_RETRIES || wait > MAX_RETRY_AFTER {
                    return Err(SlackError::RateLimited { method: method.into(), retry_after: wait });
                }
                tries += 1;
                continue;
            }
            let Some(value) = parsed else {
                return Err(if (200..300).contains(&status) {
                    SlackError::Decode { method: method.into(), message: text.chars().take(200).collect() }
                } else {
                    SlackError::Http { method: method.into(), status, body: text }
                });
            };
            if value.get("ok").and_then(Value::as_bool) == Some(true) {
                return Ok(value);
            }
            let error = value.get("error").and_then(Value::as_str).unwrap_or("unknown_error").to_string();
            return Err(SlackError::Api { method: method.into(), error, response: value });
        }
    }

    fn call_as<T: for<'de> Deserialize<'de>>(&self, method: &str, args: Args<'_>) -> Result<T> {
        let value = self.call(method, args)?;
        serde_json::from_value(value).map_err(|e| SlackError::Decode { method: method.into(), message: e.to_string() })
    }

    /// The token's scopes, as the last call's answer said; `None` before any call, or where the
    /// server doesn't say (the fake Slack).
    pub fn scopes(&self) -> Option<Vec<String>> {
        self.scopes.lock().unwrap().as_deref().map(|s| s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect())
    }

    /// Who the token is: the bot's user ID (`user_id`) and team.
    pub fn auth_test(&self) -> Result<AuthTest> {
        self.call_as("auth.test", Args::Form(&[]))
    }

    /// Socket Mode's WebSocket URL (one use each); needs an app-level `xapp-` token.
    pub fn apps_connections_open(&self) -> Result<String> {
        let v = self.call("apps.connections.open", Args::Form(&[]))?;
        v.get("url").and_then(Value::as_str).map(str::to_string).ok_or_else(|| SlackError::Decode {
            method: "apps.connections.open".into(),
            message: "no url".into(),
        })
    }

    /// Posts `text` (the notification and fallback text when `blocks` are given), in a thread
    /// when `thread_ts` is set.
    pub fn post_message(&self, channel: &str, text: &str, blocks: Option<&Value>, thread_ts: Option<&str>) -> Result<Posted> {
        let mut args = json!({"channel": channel, "text": text});
        if let Some(blocks) = blocks {
            args["blocks"] = blocks.clone();
        }
        if let Some(ts) = thread_ts {
            args["thread_ts"] = ts.into();
        }
        self.call_as("chat.postMessage", Args::Json(args))
    }

    pub fn update_message(&self, channel: &str, ts: &str, text: &str, blocks: Option<&Value>) -> Result<Posted> {
        let mut args = json!({"channel": channel, "ts": ts, "text": text});
        if let Some(blocks) = blocks {
            args["blocks"] = blocks.clone();
        }
        self.call_as("chat.update", Args::Json(args))
    }

    /// Reacts with `name` (no colons: `eyes`). Already there counts as done.
    pub fn add_reaction(&self, channel: &str, ts: &str, name: &str) -> Result<()> {
        let name = name.trim_matches(':');
        match self.call("reactions.add", Args::Json(json!({"channel": channel, "timestamp": ts, "name": name}))) {
            Ok(_) => Ok(()),
            Err(e) if e.code() == Some("already_reacted") => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Starts a streamed reply in `thread_ts` (required outside Slack's own session channels),
    /// with its first `markdown_text`. In a channel Slack wants the `recipient`.
    pub fn start_stream(
        &self,
        channel: &str,
        thread_ts: &str,
        markdown_text: Option<&str>,
        recipient: Option<&Recipient>,
    ) -> Result<Posted> {
        let mut args = json!({"channel": channel, "thread_ts": thread_ts});
        if let Some(text) = markdown_text {
            args["markdown_text"] = text.into();
        }
        if let Some(r) = recipient {
            args["recipient_user_id"] = r.user_id.as_str().into();
            args["recipient_team_id"] = r.team_id.as_str().into();
        }
        let v = self.call("chat.startStream", Args::Json(args))?;
        Ok(Posted {
            channel: v.get("channel").and_then(Value::as_str).unwrap_or(channel).to_string(),
            ts: v.get("ts").and_then(Value::as_str).unwrap_or_default().to_string(),
        })
    }

    /// Adds `markdown_text` to the stream `ts` (12,000 characters in all, across the stream).
    pub fn append_stream(&self, channel: &str, ts: &str, markdown_text: &str) -> Result<()> {
        self.call("chat.appendStream", Args::Json(json!({"channel": channel, "ts": ts, "markdown_text": markdown_text})))
            .map(drop)
    }

    /// Ends the stream `ts`, with its last text and blocks; `session_status` is where the
    /// agent session goes (Slack's default: `active`; `processing` to roll to a new stream).
    pub fn stop_stream(
        &self,
        channel: &str,
        ts: &str,
        markdown_text: Option<&str>,
        blocks: Option<&Value>,
        session_status: Option<SessionStatus>,
    ) -> Result<()> {
        let mut args = json!({"channel": channel, "ts": ts});
        if let Some(text) = markdown_text {
            args["markdown_text"] = text.into();
        }
        if let Some(blocks) = blocks {
            args["blocks"] = blocks.clone();
        }
        if let Some(s) = session_status {
            args["session_status"] = s.as_str().into();
        }
        self.call("chat.stopStream", Args::Json(args)).map(drop)
    }

    /// Sets the agent session's status for a thread: `agents.sessions.setStatus`, else (a
    /// workspace without agent sessions) `assistant.threads.setStatus` with a line of text.
    /// Which one worked is remembered.
    pub fn set_session_status(&self, channel: &str, thread_ts: &str, status: SessionStatus) -> Result<StatusApi> {
        if self.status_api.load(Ordering::Relaxed) != 2 {
            let args = json!({"channel_id": channel, "thread_ts": thread_ts, "status": status.as_str()});
            match self.call("agents.sessions.setStatus", Args::Json(args)) {
                Ok(_) => {
                    self.status_api.store(1, Ordering::Relaxed);
                    return Ok(StatusApi::AgentSessions);
                }
                Err(e) if e.is_auth() || matches!(e, SlackError::RateLimited { .. } | SlackError::Transport { .. }) => {
                    return Err(e);
                }
                Err(e) if matches!(e.code(), Some("channel_not_found" | "not_authorized" | "thread_ts_required")) => {
                    return Err(e);
                }
                Err(e) => {
                    // Fall back below; stay there if the method isn't on this workspace at all.
                    if matches!(e.code(), Some("unknown_method" | "feature_disabled" | "method_deprecated")) {
                        self.status_api.store(2, Ordering::Relaxed);
                    }
                }
            }
        }
        let args = json!({"channel_id": channel, "thread_ts": thread_ts, "status": status.assistant_text()});
        self.call("assistant.threads.setStatus", Args::Json(args))?;
        Ok(StatusApi::AssistantThreads)
    }

    /// A thread's messages, its root first: up to `limit` a page, from `cursor` on.
    pub fn conversations_replies(&self, channel: &str, ts: &str, limit: u32, cursor: Option<&str>) -> Result<Replies> {
        let limit = limit.to_string();
        let mut args: Vec<(&str, &str)> = vec![("channel", channel), ("ts", ts), ("limit", &limit)];
        if let Some(c) = cursor {
            args.push(("cursor", c));
        }
        let v = self.call("conversations.replies", Args::Form(&args))?;
        let messages = v
            .get("messages")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(history_message).collect())
            .unwrap_or_default();
        let next_cursor = v
            .pointer("/response_metadata/next_cursor")
            .and_then(Value::as_str)
            .filter(|c| !c.is_empty())
            .map(str::to_string);
        Ok(Replies { messages, next_cursor })
    }

    pub fn users_info(&self, user: &str) -> Result<UserInfo> {
        let v = self.call("users.info", Args::Form(&[("user", user)]))?;
        let u = v.get("user").ok_or_else(|| SlackError::Decode { method: "users.info".into(), message: "no user".into() })?;
        let s = |p: &str| u.pointer(p).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
        Ok(UserInfo {
            id: s("/id").unwrap_or_else(|| user.to_string()),
            name: s("/name").unwrap_or_default(),
            real_name: s("/real_name").or_else(|| s("/profile/real_name")),
            display_name: s("/profile/display_name"),
            is_bot: u.get("is_bot").and_then(Value::as_bool).unwrap_or(false),
            deleted: u.get("deleted").and_then(Value::as_bool).unwrap_or(false),
            tz: s("/tz"),
        })
    }
}

fn history_message(m: &Value) -> Option<HistoryMessage> {
    let s = |k: &str| m.get(k).and_then(Value::as_str).map(str::to_string);
    Some(HistoryMessage {
        ts: s("ts")?,
        thread_ts: s("thread_ts"),
        user: s("user"),
        bot_id: s("bot_id"),
        subtype: s("subtype"),
        text: s("text").unwrap_or_default(),
        files: crate::slack::normalize::files(m),
    })
}

fn form_encode(pairs: &[(&str, &str)]) -> String {
    let mut out = String::new();
    for (i, (k, v)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        percent_encode(k, &mut out);
        out.push('=');
        percent_encode(v, &mut out);
    }
    out
}

fn percent_encode(s: &str, out: &mut String) {
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_encoding() {
        assert_eq!(form_encode(&[("a", "b c"), ("ts", "1.2"), ("x", "é&=")]), "a=b+c&ts=1.2&x=%C3%A9%26%3D");
    }

    #[test]
    fn errors_are_redacted() {
        let e = SlackError::Transport { method: "auth.test".into(), message: "bad header Bearer xoxb-1-2-sekrit".into() };
        assert_eq!(e.to_string(), "auth.test: bad header Bearer xoxb-[redacted]");
        let e = SlackError::Http { method: "m".into(), status: 500, body: "token=xapp-1-A-zzz".into() };
        assert!(!e.to_string().contains("zzz"));
        let c = WebClient::new("xoxb-9-9-hidden");
        assert!(!format!("{c:?}").contains("hidden"));
    }
}

#[cfg(test)]
mod live {
    /// The system's TLS and roots reach Slack, and its JSON comes back: a made-up token is
    /// refused as `invalid_auth`. Network: `cargo test -p yh-channels -- --ignored`.
    #[test]
    #[ignore]
    fn tls_reaches_slack_api() {
        let web = super::WebClient::new("xoxb-0-0-not-a-token");
        let e = web.call("api.test", super::Args::Form(&[("hello", "yh")])).unwrap_err();
        assert_eq!(e.code(), Some("invalid_auth"), "{e}");
    }
}
