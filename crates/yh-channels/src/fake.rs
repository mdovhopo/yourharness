//! A fake Slack on 127.0.0.1, for tests and launch-hook runs: never real Slack.
//!
//! - **Web API** on `http://127.0.0.1:<port>/api/` ([`FakeSlack::api_url`]): records every call
//!   (method, `Authorization`, the JSON or form arguments) and answers as Slack would, enough
//!   for a bot: `apps.connections.open` gives this fake's `ws://` URL, `chat.postMessage` a new
//!   `ts`, and so on. [`FakeSlack::reply_once`] scripts an answer (a 429, an `ok: false`).
//! - **Socket Mode** on `ws://127.0.0.1:<port>/link/`: says `hello`, sends the envelopes you
//!   give it, records acks, and sends `disconnect` when told. Like Slack, it stops sending to a
//!   connection it said `disconnect` on, and sends what a closed connection didn't ack again on
//!   another (or the next to open).

use std::collections::{HashMap, VecDeque};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use tungstenite::Message as WsMessage;

pub const TEAM_ID: &str = "TFAKE";
pub const BOT_USER_ID: &str = "UFAKEBOT";
pub const BOT_ID: &str = "BFAKE";
pub const APP_ID: &str = "AFAKE";
/// Who a user token (`xoxp-…`) is. Any token with `revoked` in it gets `invalid_auth`.
pub const OWNER_ID: &str = "UFAKEOWNER";

/// A Web API call the fake took.
#[derive(Clone, Debug)]
pub struct Call {
    pub method: String,
    /// The `Authorization` header as sent (the fake's tokens are made up).
    pub authorization: Option<String>,
    pub content_type: String,
    /// The JSON body, or the form's fields as strings.
    pub args: Value,
}

/// A scripted Web API answer.
#[derive(Clone, Debug)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Value,
}

impl Reply {
    pub fn ok(body: Value) -> Self {
        Self { status: 200, headers: Vec::new(), body }
    }

    pub fn error(code: &str) -> Self {
        Self::ok(json!({"ok": false, "error": code}))
    }

    /// HTTP 429 with `Retry-After: <secs>`.
    pub fn rate_limited(secs: u64) -> Self {
        Self {
            status: 429,
            headers: vec![("Retry-After".into(), secs.to_string())],
            body: json!({"ok": false, "error": "ratelimited"}),
        }
    }
}

enum Out {
    Text(String),
    Close,
}

struct Conn {
    outbox: flume::Sender<Out>,
    /// Said `hello`, not told `disconnect`, not closed: takes new envelopes.
    open: bool,
    closed: bool,
    /// Sent and not acked yet, oldest first.
    unacked: Vec<(String, String)>,
}

#[derive(Default)]
struct State {
    calls: Vec<Call>,
    scripted: HashMap<String, VecDeque<Reply>>,
    conns: Vec<Conn>,
    acks: Vec<(usize, String)>,
    /// Envelopes waiting for a connection to open.
    pending: Vec<(String, String)>,
    next_pick: usize,
}

struct Inner {
    state: Mutex<State>,
    stopping: AtomicBool,
    counter: AtomicU64,
    opens: AtomicUsize,
    ws_port: u16,
}

pub struct FakeSlack {
    inner: Arc<Inner>,
    http_port: u16,
    ws_port: u16,
}

impl FakeSlack {
    pub fn start() -> Self {
        let http = TcpListener::bind("127.0.0.1:0").expect("bind the fake Web API");
        let ws = TcpListener::bind("127.0.0.1:0").expect("bind the fake Socket Mode");
        let http_port = http.local_addr().unwrap().port();
        let ws_port = ws.local_addr().unwrap().port();
        let inner = Arc::new(Inner {
            state: Mutex::new(State::default()),
            stopping: AtomicBool::new(false),
            counter: AtomicU64::new(1),
            opens: AtomicUsize::new(0),
            ws_port,
        });
        {
            let inner = inner.clone();
            std::thread::Builder::new()
                .name("fake-slack-http".into())
                .spawn(move || {
                    for stream in http.incoming() {
                        if inner.stopping.load(Ordering::SeqCst) {
                            break;
                        }
                        let Ok(stream) = stream else { continue };
                        let inner = inner.clone();
                        std::thread::spawn(move || serve_http(&inner, stream));
                    }
                })
                .unwrap();
        }
        {
            let inner = inner.clone();
            std::thread::Builder::new()
                .name("fake-slack-ws".into())
                .spawn(move || {
                    for stream in ws.incoming() {
                        if inner.stopping.load(Ordering::SeqCst) {
                            break;
                        }
                        let Ok(stream) = stream else { continue };
                        let inner = inner.clone();
                        std::thread::spawn(move || serve_ws(&inner, stream));
                    }
                })
                .unwrap();
        }
        Self { inner, http_port, ws_port }
    }

