//! Socket Mode envelopes to [`ChannelEvent`]s: pure, so it's tested without a socket.
//!
//! Slack sends more than a bot wants: its own messages echoed back, edits and joins as
//! `subtype`s, the same message as both `app_mention` and `message`. What's kept:
//! - `app_mention`, and `message` from a person (`channel_type` `im`, `channel`, `group`,
//!   `mpim`), with `file_share` and `thread_broadcast` the only subtypes kept;
//! - other apps' messages (`bot_message`, or a `bot_id` that isn't this bot's), marked
//!   `from_app` with the app's name, their text taken from attachments when it's empty;
//! - `block_actions` (one event a button or menu);
//! - `reaction_added` and `reaction_removed` on messages;
//! - `agent_session_stopped` (Stop pressed on the bot's work).

use serde_json::Value;

use crate::event::*;

/// Who the bot is, so its own messages and reactions are dropped and its mentions noticed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Identity {
    /// The bot's user ID (`U…`: `auth.test`'s `user_id`).
    pub bot_user_id: Option<String>,
    /// The bot's bot ID (`B…`), if known.
    pub bot_id: Option<String>,
    /// The Slack app's ID (`A…`), if known. A person's message posted through this app with
    /// their user token (the bot speaking as its owner, or a test) carries it with a `bot_id`:
    /// such messages are kept, marked `via_app`, and the runtime drops the ones it posted.
    pub app_id: Option<String>,
}

/// The bot's user ID as an events payload says it (its `authorizations`), if it does.
pub fn learn_bot_user(payload: &Value) -> Option<String> {
    payload.get("authorizations")?.as_array()?.iter().find_map(|a| {
        (a.get("is_bot").and_then(Value::as_bool) == Some(true))
            .then(|| a.get("user_id").and_then(Value::as_str).map(str::to_string))
            .flatten()
    })
}

/// Keys that name what an envelope carries, for dropping a second copy of it: Slack's
/// `event_id`, the message's `client_msg_id`, and the message's place (`channel` + `ts`,
/// which `app_mention` and `message` share for one message).
pub fn dedupe_keys(envelope_type: &str, payload: &Value) -> Vec<String> {
    let mut keys = Vec::new();
    if envelope_type != "events_api" {
        return keys;
    }
    if let Some(id) = str_at(payload, "/event_id") {
        keys.push(format!("ev:{id}"));
    }
    let Some(event) = payload.get("event") else { return keys };
    if matches!(str_at(event, "/type"), Some("message" | "app_mention")) {
        if let Some(id) = str_at(event, "/client_msg_id") {
            keys.push(format!("cm:{id}"));
        }
        if let (Some(c), Some(ts)) = (str_at(event, "/channel"), str_at(event, "/ts")) {
            keys.push(format!("ts:{c}:{ts}"));
        }
    }
    keys
}

/// What an envelope means to the bot: nothing, or one event (several for a `block_actions`
/// with several actions).
pub fn normalize(envelope_type: &str, payload: &Value, me: &Identity) -> Vec<ChannelEvent> {
    match envelope_type {
        "events_api" => events_api(payload, me).into_iter().collect(),
        "interactive" => interactive(payload),
        _ => Vec::new(),
    }
}

fn events_api(payload: &Value, me: &Identity) -> Option<ChannelEvent> {
    let event = payload.get("event")?;
    let team = str_at(payload, "/team_id").or_else(|| str_at(event, "/team")).unwrap_or_default().to_string();
    match str_at(event, "/type")? {
        // Slack's own notice that the bot was added: it comes with the messages every bot hears,
        // so apps made before need no new event.
        "message" if matches!(str_at(event, "/subtype"), Some("channel_join" | "group_join")) => {
            let me = me.bot_user_id.as_deref()?;
            (str_at(event, "/user") == Some(me)).then(|| str_at(event, "/channel").map(|c| ChannelEvent::Joined(c.to_string()))).flatten()
        }
        kind @ ("app_mention" | "message") => message(event, team, kind == "app_mention", me).map(ChannelEvent::Message),
        kind @ ("reaction_added" | "reaction_removed") => {
            let user = str_at(event, "/user")?;
            if me.bot_user_id.as_deref() == Some(user) || str_at(event, "/item/type") != Some("message") {
                return None;
            }
            Some(ChannelEvent::Reaction(Reaction {
                team,
                user: user.to_string(),
                reaction: str_at(event, "/reaction")?.to_string(),
                channel: str_at(event, "/item/channel")?.to_string(),
                message_ts: str_at(event, "/item/ts")?.to_string(),
                item_user: str_at(event, "/item_user").map(str::to_string),
                added: kind == "reaction_added",
            }))
        }
        "agent_session_stopped" => Some(ChannelEvent::Stop(Stop {
            team,
            channel: str_at(event, "/channel")?.to_string(),
            thread_ts: str_at(event, "/thread_ts").map(str::to_string),
            user: str_at(event, "/user").unwrap_or_default().to_string(),
            streaming_message_ts: event
                .get("streaming_message_ts")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default(),
        })),
        _ => None,
    }
}

