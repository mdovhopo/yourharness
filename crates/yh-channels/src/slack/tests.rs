//! The Socket Mode client and the Web API client against the fake Slack.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use serde_json::json;

use super::*;
use crate::event::*;
use crate::fake::{BOT_USER_ID, FakeSlack, Reply, TEAM_ID};

const WAIT: Duration = Duration::from_secs(5);

fn connect(fake: &FakeSlack) -> (SocketHandle, flume::Receiver<ChannelEvent>) {
    let (tx, rx) = flume::unbounded();
    let config = SocketConfig {
        base_url: fake.api_url(),
        tick: Duration::from_millis(20),
        backoff_min: Duration::from_millis(50),
        backoff_max: Duration::from_millis(500),
        ..SocketConfig::default()
    };
    let handle = SocketClient::start_with("xapp-1-AFAKE-1-secret", config, tx);
    assert!(fake.wait_open(2, WAIT), "two connections open");
    let first = rx.recv_timeout(WAIT).expect("an event");
    assert_eq!(first, ChannelEvent::Connection(ConnectionState::Connected));
    (handle, rx)
}

/// The next event that isn't about the connection.
fn next(rx: &flume::Receiver<ChannelEvent>, timeout: Duration) -> Option<ChannelEvent> {
    let by = Instant::now() + timeout;
    loop {
        let left = by.checked_duration_since(Instant::now())?;
        match rx.recv_timeout(left).ok()? {
            ChannelEvent::Connection(_) => continue,
            e => return Some(e),
        }
    }
}

/// Everything that arrives within `quiet` of the last.
fn drain(rx: &flume::Receiver<ChannelEvent>, quiet: Duration) -> Vec<ChannelEvent> {
    let mut out = Vec::new();
    while let Ok(e) = rx.recv_timeout(quiet) {
        out.push(e);
    }
    out
}

fn dm(text: &str, ts: &str) -> serde_json::Value {
    json!({"type": "message", "channel_type": "im", "channel": "D0FAKE", "user": "UANNA", "text": text, "ts": ts,
           "event_ts": ts, "client_msg_id": format!("cm-{ts}")})
}

#[test]
fn mention_and_dm_arrive_normalized_and_acked() {
    let fake = FakeSlack::start();
    let (handle, rx) = connect(&fake);
    assert!(fake.calls_to("apps.connections.open").iter().all(|c| c.authorization.as_deref() == Some("Bearer xapp-1-AFAKE-1-secret")));

    let mention = fake.send_event(json!({
        "type": "app_mention", "user": "UANNA", "channel": "C0ENG", "ts": "1700000002.000200", "thread_ts": "1700000001.000100",
        "text": format!("<@{BOT_USER_ID}> test_checkout is flaky"), "client_msg_id": "m-1", "event_ts": "1700000002.000200"
    }));
    let Some(ChannelEvent::Message(m)) = next(&rx, WAIT) else { panic!("no mention") };
    assert_eq!(
        m,
        Message {
            team: TEAM_ID.into(),
            channel: "C0ENG".into(),
            channel_kind: ChannelKind::Channel,
            thread_ts: Some("1700000001.000100".into()),
            ts: "1700000002.000200".into(),
            user: "UANNA".into(),
            text: format!("<@{BOT_USER_ID}> test_checkout is flaky"),
            mentions_bot: true,
            files: vec![],
            via_app: false,
            from_app: None,
            parent_user: None,
        }
    );
    assert!(fake.wait_acked(&mention, WAIT), "the mention was acked");

    let direct = fake.send_event(dm("hello there", "1700000003.000300"));
    let Some(ChannelEvent::Message(m)) = next(&rx, WAIT) else { panic!("no DM") };
    assert_eq!((m.channel_kind, m.mentions_bot, m.thread_ts, m.text.as_str()), (ChannelKind::Dm, false, None, "hello there"));
    assert!(fake.wait_acked(&direct, WAIT), "the DM was acked");
    assert_eq!(handle.bot_user_id().as_deref(), Some(BOT_USER_ID), "learned from authorizations");
    handle.stop();
}

