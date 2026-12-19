//! Slack's Socket Mode: events come over a WebSocket the app opens, so nothing needs to reach
//! the Mac from outside.
//!
//! [`SocketClient::start`] keeps [`SocketConfig::connections`] (two) connections open, each on
//! a thread of its own: `apps.connections.open` with the app token gives a one-use `wss://`
//! URL; Slack says `hello`, then sends envelopes. Each envelope is acked (`{"envelope_id"}`)
//! the moment it's read, before anything else, then normalized ([`super::normalize`]) and
//! sent on the events channel once: a copy (Slack retrying, or the same envelope on both
//! connections) is dropped by its `envelope_id`, `event_id`, `client_msg_id` or place.
//!
//! Slack closes a connection now and then: `disconnect` with `warning` (about 10 s ahead) or
//! `refresh_requested`. That connection closes and opens again at once, while the other keeps
//! taking events, so none is lost; one that fails opens again with backoff. `link_disabled`
//! (Socket Mode turned off) waits a minute between tries. A bad or revoked token stops it.

use std::collections::{HashSet, VecDeque};
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::{Message as WsMessage, WebSocket};

use super::normalize::{Identity, dedupe_keys, learn_bot_user, normalize};
use super::web::{SlackError, WebClient};
use crate::event::{ChannelEvent, ConnectionState};
use crate::redact::{Secret, redact};

#[derive(Clone, Debug)]
pub struct SocketConfig {
    /// The Web API's base, for `apps.connections.open`.
    pub base_url: String,
    /// How many connections to keep open (Slack allows 10). Two, so one refreshing never
    /// leaves the bot deaf.
    pub connections: usize,
    /// Who the bot is, if known (`auth.test`); otherwise learned from events' `authorizations`.
    pub identity: Identity,
    /// Slack's `debug_reconnects`: connections refreshed every 360 s, to test reconnects.
    pub debug_reconnects: bool,
    /// How long a read waits before the connection looks at `stop` and keepalive.
    pub tick: Duration,
    /// A ping this often when nothing else is sent.
    pub ping_every: Duration,
    /// Nothing heard for this long and the connection is opened again.
    pub dead_after: Duration,
    /// The first wait after a failed connection, and the longest.
    pub backoff_min: Duration,
    pub backoff_max: Duration,
}

impl Default for SocketConfig {
    fn default() -> Self {
        Self {
            base_url: super::web::DEFAULT_BASE_URL.to_string(),
            connections: 2,
            identity: Identity::default(),
            debug_reconnects: false,
            tick: Duration::from_secs(1),
            ping_every: Duration::from_secs(30),
            dead_after: Duration::from_secs(75),
            backoff_min: Duration::from_secs(1),
            backoff_max: Duration::from_secs(60),
        }
    }
}

pub struct SocketClient;

impl SocketClient {
    /// Connects with an app-level token (`xapp-…`, scope `connections:write`) and sends what
    /// arrives on `events`, until [`SocketHandle::stop`].
    pub fn start(app_token: impl Into<Secret>, base_url: &str, events: flume::Sender<ChannelEvent>) -> SocketHandle {
        Self::start_with(app_token, SocketConfig { base_url: base_url.to_string(), ..SocketConfig::default() }, events)
    }

    pub fn start_with(app_token: impl Into<Secret>, config: SocketConfig, events: flume::Sender<ChannelEvent>) -> SocketHandle {
        let (stop_tx, stop_rx) = flume::bounded::<()>(0);
        let shared = Arc::new(Shared {
            web: WebClient::with_base_url(app_token, &config.base_url),
            identity: Mutex::new(config.identity.clone()),
            seen: Mutex::new(Seen::default()),
            open: AtomicUsize::new(0),
            failed: AtomicBool::new(false),
            events,
            config,
        });
        let threads = (0..shared.config.connections.max(1))
            .map(|slot| {
                let shared = shared.clone();
                let stop = stop_rx.clone();
                std::thread::Builder::new()
                    .name(format!("slack-socket-{slot}"))
                    .spawn(move || connection_loop(&shared, slot, &stop))
                    .expect("spawn a Socket Mode thread")
            })
            .collect();
        SocketHandle { shared, stop: Some(stop_tx), threads }
    }
}

/// The running client. Dropping it stops it too, without waiting.
pub struct SocketHandle {
    shared: Arc<Shared>,
    stop: Option<flume::Sender<()>>,
    threads: Vec<JoinHandle<()>>,
}

impl SocketHandle {
    /// Connections open now (said `hello`, not closing).
    pub fn open_connections(&self) -> usize {
        self.shared.open.load(Ordering::SeqCst)
    }

