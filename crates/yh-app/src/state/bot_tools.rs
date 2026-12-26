//! The `bot` tools a bot's session thread is given: react, post, read its conversation, look
//! someone up. They speak through the bot's live `Connection`, whatever the chat service is.
//! Asked directly, its reply at a turn's end is posted for it; what it only overheard it
//! answers with `post` alone, so its thinking never lands in the chat.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use yh_channels::{Connection, Voice};
use yh_core::bots::{Action, HeardItem, Kind, Subscription};
use yh_core::mcp::{ToolResult, ToolServer, schema, tool};

use crate::state::bots::SubOp;

/// Where the session's conversation is: shared with the runtime, which moves it on as
/// messages come in.
#[derive(Clone, Debug, Default)]
pub struct Here {
    pub conversation: String,
    /// The reply chain it answers in; `None`: the top of the conversation.
    pub thread: Option<String>,
    /// What `post` said here this turn: the turn's reply isn't posted again if it's the same,
    /// and replaces the last one in its chain if not (one message, not two).
    pub said: Vec<Said>,
    /// Posting here goes out as the owner, who says yes first: `post` makes a draft of it.
    pub draft: bool,
    /// Everything `post` sent or drafted this turn (where, chain, words): models sometimes call
    /// it twice at once with the same words, which are said once.
    pub sent: HashSet<(String, Option<String>, String)>,
    /// Messages it reacted to this turn: acknowledged already, so no ✅ on top.
    pub reacted: HashSet<String>,
}

/// Something `post` said: its id, the chain it went in, its words and voice.
#[derive(Clone, Debug)]
pub struct Said {
    pub ts: String,
    pub chain: Option<String>,
    pub text: String,
    pub voice: Voice,
}

impl Here {
    /// It spoke in this chain this turn.
    pub fn spoke_in(&self, conversation: &str, root: &str) -> bool {
        self.conversation == conversation && self.said.iter().any(|s| s.chain.as_deref().unwrap_or(&s.ts) == root)
    }
}

pub struct BotTools {
    pub conn: Option<Arc<dyn Connection>>,
    pub here: Arc<Mutex<Here>>,
    /// Its voice when it doesn't post as itself (the owner's, where it can).
    pub voice: Voice,
    /// Whether each bot posts under its own name, as saved now.
    pub as_itself: Arc<Mutex<HashMap<String, bool>>>,
    /// What it posted as the owner: their echo isn't a message to act on.
    pub posted: Arc<Mutex<HashSet<String>>>,
    /// Its session's thread.
    pub session: String,
    /// The bot's id, its subscriptions as saved, what they caught, and where changes go.
    pub bot: String,
    pub heard: Arc<Mutex<HashMap<String, VecDeque<HeardItem>>>>,
    pub subs: Arc<Mutex<HashMap<String, Vec<Subscription>>>>,
    pub ops: Option<flume::Sender<(String, SubOp)>>,
}

pub const INSTRUCTIONS: &str = "## Chat tools (mcp__bot__*)\n\
Asked directly, your final text is posted for you: don't `post` it too. For what you only overheard, `post` is the only way to say something here. \
`unfollow` to leave a thread you follow, \
`stay_quiet` when you were asked directly but nothing needs saying, \
`react` to acknowledge a message with an emoji instead of words (✅ `white_check_mark` done, 👍 `+1` agreed, 👀 `eyes` looking), \
`read_conversation` for earlier messages you weren't sent, `lookup_person` to know who someone is, \
`post` to say something now, mid-turn (a short progress note on long work), or in another conversation (asks the owner first), \
`subscriptions` / `subscribe` / `unsubscribe` for what you listen to besides your DMs (follow a thread you're waiting on; drop it when done), \
`heard` for what your subscriptions caught lately (\"what did I miss?\").";

impl BotTools {
    fn conn(&self) -> Result<&Arc<dyn Connection>, ToolResult> {
        self.conn.as_ref().filter(|c| c.connected()).ok_or_else(|| ToolResult::error("The bot isn't connected to its chat right now."))
    }
}

impl ToolServer for BotTools {
    fn name(&self) -> &str {
        "bot"
    }