#[test]
fn the_same_envelope_on_both_connections_is_one_event() {
    let fake = FakeSlack::start();
    let (handle, rx) = connect(&fake);
    let open = fake.open_connections();
    let envelope = fake.envelope("events_api", fake.event_payload(dm("once", "1700000010.000100")));
    let id = fake.send_envelope(Some(open[0]), &envelope);
    fake.send_envelope(Some(open[1]), &envelope);
    // Slack retrying it: a new envelope, the same event.
    let mut retry = envelope.clone();
    retry["envelope_id"] = "env-retry".into();
    retry["retry_attempt"] = 1.into();
    fake.send_envelope(None, &retry);

    let by = Instant::now() + WAIT;
    while fake.acks().iter().filter(|(_, e)| *e == id || e == "env-retry").count() < 3 && Instant::now() < by {
        std::thread::sleep(Duration::from_millis(10));
    }
    let acks = fake.acks();
    let acked_on: HashSet<usize> = acks.iter().filter(|(_, e)| *e == id).map(|(c, _)| *c).collect();
    assert_eq!(acked_on.len(), 2, "acked on both connections: {acks:?}");
    assert!(acks.iter().any(|(_, e)| e == "env-retry"), "the retry was acked too");
    let got: Vec<_> = drain(&rx, Duration::from_millis(300)).into_iter().filter(|e| matches!(e, ChannelEvent::Message(_))).collect();
    assert_eq!(got.len(), 1, "{got:?}");
    handle.stop();
}

#[test]
fn refresh_requested_loses_no_event() {
    let fake = FakeSlack::start();
    let (handle, rx) = connect(&fake);
    let accepted = fake.connections_accepted();
    let first = fake.open_connections()[0];
    fake.disconnect(first, "refresh_requested");
    let mut sent = Vec::new();
    for i in 0..40 {
        sent.push(format!("msg {i}"));
        fake.send_event(dm(&format!("msg {i}"), &format!("1700000100.{i:06}")));
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut got = Vec::new();
    let mut connection_events = Vec::new();
    let by = Instant::now() + WAIT;
    while got.len() < sent.len() && Instant::now() < by {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(ChannelEvent::Message(m)) => got.push(m.text),
            Ok(ChannelEvent::Connection(c)) => connection_events.push(c),
            Ok(_) | Err(_) => {}
        }
    }
    got.extend(drain(&rx, Duration::from_millis(300)).into_iter().filter_map(|e| match e {
        ChannelEvent::Message(m) => Some(m.text),
        ChannelEvent::Connection(c) => {
            connection_events.push(c);
            None
        }
        _ => None,
    }));
    let mut sorted = got.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), got.len(), "no duplicates: {got:?}");
    let mut want = sent.clone();
    want.sort();
    assert_eq!(sorted, want, "every message arrived");
    assert!(fake.wait_open(2, WAIT), "back to two connections");
    assert!(fake.connections_accepted() > accepted, "the refreshed connection was opened again");
    assert!(
        !connection_events.iter().any(|c| matches!(c, ConnectionState::Disconnected { .. })),
        "never down while the other connection was up: {connection_events:?}"
    );
    handle.stop();
}

