//! Bots at run time (docs/bots/README.md; the pure parts are `yh_core::bots`).
//!
//! Each enabled bot holds a live `Connection` per chat service (Slack first; the runtime only
//! speaks `yh_channels::Connection`). What arrives is batched per conversation (`Inbox`), and a
//! batch goes to that conversation's coordinator thread for the day: a thread in the bot's
//! workspace, with the bot's prompt, rules and tools. When its turn ends, its reply is posted
//! back (or nothing, with a ✅). Permission requests of the coordinator and every thread under
//! it are answered by the bot's rules; what the rules send to the owner goes to their DM with
//! buttons as well as the usual card, the first answer winning.
//!
//! Network calls never run on the main thread: they go to a thread of their own and come back
//! through `cx.spawn`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::{Context, Entity};
use yh_channels::ChannelKind;
use serde_json::Value;
use yh_channels::{ChannelEvent, Choice, ChoiceStyle, Connection, Voice, WorkStatus};
use yh_core::bots::{self, Autonomy, Batch, Bot, Incoming, Inbox, SecretRef, Verdict};
use yh_core::claude::{Decision, Timing};

use crate::state::bot_tools::{BotTools, Here};
use crate::state::thread::ThreadState;
use crate::state::workspace::Workspace;

/// How often the runtime looks at its inboxes, hours and resumes.
const TICK: Duration = Duration::from_millis(700);
/// A coordinator past this share of its context window is compacted between turns.
const COMPACT_AT: f64 = 0.6;

pub fn logs() -> bool {
    std::env::var("YH_BOT_LOG").is_ok_and(|v| v == "1")
}

macro_rules! blog {
    ($($t:tt)*) => { if logs() { eprintln!("BOT {}", format!($($t)*)); } };
}

/// One line of a bot's activity, for its page.
#[derive(Clone, Debug)]
pub struct Activity {
    pub at: f64,
    pub bot: String,
    pub text: String,
    pub warn: bool,
}

/// A live link of one bot to one service.
pub struct Live {
    pub conn: Arc<dyn Connection>,
    pub owner: Option<String>,
    pub owner_dm: Option<String>,
}

/// Where a coordinator's reply goes.
#[derive(Clone, Debug)]
pub struct Target {
    pub bot: String,
    pub conversation: String,
    /// The reply chain to answer in; `None`: the top of the conversation.
    pub thread: Option<String>,
    /// The messages this turn picked up (reacted 👀), to mark when it's over.
    pub picked: Vec<String>,
    /// Chat messages went in since the last reply: the turn's reply goes to the chat. A turn
    /// you started in the app (a whisper) is answered there only.
    pub from_chat: bool,
}

/// A question put to the owner in chat about a waiting request.
#[derive(Clone, Debug)]
struct Asked {
    bot: String,
    thread: String,
    request: String,
    conversation: String,
    message: String,
}

#[derive(Default)]
pub struct BotsRuntime {
    pub live: HashMap<String, Live>,
    /// Connecting now, or why it couldn't.
    pub status: HashMap<String, String>,
    inboxes: HashMap<String, Inbox>,
    /// Place key → where its messages came from (for replies), the newest thread asked in.
    places: HashMap<String, (String, String, Option<String>)>,
    /// Coordinator thread → where its turn's reply goes.
    targets: HashMap<String, Target>,
    /// Messages this app posted as the owner: their echo isn't a message to act on.
    posted: Arc<Mutex<HashSet<String>>>,
    /// Coordinator thread → where its tools speak (moved on as messages come).
    heres: HashMap<String, Arc<Mutex<Here>>>,
    /// Requests already put to the rules (thread:request), so each is decided once.
    decided: HashSet<String>,
    /// Questions put to the owner, by the chat message that asks.
    asked: HashMap<String, Asked>,
    /// Reply chains the bot has spoken in, by conversation: follow-ups there need no mention.
    engaged: HashSet<String>,
    /// Coordinators cut off by a usage limit: when to carry on.
    resume: HashMap<String, f64>,
    /// Who people are, by service id.
    names: HashMap<String, String>,
    pub activity: VecDeque<Activity>,
    started: bool,
    /// The bot the Bots page shows.
    pub chosen: Option<String>,
    /// New Bot asked for from a workspace's menu: a count (each ask opens the card again) and
    /// the workspace it'll work in.
    pub new_in: Option<(u64, String)>,
    /// Whether a Slack workspace is connected for making bots: read from the Keychain once, off
    /// the main thread (a read can wait on a macOS prompt), `None` until then.
    pub slack_ready: Option<bool>,
    slack_checking: bool,
    /// Messages already taken in (live or caught up), so none is handled twice.
    handled: HashSet<String>,
    /// A new bot being made, while it is.
    pub setup: Option<Setup>,
    /// Conversations' names (`#eng`), by id.
    place_names: HashMap<String, String>,
    /// Messages marked ⏰ (after hours): the mark comes off when they're picked up.
    alarmed: HashSet<String>,
}

/// Making a new bot and its Slack app (`create_bot`), as the New Bot card shows it.
#[derive(Clone, Debug)]
pub struct Setup {
    /// Where it is, in a line.
    pub stage: String,
    pub error: Option<String>,
    /// The install page, while it waits for you there (to open it again).
    pub authorize_url: Option<String>,
    pub busy: bool,
    cancel: Arc<std::sync::atomic::AtomicBool>,
}

enum SetupStep {
    Stage(String),
    Url(String),
    Done(Result<(Bot, String), String>),
}

/// `YH_BOT_SECRETS_FILE`: test runs keep new bots' tokens (and read the configuration token)
/// in the development secrets file, never the Keychain, which would ask.
fn dev_secrets() -> Option<String> {
    std::env::var("YH_BOT_SECRETS_FILE").ok().filter(|p| !p.is_empty())
}

/// A bot's id from its name: `scout-3f2a`.
fn new_bot_id(name: &str) -> String {
    let slug: String = name.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect::<String>().split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    format!("{}-{:04x}", if slug.is_empty() { "bot".into() } else { slug }, nanos & 0xffff)
}

/// Where each bot last read a conversation (`<bot>|<conversation>` → the newest message's id):
/// what came while it was away is caught up from there.
const SEEN: &str = "botsSeen";
/// Sessions you took over: nothing posts by itself until you hand them back.
const TAKEN: &str = "botsTakenOver";
/// What bots did lately, newest first, for their page.
const ACTIVITY: &str = "botsActivity";

/// What a bot is up to, in a word, for the sidebar and its page.
#[derive(Clone, Debug, PartialEq)]
pub enum BotState {
    Off,
    Paused,
    Connecting,
    /// Can't reach its chat: why.
    Offline(String),
    /// Outside its working hours: when they start.
    AfterHours(f64),
    /// Something waits for the owner's answer.
    Waiting,
    Working,
    Idle,
}

impl BotState {
    pub fn label(&self) -> String {
        match self {
            BotState::Off => "Off".into(),
            BotState::Paused => "Paused".into(),
            BotState::Connecting => "Connecting…".into(),
            BotState::Offline(_) => "Offline".into(),
            BotState::AfterHours(at) => format!("Back at {}", bots::clock_of(*at)),
            BotState::Waiting => "Waiting for you".into(),
            BotState::Working => "Working".into(),
            BotState::Idle => "Online".into(),
        }
    }
}

/// One of a bot's threads, for its page: a session (a conversation's day) or a sub-thread.
#[derive(Clone, Debug)]
pub struct BotThread {
    pub id: String,
    pub title: String,
    pub running: bool,
    pub waiting: bool,
    pub settled: bool,
    pub day: Option<String>,
    pub updated_at: f64,
    /// Its sub-threads (sessions only).
    pub workers: Vec<BotThread>,
    /// You took it over (sessions only).
    pub taken: bool,
}

/// Now, for bots: `YH_BOT_CLOCK_OFFSET=<seconds>` moves it (test runs: after hours, tomorrow).
fn now() -> f64 {
    static OFFSET: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
    yh_core::automations::now() + *OFFSET.get_or_init(|| std::env::var("YH_BOT_CLOCK_OFFSET").ok().and_then(|v| v.parse().ok()).unwrap_or(0.))
}

/// `<bot>|<service>|<conversation>`: one coordinator thread a conversation a day.
fn place_key(bot: &str, service: &str, conversation: &str) -> String {
    format!("{bot}|{service}|{conversation}")
}

/// Runs `work` on a thread of its own, then `then` on the main thread with its result.
fn off_main<T: Send + 'static>(cx: &mut Context<Workspace>, work: impl FnOnce() -> T + Send + 'static, then: impl FnOnce(&mut Workspace, T, &mut Context<Workspace>) + 'static) {
    let (tx, rx) = flume::bounded(1);
    std::thread::spawn(move || {
        let _ = tx.send(work());
    });
    cx.spawn(async move |this, cx| {
        if let Ok(v) = rx.recv_async().await {
            let _ = this.update(cx, |ws, cx| then(ws, v, cx));
        }
    })
    .detach();
}