    fn tools(&self) -> Vec<Value> {
        vec![
            tool(
                "react",
                "Add (or remove) an emoji reaction on a message in this conversation: the quiet way to acknowledge. `emoji` is its shortcode name without colons: white_check_mark, +1, eyes, tada, x.",
                schema(json!({ "message": { "type": "string", "description": "The message's id (`id` in <message>)." }, "emoji": { "type": "string" }, "remove": { "type": "boolean" } }), &["message", "emoji"]),
                false,
                true,
            ),
            tool(
                "stay_quiet",
                "Say nothing this turn: your final text isn't posted, and messages said to you directly get a ✅. For thanks, an ok, an FYI, what's for someone else, or when a reaction said it all.",
                schema(json!({}), &[]),
                false,
                false,
            ),
            tool(
                "unfollow",
                "Stop following a thread in this conversation: replies there no longer reach you until someone tags you again. Without `thread`: the one the latest message is in.",
                schema(json!({ "thread": { "type": "string", "description": "A reply chain's id (`thread` in <message>, or the `id` of the message that starts it)." } }), &[]),
                false,
                false,
            ),
            tool(
                "post",
                "Post a message now. Without `to`: in this conversation (in its current reply chain). With `to`: another conversation id (asks the owner first). Markdown. Keep it short.",
                schema(json!({ "text": { "type": "string" }, "to": { "type": "string" }, "thread": { "type": "string", "description": "A reply chain's id in that conversation." } }), &["text"]),
                false,
                true,
            ),
            tool(
                "read_conversation",
                "Read this conversation's latest messages (or a reply chain's), newest last; `conversation` for another one (where a subscription caught something).",
                schema(json!({ "conversation": { "type": "string" }, "thread": { "type": "string" }, "limit": { "type": "integer", "minimum": 1, "maximum": 100 } }), &[]),
                true,
                false,
            ),
            tool("lookup_person", "Who a chat user id is: name, whether a bot, time zone.", schema(json!({ "user": { "type": "string" } }), &["user"]), true, false),
            tool("subscriptions", "What you listen to besides your DMs and mentions: each subscription's id, what it catches, whose messages, what you do with them, its instructions.", schema(json!({}), &[]), true, false),
            tool(
                "subscribe",
                "Listen to more. kind: `thread` (every reply in one reply chain: give `conversation` and `thread`, or a message `link`), `channel` (`conversation`; `every` for every message, else mentions), `keywords` (`words`), or about your owner: `yourDms`, `yourMentions`, `yourThreads` (those, and `anyone`, ask the owner first). `do`: handle (work on it, answer there), tell (tell the owner in your DM), read (only keep it for `heard`). `days`: lapses after that many days (a thread you wait on: a few).",
                schema(
                    json!({
                        "kind": { "type": "string", "enum": ["thread", "channel", "keywords", "yourDms", "yourMentions", "yourThreads"] },
                        "conversation": { "type": "string" },
                        "thread": { "type": "string" },
                        "link": { "type": "string" },
                        "words": { "type": "array", "items": { "type": "string" } },
                        "every": { "type": "boolean" },
                        "anyone": { "type": "boolean", "description": "Anyone's messages count, not only the owner's (threads: on by default)." },
                        "do": { "type": "string", "enum": ["handle", "tell", "read"] },
                        "brief": { "type": "string", "description": "What to do with what it catches." },
                        "name": { "type": "string", "description": "A few words naming it." },
                        "days": { "type": "number" }
                    }),
                    &["kind"],
                ),
                false,
                false,
            ),
            tool("unsubscribe", "Stop listening to a subscription (its id from `subscriptions`).", schema(json!({ "id": { "type": "string" } }), &["id"]), false, false),
            tool(
                "heard",
                "What your subscriptions caught lately (also what you only read), newest last: where, who, what, via which subscription.",
                schema(json!({ "minutes": { "type": "number", "description": "Only the last this many minutes." }, "place": { "type": "string", "description": "Only where the place's name or conversation id contains this." }, "limit": { "type": "integer", "minimum": 1, "maximum": 200 } }), &[]),
                true,
                false,
            ),
        ]
    }