/// Whether a message's text names a user: `<@U1>`, or `<@U1|name>`.
pub(super) fn names_user(text: &str, id: &str) -> bool {
    text.contains(&format!("<@{id}>")) || text.contains(&format!("<@{id}|"))
}

fn message(event: &Value, team: String, is_mention: bool, me: &Identity) -> Option<Message> {
    // Bots (this one included) and Slack's own notices. A person's message posted through
    // this very app (their user token) carries a `bot_id` too, and is kept.
    let via_app = me.app_id.is_some()
        && str_at(event, "/app_id") == me.app_id.as_deref()
        && str_at(event, "/user").is_some_and(|u| me.bot_user_id.as_deref() != Some(u));
    if event.get("hidden").is_some() {
        return None;
    }
    // Another app's post (alerts, CI): kept, marked. This bot's own: dropped.
    let app_post = !via_app && (event.get("bot_id").is_some() || event.get("bot_profile").is_some() || str_at(event, "/subtype") == Some("bot_message"));
    if app_post {
        let mine = (me.bot_id.is_some() && str_at(event, "/bot_id") == me.bot_id.as_deref())
            || (me.app_id.is_some() && (str_at(event, "/app_id") == me.app_id.as_deref() || str_at(event, "/bot_profile/app_id") == me.app_id.as_deref()))
            || (me.bot_user_id.is_some() && str_at(event, "/user") == me.bot_user_id.as_deref());
        if mine {
            return None;
        }
    }
    if let Some(subtype) = str_at(event, "/subtype")
        && !matches!(subtype, "file_share" | "thread_broadcast")
        && !(app_post && subtype == "bot_message")
    {
        return None;
    }
    let user = match str_at(event, "/user") {
        Some(u) => u,
        None if app_post => str_at(event, "/bot_id")?,
        None => return None,
    };
    if me.bot_user_id.as_deref() == Some(user) {
        return None;
    }
    let from_app = app_post.then(|| {
        str_at(event, "/bot_profile/name").or_else(|| str_at(event, "/username")).unwrap_or("an app").to_string()
    });
    let channel = str_at(event, "/channel")?;
    let text = match str_at(event, "/text").filter(|t| !t.trim().is_empty()) {
        Some(t) => t.to_string(),
        // Integrations often say it all in attachments.
        None => attachments_text(event),
    };
    let text = text.as_str();
    let channel_kind = match str_at(event, "/channel_type") {
        Some("im") => ChannelKind::Dm,
        Some("channel") => ChannelKind::Channel,
        Some("group") => ChannelKind::Group,
        Some("mpim") => ChannelKind::GroupDm,
        _ => match channel.as_bytes().first() {
            Some(b'D') => ChannelKind::Dm,
            Some(b'G') => ChannelKind::Group,
            _ => ChannelKind::Channel,
        },
    };
    let mentions_bot = is_mention
        || me.bot_user_id.as_deref().is_some_and(|id| names_user(text, id));
    Some(Message {
        team,
        channel: channel.to_string(),
        channel_kind,
        thread_ts: str_at(event, "/thread_ts").map(str::to_string),
        ts: str_at(event, "/ts")?.to_string(),
        user: user.to_string(),
        text: text.to_string(),
        mentions_bot,
        files: files(event),
        via_app,
        from_app,
        parent_user: str_at(event, "/parent_user_id").map(str::to_string),
    })
}

