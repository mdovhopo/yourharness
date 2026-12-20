//! Slack as a [`Connection`]: Socket Mode in, the Web API out, the bot's own token for its
//! voice and the owner's user token (when installed with user scopes) for speaking as them.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::normalize::Identity;
use super::socket::{SocketClient, SocketConfig, SocketHandle};
use super::web::{Args, SessionStatus, WebClient};
use crate::connection::{Choice, ChoiceStyle, Connection, Person, Voice, WorkStatus};
use crate::event::{ChannelEvent, ChannelKind, Message};
use crate::redact::{Secret, redact};

/// What a bot needs to be on Slack. Tokens come from the Keychain (or a development secrets
/// file), never from settings.
#[derive(Clone, Debug)]
pub struct SlackConfig {
    /// `xapp-…` with `connections:write`: Socket Mode.
    pub app_token: Secret,
    /// `xoxb-…`: the bot's own voice.
    pub bot_token: Secret,
    /// `xoxp-…`: the owner's, to post as them. Optional.
    pub user_token: Option<Secret>,
    /// The app's id (`A…`), so the owner's messages posted through it are told from bots'.
    pub app_id: Option<String>,
    /// Who installed it: the owner.
    pub owner_user: Option<String>,
    /// `https://slack.com/api/`, or the fake Slack's.
    pub base_url: String,
}

pub struct SlackConnection {
    bot: WebClient,
    user: Option<WebClient>,
    me: Identity,
    owner: Option<String>,
    socket: Mutex<Option<SocketHandle>>,
    people: Mutex<HashMap<String, Person>>,
    names: Mutex<HashMap<String, Option<String>>>,
}

impl SlackConnection {
    /// Checks the bot token (`auth.test`), then opens Socket Mode; events go to `events`.
    pub fn connect(config: SlackConfig, events: flume::Sender<ChannelEvent>) -> Result<Arc<SlackConnection>, String> {
        let bot = WebClient::with_base_url(config.bot_token.clone(), &config.base_url);
        let who = bot.auth_test().map_err(|e| redact(&e.to_string()).into_owned())?;
        let me = Identity { bot_user_id: Some(who.user_id.clone()), bot_id: who.bot_id.clone(), app_id: config.app_id.clone() };
        let socket = SocketClient::start_with(
            config.app_token.clone(),
            SocketConfig { base_url: config.base_url.clone(), identity: me.clone(), ..SocketConfig::default() },
            events,
        );
        let user = config.user_token.as_ref().map(|t| WebClient::with_base_url(t.clone(), &config.base_url));
        Ok(Arc::new(SlackConnection { bot, user, me, owner: config.owner_user, socket: Mutex::new(Some(socket)), people: Mutex::new(HashMap::new()), names: Mutex::new(HashMap::new()) }))
    }

    fn client(&self, voice: Voice) -> &WebClient {
        match (voice, &self.user) {
            (Voice::Owner, Some(user)) => user,
            _ => &self.bot,
        }
    }
}

fn err(e: super::web::SlackError) -> String {
    redact(&e.to_string()).into_owned()
}

/// Slack's limit for `markdown_text`.
const MARKDOWN_LIMIT: usize = 12_000;