#[test]
fn a_dropped_connection_comes_back() {
    let fake = FakeSlack::start();
    let (handle, rx) = connect(&fake);
    let before = fake.connections_accepted();
    fake.drop_connection(fake.open_connections()[0]);
    let by = Instant::now() + WAIT;
    while fake.connections_accepted() == before && Instant::now() < by {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(fake.wait_open(2, WAIT));
    fake.send_event(dm("still here", "1700000200.000001"));
    assert!(matches!(next(&rx, WAIT), Some(ChannelEvent::Message(m)) if m.text == "still here"));
    handle.stop();
}

#[test]
fn own_messages_are_ignored_and_other_apps_marked() {
    let fake = FakeSlack::start();
    let (handle, rx) = connect(&fake);
    let mine = fake.send_event(json!({"type": "message", "channel_type": "im", "channel": "D0FAKE", "user": BOT_USER_ID,
        "text": "echo: hi", "ts": "1700000300.000001"}));
    fake.send_event(json!({"type": "message", "channel_type": "channel", "channel": "C0ENG", "bot_id": "BOTHER",
        "subtype": "bot_message", "text": "deploy done", "ts": "1700000300.000002"}));
    fake.send_event(json!({"type": "message", "subtype": "message_changed", "channel": "C0ENG", "hidden": true,
        "message": {"text": "edited"}, "ts": "1700000300.000003"}));
    fake.send_event(dm("a person", "1700000300.000004"));
    assert!(matches!(next(&rx, WAIT), Some(ChannelEvent::Message(m)) if m.text == "deploy done" && m.from_app.is_some()));
    assert!(matches!(next(&rx, WAIT), Some(ChannelEvent::Message(m)) if m.text == "a person" && m.from_app.is_none()));
    assert!(fake.wait_acked(&mine, WAIT), "ignored, but acked");
    assert!(drain(&rx, Duration::from_millis(200)).is_empty());
    handle.stop();
}

#[test]
fn block_actions_reactions_and_stop_arrive() {
    let fake = FakeSlack::start();
    let (handle, rx) = connect(&fake);
    let env = fake.envelope("interactive", json!({
        "type": "block_actions", "user": {"id": "UMAX", "username": "max", "team_id": TEAM_ID},
        "api_app_id": "AFAKE", "team": {"id": TEAM_ID, "domain": "fake"},
        "container": {"type": "message", "message_ts": "1700000400.000001", "channel_id": "D0FAKE", "is_ephemeral": false},
        "channel": {"id": "D0FAKE", "name": "directmessage"},
        "message": {"ts": "1700000400.000001", "thread_ts": "1700000399.000001", "text": "Allow git push?"},
        "response_url": "https://hooks.slack.com/actions/T/1/x", "trigger_id": "1.2.3",
        "actions": [{"action_id": "approval.allow", "block_id": "approval", "value": "req-42", "type": "button",
                     "action_ts": "1700000401.000001", "text": {"type": "plain_text", "text": "Allow"}}]
    }));
    let id = fake.send_envelope(None, &env);
    let Some(ChannelEvent::Interaction(i)) = next(&rx, WAIT) else { panic!("no interaction") };
    assert_eq!(
        i,
        Interaction {
            team: TEAM_ID.into(),
            action_id: "approval.allow".into(),
            block_id: Some("approval".into()),
            value: Some("req-42".into()),
            user: "UMAX".into(),
            channel: Some("D0FAKE".into()),
            message_ts: Some("1700000400.000001".into()),
            thread_ts: Some("1700000399.000001".into()),
            response_url: Some("https://hooks.slack.com/actions/T/1/x".into()),
        }
    );
    assert!(fake.wait_acked(&id, WAIT));

    fake.send_event(json!({"type": "reaction_added", "user": "UANNA", "reaction": "white_check_mark", "item_user": BOT_USER_ID,
        "item": {"type": "message", "channel": "C0ENG", "ts": "1700000400.000009"}, "event_ts": "1700000402.000001"}));
    assert!(matches!(next(&rx, WAIT), Some(ChannelEvent::Reaction(r)) if r.reaction == "white_check_mark" && r.added));

    fake.send_event(json!({"type": "agent_session_stopped", "channel": "D0FAKE", "thread_ts": "1700000399.000001",
        "user": "UMAX", "event_ts": "1700000403.000001", "streaming_message_ts": ["1700000400.000002"]}));
    let Some(ChannelEvent::Stop(s)) = next(&rx, WAIT) else { panic!("no stop") };
    assert_eq!((s.channel.as_str(), s.thread_ts.as_deref(), s.user.as_str()), ("D0FAKE", Some("1700000399.000001"), "UMAX"));
    handle.stop();
}

#[test]
fn stop_closes_every_connection() {
    let fake = FakeSlack::start();
    let (handle, _rx) = connect(&fake);
    let started = Instant::now();
    handle.stop();
    assert!(started.elapsed() < Duration::from_secs(3), "stopped in {:?}", started.elapsed());
    let by = Instant::now() + WAIT;
    while !fake.open_connections().is_empty() && Instant::now() < by {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(fake.open_connections().is_empty());
}

#[test]
fn a_revoked_token_stops_the_client() {
    let fake = FakeSlack::start();
    fake.reply_once("apps.connections.open", Reply::error("invalid_auth"));
    fake.reply_once("apps.connections.open", Reply::error("invalid_auth"));
    let (tx, rx) = flume::unbounded();
    let config = SocketConfig { base_url: fake.api_url(), tick: Duration::from_millis(20), ..SocketConfig::default() };
    let handle = SocketClient::start_with("xapp-1-AFAKE-1-revoked", config, tx);
    let e = rx.recv_timeout(WAIT).expect("an error");
    let ChannelEvent::Connection(ConnectionState::Error { message, fatal: true }) = e else { panic!("{e:?}") };
    assert_eq!(message, "apps.connections.open: invalid_auth");
    handle.stop();
    assert!(drain(&rx, Duration::from_millis(100)).is_empty(), "told once");
    assert!(fake.open_connections().is_empty());
}

// ---- Web API ----

#[test]
fn a_429_is_retried_after_retry_after() {
    let fake = FakeSlack::start();
    let web = WebClient::with_base_url("xoxb-1-2-botsecret", &fake.api_url());
    fake.reply_once("chat.postMessage", Reply::rate_limited(1));
    let started = Instant::now();
    let posted = web.post_message("C0ENG", "hi", None, Some("1700000001.000100")).expect("posted after the wait");
    assert!(started.elapsed() >= Duration::from_secs(1), "waited out Retry-After: {:?}", started.elapsed());
    assert_eq!(posted.channel, "C0ENG");
    let calls = fake.calls_to("chat.postMessage");
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].args, json!({"channel": "C0ENG", "text": "hi", "thread_ts": "1700000001.000100"}));
    assert_eq!(calls[1].authorization.as_deref(), Some("Bearer xoxb-1-2-botsecret"));
    assert!(calls[1].content_type.starts_with("application/json"));
}