    /// The Web API's base URL, for `WebClient::with_base_url` and `SocketClient::start`.
    pub fn api_url(&self) -> String {
        format!("http://127.0.0.1:{}/api/", self.http_port)
    }

    // ---- Web API ----

    pub fn calls(&self) -> Vec<Call> {
        self.inner.state.lock().unwrap().calls.clone()
    }

    pub fn calls_to(&self, method: &str) -> Vec<Call> {
        self.calls().into_iter().filter(|c| c.method == method).collect()
    }

    /// Waits until `method` was called `n` times; its calls.
    pub fn wait_calls(&self, method: &str, n: usize, timeout: Duration) -> Vec<Call> {
        let by = Instant::now() + timeout;
        loop {
            let calls = self.calls_to(method);
            if calls.len() >= n || Instant::now() >= by {
                return calls;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The next call to `method` gets `reply` (scripted replies queue up, in order).
    pub fn reply_once(&self, method: &str, reply: Reply) {
        self.inner.state.lock().unwrap().scripted.entry(method.to_string()).or_default().push_back(reply);
    }

    /// How many times `apps.connections.open` was called.
    pub fn connections_opened(&self) -> usize {
        self.inner.opens.load(Ordering::SeqCst)
    }

    // ---- Socket Mode ----

    /// The connections taking envelopes now, by index.
    pub fn open_connections(&self) -> Vec<usize> {
        let s = self.inner.state.lock().unwrap();
        s.conns.iter().enumerate().filter(|(_, c)| c.open).map(|(i, _)| i).collect()
    }

    /// Every connection that was ever accepted.
    pub fn connections_accepted(&self) -> usize {
        self.inner.state.lock().unwrap().conns.len()
    }

    /// Waits until `n` connections are open.
    pub fn wait_open(&self, n: usize, timeout: Duration) -> bool {
        let by = Instant::now() + timeout;
        while Instant::now() < by {
            if self.open_connections().len() >= n {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    /// An `events_api` payload around `event`, as Slack wraps it, with a new `event_id`.
    pub fn event_payload(&self, event: Value) -> Value {
        let n = self.inner.counter.fetch_add(1, Ordering::SeqCst);
        json!({
            "token": "verification-token", "team_id": TEAM_ID, "api_app_id": APP_ID,
            "event": event, "type": "event_callback", "event_id": format!("Ev{n:08}"), "event_time": 1_700_000_000 + n,
            "authorizations": [{"team_id": TEAM_ID, "user_id": BOT_USER_ID, "is_bot": true, "is_enterprise_install": false}],
            "is_ext_shared_channel": false
        })
    }

    /// An envelope of `kind` (`events_api`, `interactive`, `slash_commands`) with a new id.
    pub fn envelope(&self, kind: &str, payload: Value) -> Value {
        let n = self.inner.counter.fetch_add(1, Ordering::SeqCst);
        json!({
            "envelope_id": format!("env-{n:08}"), "payload": payload, "type": kind,
            "accepts_response_payload": kind != "events_api", "retry_attempt": 0, "retry_reason": ""
        })
    }

    /// Sends an event to the next open connection (or the first to open); its envelope ID.
    pub fn send_event(&self, event: Value) -> String {
        let envelope = self.envelope("events_api", self.event_payload(event));
        self.send_envelope(None, &envelope)
    }

    /// Sends `envelope` to connection `conn`, or the next open one; its envelope ID.
    pub fn send_envelope(&self, conn: Option<usize>, envelope: &Value) -> String {
        let id = envelope["envelope_id"].as_str().unwrap_or_default().to_string();
        let text = envelope.to_string();
        let mut s = self.inner.state.lock().unwrap();
        let target = conn.or_else(|| pick(&mut s));
        match target {
            Some(i) if !s.conns[i].closed => {
                s.conns[i].unacked.push((id.clone(), text.clone()));
                let _ = s.conns[i].outbox.send(Out::Text(text));
            }
            _ => s.pending.push((id.clone(), text)),
        }
        id
    }

    /// Sends `disconnect` with `reason` (`warning`, `refresh_requested`, `link_disabled`) on
    /// `conn`, which takes no new envelopes after.
    pub fn disconnect(&self, conn: usize, reason: &str) {
        let mut s = self.inner.state.lock().unwrap();
        let c = &mut s.conns[conn];
        c.open = false;
        let msg = json!({"type": "disconnect", "reason": reason, "debug_info": {"host": "fake-slack"}});
        let _ = c.outbox.send(Out::Text(msg.to_string()));
    }

    /// Closes `conn` from Slack's side without a word.
    pub fn drop_connection(&self, conn: usize) {
        let mut s = self.inner.state.lock().unwrap();
        s.conns[conn].open = false;
        let _ = s.conns[conn].outbox.send(Out::Close);
    }

    /// Every ack, as (connection, envelope ID).
    pub fn acks(&self) -> Vec<(usize, String)> {
        self.inner.state.lock().unwrap().acks.clone()
    }

    pub fn wait_acked(&self, envelope_id: &str, timeout: Duration) -> bool {
        let by = Instant::now() + timeout;
        while Instant::now() < by {
            if self.acks().iter().any(|(_, id)| id == envelope_id) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }
}

impl Drop for FakeSlack {
    fn drop(&mut self) {
        self.inner.stopping.store(true, Ordering::SeqCst);
        // Wake both accept loops.
        let _ = TcpStream::connect(("127.0.0.1", self.http_port));
        let _ = TcpStream::connect(("127.0.0.1", self.ws_port));
        let s = self.inner.state.lock().unwrap();
        for c in &s.conns {
            let _ = c.outbox.send(Out::Close);
        }
    }
}

/// The next open connection, round robin.
fn pick(s: &mut State) -> Option<usize> {
    let open: Vec<usize> = s.conns.iter().enumerate().filter(|(_, c)| c.open).map(|(i, _)| i).collect();
    if open.is_empty() {
        return None;
    }
    s.next_pick = s.next_pick.wrapping_add(1);
    Some(open[s.next_pick % open.len()])
}

fn serve_ws(inner: &Inner, stream: TcpStream) {
    let _ = stream.set_nodelay(true);
    let Ok(mut ws) = tungstenite::accept(stream) else { return };
    let _ = ws.get_ref().set_read_timeout(Some(Duration::from_millis(10)));
    let (tx, rx) = flume::unbounded();
    let id = {
        let mut s = inner.state.lock().unwrap();
        s.conns.push(Conn { outbox: tx, open: false, closed: false, unacked: Vec::new() });
        s.conns.len() - 1
    };
    let hello = json!({
        "type": "hello", "num_connections": id + 1, "connection_info": {"app_id": APP_ID},
        "debug_info": {"host": "fake-slack", "build_number": 1, "approximate_connection_time": 18060}
    });
    if ws.send(WsMessage::text(hello.to_string())).is_err() {
        return;
    }
    {
        let mut s = inner.state.lock().unwrap();
        s.conns[id].open = true;
        // What waited for a connection goes out on this one.
        for (env_id, text) in std::mem::take(&mut s.pending) {
            s.conns[id].unacked.push((env_id, text.clone()));
            let _ = s.conns[id].outbox.send(Out::Text(text));
        }
    }
    loop {
        if inner.stopping.load(Ordering::SeqCst) {
            let _ = ws.close(None);
            let _ = ws.flush();
            break;
        }
        let mut failed = false;
        while let Ok(out) = rx.try_recv() {
            match out {
                Out::Text(t) => failed |= ws.send(WsMessage::text(t)).is_err(),
                Out::Close => {
                    let _ = ws.close(None);
                    let _ = ws.flush();
                    failed = true;
                }
            }
        }
        if failed {
            break;
        }
        match ws.read() {
            Ok(WsMessage::Text(t)) => {
                let Ok(v) = serde_json::from_str::<Value>(t.as_str()) else { continue };
                if let Some(env) = v.get("envelope_id").and_then(Value::as_str) {
                    let mut s = inner.state.lock().unwrap();
                    s.acks.push((id, env.to_string()));
                    s.conns[id].unacked.retain(|(e, _)| e != env);
                }
            }
            Ok(_) => {}
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
            Err(_) => break,
        }
    }
    // Closed: what it didn't ack goes to another connection, as Slack retries it.
    let mut s = inner.state.lock().unwrap();
    s.conns[id].open = false;
    s.conns[id].closed = true;
    let unacked = std::mem::take(&mut s.conns[id].unacked);
    for (env_id, text) in unacked {
        match pick(&mut s) {
            Some(i) => {
                s.conns[i].unacked.push((env_id, text.clone()));
                let _ = s.conns[i].outbox.send(Out::Text(text));
            }
            None => s.pending.push((env_id, text)),
        }
    }
}

fn serve_http(inner: &Inner, stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let Ok(mut writer) = stream.try_clone() else { return };
    let mut reader = BufReader::new(stream);
    loop {
        if inner.stopping.load(Ordering::SeqCst) {
            return;
        }
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
        let mut headers = HashMap::new();
        loop {
            let mut h = String::new();
            if reader.read_line(&mut h).unwrap_or(0) == 0 {
                return;
            }
            let h = h.trim_end();
            if h.is_empty() {
                break;
            }
            if let Some((k, v)) = h.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }
        let len: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
        let mut body = vec![0; len];
        if reader.read_exact(&mut body).is_err() {
            return;
        }
        let method = path.trim_start_matches("/api/").split('?').next().unwrap_or_default().to_string();
        let content_type = headers.get("content-type").cloned().unwrap_or_default();
        let body = String::from_utf8_lossy(&body).into_owned();
        let args = if content_type.starts_with("application/json") {
            serde_json::from_str(&body).unwrap_or(Value::Null)
        } else {
            form_decode(&body)
        };
        let token = headers.get("authorization").cloned().unwrap_or_default();
        let reply = answer(inner, &method, &args, token.trim_start_matches("Bearer "));
        inner.state.lock().unwrap().calls.push(Call {
            method,
            authorization: headers.get("authorization").cloned(),
            content_type,
            args,
        });
        let body = reply.body.to_string();
        let mut head = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: keep-alive\r\n",
            reply.status,
            if reply.status == 200 { "OK" } else { "Error" },
            body.len()
        );
        for (k, v) in &reply.headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str("\r\n");
        if writer.write_all(head.as_bytes()).and_then(|_| writer.write_all(body.as_bytes())).is_err() {
            return;
        }
    }
}

fn answer(inner: &Inner, method: &str, args: &Value, token: &str) -> Reply {
    if let Some(r) = inner.state.lock().unwrap().scripted.get_mut(method).and_then(VecDeque::pop_front) {
        return r;
    }
    if token.contains("revoked") {
        return Reply::error("invalid_auth");
    }
    let n = inner.counter.fetch_add(1, Ordering::SeqCst);
    let ts = format!("{}.{:06}", 1_700_000_000 + n, n % 1_000_000);
    let arg = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
    Reply::ok(match method {
        "apps.connections.open" => {
            let n = inner.opens.fetch_add(1, Ordering::SeqCst) + 1;
            json!({"ok": true, "url": format!("ws://127.0.0.1:{}/link/?ticket=fake-{n}&app_id={APP_ID}", inner.ws_port)})
        }
        "auth.test" if token.starts_with("xoxp-") => json!({
            "ok": true, "url": "https://fake.slack.com/", "team": "Fake", "user": "owner", "team_id": TEAM_ID, "user_id": OWNER_ID
        }),
        "auth.test" => json!({
            "ok": true, "url": "https://fake.slack.com/", "team": "Fake", "user": "fakebot",
            "team_id": TEAM_ID, "user_id": BOT_USER_ID, "bot_id": BOT_ID, "is_enterprise_install": false
        }),
        "chat.postMessage" | "chat.startStream" => json!({"ok": true, "channel": arg("channel"), "ts": ts}),
        "chat.update" => json!({"ok": true, "channel": arg("channel"), "ts": arg("ts"), "text": arg("text")}),
        "agents.sessions.setStatus" => json!({"ok": true, "status": arg("status"), "agent_status": arg("status")}),
        "conversations.replies" => json!({"ok": true, "messages": [], "has_more": false}),
        // The bot is in every conversation it's asked about; a DM is one (`D…`).
        "conversations.info" => json!({"ok": true, "channel": {"id": arg("channel"), "is_im": arg("channel").starts_with('D'), "is_member": true, "name": arg("channel").to_lowercase()}}),
        "conversations.open" => json!({"ok": true, "channel": {"id": format!("D{}", arg("users").trim_start_matches('U'))}}),
        "users.info" => json!({"ok": true, "user": {
            "id": arg("user"), "name": "someone", "real_name": "Some One", "is_bot": false, "deleted": false,
            "tz": "Europe/Kyiv", "profile": {"display_name": "some", "real_name": "Some One"}
        }}),
        _ => json!({"ok": true}),
    })
}

fn form_decode(body: &str) -> Value {
    let mut map = Map::new();
    for pair in body.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(percent_decode(k), Value::String(percent_decode(v)));
    }
    Value::Object(map)
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                match std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(v) => {
                        out.push(v);
                        i += 3;
                        continue;
                    }
                    None => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