/// Fire and forget, off the main thread.
fn off_main_quiet(work: impl FnOnce() + Send + 'static) {
    std::thread::spawn(work);
}

/// Starts the runtime: bots connect, and a tick looks at inboxes, hours and resumes.
/// Not in perf runs, nor with `YH_BOTS=0`.
pub fn start(cx: &mut Context<Workspace>) {
    if std::env::var("YH_PERF").is_ok() || std::env::var("YH_BOTS").is_ok_and(|v| v == "0") {
        return;
    }
    cx.spawn(async move |this, cx| {
        cx.background_executor().timer(Duration::from_secs(2)).await;
        if this.update(cx, |ws, cx| {
            ws.seed_bots(cx);
            ws.connect_bots(cx);
            // `YH_OPEN_BOTS=1`: the Bots page open, for snapshots.
            if std::env::var("YH_OPEN_BOTS").is_ok_and(|v| v == "1") {
                ws.open_bots(None, cx);
            }
            // `YH_BOT_TAKE_OVER=<thread id>`: that session taken over at launch, as its button does.
            if let Ok(id) = std::env::var("YH_BOT_TAKE_OVER") {
                ws.set_taken_over(&id, true, cx);
            }
            // `YH_BOT_NEW=<name>`: a new bot made at launch as Create Bot does, in the first
            // project that isn't Home (with `YH_BOT_SECRETS_FILE` and `YH_BOT_SETUP_BROWSER=log`).
            if let Ok(name) = std::env::var("YH_BOT_NEW") {
                let home = ws.home_project();
                if let Some(project) = ws.projects.iter().find(|p| Some(&p.id) != home.as_ref()).map(|p| p.id.clone()) {
                    ws.create_bot(name, project, "Test bot made by the setup flow. Keep replies very short.".into(), cx);
                }
            }
        })
        .is_err()
        {
            return;
        }
        // `YH_BOT_HAND=<thread id>:<bot id>`: that thread handed to the bot once it's connected,
        // as the thread menu's Ask … to Carry On does.
        let mut hand = std::env::var("YH_BOT_HAND").ok().and_then(|v| v.split_once(':').map(|(t, b)| (t.to_string(), b.to_string())));
        loop {
            cx.background_executor().timer(TICK).await;
            if let Some((thread, bot)) = hand.clone() {
                let done = this.update(cx, |ws, cx| {
                    let ready = ws.bots.live.get(&bot).is_some_and(|l| l.owner_dm.is_some());
                    if ready {
                        eprintln!("BOT hand {thread} to {bot}");
                        ws.hand_to_bot(&thread, &bot, cx);
                    }
                    ready
                });
                if done.unwrap_or(true) {
                    hand = None;
                }
            }
            if this.update(cx, |ws, cx| ws.bots_tick(cx)).is_err() {
                break;
            }
        }
    })
    .detach();
}

impl Workspace {
    pub fn bots(&self) -> Vec<Bot> {
        bots::read(self.library.setting(bots::SETTING).as_ref())
    }

    pub fn bot(&self, id: &str) -> Option<Bot> {
        self.bots().into_iter().find(|b| b.id == id)
    }

    pub fn save_bots(&mut self, list: &[Bot], cx: &mut Context<Self>) {
        let value = bots::write(self.library.setting(bots::SETTING).as_ref(), list);
        self.library.set_setting(bots::SETTING, &value);
        cx.notify();
    }

    /// Changes one bot and saves it.
    pub fn edit_bot(&mut self, id: &str, cx: &mut Context<Self>, change: impl FnOnce(&mut Bot)) {
        let mut list = self.bots();
        if let Some(b) = list.iter_mut().find(|b| b.id == id) {
            change(b);
        }
        self.save_bots(&list, cx);
    }

    /// `YH_BOTS_SEED=<bots.json>`: a list of bots saved at launch (test runs, scratch data
    /// only). A `project_id` that's a folder becomes the project there.
    fn seed_bots(&mut self, cx: &mut Context<Self>) {
        let Ok(path) = std::env::var("YH_BOTS_SEED") else { return };
        if std::env::var("YH_DATA_DIR").is_err() {
            eprintln!("BOT seed refused: only with YH_DATA_DIR");
            return;
        }
        let Some(value) = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else {
            eprintln!("BOT seed unreadable: {path}");
            return;
        };
        let mut list = bots::read(Some(&value));
        for b in &mut list {
            if b.project_id.starts_with('/') {
                let want = b.project_id.trim_end_matches('/').to_string();
                if let Some(p) = self.projects.iter().find(|p| p.path.trim_end_matches('/') == want) {
                    b.project_id = p.id.clone();
                }
            }
        }
        eprintln!("BOT seeded {} bot(s)", list.len());
        // Merged by id: bots made in the app since stay.
        let mut all = self.bots();
        for b in list {
            match all.iter_mut().find(|x| x.id == b.id) {
                Some(x) => *x = b,
                None => all.push(b),
            }
        }
        self.save_bots(&all, cx);
    }

    pub fn default_autonomy(&self) -> Autonomy {
        self.library.setting(bots::DEFAULT_AUTONOMY).and_then(|v| v.as_str().and_then(Autonomy::from_str)).unwrap_or_default()
    }

    pub fn autonomy_of(&self, bot: &Bot) -> Autonomy {
        bot.autonomy.unwrap_or_else(|| self.default_autonomy())
    }

    pub fn bots_paused(&self) -> bool {
        self.library.setting(bots::PAUSED_ALL).and_then(|v| v.as_bool()).unwrap_or(false)
    }

    pub fn note_bot(&mut self, bot: &str, text: impl Into<String>, warn: bool) {
        let text = text.into();
        blog!("{bot}: {text}");
        // The same line again (Connected after each launch): once is enough.
        if self.bots.activity.iter().find(|a| a.bot == bot).is_some_and(|a| a.text == text) {
            return;
        }
        self.bots.activity.push_front(Activity { at: now(), bot: bot.to_string(), text, warn });
        self.bots.activity.truncate(150);
        // Kept across launches: what a bot did overnight is still there in the morning.
        let saved: Vec<Value> = self.bots.activity.iter().map(|a| serde_json::json!({ "at": a.at, "bot": a.bot, "text": a.text, "warn": a.warn })).collect();
        self.library.set_setting(ACTIVITY, &Value::Array(saved));
    }

    /// The bot a thread belongs to: its own coordinator, or a thread under one.
    pub fn bot_of_thread(&self, thread: &str, cx: &gpui_kit::App) -> Option<(Bot, String)> {
        let mut id = thread.to_string();
        for _ in 0..6 {
            let t = self.thread(&id)?;
            let meta = &t.read(cx).meta;
            if let Some(bot) = &meta.bot_id {
                return self.bot(bot).map(|b| (b, id));
            }
            id = meta.parent_id.clone()?;
        }
        None
    }

    pub fn bot_state(&self, bot: &Bot, cx: &gpui_kit::App) -> BotState {
        if !bot.enabled {
            return BotState::Off;
        }
        if bot.paused || self.bots_paused() {
            return BotState::Paused;
        }
        if !self.bots.live.contains_key(&bot.id) {
            return match self.bots.status.get(&bot.id).map(String::as_str) {
                Some("Connecting…") | None => BotState::Connecting,
                Some(why) => BotState::Offline(why.to_string()),
            };
        }
        if let Some(why) = self.bots.status.get(&bot.id).filter(|s| s.as_str() != "Online") {
            return BotState::Offline(why.clone());
        }
        // One pass over the threads (the sidebar asks on every draw): its sessions, then
        // whatever's nested under them.
        let mut sessions: HashSet<&str> = HashSet::new();
        let (mut running, mut waiting) = (false, false);
        for t in &self.threads {
            let r = t.read(cx);
            if r.meta.bot_id.as_deref() == Some(bot.id.as_str()) {
                sessions.insert(r.id());
                running |= r.run.running;
                waiting |= r.waiting_for_you();
            }
        }
        for t in &self.threads {
            let r = t.read(cx);
            if r.meta.parent_id.as_deref().is_some_and(|p| sessions.contains(p)) {
                running |= r.run.running;
                waiting |= r.waiting_for_you();
            }
        }
        if waiting || self.bots.asked.values().any(|a| a.bot == bot.id) {
            return BotState::Waiting;
        }
        if running {
            return BotState::Working;
        }
        let t = now();
        if !bot.working(t) {
            return BotState::AfterHours(bot.hours.as_ref().map(|h| h.next_open(t)).unwrap_or(t));
        }
        BotState::Idle
    }