    /// The bot's user ID, as configured or learned.
    pub fn bot_user_id(&self) -> Option<String> {
        self.shared.identity.lock().unwrap().bot_user_id.clone()
    }

    /// Closes every connection (a WebSocket close, so Slack sends nothing more there) and waits
    /// for its threads.
    pub fn stop(mut self) {
        self.stop.take();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

impl Drop for SocketHandle {
    fn drop(&mut self) {
        self.stop.take();
    }
}

struct Shared {
    web: WebClient,
    config: SocketConfig,
    identity: Mutex<Identity>,
    seen: Mutex<Seen>,
    /// Connections past `hello`.
    open: AtomicUsize,
    /// A fatal error was told; every connection stops.
    failed: AtomicBool,
    events: flume::Sender<ChannelEvent>,
}

impl Shared {
    fn emit(&self, event: ChannelEvent) {
        let _ = self.events.send(event);
    }
}

/// What was delivered lately, by key, the oldest forgotten first.
#[derive(Default)]
struct Seen {
    keys: HashSet<String>,
    order: VecDeque<String>,
}

impl Seen {
    const KEEP: usize = 4096;

    /// Notes `keys`; whether none of them was seen before.
    fn first_time(&mut self, keys: &[String]) -> bool {
        let new = !keys.iter().any(|k| self.keys.contains(k));
        for k in keys {
            if self.keys.insert(k.clone()) {
                self.order.push_back(k.clone());
            }
        }
        while self.order.len() > Self::KEEP {
            if let Some(old) = self.order.pop_front() {
                self.keys.remove(&old);
            }
        }
        new
    }
}

/// How a connection ended.
enum End {
    /// `stop()`.
    Stopped,
    /// Slack asked for a new connection (`warning`, `refresh_requested`): open one at once.
    Refresh,
    /// Socket Mode is off for the app.
    LinkDisabled,
    /// Lost: closed, an error, or silence.
    Dropped(String),
}

fn connection_loop(shared: &Shared, slot: usize, stop: &flume::Receiver<()>) {
    let cfg = &shared.config;
    let mut backoff = cfg.backoff_min;
    // The second connection starts a little later, so the two don't refresh in step.
    if slot > 0 && wait(stop, cfg.backoff_min.min(Duration::from_millis(250)) * slot as u32) {
        return;
    }
    loop {
        if stop.is_disconnected() || shared.failed.load(Ordering::SeqCst) {
            return;
        }
        let result = run_connection(shared, stop);
        if let Ok((_, true)) = result {
            backoff = cfg.backoff_min;
        }
        let pause = match result.map(|(end, _)| end) {
            Ok(End::Stopped) => return,
            Ok(End::Refresh) => {
                backoff = cfg.backoff_min;
                Duration::ZERO
            }
            Ok(End::LinkDisabled) => cfg.backoff_max.max(Duration::from_secs(60)),
            Ok(End::Dropped(_)) => {
                let pause = backoff;
                backoff = (backoff * 2).min(cfg.backoff_max);
                pause
            }
            Err(Failure::Fatal(message)) => {
                if !shared.failed.swap(true, Ordering::SeqCst) {
                    shared.emit(ChannelEvent::Connection(ConnectionState::Error { message, fatal: true }));
                }
                return;
            }
            Err(Failure::Retry(message)) => {
                shared.emit(ChannelEvent::Connection(ConnectionState::Error { message, fatal: false }));
                let pause = backoff;
                backoff = (backoff * 2).min(cfg.backoff_max);
                pause
            }
        };
        if wait(stop, pause) {
            return;
        }
    }
}

/// Sleeps `d` unless stopped first; whether it was stopped.
fn wait(stop: &flume::Receiver<()>, d: Duration) -> bool {
    if d.is_zero() {
        return stop.is_disconnected();
    }
    matches!(stop.recv_timeout(d), Err(flume::RecvTimeoutError::Disconnected))
}

enum Failure {
    Fatal(String),
    Retry(String),
}

/// One connection, opened to its end; whether it got as far as `hello`.
fn run_connection(shared: &Shared, stop: &flume::Receiver<()>) -> Result<(End, bool), Failure> {
    let cfg = &shared.config;
    let mut url = shared.web.apps_connections_open().map_err(|e: SlackError| {
        if e.is_auth() { Failure::Fatal(e.to_string()) } else { Failure::Retry(e.to_string()) }
    })?;
    if cfg.debug_reconnects {
        url.push_str(if url.contains('?') { "&debug_reconnects=true" } else { "?debug_reconnects=true" });
    }
    let mut ws = connect(&url, cfg.tick).map_err(|e| Failure::Retry(redact(&e).into_owned()))?;
    let mut said_hello = false;
    let mut was_up = false;
    let end = read_loop(shared, stop, &mut ws, &mut said_hello, &mut was_up);
    if said_hello && shared.open.fetch_sub(1, Ordering::SeqCst) == 1 && !matches!(end, End::Stopped) {
        let reason = match &end {
            End::Refresh => "refresh_requested".to_string(),
            End::LinkDisabled => "link_disabled".to_string(),
            End::Dropped(why) => why.clone(),
            End::Stopped => unreachable!(),
        };
        shared.emit(ChannelEvent::Connection(ConnectionState::Disconnected { reason }));
    }
    Ok((end, was_up))
}

/// How long a connection Slack said `disconnect` on goes on reading (and acking) what's still
/// on its way, before it closes.
const DISCONNECT_GRACE: Duration = Duration::from_secs(1);

fn read_loop(
    shared: &Shared,
    stop: &flume::Receiver<()>,
    ws: &mut WebSocket<Stream>,
    said_hello: &mut bool,
    was_up: &mut bool,
) -> End {
    let cfg = &shared.config;
    let mut heard = Instant::now();
    let mut pinged = Instant::now();
    // Set once it's ending: how, until when, and whether our close went (after it, nothing can
    // be sent, acks included, so a `disconnect` reads on a moment before closing).
    let mut closing: Option<(End, Instant, bool)> = None;
    let leave = |said_hello: &mut bool| {
        if std::mem::take(said_hello) {
            shared.open.fetch_sub(1, Ordering::SeqCst);
        }
    };
    loop {
        if closing.is_none() && (stop.is_disconnected() || shared.failed.load(Ordering::SeqCst)) {
            let _ = ws.close(None);
            closing = Some((End::Stopped, Instant::now() + Duration::from_secs(1), true));
        }
        if let Some((_, by, sent)) = &mut closing
            && Instant::now() >= *by
        {
            if *sent {
                return closing.unwrap().0;
            }
            let _ = ws.close(None);
            *sent = true;
            *by = Instant::now() + Duration::from_secs(1);
        }
        match ws.read() {
            Ok(WsMessage::Text(text)) => {
                heard = Instant::now();
                let Ok(msg) = serde_json::from_str::<Value>(text.as_str()) else { continue };
                if let Some(id) = msg.get("envelope_id").and_then(Value::as_str) {
                    // Ack first: Slack retries what isn't acked within a few seconds.
                    let _ = ws.send(WsMessage::text(json!({"envelope_id": id}).to_string()));
                    deliver(shared, id, &msg);
                    continue;
                }
                match msg.get("type").and_then(Value::as_str) {
                    Some("hello") if !*said_hello && closing.is_none() => {
                        *said_hello = true;
                        *was_up = true;
                        if shared.open.fetch_add(1, Ordering::SeqCst) == 0 {
                            shared.emit(ChannelEvent::Connection(ConnectionState::Connected));
                        }
                    }
                    Some("disconnect") if closing.is_none() => {
                        let end = match msg.get("reason").and_then(Value::as_str) {
                            Some("link_disabled") => End::LinkDisabled,
                            _ => End::Refresh,
                        };
                        // No longer counted as open: the other connection takes events now. Ours
                        // still reads (and acks) what's on its way, a moment, then closes.
                        if !matches!(end, End::LinkDisabled) && shared.open.load(Ordering::SeqCst) > 1 {
                            leave(said_hello);
                        }
                        closing = Some((end, Instant::now() + DISCONNECT_GRACE, false));
                    }
                    _ => {}
                }
            }
            Ok(_) => heard = Instant::now(),
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                if closing.is_some() {
                    continue;
                }
                if heard.elapsed() > cfg.dead_after {
                    return End::Dropped("no answer from Slack".into());
                }
                if pinged.elapsed() >= cfg.ping_every && heard.elapsed() >= cfg.ping_every {
                    pinged = Instant::now();
                    if let Err(e) = ws.send(WsMessage::Ping(Vec::new().into())) {
                        return End::Dropped(format!("ping: {e}"));
                    }
                }
            }
            Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                return closing.map(|c| c.0).unwrap_or(End::Dropped("closed by Slack".into()));
            }
            Err(e) => {
                return closing.map(|c| c.0).unwrap_or_else(|| End::Dropped(redact(&e.to_string()).into_owned()));
            }
        }
    }
}

