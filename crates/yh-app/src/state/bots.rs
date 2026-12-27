//! Bots at run time (docs/bots/README.md; the pure parts are `yh_core::bots`).
//!
//! Each enabled bot holds a live `Connection` per chat service (Slack first; the runtime only
//! speaks `yh_channels::Connection`). What arrives is batched per conversation (`Inbox`), and a
//! batch goes to that conversation's coordinator thread for the day: a thread in the bot's
//! workspace, with the bot's prompt, rules and tools. When its turn ends, its reply is posted
//! back if it was asked directly (or nothing, with a ✅); what it only overheard it answers with
//! its `post` tool or not at all, and what wasn't posted is in its activity. Permission requests of the coordinator and every thread under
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
use yh_channels::secrets::SecretsError;
use yh_channels::slack::setup::TokenKind;
use yh_channels::{ChannelEvent, Choice, ChoiceStyle, Connection, Voice, WorkStatus};
use yh_core::bots::{self, Autonomy, Batch, Bot, Incoming, Inbox, SecretRef, Verdict};
use yh_core::claude::{Decision, Timing};
use yh_engine::Command;

use crate::state::bot_tools::{BotTools, Here, Said};
use crate::state::thread::ThreadState;
use crate::state::workspace::Workspace;

/// How often the runtime looks at its inboxes, hours and resumes.
const TICK: Duration = Duration::from_millis(700);
/// A coordinator past this share of its context window is compacted between turns.
const COMPACT_AT: f64 = 0.6;
/// At most this many overheard batches kept a conversation while its session answers someone.
const MAX_HELD: usize = 20;
/// Said to who asked when a turn fails; why is in the bot's activity.
const FAILED: &str = "Something went wrong and I couldn't finish this. Please try again.";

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
    /// What auto mode refused, while you can still allow it here (not kept across launches).
    pub refused: Option<Refused>,
}

/// An action auto mode refused in a bot's thread.
#[derive(Clone, Debug, PartialEq)]
pub struct Refused {
    pub thread: String,
    pub tool: String,
    pub input: String,
}

/// A live link of one bot to one service.
pub struct Live {
    pub conn: Arc<dyn Connection>,
    pub owner: Option<String>,
    pub owner_dm: Option<String>,
}

/// Where a coordinator's reply goes.
#[derive(Clone, Debug, Default)]
pub struct Target {
    pub bot: String,
    pub conversation: String,
    /// The reply chain to answer in; `None`: the top of the conversation.
    pub thread: Option<String>,
    /// The messages this turn picked up (reacted 👀), to mark when it's over: the session
    /// message each went in, and its place in the chat.
    pub picked: Vec<(String, String)>,
    /// Chat messages went in since the last reply: the turn's reply goes to the chat. A turn
    /// you started in the app (a whisper) is answered there only.
    pub from_chat: bool,
    /// The session messages chat went in as since the last reply. One that arrives as a turn
    /// ends goes into the next turn, which answers it in turn.
    pub sent: Vec<String>,
    /// Those of them with something said to the bot, not only overheard: the turn's final text
    /// is their answer.
    pub asked: Vec<String>,
    /// Someone asked it directly here before: a report (a sub-thread's, after a limit) goes to them.
    pub ever_asked: bool,
    /// The next turn is such a report.
    pub report: bool,
}

impl Target {
    /// Whether the final text of a turn ending now is posted: it answers someone, or reports to
    /// someone who asked. `waiting`: messages that came too late for it.
    fn speaks(&self, waiting: &[String]) -> bool {
        self.asked.iter().any(|m| !waiting.contains(m)) || self.report && self.ever_asked
    }

    /// `stay_quiet`: nothing is posted for what it has read. What it hasn't (`unread`) still
    /// gets its answer.
    fn hush(&mut self, unread: &[String]) {
        self.asked.retain(|m| unread.contains(m));
        self.report = false;
    }

    /// What a turn that ended answered: the chat messages it picked up, all but those that
    /// went in too late for it (`waiting`), which stay for the turn that takes them.
    fn answered(&mut self, waiting: &[String]) -> Vec<String> {
        let (later, now): (Vec<_>, Vec<_>) = std::mem::take(&mut self.picked).into_iter().partition(|(m, _)| waiting.contains(m));
        self.picked = later;
        self.sent.retain(|m| waiting.contains(m));
        self.asked.retain(|m| waiting.contains(m));
        self.report = false;
        self.from_chat = !self.sent.is_empty();
        now.into_iter().map(|(_, ts)| ts).collect()
    }
}

/// What the owner answers a question with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Deny,
    Once,
    /// This command goes from now on (`Bot::always`).
    Always,
}

/// A question put to the owner in chat about a waiting request.
#[derive(Clone, Debug)]
struct Asked {
    bot: String,
    thread: String,
    request: String,
    conversation: String,
    message: String,
    /// A reply waiting to go out as the owner: where (and in which chain), and what.
    draft: Option<(String, Option<String>, String)>,
    /// An action auto mode refused, for the owner to allow after all.
    refused: Option<Refused>,
}

#[derive(Default)]
pub struct BotsRuntime {
    pub live: HashMap<String, Live>,
    /// Connecting now, or why it couldn't.
    pub status: HashMap<String, String>,
    /// What keeps a bot from its chat, while something does.
    trouble: HashMap<String, Trouble>,
    /// Bots Slack couldn't be reached for: when to try again.
    retry: HashMap<String, f64>,
    /// Restore Slack Access, while it checks and after it failed.
    restore: HashMap<String, Restore>,
    inboxes: HashMap<String, Inbox>,
    /// Place key → where its messages came from (for replies), the newest thread asked in.
    places: HashMap<String, (String, String, Option<String>)>,
    /// Coordinator thread → where its turn's reply goes.
    targets: HashMap<String, Target>,
    /// Messages this app posted as the owner: their echo isn't a message to act on.
    posted: Arc<Mutex<HashSet<String>>>,
    /// Coordinator thread → where its tools speak (moved on as messages come).
    heres: HashMap<String, Arc<Mutex<Here>>>,
    /// Overheard batches (bot id with each) that came while their session answers someone: they
    /// go in once it has, so its final text is that answer and nothing else.
    held: Vec<(String, Batch)>,
    /// Requests already put to the rules (thread:request), so each is decided once.
    decided: HashSet<String>,
    /// What auto mode refused in each thread's turn, for a question once the turn is over.
    refused: HashMap<String, Vec<Refused>>,
    /// What you allowed of it, by thread, until it's done or the turn is over: the thread is out
    /// of auto mode meanwhile, so the action comes as a request, and that's answered here.
    allowed: HashMap<String, Refused>,
    /// Questions put to the owner, by the chat message that asks.
    asked: HashMap<String, Asked>,
    /// Reply chains each bot follows: replies there need no tag. Kept across launches; shared
    /// with the threads that look messages up.
    follows: Arc<Mutex<bots::Follows>>,
    /// Tags of a bot in channels it isn't in, by bot, until someone adds it there. Kept across
    /// launches; read from `botsTagged` when first needed.
    tagged: Option<HashMap<String, Vec<yh_channels::Message>>>,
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
    /// A count of bots opened by name (a click, one just made): the page leaves New Bot.
    pub opened: u64,
    /// Whether a Slack workspace is connected for making bots: read from the Keychain once, off
    /// the main thread (a read can wait on a macOS prompt), `None` until then.
    pub slack_ready: Option<bool>,
    /// Why the Keychain couldn't say (`slack_ready` is then false).
    pub slack_trouble: Option<String>,
    slack_checking: bool,
    /// Messages already taken in (live or caught up), so none is handled twice.
    handled: HashSet<String>,
    /// A new bot being made, while it is.
    pub setup: Option<Setup>,
    /// Conversations' names (`#eng`), by id.
    place_names: HashMap<String, String>,
    /// Messages marked ⏰ (after hours): the mark comes off when they're picked up.
    alarmed: HashSet<String>,
    /// Place keys of conversations the bot isn't in (heard through its owner): its replies
    /// there go out as the owner, after their ✅.
    outside: HashSet<String>,
    /// Reply chains its owner wrote in (`conversation:root`), for "your threads".
    owner_threads: HashSet<String>,
    /// Whether each bot posts under its own name (`post_as_bot`), as saved: its tools read it
    /// at each call, so a change counts in a session already running.
    pub as_itself: Arc<Mutex<HashMap<String, bool>>>,
    /// What each bot's subscriptions caught lately, shared with its `heard` tool.
    pub heard: Arc<Mutex<HashMap<String, VecDeque<bots::HeardItem>>>>,
    /// Whether each connected bot hears what reaches its owner.
    hears: HashMap<String, bool>,
    /// Update Slack Access, where it stands.
    access: HashMap<String, String>,
    /// Subscriptions bots add or drop with their tools, applied on the main thread.
    sub_ops: Option<flume::Sender<(String, SubOp)>>,
    /// Each bot's subscriptions as last saved, for its tools to list.
    pub subs: Arc<Mutex<HashMap<String, Vec<bots::Subscription>>>>,
    /// When `heard` was last saved.
    heard_saved: f64,
    /// The newest message each bot heard in each conversation (`bot|conversation`; `bot|*`:
    /// anywhere), for catching up after a restart; read from `botsSeen` when first needed.
    seen: Option<HashMap<String, String>>,
    /// Bots reading back what they missed right now.
    catching: HashSet<String>,
    /// `seen` changed since it was last saved, and when that was.
    seen_dirty: bool,
    seen_saved: f64,
}

/// What keeps a bot from its chat: each has its own way back.
#[derive(Clone, Debug, PartialEq)]
pub enum Trouble {
    /// Its tokens can't be had from the Keychain.
    Secrets(SecretsError),
    /// Slack refuses its tokens (revoked, the app uninstalled).
    Refused(String),
    /// Anything else (no network, Slack down): tried again by itself.
    Unreachable(String),
}

impl Trouble {
    fn of_slack(error: String) -> Trouble {
        if yh_channels::slack::web::refuses_token(&error) { Trouble::Refused(error) } else { Trouble::Unreachable(error) }
    }

    /// New tokens are the way back (not just asking again).
    pub fn needs_tokens(&self) -> bool {
        matches!(self, Trouble::Secrets(SecretsError::Missing | SecretsError::Damaged) | Trouble::Refused(_))
    }

    /// In a line, for the Chat card and the activity.
    pub fn line(&self) -> String {
        match self {
            Trouble::Secrets(e) => e.to_string(),
            Trouble::Refused(_) => "Slack no longer accepts its tokens.".into(),
            Trouble::Unreachable(e) => format!("Can't reach Slack; trying again every minute. ({e})"),
        }
    }
}

/// Restore Slack Access: checking, or what was wrong with which token (`None`: none of them).
#[derive(Clone, Debug, Default)]
pub struct Restore {
    pub busy: bool,
    pub error: Option<(Option<TokenKind>, String)>,
}

/// How long until a bot whose chat couldn't be reached tries again.
const RETRY_EVERY: f64 = 60.0;