    /// A bot's sessions, newest first, each with its sub-threads.
    pub fn bot_threads(&self, bot: &str, cx: &gpui_kit::App) -> Vec<BotThread> {
        let info = |t: &Entity<ThreadState>| {
            let r = t.read(cx);
            BotThread { id: r.id().to_string(), title: r.title.clone(), running: r.run.running, waiting: r.waiting_for_you(), settled: r.meta.settled_at.is_some(), day: r.meta.bot_day.clone(), updated_at: r.meta.updated_at, workers: vec![], taken: self.taken_over(r.id()) }
        };
        let mut sessions: Vec<BotThread> = self.threads.iter().filter(|t| t.read(cx).meta.bot_id.as_deref() == Some(bot)).map(info).collect();
        let index: HashMap<String, usize> = sessions.iter().enumerate().map(|(i, s)| (s.id.clone(), i)).collect();
        for t in &self.threads {
            if let Some(&i) = t.read(cx).meta.parent_id.as_ref().and_then(|p| index.get(p)) {
                let w = info(t);
                sessions[i].workers.push(w);
            }
        }
        for s in &mut sessions {
            s.workers.sort_by(|a, b| b.updated_at.total_cmp(&a.updated_at));
        }
        sessions.sort_by(|a, b| b.updated_at.total_cmp(&a.updated_at));
        sessions
    }

    /// The Bots page, on this bot (or the one it was on).
    /// New Bot from a workspace's menu: the Bots page with its card open, that workspace picked.
    pub fn new_bot_in(&mut self, project: &str, cx: &mut Context<Self>) {
        let n = self.bots.new_in.as_ref().map_or(1, |(n, _)| n + 1);
        self.bots.new_in = Some((n, project.to_string()));
        self.open_bots(None, cx);
    }

    /// Each thread that belongs to a bot (its sessions and what they started, however deep),
    /// with the bot's id: the sidebar lists them under the bot, not with the other threads.
    pub fn bot_owned_threads(&self, cx: &gpui_kit::App) -> HashMap<String, String> {
        let metas: HashMap<&str, (Option<&str>, Option<&str>)> = self.threads.iter().map(|t| {
            let m = &t.read(cx).meta;
            (m.id.as_str(), (m.parent_id.as_deref(), m.bot_id.as_deref()))
        }).collect();
        let mut out = HashMap::new();
        if !metas.values().any(|(_, b)| b.is_some()) {
            return out;
        }
        for &id in metas.keys() {
            let mut cur = Some(id);
            for _ in 0..8 {
                let Some(c) = cur else { break };
                let Some((parent, bot)) = metas.get(c) else { break };
                if let Some(b) = bot {
                    out.insert(id.to_string(), b.to_string());
                    break;
                }
                cur = *parent;
            }
        }
        out
    }

    pub fn open_bots(&mut self, bot: Option<String>, cx: &mut Context<Self>) {
        if bot.is_some() {
            self.bots.chosen = bot;
        }
        if self.bots.chosen.as_ref().is_none_or(|c| self.bot(c).is_none()) {
            self.bots.chosen = self.bots().first().map(|b| b.id.clone());
        }
        self.page = Some(crate::state::workspace::Page::Bots);
        cx.emit(crate::state::workspace::WorkspaceEvent::PageOpened);
        cx.notify();
    }

    /// Pauses or resumes one bot: paused, it hangs up; what comes meanwhile isn't seen.
    pub fn set_bot_paused(&mut self, id: &str, paused: bool, cx: &mut Context<Self>) {
        self.edit_bot(id, cx, |b| b.paused = paused);
        self.note_bot(id, if paused { "Paused" } else { "Resumed" }, false);
        self.connect_bots(cx);
    }

    /// The channels a bot could watch, read from its chat off the main thread; `then` gets them
    /// (or why not) on the main thread.
    pub fn bot_channels(&mut self, bot_id: &str, cx: &mut Context<Self>, then: impl FnOnce(&mut Workspace, Result<Vec<yh_channels::ChannelInfo>, String>, &mut Context<Workspace>) + 'static) {
        let Some(conn) = self.bots.live.get(bot_id).map(|l| l.conn.clone()) else {
            then(self, Err("It isn't connected: reconnect it first.".into()), cx);
            return;
        };
        off_main(cx, move || conn.channels(), then);
    }

    /// Watches a channel (joining it first if it's public and the bot isn't in it): every
    /// message there, from you, until changed on its page.
    pub fn watch_channel(&mut self, bot_id: &str, channel: yh_channels::ChannelInfo, cx: &mut Context<Self>) {
        let Some(conn) = self.bots.live.get(bot_id).map(|l| l.conn.clone()) else { return };
        let bot_id = bot_id.to_string();
        let service = conn.service().to_string();
        off_main(
            cx,
            move || if channel.member { Ok(channel) } else { conn.join(&channel.id).map(|()| channel) },
            move |ws, joined, cx| match joined {
                Ok(c) => {
                    ws.bots.place_names.insert(c.id.clone(), c.name.clone());
                    ws.note_bot(&bot_id, format!("Watching {}", c.name), false);
                    ws.edit_bot(&bot_id, cx, |b| {
                        if b.watching(&service, &c.id).is_none() {
                            b.watch.push(bots::Watch { service: service.clone(), conversation: c.id.clone(), name: c.name.clone(), every: true, anyone: false, brief: String::new() });
                        }
                    });
                }
                Err(e) => ws.note_bot(&bot_id, format!("Couldn't watch that channel: {e}"), true),
            },
        );
    }

    pub fn edit_watch(&mut self, bot_id: &str, conversation: &str, cx: &mut Context<Self>, change: impl FnOnce(&mut bots::Watch)) {
        self.edit_bot(bot_id, cx, |b| {
            if let Some(w) = b.watch.iter_mut().find(|w| w.conversation == conversation) {
                change(w);
            }
        });
    }

    /// Stops watching a channel: it hears only your mentions there again.
    pub fn unwatch_channel(&mut self, bot_id: &str, conversation: &str, cx: &mut Context<Self>) {
        self.edit_bot(bot_id, cx, |b| b.watch.retain(|w| w.conversation != conversation));
    }

    pub fn reconnect_bot(&mut self, id: &str, cx: &mut Context<Self>) {
        self.disconnect_bot(id);
        self.bots.status.remove(id);
        self.connect_bots(cx);
        cx.notify();
    }

    /// Connects every enabled bot that isn't yet.
    pub fn connect_bots(&mut self, cx: &mut Context<Self>) {
        if !self.bots.started {
            let saved = self.library.setting(ACTIVITY).and_then(|v| v.as_array().cloned()).unwrap_or_default();
            self.bots.activity = saved
                .iter()
                .filter_map(|a| Some(Activity { at: a.get("at")?.as_f64()?, bot: a.get("bot")?.as_str()?.to_string(), text: a.get("text")?.as_str()?.to_string(), warn: a.get("warn").and_then(Value::as_bool).unwrap_or(false) }))
                .collect();
        }
        self.bots.started = true;
        let paused_all = self.bots_paused();
        for bot in self.bots() {
            let want = bot.enabled && !bot.paused && !paused_all;
            if want && !self.bots.live.contains_key(&bot.id) && !self.bots.status.get(&bot.id).is_some_and(|s| s == "Connecting…") {
                self.connect_bot(&bot, cx);
            } else if !want && self.bots.live.contains_key(&bot.id) {
                self.disconnect_bot(&bot.id);
            }
        }
    }

    pub fn disconnect_bot(&mut self, id: &str) {
        if let Some(live) = self.bots.live.remove(id) {
            let conn = live.conn.clone();
            off_main_quiet(move || conn.stop());
            self.bots.status.insert(id.to_string(), "Off".into());
            self.note_bot(id, "Disconnected", false);
            self.bots.status.remove(id);
        }
    }