/// An envelope, acked already: its events, unless already delivered.
fn deliver(shared: &Shared, envelope_id: &str, msg: &Value) {
    let kind = msg.get("type").and_then(Value::as_str).unwrap_or_default();
    let Some(payload) = msg.get("payload") else { return };
    let mut keys = dedupe_keys(kind, payload);
    keys.push(format!("env:{envelope_id}"));
    if !shared.seen.lock().unwrap().first_time(&keys) {
        return;
    }
    let me = {
        let mut me = shared.identity.lock().unwrap();
        if me.bot_user_id.is_none() {
            me.bot_user_id = learn_bot_user(payload);
        }
        me.clone()
    };
    for event in normalize(kind, payload, &me) {
        shared.emit(event);
    }
}

/// A connection's bytes: plain for `ws://` (the fake), the system's TLS for `wss://`.
pub(crate) enum Stream {
    Plain(TcpStream),
    Tls(Box<native_tls::TlsStream<TcpStream>>),
}

impl Stream {
    fn tcp(&self) -> &TcpStream {
        match self {
            Stream::Plain(s) => s,
            Stream::Tls(s) => s.get_ref(),
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => s.read(buf),
            Stream::Tls(s) => s.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => s.write(buf),
            Stream::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Stream::Plain(s) => s.flush(),
            Stream::Tls(s) => s.flush(),
        }
    }
}