    fn call(&self, name: &str, args: &Value, _tool_use_id: Option<&str>) -> ToolResult {
        match name {
            "subscriptions" => return self.list_subscriptions(),
            "heard" => return self.heard(args),
            "stay_quiet" => {
                // Answered once it counts, so the turn can't end first.
                let (tx, rx) = flume::bounded(1);
                let sent = self.ops.as_ref().is_some_and(|ops| ops.send((self.bot.clone(), SubOp::Quiet { session: self.session.clone(), done: tx })).is_ok());
                return if sent && rx.recv_timeout(std::time::Duration::from_secs(10)).is_ok() {
                    ToolResult::text("Nothing will be posted for what you've been sent so far. End your turn.")
                } else {
                    ToolResult::error(format!("Couldn't do that: end your turn with exactly {} instead.", yh_core::bots::NO_REPLY))
                };
            }
            "unsubscribe" => {
                let Some(id) = args.get("id").and_then(Value::as_str) else { return ToolResult::error("Give `id`.") };
                let known = self.subs.lock().unwrap().get(&self.bot).is_some_and(|l| l.iter().any(|w| w.key() == id));
                if !known {
                    return ToolResult::error("No subscription by that id (see `subscriptions`).");
                }
                return match &self.ops {
                    Some(ops) if ops.send((self.bot.clone(), SubOp::Remove(id.to_string()))).is_ok() => ToolResult::text("Unsubscribed."),
                    _ => ToolResult::error("Can't change subscriptions right now."),
                };
            }
            _ => {}
        }
        let conn = match self.conn() {
            Ok(c) => c.clone(),
            Err(e) => return e,
        };
        let here = self.here.lock().unwrap().clone();
        let s = |k: &str| args.get(k).and_then(Value::as_str).map(str::to_string);
        match name {
            "unfollow" => {
                let Some(chain) = s("thread").filter(|t| !t.is_empty()).or(here.thread) else { return ToolResult::error("Give `thread`: this isn't in one.") };
                match &self.ops {
                    Some(ops) if ops.send((self.bot.clone(), SubOp::Unfollow { conversation: here.conversation, chain })).is_ok() => ToolResult::text("Left that thread: you hear it again when someone tags you there."),
                    _ => ToolResult::error("Can't do that right now."),
                }
            }
            "react" => {
                let (Some(message), Some(emoji)) = (s("message"), s("emoji")) else { return ToolResult::error("Give `message` and `emoji`.") };
                let emoji = emoji.trim_matches(':').to_string();
                let add = !args.get("remove").and_then(Value::as_bool).unwrap_or(false);
                match conn.react(&here.conversation, &message, &emoji, add, Voice::Bot) {
                    Ok(()) => {
                        let mut h = self.here.lock().unwrap();
                        if add { h.reacted.insert(message) } else { h.reacted.remove(&message) };
                        ToolResult::text("Done.")
                    }
                    Err(e) => ToolResult::error(e),
                }
            }
            "post" => {
                let Some(text) = s("text").filter(|t| !t.trim().is_empty()) else { return ToolResult::error("Give `text`.") };
                if yh_core::bots::says_no_reply(&text) {
                    return ToolResult::error("Nothing was posted: NO_REPLY means staying quiet. End your turn with it instead, or post the text without it.");
                }
                let (to, thread) = match s("to") {
                    Some(to) if to != here.conversation => (to, s("thread")),
                    _ => (here.conversation.clone(), s("thread").or(here.thread.clone())),
                };
                // Posting as itself it never speaks as its owner: somewhere it isn't, it joins a
                // public channel, or can't post there. Otherwise it speaks as them where it can.
                let itself = self.as_itself.lock().unwrap().get(&self.bot).copied().unwrap_or(true);
                let voice = if itself { Voice::Bot } else { self.voice };
                let is_here = to == here.conversation;
                let cant_join = itself && !conn.bot_in(&to) && conn.join(&to).is_err();
                if cant_join && !is_here {
                    return ToolResult::error("You post under your own name and you aren't in that conversation (a private channel or others' DM, which you can't join): you can't post there. Ask the owner to invite you, or tell them in your DM what to say.");
                }
                let key = (to.clone(), thread.clone(), text.trim().to_string());
                if !self.here.lock().unwrap().sent.insert(key.clone()) {
                    return ToolResult::text("Already said this turn: not posted a second time.");
                }
                // Here only through its owner: they're asked whether to send it as themselves.
                if cant_join || (is_here && !itself && here.draft) {
                    let draft = SubOp::Draft { conversation: to, chain: thread, text };
                    return match &self.ops {
                        Some(ops) if ops.send((self.bot.clone(), draft)).is_ok() => ToolResult::text("Not posted yet: the owner is asked, in your DM with them, whether to send it as themselves. Nothing more to do; don't post it again."),
                        _ => {
                            self.here.lock().unwrap().sent.remove(&key);
                            ToolResult::error("Can't ask the owner right now: nothing was posted.")
                        }
                    };
                }
                match conn.post(&to, thread.as_deref(), &text, voice) {
                    Ok(ts) => {
                        if is_here {
                            self.here.lock().unwrap().said.push(Said { ts: ts.clone(), chain: thread, text: text.trim().to_string(), voice });
                        } else if let Some(ops) = &self.ops {
                            // Replies to it there are heard by that conversation's session.
                            let _ = ops.send((self.bot.clone(), SubOp::Follow { conversation: to, chain: thread.unwrap_or_else(|| ts.clone()), from: here.conversation }));
                        }
                        if voice == Voice::Owner {
                            self.posted.lock().unwrap().insert(ts.clone());
                        }
                        ToolResult::text(format!("Posted ({ts})."))
                    }
                    Err(e) => {
                        // It may try again.
                        self.here.lock().unwrap().sent.remove(&key);
                        ToolResult::error(e)
                    }
                }
            }
            "read_conversation" => {
                let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(20).clamp(1, 100) as usize;
                let thread = s("thread");
                let conversation = s("conversation").filter(|c| !c.is_empty()).unwrap_or(here.conversation.clone());
                match conn.history(&conversation, thread.as_deref(), limit) {
                    Ok(list) => {
                        let mut out = String::new();
                        for m in list {
                            let who = conn.person(&m.user).map(|p| p.name).unwrap_or(m.user.clone());
                            out.push_str(&format!("<message id=\"{}\" from=\"{}\"{}>{}</message>\n", m.ts, who, m.thread_ts.as_deref().map(|t| format!(" thread=\"{t}\"")).unwrap_or_default(), m.text));
                        }
                        ToolResult::text(if out.is_empty() { "No messages.".into() } else { out })
                    }
                    Err(e) => ToolResult::error(e),
                }
            }
            "subscribe" => self.subscribe(&conn, args),
            "lookup_person" => {
                let Some(user) = s("user") else { return ToolResult::error("Give `user`.") };
                match conn.person(&user) {
                    Some(p) => ToolResult::text(format!("{} ({}){}{}", p.name, p.id, if p.is_bot { ", a bot" } else { "" }, p.timezone.map(|t| format!(", {t}")).unwrap_or_default())),
                    None => ToolResult::error("No one by that id."),
                }
            }
            _ => ToolResult::error(format!("No tool {name}.")),
        }
    }
}