/// What a bot's tools ask of the runtime: a change to its subscriptions, silence, a draft.
pub enum SubOp {
    Add(bots::Subscription),
    Remove(String),
    /// `stay_quiet` in that session; `done` once it counts.
    Quiet { session: String, done: flume::Sender<()> },
    /// It spoke in another conversation than its session's (`from`): replies there reach it.
    Follow { conversation: String, chain: String, from: String },
    /// It was told to leave a reply chain.
    Unfollow { conversation: String, chain: String },
    /// Something to say where only its owner can: they're asked first.
    Draft { conversation: String, chain: Option<String>, text: String },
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

/// Whether any of these subscriptions takes anyone's messages, or the sender may ask anyway.
fn acts_or(subs: &[&bots::Subscription], may: bool) -> bool {
    may || subs.iter().any(|s| s.takes_anyone())
}

/// What bots' subscriptions caught, kept across launches (`heard`).
const HEARD: &str = "botsHeard";

/// A new subscription's id.
pub(crate) fn new_sub_id() -> String {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("s{:x}", (nanos / 1000) & 0xffffffff)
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
/// What bots posted in their owners' names lately (`posted`), kept across launches.
const POSTED: &str = "botsPosted";

/// Reply chains bots follow, kept across launches (`follows`).
const FOLLOWS: &str = "botsFollows";

/// Tags waiting for the bot to be added to their channel (`tagged`).
const TAGGED: &str = "botsTagged";

/// How long a tag waits for that: added later, the bot no longer answers it.
const TAG_WAITS: f64 = 86_400.0;

/// When a Slack message was sent, from its `ts`.
fn sent_at(ts: &str) -> Option<f64> {
    ts.split('.').next()?.parse().ok()
}

/// What's looked up about a message off the main thread, before it's taken in.
#[derive(Default)]
struct Looked {
    name: Option<String>,
    place: Option<String>,
    /// The bot is in that conversation (or hears it only through its owner).
    inside: bool,
    /// It's said in a reply chain its session doesn't know: what was said there before.
    earlier: Vec<bots::Earlier>,
}

/// Who wrote it, where, whether the bot is there, and the chain it was tagged in or follows,
/// when its session doesn't know it. Blocks.
fn look(conn: &dyn Connection, bot: &str, follows: &Mutex<bots::Follows>, m: &yh_channels::Message) -> Looked {
    let name = if m.from_app.is_some() { None } else { conn.person(&m.user).map(|p| p.name) };
    let place = matches!(m.channel_kind, ChannelKind::Channel | ChannelKind::Group).then(|| conn.conversation_name(&m.channel)).flatten();
    // A tag asks again: it may have been added a moment ago.
    let inside = if m.mentions_bot { conn.bot_in_now(&m.channel) } else { conn.bot_in(&m.channel) };
    let chain = m.thread_ts.as_deref().filter(|t| inside && *t != m.ts && m.channel_kind != ChannelKind::Dm).filter(|t| {
        let f = follows.lock().unwrap();
        (m.mentions_bot || f.follows(bot, &m.channel, t)) && !f.told(bot, &m.channel, t)
    });
    let earlier = chain
        .and_then(|t| conn.history(&m.channel, Some(t), 200).ok())
        .map(|list| {
            let before = list.into_iter().filter(|e| !ts_after(&e.ts, &m.ts)).map(|e| {
                let name = e.from_app.clone().or_else(|| conn.person(&e.user).map(|p| p.name)).unwrap_or(e.user);
                bots::Earlier { id: e.ts, name, text: e.text }
            });
            bots::earlier_in(before.collect(), &m.ts)
        })
        .unwrap_or_default();
    Looked { name, place, inside, earlier }
}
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
    /// Its tokens are gone, refused or out of reach: it needs you.
    NeedsAccess(String),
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
            BotState::NeedsAccess(_) => "Needs access".into(),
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
pub(crate) fn now() -> f64 {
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
/// Not in perf runs (unless `YH_PERF_BOTS=1`: a bot on a fake Slack, `PERF_BOTS=1
/// scripts/perf-run.sh`), nor with `YH_BOTS=0`.
pub fn start(cx: &mut Context<Workspace>) {
    let perf = std::env::var("YH_PERF").is_ok() && !std::env::var("YH_PERF_BOTS").is_ok_and(|v| v == "1");
    if perf || std::env::var("YH_BOTS").is_ok_and(|v| v == "0") {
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
        // `YH_BOT_UPDATE_ACCESS=<bot id>`: its Update Slack Access pressed once it's connected.
        let mut update_access = std::env::var("YH_BOT_UPDATE_ACCESS").ok().filter(|b| !b.is_empty());
        // `YH_BOT_AUTONOMY=<bot id>:<file>`: the bot's autonomy picked as its page does, whenever
        // the file names another one (scripts/bot-permissions/run.sh changes it mid-session).
        let autonomy = std::env::var("YH_BOT_AUTONOMY").ok().and_then(|v| v.split_once(':').map(|(b, f)| (b.to_string(), f.to_string())));
        loop {
            cx.background_executor().timer(TICK).await;
            if let Some((bot, file)) = &autonomy {
                let picked = std::fs::read_to_string(file).ok().and_then(|t| serde_json::from_value::<bots::Autonomy>(Value::String(t.trim().into())).ok());
                _ = this.update(cx, |ws, cx| {
                    if picked.is_some() && ws.bot(bot).is_some_and(|b| b.autonomy != picked) {
                        eprintln!("BOT autonomy {picked:?}");
                        ws.edit_bot(bot, cx, |b| b.autonomy = picked);
                    }
                });
            }
            if let Some(bot) = update_access.clone() {
                let done = this.update(cx, |ws, cx| {
                    let ready = ws.bots.live.contains_key(&bot);
                    if ready {
                        eprintln!("BOT update access {bot}");
                        ws.update_slack_access(&bot, cx);
                    }
                    ready
                });
                if done.unwrap_or(true) {
                    update_access = None;
                }
            }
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
        // Its tools list the subscriptions as saved.
        let mut subs = self.bots.subs.lock().unwrap();
        for b in list {
            subs.insert(b.id.clone(), b.watch.clone());
        }
        drop(subs);
        let mut itself = self.bots.as_itself.lock().unwrap();
        for b in list {
            itself.insert(b.id.clone(), b.post_as_bot);
        }
        drop(itself);
        cx.notify();
    }

    /// Changes one bot and saves it.
    pub fn edit_bot(&mut self, id: &str, cx: &mut Context<Self>, change: impl FnOnce(&mut Bot)) {
        let mut list = self.bots();
        let mut rules_changed = false;
        if let Some(b) = list.iter_mut().find(|b| b.id == id) {
            let before = (b.autonomy, b.always.clone());
            change(b);
            rules_changed = (b.autonomy, &b.always) != (before.0, &before.1);
        }
        self.save_bots(&list, cx);
        if rules_changed {
            self.apply_bot_rules(cx);
        }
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

    /// The autonomy of bots that don't have their own.
    pub fn set_default_autonomy(&mut self, autonomy: Autonomy, cx: &mut Context<Self>) {
        self.library.set_setting(bots::DEFAULT_AUTONOMY, &Value::from(autonomy.id()));
        self.apply_bot_rules(cx);
        cx.notify();
    }

    /// The permission mode of a bot's threads. Another agent's own review runs only Hands-off: it
    /// has no way to be told what Balanced puts to the owner.
    pub fn bot_mode(&self, bot: &Bot, agent: yh_core::agents::Agent) -> &'static str {
        let autonomy = self.autonomy_of(bot);
        match agent {
            yh_core::agents::Agent::Claude => bots::claude_mode(autonomy),
            _ if autonomy == Autonomy::HandsOff => "auto",
            _ => "default",
        }
    }

    /// Every bot's running threads take their bot's rules as they are now, mid-turn too.
    fn apply_bot_rules(&mut self, cx: &mut Context<Self>) {
        let threads: Vec<(String, Bot, yh_core::agents::Agent)> =
            self.threads.iter().filter_map(|t| { let t = t.read(cx); self.bot_of_thread(t.id(), cx).map(|(b, _)| (t.id().to_string(), b, self.agent_of(t))) }).collect();
        for (id, bot, agent) in threads {
            let settings = bots::session_settings(self.autonomy_of(&bot), &bot.always);
            self.command(&id, Command::ApplySettings { thread: id.clone(), settings }, cx);
            self.command(&id, Command::SetMode { thread: id.clone(), mode: self.bot_mode(&bot, agent).into() }, cx);
        }
    }

    /// Out of auto mode for what you allowed (`allow_refused`), until it's done.
    pub fn runs_what_you_allowed(&self, thread: &str) -> bool {
        self.bots.allowed.contains_key(thread)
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
        self.bots.activity.push_front(Activity { at: now(), bot: bot.to_string(), text, warn, refused: None });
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
        if let Some(t @ (Trouble::Secrets(_) | Trouble::Refused(_))) = self.bots.trouble.get(&bot.id) {
            return BotState::NeedsAccess(t.line());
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
            self.bots.opened += 1;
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

    /// Looks one channel up by its link, id or exact name (one the list leaves out).
    pub fn find_bot_channel(&mut self, bot_id: &str, query: String, cx: &mut Context<Self>, then: impl FnOnce(&mut Workspace, Result<yh_channels::ChannelInfo, String>, &mut Context<Workspace>) + 'static) {
        let Some(conn) = self.bots.live.get(bot_id).map(|l| l.conn.clone()) else {
            then(self, Err("It isn't connected: reconnect it first.".into()), cx);
            return;
        };
        off_main(cx, move || conn.find_channel(&query), then);
    }

    /// Subscribes to a channel (joining it first if it's public and the bot isn't in it, so it
    /// can answer under its own name; a private one it isn't in is heard through you): every
    /// message there, from you, until changed on its page.
    pub fn watch_channel(&mut self, bot_id: &str, channel: yh_channels::ChannelInfo, cx: &mut Context<Self>) {
        let Some(conn) = self.bots.live.get(bot_id).map(|l| l.conn.clone()) else { return };
        let bot_id = bot_id.to_string();
        let service = conn.service().to_string();
        off_main(
            cx,
            move || if channel.member || channel.private { Ok(channel) } else { conn.join(&channel.id).map(|()| channel) },
            move |ws, joined, cx| match joined {
                Ok(c) => {
                    ws.bots.place_names.insert(c.id.clone(), c.name.clone());
                    ws.note_bot(&bot_id, format!("Watching {}", c.name), false);
                    ws.edit_bot(&bot_id, cx, |b| {
                        if b.watching(&service, &c.id).is_none() {
                            let mut w = bots::Subscription::new(&new_sub_id(), &service, bots::Kind::Channel);
                            w.conversation = c.id.clone();
                            w.name = c.name.clone();
                            w.every = true;
                            b.watch.push(w);
                        }
                    });
                }
                Err(e) => ws.note_bot(&bot_id, format!("Couldn't watch that channel: {e}"), true),
            },
        );
    }

    /// Adds a subscription as it is (one about you, keywords).
    pub fn add_subscription(&mut self, bot_id: &str, sub: bots::Subscription, cx: &mut Context<Self>) {
        self.note_bot(bot_id, format!("Subscribed to {}", sub.describe()), false);
        self.edit_bot(bot_id, cx, |b| b.watch.push(sub));
    }

    /// Follows the thread a message link points to (its first words name it).
    pub fn subscribe_thread_link(&mut self, bot_id: &str, link: &str, cx: &mut Context<Self>) {
        let Some(conn) = self.bots.live.get(bot_id).map(|l| l.conn.clone()) else { return };
        let Some((conversation, message, thread)) = conn.parse_link(link) else {
            self.note_bot(bot_id, "That isn't a message link (Copy Link on a message in Slack)", true);
            cx.notify();
            return;
        };
        let root = thread.unwrap_or(message);
        let (bot_id, service) = (bot_id.to_string(), conn.service().to_string());
        off_main(
            cx,
            {
                let (conversation, root) = (conversation.clone(), root.clone());
                move || {
                    let first = conn.history(&conversation, Some(&root), 1).ok().and_then(|h| h.into_iter().next()).map(|m| m.text).unwrap_or_default();
                    (first, conn.conversation_name(&conversation))
                }
            },
            move |ws, (first, place): (String, Option<String>), cx| {
                let mut sub = bots::Subscription::new(&new_sub_id(), &service, bots::Kind::Thread);
                sub.conversation = conversation;
                sub.thread = Some(root);
                sub.action = bots::Action::Tell;
                let words: String = first.split_whitespace().take(8).collect::<Vec<_>>().join(" ");
                sub.name = match (words.is_empty(), place) {
                    (false, Some(p)) => format!("{words} ({p})"),
                    (false, None) => words,
                    (true, p) => p.unwrap_or_else(|| "a thread".into()),
                };
                ws.add_subscription(&bot_id, sub, cx);
            },
        );
    }

    pub fn edit_watch(&mut self, bot_id: &str, key: &str, cx: &mut Context<Self>, change: impl FnOnce(&mut bots::Subscription)) {
        self.edit_bot(bot_id, cx, |b| {
            if let Some(w) = b.watch.iter_mut().find(|w| w.key() == key) {
                change(w);
            }
        });
    }

    /// Drops a subscription.
    pub fn unwatch_channel(&mut self, bot_id: &str, key: &str, cx: &mut Context<Self>) {
        self.edit_bot(bot_id, cx, |b| b.watch.retain(|w| w.key() != key));
    }

    /// Whether a bot hears what reaches you (its Slack app has your events and your sign-in
    /// their scopes), as last checked; `None` while not connected.
    pub fn hears_for_owner(&self, bot_id: &str) -> Option<bool> {
        self.bots.live.get(bot_id).map(|_| self.bots.hears.get(bot_id).copied().unwrap_or(false))
    }

    /// Where Update Slack Access stands, while it runs or after it failed.
    pub fn access_stage(&self, bot_id: &str) -> Option<&String> {
        self.bots.access.get(bot_id)
    }

    /// Brings a bot's Slack app up to date so it hears for you: its manifest gets your events
    /// and their scopes (through the workspace's configuration token), then its install page
    /// opens in your browser to install it again (the tokens stay, with the new access); the app
    /// checks until it has it.
    pub fn update_slack_access(&mut self, bot_id: &str, cx: &mut Context<Self>) {
        let Some(bot) = self.bot(bot_id) else { return };
        let Some(app_id) = bot.channels.iter().find(|c| c.service == "slack").and_then(|c| c.app_id.clone()) else {
            self.bots.access.insert(bot_id.to_string(), "Its Slack app isn't known: make the bot again to get the new access.".into());
            cx.notify();
            return;
        };
        let Some(conn) = self.bots.live.get(bot_id).map(|l| l.conn.clone()) else { return };
        self.bots.access.insert(bot_id.to_string(), "Updating its Slack app…".into());
        cx.notify();
        let (base, dev, id) = (std::env::var("YH_SLACK_API").ok(), dev_secrets(), bot_id.to_string());
        let (tx, rx) = flume::unbounded::<Result<String, String>>();
        std::thread::Builder::new()
            .name("bot-access".into())
            .spawn(move || {
                use yh_channels::slack::setup as su;
                let run = || -> Result<(), String> {
                    let config = su::config_token(base.as_deref(), dev.as_deref())?;
                    su::update_app(&config.access, &app_id, base.as_deref())?;
                    if conn.hears_for_owner(true) {
                        return Ok(());
                    }
                    let page = su::install_page(&app_id);
                    open_in_browser(&page);
                    let _ = tx.send(Ok(format!("Install it again in your browser: press Reinstall, then Allow. ({page})")));
                    let started = std::time::Instant::now();
                    while started.elapsed() < Duration::from_secs(900) {
                        std::thread::sleep(Duration::from_secs(4));
                        if conn.hears_for_owner(true) {
                            return Ok(());
                        }
                    }
                    Err("It wasn't installed again in time: try once more.".into())
                };
                let _ = tx.send(run().map(|()| String::new()));
            })
            .ok();
        cx.spawn(async move |this, cx| {
            while let Ok(step) = rx.recv_async().await {
                let done = !matches!(&step, Ok(s) if !s.is_empty());
                let _ = this.update(cx, |ws, cx| {
                    match step {
                        Ok(s) if !s.is_empty() => {
                            ws.bots.access.insert(id.clone(), s);
                        }
                        Ok(_) => {
                            ws.bots.access.remove(&id);
                            ws.bots.hears.insert(id.clone(), true);
                            ws.note_bot(&id, "Hears what reaches you now", false);
                        }
                        Err(e) => {
                            ws.bots.access.insert(id.clone(), e.clone());
                            ws.note_bot(&id, format!("Couldn't update its Slack access: {e}"), true);
                        }
                    }
                    cx.notify();
                });
                if done {
                    break;
                }
            }
        })
        .detach();
    }

    /// Keeps what subscriptions caught, at most every 20 s (they can catch a lot).
    fn save_heard_soon(&mut self) {
        let t = now();
        if t - self.bots.heard_saved < 20.0 {
            return;
        }
        self.bots.heard_saved = t;
        let value = {
            let heard = self.bots.heard.lock().unwrap();
            Value::Object(heard.iter().map(|(b, q)| (b.clone(), serde_json::to_value(q.iter().rev().take(200).rev().collect::<Vec<_>>()).unwrap_or_default())).collect())
        };
        self.library.set_setting(HEARD, &value);
    }

    /// What its subscriptions caught lately, newest last (`mcp__bot__heard` reads the same).
    pub fn heard_lately(&self, bot_id: &str) -> Vec<bots::HeardItem> {
        self.bots.heard.lock().unwrap().get(bot_id).map(|q| q.iter().cloned().collect()).unwrap_or_default()
    }

    /// Reconnect and Try Again: its tokens read from the Keychain again (put back, or allowed
    /// now), then connected.
    pub fn reconnect_bot(&mut self, id: &str, cx: &mut Context<Self>) {
        // One try at a time: this one may wait on a macOS prompt.
        if self.bots.status.get(id).is_some_and(|s| s == "Connecting…") {
            return;
        }
        self.disconnect_bot(id);
        self.bots.status.remove(id);
        self.bots.retry.remove(id);
        // New Bot asks the Keychain again too.
        self.bots.slack_ready = None;
        if let Some(bot) = self.bot(id).filter(|b| b.enabled && !b.paused && !self.bots_paused()) {
            let fresh = matches!(self.bots.trouble.remove(id), Some(Trouble::Secrets(_) | Trouble::Refused(_)));
            self.connect_bot(&bot, fresh, cx);
        }
        cx.notify();
    }

    /// What keeps a bot from its chat, if something does.
    pub fn bot_trouble(&self, id: &str) -> Option<&Trouble> {
        self.bots.trouble.get(id)
    }

    /// Where Restore Slack Access stands.
    pub fn restore_state(&self, id: &str) -> Restore {
        self.bots.restore.get(id).cloned().unwrap_or_default()
    }

    /// Restore Slack Access: tokens copied again from the bot's own Slack app, checked with
    /// Slack to be this bot's and its owner's, kept, and the bot connected. The same bot goes
    /// on, its sessions, memory and settings as they were; nothing changes if a check fails.
    pub fn restore_slack_access(&mut self, id: &str, app: String, bot_token: String, user: Option<String>, cx: &mut Context<Self>) {
        if self.restore_state(id).busy {
            return;
        }
        let Some(link) = self.bot(id).and_then(|b| b.channels.into_iter().find(|c| c.service == "slack")) else { return };
        self.bots.restore.insert(id.to_string(), Restore { busy: true, error: None });
        cx.notify();
        let base = std::env::var("YH_SLACK_API").ok();
        let id = id.to_string();
        off_main(
            cx,
            move || {
                use yh_channels::slack::setup as su;
                let secret = |s: String| yh_channels::Secret::new(s.trim());
                let (app, bot_token) = (secret(app), secret(bot_token));
                let user = user.filter(|u| !u.trim().is_empty()).map(secret);
                let want = su::Expected { app_id: link.app_id, team_id: link.team_id, bot_user: link.bot_user, owner_user: link.owner_user };
                su::check_tokens(&app, &bot_token, user.as_ref(), &want, base.as_deref()).map_err(|(k, e)| (Some(k), e))?;
                match &link.secrets {
                    SecretRef::Keychain { service } => su::keep(service, &app, &bot_token, user.as_ref()).map_err(|e| e.to_string()),
                    SecretRef::File { path, key } => yh_channels::secrets::to_file(path, key, &app, &bot_token, user.as_ref()),
                }
                .map_err(|e| (None, format!("The tokens work, but they couldn't be saved. {e}")))
            },
            move |ws, done: Result<(), (Option<TokenKind>, String)>, cx| {
                match done {
                    Ok(()) => {
                        blog!("restored {id}");
                        ws.bots.restore.remove(&id);
                        ws.note_bot(&id, "Slack access restored", false);
                        ws.reconnect_bot(&id, cx);
                    }
                    Err(e) => {
                        blog!("restore failed {id}: {}", e.1);
                        ws.bots.restore.insert(id.clone(), Restore { busy: false, error: Some(e) });
                    }
                }
                cx.notify();
            },
        );
    }

    /// Restore Slack Access closed: its last error goes.
    pub fn forget_restore(&mut self, id: &str) {
        if !self.restore_state(id).busy {
            self.bots.restore.remove(id);
        }
    }

    /// Opens a page in your browser, where you're signed in to Slack.
    pub fn open_slack_page(&self, url: &str) {
        open_in_browser(url);
    }

    /// Notes what keeps a bot offline; said in its activity once, not at each retry.
    fn set_trouble(&mut self, id: &str, trouble: Trouble) {
        let line = trouble.line();
        self.bots.status.insert(id.to_string(), line.clone());
        if matches!(trouble, Trouble::Unreachable(_)) {
            self.bots.retry.insert(id.to_string(), now() + RETRY_EVERY);
        }
        let same = self.bots.trouble.get(id).is_some_and(|t| std::mem::discriminant(t) == std::mem::discriminant(&trouble));
        self.bots.trouble.insert(id.to_string(), trouble);
        if !same {
            self.note_bot(id, format!("Couldn't connect: {line}"), true);
        }
    }

    /// Connects every enabled bot that isn't yet.
    pub fn connect_bots(&mut self, cx: &mut Context<Self>) {
        if self.bots.sub_ops.is_none() {
            // What bots subscribe to (or drop) with their tools, applied here.
            let (tx, rx) = flume::unbounded::<(String, SubOp)>();
            self.bots.sub_ops = Some(tx);
            cx.spawn(async move |this, cx| {
                while let Ok((bot, op)) = rx.recv_async().await {
                    let _ = this.update(cx, |ws, cx| match op {
                        SubOp::Add(sub) => ws.add_subscription(&bot, sub, cx),
                        SubOp::Remove(key) => {
                            ws.note_bot(&bot, "Dropped a subscription", false);
                            ws.unwatch_channel(&bot, &key, cx);
                        }
                        SubOp::Quiet { session, done } => {
                            // Still queued: Claude hasn't read it yet.
                            let unread: Vec<String> = ws.thread(&session).map(|t| t.read(cx).run.queue.iter().map(|q| q.id.clone()).collect()).unwrap_or_default();
                            if let Some(t) = ws.bots.targets.get_mut(&session) {
                                t.hush(&unread);
                            }
                            let _ = done.send(());
                        }
                        SubOp::Follow { conversation, chain, from } => {
                            let service = ws.bots.live.get(&bot).map(|l| l.conn.service()).unwrap_or("slack");
                            let label = ws.bots.places.get(&place_key(&bot, service, &from)).map(|p| p.0.clone()).unwrap_or_else(|| "another conversation".into());
                            ws.speaks_in(&bot, &conversation, &chain, Some((label, from)));
                        }
                        SubOp::Unfollow { conversation, chain } => {
                            ws.bots.follows.lock().unwrap().leave(&bot, &conversation, &chain);
                            ws.bots.seen_dirty = true;
                            ws.note_bot(&bot, "Stopped following a thread", false);
                        }
                        SubOp::Draft { conversation, chain, text } => {
                            let Some(bot) = ws.bot(&bot) else { return };
                            let service = ws.bots.live.get(&bot.id).map(|l| l.conn.service()).unwrap_or("slack");
                            let label = ws.bots.places.get(&place_key(&bot.id, service, &conversation)).map(|p| p.0.clone()).unwrap_or_else(|| "that conversation".into());
                            ws.ask_draft(&bot, &conversation, chain, &text, &label, cx);
                        }
                    });
                }
            })
            .detach();
        }
        if !self.bots.started {
            if let Some(saved) = self.library.setting(FOLLOWS) {
                self.bots.follows.lock().unwrap().load(saved);
            }
            if let Some(Value::Array(saved)) = self.library.setting(POSTED) {
                self.bots.posted.lock().unwrap().extend(saved.iter().filter_map(|v| v.as_str().map(str::to_string)));
            }
            if let Some(Value::Object(saved)) = self.library.setting(HEARD) {
                let mut heard = self.bots.heard.lock().unwrap();
                for (bot, items) in saved {
                    let q: VecDeque<bots::HeardItem> = items.as_array().into_iter().flatten().filter_map(|v| serde_json::from_value(v.clone()).ok()).collect();
                    heard.insert(bot, q);
                }
            }
            let saved = self.library.setting(ACTIVITY).and_then(|v| v.as_array().cloned()).unwrap_or_default();
            self.bots.activity = saved
                .iter()
                .filter_map(|a| Some(Activity { at: a.get("at")?.as_f64()?, bot: a.get("bot")?.as_str()?.to_string(), text: a.get("text")?.as_str()?.to_string(), warn: a.get("warn").and_then(Value::as_bool).unwrap_or(false), refused: None }))
                .collect();
        }
        self.bots.started = true;
        let paused_all = self.bots_paused();
        for bot in self.bots() {
            let want = bot.enabled && !bot.paused && !paused_all;
            if want && !self.bots.live.contains_key(&bot.id) && !self.bots.status.get(&bot.id).is_some_and(|s| s == "Connecting…") {
                self.connect_bot(&bot, false, cx);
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

    /// `fresh`: the Keychain read again, not as held since it was last read.
    fn connect_bot(&mut self, bot: &Bot, fresh: bool, cx: &mut Context<Self>) {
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
                if fresh {
                    yh_channels::secrets::reread();
                }
                let tokens = match &link.secrets {
                    SecretRef::Keychain { service } => yh_channels::secrets::from_keychain(service),
                    SecretRef::File { path, key } => yh_channels::secrets::from_file(path, key),
                }
                .map_err(Trouble::Secrets)?;
                let (Some(app), Some(bot_token)) = (tokens.app, tokens.bot) else { return Err(Trouble::Secrets(SecretsError::Missing)) };
                let config = yh_channels::slack::SlackConfig { app_token: app, bot_token, user_token: tokens.user, app_id: link.app_id.clone(), owner_user: link.owner_user.clone(), base_url: base };
                let conn: Arc<dyn Connection> = yh_channels::slack::SlackConnection::connect(config, tx).map_err(Trouble::of_slack)?;
                let owner_dm = link.owner_user.as_deref().and_then(|o| conn.direct(o).ok());
                let hears = conn.hears_for_owner(false);
                Ok((conn, link.owner_user.clone(), owner_dm, hears))
            },
            move |ws, result: Result<(Arc<dyn Connection>, Option<String>, Option<String>, bool), Trouble>, cx| match result {
                Ok((conn, owner, owner_dm, hears)) => {
                    ws.bots.hears.insert(id.clone(), hears);
                    ws.bots.status.insert(id.clone(), "Online".into());
                    ws.bots.trouble.remove(&id);
                    ws.bots.retry.remove(&id);
                    ws.note_bot(&id, "Connected to Slack", false);
                    ws.bots.live.insert(id.clone(), Live { conn: conn.clone(), owner, owner_dm });
                    ws.listen(&id, conn, rx, cx);
                    ws.catch_up(&id, cx);
                    cx.notify();
                }
                Err(e) => {
                    ws.set_trouble(&id, e);
                    cx.notify();
                }
            },
        );
    }

    /// Events from one bot's connection, names looked up off the main thread.
    fn listen(&mut self, bot: &str, conn: Arc<dyn Connection>, rx: flume::Receiver<ChannelEvent>, cx: &mut Context<Self>) {
        let bot = bot.to_string();
        let (id, follows) = (bot.clone(), self.bots.follows.clone());
        let (named_tx, named_rx) = flume::unbounded::<(ChannelEvent, Looked)>();
        std::thread::Builder::new()
            .name(format!("bot-{bot}"))
            .spawn(move || {
                while let Ok(ev) = rx.recv() {
                    // Looked up here, off the main thread.
                    let looked = match &ev {
                        ChannelEvent::Message(m) => look(&*conn, &id, &follows, m),
                        ChannelEvent::Joined(c) => Looked { inside: conn.bot_in_now(c), ..Default::default() },
                        _ => Looked { inside: true, ..Default::default() },
                    };
                    if named_tx.send((ev, looked)).is_err() {
                        break;
                    }
                }
            })
            .ok();
        cx.spawn(async move |this, cx| {
            while let Ok((ev, looked)) = named_rx.recv_async().await {
                if this.update(cx, |ws, cx| ws.on_bot_event(&bot, ev, looked, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Tags waiting for a bot to be added to their channel, without those too old by now.
    fn tagged(&mut self, bot_id: &str) -> &mut Vec<yh_channels::Message> {
        if self.bots.tagged.is_none() {
            let saved = self.library.setting(TAGGED).and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
            self.bots.tagged = Some(saved);
        }
        let waiting = self.bots.tagged.as_mut().unwrap().entry(bot_id.to_string()).or_default();
        let since = now() - TAG_WAITS;
        waiting.retain(|m| sent_at(&m.ts).is_some_and(|at| at > since));
        waiting
    }

    fn save_tagged(&mut self) {
        let value = serde_json::to_value(self.bots.tagged.iter().flatten().filter(|(_, w)| !w.is_empty()).collect::<HashMap<_, _>>()).unwrap_or_default();
        self.library.set_setting(TAGGED, &value);
    }

    /// The bot was added to `conversation` (`None`: just connected, any of them, perhaps while
    /// it was away): what it was tagged in there is taken up as if said now.
    fn take_up_tags(&mut self, bot_id: &str, conversation: Option<String>, cx: &mut Context<Self>) {
        let Some(conn) = self.bots.live.get(bot_id).map(|l| l.conn.clone()) else { return };
        let waiting: Vec<yh_channels::Message> = self.tagged(bot_id).iter().filter(|m| conversation.as_ref().is_none_or(|c| *c == m.channel)).cloned().collect();
        if waiting.is_empty() {
            return;
        }
        let id = bot_id.to_string();
        let (of, follows) = (id.clone(), self.bots.follows.clone());
        off_main(
            cx,
            move || waiting.into_iter().map(|m| (look(&*conn, &of, &follows, &m), m)).filter(|(l, _)| l.inside).collect::<Vec<_>>(),
            move |ws, there, cx| {
                for (looked, m) in there {
                    // Taken up once, however often it's told it was added.
                    let waiting = ws.tagged(&id);
                    let before = waiting.len();
                    waiting.retain(|w| w.channel != m.channel || w.ts != m.ts);
                    if waiting.len() == before {
                        continue;
                    }
                    ws.save_tagged();
                    ws.bots.handled.remove(&format!("{id}|{}", m.ts));
                    ws.on_bot_message(&id, m, looked, true, cx);
                }
            },
        );
    }

    /// A message to a bot, or one it overheard. `again`: a tag from before it was in the
    /// channel, which its subscriptions had their turn with already.
    fn on_bot_message(&mut self, bot_id: &str, m: yh_channels::Message, looked: Looked, again: bool, cx: &mut Context<Self>) {
        let Some(bot) = self.bot(bot_id) else { return };
        let Some(live) = self.bots.live.get(bot_id) else { return };
        let (conn, owner, owner_dm) = (live.conn.clone(), live.owner.clone(), live.owner_dm.clone());
        let Looked { name, place, inside, earlier } = looked;
        if let Some(p) = place {
            self.bots.place_names.insert(m.channel.clone(), p);
        }
        // Heard: what to catch up from after a restart.
        self.note_seen(bot_id, &m.channel, &m.ts);
        self.note_seen(bot_id, "*", &m.ts);
        if m.via_app && self.bots.posted.lock().unwrap().contains(&m.ts) {
            return;
        }
        if conn.bot_user().as_deref() == Some(m.user.as_str()) || !self.bots.handled.insert(format!("{bot_id}|{}", m.ts)) {
            return;
        }
        if let Some(n) = &name {
            self.bots.names.insert(m.user.clone(), n.clone());
        }
        let root = m.thread_root().to_string();
        let is_owner_msg = m.from_app.is_none() && owner.as_deref() == Some(m.user.as_str());
        // The reply chains its owner writes in, for "your threads".
        if is_owner_msg && m.thread_ts.is_some() {
            self.bots.owner_threads.insert(format!("{}:{root}", m.channel));
        }
        // A DM with the bot itself; the owner's DMs with others come through their sign-in.
        let dm = m.channel_kind == ChannelKind::Dm && (inside || owner_dm.as_deref() == Some(m.channel.as_str()));
        let in_its_chain = self.bots.follows.lock().unwrap().follows(bot_id, &m.channel, &root)
            // Spoken in with `post` by a turn still going.
            || self.bots.heres.iter().any(|(t, h)| self.bots.targets.get(t).is_some_and(|t| t.bot == bot_id) && h.lock().unwrap().spoke_in(&m.channel, &root));
        let app = m.from_app.is_some();
        let heard = bots::Heard {
            service: conn.service(),
            conversation: &m.channel,
            message: &m.ts,
            thread: m.thread_ts.as_deref(),
            text: &m.text,
            user: &m.user,
            from_app: app,
            owner: owner.as_deref(),
            direct: matches!(m.channel_kind, ChannelKind::Dm | ChannelKind::GroupDm),
            bot_dm: dm,
            mentions_bot: m.mentions_bot,
            parent_user: m.parent_user.as_deref(),
            owner_in_thread: self.bots.owner_threads.contains(&format!("{}:{root}", m.channel)),
        };
        let caught: Vec<bots::Subscription> = if again { vec![] } else { bot.catching(&heard, now()).into_iter().cloned().collect() };
        let sub = caught.first().cloned();
        // Asked directly: in its DM (not by another app), or tagged. A reply with no tag in a
        // chain it follows reaches it too, but it speaks up only if that's for it. Otherwise a
        // subscription decides.
        // Whom it answers there (its DMs; mentions and its threads) may be no one.
        let direct_ask = inside && (if dm { !app } else { m.mentions_bot }) && bot.reach(dm) != bots::Reach::Off;
        let followed = inside && !dm && !direct_ask && in_its_chain && bot.reach(false) != bots::Reach::Off;
        let action = if direct_ask || followed { bots::Action::Handle } else { sub.as_ref().map(|s| s.action).unwrap_or(bots::Action::Read) };
        let relevant = direct_ask || followed || sub.is_some();
        let is_owner = !app && is_owner_msg;
        // Tagged where it isn't: Slack asks who tagged it whether to add it, and once it's added
        // the tag is answered. Not where a subscription has it handled already.
        if !inside && m.mentions_bot && !dm && !app && bot.takes_from(false, &m.user, owner.as_deref()) && !(sub.is_some() && action == bots::Action::Handle) {
            let waiting = self.tagged(bot_id);
            if !waiting.iter().any(|w| w.channel == m.channel && w.ts == m.ts) {
                waiting.push(m.clone());
                self.save_tagged();
                let place = self.bots.place_names.get(&m.channel).cloned().unwrap_or_else(|| "a channel".into());
                self.note_bot(bot_id, format!("Tagged in {place}, where it isn't: it answers once it's added"), false);
            }
        }
        // Who may ask: the owner; anyone in messages to it if it takes anyone's there
        // ("Messages to …"); anyone where a subscription takes anyone's messages. What's
        // about the owner is others' messages by nature.
        let asks_it = !app && (is_owner_msg || ((direct_ask || followed) && bot.takes_from(dm, &m.user, owner.as_deref())));
        // In a chain it follows, what starts with someone else's name is for them: context.
        let for_another = followed && sub.is_none() && bots::is_for_another(&m.text, m.mentions_bot);
        let acts = relevant && !for_another && (asks_it || sub.as_ref().is_some_and(|s| s.takes_anyone()));
        let started_from = {
            let mut f = self.bots.follows.lock().unwrap();
            if direct_ask && acts && !dm {
                f.tagged(bot_id, &m.channel, &root, now());
            } else {
                f.heard(bot_id, &m.channel, &root, now());
            }
            f.started_from(bot_id, &m.channel, &root)
        };
        // Whether the subscription that caught it says why it's here, and what to do.
        let by_sub = !direct_ask && (!followed || sub.as_ref().is_some_and(|s| s.action == bots::Action::Handle));
        let name = m.from_app.clone().or(name);
        let who = name.clone().unwrap_or_else(|| m.user.clone());
        let label = if dm {
            format!("DM with {}", name.clone().unwrap_or_else(|| "the owner".into()))
        } else if m.channel_kind == ChannelKind::Dm {
            format!("DM to you from {who}")
        } else if m.channel_kind == ChannelKind::GroupDm {
            "a group DM with you".to_string()
        } else {
            self.bots.place_names.get(&m.channel).cloned().or_else(|| sub.as_ref().filter(|w| w.kind == bots::Kind::Channel).map(|w| w.name.clone()).filter(|n| !n.is_empty())).unwrap_or_else(|| format!("channel {}", m.channel))
        };
        let text = strip_mention(&m.text, conn.bot_user().as_deref());
        // Everything a subscription caught is kept for "what did I miss?".
        if let Some(s) = &sub {
            let mut all = self.bots.heard.lock().unwrap();
            let q = all.entry(bot_id.to_string()).or_default();
            q.push_back(bots::HeardItem { at: now(), place: label.clone(), conversation: m.channel.clone(), message: m.ts.clone(), who: who.clone(), text: text.chars().take(600).collect(), via: s.describe(), action: action });
            while q.len() > 300 {
                q.pop_front();
            }
            blog!("caught via {} in {label} from {who}: {}", s.describe(), action.word());
            cx.notify();
        }
        // Every subscription that caught it with that same action says why, and what to do.
        let alike: Vec<&bots::Subscription> = caught.iter().filter(|c| Some(c.action) == sub.as_ref().map(|s| s.action)).collect();
        let via_label = (by_sub && !alike.is_empty()).then(|| alike.iter().map(|c| c.describe()).collect::<Vec<_>>().join("; "));
        let briefs: Vec<String> = alike.iter().filter(|c| !c.brief.trim().is_empty()).map(|c| if alike.len() > 1 { format!("For {}: {}", c.describe(), c.brief.trim()) } else { c.brief.trim().to_string() }).collect();
        let brief = (by_sub && !briefs.is_empty()).then(|| briefs.join("\n"));
        // Only read: nothing more.
        if relevant && action == bots::Action::Read {
            return;
        }
        // What to tell the owner goes to their DM's session, marked with where it came from.
        let tell = relevant && action == bots::Action::Tell;
        let key = if tell {
            match (&owner_dm, &owner) {
                (Some(d), _) => place_key(bot_id, conn.service(), d),
                _ => return,
            }
        } else {
            place_key(bot_id, conn.service(), &m.channel)
        };
        if acts {
            if tell {
                let owner_name = owner.as_ref().and_then(|o| self.bots.names.get(o)).cloned().unwrap_or_else(|| "the owner".into());
                self.bots.places.entry(key.clone()).or_insert_with(|| (format!("DM with {owner_name}"), owner_dm.clone().unwrap_or_default(), None));
            } else {
                // Answer where it was asked: in its chain, or at the top of a DM.
                let reply_in = if m.channel_kind == ChannelKind::Dm { m.thread_ts.clone() } else { Some(root.clone()) };
                self.bots.places.insert(key.clone(), (label.clone(), m.channel.clone(), reply_in));
                if inside {
                    self.bots.outside.remove(&key);
                } else {
                    self.bots.outside.insert(key.clone());
                }
            }
        }
        if !relevant && !self.bots.places.contains_key(&key) {
            return;
        }
        // No 👀/✅/⏰ where it reads every message, where it isn't, on what it tells about, or
        // on what nobody tagged it in.
        let quiet = tell || followed || !inside || sub.as_ref().is_some_and(|w| w.kind == bots::Kind::Channel && w.every && !direct_ask);
        let incoming = Incoming {
            id: m.ts.clone(),
            user: m.user.clone(),
            name: who,
            text,
            thread: m.thread_ts.clone(),
            at: now(),
            acts,
            owner: is_owner,
            mentions_bot: m.mentions_bot,
            app,
            origin: tell.then(|| (label.clone(), m.channel.clone())),
            via: via_label,
            action: (!direct_ask).then_some(action),
            brief,
            quiet,
            addressed: direct_ask && acts,
            earlier: if acts && (direct_ask || followed) { earlier } else { vec![] },
            started_from,
            followed,
            // Answered where it was asked: in its chain, or at the top of a DM.
            reply_in: if m.channel_kind == ChannelKind::Dm { m.thread_ts.clone() } else { Some(root.clone()) },
        };
        if acts && !quiet && (!bot.working(now()) || bot.paused || self.bots_paused()) {
            // Outside its hours: a ⏰ on the owner's message, handled when the day starts.
            let (c, ts, conn) = (m.channel.clone(), m.ts.clone(), conn.clone());
            self.bots.alarmed.insert(ts.clone());
            off_main_quiet(move || {
                let _ = conn.react(&c, &ts, "alarm_clock", true, Voice::Bot);
            });
            self.note_bot(bot_id, format!("Got a message after hours from {}; it waits", incoming.name), false);
        }
        if acts {
            self.note_bot(bot_id, format!("{} from {}{}", if tell { "To tell you" } else if followed { "Reply in a thread it follows" } else { "Message" }, incoming.name, if is_owner { " (owner)" } else { "" }), false);
        }
        // Handled here, and a subscription also asks to be told: you hear of it too.
        let also: Vec<&bots::Subscription> = caught.iter().filter(|c| c.action == bots::Action::Tell).collect();
        let tell_copy = (!tell && !also.is_empty() && acts_or(&also, !app && is_owner_msg))
            .then(|| owner_dm.clone())
            .flatten()
            .map(|d| {
                let briefs: Vec<String> = also.iter().filter(|c| !c.brief.trim().is_empty()).map(|c| c.brief.trim().to_string()).collect();
                let copy = Incoming {
                    acts: true,
                    origin: Some((label.clone(), m.channel.clone())),
                    via: Some(also.iter().map(|c| c.describe()).collect::<Vec<_>>().join("; ")),
                    action: Some(bots::Action::Tell),
                    brief: (!briefs.is_empty()).then(|| briefs.join("\n")),
                    quiet: true,
                    addressed: false,
                    followed: false,
                    earlier: vec![],
                    ..incoming.clone()
                };
                (place_key(bot_id, conn.service(), &d), d, copy)
            });
        self.bots.inboxes.entry(bot_id.to_string()).or_default().push(&key, incoming);
        if let Some((tkey, d, copy)) = tell_copy {
            let owner_name = owner.as_ref().and_then(|o| self.bots.names.get(o)).cloned().unwrap_or_else(|| "the owner".into());
            self.bots.places.entry(tkey.clone()).or_insert_with(|| (format!("DM with {owner_name}"), d, None));
            self.bots.inboxes.entry(bot_id.to_string()).or_default().push(&tkey, copy);
        }
        self.save_heard_soon();
    }

    fn on_bot_event(&mut self, bot_id: &str, ev: ChannelEvent, looked: Looked, cx: &mut Context<Self>) {
        let Some(bot) = self.bot(bot_id) else { return };
        let Some(live) = self.bots.live.get(bot_id) else { return };
        let (conn, owner) = (live.conn.clone(), live.owner.clone());
        match ev {
            ChannelEvent::Message(m) => self.on_bot_message(bot_id, m, looked, false, cx),
            ChannelEvent::Joined(channel) => {
                if looked.inside {
                    self.bots.outside.remove(&place_key(bot_id, conn.service(), &channel));
                    self.take_up_tags(bot_id, Some(channel), cx);
                }
            }
            ChannelEvent::Interaction(i) => {
                let Some(asked) = self.bots.asked.get(&i.message_ts.clone().unwrap_or_default()).cloned() else { return };
                if owner.as_deref() != Some(i.user.as_str()) {
                    self.note_bot(bot_id, format!("Ignored a button from {} (not the owner)", i.user), true);
                    return;
                }
                let answer = match i.action_id.as_str() {
                    "allow" => Answer::Once,
                    "always" => Answer::Always,
                    _ => Answer::Deny,
                };
                self.answer_asked(&asked, answer, "in Slack", cx);
            }
            ChannelEvent::Reaction(r) => {
                if !r.added || owner.as_deref() != Some(r.user.as_str()) {
                    return;
                }
                let Some(asked) = self.bots.asked.get(&r.message_ts).cloned() else { return };
                let allow = matches!(r.reaction.as_str(), "white_check_mark" | "+1" | "heavy_check_mark" | "ok" | "thumbsup");
                let deny = matches!(r.reaction.as_str(), "x" | "-1" | "no_entry" | "thumbsdown" | "no_entry_sign");
                if allow || deny {
                    self.answer_asked(&asked, if allow { Answer::Once } else { Answer::Deny }, "with a reaction", cx);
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
                use yh_channels::ConnectionState as C;
                // In words; the connection itself keeps trying, but for a refused token.
                let text = match c {
                    C::Connected => {
                        self.bots.status.insert(bot_id.to_string(), "Online".into());
                        self.bots.trouble.remove(bot_id);
                        self.catch_up(bot_id, cx);
                        cx.notify();
                        return;
                    }
                    C::Error { message, fatal: true } => {
                        self.set_trouble(bot_id, Trouble::Refused(message));
                        cx.notify();
                        return;
                    }
                    C::Error { message, .. } => format!("Can't reach Slack, trying again. ({message})"),
                    C::Disconnected { reason } if reason == "link_disabled" => "Socket Mode is off in its Slack app: turn it on there, under Socket Mode.".into(),
                    C::Disconnected { .. } => "Lost its connection to Slack, trying again.".into(),
                };
                if self.bots.status.insert(bot_id.to_string(), text.clone()).as_ref() != Some(&text) {
                    self.note_bot(bot_id, text, true);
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
                Some(path) => Ok(yh_channels::secrets::config_refresh_from_file(&path).is_some()),
                None => yh_channels::slack::setup::has_config_token(),
            },
            |ws, ready: Result<bool, SecretsError>, cx| {
                ws.bots.slack_checking = false;
                ws.bots.slack_trouble = ready.as_ref().err().map(ToString::to_string);
                ws.bots.slack_ready = Some(ready.unwrap_or(false));
                cx.notify();
            },
        );
    }

    /// The same, asked again (Try Again).
    pub fn recheck_slack_ready(&mut self, cx: &mut Context<Self>) {
        self.bots.slack_ready = None;
        self.check_slack_ready(cx);
        cx.notify();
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
                    ws.bots.slack_trouble = None;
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
        // Names are unique (the page says so before it gets here).
        if self.bots().iter().any(|b| b.name.trim().eq_ignore_ascii_case(name.trim())) {
            self.bots.setup = Some(Setup { stage: String::new(), error: Some(format!("There's a bot named {name} already.")), authorize_url: None, busy: false, cancel: Default::default() });
            cx.notify();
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

    /// The newest message a bot has seen in a conversation, kept across launches: saved now
    /// (what it was handed, which it mustn't take up twice).
    fn mark_seen(&mut self, bot: &str, conversation: &str, ts: &str) {
        self.note_seen(bot, conversation, ts);
        self.save_seen();
    }

    /// The same for everything it hears, saved every few seconds (`bots_tick`).
    fn note_seen(&mut self, bot: &str, conversation: &str, ts: &str) {
        let key = format!("{bot}|{conversation}");
        let seen = self.seen_map();
        if seen.get(&key).is_none_or(|old| ts_after(ts, old)) {
            seen.insert(key, ts.to_string());
            self.bots.seen_dirty = true;
        }
    }

    fn seen_map(&mut self) -> &mut HashMap<String, String> {
        if self.bots.seen.is_none() {
            let saved = self.library.setting(SEEN).and_then(|v| v.as_object().cloned()).unwrap_or_default();
            self.bots.seen = Some(saved.into_iter().filter_map(|(k, v)| Some((k, v.as_str()?.to_string()))).collect());
        }
        self.bots.seen.as_mut().unwrap()
    }

    fn seen_at(&mut self, bot: &str, conversation: &str) -> Option<String> {
        self.seen_map().get(&format!("{bot}|{conversation}")).cloned()
    }

    /// The bot spoke in this reply chain (started it, perhaps `from` another conversation):
    /// it follows it.
    fn speaks_in(&mut self, bot: &str, conversation: &str, root: &str, from: Option<(String, String)>) {
        self.bots.follows.lock().unwrap().spoke(bot, conversation, root, from, now());
        self.bots.seen_dirty = true;
    }

    fn save_seen(&mut self) {
        if !self.bots.seen_dirty {
            return;
        }
        let value = Value::Object(self.seen_map().iter().map(|(k, v)| (k.clone(), Value::from(v.clone()))).collect());
        self.library.set_setting(SEEN, &value);
        // What it said in your name lately, so catching up never takes it for you.
        let since = now() - 5.0 * 86_400.0;
        let posted: Vec<String> = self.bots.posted.lock().unwrap().iter().filter(|ts| ts.split('.').next().and_then(|s| s.parse::<f64>().ok()).is_some_and(|at| at > since)).cloned().collect();
        self.library.set_setting(POSTED, &Value::from(posted));
        let follows = self.bots.follows.lock().unwrap().save(now());
        self.library.set_setting(FOLLOWS, &follows);
        self.bots.seen_dirty = false;
        self.bots.seen_saved = now();
    }

    /// What it missed while away (the app closed, offline, starting up), read back and taken
    /// in as if it had just come: its DM with you, each channel and thread it subscribes to
    /// (from the last message it saw there), and, when it hears what reaches you, what came since
    /// the last message it heard anywhere (Slack's search): its own tags in any channel, replies
    /// in chains it follows, and everything when a subscription wants it (your DMs, mentions,
    /// threads, keywords). Tags waiting for it to be added are taken up where it was meanwhile.
    /// Never a first visit's history; at most four days and 100 messages back.
    pub fn catch_up(&mut self, bot_id: &str, cx: &mut Context<Self>) {
        self.take_up_tags(bot_id, None, cx);
        self.catch_up_from(bot_id, None, cx);
    }

    /// `again`: only Slack's search once more, from where the first look started (its index is
    /// a few seconds behind, so what came just before a restart shows up a little later).
    fn catch_up_from(&mut self, bot_id: &str, again: Option<String>, cx: &mut Context<Self>) {
        let Some(bot) = self.bot(bot_id) else { return };
        let Some(live) = self.bots.live.get(bot_id) else { return };
        let (conn, owner_dm) = (live.conn.clone(), live.owner_dm.clone());
        let hears = self.bots.hears.get(bot_id).copied().unwrap_or(false);
        let t = now();
        let mut places: Vec<(String, Option<String>, String)> = Vec::new();
        if again.is_none()
            && let Some(dm) = owner_dm.clone()
            && let Some(since) = self.seen_at(bot_id, &dm)
        {
            places.push((dm, None, since));
        }
        for w in bot.watch.iter().filter(|w| w.live(t) && again.is_none()) {
            let thread = match w.kind {
                bots::Kind::Channel => None,
                bots::Kind::Thread => w.thread.clone(),
                _ => continue,
            };
            if let Some(since) = self.seen_at(bot_id, &w.conversation) {
                places.push((w.conversation.clone(), thread, since));
            }
        }
        let wide = bot.watch.iter().any(|w| w.live(t) && (w.kind.about_owner() || w.kind == bots::Kind::Keywords));
        let first = again.is_none();
        let anywhere = if !hears {
            None
        } else if first {
            self.seen_at(bot_id, "*")
        } else {
            again
        };
        // Connecting asks twice (connected, then the socket's own word): once is enough.
        if places.is_empty() && anywhere.is_none() || first && !self.bots.catching.insert(bot_id.to_string()) {
            return;
        }
        if first && let Some(since) = anywhere.clone() {
            let id = bot_id.to_string();
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(90)).await;
                let _ = this.update(cx, |ws, cx| ws.catch_up_from(&id, Some(since), cx));
            })
            .detach();
        }
        let prefix = format!("{bot_id}|");
        let seen: HashMap<String, String> = self.seen_map().iter().filter_map(|(k, v)| Some((k.strip_prefix(&prefix)?.to_string(), v.clone()))).collect();
        let id = bot_id.to_string();
        let posted = self.bots.posted.clone();
        let (of, follows) = (id.clone(), self.bots.follows.clone());
        off_main(
            cx,
            move || {
                let oldest = t - 4.0 * 86_400.0;
                let mut found: Vec<yh_channels::Message> = Vec::new();
                let keep = |m: yh_channels::Message, found: &mut Vec<yh_channels::Message>| {
                    let recent = m.ts.split('.').next().and_then(|s| s.parse::<f64>().ok()).is_some_and(|at| at >= oldest);
                    // Its own words, under its name or yours, are never news.
                    let own = conn.bot_user().as_deref() == Some(m.user.as_str()) || (m.via_app && posted.lock().unwrap().contains(&m.ts));
                    if recent && !own && !found.iter().any(|f| f.channel == m.channel && f.ts == m.ts) {
                        found.push(m);
                    }
                };
                for (conversation, thread, since) in &places {
                    for m in conn.history(conversation, thread.as_deref(), 100).unwrap_or_default() {
                        if ts_after(&m.ts, since) {
                            keep(m, &mut found);
                        }
                    }
                }
                blog!("catching up: {} place(s), {} found there; search since {:?}", places.len(), found.len(), anywhere);
                if let Some(since) = &anywhere {
                    let hits = conn.search_since(since, 200);
                    blog!("catching up: search found {}", match &hits { Ok(h) => h.len().to_string(), Err(e) => e.clone() });
                    for m in hits.unwrap_or_default() {
                        // What's said to it always (tags, the chains it follows); the rest only
                        // for a subscription that wants it.
                        let to_it = m.mentions_bot || follows.lock().unwrap().follows(&of, &m.channel, m.thread_root());
                        if (wide || to_it) && seen.get(&m.channel).is_none_or(|s| ts_after(&m.ts, s)) {
                            keep(m, &mut found);
                        }
                    }
                }
                found.sort_by(|a, b| if ts_after(&a.ts, &b.ts) { std::cmp::Ordering::Greater } else { std::cmp::Ordering::Less });
                let skip = found.len().saturating_sub(100);
                found
                    .into_iter()
                    .skip(skip)
                    .map(|m| (look(&*conn, &of, &follows, &m), m))
                    .collect::<Vec<_>>()
            },
            move |ws, missed, cx| {
                if first {
                    ws.bots.catching.remove(&id);
                }
                let n = missed.iter().filter(|(_, m)| !ws.bots.handled.contains(&format!("{id}|{}", m.ts))).count();
                if n > 0 {
                    ws.note_bot(&id, format!("Caught up on {n} message{} from while it was away", if n == 1 { "" } else { "s" }), false);
                }
                for (looked, m) in missed {
                    // It may carry a ⏰ from before: off when it's picked up.
                    if owner_dm.as_deref() == Some(m.channel.as_str()) {
                        ws.bots.alarmed.insert(m.ts.clone());
                    }
                    ws.on_bot_message(&id, m, looked, false, cx);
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
        if self.bots.seen_dirty && t - self.bots.seen_saved > 5.0 {
            self.save_seen();
        }
        // Slack couldn't be reached when it last tried: once more.
        let again: Vec<String> = self.bots.retry.iter().filter(|(_, at)| **at <= t).map(|(id, _)| id.clone()).collect();
        for id in again {
            self.bots.retry.remove(&id);
            if !self.bots.live.contains_key(&id) {
                self.connect_bots(cx);
            }
        }
        let paused_all = self.bots_paused();
        let ids: Vec<String> = self.bots.inboxes.keys().cloned().collect();
        for id in ids {
            let Some(bot) = self.bot(&id) else { continue };
            if paused_all || bot.paused || !bot.working(t) {
                continue;
            }
            let (held, others) = std::mem::take(&mut self.bots.held).into_iter().partition(|(b, _)| *b == id);
            self.bots.held = others;
            let held: Vec<(String, Batch)> = held;
            let batches = self.bots.inboxes.get_mut(&id).map(|i| i.due(t)).unwrap_or_default();
            for b in held.into_iter().map(|(_, b)| b).chain(batches) {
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
        self.bots.follows.lock().unwrap().new_session(&bot.id, key.rsplit('|').next().unwrap_or_default());
        self.note_bot(&bot.id, format!("New session: {label} ({day})"), false);
        self.thread(&id)
    }

    /// A batch goes to its coordinator: 👀 on each message, the envelope sent.
    fn deliver(&mut self, bot: &Bot, mut batch: Batch, cx: &mut Context<Self>) {
        let Some(live) = self.bots.live.get(&bot.id) else { return };
        let conn = live.conn.clone();
        let Some((label, conversation, reply_in)) = self.bots.places.get(&batch.place).cloned() else { return };
        let Some(thread) = self.coordinator_for(&batch.place, bot, true, cx) else {
            self.note_bot(&bot.id, "Couldn't start its session thread", true);
            return;
        };
        let id = thread.read(cx).id().to_string();
        // Chatter waits while it answers someone, so the answer is what's posted.
        let busy = {
            let run = &thread.read(cx).run;
            run.running || run.jobs.waiting() > 0
        };
        // Not what's said in the very chain it's answering: that's likely about the work ("use
        // staging, not prod"), and goes in at once, part of what the answer answers.
        if busy && let Some(t) = self.bots.targets.get(&id).filter(|t| t.speaks(&[])) && batch.messages.iter().all(|m| m.followed && m.reply_in == t.thread) {
            batch.messages.iter_mut().for_each(|m| m.addressed = true);
        }
        let ask = batch.asks().map(|m| m.reply_in.clone());
        if ask.is_none() && busy && self.bots.targets.get(&id).is_some_and(|t| t.speaks(&[])) {
            // The newest few: a long answer in a busy channel doesn't pile up hundreds.
            let mine = self.bots.held.iter().filter(|(_, b)| b.place == batch.place).count();
            if mine >= MAX_HELD && let Some(i) = self.bots.held.iter().position(|(_, b)| b.place == batch.place) {
                self.bots.held.remove(i);
            }
            self.bots.held.push((bot.id.clone(), batch));
            return;
        }
        // Where it reads every message, isn't itself, or tells you about: no 👀 and ✅ on each.
        let picked: Vec<String> = batch.messages.iter().filter(|m| !m.quiet).map(|m| m.id.clone()).collect();
        // Seen once handed over: what waits (after hours, paused) is caught up after a restart.
        let here_ids: Vec<String> = batch.messages.iter().filter(|m| m.origin.is_none()).map(|m| m.id.clone()).collect();
        if let Some(last) = here_ids.iter().max_by(|a, b| if ts_after(a, b) { std::cmp::Ordering::Greater } else { std::cmp::Ordering::Less }) {
            self.mark_seen(&bot.id, &conversation, last);
        }
        {
            let (conn, conversation, picked) = (conn.clone(), conversation.clone(), picked.clone());
            let alarmed: Vec<String> = picked.iter().filter(|ts| self.bots.alarmed.remove(*ts)).cloned().collect();
            // "Working…" only where someone waits for an answer.
            let status_thread = ask.clone().flatten().filter(|_| !self.bots.outside.contains(&batch.place));
            off_main_quiet(move || {
                for ts in &picked {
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
        let target = self.bots.targets.entry(id.clone()).or_insert_with(|| Target { bot: bot.id.clone(), conversation: conversation.clone(), thread: reply_in.clone(), ..Default::default() });
        // The final text answers who asked, in their chain; what's overheard doesn't move it.
        if let Some(chain) = &ask {
            target.thread = chain.clone();
            target.ever_asked = true;
        } else if !target.speaks(&[]) && !target.ever_asked {
            target.thread = reply_in.clone();
        }
        target.conversation = conversation.clone();
        target.from_chat = true;
        let draft = self.drafts_here(bot, &batch.place);
        {
            let here = self.bots.heres.entry(id.clone()).or_default().clone();
            let mut here = here.lock().unwrap();
            here.conversation = conversation.clone();
            here.thread = ask.clone().unwrap_or(reply_in);
            here.draft = draft;
        }
        {
            let mut f = self.bots.follows.lock().unwrap();
            for m in batch.messages.iter().filter(|m| m.origin.is_none()) {
                f.tell(&bot.id, &conversation, m.reply_in.as_deref().unwrap_or(&m.id));
            }
        }
        let text = bots::envelope(&label, &batch);
        self.note_bot(&bot.id, format!("{} message{} to its {label} session", batch.messages.len(), if batch.messages.len() == 1 { "" } else { "s" }), false);
        let message = self.send_message_id(&thread, &text, vec![], vec![], Timing::Steer, cx).unwrap_or_default();
        if let Some(target) = self.bots.targets.get_mut(&id) {
            target.picked.extend(picked.into_iter().map(|ts| (message.clone(), ts)));
            if ask.is_some() {
                target.asked.push(message.clone());
            }
            target.sent.push(message);
        }
    }

    /// Whether what it posts in a place goes out as its owner, after their ✅.
    fn drafts_here(&self, bot: &Bot, place: &str) -> bool {
        self.bots.outside.contains(place) && !bot.post_as_bot && self.autonomy_of(bot) != Autonomy::HandsOff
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
            let picked = self.bots.targets.get_mut(&id).map(|t| t.answered(&[]));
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
        // Its final text is posted only as an answer to someone; the rest it says with `post`.
        let speaks = target.speaks(&end.steers_waiting);
        let (said, reacted) = self
            .bots
            .heres
            .get(&id)
            .map(|h| {
                let mut h = h.lock().unwrap();
                h.sent.clear();
                (std::mem::take(&mut h.said), std::mem::take(&mut h.reacted))
            })
            .unwrap_or_default();
        for s in &said {
            self.speaks_in(&bot.id, &target.conversation, s.chain.as_deref().unwrap_or(&s.ts), None);
            self.bots.follows.lock().unwrap().tell(&bot.id, &target.conversation, s.chain.as_deref().unwrap_or(&s.ts));
        }
        // It answered in a chain it follows: a report on that work goes there too.
        if !speaks && let Some(chain) = said.last().and_then(|s| s.chain.clone()) && let Some(t) = self.bots.targets.get_mut(&id) {
            t.thread = Some(chain);
        }
        let last = self.library.db.as_ref().and_then(|db| crate::state::thread_tools::last_reply_in(db, &id));
        let failed = !limited && !end.stopped_by_you && (end.cut_off.is_some() || last.as_ref().is_some_and(|r| r.failed));
        let full = last.map(|r| r.text).unwrap_or_default();
        let reply = if end.stopped_by_you {
            None
        } else if limited {
            let at = self.limit_reset_at(&id, cx);
            self.bots.resume.insert(id.clone(), at + 30.0);
            self.note_bot(&bot.id, format!("Hit a usage limit; back at {}", bots::clock_of(at)), true);
            speaks.then(|| format!("Hit my usage limit. Back at {}.", bots::clock_of(at)))
        } else if failed {
            // The error itself is yours to see, not the chat's.
            self.note_bot(&bot.id, format!("Its turn failed: {}", full.chars().take(240).collect::<String>()), true);
            speaks.then(|| FAILED.to_string())
        } else {
            let reply = bots::reply_text(&full).filter(|_| speaks);
            if reply.is_none() && said.is_empty() && let Some(line) = bots::not_posted(&full) {
                self.note_bot(&bot.id, line, false);
            }
            reply
        };
        // Already said with `post` this turn: not again. Said otherwise: the reply takes the
        // place of the last post in its chain, so the turn leaves one message.
        let (reply, replaces) = match reply {
            Some(r) if said.iter().any(|s| bots::same_message(&s.text, &r)) => (None, None),
            Some(r) if !limited && !failed => {
                let last = said.iter().rev().find(|s| s.chain == target.thread).map(|s: &Said| (s.ts.clone(), s.voice));
                (Some(r), last)
            }
            r => (r, None),
        };
        let spoke = !said.is_empty();
        let voice = if bot.post_as_bot || !conn.can_speak_as_owner() { Voice::Bot } else { Voice::Owner };
        // Chat that came in as it ended waits for the next turn: still to be answered there.
        let picked = self.bots.targets.get_mut(&id).unwrap().answered(&end.steers_waiting);
        let (conversation, chain) = (target.conversation.clone(), target.thread.clone());
        let quiet = picked.is_empty();
        let bot_id = bot.id.clone();
        // Somewhere it isn't (heard through you): its answer goes out as you, after your ✅.
        let outside = self.bots.outside.contains(&place_key(&bot.id, conn.service(), &conversation));
        if outside && let Some(r) = reply.clone() {
            let label = self.bots.places.get(&place_key(&bot.id, conn.service(), &conversation)).map(|p| p.0.clone()).unwrap_or_else(|| "that conversation".into());
            if bot.post_as_bot {
                // Under its own name only: it joins a public channel to answer there; where it
                // can't (a private channel, your DMs with others) you're asked to send it as you.
                let key = place_key(&bot.id, conn.service(), &conversation);
                let (conn, conversation, chain, bot_id) = (conn.clone(), conversation.clone(), chain.clone(), bot.id.clone());
                let (c2, ch2) = (conversation.clone(), chain.clone());
                off_main(cx, move || conn.join(&conversation).and_then(|()| conn.post(&conversation, chain.as_deref(), &r, Voice::Bot)).map_err(|_| r), move |ws, posted, cx| {
                    match posted {
                        Ok(ts) => {
                            ws.bots.outside.remove(&key);
                            ws.speaks_in(&bot_id, &c2, ch2.as_deref().unwrap_or(&ts), None);
                            ws.note_bot(&bot_id, format!("Joined {label} and replied"), false);
                        }
                        Err(r) => {
                            if let Some(bot) = ws.bot(&bot_id) {
                                ws.ask_draft(&bot, &c2, ch2, &r, &label, cx);
                            }
                        }
                    }
                    cx.notify();
                });
                return;
            }
            if self.autonomy_of(&bot) == bots::Autonomy::HandsOff {
                let (conn, conversation, chain, bot_id) = (conn.clone(), conversation.clone(), chain.clone(), bot.id.clone());
                off_main(cx, move || conn.post(&conversation, chain.as_deref(), &r, Voice::Owner), move |ws, posted, cx| {
                    match posted {
                        Ok(ts) => {
                            ws.bots.posted.lock().unwrap().insert(ts);
                            ws.note_bot(&bot_id, "Replied as you (Hands-off)", false);
                        }
                        Err(e) => ws.note_bot(&bot_id, format!("Couldn't post as you: {e}"), true),
                    }
                    cx.notify();
                });
            } else {
                self.ask_draft(&bot, &conversation, chain.clone(), &r, &label, cx);
            }
            return;
        }
        off_main(
            cx,
            move || {
                let posted = reply.as_ref().map(|r| match &replaces {
                    Some((ts, v)) => conn.update(&conversation, ts, r, *v).map(|()| ts.clone()).or_else(|_| conn.post(&conversation, chain.as_deref(), r, voice)),
                    None => conn.post(&conversation, chain.as_deref(), r, voice),
                });
                for ts in picked.iter().filter(|_| !quiet) {
                    let _ = conn.react(&conversation, ts, "eyes", false, Voice::Bot);
                    // Its own reaction says it already.
                    if posted.is_none() && (limited || !reacted.contains(ts)) {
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
                        ws.speaks_in(&bot_id, &conversation, chain.as_deref().unwrap_or(&ts), None);
                        ws.note_bot(&bot_id, "Replied", false);
                    }
                    Some(Err(e)) => ws.note_bot(&bot_id, format!("Couldn't post: {e}"), true),
                    None if spoke => ws.note_bot(&bot_id, "Replied", false),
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
        // Its `claude` still runs in the mode you had: the bot's rules now, its prompt from its next start.
        self.apply_bot_rules(cx);
        self.command(&tid, Command::Relaunch { thread: tid.clone() }, cx);
        let target = self.bots.targets.entry(session_id.clone()).or_insert_with(|| Target { bot: bot_id.to_string(), conversation: dm.clone(), thread: None, ..Default::default() });
        // You asked: it reports to you.
        target.from_chat = true;
        target.ever_asked = true;
        target.report = true;
        *self.bots.heres.entry(session_id).or_default().lock().unwrap() = Here { conversation: dm, ..Default::default() };
        self.note_bot(bot_id, format!("You handed it “{title}”"), false);
        let text = format!(
            "(From {owner}, in YourHarness.) I'm handing you the thread “{title}” (id {thread}): it's one of your sub-threads now. Read where it stands with `mcp__threads__read_thread`, carry the work to done (steer it with `send_to_thread`, answer what it asks within your rules), and tell me in our chat when it's finished or if you need me. Briefly."
        );
        self.send_message(&session, &text, vec![], vec![], Timing::Queue, cx);
        cx.notify();
    }

    /// The next turn of a bot's session answers in its chat (a sub-thread's report, a resume),
    /// not only in the app as a whisper's does. Its final text is posted if someone asked it
    /// directly in this session (and always in its DM with you).
    pub fn bot_turn_for_chat(&mut self, thread: &str) {
        if let Some(t) = self.bots.targets.get_mut(thread) {
            t.from_chat = true;
            t.report = true;
            t.ever_asked |= self.bots.live.get(&t.bot).is_some_and(|l| l.owner_dm.as_deref() == Some(t.conversation.as_str()));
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
        let Some((bot, _)) = self.bot_of_thread(&id, cx) else { return };
        self.note_refused(thread, &bot, cx);
        let waiting = thread.read(cx).run.permissions.clone();
        if waiting.is_empty() {
            return;
        }
        let autonomy = self.autonomy_of(&bot);
        // Only what a review was really done for: auto mode isn't there for every model or version.
        let reviewed = thread.read(cx).run.mode.as_deref() == Some("auto") && self.agent_of(thread.read(cx)) == yh_core::agents::Agent::Claude;
        // Sub-threads save to the workspace's memory as any thread there does; the bot's own is gated.
        let gate_memory = bot.approve_memory_writes && thread.read(cx).meta.bot_id.is_some();
        let workspace = self.project(&bot.project_id).map(|p| std::path::PathBuf::from(&p.path)).unwrap_or_default();
        let title = thread.read(cx).title.clone();
        for p in waiting {
            let key = format!("{id}:{}", p.id);
            if !self.bots.decided.insert(key) {
                continue;
            }
            // Refused before and asked now (the third in a row is): one question is enough.
            if let Some(refused) = self.bots.refused.get_mut(&id) {
                refused.retain(|r| r.input != p.input);
            }
            let input: Value = serde_json::from_str(&p.input).unwrap_or(Value::Null);
            let yours = self.bots.allowed.get(&id).is_some_and(|a| bots::same_action((&a.tool, &serde_json::from_str(&a.input).unwrap_or(Value::Null)), &p.tool, &input));
            if yours {
                self.note_bot(&bot.id, format!("Ran what you allowed in “{title}”"), false);
                self.respond_to(thread, &p.id, Decision::allow(), cx);
                self.end_allowed(&id, &bot, cx);
                continue;
            }
            if bots::always_allows(&bot.always, &p.tool, &input) {
                self.note_bot(&bot.id, format!("Ran `{}` in “{title}”, as you always allow", bots::shown(input["command"].as_str().unwrap_or(""))), false);
                self.respond_to(thread, &p.id, Decision::allow(), cx);
                continue;
            }
            let place = thread.read(cx).meta.bot_place.clone().unwrap_or_default();
            // Its own conversation named in `to` is the same as none.
            let mut input = input;
            if p.tool == "mcp__bot__post" && input.get("to").and_then(Value::as_str).is_some_and(|to| !to.is_empty() && place.rsplit('|').next() == Some(to)) && let Some(o) = input.as_object_mut() {
                o.remove("to");
            }
            let mut verdict = bots::decide(autonomy, &bots::Request { tool: &p.tool, input: &input, workspace: &workspace, gate_memory, reviewed });
            // Posting where it hears only through you: the tool makes a draft of it, for your ✅.
            if p.tool == "mcp__bot__post" {
                let draft = self.drafts_here(&bot, &place);
                if let Some(h) = self.bots.heres.get(&id) {
                    h.lock().unwrap().draft = draft;
                }
            }
            // Elsewhere, the question says where (by name) and what.
            if p.tool == "mcp__bot__post"
                && matches!(verdict, Verdict::Ask(_))
                && let Some(to) = input.get("to").and_then(Value::as_str)
            {
                let text: String = input.get("text").and_then(Value::as_str).unwrap_or("").chars().take(400).collect();
                let service = self.bots.live.get(&bot.id).map(|l| l.conn.service()).unwrap_or("slack");
                let key = place_key(&bot.id, service, to);
                let label = self.bots.places.get(&key).map(|p| p.0.clone()).or_else(|| self.bots.place_names.get(to).cloned()).unwrap_or_else(|| to.to_string());
                let who = if self.bots.outside.contains(&key) || label.starts_with("DM to you") { "as you " } else { "" };
                verdict = Verdict::Ask(format!("Post {who}in {label}:\n> {text}"));
            }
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
                Verdict::Ask(what) => self.ask_owner(&bot, &id, &p.id, &title, &what, bots::command_of(&p.tool, &input).is_some(), cx),
            }
        }
    }

    /// What auto mode refused since last looked: in the bot's activity, where you can allow it.
    fn note_refused(&mut self, thread: &Entity<ThreadState>, bot: &Bot, cx: &mut Context<Self>) {
        let (id, title, refused, mode, agent) = {
            let t = thread.read(cx);
            (t.id().to_string(), t.title.clone(), t.run.blocked.clone(), t.run.mode.clone(), self.agent_of(t))
        };
        if agent == yh_core::agents::Agent::Claude && self.bot_mode(bot, agent) == "auto" && mode.as_deref() == Some("default") && !self.bots.allowed.contains_key(&id) && self.bots.decided.insert(format!("{id}:mode")) {
            self.note_bot(&bot.id, format!("Auto mode isn't available in “{title}”: simpler rules check its commands, and ask more"), true);
        }
        for b in refused {
            if !self.bots.decided.insert(format!("{id}:refused:{}", b.id)) {
                continue;
            }
            let r = Refused { thread: id.clone(), tool: b.tool.clone(), input: b.input.clone() };
            self.note_bot(&bot.id, format!("Refused in “{title}”: {}{}", refused_what(&r), refused_why(&b.reason)), true);
            if let Some(a) = self.bots.activity.front_mut().filter(|a| a.bot == bot.id) {
                a.refused = Some(r.clone());
            }
            self.bots.refused.entry(id.clone()).or_default().push(r);
            cx.notify();
        }
    }

    /// A turn of a bot's thread is over with an action refused: the owner is asked about the last
    /// one, once (the agent may have got there another way, but it can't ask for it itself).
    pub fn ask_refused(&mut self, thread: &Entity<ThreadState>, end: &yh_engine::TurnEnd, cx: &mut Context<Self>) {
        let id = thread.read(cx).id().to_string();
        if end.waiting_on_jobs || end.followed_by.is_some() {
            return;
        }
        if let Some((bot, _)) = self.bots.allowed.contains_key(&id).then(|| self.bot_of_thread(&id, cx)).flatten() {
            self.end_allowed(&id, &bot, cx);
        }
        let Some(refused) = self.bots.refused.remove(&id).and_then(|mut r| r.pop()) else { return };
        let Some((bot, _)) = self.bot_of_thread(&id, cx) else { return };
        if end.stopped_by_you {
            return;
        }
        let input: Value = serde_json::from_str(&refused.input).unwrap_or(Value::Null);
        if bots::always_allows(&bot.always, &refused.tool, &input) {
            self.allow_refused(&refused, "always", cx);
            return;
        }
        let always = bots::command_of(&refused.tool, &input).is_some();
        let Some(live) = self.bots.live.get(&bot.id) else { return };
        let Some(dm) = live.owner_dm.clone() else { return };
        let conn = live.conn.clone();
        let text = format!("*{}* was refused: {}\n_{}_ · allow it after all? React ✅ or ❌, or use the buttons", thread.read(cx).title, refused_what(&refused), bot.name);
        let choices = choices("refused", "Allow Once", "Leave It", always);
        off_main(
            cx,
            move || conn.ask(&dm, None, &text, &choices).map(|ts| (dm, ts)),
            move |ws, r, _cx| match r {
                Ok((dm, ts)) => {
                    ws.bots.asked.insert(ts.clone(), Asked { bot: bot.id, thread: id, request: String::new(), conversation: dm, message: ts, draft: None, refused: Some(refused) });
                }
                Err(e) => ws.note_bot(&bot.id, format!("Couldn't ask in Slack: {e}"), true),
            },
        );
    }

    /// What you allowed is done, or its turn is over without it: back to the bot's own mode.
    fn end_allowed(&mut self, thread: &str, bot: &Bot, cx: &mut Context<Self>) {
        if self.bots.allowed.remove(thread).is_some() {
            let mode = self.bot_mode(bot, yh_core::agents::Agent::Claude).into();
            self.command(thread, Command::SetMode { thread: thread.into(), mode }, cx);
        }
    }

    /// You allow what auto mode refused: the thread is told to do it, and that exact action is let
    /// through, once, whatever the review would say. False when that was already answered.
    pub fn allow_refused(&mut self, refused: &Refused, how: &str, cx: &mut Context<Self>) -> bool {
        let open = self.bots.activity.iter_mut().filter(|a| a.refused.as_ref() == Some(refused)).map(|a| a.refused = None).count() > 0;
        let Some(thread) = self.thread(&refused.thread).filter(|_| open) else { return false };
        let Some((bot, _)) = self.bot_of_thread(&refused.thread, cx) else { return false };
        if let Some(waiting) = self.bots.refused.get_mut(&refused.thread) {
            waiting.retain(|r| r != refused);
        }
        let input: Value = serde_json::from_str(&refused.input).unwrap_or(Value::Null);
        self.note_bot(&bot.id, format!("You allowed {} {how}", refused_what(refused)), false);
        self.bot_turn_for_chat(&refused.thread);
        self.bots.allowed.insert(refused.thread.clone(), refused.clone());
        self.command(&refused.thread, Command::SetMode { thread: refused.thread.clone(), mode: "default".into() }, cx);
        self.send_message(&thread, &bots::approval(&refused.tool, &input), vec![], vec![], Timing::Queue, cx);
        cx.notify();
        true
    }

    fn ask_owner(&mut self, bot: &Bot, thread: &str, request: &str, title: &str, what: &str, always: bool, cx: &mut Context<Self>) {
        self.note_bot(&bot.id, format!("Asked the owner: {what} (“{title}”)"), true);
        let Some(live) = self.bots.live.get(&bot.id) else { return };
        let Some(dm) = live.owner_dm.clone() else { return };
        let conn = live.conn.clone();
        let text = format!("*{}* wants to: {}\n_{}_ · react ✅ or ❌, or use the buttons", title, what, bot.name);
        let choices = choices(request, if always { "Allow Once" } else { "Allow" }, "Deny", always);
        let (bot_id, thread, request) = (bot.id.clone(), thread.to_string(), request.to_string());
        off_main(
            cx,
            move || conn.ask(&dm, None, &text, &choices).map(|ts| (dm, ts)),
            move |ws, r, _cx| match r {
                Ok((dm, ts)) => {
                    ws.bots.asked.insert(ts.clone(), Asked { bot: bot_id, thread, request, conversation: dm, message: ts, draft: None, refused: None });
                }
                Err(e) => ws.note_bot(&bot_id, format!("Couldn't ask in Slack: {e}"), true),
            },
        );
    }

    /// A reply drafted for somewhere it isn't, put to the owner in their DM: Send (as them) or not.
    fn ask_draft(&mut self, bot: &Bot, conversation: &str, chain: Option<String>, text: &str, label: &str, cx: &mut Context<Self>) {
        self.note_bot(&bot.id, format!("Drafted a reply in {label}: waits for you"), true);
        let Some(live) = self.bots.live.get(&bot.id) else { return };
        let Some(dm) = live.owner_dm.clone() else { return };
        let conn = live.conn.clone();
        let quoted: String = text.lines().map(|l| format!("> {l}")).collect::<Vec<_>>().join("\n");
        let ask = format!("Reply as you in *{label}*:\n{quoted}\n_{}_ · react ✅ to send it, ❌ not to", bot.name);
        let choices = vec![
            Choice { id: "allow".into(), label: "Send as Me".into(), value: "draft".into(), style: ChoiceStyle::Primary },
            Choice { id: "deny".into(), label: "Don't Send".into(), value: "draft".into(), style: ChoiceStyle::Danger },
        ];
        let draft = (conversation.to_string(), chain, text.to_string());
        let bot_id = bot.id.clone();
        off_main(
            cx,
            move || conn.ask(&dm, None, &ask, &choices).map(|ts| (dm, ts)),
            move |ws, r, _cx| match r {
                Ok((dm, ts)) => {
                    ws.bots.asked.insert(ts.clone(), Asked { bot: bot_id, thread: String::new(), request: String::new(), conversation: dm, message: ts, draft: Some(draft), refused: None });
                }
                Err(e) => ws.note_bot(&bot_id, format!("Couldn't ask in Slack: {e}"), true),
            },
        );
    }

    /// The owner says a command always goes, for this bot and its threads: kept in its settings,
    /// and what waits for the same command now goes too.
    fn always_allow(&mut self, bot_id: &str, tool: &str, input: &str, how: &str, cx: &mut Context<Self>) {
        let input: Value = serde_json::from_str(input).unwrap_or(Value::Null);
        let Some(command) = bots::command_of(tool, &input) else { return };
        self.note_bot(bot_id, format!("You always allow `{}` {how}", bots::shown(&command)), false);
        let kept = command.clone();
        self.edit_bot(bot_id, cx, |b| {
            if !b.always.contains(&kept) {
                b.always.push(kept);
            }
        });
        let same: Vec<(Entity<ThreadState>, String)> = self
            .threads
            .iter()
            .filter(|t| self.bot_of_thread(t.read(cx).id(), cx).is_some_and(|(b, _)| b.id == bot_id))
            .flat_map(|t| t.read(cx).run.permissions.iter().map(|p| (t.clone(), p.clone())).collect::<Vec<_>>())
            .filter(|(_, p)| bots::command_of(&p.tool, &serde_json::from_str(&p.input).unwrap_or(Value::Null)).as_deref() == Some(command.as_str()))
            .map(|(t, p)| (t, p.id))
            .collect();
        for (thread, id) in same {
            self.respond_to(&thread, &id, Decision::allow(), cx);
        }
    }

    /// Always Allow on a waiting request, in the app.
    pub fn always_allow_request(&mut self, thread: &Entity<ThreadState>, request: &str, cx: &mut Context<Self>) {
        let Some((bot, _)) = self.bot_of_thread(&thread.read(cx).id().to_string(), cx) else { return };
        let Some(p) = thread.read(cx).run.permissions.iter().find(|p| p.id == request).cloned() else { return };
        self.always_allow(&bot.id, &p.tool, &p.input, "in the app", cx);
    }

    /// Always Allow on what auto mode refused.
    pub fn always_allow_refused(&mut self, refused: &Refused, how: &str, cx: &mut Context<Self>) -> bool {
        let Some((bot, _)) = self.bot_of_thread(&refused.thread, cx) else { return false };
        self.always_allow(&bot.id, &refused.tool, &refused.input, how, cx);
        self.allow_refused(refused, how, cx)
    }

    fn answer_asked(&mut self, asked: &Asked, answer: Answer, how: &str, cx: &mut Context<Self>) {
        let allow = answer != Answer::Deny;
        self.bots.asked.remove(&asked.message);
        if let Some((conversation, chain, text)) = asked.draft.clone() {
            let Some(conn) = self.bots.live.get(&asked.bot).map(|l| l.conn.clone()) else { return };
            let (bot_id, c, m) = (asked.bot.clone(), asked.conversation.clone(), asked.message.clone());
            let how = how.to_string();
            off_main(
                cx,
                move || {
                    let posted = allow.then(|| conn.post(&conversation, chain.as_deref(), &text, Voice::Owner));
                    let note = match &posted {
                        Some(Ok(_)) => format!("Sent as you ({how})."),
                        Some(Err(e)) => format!("Couldn't send it: {e}"),
                        None => "Not sent.".to_string(),
                    };
                    let _ = conn.update(&c, &m, &note, Voice::Bot);
                    posted
                },
                move |ws, posted, cx| {
                    match posted {
                        Some(Ok(ts)) => {
                            ws.bots.posted.lock().unwrap().insert(ts);
                            ws.note_bot(&bot_id, "You sent its draft", false);
                        }
                        Some(Err(e)) => ws.note_bot(&bot_id, format!("Couldn't send its draft: {e}"), true),
                        None => ws.note_bot(&bot_id, "You didn't send its draft", false),
                    }
                    cx.notify();
                },
            );
            return;
        }
        if let Some(refused) = &asked.refused {
            let done = match answer {
                Answer::Deny => false,
                Answer::Once => self.allow_refused(refused, how, cx),
                Answer::Always => self.always_allow_refused(refused, how, cx),
            };
            let verb = if answer == Answer::Always { "Always allowed" } else { "Allowed once" };
            if !allow {
                self.bots.activity.iter_mut().filter(|a| a.refused.as_ref() == Some(refused)).for_each(|a| a.refused = None);
            }
            if let Some(live) = self.bots.live.get(&asked.bot) {
                let conn = live.conn.clone();
                let (c, m) = (asked.conversation.clone(), asked.message.clone());
                let text = if done { format!("{verb} {how}: {}", refused_what(refused)) } else if allow { "Already answered.".into() } else { format!("Left refused {how}.") };
                off_main_quiet(move || {
                    let _ = conn.update(&c, &m, &text, Voice::Bot);
                });
            }
            cx.notify();
            return;
        }
        let Some(thread) = self.thread(&asked.thread) else { return };
        let waiting = thread.read(cx).run.permissions.iter().find(|p| p.id == asked.request).cloned();
        let still = waiting.is_some();
        let verb = match answer {
            Answer::Deny => "Denied",
            Answer::Once => "Allowed",
            Answer::Always => "Always allowed",
        };
        if let Some(p) = waiting.filter(|_| answer == Answer::Always) {
            self.always_allow(&asked.bot, &p.tool, &p.input, how, cx);
        } else if still {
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
        let outside = self.bots.outside.contains(&key);
        let mut prompt = bots::session_prompt(&bot, self.autonomy_of(&bot), &workspace, &label, service, &owner, carry.as_deref(), watch.as_ref(), outside);
        prompt.push_str("\n\n");
        prompt.push_str(crate::state::bot_tools::INSTRUCTIONS);
        let here = self.bots.heres.entry(thread_id.to_string()).or_default().clone();
        if here.lock().unwrap().conversation.is_empty()
            && let Some((_, conversation, chain)) = self.bots.places.get(&key)
        {
            let draft = self.drafts_here(&bot, &key);
            *here.lock().unwrap() = Here { conversation: conversation.clone(), thread: chain.clone(), draft, ..Default::default() };
        }
        let can_owner = conn.as_ref().is_some_and(|c| c.can_speak_as_owner());
        // Its voice when it doesn't post as itself; posting as itself, it never speaks as you
        // (where it isn't, it joins a public channel, or you're asked to send its draft).
        let voice = if can_owner { Voice::Owner } else { Voice::Bot };
        self.bots.subs.lock().unwrap().insert(bot.id.clone(), bot.watch.clone());
        self.bots.as_itself.lock().unwrap().insert(bot.id.clone(), bot.post_as_bot);
        let tools: Arc<dyn yh_core::mcp::ToolServer> = Arc::new(BotTools {
            conn,
            here,
            voice,
            as_itself: self.bots.as_itself.clone(),
            posted: self.bots.posted.clone(),
            session: thread_id.to_string(),
            bot: bot.id.clone(),
            heard: self.bots.heard.clone(),
            subs: self.bots.subs.clone(),
            ops: self.bots.sub_ops.clone(),
        });
        Some((bot, prompt, tools))
    }
}

/// A question's buttons. `always`: it's a command, which can be allowed for good.
fn choices(value: &str, allow: &str, deny: &str, always: bool) -> Vec<Choice> {
    let mut out = vec![Choice { id: "allow".into(), label: allow.into(), value: value.into(), style: ChoiceStyle::Primary }];
    if always {
        out.push(Choice { id: "always".into(), label: "Always Allow This Command".into(), value: value.into(), style: ChoiceStyle::Plain });
    }
    out.push(Choice { id: "deny".into(), label: deny.into(), value: value.into(), style: ChoiceStyle::Danger });
    out
}

/// What was refused, in a line: the command, or the tool and its file.
fn refused_what(r: &Refused) -> String {
    let input: Value = serde_json::from_str(&r.input).unwrap_or(Value::Null);
    let of = bots::shown(input["command"].as_str().or(input["file_path"].as_str()).or(input["url"].as_str()).unwrap_or(""));
    if of.is_empty() { r.tool.clone() } else { format!("{} `{of}`", r.tool) }
}

/// Auto mode's reason, when it names one: `[Unauthorized Access]`.
fn refused_why(reason: &str) -> String {
    let name = reason.strip_prefix('[').and_then(|r| r.split_once(']')).map_or("", |(n, _)| n);
    if name.is_empty() || name == "No rule named" { String::new() } else { format!(" ({name})") }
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

use yh_channels::slack::ts_after;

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
            self.agent_sender = Some(caller.to_string());
            self.send(&thread, text, false, cx);
        }
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::Target;

    #[test]
    fn a_message_that_comes_in_as_a_turn_ends_waits_for_the_next_turns_reply() {
        // Two messages answered by the first turn; a third steered in as it ended, which
        // Claude takes as a turn of its own.
        let mut t = Target { from_chat: true, picked: vec![("m1".into(), "1.1".into()), ("m1".into(), "1.2".into()), ("m2".into(), "1.3".into())], sent: vec!["m1".into(), "m2".into()], ..Default::default() };
        assert_eq!(t.answered(&["m2".into()]), vec!["1.1".to_string(), "1.2".into()]);
        assert!(t.from_chat, "the next turn's reply still goes to the chat");
        assert_eq!(t.answered(&[]), vec!["1.3".to_string()]);
        assert!(!t.from_chat);
        assert!(t.picked.is_empty() && t.sent.is_empty());
    }

    fn asked(ids: &[&str]) -> Target {
        let ids: Vec<String> = ids.iter().map(|s| s.to_string()).collect();
        Target { from_chat: true, sent: ids.clone(), asked: ids, ever_asked: true, ..Default::default() }
    }

    #[test]
    fn only_an_answer_or_a_report_to_someone_who_asked_is_posted() {
        let overheard = Target { from_chat: true, sent: vec!["m1".into()], ..Default::default() };
        assert!(!overheard.speaks(&[]));
        assert!(asked(&["m1"]).speaks(&[]));
        // Overheard and asked in one turn: it answers.
        let mut both = asked(&["m2"]);
        both.sent.insert(0, "m1".into());
        assert!(both.speaks(&[]));
        // The question came too late for this turn: the next one answers it.
        assert!(!both.speaks(&["m2".into()]));
        both.answered(&["m2".into()]);
        assert!(both.speaks(&[]));
        both.answered(&[]);
        assert!(!both.speaks(&[]));
        // A sub-thread's report goes to who asked, once.
        both.report = true;
        assert!(both.speaks(&[]));
        both.answered(&[]);
        assert!(!both.speaks(&[]));
        assert!(!Target { report: true, ..overheard }.speaks(&[]), "nobody asked here");
    }

    #[test]
    fn staying_quiet_never_swallows_a_question_it_hasnt_read() {
        let mut t = asked(&["m1"]);
        t.hush(&[]);
        assert!(!t.speaks(&[]));
        // Another question after that is answered.
        t.asked.push("m2".into());
        assert!(t.speaks(&[]));
        // One still queued when it goes quiet is too.
        let mut t = asked(&["m1", "m2"]);
        t.hush(&["m2".into()]);
        assert!(t.speaks(&[]) && !t.speaks(&["m2".into()]));
        let mut t = Target { report: true, ever_asked: true, ..Default::default() };
        t.hush(&[]);
        assert!(!t.speaks(&[]));
    }
}