/// Opens `url` (`ws://` or `wss://`), then reads wait `tick` at most. Errors never carry the
/// URL (its ticket opens the connection).
fn connect(url: &str, tick: Duration) -> Result<WebSocket<Stream>, String> {
    let uri: tungstenite::http::Uri = url.parse().map_err(|_| "Slack gave a URL that isn't one".to_string())?;
    let tls = match uri.scheme_str() {
        Some("wss") => true,
        Some("ws") => false,
        _ => return Err("Slack gave a URL that isn't a WebSocket's".into()),
    };
    let host = uri.host().ok_or("no host in Slack's URL")?.to_string();
    let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
    let addrs: Vec<_> = (host.as_str(), port).to_socket_addrs().map_err(|e| format!("{host}: {e}"))?.collect();
    let mut last = format!("{host}: no address");
    let tcp = addrs
        .iter()
        .find_map(|a| match TcpStream::connect_timeout(a, Duration::from_secs(10)) {
            Ok(s) => Some(s),
            Err(e) => {
                last = format!("{host}: {e}");
                None
            }
        })
        .ok_or(last)?;
    let _ = tcp.set_nodelay(true);
    tcp.set_read_timeout(Some(Duration::from_secs(10))).map_err(|e| e.to_string())?;
    tcp.set_write_timeout(Some(Duration::from_secs(10))).map_err(|e| e.to_string())?;
    let stream = if tls {
        let connector = native_tls::TlsConnector::new().map_err(|e| format!("TLS: {e}"))?;
        Stream::Tls(Box::new(connector.connect(&host, tcp).map_err(|e| format!("TLS to {host}: {e}"))?))
    } else {
        Stream::Plain(tcp)
    };
    let ws = match tungstenite::client(url, stream) {
        Ok((ws, _)) => ws,
        Err(tungstenite::HandshakeError::Failure(e)) => return Err(format!("WebSocket to {host}: {e}")),
        Err(tungstenite::HandshakeError::Interrupted(_)) => return Err(format!("WebSocket to {host}: timed out")),
    };
    ws.get_ref().tcp().set_read_timeout(Some(tick)).map_err(|e| e.to_string())?;
    Ok(ws)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seen_forgets_the_oldest() {
        let mut s = Seen::default();
        assert!(s.first_time(&["a".into(), "b".into()]));
        assert!(!s.first_time(&["b".into(), "c".into()]));
        assert!(!s.first_time(&["c".into()]), "c was noted with the copy");
        for i in 0..Seen::KEEP {
            s.first_time(&[format!("k{i}")]);
        }
        assert!(s.first_time(&["a".into()]));
    }
}

#[cfg(test)]
mod live {
    /// The system's TLS reaches Slack's WebSocket host (a bogus ticket: the handshake is
    /// refused over HTTP, after TLS worked). Network: `cargo test -p yh-channels -- --ignored`.
    #[test]
    #[ignore]
    fn tls_reaches_slacks_socket_host() {
        let e = super::connect("wss://wss-primary.slack.com/link/?ticket=not-a-ticket", std::time::Duration::from_secs(1))
            .err()
            .expect("a bogus ticket is refused");
        assert!(e.starts_with("WebSocket to wss-primary.slack.com"), "TLS failed: {e}");
        eprintln!("refused after TLS, as expected: {e}");
    }
}