fn clip(text: &str) -> &str {
    if text.len() <= MARKDOWN_LIMIT {
        return text;
    }
    let mut end = MARKDOWN_LIMIT - 20;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

impl Connection for SlackConnection {
    fn service(&self) -> &'static str {
        "slack"
    }

    fn bot_user(&self) -> Option<String> {
        self.me.bot_user_id.clone()
    }

    fn owner_user(&self) -> Option<String> {
        self.owner.clone()
    }

    fn can_speak_as_owner(&self) -> bool {
        self.user.is_some()
    }

    fn post(&self, conversation: &str, thread: Option<&str>, text: &str, voice: Voice) -> Result<String, String> {
        let mut args = json!({ "channel": conversation, "markdown_text": clip(text) });
        if let Some(t) = thread {
            args["thread_ts"] = t.into();
        }
        let v = self.client(voice).call("chat.postMessage", Args::Json(args)).map_err(err)?;
        v.get("ts").and_then(Value::as_str).map(str::to_string).ok_or_else(|| "Slack gave no ts".to_string())
    }

    fn update(&self, conversation: &str, message: &str, text: &str, voice: Voice) -> Result<(), String> {
        let args = json!({ "channel": conversation, "ts": message, "markdown_text": clip(text) });
        self.client(voice).call("chat.update", Args::Json(args)).map(|_| ()).map_err(err)
    }

    fn ask(&self, conversation: &str, thread: Option<&str>, text: &str, choices: &[Choice]) -> Result<String, String> {
        let buttons: Vec<Value> = choices
            .iter()
            .map(|c| {
                let mut b = json!({ "type": "button", "action_id": c.id, "value": c.value, "text": { "type": "plain_text", "text": c.label } });
                match c.style {
                    ChoiceStyle::Primary => b["style"] = "primary".into(),
                    ChoiceStyle::Danger => b["style"] = "danger".into(),
                    ChoiceStyle::Plain => {}
                }
                b
            })
            .collect();
        let section: String = text.chars().take(2900).collect();
        let blocks = json!([
            { "type": "section", "text": { "type": "mrkdwn", "text": section } },
            { "type": "actions", "elements": buttons }
        ]);
        let mut args = json!({ "channel": conversation, "text": text.chars().take(3000).collect::<String>(), "blocks": blocks });
        if let Some(t) = thread {
            args["thread_ts"] = t.into();
        }
        let v = self.bot.call("chat.postMessage", Args::Json(args)).map_err(err)?;
        v.get("ts").and_then(Value::as_str).map(str::to_string).ok_or_else(|| "Slack gave no ts".to_string())
    }

    fn react(&self, conversation: &str, message: &str, emoji: &str, add: bool, voice: Voice) -> Result<(), String> {
        let name = emoji.trim_matches(':');
        let method = if add { "reactions.add" } else { "reactions.remove" };
        match self.client(voice).call(method, Args::Json(json!({ "channel": conversation, "timestamp": message, "name": name }))) {
            Ok(_) => Ok(()),
            Err(e) if matches!(e.code(), Some("already_reacted" | "no_reaction")) => Ok(()),
            Err(e) => Err(err(e)),
        }
    }

    fn set_status(&self, conversation: &str, thread: &str, status: WorkStatus) -> Result<(), String> {
        let s = match status {
            WorkStatus::Working => SessionStatus::Processing,
            WorkStatus::Waiting => SessionStatus::Suspended,
            WorkStatus::Idle => SessionStatus::Active,
        };
        self.bot.set_session_status(conversation, thread, s).map(|_| ()).map_err(err)
    }

    fn history(&self, conversation: &str, thread: Option<&str>, limit: usize) -> Result<Vec<Message>, String> {
        let limit_s = limit.clamp(1, 200).to_string();
        let v = match thread {
            Some(t) => self.bot.call("conversations.replies", Args::Form(&[("channel", conversation), ("ts", t), ("limit", &limit_s)])),
            None => self.bot.call("conversations.history", Args::Form(&[("channel", conversation), ("limit", &limit_s)])),
        }
        .map_err(err)?;
        let kind = match conversation.as_bytes().first() {
            Some(b'D') => ChannelKind::Dm,
            Some(b'G') => ChannelKind::Group,
            _ => ChannelKind::Channel,
        };
        let mut out: Vec<Message> = v
            .get("messages")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|m| {
                        let s = |k: &str| m.get(k).and_then(Value::as_str).map(str::to_string);
                        let user = s("user").or_else(|| s("bot_id"))?;
                        Some(Message {
                            team: String::new(),
                            channel: conversation.to_string(),
                            channel_kind: kind,
                            thread_ts: s("thread_ts"),
                            ts: s("ts")?,
                            text: s("text").unwrap_or_default(),
                            mentions_bot: false,
                            files: super::normalize::files(m),
                            via_app: m.get("bot_id").is_some() && Some(&user) != self.me.bot_user_id.as_ref() && m.get("app_id").and_then(Value::as_str) == self.me.app_id.as_deref(),
                            from_app: (m.get("bot_id").is_some() && Some(&user) != self.me.bot_user_id.as_ref() && m.get("app_id").and_then(Value::as_str) != self.me.app_id.as_deref())
                                .then(|| m.pointer("/bot_profile/name").and_then(Value::as_str).or_else(|| m.get("username").and_then(Value::as_str)).unwrap_or("an app").to_string()),
                            user,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        // conversations.history is newest first; replies oldest first.
        if thread.is_none() {
            out.reverse();
        }
        Ok(out)
    }

    fn person(&self, user: &str) -> Option<Person> {
        if let Some(p) = self.people.lock().unwrap().get(user) {
            return Some(p.clone());
        }
        let info = self.bot.users_info(user).ok()?;
        let name = info.display_name.clone().or(info.real_name.clone()).unwrap_or(info.name.clone());
        let p = Person { id: info.id, name, is_bot: info.is_bot, timezone: info.tz };
        self.people.lock().unwrap().insert(user.to_string(), p.clone());
        Some(p)
    }

    fn conversation_name(&self, conversation: &str) -> Option<String> {
        if let Some(n) = self.names.lock().unwrap().get(conversation) {
            return n.clone();
        }
        let name = self
            .bot
            .call("conversations.info", Args::Form(&[("channel", conversation)]))
            .ok()
            .and_then(|v| v.pointer("/channel/name").and_then(Value::as_str).map(|n| format!("#{n}")));
        self.names.lock().unwrap().insert(conversation.to_string(), name.clone());
        name
    }

    fn channels(&self) -> Result<Vec<crate::ChannelInfo>, String> {
        let mut out = Vec::new();
        let mut cursor = String::new();
        // A big workspace: a few pages at most.
        for _ in 0..10 {
            let mut args: Vec<(&str, &str)> = vec![("types", "public_channel,private_channel"), ("exclude_archived", "true"), ("limit", "500")];
            if !cursor.is_empty() {
                args.push(("cursor", &cursor));
            }
            let v = self.bot.call("conversations.list", Args::Form(&args)).map_err(err)?;
            for c in v.get("channels").and_then(Value::as_array).into_iter().flatten() {
                let (Some(id), Some(name)) = (c.get("id").and_then(Value::as_str), c.get("name").and_then(Value::as_str)) else { continue };
                let private = c.get("is_private").and_then(Value::as_bool).unwrap_or(false);
                let member = c.get("is_member").and_then(Value::as_bool).unwrap_or(false);
                // Private channels it isn't in aren't listed to it anyway.
                out.push(crate::ChannelInfo { id: id.into(), name: format!("#{name}"), member, private });
                self.names.lock().unwrap().insert(id.to_string(), Some(format!("#{name}")));
            }
            cursor = v.pointer("/response_metadata/next_cursor").and_then(Value::as_str).unwrap_or("").to_string();
            if cursor.is_empty() {
                break;
            }
        }
        out.sort_by(|a, b| b.member.cmp(&a.member).then(a.name.cmp(&b.name)));
        Ok(out)
    }

    fn join(&self, conversation: &str) -> Result<(), String> {
        self.bot.call("conversations.join", Args::Form(&[("channel", conversation)])).map(|_| ()).map_err(|e| {
            let e = err(e);
            if e.contains("missing_scope") { "It can't join by itself (made before it could): type /invite @it in that channel.".into() } else { e }
        })
    }

    fn direct(&self, user: &str) -> Result<String, String> {
        let v = self.bot.call("conversations.open", Args::Form(&[("users", user)])).map_err(err)?;
        v.pointer("/channel/id").and_then(Value::as_str).map(str::to_string).ok_or_else(|| "Slack gave no channel".into())
    }

    fn stop(&self) {
        if let Some(s) = self.socket.lock().unwrap().take() {
            s.stop();
        }
    }

    fn connected(&self) -> bool {
        self.socket.lock().unwrap().as_ref().is_some_and(|s| s.open_connections() > 0)
    }
}