    fn connect_bot(&mut self, bot: &Bot, cx: &mut Context<Self>) {
        let Some(link) = bot.channels.iter().find(|c| c.enabled && c.service == "slack").cloned() else {
            self.bots.status.insert(bot.id.clone(), "Not connected to a chat".into());
            return;
        };
        self.bots.status.insert(bot.id.clone(), "Connecting…".into());
        let id = bot.id.clone();
        let base = std::env::var("YH_SLACK_API").unwrap_or_else(|_| yh_channels::slack::web::DEFAULT_BASE_URL.to_string());
        let (tx, rx) = flume::unbounded::<ChannelEvent>();
        off_main(
            cx,
            move || {
                let tokens = match &link.secrets {
                    SecretRef::Keychain { service } => yh_channels::secrets::from_keychain(service),
                    SecretRef::File { path, key } => yh_channels::secrets::from_file(path, key)?,
                };
                let (Some(app), Some(bot_token)) = (tokens.app, tokens.bot) else { return Err("Its Slack tokens are missing.".to_string()) };
                let config = yh_channels::slack::SlackConfig { app_token: app, bot_token, user_token: tokens.user, app_id: link.app_id.clone(), owner_user: link.owner_user.clone(), base_url: base };
                let conn: Arc<dyn Connection> = yh_channels::slack::SlackConnection::connect(config, tx)?;
                let owner_dm = link.owner_user.as_deref().and_then(|o| conn.direct(o).ok());
                Ok((conn, link.owner_user.clone(), owner_dm))
            },
            move |ws, result: Result<(Arc<dyn Connection>, Option<String>, Option<String>), String>, cx| match result {
                Ok((conn, owner, owner_dm)) => {
                    ws.bots.status.insert(id.clone(), "Online".into());
                    ws.note_bot(&id, "Connected to Slack", false);
                    ws.bots.live.insert(id.clone(), Live { conn: conn.clone(), owner, owner_dm });
                    ws.listen(&id, conn, rx, cx);
                    ws.catch_up(&id, cx);
                    cx.notify();
                }
                Err(e) => {
                    ws.bots.status.insert(id.clone(), e.clone());
                    ws.note_bot(&id, format!("Couldn't connect: {e}"), true);
                    cx.notify();
                }
            },
        );
    }