#[test]
fn a_429_on_one_method_doesnt_hold_up_another() {
    let fake = FakeSlack::start();
    let web = std::sync::Arc::new(WebClient::with_base_url("xoxb-1-2-x", &fake.api_url()));
    fake.reply_once("chat.update", Reply::rate_limited(2));
    let w = web.clone();
    let slow = std::thread::spawn(move || w.update_message("C1", "1.0", "edit", None));
    fake.wait_calls("chat.update", 1, WAIT);
    let started = Instant::now();
    web.add_reaction("C1", "1.0", ":eyes:").unwrap();
    assert!(started.elapsed() < Duration::from_secs(1), "reactions.add went straight through");
    assert_eq!(fake.calls_to("reactions.add")[0].args, json!({"channel": "C1", "timestamp": "1.0", "name": "eyes"}));
    slow.join().unwrap().unwrap();
}

#[test]
fn slack_errors_come_back_as_errors() {
    let fake = FakeSlack::start();
    let web = WebClient::with_base_url("xoxb-1-2-x", &fake.api_url());
    fake.reply_once("chat.postMessage", Reply::error("channel_not_found"));
    let e = web.post_message("CNOPE", "hi", None, None).unwrap_err();
    assert_eq!(e.code(), Some("channel_not_found"));
    assert_eq!(e.to_string(), "chat.postMessage: channel_not_found");
    fake.reply_once("reactions.add", Reply::error("already_reacted"));
    web.add_reaction("C1", "1.0", "eyes").expect("already there is fine");
    fake.reply_once("auth.test", Reply::error("token_revoked"));
    assert!(web.auth_test().unwrap_err().is_auth());
    let me = web.auth_test().unwrap();
    assert_eq!((me.user_id.as_str(), me.team_id.as_str()), (BOT_USER_ID, TEAM_ID));
}

