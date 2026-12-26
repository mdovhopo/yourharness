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
    /// Whether the bot is in a conversation, and when that was learned.
    inside: Mutex<HashMap<String, (bool, std::time::Instant)>>,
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
        // Learns the owner's token's scopes (whether it hears for them).
        if let Some(u) = &user {
            let _ = u.auth_test();
        }
        Ok(Arc::new(SlackConnection {
            bot,
            user,
            me,
            owner: config.owner_user,
            socket: Mutex::new(Some(socket)),
            people: Mutex::new(HashMap::new()),
            names: Mutex::new(HashMap::new()),
            inside: Mutex::new(HashMap::new()),
        }))
    }

    /// Calls `method` with the bot's token, and with the owner's where the bot can't see the
    /// conversation (one it hears only through them).
    fn call_either(&self, method: &str, args: Args<'_>) -> Result<Value, String> {
        match self.bot.call(method, args.clone()) {
            Err(e) if matches!(e.code(), Some("channel_not_found" | "not_in_channel" | "missing_scope")) && self.user.is_some() => {
                self.user.as_ref().unwrap().call(method, args).map_err(err)
            }
            other => other.map_err(err),
        }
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
            Some(t) => self.call_either("conversations.replies", Args::Form(&[("channel", conversation), ("ts", t), ("limit", &limit_s)])),
            None => self.call_either("conversations.history", Args::Form(&[("channel", conversation), ("limit", &limit_s)])),
        }?;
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
                            mentions_bot: self.me.bot_user_id.as_ref().is_some_and(|b| m.get("text").and_then(Value::as_str).is_some_and(|t| super::normalize::names_user(t, b))),
                            text: s("text").unwrap_or_default(),
                            files: super::normalize::files(m),
                            via_app: m.get("bot_id").is_some() && Some(&user) != self.me.bot_user_id.as_ref() && m.get("app_id").and_then(Value::as_str) == self.me.app_id.as_deref(),
                            from_app: (m.get("bot_id").is_some() && Some(&user) != self.me.bot_user_id.as_ref() && m.get("app_id").and_then(Value::as_str) != self.me.app_id.as_deref())
                                .then(|| m.pointer("/bot_profile/name").and_then(Value::as_str).or_else(|| m.get("username").and_then(Value::as_str)).unwrap_or("an app").to_string()),
                            parent_user: s("parent_user_id"),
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
            .call_either("conversations.info", Args::Form(&[("channel", conversation)]))
            .ok()
            .and_then(|v| v.pointer("/channel/name").and_then(Value::as_str).map(|n| format!("#{n}")));
        self.names.lock().unwrap().insert(conversation.to_string(), name.clone());
        name
    }

    fn channels(&self) -> Result<Vec<crate::ChannelInfo>, String> {
        // The bot's view (what it's in, public ones it could join), then its owner's (private
        // ones it isn't in), when their token may list them.
        let mut out: Vec<crate::ChannelInfo> = Vec::new();
        // `conversations.list` (every channel it can see) or `users.conversations` (only the
        // ones it's in). A page that fails after the first keeps what came: a big workspace
        // lists in part, and the rest is found by name or link (`find_channel`).
        let list = |client: &WebClient, method: &str| -> Result<Vec<(String, String, bool, bool)>, String> {
            let mut found = Vec::new();
            let mut cursor = String::new();
            // A big workspace: a few pages at most.
            for page in 0..10 {
                let mut args: Vec<(&str, &str)> = vec![("types", "public_channel,private_channel"), ("exclude_archived", "true"), ("limit", "500")];
                if !cursor.is_empty() {
                    args.push(("cursor", &cursor));
                }
                let v = match client.call(method, Args::Form(&args)) {
                    Ok(v) => v,
                    Err(_) if page > 0 => break,
                    Err(e) => return Err(err(e)),
                };
                let all_member = method == "users.conversations";
                for c in v.get("channels").and_then(Value::as_array).into_iter().flatten() {
                    let (Some(id), Some(name)) = (c.get("id").and_then(Value::as_str), c.get("name").and_then(Value::as_str)) else { continue };
                    let private = c.get("is_private").and_then(Value::as_bool).unwrap_or(false);
                    let member = all_member || c.get("is_member").and_then(Value::as_bool).unwrap_or(false);
                    found.push((id.to_string(), format!("#{name}"), member, private));
                }
                cursor = v.pointer("/response_metadata/next_cursor").and_then(Value::as_str).unwrap_or("").to_string();
                if cursor.is_empty() {
                    break;
                }
            }
            Ok(found)
        };
        for (id, name, member, private) in list(&self.bot, "conversations.list")? {
            self.names.lock().unwrap().insert(id.clone(), Some(name.clone()));
            out.push(crate::ChannelInfo { id, name, member, owner_in: false, private });
        }
        if let Some(user) = self.user.as_ref().filter(|u| u.scopes().is_some_and(|s| s.iter().any(|x| x == "channels:read"))) {
            if let Ok(theirs) = list(user, "users.conversations") {
                for (id, name, member, private) in theirs {
                    match out.iter_mut().find(|c| c.id == id) {
                        Some(c) => c.owner_in = member,
                        None if member => {
                            self.names.lock().unwrap().insert(id.clone(), Some(name.clone()));
                            out.push(crate::ChannelInfo { id, name, member: false, owner_in: true, private });
                        }
                        None => {}
                    }
                }
            }
        }
        out.sort_by(|a, b| b.member.cmp(&a.member).then(b.owner_in.cmp(&a.owner_in)).then(a.name.cmp(&b.name)));
        Ok(out)
    }

    fn find_channel(&self, query: &str) -> Result<crate::ChannelInfo, String> {
        let q = query.trim().trim_matches(['<', '>']);
        // `<#C0123|eng>` as Slack writes it, a link (`…/archives/C0123[/p…]`), or an id.
        let q = q.strip_prefix('#').unwrap_or(q);
        let q = q.split('|').next().unwrap_or(q);
        let from_link = q.split("/archives/").nth(1).map(|r| r.split(['/', '?']).next().unwrap_or(r));
        let id_like = |s: &str| s.len() >= 8 && s.starts_with(['C', 'G']) && s.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
        let id = from_link.map(str::to_string).or_else(|| id_like(q).then(|| q.to_string()));
        if let Some(id) = id {
            let info = |v: &Value| {
                let c = v.get("channel").cloned().unwrap_or_default();
                let name = c.get("name").and_then(Value::as_str).map(|n| format!("#{n}")).unwrap_or_else(|| id.clone());
                (name, c.get("is_private").and_then(Value::as_bool).unwrap_or(false), c.get("is_member").and_then(Value::as_bool).unwrap_or(false))
            };
            let mine = self.bot.call("conversations.info", Args::Form(&[("channel", &id)]));
            let (name, private, member, owner_in) = match (&mine, &self.user) {
                (Ok(v), _) => {
                    let (n, p, m) = info(v);
                    (n, p, m, false)
                }
                (Err(_), Some(user)) => match user.call("conversations.info", Args::Form(&[("channel", &id)])) {
                    Ok(v) => {
                        let (n, p, m) = info(&v);
                        (n, p, false, m)
                    }
                    Err(e) => return Err(format!("No channel {id} it or you can see ({}).", err(e))),
                },
                (Err(e), None) => return Err(format!("No channel {id} it can see ({}). For a private one, invite it there first.", e.code().unwrap_or("not found"))),
            };
            self.names.lock().unwrap().insert(id.clone(), Some(name.clone()));
            return Ok(crate::ChannelInfo { id, name, member, owner_in, private });
        }
        let want = q.trim().to_lowercase();
        if want.is_empty() {
            return Err("Type a channel's name, or paste its link.".into());
        }
        self.channels()?
            .into_iter()
            .find(|c| c.name.trim_start_matches('#').to_lowercase() == want)
            .ok_or_else(|| format!("No channel #{want} it or you can see. In Slack, open the channel's details and copy its link (or its ID at the bottom), and paste that here."))
    }

    fn bot_in(&self, conversation: &str) -> bool {
        if let Some((inside, at)) = self.inside.lock().unwrap().get(conversation)
            && at.elapsed() < std::time::Duration::from_secs(600)
        {
            return *inside;
        }
        // The bot's token sees its own DMs and the channels it can read; one it hears only
        // through its owner (their DMs with others, a private channel) isn't found.
        let inside = match self.bot.call("conversations.info", Args::Form(&[("channel", conversation)])) {
            Ok(v) => {
                let c = v.get("channel").cloned().unwrap_or_default();
                c.get("is_im").and_then(Value::as_bool) == Some(true) || c.get("is_member").and_then(Value::as_bool).unwrap_or(false)
            }
            Err(e) if matches!(e.code(), Some("channel_not_found" | "not_in_channel")) => false,
            // Unknown: assume it's its own, don't remember.
            Err(_) => return true,
        };
        self.inside.lock().unwrap().insert(conversation.to_string(), (inside, std::time::Instant::now()));
        inside
    }

    fn bot_in_now(&self, conversation: &str) -> bool {
        self.inside.lock().unwrap().remove(conversation);
        self.bot_in(conversation)
    }

    fn hears_for_owner(&self, recheck: bool) -> bool {
        let Some(user) = &self.user else { return false };
        if recheck || user.scopes().is_none() {
            let _ = user.auth_test();
        }
        // Hears it live (events on behalf of the owner) and finds what it missed (search).
        user.scopes().is_some_and(|s| ["im:history", "search:read"].iter().all(|need| s.iter().any(|x| x == need)))
    }

    fn search_since(&self, after: &str, limit: usize) -> Result<Vec<Message>, String> {
        let Some(user) = self.user.as_ref().filter(|u| u.scopes().is_some_and(|s| s.iter().any(|x| x == "search:read"))) else { return Ok(vec![]) };
        // `after:` takes a day and leaves it out: the day before the last one seen.
        let secs = after.split('.').next().and_then(|s| s.parse::<i64>().ok()).ok_or("not a time")?;
        let query = format!("after:{}", day_of(secs - 86_400));
        let mut out: Vec<Message> = Vec::new();
        for page in 1..=5 {
            let page_s = page.to_string();
            let v = user.call("search.messages", Args::Form(&[("query", &query), ("sort", "timestamp"), ("sort_dir", "desc"), ("count", "100"), ("page", &page_s)])).map_err(|e| crate::redact(&e.to_string()).into_owned())?;
            let matches = v.pointer("/messages/matches").and_then(Value::as_array).cloned().unwrap_or_default();
            let mut older = false;
            for m in &matches {
                let s = |k: &str| m.get(k).and_then(Value::as_str).map(str::to_string);
                let (Some(ts), Some(channel)) = (s("ts"), m.pointer("/channel/id").and_then(Value::as_str)) else { continue };
                if !crate::slack::ts_after(&ts, after) {
                    older = true;
                    continue;
                }
                let flag = |k: &str| m.pointer(&format!("/channel/{k}")).and_then(Value::as_bool).unwrap_or(false);
                let kind = if flag("is_im") {
                    ChannelKind::Dm
                } else if flag("is_mpim") {
                    ChannelKind::GroupDm
                } else if flag("is_private") || flag("is_group") {
                    ChannelKind::Group
                } else {
                    ChannelKind::Channel
                };
                let Some(who) = s("user").filter(|u| !u.is_empty()).or_else(|| s("bot_id")) else { continue };
                let text = s("text").unwrap_or_default();
                let link = s("permalink").and_then(|l| parse_message_link(&l));
                out.push(Message {
                    team: String::new(),
                    channel: channel.to_string(),
                    channel_kind: kind,
                    thread_ts: link.and_then(|(_, _, t)| t),
                    mentions_bot: self.me.bot_user_id.as_ref().is_some_and(|b| super::normalize::names_user(&text, b)),
                    ts,
                    text,
                    files: vec![],
                    via_app: false,
                    from_app: (s("user").is_none_or(|u| u.is_empty()) && m.get("bot_id").is_some()).then(|| s("username").unwrap_or_else(|| "an app".into())),
                    parent_user: None,
                    user: who,
                });
                if out.len() >= limit {
                    break;
                }
            }
            let pages = v.pointer("/messages/paging/pages").and_then(Value::as_u64).unwrap_or(1);
            if older || out.len() >= limit || page as u64 >= pages {
                break;
            }
        }
        out.sort_by(|a, b| if crate::slack::ts_after(&a.ts, &b.ts) { std::cmp::Ordering::Greater } else { std::cmp::Ordering::Less });
        Ok(out)
    }

    fn link(&self, conversation: &str, message: &str) -> Option<String> {
        let v = self.bot.call("chat.getPermalink", Args::Form(&[("channel", conversation), ("message_ts", message)])).ok()?;
        v.get("permalink").and_then(Value::as_str).map(str::to_string)
    }

    fn parse_link(&self, url: &str) -> Option<(String, String, Option<String>)> {
        parse_message_link(url)
    }

    fn join(&self, conversation: &str) -> Result<(), String> {
        self.inside.lock().unwrap().remove(conversation);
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

/// A Slack message link (`https://x.slack.com/archives/C123/p1700000000123456?thread_ts=…`) as
/// its conversation, message id and reply chain.
/// A day as Slack's search takes it (`2026-12-21`, UTC).
fn day_of(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    // Days to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

pub fn parse_message_link(url: &str) -> Option<(String, String, Option<String>)> {
    let rest = url.trim().trim_matches(['<', '>']).split("/archives/").nth(1)?;
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let mut parts = path.split('/');
    let conversation = parts.next().filter(|c| !c.is_empty())?.to_string();
    let p = parts.next()?.strip_prefix('p')?;
    if p.len() < 7 || !p.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let ts = format!("{}.{}", &p[..p.len() - 6], &p[p.len() - 6..]);
    let thread = query.split('&').find_map(|kv| kv.strip_prefix("thread_ts=")).map(|t| t.replace("%2E", ".")).filter(|t| t != &ts);
    Some((conversation, ts, thread))
}

#[cfg(test)]
mod link_tests {
    use super::parse_message_link;

    #[test]
    fn days_for_search() {
        assert_eq!(super::day_of(0), "1970-01-01");
        assert_eq!(super::day_of(1_797_848_351), "2026-12-21");
        assert_eq!(super::day_of(951_782_400), "2000-02-29");
    }

    #[test]
    fn message_links_parse() {
        assert_eq!(parse_message_link("https://acme.slack.com/archives/C0CU5KM4EAZ/p1797806740123456"), Some(("C0CU5KM4EAZ".into(), "1797806740.123456".into(), None)));
        assert_eq!(
            parse_message_link("https://acme.slack.com/archives/C1/p1797806799000200?thread_ts=1797806740.123456&cid=C1"),
            Some(("C1".into(), "1797806799.000200".into(), Some("1797806740.123456".into())))
        );
        assert_eq!(parse_message_link("https://acme.slack.com/archives/C1"), None);
        assert_eq!(parse_message_link("not a link"), None);
    }
}