impl BotTools {
    fn list_subscriptions(&self) -> ToolResult {
        let list = self.subs.lock().unwrap().get(&self.bot).cloned().unwrap_or_default();
        if list.is_empty() {
            return ToolResult::text("No subscriptions: you hear your DMs, and mentions in channels you're in.");
        }
        let now = crate::state::bots::now();
        let mut out = String::new();
        for w in &list {
            let whose = if w.takes_anyone() { "anyone's" } else { "the owner's" };
            let state = if w.paused { " (paused)" } else if !w.live(now) { " (lapsed)" } else { "" };
            out.push_str(&format!("- {} · {}{state}: {whose} messages, {}{}{}\n", w.key(), w.describe(), w.action.word(), if w.by_bot { ", added by you" } else { "" }, if w.brief.trim().is_empty() { String::new() } else { format!(". Instructions: {}", w.brief.trim()) }));
        }
        ToolResult::text(out)
    }

    fn heard(&self, args: &Value) -> ToolResult {
        let since = args.get("minutes").and_then(Value::as_f64).map(|m| crate::state::bots::now() - m * 60.0);
        let place = args.get("place").and_then(Value::as_str).map(str::to_lowercase);
        let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(50).clamp(1, 200) as usize;
        let all = self.heard.lock().unwrap().get(&self.bot).cloned().unwrap_or_default();
        let picked: Vec<&HeardItem> = all
            .iter()
            .filter(|h| since.is_none_or(|t| h.at >= t))
            .filter(|h| place.as_ref().is_none_or(|p| h.place.to_lowercase().contains(p) || h.conversation.to_lowercase() == *p))
            .collect();
        if picked.is_empty() {
            return ToolResult::text("Nothing caught (since the app started).");
        }
        let mut out = String::new();
        for h in picked.iter().rev().take(limit).rev() {
            out.push_str(&format!("<message at=\"{}\" in=\"{}\" conversation=\"{}\" id=\"{}\" from=\"{}\" via=\"{}\" did=\"{}\">{}</message>\n", yh_core::bots::clock_of(h.at), h.place, h.conversation, h.message, h.who, h.via, h.action.word(), h.text));
        }
        ToolResult::text(out)
    }