#[test]
fn streams_and_session_status() {
    let fake = FakeSlack::start();
    let web = WebClient::with_base_url("xoxb-1-2-x", &fake.api_url());
    let s = web.start_stream("D0FAKE", "1700000001.000100", Some("Looking"), None).unwrap();
    web.append_stream(&s.channel, &s.ts, " at it…").unwrap();
    web.stop_stream(&s.channel, &s.ts, Some(" done."), None, Some(SessionStatus::Active)).unwrap();
    let start = &fake.calls_to("chat.startStream")[0].args;
    assert_eq!(start, &json!({"channel": "D0FAKE", "thread_ts": "1700000001.000100", "markdown_text": "Looking"}));
    assert_eq!(fake.calls_to("chat.appendStream")[0].args, json!({"channel": "D0FAKE", "ts": s.ts, "markdown_text": " at it…"}));
    assert_eq!(
        fake.calls_to("chat.stopStream")[0].args,
        json!({"channel": "D0FAKE", "ts": s.ts, "markdown_text": " done.", "session_status": "active"})
    );

    assert_eq!(web.set_session_status("D0FAKE", "1.0", SessionStatus::Processing).unwrap(), StatusApi::AgentSessions);
    assert_eq!(
        fake.calls_to("agents.sessions.setStatus")[0].args,
        json!({"channel_id": "D0FAKE", "thread_ts": "1.0", "status": "processing"})
    );

    // A workspace without agent sessions: the older method, from then on.
    let web = WebClient::with_base_url("xoxb-1-2-x", &fake.api_url());
    fake.reply_once("agents.sessions.setStatus", Reply::error("unknown_method"));
    assert_eq!(web.set_session_status("D0FAKE", "1.0", SessionStatus::Processing).unwrap(), StatusApi::AssistantThreads);
    assert_eq!(web.set_session_status("D0FAKE", "1.0", SessionStatus::Active).unwrap(), StatusApi::AssistantThreads);
    assert_eq!(fake.calls_to("agents.sessions.setStatus").len(), 2, "not asked again");
    let older = fake.calls_to("assistant.threads.setStatus");
    assert_eq!(older[0].args["status"], "is working…");
    assert_eq!(older[1].args["status"], "");
}

#[test]
fn reads_use_forms() {
    let fake = FakeSlack::start();
    let web = WebClient::with_base_url("xoxb-1-2-x", &fake.api_url());
    fake.reply_once(
        "conversations.replies",
        Reply::ok(json!({"ok": true, "messages": [
            {"type": "message", "user": "UANNA", "text": "root", "ts": "1.0", "thread_ts": "1.0"},
            {"type": "message", "bot_id": "BFAKE", "text": "reply", "ts": "1.1", "thread_ts": "1.0"}
        ], "has_more": true, "response_metadata": {"next_cursor": "bmV4dA=="}})),
    );
    let r = web.conversations_replies("C0ENG", "1.0", 50, None).unwrap();
    assert_eq!(r.messages.len(), 2);
    assert_eq!(r.messages[1].bot_id.as_deref(), Some("BFAKE"));
    assert_eq!(r.next_cursor.as_deref(), Some("bmV4dA=="));
    let call = &fake.calls_to("conversations.replies")[0];
    assert!(call.content_type.starts_with("application/x-www-form-urlencoded"));
    assert_eq!(call.args, json!({"channel": "C0ENG", "ts": "1.0", "limit": "50"}));
    let u = web.users_info("UANNA").unwrap();
    assert_eq!((u.id.as_str(), u.display_name.as_deref(), u.is_bot), ("UANNA", Some("some"), false));
}

#[test]
fn tokens_never_show_in_errors_or_events() {
    let fake = FakeSlack::start();
    fake.reply_once("apps.connections.open", Reply::ok(json!({"ok": false, "error": "invalid_auth xapp-1-AFAKE-1-leak"})));
    let web = WebClient::with_base_url("xapp-1-AFAKE-1-leak", &fake.api_url());
    let e = web.apps_connections_open().unwrap_err();
    assert!(!format!("{e} {e:?} {web:?}").contains("leak"), "{e} {e:?}");
    // Nothing listens there: a transport error, redacted too.
    let web = WebClient::with_base_url("xoxb-1-2-leak", "http://127.0.0.1:9/api/");
    let e = web.auth_test().unwrap_err();
    assert!(matches!(e, SlackError::Transport { .. }));
    assert!(!format!("{e} {e:?}").contains("leak"));
}