/// What an app's attachments say: each one's pretext, title, text and fields, or its fallback.
fn attachments_text(event: &Value) -> String {
    let Some(list) = event.get("attachments").and_then(Value::as_array) else { return String::new() };
    let mut out: Vec<String> = Vec::new();
    for a in list {
        let mut parts: Vec<String> = ["pretext", "title", "text"].iter().filter_map(|k| a.get(*k).and_then(Value::as_str)).filter(|t| !t.trim().is_empty()).map(str::to_string).collect();
        if let Some(fields) = a.get("fields").and_then(Value::as_array) {
            for f in fields {
                let (t, v) = (f.get("title").and_then(Value::as_str).unwrap_or(""), f.get("value").and_then(Value::as_str).unwrap_or(""));
                if !v.is_empty() {
                    parts.push(if t.is_empty() { v.to_string() } else { format!("{t}: {v}") });
                }
            }
        }
        if parts.is_empty()
            && let Some(f) = a.get("fallback").and_then(Value::as_str)
        {
            parts.push(f.to_string());
        }
        out.push(parts.join("\n"));
    }
    out.join("\n\n")
}

fn interactive(payload: &Value) -> Vec<ChannelEvent> {
    if str_at(payload, "/type") != Some("block_actions") {
        return Vec::new();
    }
    let Some(user) = str_at(payload, "/user/id") else { return Vec::new() };
    let team = str_at(payload, "/team/id").or_else(|| str_at(payload, "/user/team_id")).unwrap_or_default();
    let channel = str_at(payload, "/channel/id").or_else(|| str_at(payload, "/container/channel_id"));
    let message_ts = str_at(payload, "/container/message_ts").or_else(|| str_at(payload, "/message/ts"));
    let thread_ts = str_at(payload, "/message/thread_ts").or_else(|| str_at(payload, "/container/thread_ts"));
    let response_url = str_at(payload, "/response_url");
    let Some(actions) = payload.get("actions").and_then(Value::as_array) else { return Vec::new() };
    actions
        .iter()
        .filter_map(|a| {
            let value = str_at(a, "/value")
                .or_else(|| str_at(a, "/selected_option/value"))
                .or_else(|| str_at(a, "/selected_user"))
                .or_else(|| str_at(a, "/selected_channel"))
                .or_else(|| str_at(a, "/selected_conversation"));
            Some(ChannelEvent::Interaction(Interaction {
                team: team.to_string(),
                action_id: str_at(a, "/action_id")?.to_string(),
                block_id: str_at(a, "/block_id").map(str::to_string),
                value: value.map(str::to_string),
                user: user.to_string(),
                channel: channel.map(str::to_string),
                message_ts: message_ts.map(str::to_string),
                thread_ts: thread_ts.map(str::to_string),
                response_url: response_url.map(str::to_string),
            }))
        })
        .collect()
}

/// A message's `files`.
pub(crate) fn files(m: &Value) -> Vec<FileRef> {
    let Some(files) = m.get("files").and_then(Value::as_array) else { return Vec::new() };
    files
        .iter()
        .filter_map(|f| {
            Some(FileRef {
                id: str_at(f, "/id")?.to_string(),
                name: str_at(f, "/name").map(str::to_string),
                mimetype: str_at(f, "/mimetype").map(str::to_string),
                url_private: str_at(f, "/url_private").map(str::to_string),
                size: f.get("size").and_then(Value::as_u64),
            })
        })
        .collect()
}