    /// Events from one bot's connection, names looked up off the main thread.
    fn listen(&mut self, bot: &str, conn: Arc<dyn Connection>, rx: flume::Receiver<ChannelEvent>, cx: &mut Context<Self>) {
        let bot = bot.to_string();
        let (named_tx, named_rx) = flume::unbounded::<(ChannelEvent, Option<String>, Option<String>)>();
        std::thread::Builder::new()
            .name(format!("bot-{bot}"))
            .spawn(move || {
                while let Ok(ev) = rx.recv() {
                    let (name, place) = match &ev {
                        ChannelEvent::Message(m) => (conn.person(&m.user).map(|p| p.name), (m.channel_kind != ChannelKind::Dm).then(|| conn.conversation_name(&m.channel)).flatten()),
                        _ => (None, None),
                    };
                    if named_tx.send((ev, name, place)).is_err() {
                        break;
                    }
                }
            })
            .ok();
        cx.spawn(async move |this, cx| {
            while let Ok((ev, name, place)) = named_rx.recv_async().await {
                if let Some(p) = place {
                    let _ = this.update(cx, |ws, _| ws.bots.place_names.insert(ev_channel(&ev), p));
                }
                if this.update(cx, |ws, cx| ws.on_bot_event(&bot, ev, name, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn on_bot_event(&mut self, bot_id: &str, ev: ChannelEvent, name: Option<String>, cx: &mut Context<Self>) {
        let Some(bot) = self.bot(bot_id) else { return };
        let Some(live) = self.bots.live.get(bot_id) else { return };
        let (conn, owner) = (live.conn.clone(), live.owner.clone());
        match ev {
            ChannelEvent::Message(m) => {
                if m.via_app && self.bots.posted.lock().unwrap().contains(&m.ts) {
                    return;
                }
                if conn.bot_user().as_deref() == Some(m.user.as_str()) || !self.bots.handled.insert(format!("{bot_id}|{}", m.ts)) {
                    return;
                }
                if let Some(n) = &name {
                    self.bots.names.insert(m.user.clone(), n.clone());
                }
                let dm = m.channel_kind == ChannelKind::Dm;
                let root = m.thread_root().to_string();
                let engaged = self.bots.engaged.contains(&format!("{}:{}", m.channel, root));
                let watch = if dm { None } else { bot.watching(conn.service(), &m.channel).cloned() };
                let app = m.from_app.is_some();
                // In channels: a mention, a follow-up in a chain it's speaking in, or anything at
                // all where it watches every message. Another app in a DM: never.
                let relevant = (dm && !app) || m.mentions_bot || engaged || watch.as_ref().is_some_and(|w| w.every);
                let is_owner = !app && owner.as_deref() == Some(m.user.as_str());
                // Who may ask: the owner (and those it acts for), or anyone, apps too, where it
                // was told to take anyone's requests.
                let acts = relevant && ((!app && bot.acts_for(&m.user, owner.as_deref())) || watch.as_ref().is_some_and(|w| w.anyone));
                let name = m.from_app.clone().or(name);
                let key = place_key(bot_id, conn.service(), &m.channel);
                let label = if dm {
                    format!("DM with {}", name.clone().unwrap_or_else(|| "the owner".into()))
                } else {
                    self.bots.place_names.get(&m.channel).cloned().or_else(|| watch.as_ref().map(|w| w.name.clone()).filter(|n| !n.is_empty())).unwrap_or_else(|| format!("channel {}", m.channel))
                };
                if acts {
                    // Answer where it was asked: in its chain, or at the top of a DM.
                    let reply_in = if dm { m.thread_ts.clone() } else { Some(root.clone()) };
                    self.bots.places.insert(key.clone(), (label, m.channel.clone(), reply_in));
                }
                if !relevant && !self.bots.places.contains_key(&key) {
                    return;
                }
                let incoming = Incoming {
                    id: m.ts.clone(),
                    user: m.user.clone(),
                    name: name.unwrap_or_else(|| m.user.clone()),
                    text: strip_mention(&m.text, conn.bot_user().as_deref()),
                    thread: m.thread_ts.clone(),
                    at: now(),
                    acts,
                    owner: is_owner,
                    mentions_bot: m.mentions_bot,
                    app,
                };
                // A channel it watches every message of stays quiet: no ⏰ on each one.
                let quiet = watch.as_ref().is_some_and(|w| w.every);
                if acts && !quiet && (!bot.working(now()) || bot.paused || self.bots_paused()) {
                    // Outside its hours: a ⏰ on the owner's message, handled when the day starts.
                    let (c, ts) = (m.channel.clone(), m.ts.clone());
                    self.bots.alarmed.insert(ts.clone());
                    off_main_quiet(move || {
                        let _ = conn.react(&c, &ts, "alarm_clock", true, Voice::Bot);
                    });
                    self.note_bot(bot_id, format!("Got a message after hours from {}; it waits", incoming.name), false);
                }
                if acts {
                    self.note_bot(bot_id, format!("Message from {}{}", incoming.name, if is_owner { " (owner)" } else { "" }), false);
                }
                self.bots.inboxes.entry(bot_id.to_string()).or_default().push(&key, incoming);
            }
            ChannelEvent::Interaction(i) => {
                let Some(asked) = self.bots.asked.get(&i.message_ts.clone().unwrap_or_default()).cloned() else { return };
                if owner.as_deref() != Some(i.user.as_str()) {
                    self.note_bot(bot_id, format!("Ignored a button from {} (not the owner)", i.user), true);
                    return;
                }
                let allow = i.action_id == "allow";
                self.answer_asked(&asked, allow, "in Slack", cx);
            }
            ChannelEvent::Reaction(r) => {
                if !r.added || owner.as_deref() != Some(r.user.as_str()) {
                    return;
                }
                let Some(asked) = self.bots.asked.get(&r.message_ts).cloned() else { return };
                let allow = matches!(r.reaction.as_str(), "white_check_mark" | "+1" | "heavy_check_mark" | "ok" | "thumbsup");
                let deny = matches!(r.reaction.as_str(), "x" | "-1" | "no_entry" | "thumbsdown" | "no_entry_sign");
                if allow || deny {
                    self.answer_asked(&asked, allow, "with a reaction", cx);
                }
            }
            ChannelEvent::Stop(s) => {
                let key = place_key(bot_id, conn.service(), &s.channel);
                if let Some(thread) = self.coordinator_for(&key, &bot, false, cx) {
                    self.note_bot(bot_id, "Stopped from Slack", false);
                    self.stop(&thread, &Default::default(), cx);
                }
            }
            ChannelEvent::Connection(c) => {
                let text = format!("{c:?}");
                self.bots.status.insert(bot_id.to_string(), if matches!(c, yh_channels::ConnectionState::Connected) { "Online".into() } else { text.clone() });
                if !matches!(c, yh_channels::ConnectionState::Connected) {
                    self.note_bot(bot_id, text, true);
                } else {
                    self.catch_up(bot_id, cx);
                }
                cx.notify();
            }
        }
    }

    /// Whether a Slack workspace is connected for making bots (its configuration token kept),
    /// as last read; `None` before `check_slack_ready` has answered.
    pub fn slack_ready(&self) -> Option<bool> {
        self.bots.slack_ready
    }

    /// Reads whether the configuration token is kept, off the main thread, once.
    pub fn check_slack_ready(&mut self, cx: &mut Context<Self>) {
        if self.bots.slack_ready.is_some() || self.bots.slack_checking {
            return;
        }
        self.bots.slack_checking = true;
        let dev = dev_secrets();
        off_main(
            cx,
            move || match dev {
                Some(path) => yh_channels::secrets::config_refresh_from_file(&path).is_some(),
                None => yh_channels::slack::setup::has_config_token(),
            },
            |ws, ready, cx| {
                ws.bots.slack_checking = false;
                ws.bots.slack_ready = Some(ready);
                cx.notify();
            },
        );
    }

    /// Keeps a pasted configuration refresh token, after Slack takes it.
    pub fn connect_slack_workspace(&mut self, refresh: String, cx: &mut Context<Self>) {
        self.bots.setup = Some(Setup { stage: "Checking the token with Slack…".into(), error: None, authorize_url: None, busy: true, cancel: Default::default() });
        cx.notify();
        off_main(
            cx,
            move || yh_channels::slack::setup::save_refresh_token(&refresh, None).map(|t| t.team_id),
            |ws, r, cx| {
                if r.is_ok() {
                    ws.bots.slack_ready = Some(true);
                }
                ws.bots.setup = Some(match r {
                    Ok(team) => Setup { stage: format!("Slack workspace connected{}.", team.map(|t| format!(" ({t})")).unwrap_or_default()), error: None, authorize_url: None, busy: false, cancel: Default::default() },
                    Err(e) => Setup { stage: String::new(), error: Some(e), authorize_url: None, busy: false, cancel: Default::default() },
                });
                cx.notify();
            },
        );
    }

    /// Makes a bot and its own Slack app: the app from a manifest, its install page in your
    /// browser, the answer caught on 127.0.0.1, the tokens kept, the bot saved and connected.
    pub fn create_bot(&mut self, name: String, project_id: String, charter: String, cx: &mut Context<Self>) {
        if self.bots.setup.as_ref().is_some_and(|s| s.busy) {
            return;
        }
        let cancel: Arc<std::sync::atomic::AtomicBool> = Default::default();
        self.bots.setup = Some(Setup { stage: "Making its Slack app…".into(), error: None, authorize_url: None, busy: true, cancel: cancel.clone() });
        cx.notify();
        let id = new_bot_id(&name);
        let base = std::env::var("YH_SLACK_API").ok();
        let dev = dev_secrets();
        let (tx, rx) = flume::unbounded::<SetupStep>();
        std::thread::Builder::new()
            .name("bot-setup".into())
            .spawn(move || {
                use yh_channels::slack::setup as su;
                let run = || -> Result<(Bot, String), String> {
                    let config = su::config_token(base.as_deref(), dev.as_deref())?;
                    let manifest = su::manifest(&name, &format!("{name}: a teammate working through YourHarness"));
                    let created = su::create_app(&config.access, &manifest, base.as_deref())?;
                    let state = format!("{id}-{}", std::process::id());
                    let url = su::authorize_url(&created.client_id, &state, config.team_id.as_deref());
                    let _ = tx.send(SetupStep::Url(url.clone()));
                    let _ = tx.send(SetupStep::Stage("Waiting for you to allow it in Slack (in your browser)…".into()));
                    let caught = su::catch_redirect(&state, Duration::from_secs(600), &cancel);
                    let code = match caught {
                        Ok(c) => c,
                        Err(e) => {
                            // Given up halfway: the app it made goes too.
                            let _ = su::delete_app(&config.access, &created.app_id, base.as_deref());
                            return Err(e);
                        }
                    };
                    let _ = tx.send(SetupStep::Stage("Installing…".into()));
                    let installed = su::exchange(&created.client_id, &created.client_secret, &code, base.as_deref())?;
                    let secrets = match &dev {
                        Some(path) => {
                            yh_channels::secrets::to_file(path, &id, &created.app_token, &installed.bot_token, installed.user_token.as_ref())?;
                            SecretRef::File { path: path.clone(), key: id.clone() }
                        }
                        None => SecretRef::Keychain { service: su::store(&id, &created.app_token, &installed)? },
                    };
                    let mut bot = Bot::new(&id, &name, &project_id, now());
                    bot.charter = charter.clone();
                    bot.channels.push(bots::ChannelLink {
                        service: "slack".into(),
                        team_id: installed.team_id.clone(),
                        team_name: installed.team_name.clone(),
                        app_id: Some(created.app_id.clone()),
                        bot_user: Some(installed.bot_user_id.clone()),
                        owner_user: Some(installed.owner_user_id.clone()),
                        secrets,
                        enabled: true,
                    });
                    Ok((bot, installed.team_name))
                };
                let _ = tx.send(SetupStep::Done(run()));
            })
            .ok();
        cx.spawn(async move |this, cx| {
            while let Ok(step) = rx.recv_async().await {
                let done = matches!(step, SetupStep::Done(_));
                let _ = this.update(cx, |ws, cx| ws.setup_step(step, cx));
                if done {
                    break;
                }
            }
        })
        .detach();
    }

    fn setup_step(&mut self, step: SetupStep, cx: &mut Context<Self>) {
        match step {
            SetupStep::Stage(s) => {
                blog!("setup: {s}");
                if let Some(setup) = &mut self.bots.setup {
                    setup.stage = s;
                }
            }
            SetupStep::Url(url) => {
                if let Some(setup) = &mut self.bots.setup {
                    setup.authorize_url = Some(url.clone());
                }
                open_in_browser(&url);
            }
            SetupStep::Done(Ok((bot, team))) => {
                let id = bot.id.clone();
                let mut list = self.bots();
                list.push(bot.clone());
                self.save_bots(&list, cx);
                self.note_bot(&id, format!("Made, with its own Slack app in {team}"), false);
                self.bots.setup = None;
                self.connect_bots(cx);
                self.open_bots(Some(id), cx);
            }
            SetupStep::Done(Err(e)) => {
                blog!("setup failed: {e}");
                if let Some(setup) = &mut self.bots.setup {
                    setup.busy = false;
                    setup.stage = String::new();
                    setup.authorize_url = None;
                    setup.error = Some(e);
                }
            }
        }
        cx.notify();
    }

    pub fn cancel_setup(&mut self, cx: &mut Context<Self>) {
        if let Some(s) = self.bots.setup.take() {
            s.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        cx.notify();
    }

    /// Opens the install page again (a closed tab).
    pub fn reopen_setup_page(&self) {
        if let Some(url) = self.bots.setup.as_ref().and_then(|s| s.authorize_url.clone()) {
            open_in_browser(&url);
        }
    }

    /// The newest message a bot has seen in a conversation, kept across launches.
    fn mark_seen(&mut self, bot: &str, conversation: &str, ts: &str) {
        let key = format!("{bot}|{conversation}");
        let mut seen = self.library.setting(SEEN).filter(Value::is_object).unwrap_or_else(|| Value::Object(Default::default()));
        let newer = seen.get(&key).and_then(Value::as_str).is_none_or(|old| ts_after(ts, old));
        if newer {
            seen[&key] = Value::from(ts);
            self.library.set_setting(SEEN, &seen);
        }
    }

    /// What its owner wrote in their DM while it was away (the app closed, offline, starting
    /// up): read back and taken in as if it had just come. Only after a first visit: a new bot
    /// doesn't answer old history.
    pub fn catch_up(&mut self, bot_id: &str, cx: &mut Context<Self>) {
        let Some(live) = self.bots.live.get(bot_id) else { return };
        let Some(dm) = live.owner_dm.clone() else { return };
        let Some(since) = self.library.setting(SEEN).and_then(|v| v.get(format!("{bot_id}|{dm}")).and_then(Value::as_str).map(str::to_string)) else { return };
        let conn = live.conn.clone();
        let owner = live.owner.clone();
        let id = bot_id.to_string();
        off_main(
            cx,
            move || {
                let list = conn.history(&dm, None, 30).unwrap_or_default();
                list.into_iter()
                    .filter(|m| ts_after(&m.ts, &since) && Some(&m.user) == owner.as_ref())
                    .map(|m| {
                        let name = conn.person(&m.user).map(|p| p.name);
                        (m, name)
                    })
                    .collect::<Vec<_>>()
            },
            move |ws, missed, cx| {
                let mut missed = missed;
                missed.sort_by(|a, b| a.0.ts.cmp(&b.0.ts));
                let n = missed.iter().filter(|(m, _)| !ws.bots.handled.contains(&format!("{id}|{}", m.ts))).count();
                if n > 0 {
                    ws.note_bot(&id, format!("Caught up on {n} message{} from while it was away", if n == 1 { "" } else { "s" }), false);
                }
                for (m, name) in missed {
                    // It may carry a ⏰ from before: off when it's picked up.
                    ws.bots.alarmed.insert(m.ts.clone());
                    ws.on_bot_event(&id, ChannelEvent::Message(m), name, cx);
                }
            },
        );
    }

    /// Inboxes due, working days starting, usage limits reset.
    pub fn bots_tick(&mut self, cx: &mut Context<Self>) {
        if !self.bots.started {
            return;
        }
        let t = now();
        let paused_all = self.bots_paused();
        let ids: Vec<String> = self.bots.inboxes.keys().cloned().collect();
        for id in ids {
            let Some(bot) = self.bot(&id) else { continue };
            if paused_all || bot.paused || !bot.working(t) {
                continue;
            }
            let batches = self.bots.inboxes.get_mut(&id).map(|i| i.due(t)).unwrap_or_default();
            for b in batches {
                self.deliver(&bot, b, cx);
            }
        }
        let due: Vec<String> = self.bots.resume.iter().filter(|(_, at)| **at <= t).map(|(k, _)| k.clone()).collect();
        for thread in due {
            self.bots.resume.remove(&thread);
            if let Some(th) = self.thread(&thread) {
                if let Some((bot, _)) = self.bot_of_thread(&thread, cx) {
                    self.note_bot(&bot.id, "Limit reset: carrying on", false);
                }
                self.bot_turn_for_chat(&thread);
                self.send_message(&th, "Your usage limit has reset. Carry on where you left off; check your sub-threads with list_threads and resume any that were cut off.", vec![], vec![], Timing::Queue, cx);
            }
        }
    }

    /// The coordinator thread for a place today, made if `make`.
    fn coordinator_for(&mut self, key: &str, bot: &Bot, make: bool, cx: &mut Context<Self>) -> Option<Entity<ThreadState>> {
        let day = bot.day(now());
        let mine: Vec<(Entity<ThreadState>, Option<String>)> = self
            .threads
            .iter()
            .filter(|t| {
                let m = &t.read(cx).meta;
                m.bot_id.as_deref() == Some(bot.id.as_str()) && m.bot_place.as_deref() == Some(key)
            })
            .map(|t| (t.clone(), t.read(cx).meta.bot_day.clone()))
            .collect();
        if let Some((t, _)) = mine.iter().find(|(_, d)| d.as_deref() == Some(day.as_str())) {
            return Some(t.clone());
        }
        if !make {
            return mine.iter().max_by(|a, b| a.0.read(cx).meta.created_at.total_cmp(&b.0.read(cx).meta.created_at)).map(|(t, _)| t.clone());
        }
        // A new day: yesterday's coordinator settles, its last words carried over.
        let latest = mine.iter().max_by(|a, b| a.0.read(cx).meta.created_at.total_cmp(&b.0.read(cx).meta.created_at)).map(|(t, _)| t.clone());
        let carry = latest.as_ref().map(|t| Self::last_reply(t.read(cx))).filter(|c| !c.is_empty());
        for (t, _) in &mine {
            let r = t.read(cx);
            if !r.run.running && !r.waiting_for_you() && r.meta.settled_at.is_none() {
                let id = r.id().to_string();
                self.set_settled(&id, true, cx);
            }
        }
        let id = self.start_thread(&bot.project_id, None, bot.model.clone(), bot.effort.clone(), None, bot.agent.as_deref(), None, cx).ok()?;
        let label = self.bots.places.get(key).map(|p| p.0.clone()).unwrap_or_else(|| "chat".into());
        self.rename(&id, &format!("{} · {label}", bot.name), cx);
        let (bot_id, key_s, day_s) = (bot.id.clone(), key.to_string(), day.clone());
        self.update_meta(&id, cx, |m, r| {
            m.permission_mode = Some("default".into());
            m.bot_id = Some(bot_id.clone());
            m.bot_place = Some(key_s.clone());
            m.bot_day = Some(day_s.clone());
            r.insert("permissionMode".into(), "default".into());
            r.insert(bots::THREAD_BOT.into(), bot_id.clone().into());
            r.insert(bots::THREAD_PLACE.into(), key_s.clone().into());
            r.insert(bots::THREAD_DAY.into(), day_s.clone().into());
            if let Some(c) = carry.clone() {
                r.insert("botCarry".into(), c.into());
            }
        });
        self.note_bot(&bot.id, format!("New session: {label} ({day})"), false);
        self.thread(&id)
    }

    /// A batch goes to its coordinator: 👀 on each message, the envelope sent.
    fn deliver(&mut self, bot: &Bot, batch: Batch, cx: &mut Context<Self>) {
        let Some(live) = self.bots.live.get(&bot.id) else { return };
        let conn = live.conn.clone();
        let Some((label, conversation, reply_in)) = self.bots.places.get(&batch.place).cloned() else { return };
        let Some(thread) = self.coordinator_for(&batch.place, bot, true, cx) else {
            self.note_bot(&bot.id, "Couldn't start its session thread", true);
            return;
        };
        let id = thread.read(cx).id().to_string();
        let picked: Vec<String> = batch.messages.iter().map(|m| m.id.clone()).collect();
        // Where it watches every message, no 👀 and ✅ on each: it speaks when it has something.
        let quiet = self.quiet_in(bot, &conversation);
        // Seen once handed over: what waits (after hours, paused) is caught up after a restart.
        if let Some(last) = picked.iter().max_by(|a, b| if ts_after(a, b) { std::cmp::Ordering::Greater } else { std::cmp::Ordering::Less }) {
            self.mark_seen(&bot.id, &conversation, last);
        }
        {
            let (conn, conversation, picked) = (conn.clone(), conversation.clone(), picked.clone());
            let alarmed: Vec<String> = picked.iter().filter(|ts| self.bots.alarmed.remove(*ts)).cloned().collect();
            let status_thread = reply_in.clone();
            off_main_quiet(move || {
                for ts in picked.iter().filter(|_| !quiet) {
                    let _ = conn.react(&conversation, ts, "eyes", true, Voice::Bot);
                }
                for ts in &alarmed {
                    let _ = conn.react(&conversation, ts, "alarm_clock", false, Voice::Bot);
                }
                if let Some(t) = status_thread {
                    let _ = conn.set_status(&conversation, &t, WorkStatus::Working);
                }
            });
        }
        let target = self.bots.targets.entry(id.clone()).or_insert_with(|| Target { bot: bot.id.clone(), conversation: conversation.clone(), thread: reply_in.clone(), picked: vec![], from_chat: false });
        target.thread = reply_in.clone();
        target.conversation = conversation.clone();
        target.picked.extend(picked);
        target.from_chat = true;
        {
            let here = self.bots.heres.entry(id.clone()).or_default().clone();
            let mut here = here.lock().unwrap();
            here.conversation = conversation.clone();
            here.thread = reply_in;
        }
        let text = bots::envelope(&label, &batch);
        self.note_bot(&bot.id, format!("{} message{} to its {label} session", batch.messages.len(), if batch.messages.len() == 1 { "" } else { "s" }), false);
        self.send_message(&thread, &text, vec![], vec![], Timing::Steer, cx);
    }

    /// A coordinator's turn is over: its reply posted (or a ✅), a limit handled, context kept small.
    pub fn bot_turn_ended(&mut self, thread: &Entity<ThreadState>, end: &yh_engine::TurnEnd, cx: &mut Context<Self>) {
        let id = thread.read(cx).id().to_string();
        if end.waiting_on_jobs || end.followed_by.is_some() {
            return;
        }
        let Some(target) = self.bots.targets.get(&id).cloned() else { return };
        let Some(bot) = self.bot(&target.bot) else { return };
        if !target.from_chat {
            // A whisper's answer stays in the app.
            self.note_bot(&bot.id, "Answered you in the app", false);
            return;
        }
        if self.taken_over(&id) {
            // Yours now: nothing goes out by itself (the 👀 comes off).
            let picked = self.bots.targets.get_mut(&id).map(|t| {
                t.from_chat = false;
                std::mem::take(&mut t.picked)
            });
            if let (Some(picked), Some(live)) = (picked, self.bots.live.get(&bot.id)) {
                let (conn, conversation) = (live.conn.clone(), target.conversation.clone());
                off_main_quiet(move || {
                    for ts in &picked {
                        let _ = conn.react(&conversation, ts, "eyes", false, Voice::Bot);
                    }
                });
            }
            self.note_bot(&bot.id, "You have its session: its answer stays in the app", false);
            return;
        }
        let Some(live) = self.bots.live.get(&bot.id) else { return };
        let conn = live.conn.clone();
        let limited = matches!(end.cut_off, Some(yh_core::thread_run::CutOff::Limit));
        let reply = if end.stopped_by_you {
            None
        } else if limited {
            let at = self.limit_reset_at(&id, cx);
            self.bots.resume.insert(id.clone(), at + 30.0);
            self.note_bot(&bot.id, format!("Hit a usage limit; back at {}", bots::clock_of(at)), true);
            Some(format!("Hit my usage limit. Back at {}.", bots::clock_of(at)))
        } else {
            let full = self.library.db.as_ref().and_then(|db| crate::state::thread_tools::last_reply_in(db, &id)).map(|r| r.text).unwrap_or_default();
            bots::reply_text(&full)
        };
        // Already said with `post` this turn: not again. Said otherwise: the reply takes the
        // place of the last post, so the turn leaves one message.
        let said = self.bots.heres.get(&id).map(|h| std::mem::take(&mut h.lock().unwrap().said)).unwrap_or_default();
        let (reply, replaces) = match reply {
            Some(r) if said.iter().any(|(_, s, _)| bots::same_message(s, &r)) => (None, None),
            Some(r) if !limited => {
                let last = said.last().map(|(ts, _, v)| (ts.clone(), *v));
                (Some(r), last)
            }
            r => (r, None),
        };
        let voice = if bot.post_as_bot || !conn.can_speak_as_owner() { Voice::Bot } else { Voice::Owner };
        let picked = {
            let t = self.bots.targets.get_mut(&id).unwrap();
            t.from_chat = false;
            std::mem::take(&mut t.picked)
        };
        let (conversation, chain) = (target.conversation.clone(), target.thread.clone());
        let quiet = self.quiet_in(&bot, &conversation);
        let bot_id = bot.id.clone();
        off_main(
            cx,
            move || {
                let posted = reply.as_ref().map(|r| match &replaces {
                    Some((ts, v)) => conn.update(&conversation, ts, r, *v).map(|()| ts.clone()).or_else(|_| conn.post(&conversation, chain.as_deref(), r, voice)),
                    None => conn.post(&conversation, chain.as_deref(), r, voice),
                });
                for ts in picked.iter().filter(|_| !quiet) {
                    let _ = conn.react(&conversation, ts, "eyes", false, Voice::Bot);
                    if posted.is_none() {
                        let _ = conn.react(&conversation, ts, if limited { "hourglass" } else { "white_check_mark" }, true, Voice::Bot);
                    }
                }
                if let Some(t) = &chain {
                    let _ = conn.set_status(&conversation, t, if limited { WorkStatus::Waiting } else { WorkStatus::Idle });
                }
                (posted, conversation, chain)
            },
            move |ws, (posted, conversation, chain), cx| {
                match posted {
                    Some(Ok(ts)) => {
                        if voice == Voice::Owner {
                            ws.bots.posted.lock().unwrap().insert(ts.clone());
                        }
                        ws.bots.engaged.insert(format!("{conversation}:{}", chain.clone().unwrap_or(ts)));
                        ws.note_bot(&bot_id, "Replied", false);
                    }
                    Some(Err(e)) => ws.note_bot(&bot_id, format!("Couldn't post: {e}"), true),
                    None => ws.note_bot(&bot_id, if quiet { "Nothing to say" } else { "Nothing to say: acknowledged with ✅" }, false),
                }
                cx.notify();
            },
        );
        // Long context: compacted between turns, before it gets slow and costly.
        let (used, window) = (thread.read(cx).meta.context_tokens, thread.read(cx).meta.context_window);
        if let (Some(used), Some(window)) = (used, window)
            && window > 0
            && used as f64 / window as f64 > COMPACT_AT
            && !limited
            // `/compact` is Claude Code's; Antigravity keeps its own context.
            && self.agent_of(thread.read(cx)) == yh_core::agents::Agent::Claude
        {
            self.note_bot(&bot.id, format!("Compacting its session ({}% of context)", used * 100 / window), false);
            self.send_message(thread, "/compact", vec![], vec![], Timing::Queue, cx);
        }
    }

    pub fn taken_over(&self, thread: &str) -> bool {
        self.library.setting(TAKEN).and_then(|v| v.as_array().map(|a| a.iter().any(|x| x.as_str() == Some(thread)))).unwrap_or(false)
    }

    /// Take Over: a session's answers stay in the app until you hand it back. Handing back
    /// tells it so, so it knows the chat may have moved on.
    pub fn set_taken_over(&mut self, thread: &str, on: bool, cx: &mut Context<Self>) {
        let mut list: Vec<String> = self.library.setting(TAKEN).and_then(|v| v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())).unwrap_or_default();
        list.retain(|t| t != thread);
        if on {
            list.push(thread.to_string());
        }
        self.library.set_setting(TAKEN, &Value::from(list));
        if let Some((bot, _)) = self.bot_of_thread(thread, cx) {
            self.note_bot(&bot.id, if on { "You took over a session" } else { "You handed a session back" }, false);
        }
        if !on && let Some(th) = self.thread(thread) {
            self.send_message(&th, "(The owner handed this session back to you. While they had it, nothing you wrote was posted; the chat may have moved on: read it with `mcp__bot__read_conversation` if you need to, and carry on.)", vec![], vec![], Timing::Queue, cx);
        }
        cx.notify();
    }

    /// "Ask Scout to Carry On": a thread of yours goes under the bot's session with you (your
    /// DM today), which finishes the work within its rules and reports there.
    pub fn hand_to_bot(&mut self, thread: &str, bot_id: &str, cx: &mut Context<Self>) {
        let Some(bot) = self.bot(bot_id) else { return };
        let Some(live) = self.bots.live.get(bot_id) else { return };
        let Some(dm) = live.owner_dm.clone() else {
            self.note_bot(bot_id, "Can't take a thread: no DM with you yet", true);
            return;
        };
        let owner = live.owner.as_ref().and_then(|o| self.bots.names.get(o)).cloned().unwrap_or_else(|| "you".into());
        let key = place_key(bot_id, live.conn.service(), &dm);
        self.bots.places.entry(key.clone()).or_insert_with(|| (format!("DM with {owner}"), dm.clone(), None));
        let Some(session) = self.coordinator_for(&key, &bot, true, cx) else { return };
        let session_id = session.read(cx).id().to_string();
        let Some(t) = self.thread(thread) else { return };
        let title = t.read(cx).title.clone();
        let (sid, tid) = (session_id.clone(), thread.to_string());
        self.update_meta(&tid, cx, |m, r| {
            m.parent_id = Some(sid.clone());
            r.insert("parentThreadID".into(), sid.clone().into());
            m.permission_mode = Some("default".into());
            r.insert("permissionMode".into(), "default".into());
        });
        let target = self.bots.targets.entry(session_id.clone()).or_insert_with(|| Target { bot: bot_id.to_string(), conversation: dm.clone(), thread: None, picked: vec![], from_chat: false });
        target.from_chat = true;
        *self.bots.heres.entry(session_id).or_default().lock().unwrap() = Here { conversation: dm, thread: None, said: vec![] };
        self.note_bot(bot_id, format!("You handed it “{title}”"), false);
        let text = format!(
            "(From {owner}, in YourHarness.) I'm handing you the thread “{title}” (id {thread}): it's one of your sub-threads now. Read where it stands with `mcp__threads__read_thread`, carry the work to done (steer it with `send_to_thread`, answer what it asks within your rules), and tell me in our chat when it's finished or if you need me. Briefly."
        );
        self.send_message(&session, &text, vec![], vec![], Timing::Queue, cx);
        cx.notify();
    }

    /// The next turn of a bot's session answers in its chat (a sub-thread's report, a resume),
    /// not only in the app as a whisper's does.
    pub fn bot_turn_for_chat(&mut self, thread: &str) {
        if let Some(t) = self.bots.targets.get_mut(thread) {
            t.from_chat = true;
        }
    }

    /// When the limit that cut a thread off resets (an hour on if unknown).
    fn limit_reset_at(&self, thread: &str, _cx: &mut Context<Self>) -> f64 {
        let t = now();
        self.account_of(thread)
            .limits
            .as_ref()
            .map(yh_core::limits::windows)
            .and_then(|w| w.into_iter().filter(|w| w.utilization >= 0.99).filter_map(|w| w.resets_at).filter(|at| *at > t).reduce(f64::min))
            .unwrap_or(t + 3600.0)
    }

    /// Waiting requests of a bot's threads, put to its rules once each.
    pub fn bots_answer(&mut self, thread: &Entity<ThreadState>, cx: &mut Context<Self>) {
        let id = thread.read(cx).id().to_string();
        let Some((bot, coordinator)) = self.bot_of_thread(&id, cx) else { return };
        let waiting = thread.read(cx).run.permissions.clone();
        if waiting.is_empty() {
            return;
        }
        let autonomy = self.autonomy_of(&bot);
        let workspace = self.project(&bot.project_id).map(|p| std::path::PathBuf::from(&p.path)).unwrap_or_default();
        let title = thread.read(cx).title.clone();
        for p in waiting {
            let key = format!("{id}:{}", p.id);
            if !self.bots.decided.insert(key) {
                continue;
            }
            let input: Value = serde_json::from_str(&p.input).unwrap_or(Value::Null);
            let verdict = bots::decide(autonomy, &bots::Request { tool: &p.tool, input: &input, workspace: &workspace, gate_memory: bot.approve_memory_writes });
            match verdict {
                Verdict::Allow => {
                    // Its own chat tools aren't worth a line each.
                    if !p.tool.starts_with("mcp__bot__") {
                        self.note_bot(&bot.id, format!("Allowed {} in “{title}” (rules)", p.tool), false);
                    }
                    self.respond_to(thread, &p.id, Decision::allow(), cx);
                }
                Verdict::Deny(why) => {
                    self.note_bot(&bot.id, format!("Refused {} in “{title}”: {why}", p.tool), true);
                    self.respond_to(thread, &p.id, Decision::Deny { message: format!("Refused by the bot's rules: {why} Find another way or ask the owner.") }, cx);
                }
                Verdict::Ask(what) => self.ask_owner(&bot, &id, &coordinator, &p.id, &title, &what, cx),
            }
        }
    }

    fn ask_owner(&mut self, bot: &Bot, thread: &str, _coordinator: &str, request: &str, title: &str, what: &str, cx: &mut Context<Self>) {
        self.note_bot(&bot.id, format!("Asked the owner: {what} (“{title}”)"), true);
        let Some(live) = self.bots.live.get(&bot.id) else { return };
        let Some(dm) = live.owner_dm.clone() else { return };
        let conn = live.conn.clone();
        let text = format!("*{}* wants to: {}\n_{}_ · react ✅ or ❌, or use the buttons", title, what, bot.name);
        let choices = vec![
            Choice { id: "allow".into(), label: "Allow".into(), value: request.into(), style: ChoiceStyle::Primary },
            Choice { id: "deny".into(), label: "Deny".into(), value: request.into(), style: ChoiceStyle::Danger },
        ];
        let (bot_id, thread, request) = (bot.id.clone(), thread.to_string(), request.to_string());
        off_main(
            cx,
            move || conn.ask(&dm, None, &text, &choices).map(|ts| (dm, ts)),
            move |ws, r, _cx| match r {
                Ok((dm, ts)) => {
                    ws.bots.asked.insert(ts.clone(), Asked { bot: bot_id, thread, request, conversation: dm, message: ts });
                }
                Err(e) => ws.note_bot(&bot_id, format!("Couldn't ask in Slack: {e}"), true),
            },
        );
    }

    fn answer_asked(&mut self, asked: &Asked, allow: bool, how: &str, cx: &mut Context<Self>) {
        self.bots.asked.remove(&asked.message);
        let Some(thread) = self.thread(&asked.thread) else { return };
        let still = thread.read(cx).run.permissions.iter().any(|p| p.id == asked.request);
        let verb = if allow { "Allowed" } else { "Denied" };
        if still {
            let decision = if allow { Decision::allow() } else { Decision::Deny { message: "The owner said no.".into() } };
            self.respond_to(&thread, &asked.request, decision, cx);
            self.note_bot(&asked.bot, format!("{verb} by the owner {how}"), false);
        }
        if let Some(live) = self.bots.live.get(&asked.bot) {
            let conn = live.conn.clone();
            let (c, m) = (asked.conversation.clone(), asked.message.clone());
            let text = if still { format!("{verb} {how}.") } else { "Already answered.".to_string() };
            off_main_quiet(move || {
                let _ = conn.update(&c, &m, &text, Voice::Bot);
            });
        }
    }

    /// A coordinator's prompt and chat tools, for `launch_options`; `None` for other threads.
    /// Whether it watches every message of this conversation (then it reacts to none).
    fn quiet_in(&self, bot: &Bot, conversation: &str) -> bool {
        let service = self.bots.live.get(&bot.id).map(|l| l.conn.service()).unwrap_or("slack");
        bot.watching(service, conversation).is_some_and(|w| w.every)
    }

    pub fn bot_launch(&mut self, thread_id: &str, bot_id: &str, place: Option<&str>) -> Option<(Bot, String, Arc<dyn yh_core::mcp::ToolServer>)> {
        let bot = self.bot(bot_id)?;
        let key = place.unwrap_or_default().to_string();
        let carry = self.library.thread_record(thread_id).and_then(|r| r.get("botCarry").and_then(Value::as_str).map(str::to_string));
        let label = self.bots.places.get(&key).map(|p| p.0.clone()).unwrap_or_else(|| "chat".into());
        let live = self.bots.live.get(&bot.id);
        let owner = live.and_then(|l| l.owner.as_ref()).and_then(|o| self.bots.names.get(o)).cloned().unwrap_or_else(|| "the owner".into());
        let workspace = self.project(&bot.project_id).map(|p| p.name.clone()).unwrap_or_default();
        let service = live.map(|l| l.conn.service()).unwrap_or("chat");
        let conn = live.map(|l| l.conn.clone());
        let watch = key.rsplit('|').next().and_then(|conversation| bot.watching(service, conversation)).cloned();
        let mut prompt = bots::session_prompt(&bot, self.autonomy_of(&bot), &workspace, &label, service, &owner, carry.as_deref(), watch.as_ref());
        prompt.push_str("\n\n");
        prompt.push_str(crate::state::bot_tools::INSTRUCTIONS);
        let here = self.bots.heres.entry(thread_id.to_string()).or_default().clone();
        if here.lock().unwrap().conversation.is_empty()
            && let Some((_, conversation, chain)) = self.bots.places.get(&key)
        {
            *here.lock().unwrap() = Here { conversation: conversation.clone(), thread: chain.clone(), said: vec![] };
        }
        let voice = if bot.post_as_bot || !conn.as_ref().is_some_and(|c| c.can_speak_as_owner()) { Voice::Bot } else { Voice::Owner };
        let tools: Arc<dyn yh_core::mcp::ToolServer> = Arc::new(BotTools { conn, here, voice, posted: self.bots.posted.clone() });
        Some((bot, prompt, tools))
    }
}

/// Your browser, where you're signed in to Slack; `YH_BOT_SETUP_BROWSER=log` prints the page
/// instead (tests never open a browser).
fn open_in_browser(url: &str) {
    if std::env::var("YH_BOT_SETUP_BROWSER").is_ok_and(|v| v == "log") {
        eprintln!("BOT setup page: {url}");
        return;
    }
    let _ = std::process::Command::new("/usr/bin/open").arg(url).spawn();
}

fn ev_channel(ev: &ChannelEvent) -> String {
    match ev {
        ChannelEvent::Message(m) => m.channel.clone(),
        _ => String::new(),
    }
}

/// Slack's message ids are times (`1797784329.825109`): later is larger.
fn ts_after(a: &str, b: &str) -> bool {
    match (a.parse::<f64>(), b.parse::<f64>()) {
        (Ok(x), Ok(y)) => x > y,
        _ => a > b,
    }
}

/// `<@UBOT> do x` → `do x`.
fn strip_mention(text: &str, bot: Option<&str>) -> String {
    match bot {
        Some(b) => text.replace(&format!("<@{b}>"), "").trim().to_string(),
        None => text.trim().to_string(),
    }
}

impl Workspace {
    /// A thread a bot's session starts (`start_thread`): nested under it, its requests answered
    /// by the bot's rules (so it runs asking, whatever mode was asked for), on the bot's worker
    /// model unless one was named.
    pub fn start_bot_worker(&mut self, caller: &str, project: &str, text: Option<&str>, model: Option<String>, effort: Option<String>, agent: Option<&str>, cx: &mut Context<Self>) -> Result<String, String> {
        let Some((bot, _)) = self.bot_of_thread(caller, cx) else { return Err("Not a bot's thread.".into()) };
        if project != bot.project_id {
            return Err(format!("{} works only in its own workspace.", bot.name));
        }
        if !bot.working(now()) || bot.paused || self.bots_paused() {
            return Err("Outside working hours (or paused): nothing new starts now. Note it as a task with `track` for when hours begin.".into());
        }
        let running = self.threads.iter().filter(|t| t.read(cx).run.running && t.read(cx).meta.parent_id.is_some() && t.read(cx).meta.bot_id.is_none()).filter(|t| self.bot_of_thread(t.read(cx).id(), cx).is_some_and(|(b, _)| b.id == bot.id)).count();
        if running >= bot.max_workers {
            return Err(format!("{running} sub-threads are already working (at most {}). Wait for one to finish, or send more to one of them.", bot.max_workers));
        }
        let model = model.or(bot.worker_model.clone()).or(bot.model.clone());
        let agent = agent.map(str::to_string).or(bot.agent.clone());
        let id = self.start_thread(project, None, model, effort.or(bot.effort.clone()), None, agent.as_deref(), Some(caller), cx)?;
        self.update_meta(&id, cx, |m, r| {
            m.permission_mode = Some("default".into());
            r.insert("permissionMode".into(), "default".into());
        });
        self.note_bot(&bot.id, "Started a sub-thread", false);
        if let (Some(text), Some(thread)) = (text, self.thread(&id)) {
            self.send(&thread, text, false, cx);
        }
        Ok(id)
    }
}