#[test]
fn message_times_compare_to_the_microsecond() {
    use super::ts_after;
    assert!(ts_after("1797784329.825110", "1797784329.825109"));
    assert!(!ts_after("1797784329.825109", "1797784329.825109"));
    assert!(ts_after("1797784330.000001", "1797784329.999999"));
    assert!(ts_after("1797784329.9", "1797784329.825109"));
}

#[test]
fn a_channel_is_found_by_its_link_id_or_name() {
    use crate::connection::Connection;
    let fake = FakeSlack::start();
    let (tx, _rx) = flume::unbounded();
    let config = SlackConfig {
        app_token: crate::redact::Secret::new("xapp-1-AFAKE-1-secret"),
        bot_token: crate::redact::Secret::new("xoxb-fake"),
        user_token: None,
        app_id: None,
        owner_user: None,
        base_url: fake.api_url(),
    };
    let conn = SlackConnection::connect(config, tx).unwrap();
    for pasted in ["https://acme.slack.com/archives/C0ABCDEF12/p1700000000000100", "<#C0ABCDEF12|eng>", "C0ABCDEF12", " #C0ABCDEF12 "] {
        let c = conn.find_channel(pasted).unwrap();
        assert_eq!(c.id, "C0ABCDEF12", "{pasted}");
        assert_eq!(c.name, "#c0abcdef12");
        assert!(c.member);
    }
    assert!(fake.calls_to("conversations.info").iter().all(|c| c.args["channel"] == "C0ABCDEF12"));
    // A name the list doesn't have says how to find the channel instead.
    let e = conn.find_channel("#nowhere").unwrap_err();
    assert!(e.contains("#nowhere") && e.contains("link"), "{e}");
    assert!(conn.find_channel("  ").is_err());
    conn.stop();
}

#[test]
fn tokens_pasted_back_are_checked_against_the_bot_they_are_for() {
    use super::setup::{Expected, TokenKind, check_tokens};
    let fake = FakeSlack::start();
    let base = fake.api_url();
    let want = Expected { app_id: Some("AFAKE".into()), team_id: TEAM_ID.into(), bot_user: Some(BOT_USER_ID.into()), owner_user: Some(crate::fake::OWNER_ID.into()) };
    let check = |app: &str, bot: &str, user: Option<&str>, want: &Expected| check_tokens(&app.into(), &bot.into(), user.map(crate::Secret::from).as_ref(), want, Some(&base)).map_err(|(k, _)| k);
    let (app, bot, user) = ("xapp-1-AFAKE-1-s", "xoxb-1", Some("xoxp-1"));
    assert_eq!(check(app, bot, user, &want), Ok(()));
    assert_eq!(check(app, bot, None, &want), Ok(()));
    // In the wrong field, revoked, or another app's.
    assert_eq!(check(app, "xoxp-1", user, &want), Err(TokenKind::Bot));
    assert_eq!(check(app, "xoxb-revoked", user, &want), Err(TokenKind::Bot));
    assert_eq!(check("xapp-1-AOTHER-1-s", bot, user, &want), Err(TokenKind::App));
    assert_eq!(check("xapp-1-AFAKE-1-revoked", bot, user, &want), Err(TokenKind::App));
    // Another bot's, another workspace's, or someone else's than its owner.
    assert_eq!(check(app, bot, user, &Expected { bot_user: Some("UELSE".into()), ..want.clone() }), Err(TokenKind::Bot));
    assert_eq!(check(app, bot, user, &Expected { team_id: "TELSE".into(), ..want.clone() }), Err(TokenKind::Bot));
    assert_eq!(check(app, bot, user, &Expected { owner_user: Some("UELSE".into()), ..want.clone() }), Err(TokenKind::User));
    assert!(super::web::refuses_token("auth.test: invalid_auth") && !super::web::refuses_token("auth.test: ratelimited"));
}