fn str_at<'a>(v: &'a Value, pointer: &str) -> Option<&'a str> {
    v.pointer(pointer).and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn me() -> Identity {
        Identity { bot_user_id: Some("UBOT".into()), bot_id: Some("BBOT".into()), app_id: Some("AAPP".into()) }
    }

    fn events(event: Value) -> Vec<ChannelEvent> {
        normalize("events_api", &json!({"team_id": "T1", "event_id": "Ev1", "event": event}), &me())
    }

    #[test]
    fn mention_in_a_thread() {
        let got = events(json!({
            "type": "app_mention", "user": "UANNA", "channel": "C1", "ts": "2.0", "thread_ts": "1.0",
            "text": "<@UBOT> look", "client_msg_id": "m1",
            "files": [{"id": "F1", "name": "a.png", "mimetype": "image/png", "url_private": "https://files/x", "size": 12}]
        }));
        let [ChannelEvent::Message(m)] = got.as_slice() else { panic!("{got:?}") };
        assert_eq!(m.channel_kind, ChannelKind::Channel);
        assert!(m.mentions_bot);
        assert_eq!(m.thread_root(), "1.0");
        assert_eq!(m.files[0].size, Some(12));
    }

    #[test]
    fn being_added_to_a_channel() {
        let join = |subtype: &str, user: &str| {
            normalize("events_api", &json!({"team_id": "T1", "event": {"type": "message", "subtype": subtype, "user": user, "inviter": "UANNA", "channel": "C9", "ts": "3.0", "text": format!("<@{user}> has joined the channel")}}), &me())
        };
        assert_eq!(join("channel_join", "UBOT"), [ChannelEvent::Joined("C9".into())]);
        assert_eq!(join("group_join", "UBOT"), [ChannelEvent::Joined("C9".into())]);
        assert!(join("channel_join", "UANNA").is_empty(), "someone else joining is nothing");
        assert!(names_user("ask <@UBOT|scout> now", "UBOT") && !names_user("<@UBOT2>", "UBOT"));
    }

    #[test]
    fn kinds_and_mentions_in_text() {
        let dm = events(json!({"type": "message", "channel_type": "im", "user": "U2", "channel": "D1", "ts": "1.0", "text": "hi"}));
        let [ChannelEvent::Message(m)] = dm.as_slice() else { panic!() };
        assert_eq!((m.channel_kind, m.mentions_bot, m.thread_ts.as_deref()), (ChannelKind::Dm, false, None));
        let grp = events(json!({"type": "message", "channel_type": "mpim", "user": "U2", "channel": "G1", "ts": "1.0", "text": "hey <@UBOT|scout>"}));
        let [ChannelEvent::Message(m)] = grp.as_slice() else { panic!() };
        assert_eq!((m.channel_kind, m.mentions_bot), (ChannelKind::GroupDm, true));
    }

    #[test]
    fn drops_bots_edits_and_itself() {
        for e in [
            json!({"type": "message", "channel_type": "im", "bot_id": "BBOT", "channel": "D1", "ts": "1", "text": "x"}),
            json!({"type": "message", "subtype": "bot_message", "bot_id": "BX", "bot_profile": {"app_id": "AAPP"}, "channel": "C1", "ts": "1", "text": "x"}),
            json!({"type": "message", "channel_type": "im", "user": "UBOT", "channel": "D1", "ts": "1", "text": "x"}),
            json!({"type": "message", "subtype": "message_changed", "channel": "C1", "ts": "1", "message": {}}),
            json!({"type": "message", "subtype": "channel_join", "user": "U2", "channel": "C1", "ts": "1", "text": "joined"}),
            json!({"type": "reaction_added", "user": "UBOT", "reaction": "eyes", "item": {"type": "message", "channel": "C1", "ts": "1"}}),
            json!({"type": "team_join", "user": {}}),
        ] {
            assert!(events(e.clone()).is_empty(), "{e}");
        }
        let shared = events(json!({"type": "message", "subtype": "file_share", "user": "U2", "channel": "D1", "ts": "1", "text": "", "files": [{"id": "F"}]}));
        assert_eq!(shared.len(), 1);
    }

    #[test]
    fn keeps_other_apps_marked() {
        let got = events(json!({"type": "message", "subtype": "bot_message", "bot_id": "BSENTRY", "username": "Sentry", "channel": "C1", "ts": "3",
            "text": "", "attachments": [{"title": "TypeError: x is undefined", "text": "in checkout.js", "fields": [{"title": "Users", "value": "12"}], "fallback": "f"}]}));
        let [ChannelEvent::Message(m)] = got.as_slice() else { panic!("{got:?}") };
        assert_eq!((m.user.as_str(), m.from_app.as_deref()), ("BSENTRY", Some("Sentry")));
        assert_eq!(m.text, "TypeError: x is undefined\nin checkout.js\nUsers: 12");
        let got = events(json!({"type": "message", "user": "UPIP", "bot_id": "BPIP", "bot_profile": {"name": "Pip", "app_id": "APIP"}, "channel": "C1", "ts": "4", "text": "disk 91%"}));
        let [ChannelEvent::Message(m)] = got.as_slice() else { panic!("{got:?}") };
        assert_eq!((m.user.as_str(), m.from_app.as_deref(), m.text.as_str()), ("UPIP", Some("Pip"), "disk 91%"));
    }

    #[test]
    fn reaction_and_stop() {
        let r = events(json!({"type": "reaction_added", "user": "U2", "reaction": "+1", "item_user": "UBOT",
            "item": {"type": "message", "channel": "C1", "ts": "5.5"}}));
        assert!(matches!(&r[..], [ChannelEvent::Reaction(Reaction { added: true, reaction, message_ts, .. })] if reaction == "+1" && message_ts == "5.5"));
        let s = events(json!({"type": "agent_session_stopped", "channel": "D1", "thread_ts": "1.0", "user": "U2",
            "event_ts": "9", "streaming_message_ts": ["1.5"]}));
        let [ChannelEvent::Stop(s)] = s.as_slice() else { panic!() };
        assert_eq!((s.team.as_str(), s.streaming_message_ts.as_slice()), ("T1", &["1.5".to_string()][..]));
    }

    #[test]
    fn block_actions() {
        let got = normalize(
            "interactive",
            &json!({
                "type": "block_actions", "user": {"id": "UMAX", "team_id": "T1"}, "team": {"id": "T1"},
                "container": {"type": "message", "message_ts": "7.0", "channel_id": "D9"},
                "channel": {"id": "D9"}, "message": {"ts": "7.0", "thread_ts": "6.0"},
                "response_url": "https://hooks.slack.com/actions/1",
                "actions": [
                    {"action_id": "allow", "block_id": "b", "value": "req-1", "type": "button"},
                    {"action_id": "pick", "type": "static_select", "selected_option": {"value": "opt"}}
                ]
            }),
            &me(),
        );
        assert_eq!(got.len(), 2);
        let ChannelEvent::Interaction(i) = &got[0] else { panic!() };
        assert_eq!(
            (i.action_id.as_str(), i.value.as_deref(), i.channel.as_deref(), i.message_ts.as_deref(), i.thread_ts.as_deref()),
            ("allow", Some("req-1"), Some("D9"), Some("7.0"), Some("6.0"))
        );
        let ChannelEvent::Interaction(i) = &got[1] else { panic!() };
        assert_eq!(i.value.as_deref(), Some("opt"));
    }

    #[test]
    fn keys_join_a_mention_and_its_message() {
        let a = dedupe_keys("events_api", &json!({"event_id": "E1", "event": {"type": "app_mention", "channel": "C1", "ts": "1.0"}}));
        let b = dedupe_keys("events_api", &json!({"event_id": "E2", "event": {"type": "message", "channel": "C1", "ts": "1.0"}}));
        assert!(a.iter().any(|k| b.contains(k)));
        assert_eq!(learn_bot_user(&json!({"authorizations": [{"user_id": "UB", "is_bot": true}]})).as_deref(), Some("UB"));
    }

    #[test]
    fn a_persons_message_through_our_app_is_kept() {
        let ours = json!({"type": "message", "channel_type": "im", "channel": "D1", "ts": "5", "text": "hi",
            "user": "UOWNER", "bot_id": "BUSERTOKEN", "app_id": "AAPP", "bot_profile": {"app_id": "AAPP"}});
        let ChannelEvent::Message(m) = events_api(&json!({"team_id": "T", "event": ours}), &me()).unwrap() else { panic!() };
        assert!(m.via_app && m.user == "UOWNER");
        let theirs = json!({"type": "message", "channel_type": "im", "channel": "D1", "ts": "6", "text": "hi",
            "user": "UOWNER", "bot_id": "BX", "app_id": "AOTHER"});
        // Another app's: kept, as that app's, never as a person through ours.
        let ChannelEvent::Message(m) = events_api(&json!({"team_id": "T", "event": theirs}), &me()).unwrap() else { panic!() };
        assert!(!m.via_app && m.from_app.is_some());
        let own_bot = json!({"type": "message", "channel_type": "im", "channel": "D1", "ts": "7", "text": "hi",
            "user": "UBOT", "bot_id": "BBOT", "app_id": "AAPP"});
        assert!(events_api(&json!({"team_id": "T", "event": own_bot}), &me()).is_none());
    }
}
