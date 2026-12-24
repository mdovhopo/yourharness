//! The server end to end: a database written through yh-core's own writer, as the app writes
//! it, and a WebSocket client that should see what's there and what's written next.

use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};
use yh_core::db::{Database, Row, StateRows, ThreadRecord};
use yh_server::wire::{FromApp, ToApp};

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("yh-server-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn row(id: &str, kind: &str, text: &str) -> Row {
    Row { id: id.into(), kind: kind.into(), text: text.into(), date: Some(1.0), ..Default::default() }
}

fn state(title: &str) -> StateRows {
    StateRows {
        projects: vec![("p1".into(), br#"{"name":"shop","path":"/tmp/shop"}"#.to_vec())],
        threads: vec![ThreadRecord {
            id: "t1".into(),
            project_id: "p1".into(),
            updated_at: Some(1_700_000_000.0),
            session_id: None,
            json: format!(r#"{{"title":"{title}","createdAt":"2026-11-09T10:00:00Z"}}"#).into_bytes(),
        }],
        ..Default::default()
    }
}

/// A phone: its socket, and its zstd stream when it asked for one (`?codec=zstd`), with the
/// messages of a frame not taken yet.
struct Client(WebSocket<MaybeTlsStream<TcpStream>>, Option<zstd::stream::raw::Decoder<'static>>, std::collections::VecDeque<ToApp>, u64);

impl Client {
    fn connect(url: &str) -> Result<Client, tungstenite::Error> {
        let (ws, _) = tungstenite::connect(url)?;
        if let MaybeTlsStream::Plain(s) = ws.get_ref() {
            s.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        }
        let zstd = url.contains("codec=zstd").then(|| zstd::stream::raw::Decoder::new().unwrap());
        Ok(Client(ws, zstd, Default::default(), 0))
    }

    /// Connected again with the zstd stream it held (`zstream`/`zat` in `url`): its decoder goes
    /// on when the Mac says so, else starts over.
    fn reconnect(url: &str, held: Client) -> Client {
        let mut c = Client::connect(url).unwrap();
        (c.1, c.3) = (held.1, held.3);
        c
    }

    /// The next message: from the frame read last, else a frame read now (text, or a zstd
    /// frame's messages); None while nothing comes.
    fn next(&mut self) -> Result<Option<ToApp>, tungstenite::Error> {
        if let Some(m) = self.2.pop_front() {
            return Ok(Some(m));
        }
        match self.0.read() {
            Ok(Message::Text(t)) => {
                let m: ToApp = serde_json::from_str(&t).unwrap();
                // A new stream: a new decoder.
                if let ToApp::Zstream { resumed: false, .. } = m {
                    self.1 = Some(zstd::stream::raw::Decoder::new().unwrap());
                    self.3 = 0;
                }
                Ok(Some(m))
            }
            Ok(Message::Binary(b)) => {
                use zstd::stream::raw::{InBuffer, Operation, OutBuffer};
                let z = self.1.as_mut().expect("a binary frame for a client that didn't ask for zstd");
                let total = &mut self.3;
                let (mut input, mut text) = (InBuffer::around(&b), Vec::new());
                loop {
                    let mut chunk = vec![0u8; 1 << 16];
                    let mut out = OutBuffer::around(&mut chunk[..]);
                    z.run(&mut input, &mut out).expect("the frame inflates");
                    let n = out.pos();
                    *total += n as u64;
                    text.extend_from_slice(&chunk[..n]);
                    if input.pos() == b.len() && n < chunk.len() {
                        break;
                    }
                }
                for line in text.split(|c| *c == b'\n').filter(|l| !l.is_empty()) {
                    self.2.push_back(serde_json::from_slice(line).unwrap());
                }
                Ok(self.2.pop_front())
            }
            Ok(_) => Ok(None),
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn send(&mut self, m: FromApp) {
        self.0.send(Message::text(serde_json::to_string(&m).unwrap())).unwrap();
    }

    /// The next message `want` picks, skipping others, within 5 s.
    fn expect(&mut self, what: &str, want: impl Fn(&ToApp) -> bool) -> ToApp {
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until {
            match self.next() {
                Ok(Some(m)) if want(&m) => return m,
                Ok(_) => {}
                Err(e) => panic!("waiting for {what}: {e}"),
            }
        }
        panic!("no {what} within 5 s");
    }

    /// The server closes the connection within `time`.
    fn closed_within(&mut self, time: Duration) -> bool {
        let until = Instant::now() + time;
        while Instant::now() < until {
            match self.0.read() {
                Ok(Message::Close(_)) => return true,
                Ok(_) => {}
                Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                Err(_) => return true,
            }
        }
        false
    }
}

fn start(dir: &std::path::Path, token: Option<&str>) -> String {
    start_with(dir, token, None)
}

fn start_with(dir: &std::path::Path, token: Option<&str>, links: Option<yh_server::Links>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (dir, token) = (dir.to_path_buf(), token.map(str::to_string));
    std::thread::spawn(move || yh_server::serve(listener, dir, yh_server::Options { token, name: "test".into(), pairing: None, stop: None, mac_id: None, ..Default::default() }, links).unwrap());
    format!("ws://127.0.0.1:{port}/")
}

fn delta(message: &str, text: &str) -> yh_core::claude::Event {
    yh_core::claude::Event::Delta { message: message.into(), index: 0, parent: None, kind: yh_core::claude::DeltaKind::Text, text: text.into() }
}

/// Through a real engine: a reply streams to the client as Claude writes it, whole rows each
/// time; a client that starts watching mid-reply gets the engine's snapshot and the rest, the
/// text exactly once; a request waiting on you shows, and the client's answer reaches the app.
#[test]
fn streams_what_claude_writes_and_takes_actions() {
    use yh_engine::Command;
    let dir = temp_dir("stream");
    let db = std::sync::Arc::new(Database::open(&dir).unwrap());
    db.save_state(state("Fix checkout"));
    db.save_rows("t1", 1, vec![(0, row("u0", "user", "earlier"))]);
    db.flush();
    let engine = yh_engine::start(Some(db.clone()));
    let (actions, asked) = flume::unbounded::<yh_server::Asked>();
    // The app: takes each action and says how it went; a new thread is named "t2".
    let (seen, app) = flume::unbounded();
    std::thread::spawn(move || {
        for a in asked {
            let made = matches!(a.action, yh_server::Action::NewThread { .. }).then(|| "t2".to_string());
            let answer = if a.action == (yh_server::Action::Delete { thread: "nope".into() }) { Err("No such thread.".to_string()) } else { Ok(made) };
            seen.send(a.action).unwrap();
            a.reply.send(answer).unwrap();
        }
    });
    let url = start_with(&dir, None, Some(yh_server::Links { engine: engine.clone(), actions, browser: None, voice: Some(std::sync::Arc::new(Ears)) }));
    let mut c = Client::connect(&url).unwrap();
    c.expect("hello", |m| matches!(m, ToApp::Hello { .. }));
    c.send(FromApp::SubscribeApp { threads_hash: None, options_hash: None, automations_hash: None, compact_commands: false, automation_changes: false, threads_live: false, lean: false, threads_delta: false, settled_later: false, commands_later: false });
    c.expect("threads", |m| matches!(m, ToApp::Threads { .. }));
    c.expect("options", |m| matches!(m, ToApp::Options { modes, .. } if modes.len() == 5));
    c.send(FromApp::SubscribeThread { thread: "t1".into(), limit: None, known: None, known_rev: None, slim: false, patches: false, lean: false });
    let ToApp::Snapshot { count, rows, .. } = c.expect("snapshot", |m| matches!(m, ToApp::Snapshot { .. })) else { unreachable!() };
    assert_eq!((count, rows.len(), rows[0].text.as_str()), (1, 1, "earlier"));
    c.expect("idle", |m| matches!(m, ToApp::Live { live, .. } if !live.running));

    let t = || "t1".to_string();
    engine.send(Command::Send { thread: t(), text: "go".into(), attachments: vec![], message_id: "u1".into(), timing: yh_core::claude::Timing::Steer, effort: None, deliver: None });
    c.expect("working", |m| matches!(m, ToApp::Live { live, .. } if live.running));
    c.expect("your message", |m| matches!(m, ToApp::RowsChanged { rows, .. } if rows.iter().any(|r| r.seq == 1 && r.text == "go")));
    let start = yh_core::claude::Event::BlockStart { message: "m".into(), index: 0, parent: None, kind: yh_core::claude::BlockKind::Text };
    engine.send(Command::Events { thread: t(), events: vec![start, delta("m", "Hel")] });
    c.expect("the reply begins", |m| matches!(m, ToApp::RowsChanged { rows, .. } if rows.iter().any(|r| r.seq == 2 && r.text == "Hel")));

    // A second client starts watching mid-reply.
    let mut d = Client::connect(&url).unwrap();
    d.expect("hello", |m| matches!(m, ToApp::Hello { .. }));
    d.send(FromApp::SubscribeThread { thread: "t1".into(), limit: None, known: None, known_rev: None, slim: false, patches: false, lean: false });
    let ToApp::Snapshot { rows, .. } = d.expect("mid-reply snapshot", |m| matches!(m, ToApp::Snapshot { .. })) else { unreachable!() };
    let snapshot_rev = rows.iter().map(|r| r.rev).max().unwrap();
    assert_eq!(rows.last().map(|r| r.text.as_str()), Some("Hel"));

    engine.send(Command::Events { thread: t(), events: vec![delta("m", "lo, wor")] });
    engine.send(Command::Events { thread: t(), events: vec![delta("m", "ld")] });
    for (name, client) in [("first", &mut c), ("second", &mut d)] {
        let ToApp::RowsChanged { rows, .. } = client.expect(name, |m| matches!(m, ToApp::RowsChanged { rows, .. } if rows.iter().any(|r| r.seq == 2 && r.text == "Hello, world"))) else { unreachable!() };
        assert!(rows[0].rev > snapshot_rev, "streamed rows are newer than the snapshot");
    }

    let ask = yh_core::claude::Event::Permission { request_id: "r1".into(), tool: "Write".into(), description: "a.txt".into(), input: "{}".into() };
    engine.send(Command::Events { thread: t(), events: vec![ask] });
    c.expect("the request", |m| matches!(m, ToApp::Live { live, .. } if live.requests.first().is_some_and(|r| r.id == "r1")));
    c.expect("waiting", |m| matches!(m, ToApp::ThreadUpserted { thread, .. } if thread.waiting));
    c.send(FromApp::Respond { id: Some("a1".into()), thread: t(), request_id: "r1".into(), allow: true });
    c.expect("done", |m| matches!(m, ToApp::Done { id, error: None, .. } if id == "a1"));
    assert_eq!(app.recv_timeout(Duration::from_secs(1)).unwrap(), yh_server::Action::Respond { thread: t(), request_id: "r1".into(), allow: true });

    // Protocol 5: a side chat watched beside the thread; both go on streaming.
    c.send(FromApp::SubscribeThread { thread: "side:t1".into(), limit: None, known: None, known_rev: None, slim: false, patches: false, lean: false });
    c.expect("side snapshot", |m| matches!(m, ToApp::Snapshot { thread, count: 0, .. } if thread == "side:t1"));
    engine.send(Command::Send { thread: "side:t1".into(), text: "why?".into(), attachments: vec![], message_id: "s1".into(), timing: yh_core::claude::Timing::Steer, effort: None, deliver: None });
    c.expect("the side question", |m| matches!(m, ToApp::RowsChanged { thread, rows, .. } if thread == "side:t1" && rows[0].text == "why?"));
    engine.send(Command::Events { thread: t(), events: vec![delta("m", "!")] });
    c.expect("the thread still streams", |m| matches!(m, ToApp::RowsChanged { thread, rows, .. } if thread == "t1" && rows.iter().any(|r| r.text == "Hello, world!")));
    // The side chat closed: its rows stop, the thread's go on.
    c.send(FromApp::UnsubscribeThread { thread: Some("side:t1".into()) });
    std::thread::sleep(Duration::from_millis(100));
    engine.send(Command::Send { thread: "side:t1".into(), text: "and?".into(), attachments: vec![], message_id: "s2".into(), timing: yh_core::claude::Timing::Steer, effort: None, deliver: None });
    engine.send(Command::Events { thread: t(), events: vec![delta("m", "?")] });
    let m = c.expect("only the thread", |m| matches!(m, ToApp::RowsChanged { .. }));
    assert!(matches!(&m, ToApp::RowsChanged { thread, .. } if thread == "t1"), "{m:?}");

    // Protocol 3: an answer to Claude's question, a new thread (named in `done`), a picture with
    // a message, an action the app refuses, a mode it doesn't know.
    let answers: std::collections::BTreeMap<String, String> = [("Which?".to_string(), "Rust".to_string())].into();
    c.send(FromApp::Answer { id: Some("a4".into()), thread: t(), request_id: "r2".into(), answers: answers.clone() });
    c.expect("answered", |m| matches!(m, ToApp::Done { id, error: None, .. } if id == "a4"));
    assert_eq!(app.recv_timeout(Duration::from_secs(1)).unwrap(), yh_server::Action::Answer { thread: t(), request_id: "r2".into(), answers });
    c.send(FromApp::NewThread { id: Some("a5".into()), project: "p1".into(), text: Some("hi".into()), model: None, effort: None, mode: None, files: vec![], agent: None, images: vec![], uploads: vec![] });
    c.expect("made", |m| matches!(m, ToApp::Done { id, error: None, thread: Some(t), .. } if id == "a5" && t == "t2"));
    app.recv_timeout(Duration::from_secs(1)).unwrap();
    // Protocol 11: on Antigravity, with a picture; an agent nobody knows is refused.
    let image = yh_server::wire::Image { media_type: "image/png".into(), data: "aGVsbG8=".into() };
    c.send(FromApp::NewThread { id: Some("a5b".into()), project: "p1".into(), text: Some("hi".into()), model: None, effort: None, mode: None, files: vec![], agent: Some("antigravity".into()), images: vec![image.clone()], uploads: vec![] });
    c.expect("made on Antigravity", |m| matches!(m, ToApp::Done { id, error: None, .. } if id == "a5b"));
    assert_eq!(
        app.recv_timeout(Duration::from_secs(1)).unwrap(),
        yh_server::Action::NewThread { project: "p1".into(), text: Some("hi".into()), model: None, effort: None, mode: None, agent: Some("antigravity".into()), images: vec![("image/png".into(), b"hello".to_vec())], files: vec![] }
    );
    c.send(FromApp::NewThread { id: Some("a5c".into()), project: "p1".into(), text: Some("hi".into()), model: None, effort: None, mode: None, files: vec![], agent: Some("nope".into()), images: vec![], uploads: vec![] });
    c.expect("unknown agent refused", |m| matches!(m, ToApp::Done { id, error: Some(e), .. } if id == "a5c" && e == "No agent named nope."));
    c.send(FromApp::Send { id: Some("a6".into()), thread: t(), text: "look".into(), now: false, images: vec![yh_server::wire::Image { media_type: "image/png".into(), data: "aGVsbG8=".into() }], files: vec![], timing: Some("queue".into()), uploads: vec![] });
    c.expect("sent", |m| matches!(m, ToApp::Done { id, error: None, .. } if id == "a6"));
    assert_eq!(app.recv_timeout(Duration::from_secs(1)).unwrap(), yh_server::Action::Send { thread: t(), text: "look".into(), now: false, images: vec![("image/png".into(), b"hello".to_vec())], files: vec![], timing: Some(yh_core::claude::Timing::Queue) });
    // Feature `uploads`: any file, staged in the data folder and handed on as attached by path.
    c.send(FromApp::Send { id: Some("a6b".into()), thread: t(), text: "read".into(), now: false, images: vec![], files: vec![], timing: None, uploads: vec![yh_server::wire::Upload { name: "notes.pdf".into(), data: "aGVsbG8=".into() }] });
    c.expect("sent with a file", |m| matches!(m, ToApp::Done { id, error: None, .. } if id == "a6b"));
    match app.recv_timeout(Duration::from_secs(1)).unwrap() {
        yh_server::Action::Send { files, images, .. } => {
            assert!(images.is_empty());
            assert_eq!(files.len(), 1);
            assert!(files[0].ends_with("notes.pdf") && files[0].to_string_lossy().contains("/attachments/phone/"));
            assert_eq!(std::fs::read(&files[0]).unwrap(), b"hello");
        }
        other => panic!("not a send: {other:?}"),
    }
    c.send(FromApp::Delete { id: Some("a7".into()), thread: "nope".into() });
    c.expect("refused", |m| matches!(m, ToApp::Done { id, error: Some(e), .. } if id == "a7" && e == "No such thread."));
    app.recv_timeout(Duration::from_secs(1)).unwrap();
    c.send(FromApp::SetMode { id: Some("a8".into()), thread: t(), mode: "yolo".into() });
    c.expect("unknown mode", |m| matches!(m, ToApp::Done { id, error: Some(_), .. } if id == "a8"));

    engine.send(Command::Events { thread: t(), events: vec![yh_core::claude::Event::Done { is_error: false, text: String::new() }] });
    c.expect("over", |m| matches!(m, ToApp::Live { live, .. } if !live.running));

    // Protocol 9: a recording written out by the Mac's voice model; samples as -1…1.
    c.send(FromApp::Transcribe { key: "v1".into(), thread: Some(t()), audio: "AEAAwA==".into() });
    c.expect("transcript", |m| matches!(m, ToApp::Transcript { key, text: Some(text), error: None } if key == "v1" && text == "0.5 -0.5"));
    c.send(FromApp::Transcribe { key: "v2".into(), thread: None, audio: "a$b".into() });
    c.expect("unreadable", |m| matches!(m, ToApp::Transcript { key, text: None, error: Some(_) } if key == "v2"));

    // Read-only without links: an action is refused, and so is writing out speech.
    let mut r = Client::connect(&start_with(&dir, None, None)).unwrap();
    r.expect("hello", |m| matches!(m, ToApp::Hello { .. }));
    r.send(FromApp::Stop { id: Some("a3".into()), thread: t() });
    r.expect("refused", |m| matches!(m, ToApp::Done { id, error: Some(_), .. } if id == "a3"));
    r.send(FromApp::Transcribe { key: "v3".into(), thread: None, audio: "AEAAwA==".into() });
    r.expect("no voice", |m| matches!(m, ToApp::Transcript { key, error: Some(_), .. } if key == "v3"));
}

/// A voice model that says the samples it heard.
struct Ears;

impl yh_server::Voice for Ears {
    fn transcribe(&self, audio: Vec<f32>, _glossary: String) -> Result<String, String> {
        Ok(audio.iter().map(|s| s.to_string()).collect::<Vec<_>>().join(" "))
    }
}

#[test]
fn serves_threads_and_rows_live() {
    let dir = temp_dir("live");
    let db = Database::open(&dir).unwrap();
    db.save_state(state("Fix checkout"));
    db.save_rows("t1", 2, vec![(0, row("u1", "user", "hi")), (1, row("a1", "assistant", "Hello"))]);
    db.flush();

    let mut c = Client::connect(&start(&dir, None)).unwrap();
    c.expect("hello", |m| matches!(m, ToApp::Hello { protocol: yh_server::wire::PROTOCOL, .. }));

    c.send(FromApp::SubscribeApp { threads_hash: None, options_hash: None, automations_hash: None, compact_commands: false, automation_changes: false, threads_live: false, lean: false, threads_delta: false, settled_later: false, commands_later: false });
    let ToApp::Threads { projects, threads, .. } = c.expect("threads", |m| matches!(m, ToApp::Threads { .. })) else { unreachable!() };
    assert_eq!(projects[0].name, "shop");
    assert_eq!((threads[0].title.as_str(), threads[0].active), ("Fix checkout", false));

    c.send(FromApp::SubscribeThread { thread: "t1".into(), limit: Some(1), known: None, known_rev: None, slim: false, patches: false, lean: false });
    let ToApp::Snapshot { first_seq, count, rows, .. } = c.expect("snapshot", |m| matches!(m, ToApp::Snapshot { .. })) else { unreachable!() };
    assert_eq!((first_seq, count, rows.len(), rows[0].text.as_str()), (1, 2, 1, "Hello"));

    // A reply streaming in: the last row grows, a tool call follows.
    db.save_rows("t1", 3, vec![(1, row("a1", "assistant", "Hello there")), (2, Row { tool_name: Some("Bash".into()), ..row("x1", "tool", "") })]);
    db.flush();
    let ToApp::RowsChanged { count, rows, .. } = c.expect("rows_changed", |m| matches!(m, ToApp::RowsChanged { .. })) else { unreachable!() };
    assert_eq!(count, 3);
    assert_eq!(rows.iter().map(|r| (r.seq, r.text.as_str())).collect::<Vec<_>>(), vec![(1, "Hello there"), (2, "")]);
    assert!(rows[0].rev > 0 && rows[1].tool_name.as_deref() == Some("Bash"));
    let ToApp::ThreadUpserted { thread, .. } = c.expect("thread_upserted", |m| matches!(m, ToApp::ThreadUpserted { .. })) else { unreachable!() };
    assert!(thread.active);

    // Renamed on the Mac.
    db.save_state(state("Fix the checkout"));
    db.flush();
    c.expect("rename", |m| matches!(m, ToApp::ThreadUpserted { thread, .. } if thread.title == "Fix the checkout"));

    c.send(FromApp::Page { thread: "t1".into(), before_seq: 1, limit: None, slim: false, lean: false });
    let ToApp::PageRows { rows, .. } = c.expect("page_rows", |m| matches!(m, ToApp::PageRows { .. })) else { unreachable!() };
    assert_eq!(rows.iter().map(|r| r.text.as_str()).collect::<Vec<_>>(), vec!["hi"]);
}

#[test]
fn a_token_is_required_when_set() {
    let dir = temp_dir("token");
    let db = Database::open(&dir).unwrap();
    db.save_state(state("t"));
    db.flush();
    let url = start(&dir, Some("s3cret"));
    assert!(Client::connect(&url).is_err());
    assert!(Client::connect(&format!("{url}?token=nope")).is_err());
    let mut c = Client::connect(&format!("{url}?token=s3cret")).unwrap();
    c.expect("hello", |m| matches!(m, ToApp::Hello { .. }));
}

/// A phone pairs with a code (once), connects with its token after, is cut off when forgotten,
/// and everyone is when serving stops.
#[test]
fn a_phone_pairs_with_a_code_and_is_cut_off_when_forgotten() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    let dir = temp_dir("pair");
    let db = Database::open(&dir).unwrap();
    db.save_state(state("t"));
    db.flush();
    let pairing = Arc::new(yh_server::pairing::Pairing::new(vec![], Box::new(|_| {})));
    let stop = Arc::new(AtomicBool::new(false));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());
    let options = yh_server::Options { token: None, name: "test".into(), pairing: Some(pairing.clone()), stop: Some(stop.clone()), mac_id: Some("mac-1".into()), ..Default::default() };
    let served = std::thread::spawn(move || yh_server::serve(listener, dir, options, None));
    assert!(Client::connect(&url).is_err(), "nothing without a token");
    assert!(Client::connect(&format!("{url}?pair=nope&device=x")).is_err(), "a wrong code");
    let code = pairing.new_code();
    let mut c = Client::connect(&format!("{url}?pair={code}&device=Max%27s%20iPhone")).unwrap();
    c.expect("hello", |m| matches!(m, ToApp::Hello { .. }));
    let ToApp::Paired { device, token } = c.expect("paired", |m| matches!(m, ToApp::Paired { .. })) else { unreachable!() };
    assert_eq!(pairing.devices()[0].name, "Max's iPhone");
    assert!(Client::connect(&format!("{url}?pair={code}&device=y")).is_err(), "the code works once");
    let mut d = Client::connect(&format!("{url}?token={token}")).unwrap();
    d.expect("hello again", |m| matches!(m, ToApp::Hello { .. }));
    pairing.forget(&device);
    assert!(d.closed_within(Duration::from_secs(2)), "forgotten: its connection ends");
    assert!(Client::connect(&format!("{url}?token={token}")).is_err(), "and its token no longer works");
    stop.store(true, Ordering::Relaxed);
    assert!(served.join().unwrap().is_ok(), "serving stops");
}

/// The command line's socket: no token, files on the Mac by path (pictures read, the rest by
/// path), projects added, the window shown; a phone over the network may do none of those.
#[test]
fn the_local_socket_takes_the_command_lines_actions() {
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = temp_dir("local");
    let db = std::sync::Arc::new(Database::open(&dir).unwrap());
    db.save_state(state("Fix checkout"));
    db.flush();
    let engine = yh_engine::start(Some(db.clone()));
    let (actions, asked) = flume::unbounded::<yh_server::Asked>();
    let (seen, app) = flume::unbounded();
    std::thread::spawn(move || {
        for a in asked {
            let made = matches!(a.action, yh_server::Action::AddProject { .. }).then(|| "p2".to_string());
            seen.send(a.action).unwrap();
            a.reply.send(Ok(made)).unwrap();
        }
    });
    let socket = yh_server::wire::local_socket(&dir);
    let listener = UnixListener::bind(&socket).unwrap();
    let links = yh_server::Links { engine: engine.clone(), actions: actions.clone(), browser: None, voice: None };
    let data = dir.clone();
    std::thread::spawn(move || yh_server::serve_local(listener, data, yh_server::Options { name: "test".into(), version: Some("9.9.9".into()), ..Default::default() }, Some(links)).unwrap());
    let (mut ws, _) = tungstenite::client("ws://localhost/", UnixStream::connect(&socket).unwrap()).unwrap();
    ws.get_ref().set_read_timeout(Some(Duration::from_millis(100))).unwrap();
    let expect = |ws: &mut WebSocket<UnixStream>, what: &str, want: &dyn Fn(&ToApp) -> bool| {
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until {
            if let Ok(Message::Text(t)) = ws.read() {
                let m: ToApp = serde_json::from_str(&t).unwrap();
                if want(&m) {
                    return m;
                }
            }
        }
        panic!("no {what} within 5 s");
    };
    let send = |ws: &mut WebSocket<UnixStream>, m: FromApp| ws.send(Message::text(serde_json::to_string(&m).unwrap())).unwrap();
    expect(&mut ws, "hello", &|m| matches!(m, ToApp::Hello { version: Some(v), .. } if v == "9.9.9"));
    send(&mut ws, FromApp::SubscribeApp { threads_hash: None, options_hash: None, automations_hash: None, compact_commands: false, automation_changes: false, threads_live: false, lean: false, threads_delta: false, settled_later: false, commands_later: false });
    expect(&mut ws, "threads with folders", &|m| matches!(m, ToApp::Threads { projects, .. } if projects[0].path.as_deref() == Some("/tmp/shop")));

    let (picture, notes) = (dir.join("shot.png"), dir.join("notes.txt"));
    std::fs::write(&picture, b"png bytes").unwrap();
    std::fs::write(&notes, b"notes").unwrap();
    let files = vec![picture.to_string_lossy().into_owned(), notes.to_string_lossy().into_owned()];
    send(&mut ws, FromApp::Send { id: Some("c1".into()), thread: "t1".into(), text: "look".into(), now: false, images: vec![], files: files.clone(), timing: None, uploads: vec![] });
    expect(&mut ws, "sent", &|m| matches!(m, ToApp::Done { id, error: None, .. } if id == "c1"));
    assert_eq!(app.recv_timeout(Duration::from_secs(1)).unwrap(), yh_server::Action::Send { thread: "t1".into(), text: "look".into(), now: false, images: vec![("image/png".into(), b"png bytes".to_vec())], files: vec![notes.clone()], timing: None });

    send(&mut ws, FromApp::Send { id: Some("c2".into()), thread: "t1".into(), text: "x".into(), now: false, images: vec![], files: vec!["notes.txt".into()], timing: None, uploads: vec![] });
    expect(&mut ws, "a relative path refused", &|m| matches!(m, ToApp::Done { id, error: Some(_), .. } if id == "c2"));
    send(&mut ws, FromApp::AddProject { id: Some("c3".into()), path: dir.to_string_lossy().into_owned() });
    expect(&mut ws, "added", &|m| matches!(m, ToApp::Done { id, error: None, thread: None, project: Some(p) } if id == "c3" && p == "p2"));
    assert_eq!(app.recv_timeout(Duration::from_secs(1)).unwrap(), yh_server::Action::AddProject { path: dir.to_string_lossy().into_owned() });
    send(&mut ws, FromApp::Show { id: Some("c4".into()), thread: Some("t1".into()), project: None, draft: None, files: vec![] });
    expect(&mut ws, "shown", &|m| matches!(m, ToApp::Done { id, error: None, .. } if id == "c4"));
    assert!(matches!(app.recv_timeout(Duration::from_secs(1)).unwrap(), yh_server::Action::Show { thread: Some(t), .. } if t == "t1"));

    // Over the network: none of it.
    let url = start_with(&dir, None, Some(yh_server::Links { engine, actions, browser: None, voice: None }));
    let mut c = Client::connect(&url).unwrap();
    c.send(FromApp::Send { id: Some("n1".into()), thread: "t1".into(), text: "look".into(), now: false, images: vec![], files, timing: None, uploads: vec![] });
    c.expect("files refused", |m| matches!(m, ToApp::Done { id, error: Some(_), .. } if id == "n1"));
    c.send(FromApp::AddProject { id: Some("n2".into()), path: dir.to_string_lossy().into_owned() });
    c.expect("adding refused", |m| matches!(m, ToApp::Done { id, error: Some(_), .. } if id == "n2"));
    c.send(FromApp::Show { id: Some("n3".into()), thread: None, project: None, draft: None, files: vec![] });
    c.expect("showing refused", |m| matches!(m, ToApp::Done { id, error: Some(_), .. } if id == "n3"));
    assert!(app.try_recv().is_err(), "nothing refused reached the app");
}

/// Protocol 11: a thread on Antigravity says so, and Antigravity's models and limits, as the app
/// saved them, go out with Claude's.
#[test]
fn antigravity_threads_models_and_limits_reach_the_phone() {
    let dir = temp_dir("agents");
    let db = Database::open(&dir).unwrap();
    let mut s = state("On Gemini");
    s.threads[0].json = br#"{"title":"On Gemini","createdAt":"2026-11-09T10:00:00Z","agent":"antigravity","model":"gemini-3-pro"}"#.to_vec();
    let models = br#"[{"value":"gemini-3-pro","displayName":"Gemini 3 Pro"},{"value":"claude-sonnet","displayName":"Claude Sonnet (Antigravity)"}]"#;
    s.values.insert("antigravityModels".into(), models.to_vec());
    s.values.insert("antigravityDefaultModel".into(), br#""gemini-3-pro""#.to_vec());
    let usage = br#"{"groups":[{"name":"Gemini Models","buckets":[{"window":"5h","remaining_fraction":0.75},{"window":"weekly","remaining_fraction":0.5}]}]}"#;
    s.values.insert("antigravityUsage".into(), usage.to_vec());
    s.values.insert("antigravityPlan".into(), br#""Google AI Pro""#.to_vec());
    // Protocol 17: what the Mac's new threads start with.
    s.values.insert("newThreadAgent".into(), br#""antigravity""#.to_vec());
    s.values.insert("defaults".into(), br#"{"model":"opus","effort":"high","permissionMode":"auto"}"#.to_vec());
    let mut later = s.clone();
    db.save_state(s);
    db.flush();
    let url = start(&dir, None);
    let mut c = Client::connect(&url).unwrap();
    c.expect("hello", |m| matches!(m, ToApp::Hello { protocol: yh_server::wire::PROTOCOL, .. }));
    c.send(FromApp::SubscribeApp { threads_hash: None, options_hash: None, automations_hash: None, compact_commands: false, automation_changes: false, threads_live: false, lean: false, threads_delta: false, settled_later: false, commands_later: false });
    c.expect("the thread's agent", |m| matches!(m, ToApp::Threads { threads, .. } if threads[0].agent.as_deref() == Some("antigravity")));
    let m = c.expect("options", |m| matches!(m, ToApp::Options { .. }));
    let ToApp::Options { agents, defaults, .. } = m else { unreachable!() };
    assert_eq!(defaults, yh_server::wire::NewThreadDefaults { agent: Some("antigravity".into()), model: Some("opus".into()), effort: Some("high".into()) });
    assert_eq!(agents.len(), 1, "{agents:?}");
    assert_eq!((agents[0].id.as_str(), agents[0].name.as_str(), agents[0].default_model.as_deref()), ("antigravity", "Antigravity", Some("gemini-3-pro")));
    assert_eq!(agents[0].models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["gemini-3-pro", "claude-sonnet"]);
    assert!(agents[0].models.iter().all(|m| m.efforts.is_empty()), "no effort for another agent");
    let m = c.expect("limits", |m| matches!(m, ToApp::Limits { .. }));
    let ToApp::Limits { agents, .. } = m else { unreachable!() };
    assert_eq!(agents[0].plan.as_deref(), Some("Google AI Pro"));
    let windows: Vec<(&str, f64)> = agents[0].groups[0].windows.iter().map(|w| (w.name.as_str(), w.used)).collect();
    assert_eq!(windows, [("five_hour", 0.25), ("seven_day", 0.5)]);
    // Settings changed on the Mac: the options go out again with them.
    later.values.insert("newThreadAgent".into(), br#""claude""#.to_vec());
    later.values.insert("defaults".into(), br#"{"effort":"low"}"#.to_vec());
    db.save_state(later);
    db.flush();
    c.expect("new defaults", |m| matches!(m, ToApp::Options { defaults, .. } if *defaults == yh_server::wire::NewThreadDefaults { effort: Some("low".into()), ..Default::default() }));
}

/// Protocol 12: automations, global pause/hide flags, and automation_id on threads reach the phone,
/// and remote actions (run, toggle, pause_all, set_hide, save, delete) reach the app.
#[test]
fn automations_reach_the_phone_and_take_actions() {
    let dir = temp_dir("automations");
    let db = std::sync::Arc::new(Database::open(&dir).unwrap());
    let mut s = state("Wake Check");
    s.threads[0].json = br#"{"title":"Wake Check","createdAt":"2026-11-23T10:00:00Z","automationID":"auto-1","parentThreadID":"t0"}"#.to_vec();
    let autos = serde_json::json!([
        {
            "id": "auto-1",
            "projectId": "",
            "isGlobal": true,
            "name": "Morning Brief",
            "prompt": "Summarize today",
            "trigger": { "type": "system", "event": "macWake" },
            "sameThread": false,
            "settlePrevious": true,
            "enabled": true,
            "createdAt": 1700000000.0,
            "runs": [{ "at": 1700001000.0, "threadId": "t1", "status": "done", "triggerReason": "Mac woke" }]
        }
    ]);
    s.values.insert("automations".into(), serde_json::to_vec(&autos).unwrap());
    s.values.insert("automationsPaused".into(), b"false".to_vec());
    s.values.insert("hideAutomationThreads".into(), b"true".to_vec());
    db.save_state(s);
    db.flush();
    let engine = yh_engine::start(Some(db.clone()));
    let (actions, asked) = flume::unbounded::<yh_server::Asked>();
    let (seen, app) = flume::unbounded();
    std::thread::spawn(move || {
        for a in asked {
            let made = matches!(a.action, yh_server::Action::RunAutomation { .. }).then(|| "t-auto".to_string());
            seen.send(a.action).unwrap();
            a.reply.send(Ok(made)).unwrap();
        }
    });
    let url = start_with(&dir, None, Some(yh_server::Links { engine, actions, browser: None, voice: None }));
    let mut c = Client::connect(&url).unwrap();
    c.expect("hello", |m| matches!(m, ToApp::Hello { protocol: yh_server::wire::PROTOCOL, .. }));
    c.send(FromApp::SubscribeApp { threads_hash: None, options_hash: None, automations_hash: None, compact_commands: false, automation_changes: false, threads_live: false, lean: false, threads_delta: false, settled_later: false, commands_later: false });
    c.expect("thread automation_id", |m| matches!(m, ToApp::Threads { threads, .. } if threads[0].automation_id.as_deref() == Some("auto-1") && threads[0].parent_id.as_deref() == Some("t0")));
    let ToApp::Automations { paused_all, hide_threads, automations, .. } = c.expect("automations", |m| matches!(m, ToApp::Automations { .. })) else { unreachable!() };
    assert!(!paused_all);
    assert!(hide_threads);
    assert_eq!(automations.len(), 1);
    assert_eq!((automations[0].name.as_str(), automations[0].is_global, automations[0].trigger_kind.as_str(), automations[0].thread_policy.as_str()), ("Morning Brief", true, "system", "new_settle_previous"));
    assert_eq!(automations[0].runs.len(), 1);
    assert_eq!(automations[0].runs[0].thread_id.as_deref(), Some("t1"));

    c.send(FromApp::RunAutomation { id: Some("r1".into()), automation_id: "auto-1".into(), data: None });
    c.expect("run done", |m| matches!(m, ToApp::Done { id, error: None, thread: Some(t), .. } if id == "r1" && t == "t-auto"));
    assert_eq!(app.recv_timeout(Duration::from_secs(1)).unwrap(), yh_server::Action::RunAutomation { automation_id: "auto-1".into(), data: None });

    c.send(FromApp::ToggleAutomation { id: Some("r2".into()), automation_id: "auto-1".into(), enabled: false });
    c.expect("toggle done", |m| matches!(m, ToApp::Done { id, error: None, .. } if id == "r2"));
    assert_eq!(app.recv_timeout(Duration::from_secs(1)).unwrap(), yh_server::Action::ToggleAutomation { automation_id: "auto-1".into(), enabled: false });

    c.send(FromApp::PauseAllAutomations { id: Some("r3".into()), paused: true });
    c.expect("pause done", |m| matches!(m, ToApp::Done { id, error: None, .. } if id == "r3"));
    assert_eq!(app.recv_timeout(Duration::from_secs(1)).unwrap(), yh_server::Action::PauseAllAutomations { paused: true });

    c.send(FromApp::SetHideAutomationThreads { id: Some("r4".into()), hide: false });
    c.expect("hide done", |m| matches!(m, ToApp::Done { id, error: None, .. } if id == "r4"));
    assert_eq!(app.recv_timeout(Duration::from_secs(1)).unwrap(), yh_server::Action::SetHideAutomationThreads { hide: false });

    let draft = yh_server::wire::AutomationDraft { name: "Hourly".into(), prompt: "Check".into(), is_global: true, trigger_kind: "schedule".into(), schedule_text: Some("hourly".into()), thread_policy: "new_settle_previous".into(), ..Default::default() };
    c.send(FromApp::SaveAutomation { id: Some("r5".into()), draft: draft.clone() });
    c.expect("save done", |m| matches!(m, ToApp::Done { id, error: None, .. } if id == "r5"));
    assert_eq!(app.recv_timeout(Duration::from_secs(1)).unwrap(), yh_server::Action::SaveAutomation { draft });

    c.send(FromApp::DeleteAutomation { id: Some("r6".into()), automation_id: "auto-1".into() });
    c.expect("delete done", |m| matches!(m, ToApp::Done { id, error: None, .. } if id == "r6"));
    assert_eq!(app.recv_timeout(Duration::from_secs(1)).unwrap(), yh_server::Action::DeleteAutomation { automation_id: "auto-1".into() });
}

/// The phone's server and the command line's (`yh.sock`) share one engine, and each numbers its
/// clients from 1: a snapshot one server's client asked for never reaches the other's.
#[test]
fn a_snapshot_goes_only_to_the_client_that_asked() {
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = temp_dir("crossed");
    let db = std::sync::Arc::new(Database::open(&dir).unwrap());
    let mut s = state("Fix checkout");
    s.threads.push(ThreadRecord { id: "t2".into(), json: br#"{"title":"Other"}"#.to_vec(), ..s.threads[0].clone() });
    db.save_state(s);
    db.save_rows("t1", 1, vec![(0, row("u0", "user", &"long ".repeat(2000)))]);
    db.save_rows("t2", 1, vec![(0, row("u1", "user", "other"))]);
    db.flush();
    let engine = yh_engine::start(Some(db.clone()));
    let (actions, _asked) = flume::unbounded::<yh_server::Asked>();
    let links = || Some(yh_server::Links { engine: engine.clone(), actions: actions.clone(), browser: None, voice: None });
    // The phone: client 1 of the network server, on the list only.
    let mut phone = Client::connect(&start_with(&dir, None, links())).unwrap();
    phone.expect("hello", |m| matches!(m, ToApp::Hello { .. }));
    phone.send(FromApp::SubscribeApp { threads_hash: None, options_hash: None, automations_hash: None, compact_commands: false, automation_changes: false, threads_live: false, lean: false, threads_delta: false, settled_later: false, commands_later: false });
    phone.expect("threads", |m| matches!(m, ToApp::Threads { .. }));
    // `yh`: client 1 of the local server, opening both threads.
    let socket = yh_server::wire::local_socket(&dir);
    let listener = UnixListener::bind(&socket).unwrap();
    let (data, local_links) = (dir.clone(), links());
    std::thread::spawn(move || yh_server::serve_local(listener, data, yh_server::Options { name: "test".into(), ..Default::default() }, local_links).unwrap());
    let (mut ws, _) = tungstenite::client("ws://localhost/", UnixStream::connect(&socket).unwrap()).unwrap();
    ws.get_ref().set_read_timeout(Some(Duration::from_millis(100))).unwrap();
    let mut snapshots = 0;
    for thread in ["t1", "t2"] {
        ws.send(Message::text(serde_json::to_string(&FromApp::SubscribeThread { thread: thread.into(), limit: None, known: None, known_rev: None, slim: false, patches: false, lean: false }).unwrap())).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until {
            if let Ok(Message::Text(t)) = ws.read()
                && matches!(serde_json::from_str(&t).unwrap(), ToApp::Snapshot { thread: ref s, .. } if s == thread)
            {
                snapshots += 1;
                break;
            }
        }
    }
    assert_eq!(snapshots, 2, "the command line gets its snapshots");
    let (mut stray, until) = (0, Instant::now() + Duration::from_secs(1));
    while Instant::now() < until {
        match phone.0.read() {
            Ok(Message::Text(t)) if matches!(serde_json::from_str(&t).unwrap(), ToApp::Snapshot { .. } | ToApp::RowsChanged { .. }) => stray += t.len(),
            Ok(_) => {}
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(e) => panic!("{e}"),
        }
    }
    assert_eq!(stray, 0, "bytes of the command line's rows that reached the phone");
}

/// A thread record kept as TEXT (an older writer, a hand edit) lists like any other, and one that
/// can't be read leaves the rest of the list alone.
#[test]
fn a_thread_stored_as_text_still_lists() {
    let dir = temp_dir("text");
    let db = Database::open(&dir).unwrap();
    let mut s = state("As text");
    s.threads.push(ThreadRecord { id: "t2".into(), json: br#"{"title":"As blob"}"#.to_vec(), ..s.threads[0].clone() });
    s.threads.push(ThreadRecord { id: "t3".into(), json: br#"{"title":"No project"}"#.to_vec(), ..s.threads[0].clone() });
    db.save_state(s);
    db.flush();
    drop(db);
    let c = rusqlite::Connection::open(dir.join("harness.sqlite")).unwrap();
    c.execute("UPDATE threads SET json = CAST(json AS TEXT) WHERE id = 't1'", []).unwrap();
    c.execute("UPDATE projects SET json = CAST(json AS TEXT)", []).unwrap();
    c.execute("UPDATE threads SET json = 42 WHERE id = 't3'", []).unwrap();
    drop(c);
    let mut client = Client::connect(&start(&dir, None)).unwrap();
    client.expect("hello", |m| matches!(m, ToApp::Hello { .. }));
    client.send(FromApp::SubscribeApp { threads_hash: None, options_hash: None, automations_hash: None, compact_commands: false, automation_changes: false, threads_live: false, lean: false, threads_delta: false, settled_later: false, commands_later: false });
    let ToApp::Threads { projects, threads, .. } = client.expect("threads", |m| matches!(m, ToApp::Threads { .. })) else { unreachable!() };
    assert_eq!(projects.first().map(|p| p.name.as_str()), Some("shop"));
    let titles: Vec<&str> = threads.iter().map(|t| t.title.as_str()).collect();
    assert!(titles.contains(&"As text") && titles.contains(&"As blob"), "{titles:?}");
}

/// Every message `want` picks for `time`, skipping others.
fn gather(c: &mut Client, time: Duration, want: impl Fn(&ToApp) -> bool) -> Vec<ToApp> {
    let (mut got, until) = (vec![], Instant::now() + time);
    while Instant::now() < until {
        match c.next() {
            Ok(Some(m)) if want(&m) => got.push(m),
            Ok(_) => {}
            Err(e) => panic!("{e}"),
        }
    }
    got
}

/// New threads go out one by one, not as the whole list again; a thread only saved again (its
/// `updated_at`) isn't sent at once, and a rename is.
#[test]
fn the_list_changes_by_thread() {
    let dir = temp_dir("upserts");
    let db = Database::open(&dir).unwrap();
    let base = state("First");
    db.save_state(base.clone());
    db.flush();
    let mut c = Client::connect(&start(&dir, None)).unwrap();
    c.expect("hello", |m| matches!(m, ToApp::Hello { .. }));
    c.send(FromApp::SubscribeApp { threads_hash: None, options_hash: None, automations_hash: None, compact_commands: false, automation_changes: false, threads_live: false, lean: false, threads_delta: false, settled_later: false, commands_later: false });
    c.expect("threads", |m| matches!(m, ToApp::Threads { .. }));
    let mut s = base.clone();
    for i in 2..=6 {
        s.threads.insert(0, ThreadRecord { id: format!("t{i}"), json: format!(r#"{{"title":"New {i}","createdAt":"2026-11-09T10:00:0{i}Z"}}"#).into_bytes(), ..base.threads[0].clone() });
    }
    db.save_state(s.clone());
    db.flush();
    let got = gather(&mut c, Duration::from_millis(1500), |m| matches!(m, ToApp::Threads { .. } | ToApp::ThreadUpserted { .. }));
    let lists = got.iter().filter(|m| matches!(m, ToApp::Threads { .. })).count();
    let mut upserted: Vec<String> = got.iter().filter_map(|m| if let ToApp::ThreadUpserted { thread, .. } = m { Some(thread.id.clone()) } else { None }).collect();
    upserted.sort();
    assert_eq!((lists, upserted), (0, vec!["t2".to_string(), "t3".into(), "t4".into(), "t5".into(), "t6".into()]));

    // Only saved again (as a streaming thread is): once, then not again within the minute.
    s.threads.last_mut().unwrap().updated_at = Some(1_700_000_050.0);
    db.save_state(s.clone());
    db.flush();
    let got = gather(&mut c, Duration::from_millis(1200), |m| matches!(m, ToApp::Threads { .. } | ToApp::ThreadUpserted { .. }));
    assert_eq!(got.len(), 1, "{got:?}");
    s.threads.last_mut().unwrap().updated_at = Some(1_700_000_100.0);
    db.save_state(s.clone());
    db.flush();
    let got = gather(&mut c, Duration::from_millis(1200), |m| matches!(m, ToApp::Threads { .. } | ToApp::ThreadUpserted { .. }));
    assert!(got.is_empty(), "{got:?}");
    // Renamed: at once, with the newer time.
    s.threads.last_mut().unwrap().json = br#"{"title":"Renamed","createdAt":"2026-11-09T10:00:00Z"}"#.to_vec();
    db.save_state(s.clone());
    db.flush();
    let ToApp::ThreadUpserted { thread, .. } = c.expect("rename", |m| matches!(m, ToApp::ThreadUpserted { .. })) else { unreachable!() };
    assert_eq!((thread.title.as_str(), thread.updated_at), ("Renamed", 1_700_000_100_000.0));
    // Gone: removed, not the list again.
    s.threads.remove(0);
    db.save_state(s);
    db.flush();
    let got = gather(&mut c, Duration::from_millis(1200), |m| matches!(m, ToApp::Threads { .. } | ToApp::ThreadRemoved { .. }));
    assert!(matches!(&got[..], [ToApp::ThreadRemoved { id, .. }] if id == "t6"), "{got:?}");
}

/// With the engine, a turn's start and end are the thread's only list changes: `active` follows
/// `running`, with no second upsert seconds after the turn ends.
#[test]
fn a_turn_is_two_list_changes() {
    use yh_engine::Command;
    let dir = temp_dir("turn-upserts");
    let db = std::sync::Arc::new(Database::open(&dir).unwrap());
    db.save_state(state("Fix checkout"));
    db.save_rows("t1", 1, vec![(0, row("u0", "user", "earlier"))]);
    db.flush();
    let engine = yh_engine::start(Some(db.clone()));
    let (actions, _asked) = flume::unbounded::<yh_server::Asked>();
    let mut c = Client::connect(&start_with(&dir, None, Some(yh_server::Links { engine: engine.clone(), actions, browser: None, voice: None }))).unwrap();
    c.expect("hello", |m| matches!(m, ToApp::Hello { .. }));
    c.send(FromApp::SubscribeApp { threads_hash: None, options_hash: None, automations_hash: None, compact_commands: false, automation_changes: false, threads_live: false, lean: false, threads_delta: false, settled_later: false, commands_later: false });
    c.expect("threads", |m| matches!(m, ToApp::Threads { .. }));
    let t = || "t1".to_string();
    engine.send(Command::Send { thread: t(), text: "go".into(), attachments: vec![], message_id: "u1".into(), timing: yh_core::claude::Timing::Steer, effort: None, deliver: None });
    let start = yh_core::claude::Event::BlockStart { message: "m".into(), index: 0, parent: None, kind: yh_core::claude::BlockKind::Text };
    engine.send(Command::Events { thread: t(), events: vec![start, delta("m", "Hel")] });
    std::thread::sleep(Duration::from_millis(300));
    engine.send(Command::Events { thread: t(), events: vec![delta("m", "lo"), yh_core::claude::Event::Done { is_error: false, text: String::new() }] });
    let got = gather(&mut c, Duration::from_secs(6), |m| matches!(m, ToApp::Threads { .. } | ToApp::ThreadUpserted { .. }));
    let seen: Vec<(bool, bool)> = got.iter().filter_map(|m| if let ToApp::ThreadUpserted { thread, .. } = m { Some((thread.running, thread.active)) } else { None }).collect();
    assert_eq!(seen, [(true, true), (false, false)], "{got:?}");
}

/// A client that compresses as the phone's URLSessionWebSocketTask does (permessage-deflate).
struct Zipped {
    ws: WebSocket<MaybeTlsStream<TcpStream>>,
    z: yh_server::deflate::Deflate,
    /// Bytes of payload on the wire, per message type.
    wire: Vec<(String, usize, usize)>,
}

impl Zipped {
    fn connect(url: &str) -> (Zipped, Option<String>) {
        use tungstenite::client::IntoClientRequest;
        let mut request = url.into_client_request().unwrap();
        request.headers_mut().insert("Sec-WebSocket-Extensions", "permessage-deflate; client_max_window_bits".parse().unwrap());
        let (mut ws, response) = tungstenite::connect(request).unwrap();
        let answer = response.headers().get("Sec-WebSocket-Extensions").map(|v| v.to_str().unwrap().to_string());
        ws.set_config(|c| c.accept_compressed = true);
        if let MaybeTlsStream::Plain(s) = ws.get_ref() {
            s.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        }
        (Zipped { ws, z: Default::default(), wire: vec![] }, answer)
    }

    /// `m` compressed, in `parts` frames (RSV1 on the first only, as the RFC has it).
    fn send(&mut self, m: FromApp, parts: usize) {
        use tungstenite::protocol::frame::{Frame, coding::{Data, OpCode}};
        let packed = self.z.compress(serde_json::to_string(&m).unwrap().as_bytes());
        let size = packed.len().div_ceil(parts);
        let chunks: Vec<&[u8]> = packed.chunks(size).collect();
        for (i, chunk) in chunks.iter().enumerate() {
            let op = if i == 0 { OpCode::Data(Data::Text) } else { OpCode::Data(Data::Continue) };
            let mut f = Frame::message(chunk.to_vec(), op, i + 1 == chunks.len());
            f.header_mut().rsv1 = i == 0;
            self.ws.write(Message::Frame(f)).unwrap();
        }
        self.ws.flush().unwrap();
    }

    fn expect(&mut self, what: &str, want: impl Fn(&ToApp) -> bool) -> ToApp {
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until {
            let (text, wire) = match self.ws.read() {
                Ok(Message::Frame(f)) if f.header().rsv1 => {
                    let wire = f.payload().len();
                    (String::from_utf8(self.z.decompress(f.payload(), 64 << 20).unwrap()).unwrap(), wire)
                }
                Ok(Message::Text(t)) => (t.to_string(), t.len()),
                Ok(_) => continue,
                Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => continue,
                Err(e) => panic!("waiting for {what}: {e}"),
            };
            let m: ToApp = serde_json::from_str(&text).unwrap();
            let kind = serde_json::to_value(&m).unwrap()["type"].as_str().unwrap_or("?").to_string();
            self.wire.push((kind, wire, text.len()));
            if want(&m) {
                return m;
            }
        }
        panic!("no {what} within 5 s");
    }
}

/// permessage-deflate, as every installed phone offers it: answered, the server's messages
/// compressed in one stream (a row sent again costs only what's new), the client's compressed
/// and fragmented ones understood. A client that doesn't offer it (the command line, older
/// tools) gets plain text; the setting turns it off.
#[test]
fn messages_are_compressed_for_clients_that_offer_it() {
    let dir = temp_dir("deflate");
    let db = Database::open(&dir).unwrap();
    db.save_state(state("Fix checkout"));
    let long = "Streaming words of a long reply, each copy a little longer. ".repeat(170);
    db.save_rows("t1", 2, vec![(0, row("u1", "user", "hi")), (1, row("a1", "assistant", &long))]);
    db.flush();
    let url = start(&dir, None);
    let (mut c, answer) = Zipped::connect(&url);
    assert_eq!(answer.as_deref(), Some(yh_server::deflate::ANSWER));
    c.expect("hello", |m| matches!(m, ToApp::Hello { .. }));
    c.send(FromApp::SubscribeApp { threads_hash: None, options_hash: None, automations_hash: None, compact_commands: false, automation_changes: false, threads_live: false, lean: false, threads_delta: false, settled_later: false, commands_later: false }, 1);
    c.expect("threads", |m| matches!(m, ToApp::Threads { threads, .. } if threads.len() == 1));
    c.send(FromApp::SubscribeThread { thread: "t1".into(), limit: None, known: None, known_rev: None, slim: false, patches: false, lean: false }, 3);
    c.expect("snapshot", |m| matches!(m, ToApp::Snapshot { rows, .. } if rows.len() == 2));
    db.save_rows("t1", 2, vec![(1, row("a1", "assistant", &format!("{long}And one more.")))]);
    db.flush();
    c.expect("the row again", |m| matches!(m, ToApp::RowsChanged { rows, .. } if rows[0].text.ends_with("one more.")));
    let (_, wire, payload) = c.wire.iter().rev().find(|(k, ..)| k == "rows_changed").unwrap().clone();
    assert!(payload > 10_000 && wire < 1000, "a 10 KB row again: {wire} B on the wire for {payload} B");

    // Not offered: plain text, as before.
    let mut plain = Client::connect(&url).unwrap();
    plain.expect("hello", |m| matches!(m, ToApp::Hello { .. }));

    // Turned off: not answered.
    let off = temp_dir("deflate-off");
    let db = Database::open(&off).unwrap();
    let mut s = state("Off");
    s.values.insert("phonesDeflate".into(), b"false".to_vec());
    db.save_state(s);
    db.flush();
    let (mut c, answer) = Zipped::connect(&start(&off, None));
    assert_eq!(answer, None);
    c.expect("hello", |m| matches!(m, ToApp::Hello { .. }));
}

/// The files a reply names are linked in its finished copy, not in each copy while it streams.
#[test]
fn a_finished_reply_links_its_files() {
    use yh_engine::Command;
    let dir = temp_dir("links");
    let folder = dir.join("shop");
    std::fs::create_dir_all(folder.join("src")).unwrap();
    std::fs::write(folder.join("src/app.rs"), "").unwrap();
    let db = std::sync::Arc::new(Database::open(&dir).unwrap());
    let mut s = state("Fix checkout");
    s.projects[0].1 = format!(r#"{{"name":"shop","path":"{}"}}"#, folder.display()).into_bytes();
    db.save_state(s);
    db.save_rows("t1", 1, vec![(0, row("u0", "user", "earlier"))]);
    db.flush();
    let engine = yh_engine::start(Some(db.clone()));
    let (actions, _asked) = flume::unbounded::<yh_server::Asked>();
    let mut c = Client::connect(&start_with(&dir, None, Some(yh_server::Links { engine: engine.clone(), actions, browser: None, voice: None }))).unwrap();
    c.expect("hello", |m| matches!(m, ToApp::Hello { .. }));
    c.send(FromApp::SubscribeThread { thread: "t1".into(), limit: None, known: None, known_rev: None, slim: false, patches: false, lean: false });
    c.expect("snapshot", |m| matches!(m, ToApp::Snapshot { .. }));
    let t = || "t1".to_string();
    engine.send(Command::Send { thread: t(), text: "go".into(), attachments: vec![], message_id: "u1".into(), timing: yh_core::claude::Timing::Steer, effort: None, deliver: None });
    let start = yh_core::claude::Event::BlockStart { message: "m".into(), index: 0, parent: None, kind: yh_core::claude::BlockKind::Text };
    engine.send(Command::Events { thread: t(), events: vec![start, delta("m", "See `src/app.rs`")] });
    let ToApp::RowsChanged { rows, .. } = c.expect("streaming", |m| matches!(m, ToApp::RowsChanged { rows, .. } if rows.iter().any(|r| r.seq == 2 && r.text.contains("app.rs")))) else { unreachable!() };
    assert!(rows.iter().all(|r| r.files.is_empty()), "no links while it streams");
    engine.send(Command::Events { thread: t(), events: vec![delta("m", " for the fix."), yh_core::claude::Event::Done { is_error: false, text: String::new() }] });
    let ToApp::RowsChanged { rows, .. } = c.expect("finished", |m| matches!(m, ToApp::RowsChanged { rows, .. } if rows.iter().any(|r| r.seq == 2 && r.text.ends_with("fix.") && !r.files.is_empty()))) else { unreachable!() };
    let reply = rows.iter().find(|r| r.seq == 2).unwrap();
    assert_eq!(reply.files[0].path, "src/app.rs");
}

/// A reply that grows in a background thread (deltas of `chunk` every 10 ms) until `stop` is set.
fn keep_streaming(engine: yh_engine::EngineHandle, thread: &str, chunk: usize, stop: std::sync::Arc<std::sync::atomic::AtomicBool>) -> std::thread::JoinHandle<()> {
    use yh_engine::Command;
    let thread = thread.to_string();
    engine.send(Command::Send { thread: thread.clone(), text: "go".into(), attachments: vec![], message_id: format!("u-{thread}"), timing: yh_core::claude::Timing::Steer, effort: None, deliver: None });
    let start = yh_core::claude::Event::BlockStart { message: "m".into(), index: 0, parent: None, kind: yh_core::claude::BlockKind::Text };
    engine.send(Command::Events { thread: thread.clone(), events: vec![start] });
    std::thread::spawn(move || {
        let words = "streamed words ".repeat(chunk / 15 + 1)[..chunk].to_string();
        while !stop.load(std::sync::atomic::Ordering::Relaxed) {
            engine.send(Command::Events { thread: thread.clone(), events: vec![delta("m", &words)] });
            std::thread::sleep(Duration::from_millis(10));
        }
    })
}

fn two_threads(name: &str) -> (std::path::PathBuf, std::sync::Arc<Database>) {
    let dir = temp_dir(name);
    let db = std::sync::Arc::new(Database::open(&dir).unwrap());
    let mut s = state("Streaming");
    s.threads.push(ThreadRecord { id: "t2".into(), json: br#"{"title":"Other"}"#.to_vec(), ..s.threads[0].clone() });
    db.save_state(s);
    db.save_rows("t1", 1, vec![(0, row("u0", "user", "earlier"))]);
    db.save_rows("t2", 1, vec![(0, row("u1", "user", "other"))]);
    db.flush();
    (dir, db)
}

/// A client whose socket takes in little at a time (a 16 KB receive buffer, set before it
/// connects), as a slow link holds little in flight.
fn connect_slow(url: &str) -> Client {
    use std::os::fd::FromRawFd;
    let port: u16 = url.trim_end_matches('/').rsplit(':').next().unwrap().parse().unwrap();
    let stream = unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
        let size: libc::c_int = 16 * 1024;
        libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_RCVBUF, &size as *const _ as *const libc::c_void, std::mem::size_of_val(&size) as libc::socklen_t);
        let mut addr: libc::sockaddr_in = std::mem::zeroed();
        addr.sin_family = libc::AF_INET as libc::sa_family_t;
        addr.sin_port = port.to_be();
        addr.sin_addr.s_addr = u32::from(std::net::Ipv4Addr::LOCALHOST).to_be();
        assert_eq!(libc::connect(fd, &addr as *const _ as *const libc::sockaddr, std::mem::size_of_val(&addr) as libc::socklen_t), 0);
        TcpStream::from_raw_fd(fd)
    };
    stream.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
    let (ws, _) = tungstenite::client(url, MaybeTlsStream::Plain(stream)).unwrap();
    Client(ws, None, Default::default(), 0)
}

/// A client on a slow link watching a long reply stream opens another thread: its snapshot comes
/// within moments, not behind every stale copy of the growing row, and it isn't dropped. Over the
/// local socket, whose small buffers (unlike loopback TCP's) hold little in flight, as a slow
/// link does; the connection's code is the same.
#[test]
fn a_slow_client_gets_its_snapshot_soon() {
    use std::os::unix::net::{UnixListener, UnixStream};
    let (dir, db) = two_threads("slow");
    let engine = yh_engine::start(Some(db.clone()));
    let (actions, _asked) = flume::unbounded::<yh_server::Asked>();
    let socket = yh_server::wire::local_socket(&dir);
    let listener = UnixListener::bind(&socket).unwrap();
    let (data, links) = (dir.clone(), Some(yh_server::Links { engine: engine.clone(), actions, browser: None, voice: None }));
    // Pinged often and given up on soon: a client that reads slowly sends nothing for seconds
    // (its pongs wait behind what it hasn't read), but it takes what it's sent, so it stays.
    let keepalive = yh_server::Keepalive { ping: Duration::from_millis(300), silent: Duration::from_millis(1500), stalled: Duration::from_secs(30) };
    std::thread::spawn(move || yh_server::serve_local(listener, data, yh_server::Options { name: "test".into(), keepalive: Some(keepalive), ..Default::default() }, links).unwrap());
    let (mut ws, _) = tungstenite::client("ws://localhost/", UnixStream::connect(&socket).unwrap()).unwrap();
    ws.get_ref().set_read_timeout(Some(Duration::from_millis(100))).unwrap();
    let send = |ws: &mut WebSocket<UnixStream>, m: FromApp| ws.send(Message::text(serde_json::to_string(&m).unwrap())).unwrap();
    // Reads at about 40 KB/s; returns when `want` comes, and how many copies of row 2 it read.
    let read_slowly = |ws: &mut WebSocket<UnixStream>, until: Instant, want: &dyn Fn(&ToApp) -> bool| -> (Option<Instant>, Vec<i64>) {
        let mut revs = vec![];
        while Instant::now() < until {
            match ws.read() {
                Ok(Message::Text(t)) => {
                    std::thread::sleep(Duration::from_secs_f64(t.len() as f64 / 40_000.0));
                    let m: ToApp = serde_json::from_str(&t).unwrap();
                    if let ToApp::RowsChanged { rows, .. } = &m {
                        revs.extend(rows.iter().filter(|r| r.seq == 2).map(|r| r.rev));
                    }
                    if want(&m) {
                        return (Some(Instant::now()), revs);
                    }
                }
                Ok(_) => {}
                Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                Err(e) => panic!("dropped: {e}"),
            }
        }
        (None, revs)
    };
    send(&mut ws, FromApp::SubscribeThread { thread: "t1".into(), limit: None, known: None, known_rev: None, slim: false, patches: false, lean: false });
    read_slowly(&mut ws, Instant::now() + Duration::from_secs(5), &|m| matches!(m, ToApp::Snapshot { .. }));
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let streaming = keep_streaming(engine.clone(), "t1", 100, stop.clone());
    // 4 s while the reply grows (10 KB/s of new text, the whole row ten times a second: 400 KB/s
    // once it's 40 KB), then the other thread.
    let (_, revs) = read_slowly(&mut ws, Instant::now() + Duration::from_secs(4), &|_| false);
    let asked = Instant::now();
    send(&mut ws, FromApp::SubscribeThread { thread: "t2".into(), limit: None, known: None, known_rev: None, slim: false, patches: false, lean: false });
    let (got, _) = read_slowly(&mut ws, asked + Duration::from_secs(20), &|m| matches!(m, ToApp::Snapshot { thread, .. } if thread == "t2"));
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    streaming.join().unwrap();
    let waited = got.map(|g| g - asked);
    let skipped = revs.windows(2).filter(|w| w[1] > w[0] + 1).count();
    eprintln!("slow client: {} copies read in 4 s, {skipped} after skipping stale ones; the other thread's snapshot after {waited:?}", revs.len());
    assert!(waited.is_some_and(|w| w < Duration::from_secs(2)), "{waited:?}");
}

fn quick(keepalive: yh_server::Keepalive) -> yh_server::Options {
    yh_server::Options { name: "test".into(), keepalive: Some(keepalive), ..Default::default() }
}

fn serve_with(dir: &std::path::Path, options: yh_server::Options, links: Option<yh_server::Links>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let dir = dir.to_path_buf();
    std::thread::spawn(move || yh_server::serve(listener, dir, options, links).unwrap());
    format!("ws://127.0.0.1:{port}/")
}

/// A phone that stopped reading (gone without closing, a dead route) is closed once nothing has
/// been written to it for the write deadline, and one that never answers pings once it's been
/// silent too long; one that answers stays.
#[test]
fn dead_clients_are_closed_live_ones_stay() {
    let (dir, db) = two_threads("dead");
    let engine = yh_engine::start(Some(db.clone()));
    let (actions, _asked) = flume::unbounded::<yh_server::Asked>();
    let keepalive = yh_server::Keepalive { ping: Duration::from_millis(300), silent: Duration::from_secs(60), stalled: Duration::from_secs(2) };
    let url = serve_with(&dir, quick(keepalive), Some(yh_server::Links { engine: engine.clone(), actions: actions.clone(), browser: None, voice: None }));
    let mut c = connect_slow(&url);
    c.expect("hello", |m| matches!(m, ToApp::Hello { .. }));
    c.send(FromApp::SubscribeThread { thread: "t1".into(), limit: None, known: None, known_rev: None, slim: false, patches: false, lean: false });
    c.expect("snapshot", |m| matches!(m, ToApp::Snapshot { .. }));
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let streaming = keep_streaming(engine.clone(), "t1", 2000, stop.clone());
    // Stops reading.
    std::thread::sleep(Duration::from_secs(6));
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    streaming.join().unwrap();
    assert!(c.closed_within(Duration::from_secs(10)), "a client that stopped reading is still served");

    // Silent: answers nothing (a raw socket after the handshake), closed after `silent`.
    let keepalive = yh_server::Keepalive { ping: Duration::from_millis(200), silent: Duration::from_millis(1500), stalled: Duration::from_secs(30) };
    let url = serve_with(&dir, quick(keepalive), None);
    let mut live = Client::connect(&url).unwrap();
    live.expect("hello", |m| matches!(m, ToApp::Hello { .. }));
    let (ws, _) = tungstenite::connect(&url).unwrap();
    let MaybeTlsStream::Plain(mut raw) = ws.into_inner() else { unreachable!() };
    raw.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
    let (mut closed, until) = (false, Instant::now() + Duration::from_secs(5));
    let mut buf = [0u8; 4096];
    while Instant::now() < until && !closed {
        use std::io::Read;
        closed = match raw.read(&mut buf) {
            Ok(0) => true,
            Ok(_) => false,
            Err(e) => !matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut),
        };
        // The live one goes on reading, which answers the server's pings.
        let _ = live.0.read();
    }
    assert!(closed, "a client that never answers is still served");
    // The one that reads (and so answers pings) is still there.
    live.send(FromApp::Search { query: "earlier".into() });
    live.expect("still served", |m| matches!(m, ToApp::SearchResults { .. }));
}

/// What comes for a client between its requests (here a transcript written out aside) goes out
/// at once, not on the next turn of a polling loop.
#[test]
fn pushes_go_out_at_once() {
    let dir = temp_dir("push");
    let db = std::sync::Arc::new(Database::open(&dir).unwrap());
    db.save_state(state("t"));
    db.flush();
    let engine = yh_engine::start(Some(db.clone()));
    let (actions, _asked) = flume::unbounded::<yh_server::Asked>();
    let mut c = Client::connect(&start_with(&dir, None, Some(yh_server::Links { engine, actions, browser: None, voice: Some(std::sync::Arc::new(Ears)) }))).unwrap();
    c.expect("hello", |m| matches!(m, ToApp::Hello { .. }));
    if let MaybeTlsStream::Plain(s) = c.0.get_ref() {
        s.set_read_timeout(Some(Duration::from_millis(1))).unwrap();
    }
    let mut waits = vec![];
    for i in 0..20 {
        let key = format!("k{i}");
        let asked = Instant::now();
        c.send(FromApp::Transcribe { key: key.clone(), thread: None, audio: "AEAAwA==".into() });
        c.expect("transcript", |m| matches!(m, ToApp::Transcript { key: k, .. } if *k == key));
        waits.push(asked.elapsed());
    }
    let mean = waits.iter().sum::<Duration>() / waits.len() as u32;
    eprintln!("push latency: mean {mean:?}");
    assert!(mean < Duration::from_millis(4), "{mean:?}");
}

fn many_threads(name: &str, n: usize) -> (std::path::PathBuf, std::sync::Arc<Database>) {
    let dir = temp_dir(name);
    let db = std::sync::Arc::new(Database::open(&dir).unwrap());
    let mut s = state("t1");
    for i in 2..=n {
        s.threads.push(ThreadRecord { id: format!("t{i}"), json: format!(r#"{{"title":"T{i}","settledAt":1700000000}}"#).into_bytes(), ..s.threads[0].clone() });
    }
    db.save_state(s);
    for i in 1..=n {
        db.save_rows(&format!("t{i}"), 3, (0..3).map(|k| (k, row(&format!("r{i}-{k}"), if k % 2 == 0 { "user" } else { "assistant" }, &format!("row {k} of t{i}")))).collect());
    }
    db.flush();
    (dir, db)
}

/// A thread nobody's working in opens from what's saved, without the engine: one snapshot and
/// one `live`, and the engine isn't asked for anything.
#[test]
fn an_idle_thread_opens_without_the_engine() {
    let (dir, db) = many_threads("idle-open", 3);
    let engine = yh_engine::start(Some(db.clone()));
    let watch = engine.subscribe();
    let (actions, _asked) = flume::unbounded::<yh_server::Asked>();
    let mut c = Client::connect(&start_with(&dir, None, Some(yh_server::Links { engine: engine.clone(), actions, browser: None, voice: None }))).unwrap();
    c.expect("hello", |m| matches!(m, ToApp::Hello { .. }));
    c.send(FromApp::SubscribeThread { thread: "t2".into(), limit: None, known: None, known_rev: None, slim: false, patches: false, lean: false });
    let ToApp::Snapshot { first_seq, count, rows, .. } = c.expect("snapshot", |m| matches!(m, ToApp::Snapshot { .. })) else { unreachable!() };
    assert_eq!((first_seq, count, rows.iter().map(|r| r.text.as_str()).collect::<Vec<_>>()), (0, 3, vec!["row 0 of t2", "row 1 of t2", "row 2 of t2"]));
    let lives = gather(&mut c, Duration::from_millis(500), |m| matches!(m, ToApp::Live { .. })).len();
    let asked = watch.try_iter().filter(|o| matches!(&**o, yh_engine::Output::Snapshot { thread, .. } if thread == "t2")).count();
    assert_eq!((lives, asked), (1, 0), "one live, and no snapshot asked of the engine");
}

/// Threads opened from what's saved while a turn starts in them at that moment, in every order
/// the two can take: the client still gets the turn's rows as they stream, whole.
#[test]
fn a_turn_starting_as_a_thread_opens_still_streams() {
    use yh_engine::Command;
    let n = 16;
    let (dir, db) = many_threads("race-open", n);
    let engine = yh_engine::start(Some(db.clone()));
    let (actions, _asked) = flume::unbounded::<yh_server::Asked>();
    // Each step of the open waits 20 ms, so the turn lands before it, between its steps, or after.
    let options = yh_server::Options { name: "test".into(), open_pause: Some(Duration::from_millis(20)), ..Default::default() };
    let url = serve_with(&dir, options, Some(yh_server::Links { engine: engine.clone(), actions, browser: None, voice: None }));
    for i in 1..=n {
        let thread = format!("t{i}");
        let mut c = Client::connect(&url).unwrap();
        c.expect("hello", |m| matches!(m, ToApp::Hello { .. }));
        c.send(FromApp::SubscribeThread { thread: thread.clone(), limit: None, known: None, known_rev: None, slim: false, patches: false, lean: false });
        std::thread::sleep(Duration::from_millis(4 * (i as u64 - 1)));
        engine.send(Command::Send { thread: thread.clone(), text: "go".into(), attachments: vec![], message_id: format!("u-{i}"), timing: yh_core::claude::Timing::Steer, effort: None, deliver: None });
        let start = yh_core::claude::Event::BlockStart { message: "m".into(), index: 0, parent: None, kind: yh_core::claude::BlockKind::Text };
        engine.send(Command::Events { thread: thread.clone(), events: vec![start, delta("m", "Hel")] });
        engine.send(Command::Events { thread: thread.clone(), events: vec![delta("m", "lo, world")] });
        // Its rows as the client ends up with them: the snapshot, then every change.
        let mut held: std::collections::BTreeMap<i64, String> = Default::default();
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until && held.get(&4).map(String::as_str) != Some("Hello, world") {
            if let Ok(Message::Text(t)) = c.0.read() {
                match serde_json::from_str(&t).unwrap() {
                    ToApp::Snapshot { rows, .. } | ToApp::RowsChanged { rows, .. } => {
                        for r in rows {
                            held.insert(r.seq, r.text);
                        }
                    }
                    _ => {}
                }
            }
        }
        assert_eq!((held.get(&3).map(String::as_str), held.get(&4).map(String::as_str)), (Some("go"), Some("Hello, world")), "thread {thread}: {held:?}");
        engine.send(Command::Events { thread: thread.clone(), events: vec![yh_core::claude::Event::Done { is_error: false, text: String::new() }] });
    }
}

fn subscribe_app(threads: Option<&str>, options: Option<&str>, automations: Option<&str>) -> FromApp {
    FromApp::SubscribeApp { threads_hash: threads.map(str::to_string), options_hash: options.map(str::to_string), automations_hash: automations.map(str::to_string), compact_commands: false, automation_changes: false, threads_live: false, lean: false, threads_delta: false, settled_later: false, commands_later: false }
}

/// Protocol 16 (`list_hash`): a phone that sends back the hashes of what it holds gets none of it
/// again, only what's working now (`threads_same`); a change moves the hash, and a phone with an
/// older one gets the list.
#[test]
fn a_quiet_reconnect_sends_no_list_options_or_automations() {
    use yh_engine::Command;
    let (dir, db) = many_threads("hashes", 3);
    let engine = yh_engine::start(Some(db.clone()));
    let (actions, _asked) = flume::unbounded::<yh_server::Asked>();
    let url = start_with(&dir, None, Some(yh_server::Links { engine: engine.clone(), actions, browser: None, voice: None }));
    let connect = || {
        let mut c = Client::connect(&url).unwrap();
        let ToApp::Hello { features, .. } = c.expect("hello", |m| matches!(m, ToApp::Hello { .. })) else { unreachable!() };
        assert!(features.iter().any(|f| f == "list_hash") && features.iter().any(|f| f == "known_rev"), "{features:?}");
        c
    };
    let mut a = connect();
    a.send(subscribe_app(None, None, None));
    let ToApp::Threads { hash: Some(list), .. } = a.expect("threads", |m| matches!(m, ToApp::Threads { .. })) else { panic!("no hash") };
    let ToApp::Options { hash: Some(options), .. } = a.expect("options", |m| matches!(m, ToApp::Options { .. })) else { panic!("no hash") };
    let ToApp::Automations { hash: Some(automations), .. } = a.expect("automations", |m| matches!(m, ToApp::Automations { .. })) else { panic!("no hash") };

    let mut b = connect();
    b.send(subscribe_app(Some(&list), Some(&options), Some(&automations)));
    let got = gather(&mut b, Duration::from_millis(800), |m| !matches!(m, ToApp::Power { .. }));
    let kinds: Vec<String> = got.iter().map(|m| serde_json::to_value(m).unwrap()["type"].as_str().unwrap().to_string()).collect();
    assert_eq!(kinds, ["threads_same", "limits"]);
    assert!(matches!(&got[0], ToApp::ThreadsSame { hash, live } if *hash == list && live.is_empty()));

    // Renamed on the Mac: the hash moves with the change.
    let mut s = StateRows { projects: vec![("p1".into(), br#"{"name":"shop","path":"/tmp/shop"}"#.to_vec())], ..Default::default() };
    for i in 1..=3 {
        let title = if i == 1 { "Renamed".to_string() } else { format!("T{i}") };
        let settled = if i == 1 { "" } else { r#","settledAt":1700000000"# };
        s.threads.push(ThreadRecord { id: format!("t{i}"), project_id: "p1".into(), updated_at: Some(1_700_000_000.0), session_id: None, json: format!(r#"{{"title":"{title}","createdAt":"2026-11-09T10:00:00Z"{settled}}}"#).into_bytes() });
    }
    db.save_state(s);
    db.flush();
    // The hash rides on the batch's last change.
    let batch = gather(&mut a, Duration::from_millis(1500), |m| matches!(m, ToApp::ThreadUpserted { .. }));
    assert!(batch.iter().any(|m| matches!(m, ToApp::ThreadUpserted { thread, .. } if thread.title == "Renamed")), "{batch:?}");
    let hashes: Vec<Option<String>> = batch.iter().map(|m| if let ToApp::ThreadUpserted { list_hash, .. } = m { list_hash.clone() } else { None }).collect();
    assert!(hashes[..hashes.len() - 1].iter().all(Option::is_none), "{hashes:?}");
    let moved = hashes.last().cloned().flatten().expect("the last carries the hash");
    assert_ne!(moved, list);
    let mut c = connect();
    c.send(subscribe_app(Some(&list), None, None));
    c.expect("the list again, for an old hash", |m| matches!(m, ToApp::Threads { hash: Some(h), .. } if *h == moved));

    // Working now: told with the list unchanged.
    engine.send(Command::Send { thread: "t1".into(), text: "go".into(), attachments: vec![], message_id: "u1".into(), timing: yh_core::claude::Timing::Steer, effort: None, deliver: None });
    a.expect("running", |m| matches!(m, ToApp::ThreadUpserted { thread, .. } if thread.running));
    let mut d = connect();
    d.send(subscribe_app(Some(&moved), None, None));
    d.expect("what's working", |m| matches!(m, ToApp::ThreadsSame { live, .. } if live.len() == 1 && live[0].id == "t1" && live[0].running));
}

/// `zstd`, `threads_live` and `settled_later` together, as the phone asks: binary frames from
/// one zstd stream; a whole list with each project's newest settled threads and the rest counted,
/// the rest sent when asked; what's working as `threads_live`, held a moment and sent as one.
#[test]
fn a_zstd_phone_gets_few_settled_threads_and_the_rest_when_asked() {
    use yh_engine::Command;
    let (dir, db) = many_threads("settled-later", 1);
    let mut s = StateRows { projects: vec![("p1".into(), br#"{"name":"shop","path":"/tmp/shop"}"#.to_vec())], ..Default::default() };
    for i in 0..9 {
        let settled = if i == 0 { String::new() } else { format!(r#","settledAt":"2026-11-09T11:0{i}:00Z""#) };
        s.threads.push(ThreadRecord { id: format!("t{i}"), project_id: "p1".into(), updated_at: Some(1_700_000_000.0), session_id: None, json: format!(r#"{{"title":"T{i}","createdAt":"2026-11-09T10:00:00Z"{settled}}}"#).into_bytes() });
    }
    db.save_state(s);
    db.flush();
    let engine = yh_engine::start(Some(db.clone()));
    let (actions, _asked) = flume::unbounded::<yh_server::Asked>();
    let url = start_with(&dir, None, Some(yh_server::Links { engine: engine.clone(), actions, browser: None, voice: None }));
    let url = format!("{url}{}codec=zstd", if url.contains('?') { "&" } else { "?" });
    let mut c = Client::connect(&url).unwrap();
    let ToApp::Zstream { id: stream, resumed: false } = c.expect("the stream", |m| matches!(m, ToApp::Zstream { .. })) else { panic!("a new stream first") };
    let ToApp::Hello { features, .. } = c.expect("hello", |m| matches!(m, ToApp::Hello { .. })) else { unreachable!() };
    for f in ["zstd", "threads_live", "settled_later", "lean_rows"] {
        assert!(features.iter().any(|x| x == f), "{f}: {features:?}");
    }
    c.send(FromApp::SubscribeApp { threads_hash: None, options_hash: None, automations_hash: None, compact_commands: true, automation_changes: true, threads_live: true, lean: true, threads_delta: true, settled_later: true, commands_later: true });
    let ToApp::Threads { threads, settled_more, .. } = c.expect("threads", |m| matches!(m, ToApp::Threads { .. })) else { unreachable!() };
    let mut ids: Vec<&str> = threads.iter().map(|t| t.id.as_str()).collect();
    ids.sort();
    assert_eq!(ids, ["t0", "t4", "t5", "t6", "t7", "t8"], "the live one and the 5 newest settled");
    assert_eq!(settled_more.get("p1"), Some(&3));
    // Options without the slash commands, which come when asked, and once only.
    let ToApp::Options { commands_hash: Some(held), command_table, .. } = c.expect("options", |m| matches!(m, ToApp::Options { .. })) else { panic!("options name their commands' hash") };
    assert!(command_table.is_empty());
    c.send(FromApp::Commands { hash: None });
    c.expect("the commands", |m| matches!(m, ToApp::Commands { hash, same: false, .. } if *hash == held));
    c.send(FromApp::Commands { hash: Some(held.clone()) });
    c.expect("the same", |m| matches!(m, ToApp::Commands { same: true, command_table, .. } if command_table.is_empty()));
    c.send(FromApp::SettledThreads { project: Some("p1".into()) });
    let ToApp::SettledThreads { project, threads } = c.expect("settled", |m| matches!(m, ToApp::SettledThreads { .. })) else { unreachable!() };
    assert_eq!((project.as_deref(), threads.len()), (Some("p1"), 8));
    assert!(threads.iter().all(|t| t.settled));
    // Working: told as threads_live, not the thread whole.
    engine.send(Command::Send { thread: "t0".into(), text: "go".into(), attachments: vec![], message_id: "u1".into(), timing: yh_core::claude::Timing::Steer, effort: None, deliver: None });
    c.expect("running", |m| matches!(m, ToApp::ThreadsLive { live } if live.iter().any(|l| l.id == "t0" && l.running)));

    // Back after a moment away: the stream goes on where it was, so the list costs little.
    c.0.close(None).unwrap();
    while c.0.read().is_ok() {}
    std::thread::sleep(Duration::from_millis(300));
    let again = format!("{url}&zstream={stream}&zat={}", c.3);
    let mut d = Client::reconnect(&again, c);
    d.expect("the stream taken up again", |m| matches!(m, ToApp::Zstream { resumed: true, .. }));
    d.expect("hello", |m| matches!(m, ToApp::Hello { .. }));
    d.send(FromApp::SubscribeApp { threads_hash: None, options_hash: None, automations_hash: None, compact_commands: true, automation_changes: true, threads_live: true, lean: true, threads_delta: true, settled_later: true, commands_later: true });
    d.expect("the list again", |m| matches!(m, ToApp::Threads { threads, .. } if threads.len() == 6));
    // A stream not read whole (or another's) isn't taken up: a new one.
    let mut e = Client::connect(&format!("{url}&zstream={stream}&zat=1")).unwrap();
    e.expect("a new stream", |m| matches!(m, ToApp::Zstream { resumed: false, .. }));
    e.expect("hello", |m| matches!(m, ToApp::Hello { .. }));
}

/// Protocol 16 (`known_rev`): a phone reopening a thread it holds, with the snapshot's
/// `saved_rev`, gets only the rows saved since (none when nothing changed).
#[test]
fn known_rev_resumes_with_only_what_changed() {
    let (dir, db) = many_threads("known-rev", 2);
    db.save_rows("t2", 10, (0..10).map(|k| (k, row(&format!("r{k}"), "assistant", &format!("row {k}")))).collect());
    db.flush();
    let engine = yh_engine::start(Some(db.clone()));
    let (actions, _asked) = flume::unbounded::<yh_server::Asked>();
    let url = start_with(&dir, None, Some(yh_server::Links { engine, actions, browser: None, voice: None }));
    let open = |known: Option<i64>, known_rev: Option<i64>| {
        let mut c = Client::connect(&url).unwrap();
        c.expect("hello", |m| matches!(m, ToApp::Hello { .. }));
        c.send(FromApp::SubscribeThread { thread: "t2".into(), limit: None, known, known_rev, slim: false, patches: false, lean: false });
        let ToApp::Snapshot { count, rows, saved_rev, .. } = c.expect("snapshot", |m| matches!(m, ToApp::Snapshot { .. })) else { unreachable!() };
        (count, rows.iter().map(|r| r.seq).collect::<Vec<_>>(), saved_rev)
    };
    let (count, rows, saved) = open(None, None);
    assert_eq!((count, rows.len()), (10, 10));
    let saved = saved.expect("a saved_rev");
    assert_eq!(open(Some(10), Some(saved)), (10, vec![], Some(saved)), "nothing changed: nothing sent");
    // Without `known_rev` (an older phone): the overlap, as before.
    assert_eq!(open(Some(10), None).1.len(), 10);
    db.save_rows("t2", 11, vec![(8, row("r8", "assistant", "row 8, edited")), (10, row("r10", "user", "new"))]);
    db.flush();
    let (count, rows, newer) = open(Some(10), Some(saved));
    assert_eq!((count, rows), (11, vec![8, 10]));
    assert!(newer.unwrap() > saved);
}

/// Protocol 16 (`slim`): rows cut for the transcript (a tool call to what it was about, no
/// result; thinking to its start), replies whole, `tool_result` bringing the whole row back;
/// a client that didn't ask gets rows whole.
#[test]
fn slim_rows_are_cut_and_come_back_whole() {
    let (dir, db) = many_threads("slim", 2);
    let tool = Row { tool_name: Some("Bash".into()), tool_input: Some(r#"{"command":"cargo test\nmore","description":"Run the tests","timeout":600000}"#.into()), tool_result: Some("ok\n".repeat(900)), ..row("x1", "tool", "") };
    let thinking = row("k1", "thinking", &"Let me think this through. ".repeat(30));
    db.save_rows("t2", 6, vec![(3, tool), (4, thinking.clone()), (5, row("a1", "assistant", &"A long reply. ".repeat(300)))]);
    db.flush();
    let engine = yh_engine::start(Some(db.clone()));
    let (actions, _asked) = flume::unbounded::<yh_server::Asked>();
    let url = start_with(&dir, None, Some(yh_server::Links { engine, actions, browser: None, voice: None }));
    let mut c = Client::connect(&url).unwrap();
    let ToApp::Hello { features, .. } = c.expect("hello", |m| matches!(m, ToApp::Hello { .. })) else { unreachable!() };
    assert!(features.iter().any(|f| f == "slim"));
    c.send(FromApp::SubscribeThread { thread: "t2".into(), limit: Some(40), known: None, known_rev: None, slim: true, patches: false, lean: false });
    let ToApp::Snapshot { rows, .. } = c.expect("snapshot", |m| matches!(m, ToApp::Snapshot { .. })) else { unreachable!() };
    let by = |seq: i64| rows.iter().find(|r| r.seq == seq).unwrap().clone();
    let (t, k, a) = (by(3), by(4), by(5));
    assert_eq!((t.slim, t.tool_result.as_deref(), t.tool_result_length, t.tool_input.as_deref()), (true, None, Some(2700), Some(r#"{"command":"cargo test"}"#)));
    assert_eq!((k.slim, k.text.chars().count(), k.text_length), (true, yh_server::slim::THINKING_HEAD, Some(thinking.text.chars().count() as i64)));
    assert!(!a.slim && a.text.len() > 4000, "replies whole");
    c.send(FromApp::Page { thread: "t2".into(), before_seq: 5, limit: Some(100), slim: true, lean: false });
    let ToApp::PageRows { rows, .. } = c.expect("page", |m| matches!(m, ToApp::PageRows { .. })) else { unreachable!() };
    assert!(rows.iter().find(|r| r.seq == 3).unwrap().slim);
    c.send(FromApp::ToolResult { thread: "t2".into(), seq: 4 });
    c.expect("thinking whole", |m| matches!(m, ToApp::ToolResult { seq: 4, text: Some(t), .. } if *t == thinking.text));
    c.send(FromApp::ToolResult { thread: "t2".into(), seq: 3 });
    c.expect("the call whole", |m| matches!(m, ToApp::ToolResult { seq: 3, input: Some(i), result: Some(r), text: None, .. } if i.contains("timeout") && r.len() == 2700));

    let mut whole = Client::connect(&url).unwrap();
    whole.expect("hello", |m| matches!(m, ToApp::Hello { .. }));
    whole.send(FromApp::SubscribeThread { thread: "t2".into(), limit: None, known: None, known_rev: None, slim: false, patches: false, lean: false });
    let ToApp::Snapshot { rows, .. } = whole.expect("snapshot", |m| matches!(m, ToApp::Snapshot { .. })) else { unreachable!() };
    assert!(rows.iter().all(|r| !r.slim) && rows.iter().find(|r| r.seq == 3).unwrap().tool_result.is_some());
}

/// Protocol 16 (`media_width`): a picture wider than the phone shows comes scaled down (JPEG); one
/// asked without a width, as it is.
#[test]
fn pictures_come_sized_for_the_phone() {
    use std::io::Cursor;
    let (dir, db) = many_threads("media", 2);
    let file = yh_core::attachments::path(&dir, "big.png");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    // A screenshot-like picture: 3000 x 2000, with detail (noise).
    let img = image::RgbImage::from_fn(3000, 2000, |x, y| image::Rgb([(x * 7 % 251) as u8, (y * 13 % 241) as u8, ((x ^ y) % 256) as u8]));
    let mut png = vec![];
    image::DynamicImage::ImageRgb8(img).write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
    std::fs::write(&file, &png).unwrap();
    db.save_rows("t2", 4, vec![(3, Row { attachments: Some(r#"["big.png"]"#.into()), ..row("u9", "user", "look") })]);
    db.flush();
    let mut c = Client::connect(&start(&dir, None)).unwrap();
    c.expect("hello", |m| matches!(m, ToApp::Hello { .. }));
    let ask = |c: &mut Client, width: Option<u32>| {
        c.send(FromApp::Media { thread: "t2".into(), seq: 3, index: 0, width });
        let ToApp::Media { media_type, data: Some(data), .. } = c.expect("picture", |m| matches!(m, ToApp::Media { .. })) else { panic!("no picture") };
        (media_type.unwrap(), data)
    };
    let (kind, whole) = ask(&mut c, None);
    assert_eq!(kind, "image/png");
    let (kind, small) = ask(&mut c, Some(1206));
    assert_eq!(kind, "image/jpeg");
    eprintln!("picture: {} B whole, {} B for 1206 px", whole.len(), small.len());
    assert!(small.len() * 3 < whole.len(), "{} vs {}", small.len(), whole.len());
}

/// Protocol 16 (`commands_table`): options with each distinct slash command once and each
/// project's as places in that table; the same hash as the whole message; a client that didn't
/// ask gets `commands` as before.
#[test]
fn slash_commands_go_out_once_each() {
    let dir = temp_dir("commands");
    let db = Database::open(&dir).unwrap();
    let mut s = state("t");
    s.projects.push(("p2".into(), br#"{"name":"api","path":"/tmp/api"}"#.to_vec()));
    let list: Vec<serde_json::Value> = (0..40).map(|i| serde_json::json!({"name": format!("cmd{i}"), "description": format!("Does thing {i}, at some length to look like a real one.")})).collect();
    let mut p2 = list.clone();
    p2.push(serde_json::json!({"name": "only-api", "description": "Just here."}));
    s.values.insert("slashCommands".into(), serde_json::to_vec(&serde_json::json!({"p1": list, "p2": p2})).unwrap());
    db.save_state(s);
    db.flush();
    let url = start(&dir, None);
    let options = |compact: bool| {
        let mut c = Client::connect(&url).unwrap();
        let ToApp::Hello { features, .. } = c.expect("hello", |m| matches!(m, ToApp::Hello { .. })) else { unreachable!() };
        assert!(features.iter().any(|f| f == "commands_table"));
        c.send(FromApp::SubscribeApp { threads_hash: None, options_hash: None, automations_hash: None, compact_commands: compact, automation_changes: false, threads_live: false, lean: false, threads_delta: false, settled_later: false, commands_later: false });
        let m = c.expect("options", |m| matches!(m, ToApp::Options { .. }));
        (serde_json::to_string(&m).unwrap().len(), m)
    };
    let (whole_len, whole) = options(false);
    let (compact_len, compact) = options(true);
    let (ToApp::Options { commands, hash: h1, .. }, ToApp::Options { commands: none, command_table, project_commands, hash: h2, .. }) = (&whole, &compact) else { unreachable!() };
    assert!(none.is_empty() && h1 == h2);
    // The app's own two (/btw, /mcp) and 40 shared, one more for the second project.
    assert_eq!((command_table.len(), project_commands["p1"].len(), project_commands["p2"].len()), (43, 42, 43));
    let rebuilt: Vec<String> = project_commands["p2"].iter().map(|&i| command_table[i as usize].name.clone()).collect();
    assert_eq!(rebuilt, commands["p2"].iter().map(|c| c.name.clone()).collect::<Vec<_>>());
    eprintln!("options: {whole_len} B whole, {compact_len} B with the table");
    assert!(compact_len * 10 < whole_len * 6);
}

/// Protocol 16 (`patches`): a growing reply goes to a client that asks as the text added, `at`
/// following on each time, and ends as a client taking whole rows has it. On a reply past
/// deflate's 32 KB window, the bytes on the wire for each.
#[test]
fn a_growing_reply_goes_as_the_text_added() {
    use yh_engine::Command;
    let (dir, db) = two_threads("patches");
    let engine = yh_engine::start(Some(db.clone()));
    let (actions, _asked) = flume::unbounded::<yh_server::Asked>();
    let url = start_with(&dir, None, Some(yh_server::Links { engine: engine.clone(), actions, browser: None, voice: None }));
    let open = |patches: bool| {
        let (mut c, _) = Zipped::connect(&url);
        c.expect("hello", |m| matches!(m, ToApp::Hello { .. }));
        c.send(FromApp::SubscribeThread { thread: "t1".into(), limit: None, known: None, known_rev: None, slim: false, patches, lean: false }, 1);
        c.expect("snapshot", |m| matches!(m, ToApp::Snapshot { .. }));
        c
    };
    let (mut patched, mut whole) = (open(true), open(false));
    engine.send(Command::Send { thread: "t1".into(), text: "go".into(), attachments: vec![], message_id: "u1".into(), timing: yh_core::claude::Timing::Steer, effort: None, deliver: None });
    let start = yh_core::claude::Event::BlockStart { message: "m".into(), index: 0, parent: None, kind: yh_core::claude::BlockKind::Text };
    engine.send(Command::Events { thread: "t1".into(), events: vec![start] });
    // A long reply: 240 pieces of 300 bytes, a few a tick, past 64 KB in all.
    // Varied words, as prose is (repeated filler would compress away and hide the window).
    let words = ["state", "thread", "mirror", "socket", "phone", "deflate", "window", "reply", "engine", "patch", "row", "tick", "client", "server", "bytes", "copy", "stream", "turn", "token", "frame"];
    let piece = |i: usize| {
        let mut x = (i as u64 + 1).wrapping_mul(6364136223846793005);
        let mut s = format!("Line {i:03}:");
        while s.len() < 300 {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            s.push(' ');
            s.push_str(words[(x >> 33) as usize % words.len()]);
            s.push_str(&format!("{}", (x >> 50) % 97));
        }
        s.push('\n');
        s
    };
    let mut want = String::new();
    for i in 0..240 {
        want.push_str(&piece(i));
        engine.send(Command::Events { thread: "t1".into(), events: vec![delta("m", &piece(i))] });
        std::thread::sleep(Duration::from_millis(12));
    }
    // What each ends with, and what it took.
    let follow = |c: &mut Zipped| {
        let mut text = String::new();
        let mut steps = 0;
        let until = Instant::now() + Duration::from_secs(10);
        while Instant::now() < until && text != want {
            match c.expect("rows", |m| matches!(m, ToApp::RowsChanged { .. } | ToApp::RowsPatched { .. })) {
                ToApp::RowsChanged { rows, .. } => {
                    if let Some(r) = rows.iter().find(|r| r.seq == 2) {
                        text = r.text.clone();
                    }
                }
                ToApp::RowsPatched { patches, .. } => {
                    for p in patches.iter().filter(|p| p.seq == 2) {
                        assert_eq!(p.at as usize, text.len(), "each patch follows on from the text held");
                        text.push_str(&p.text);
                    }
                }
                _ => {}
            }
            steps += 1;
        }
        let wire: usize = c.wire.iter().filter(|(k, ..)| k == "rows_changed" || k == "rows_patched").map(|(_, w, _)| *w).sum();
        let payload: usize = c.wire.iter().filter(|(k, ..)| k == "rows_changed" || k == "rows_patched").map(|(_, _, p)| *p).sum();
        (text == want, steps, wire, payload)
    };
    let (p_ok, p_steps, p_wire, p_payload) = follow(&mut patched);
    let (w_ok, w_steps, w_wire, w_payload) = follow(&mut whole);
    eprintln!("growing reply of {} B: patches {p_steps} messages, {p_wire} B on the wire ({p_payload} B of JSON); whole rows {w_steps}, {w_wire} B ({w_payload} B)", want.len());
    assert!(p_ok && w_ok, "both end with the whole reply");
    assert!(p_wire * 4 < w_wire, "past the window, patches are much smaller on the wire");
}

/// Protocol 16 (`automation_changes`): after the first whole, a client that asks gets
/// automations as what changed (a run added to one, one removed), a client that doesn't the
/// whole each time; both end holding the same. A move in the order goes whole; so does nothing
/// to a client whose hash matched, until something changes, and then only that.
#[test]
fn an_automation_changing_goes_alone() {
    let dir = temp_dir("automation-changes");
    let db = std::sync::Arc::new(Database::open(&dir).unwrap());
    let auto = |i: usize, runs: usize| {
        let runs: Vec<serde_json::Value> = (0..runs).map(|r| serde_json::json!({ "at": 1_700_000_000.0 + (i * 1000 + r) as f64, "threadId": format!("thread-{i}-{r}"), "status": "done", "triggerReason": "Every hour", "durationSecs": 42.0 })).collect();
        serde_json::json!({ "id": format!("auto-{i}"), "projectId": "p1", "isGlobal": false, "name": format!("Check number {i}"), "prompt": format!("Look over what changed in the repo since the last run and say what needs attention ({i})."), "trigger": { "type": "schedule", "schedule": { "kind": "every", "minutes": 60 } }, "enabled": true, "createdAt": 1700000000.0, "runs": runs })
    };
    let save = |autos: Vec<serde_json::Value>, paused: bool| {
        let mut s = state("t");
        s.values.insert("automations".into(), serde_json::to_vec(&autos).unwrap());
        s.values.insert("automationsPaused".into(), if paused { b"true".to_vec() } else { b"false".to_vec() });
        db.save_state(s);
        db.flush();
    };
    let mut autos: Vec<serde_json::Value> = (0..30).map(|i| auto(i, 25)).collect();
    save(autos.clone(), false);
    let engine = yh_engine::start(Some(db.clone()));
    let (actions, _asked) = flume::unbounded::<yh_server::Asked>();
    let url = start_with(&dir, None, Some(yh_server::Links { engine, actions, browser: None, voice: None }));
    let open = |changes: bool, hash: Option<String>| {
        let mut c = Client::connect(&url).unwrap();
        let ToApp::Hello { features, .. } = c.expect("hello", |m| matches!(m, ToApp::Hello { .. })) else { unreachable!() };
        assert!(features.iter().any(|f| f == "automation_changes"), "{features:?}");
        c.send(FromApp::SubscribeApp { threads_hash: None, options_hash: None, automations_hash: hash, compact_commands: false, automation_changes: changes, threads_live: false, lean: false, threads_delta: false, settled_later: false, commands_later: false });
        c
    };
    let whole = |c: &mut Client| {
        let ToApp::Automations { automations, hash, .. } = c.expect("automations", |m| matches!(m, ToApp::Automations { .. })) else { unreachable!() };
        (automations, hash)
    };
    let (mut old, mut new) = (open(false, None), open(true, None));
    let (mut held_old, hash) = whole(&mut old);
    let (mut held_new, _) = whole(&mut new);
    assert_eq!(held_old.len(), 30);
    let mut quiet = open(true, hash);
    let is_automations = |m: &ToApp| matches!(m, ToApp::Automations { .. } | ToApp::AutomationsChanged { .. });
    assert!(gather(&mut quiet, Duration::from_millis(500), is_automations).is_empty(), "held already");

    // The bytes of the whole and of what changed.
    let mut step = |autos: &[serde_json::Value], paused: bool, want: &str, old: &mut Client, new: &mut Client, quiet: &mut Client| {
        save(autos.to_vec(), paused);
        let o = old.expect("whole", is_automations);
        let ToApp::Automations { automations, .. } = &o else { panic!("{o:?}") };
        held_old = automations.clone();
        let m = new.expect("changes", is_automations);
        let kind = serde_json::to_value(&m).unwrap()["type"].as_str().unwrap().to_string();
        assert_eq!(kind, want, "{m:?}");
        match &m {
            ToApp::Automations { automations, .. } => held_new = automations.clone(),
            m => yh_server::wire::apply_automation_changes(&mut held_new, m),
        }
        assert_eq!(held_new, held_old);
        let q = quiet.expect("the client that held them", is_automations);
        assert_eq!(serde_json::to_value(&q).unwrap()["type"], want);
        (serde_json::to_string(&o).unwrap().len(), serde_json::to_string(&m).unwrap().len())
    };
    let (mut whole_bytes, mut change_bytes) = (0, 0);
    // A run added to one.
    autos[7] = auto(7, 26);
    let (w, c) = step(&autos, false, "automations_changed", &mut old, &mut new, &mut quiet);
    (whole_bytes, change_bytes) = (whole_bytes + w, change_bytes + c);
    // One removed, Pause All on.
    autos.remove(12);
    let (w, c) = step(&autos, true, "automations_changed", &mut old, &mut new, &mut quiet);
    (whole_bytes, change_bytes) = (whole_bytes + w, change_bytes + c);
    // One added at the end.
    autos.push(auto(40, 0));
    let (w, c) = step(&autos, true, "automations_changed", &mut old, &mut new, &mut quiet);
    (whole_bytes, change_bytes) = (whole_bytes + w, change_bytes + c);
    eprintln!("automations: {whole_bytes} B whole, {change_bytes} B as changes, over 3 changes");
    assert!(change_bytes * 10 < whole_bytes, "{change_bytes} vs {whole_bytes}");
    // The order moved: whole.
    autos.swap(0, 1);
    step(&autos, true, "automations", &mut old, &mut new, &mut quiet);
}

/// Actions sent over connections that keep dropping, each sent again until it's answered, as
/// `features::RESEND` lets a client do: the app takes every one once and in order, and a client
/// gets the same answer each time, from another server on the folder and after a restart too.
#[test]
fn a_dropping_connection_loses_and_doubles_nothing() {
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    let dir = temp_dir("drops");
    let db = Arc::new(Database::open(&dir).unwrap());
    db.save_state(state("Fix checkout"));
    db.flush();
    let engine = yh_engine::start(Some(db.clone()));
    // The app: makes a thread for each, numbered as they come, so one done twice shows.
    let taken = Arc::new(Mutex::new(Vec::<String>::new()));
    let (actions, asked) = flume::unbounded::<yh_server::Asked>();
    std::thread::spawn({
        let taken = taken.clone();
        move || {
            for a in asked {
                let yh_server::Action::NewThread { text, .. } = a.action else { panic!("{:?}", a.action) };
                let mut taken = taken.lock().unwrap();
                taken.push(text.unwrap());
                let made = format!("made-{}", taken.len());
                std::thread::sleep(Duration::from_millis(3));
                let _ = a.reply.send(Ok(Some(made)));
            }
        }
    });
    let serve = || {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}/", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let options = yh_server::Options { name: "test".into(), stop: Some(stop.clone()), ..Default::default() };
        let links = yh_server::Links { engine: engine.clone(), actions: actions.clone(), browser: None, voice: None };
        let dir = dir.clone();
        std::thread::spawn(move || yh_server::serve(listener, dir, options, Some(links)).unwrap());
        (url, stop)
    };
    let connect = |url: &str| {
        let mut c = Client::connect(url).unwrap();
        let ToApp::Hello { features, .. } = c.expect("hello", |m| matches!(m, ToApp::Hello { .. })) else { unreachable!() };
        assert!(features.iter().any(|f| f == yh_server::wire::features::RESEND));
        c
    };
    let cut = |c: Client| {
        let MaybeTlsStream::Plain(s) = c.0.get_ref() else { unreachable!() };
        s.shutdown(std::net::Shutdown::Both).unwrap();
    };
    let id = |n: usize| format!("0a1b2c3d-0000-4000-8000-{n:012}");
    let action = |n: usize| FromApp::NewThread { id: Some(id(n)), project: "p1".into(), text: Some(format!("message {n}")), model: None, effort: None, mode: None, agent: None, images: vec![], files: vec![], uploads: vec![] };
    let answer = |c: &mut Client, n: usize| {
        let ToApp::Done { error, thread, .. } = c.expect("its answer", |m| matches!(m, ToApp::Done { id: i, .. } if *i == id(n))) else { unreachable!() };
        assert_eq!(error, None, "message {n}");
        thread.unwrap()
    };

    let (mut url, mut stop) = serve();
    let (mut other, mut other_stop) = serve();
    let mut c = connect(&url);
    const ALL: usize = 48;
    for n in 0..ALL {
        match n % 6 {
            // Answered, and sent again all the same.
            0 => {
                c.send(action(n));
                assert_eq!(answer(&mut c, n), format!("made-{}", n + 1));
            }
            // Cut right after sending: it may have arrived or not.
            1 => {
                c.send(action(n));
                cut(std::mem::replace(&mut c, connect(&url)));
            }
            // Cut with half of it sent.
            2 => {
                let MaybeTlsStream::Plain(s) = c.0.get_mut() else { unreachable!() };
                s.write_all(&[0x81, 0xfe, 0x01, 0x00, 1, 2, 3, 4, b'{']).unwrap();
                cut(std::mem::replace(&mut c, connect(&url)));
            }
            // Lost without a word: sent into a connection nobody reads any more.
            3 => {
                let dead = std::mem::replace(&mut c, connect(&url));
                cut(dead);
            }
            // Sent over two connections at once, the other to another server on the folder.
            4 => {
                let mut d = connect(&other);
                d.send(action(n));
                c.send(action(n));
                assert_eq!(answer(&mut c, n), answer(&mut d, n));
            }
            // The servers end with it on its way, and others start.
            _ => {
                c.send(action(n));
                stop.store(true, Ordering::SeqCst);
                other_stop.store(true, Ordering::SeqCst);
                (url, stop) = serve();
                (other, other_stop) = serve();
                c = connect(&url);
            }
        }
        c.send(action(n));
        assert_eq!(answer(&mut c, n), format!("made-{}", n + 1), "message {n}'s own answer");
    }
    assert_eq!(*taken.lock().unwrap(), (0..ALL).map(|n| format!("message {n}")).collect::<Vec<_>>());

    // Asked once more after everything has ended: the answers are read from the folder.
    drop(c);
    stop.store(true, Ordering::SeqCst);
    other_stop.store(true, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(1500));
    let (url, stop) = serve();
    let mut c = connect(&url);
    for n in (0..ALL).step_by(7) {
        c.send(action(n));
        assert_eq!(answer(&mut c, n), format!("made-{}", n + 1));
    }
    assert_eq!(taken.lock().unwrap().len(), ALL);
    stop.store(true, Ordering::SeqCst);
    let _ = std::fs::remove_dir_all(dir);
}