    fn subscribe(&self, conn: &Arc<dyn Connection>, args: &Value) -> ToolResult {
        let s = |k: &str| args.get(k).and_then(Value::as_str).map(str::to_string).filter(|v| !v.trim().is_empty());
        let kind = match s("kind").as_deref() {
            Some("thread") => Kind::Thread,
            Some("channel") => Kind::Channel,
            Some("keywords") => Kind::Keywords,
            Some("yourDms") => Kind::YourDms,
            Some("yourMentions") => Kind::YourMentions,
            Some("yourThreads") => Kind::YourThreads,
            _ => return ToolResult::error("Give `kind`: thread, channel, keywords, yourDms, yourMentions or yourThreads."),
        };
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let mut sub = Subscription::new(&format!("s{:x}", (nanos / 1000) & 0xffffffff), conn.service(), kind);
        sub.by_bot = true;
        if kind.about_owner() && !conn.hears_for_owner(false) {
            return ToolResult::error("You don't hear what reaches your owner yet: they turn that on with Update Slack Access on your page.");
        }
        match kind {
            Kind::Thread => {
                let here = self.here.lock().unwrap().clone();
                let (conversation, thread) = match s("link").and_then(|l| conn.parse_link(&l)) {
                    Some((c, m, t)) => (c, t.unwrap_or(m)),
                    None => match (s("conversation").or((!here.conversation.is_empty()).then(|| here.conversation.clone())), s("thread")) {
                        (Some(c), Some(t)) => (c, t),
                        _ => return ToolResult::error("Give `conversation` and `thread` (a reply chain's root id), or a message `link`."),
                    },
                };
                sub.conversation = conversation;
                sub.thread = Some(thread);
            }
            Kind::Channel => {
                let Some(c) = s("conversation") else { return ToolResult::error("Give `conversation` (a channel id).") };
                sub.conversation = c;
                sub.every = args.get("every").and_then(Value::as_bool).unwrap_or(false);
            }
            Kind::Keywords => {
                let words: Vec<String> = args.get("words").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(|w| w.trim().to_string()).filter(|w| !w.is_empty()).collect()).unwrap_or_default();
                if words.is_empty() {
                    return ToolResult::error("Give `words`.");
                }
                sub.words = words;
            }
            _ => {}
        }
        if let Some(a) = args.get("anyone").and_then(Value::as_bool) {
            sub.anyone = a;
        }
        sub.action = match s("do").as_deref() {
            Some("handle") => Action::Handle,
            Some("tell") => Action::Tell,
            Some("read") => Action::Read,
            _ => sub.action,
        };
        sub.brief = s("brief").unwrap_or_default();
        sub.name = s("name").unwrap_or_else(|| if sub.kind == Kind::Channel { conn.conversation_name(&sub.conversation).unwrap_or_default() } else { String::new() });
        if let Some(d) = args.get("days").and_then(Value::as_f64).filter(|d| *d > 0.0) {
            sub.until = Some(crate::state::bots::now() + d * 86_400.0);
        } else if kind == Kind::Thread {
            sub.until = Some(crate::state::bots::now() + 7.0 * 86_400.0);
        }
        let (key, described) = (sub.key(), sub.describe());
        match &self.ops {
            Some(ops) if ops.send((self.bot.clone(), SubOp::Add(sub))).is_ok() => ToolResult::text(format!("Subscribed ({key}): {described}.")),
            _ => ToolResult::error("Can't change subscriptions right now."),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use yh_channels::Secret;
    use yh_channels::fake::{FakeSlack, Reply};
    use yh_channels::slack::connection::{SlackConfig, SlackConnection};

    fn tools(slack: &FakeSlack, itself: bool, draft: bool) -> (BotTools, flume::Receiver<(String, SubOp)>) {
        let (tx, _events) = flume::unbounded();
        let config = SlackConfig {
            app_token: Secret::new("xapp-1-AFAKE-1-secret"),
            bot_token: Secret::new("xoxb-fake"),
            user_token: Some(Secret::new("xoxp-fake")),
            app_id: None,
            owner_user: None,
            base_url: slack.api_url(),
        };
        let conn = SlackConnection::connect(config, tx).unwrap();
        assert!(slack.wait_open(1, Duration::from_secs(5)));
        for _ in 0..200 {
            if conn.connected() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let (ops, asked) = flume::unbounded();
        let here = Here { conversation: "CENG".into(), thread: Some("1.0".into()), draft, ..Default::default() };
        let t = BotTools {
            conn: Some(conn),
            here: Arc::new(Mutex::new(here)),
            voice: Voice::Owner,
            as_itself: Arc::new(Mutex::new(HashMap::from([("b".to_string(), itself)]))),
            posted: Default::default(),
            session: "s".into(),
            bot: "b".into(),
            heard: Default::default(),
            subs: Default::default(),
            ops: Some(ops),
        };
        (t, asked)
    }

    #[test]
    fn the_same_words_are_posted_once_a_turn() {
        let slack = FakeSlack::start();
        let (t, _ops) = tools(&slack, true, false);
        slack.reply_once("chat.postMessage", Reply::error("internal_error"));
        let post = |text: &str| t.call("post", &json!({ "text": text }), None);
        assert!(post("On it").is_error);
        assert!(!post("On it").is_error, "one that failed may be tried again");
        // Twice at once, as models do.
        std::thread::scope(|s| {
            s.spawn(|| post("On it"));
            s.spawn(|| post(" On it "));
        });
        assert_eq!(slack.calls_to("chat.postMessage").len(), 2);
        post("Fixed");
        assert_eq!(slack.calls_to("chat.postMessage").len(), 3);
        assert!(t.here.lock().unwrap().spoke_in("CENG", "1.0"));
        assert!(!t.here.lock().unwrap().spoke_in("CENG", "2.0"));
        assert!(post("They're just chatting.\n\nNO_REPLY").is_error);
        assert_eq!(slack.calls_to("chat.postMessage").len(), 3);
    }

    #[test]
    fn where_only_its_owner_is_what_it_posts_is_a_draft() {
        let drafted = |t: &BotTools, ops: &flume::Receiver<(String, SubOp)>, slack: &FakeSlack| {
            for _ in 0..2 {
                assert!(!t.call("post", &json!({"text": "On it", "to": "CENG"}), None).is_error);
            }
            assert!(slack.calls_to("chat.postMessage").is_empty(), "nothing goes out before the owner's yes");
            let ops: Vec<_> = ops.drain().collect();
            assert!(matches!(&ops[..], [(b, SubOp::Draft { conversation, chain, text })] if b == "b" && conversation == "CENG" && chain.as_deref() == Some("1.0") && text == "On it"));
        };
        // As its owner, who says yes first.
        let slack = FakeSlack::start();
        let (t, ops) = tools(&slack, false, true);
        drafted(&t, &ops, &slack);
        // As itself, in a conversation it can't join.
        let slack = FakeSlack::start();
        slack.reply_once("conversations.info", Reply::error("channel_not_found"));
        slack.reply_once("conversations.join", Reply::error("channel_not_found"));
        let (t, ops) = tools(&slack, true, false);
        drafted(&t, &ops, &slack);
    }

    #[test]
    fn what_it_posts_elsewhere_is_followed_and_a_thread_can_be_left() {
        let slack = FakeSlack::start();
        let (t, ops) = tools(&slack, true, false);
        assert!(!t.call("post", &json!({"text": "Deploy at 5", "to": "COPS"}), None).is_error);
        assert!(matches!(ops.try_recv().unwrap().1, SubOp::Follow { conversation, chain, from } if conversation == "COPS" && !chain.is_empty() && from == "CENG"));
        assert!(!t.call("post", &json!({"text": "Here"}), None).is_error);
        assert!(ops.is_empty(), "what it says here is counted when its turn ends");
        for (args, want) in [(json!({}), "1.0"), (json!({"thread": "2.0"}), "2.0")] {
            assert!(!t.call("unfollow", &args, None).is_error);
            assert!(matches!(ops.try_recv().unwrap().1, SubOp::Unfollow { conversation, chain } if conversation == "CENG" && chain == want));
        }
    }

    #[test]
    fn its_own_reaction_is_remembered_for_the_turn() {
        let slack = FakeSlack::start();
        let (t, _ops) = tools(&slack, true, false);
        let react = |remove: bool| assert!(!t.call("react", &json!({"message": "5.0", "emoji": "+1", "remove": remove}), None).is_error);
        react(false);
        assert!(t.here.lock().unwrap().reacted.contains("5.0"));
        react(true);
        assert!(t.here.lock().unwrap().reacted.is_empty());
    }

    #[test]
    fn staying_quiet_waits_until_it_counts() {
        let slack = FakeSlack::start();
        let (t, ops) = tools(&slack, true, false);
        let app = std::thread::spawn(move || match ops.recv().unwrap() {
            (_, SubOp::Quiet { session, done }) => done.send(()).map(|_| session).unwrap(),
            _ => panic!("another request"),
        });
        assert!(!t.call("stay_quiet", &json!({}), None).is_error);
        assert_eq!(app.join().unwrap(), "s");
    }
}
