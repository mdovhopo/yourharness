//! The app's server for its clients (the phone app; docs/remote.md, docs/mobile.md): the
//! threads and their rows live, what each thread's run is doing, and actions (send, stop, allow
//! or deny, withdraw, send now), over a WebSocket, in `yh_proto`'s messages. It runs inside
//! YourHarness, off by default (`YH_SERVER`), loopback only, a token required.
//!
//! The thread list comes from the database, as the phone's development server read it: one
//! poller thread looks for changes to it. A watched thread's rows and what runs (working,
//! requests waiting on you, the queue) come from the engine (`yh_engine::Output`), as Claude
//! writes: the engine's snapshot when a client starts watching, told in order with its changes,
//! then each row changed since, whole, at most every `STREAM_EVERY`. Without the engine (a
//! read-only server over a data folder) rows come from the database as it's written. Actions go to the app (`Action`), which takes them as it
//! takes a click. Each connection has a thread of its own, its own read-only connection to the
//! database, and an outbox that holds the newest copy of each thing waiting (`outbox.rs`): a
//! client on a slow link gets what's current, not every stale copy. A client that stops reading
//! or answering is closed (`Keepalive`).
//!
//! The same protocol is served on a Unix socket in the data folder (`serve_local`), for the
//! command line (`yh`, docs/cli.md): only you can open it, so it needs no token, and only its
//! connections may name files on the Mac, add projects or bring the window forward.

pub mod browser;
pub mod deflate;
pub mod zstd_codec;
mod answered;
mod outbox;
pub mod slim;
pub mod diagram;
mod power;
mod files;
pub mod source;
pub use yh_proto as wire;

use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::{Message, WebSocket};

use answered::{Answer, Asking};
use source::Source;
use wire::{FromApp, Live, Project, Thread, ToApp};

/// How often the database is looked at for new rows; the thread list every `LIST_EVERY`th time.
const POLL: Duration = Duration::from_millis(100);
const LIST_EVERY: u32 = 5;
/// With the engine, the list is read again at most this often (when the database changed).
const LIST_AGAIN: Duration = Duration::from_secs(1);
/// The battery is read every `POWER_EVERY`th look: 30 seconds.
const POWER_EVERY: u32 = 300;
/// A thread whose rows changed this recently shows as active (without the engine; with it,
/// active is running).
const ACTIVE_FOR: Duration = Duration::from_secs(4);
/// A thread's list entry goes out at once when it changed, but at most this often when only its
/// count of background jobs did, from one non-zero number to another (jobs starting with none
/// running, or the last ending, go out at once)…
const JOBS_EVERY: Duration = Duration::from_secs(5);
/// …and at most this often when only its `updated_at` did (it's saved as it streams).
const UPDATED_EVERY: Duration = Duration::from_secs(60);
/// How often rows changed by the engine go out: often enough to read as streaming (the phone
/// draws a batch a frame, and each copy of a growing row is the whole row).
const STREAM_EVERY: Duration = Duration::from_millis(100);
/// Rows held per watched thread for streaming: changes to earlier ones are left to `page`.
const MIRROR_ROWS: usize = 600;
const DEFAULT_ROWS: i64 = 160;
const MAX_ROWS: i64 = 1000;

pub mod pairing;
mod pulls;
pub mod tailscale;

/// Where else phones may reach this Mac (its local and tailnet addresses), told in `hello`.
pub type Hosts = Arc<dyn Fn() -> Vec<String> + Send + Sync>;

#[derive(Default)]
pub struct Options {
    /// Required as `?token=` when set (or a paired phone's token, with `pairing`).
    pub token: Option<String>,
    pub name: String,
    /// Phones paired with this Mac: their tokens let them in, and a pairing code pairs one more.
    pub pairing: Option<Arc<pairing::Pairing>>,
    /// Set to stop serving: no more connections, and the open ones close.
    pub stop: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// This Mac's lasting ID, told in `hello`.
    pub mac_id: Option<String>,
    /// Connections from the tailnet are let in only from devices of this Mac's own Tailscale
    /// user (`tailscale whois`).
    pub tailscale: bool,
    /// Only the tailnet (and this Mac itself) may connect, not the local network.
    pub tailscale_only: bool,
    pub hosts: Option<Hosts>,
    /// The app's version, told in `hello`.
    pub version: Option<String>,
    /// When clients are pinged and given up on; `None`: `Keepalive::default()`.
    pub keepalive: Option<Keepalive>,
    /// Tests only: a pause at each step of opening a thread from what's saved, so a turn can
    /// start between them.
    #[doc(hidden)]
    pub open_pause: Option<Duration>,
}

/// When a quiet client is pinged, and when one is given up on (a phone gone without closing:
/// out of coverage, asleep, a route that died). Phones answer pings on their own.
#[derive(Clone, Copy, Debug)]
pub struct Keepalive {
    /// Pinged once nothing came from it for this long.
    pub ping: Duration,
    /// Closed once nothing came from it (not even a pong) and it took nothing it was sent, for
    /// this long.
    pub silent: Duration,
    /// Closed once something waits for it and nothing could be written for this long.
    pub stalled: Duration,
}

impl Default for Keepalive {
    fn default() -> Self {
        Keepalive { ping: Duration::from_secs(20), silent: Duration::from_secs(45), stalled: Duration::from_secs(30) }
    }
}

impl Options {
    fn stopped(&self) -> bool {
        self.stop.as_ref().is_some_and(|s| s.load(std::sync::atomic::Ordering::Relaxed))
    }
}

/// What a client asks of the app: taken on the app's main thread, as a click would be.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// `images`: (media type, bytes); `files`: other files and folders, by path (the command
    /// line's). `timing`: when it reaches a working Claude (`now` wins); none does what the
    /// Mac's setting says.
    Send { thread: String, text: String, now: bool, images: Vec<(String, Vec<u8>)>, files: Vec<PathBuf>, timing: Option<yh_core::claude::Timing> },
    Stop { thread: String },
    /// Protocol 14: the thread's `/loop` ended.
    StopLoop { thread: String },
    Respond { thread: String, request_id: String, allow: bool },
    Withdraw { thread: String, message: String },
    SendNow { thread: String, message: String },
    Answer { thread: String, request_id: String, answers: std::collections::BTreeMap<String, String> },
    SkipQuestion { thread: String, request_id: String },
    ApprovePlan { thread: String, request_id: String, mode: String, feedback: Option<String> },
    KeepPlanning { thread: String, request_id: String, feedback: Option<String> },
    AnswerQuestion { thread: String, request_id: String, accept: bool },
    /// `agent`: the one it runs on (`antigravity`); none is Claude.
    NewThread { project: String, text: Option<String>, model: Option<String>, effort: Option<String>, mode: Option<String>, agent: Option<String>, images: Vec<(String, Vec<u8>)>, files: Vec<PathBuf> },
    /// A folder as a project: the one it is already, or added (the command line's).
    AddProject { path: String },
    /// The window brought forward, on a thread, or on a new thread in a project with a draft and
    /// files waiting in its composer (the command line's).
    Show { thread: Option<String>, project: Option<String>, draft: Option<String>, files: Vec<PathBuf> },
    /// Trigger an automation by id, slug or name (`files` local CLI only).
    TriggerAutomation { name: String, data: Option<String>, files: Vec<String> },
    /// Protocol 12: run an automation right now by ID.
    RunAutomation { automation_id: String, data: Option<String> },
    /// Protocol 12: enable or pause one automation.
    ToggleAutomation { automation_id: String, enabled: bool },
    /// Protocol 12: toggle global Pause All for automations.
    PauseAllAutomations { paused: bool },
    /// Protocol 12: toggle "Do not show threads from automations".
    SetHideAutomationThreads { hide: bool },
    /// Protocol 12: create or update an automation from the phone.
    SaveAutomation { draft: wire::AutomationDraft },
    /// Protocol 12: delete an automation from the phone.
    DeleteAutomation { automation_id: String },
    SetModel { thread: String, model: Option<String> },
    SetEffort { thread: String, effort: Option<String> },
    SetMode { thread: String, mode: String },
    /// A question on the side of `thread`, in its side chat (as `/btw`).
    AskAside { thread: String, text: String },
    Rename { thread: String, title: String },
    Pin { thread: String, on: bool },
    Settle { thread: String, on: bool },
    Delete { thread: String },
    /// A tap, scroll, typing or going somewhere in the thread's browser (protocol 7).
    Browser { thread: String, input: wire::BrowserInput },
}

/// An action and where the app says how it went: the thread it made, or why it couldn't.
pub struct Asked {
    pub action: Action,
    pub reply: flume::Sender<Result<Option<String>, String>>,
}

impl Shared {
    /// The files each reply in `rows` names in `thread`'s folder (protocol 8's links).
    fn link(&self, source: &Source, thread: &str, rows: &mut [wire::Row]) {
        if let Ok(Some(folder)) = source.folder_of(thread) {
            self.folders.link_rows(&folder, rows);
        }
    }

    fn limits(&self) -> ToApp {
        ToApp::Limits { windows: self.limits.lock().unwrap().clone(), subscription: self.subscription.lock().unwrap().clone(), agents: self.agent_limits.lock().unwrap().clone() }
    }

    /// Options with their hash (`list_hash`), which a client sends back to skip them.
    fn options(&self) -> ToApp {
        let mut m = ToApp::Options {
            models: self.models.lock().unwrap().clone(),
            modes: MODES.iter().map(|m| m.to_string()).collect(),
            commands: self.commands.lock().unwrap().clone(),
            agents: self.agents.lock().unwrap().clone(),
            queue_while_working: *self.queue_while_working.lock().unwrap(),
            defaults: self.defaults.lock().unwrap().clone(),
            hash: None,
            command_table: vec![],
            project_commands: Default::default(),
            commands_hash: None,
        };
        let h = hash_of(&m);
        if let ToApp::Options { hash, .. } = &mut m {
            *hash = Some(h);
        }
        m
    }

    fn automations(&self) -> ToApp {
        let (paused_all, hide_threads, automations) = self.automations.lock().unwrap().clone();
        let mut m = ToApp::Automations { paused_all, hide_threads, automations, hash: None };
        let h = hash_of(&m);
        if let ToApp::Automations { hash, .. } = &mut m {
            *hash = Some(h);
        }
        m
    }

    /// The list's hash as it's held now.
    fn list_hash(&self) -> String {
        let listing = self.listing.lock().unwrap();
        list_hash(&listing.0, &listing.1)
    }
}

/// FNV-1a over bytes, as hex: a hash a client keeps and sends back, never makes itself.
fn fnv_hex(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h = (h ^ *b as u64).wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

fn hash_of(message: &ToApp) -> String {
    fnv_hex(serde_json::to_string(message).expect("messages serialize").as_bytes())
}

/// The list's hash (`list_hash`): projects, and what doesn't change as threads work (not when
/// they were last saved, running, waiting, jobs, their loop, active), in ID order, since the
/// phone orders the list itself. Every change to what it covers goes out at once
/// (`tell_threads`), so a client's last hash is of what it holds.
fn list_hash(projects: &[Project], threads: &[Thread]) -> String {
    let mut stable: Vec<serde_json::Value> = threads
        .iter()
        .map(|t| serde_json::json!([t.id, t.project_id, t.title, t.created_at, t.pinned, t.settled, t.settled_at, t.model, t.effort, t.agent, t.automation_id, t.parent_id]))
        .collect();
    stable.sort_by(|a, b| a[0].as_str().cmp(&b[0].as_str()));
    fnv_hex(serde_json::to_string(&serde_json::json!([projects, stable])).expect("lists serialize").as_bytes())
}

/// A list a client may hold (`threads_delta`): its hash, its projects' hash, and each thread's
/// stable fields' hash by ID.
struct ListVersion {
    hash: String,
    projects: String,
    threads: HashMap<String, String>,
}

/// How many lists back a client's copy can be brought up to date from.
const LIST_HISTORY: usize = 64;

/// A thread's fields that `list_hash` covers, hashed.
fn stable_hash(t: &Thread) -> String {
    fnv_hex(serde_json::json!([t.id, t.project_id, t.title, t.created_at, t.pinned, t.settled, t.settled_at, t.model, t.effort, t.agent, t.automation_id, t.parent_id]).to_string().as_bytes())
}

/// Keeps the list as it is now among those a client may hold, when it moved.
fn remember_list(shared: &Shared, projects: &[Project], threads: &[Thread]) {
    let hash = list_hash(projects, threads);
    let mut history = shared.list_history.lock().unwrap();
    if history.back().is_some_and(|v| v.hash == hash) {
        return;
    }
    let projects = fnv_hex(serde_json::to_string(projects).expect("projects serialize").as_bytes());
    history.push_back(ListVersion { hash, projects, threads: threads.iter().map(|t| (t.id.clone(), stable_hash(t))).collect() });
    while history.len() > LIST_HISTORY {
        history.pop_front();
    }
}

/// The list as what changed since the one a client holds (`threads_delta`), when that one is
/// among the recent ones and the projects are the same; else None (it goes whole).
fn list_delta(shared: &Shared, held: &str, projects: &[Project], threads: &[Thread], hash: &str) -> Option<ToApp> {
    let history = shared.list_history.lock().unwrap();
    let before = history.iter().find(|v| v.hash == held)?;
    if before.projects != fnv_hex(serde_json::to_string(projects).expect("projects serialize").as_bytes()) {
        return None;
    }
    let upserted: Vec<Thread> = threads.iter().filter(|t| before.threads.get(&t.id) != Some(&stable_hash(t))).cloned().collect();
    let removed: Vec<String> = before.threads.keys().filter(|id| !threads.iter().any(|t| &t.id == *id)).cloned().collect();
    Some(ToApp::ThreadsDelta { upserted, removed, live: threads.iter().filter_map(thread_live).collect(), hash: hash.to_string() })
}

/// What's working in a thread, for `threads_same`; `None` when nothing is.
fn thread_live(t: &Thread) -> Option<wire::ThreadLive> {
    (t.active || t.running || t.waiting || t.jobs > 0 || t.wake_loop.is_some()).then(|| wire::ThreadLive { id: t.id.clone(), active: t.active, running: t.running, waiting: t.waiting, jobs: t.jobs, wake_loop: t.wake_loop.clone(), updated_at: None })
}

/// The permission modes a project can have, as the Mac's picker lists them.
pub const MODES: &[&str] = &["auto", "ask", "acceptEdits", "plan", "bypass"];

/// Where the server meets the app: the engine (what it says of every thread, its snapshots),
/// and where actions go. Without them it serves only what's saved, as the development server
/// did.
pub struct Links {
    pub engine: yh_engine::EngineHandle,
    pub actions: flume::Sender<Asked>,
    /// Where threads' browsers are streamed from (protocol 7); None: they aren't.
    pub browser: Option<Arc<browser::Hub>>,
    /// The Mac's voice model, for what's said on the phone (protocol 9); None: there's none.
    pub voice: Option<Arc<dyn Voice>>,
}

/// The Mac's voice input, as the phone borrows it.
pub trait Voice: Send + Sync {
    /// The text of `audio` (16 kHz mono), `glossary` the words to expect; blocks until it's
    /// written out (a second or two), or says why it can't be (no model picked on the Mac).
    fn transcribe(&self, audio: Vec<f32>, glossary: String) -> Result<String, String>;
}

/// The longest recording a phone may send: ten minutes, as on the Mac.
const MAX_AUDIO_SAMPLES: usize = 16_000 * 600;

/// A row as the wire carries it, its text and tool output trimmed. Made from the row as held,
/// taking only what goes out: it runs for every streamed copy (no saved row, no sub-agent record
/// encoded, no whole output copied).
pub fn wire_row(r: &yh_core::thread_run::TranscriptRow, rev: i64) -> wire::Row {
    use yh_core::library::Kind;
    let d = &r.data;
    let trimmed = |s: &str, limit: usize| match s.char_indices().nth(limit) {
        Some((at, _)) => s[..at].to_string(),
        None => s.to_string(),
    };
    wire::Row {
        seq: r.seq as i64,
        rev,
        id: d.id.clone(),
        kind: yh_core::thread_run::kind_name(d.kind).into(),
        text: d.text.clone(),
        tool_name: d.tool_name.clone(),
        tool_input: d.tool_input.as_deref().map(|s| trimmed(s, wire::INPUT_LIMIT)),
        tool_result: d.tool_result.as_deref().map(|s| trimmed(s, wire::RESULT_LIMIT)),
        tool_result_length: d.tool_result.as_ref().map(|t| d.result_len.max(t.chars().count()) as i64),
        tool_is_error: (d.kind == Kind::Tool && d.tool_result.is_some()).then_some(d.is_error),
        notice_style: (d.kind == Kind::Notice && d.is_error).then(|| "error".into()),
        date: r.date,
        turn_ended_at: d.turn_ended_at,
        attachments: d.attachments.clone(),
        changed_files: d.changed_files.clone().unwrap_or_default(),
        subagent: r.sub.as_ref().map(|sub| subagent_info(sub, d.tool_input.as_deref())),
        files: vec![],
        slim: false,
        text_length: None,
    }
}

/// A live sub-agent run as its card shows it; what it was asked comes from its call's input.
fn subagent_info(sub: &yh_core::thread_run::Subagent, input: Option<&str>) -> wire::SubagentInfo {
    let input: serde_json::Value = input.and_then(|i| serde_json::from_str(i).ok()).unwrap_or_default();
    wire::SubagentInfo {
        description: sub.description.clone(),
        status: sub.status.clone(),
        agent_type: input["subagent_type"].as_str().map(str::to_string),
        model: sub.model.clone().or_else(|| input["model"].as_str().map(str::to_string)),
        tool_uses: sub.tool_uses.or((sub.steps > 0).then_some(sub.steps as u64)),
        tokens: sub.tokens,
        duration_ms: sub.duration_ms,
        activity: sub.activity.clone(),
        background: input["run_in_background"] == true,
    }
}

/// A sub-agent's run for its sheet: from what it is now (live) or as it was saved. `from`
/// (`subagent_from`): only the steps from that one on, and where they start; one older than the
/// steps kept gets all of them.
fn subagent_run(sub: &yh_core::thread_run::Subagent, input: Option<&str>, from: Option<i64>) -> (wire::SubagentRun, Option<i64>) {
    let base = sub.logged.saturating_sub(sub.log.len());
    let first = from.map(|f| (f.max(0) as usize).clamp(base, base + sub.log.len()));
    // Asked from step 0 (or not from a step): it holds nothing yet, prompt included.
    let prompt = if from.is_some_and(|f| f > 0) {
        None
    } else {
        input.and_then(|i| serde_json::from_str::<serde_json::Value>(i).ok()).and_then(|v| v["prompt"].as_str().map(str::to_string))
    };
    let run = wire::SubagentRun {
        info: subagent_info(sub, input),
        prompt,
        steps: sub.log[first.map_or(0, |f| f - base)..]
            .iter()
            .map(|s| wire::SubagentStep { tool: s.tool.clone(), text: wire::trim(s.text.clone(), wire::INPUT_LIMIT), result: s.result.clone().map(|r| wire::trim(r, wire::RESULT_LIMIT)), is_error: s.is_error })
            .collect(),
        report: sub.report.clone(),
    };
    (run, first.map(|f| f as i64))
}

/// A picture scaled down to `width` pixels wide as JPEG, when it's wider and that's smaller; none
/// when it isn't (or can't be read here: HEIC goes as it is).
fn fitted(bytes: &[u8], width: u32) -> Option<Vec<u8>> {
    let img = image::load_from_memory(bytes).ok()?;
    if img.width() <= width.max(64) {
        return None;
    }
    let small = img.resize(width.max(64), u32::MAX, image::imageops::FilterType::Triangle);
    let mut jpeg = vec![];
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut std::io::Cursor::new(&mut jpeg), 80).encode_image(&small.to_rgb8()).ok()?;
    (jpeg.len() < bytes.len()).then_some(jpeg)
}

/// Claude's `show_media` tool (the app's `harness` server): its pictures are the row's.
const MEDIA_TOOL: &str = "mcp__harness__show_media";
const PICTURE_TYPES: &[(&str, &str)] = &[("png", "image/png"), ("jpg", "image/jpeg"), ("jpeg", "image/jpeg"), ("gif", "image/gif"), ("webp", "image/webp"), ("heic", "image/heic")];
const MAX_PICTURE: u64 = 20 * 1024 * 1024;
/// The biggest diff sent to a client: a file's patch past this is "too big to show here".
const MAX_PATCH: usize = 2 * 1024 * 1024;

fn picture_type(name: &str) -> Option<&'static str> {
    let ext = name.rsplit('.').next()?.to_lowercase();
    PICTURE_TYPES.iter().find(|(e, _)| *e == ext).map(|(_, t)| *t)
}

/// A row's pictures, in order, as files on the Mac: your attachments (pictures kept in the
/// app's attachments folder, by name) or what Claude showed you (`show_media`'s paths). Only
/// pictures, and only what the row names: nothing else on the Mac can be asked for.
pub fn pictures(data_dir: &std::path::Path, kind: &str, tool: Option<&str>, input: Option<&str>, attachments: &[String]) -> Vec<std::path::PathBuf> {
    match kind {
        "user" => attachments
            .iter()
            .filter(|n| picture_type(n).is_some() && !n.contains('/') && !n.contains(".."))
            .map(|n| yh_core::attachments::path(data_dir, n))
            .collect(),
        "tool" if tool == Some(MEDIA_TOOL) => {
            let v: serde_json::Value = input.and_then(|i| serde_json::from_str(i).ok()).unwrap_or_default();
            let mut paths: Vec<String> = v["paths"].as_array().map(|a| a.iter().filter_map(|p| p.as_str().map(str::to_string)).collect()).unwrap_or_default();
            if let Some(p) = v["path"].as_str() {
                paths.push(p.to_string());
            }
            paths.into_iter().filter(|p| picture_type(p).is_some()).map(std::path::PathBuf::from).collect()
        }
        _ => vec![],
    }
}

/// A watched thread's newest rows as the engine told them, for streaming whole rows.
#[derive(Default, Clone)]
struct Mirror {
    rows: std::collections::BTreeMap<usize, yh_core::thread_run::TranscriptRow>,
    count: usize,
    /// Made empty for a thread opened from what's saved (`open_saved`): it holds only what the
    /// engine told since, so a change to a row it lacks asks the engine for a snapshot.
    partial: bool,
}

/// A thread the engine told of this recently isn't opened from what's saved: its last rows may
/// not be written yet.
const QUIET: Duration = Duration::from_secs(5);

/// A thread's live state as the wire says it.
pub fn live_of(s: &yh_core::thread_run::LiveState) -> Live {
    Live {
        running: s.running,
        activity: s.activity.clone(),
        requests: s.permissions.iter().map(|p| wire::Request { id: p.id.clone(), tool: p.tool.clone(), description: p.description.clone(), input: wire::trim(p.input.clone(), wire::INPUT_LIMIT) }).collect(),
        questions: s.elicitations.iter().map(|e| wire::Question { id: e.id.clone(), server: e.server.clone(), message: e.message.clone(), mode: e.mode.clone(), url: e.url.clone() }).collect(),
        queue: s.queue.iter().map(|q| wire::Queued { id: q.id.clone(), text: q.text.clone() }).collect(),
        jobs: jobs_of(&s.jobs),
        context_tokens: s.composer.context_tokens,
        context_window: s.composer.context_window,
        wake_loop: s.wake_loop.as_ref().map(loop_of),
    }
}

/// A thread's `/loop` as the wire says it: when it runs next, whole seconds so it changes only
/// when the loop does.
fn loop_of(l: &yh_core::wake::Loop) -> wire::LoopInfo {
    let now = yh_core::library::now_ms() / 1000.0;
    wire::LoopInfo { next_at: l.next_run(now).map(f64::round), detail: l.detail() }
}

/// What runs in a thread, as the wire says it: the Mac's strip above the composer.
fn jobs_of(jobs: &yh_core::jobs::Jobs) -> Vec<wire::Job> {
    if !jobs.any_running() {
        return vec![];
    }
    let job = |j: &yh_core::jobs::Job| wire::Job {
        id: j.id.clone(),
        kind: if j.agent { "agent" } else if j.watch { "watch" } else { "command" }.into(),
        description: j.description.clone(),
        background: j.background,
        started_at: j.started_at.round(),
        last_line: j.last_line.clone(),
        agent: j.owner_task.clone().filter(|_| jobs.in_agent(j)),
    };
    jobs.agents.iter().chain(&jobs.running).map(job).collect()
}

/// Commands and sub-agents running in the background, for the list.
fn background_of(l: &Live) -> u32 {
    l.jobs.iter().filter(|j| j.background && j.agent.is_none()).count() as u32
}

struct Client {
    outbox: Arc<outbox::Outbox>,
    app: bool,
    /// The threads it watches: one, and a side chat beside it (`side:<thread>`); each with
    /// whether its snapshot was sent, so changes go to it from now on.
    watching: Vec<(String, bool)>,
    /// The thread's browser it watches (protocol 7), and how far its pictures got.
    browser: Option<browser::Watch>,
    /// The browser summaries sent for the threads it has open.
    summaries: HashMap<String, wire::BrowserSummary>,
    /// A reply that only grew goes to it as the text added (protocol 16, `patches`).
    patches: bool,
    /// What's working in threads goes to it as `threads_live` (`threads_live`).
    threads_live: bool,
    /// Whole lists go to it with few settled threads (`settled_later`).
    settled_later: bool,
}

impl Client {
    fn watches(&self, thread: &str) -> bool {
        self.watching.iter().any(|(t, _)| t == thread)
    }

    fn ready_for(&self, thread: &str) -> bool {
        self.watching.iter().any(|(t, ready)| t == thread && *ready)
    }

    /// Starts watching a thread: a side chat replaces the side chat watched, any other thread
    /// the other one.
    fn watch(&mut self, thread: &str, ready: bool) {
        let side = |t: &str| t.starts_with(yh_engine::ids::SIDE);
        for (t, _) in self.watching.iter().filter(|(t, _)| side(t) == side(thread) && t != thread) {
            self.outbox.forget(t);
        }
        self.watching.retain(|(t, _)| side(t) != side(thread));
        self.watching.push((thread.to_string(), ready));
    }
}

#[derive(Default)]
struct Shared {
    clients: Mutex<HashMap<u64, Client>>,
    listing: Mutex<(Vec<Project>, Vec<Thread>)>,
    /// The lists clients may hold (`threads_delta`): each recent `list_hash`, with its projects'
    /// and each thread's stable fields' hashes, newest last.
    list_history: Mutex<std::collections::VecDeque<ListVersion>>,
    /// Phones' zstd streams from connections that ended, to take up again (`zstd_codec::Parking`).
    zstd_parked: zstd_codec::Parking,
    /// Each thread's live state, as the engine last said it.
    live: Mutex<HashMap<String, Live>>,
    /// When the engine last told of each thread (its state or rows changed).
    told_at: Mutex<HashMap<String, Instant>>,
    /// The engine has told this server of every thread it holds (`Output::Subscribed`): one it
    /// hasn't told of isn't running.
    seeded: std::sync::atomic::AtomicBool,
    open_pause: Option<Duration>,
    /// How many times the poller read the list and settings again (tests).
    listings: std::sync::atomic::AtomicUsize,
    /// The models to choose from and each project's slash commands, as last read.
    models: Mutex<Vec<wire::ModelOption>>,
    commands: Mutex<std::collections::BTreeMap<String, Vec<wire::SlashCommand>>>,
    /// The other agents new threads can run on, with their models (protocol 11).
    agents: Mutex<Vec<wire::AgentOption>>,
    /// Sending while Claude works queues (the Mac's setting; protocol 15).
    queue_while_working: Mutex<bool>,
    /// What new threads start with (the Mac's Settings; protocol 17).
    defaults: Mutex<wire::NewThreadDefaults>,
    /// Usage limits as last heard (from the engine, or as saved).
    limits: Mutex<Vec<wire::LimitWindow>>,
    /// Other agents' limits, as saved (protocol 11).
    agent_limits: Mutex<Vec<wire::AgentLimits>>,
    /// The subscription they belong to, as the Mac last checked.
    subscription: Mutex<Option<wire::Subscription>>,
    /// The Mac's battery as last read (every 30 seconds); `None` without one.
    power: Mutex<Option<wire::Power>>,
    /// Automations and their global pause / hide-threads flags (protocol 12).
    automations: Mutex<(bool, bool, Vec<wire::AutomationInfo>)>,
    /// Thread folders' files (for `@`, Go to File and links in replies), kept 30 seconds.
    folders: Arc<files::Folders>,
    /// The last files the phone read, for paging through them.
    reads: files::Reads,
    /// Each project's PRs as last read, for a minute.
    pulls: Mutex<HashMap<String, (Instant, ToApp)>>,
    /// Each PR's files and diffs as last read (`pull_files`), for `pull_patch`: ten minutes.
    pull_files: Mutex<HashMap<String, (Instant, Arc<Vec<pulls::FileDiff>>)>>,
    actions: Option<flume::Sender<Asked>>,
    /// The actions clients asked for lately, so one sent again isn't done again.
    answered: Arc<answered::Answered>,
    engine: Option<yh_engine::EngineHandle>,
    /// Each watched thread's newest rows as the engine told them.
    mirrors: Mutex<HashMap<String, Mirror>>,
    /// Each thread's list entry as app subscribers last had it, and when it went out on its own
    /// (`None`: only in a whole list).
    told: Mutex<HashMap<String, (Thread, Option<Instant>)>>,
    /// The data folder: where your attachments are.
    data_dir: PathBuf,
    /// The `rev` streamed rows take: above anything saved, so a client keeps the newest copy.
    rev: std::sync::atomic::AtomicI64,
    /// Threads' browsers, streamed to clients that watch one; and where this server's client
    /// keys start among the hub's.
    hub: Option<Arc<browser::Hub>>,
    hub_base: u64,
    voice: Option<Arc<dyn Voice>>,
    /// Where this server's client IDs start (`server_base`): the engine's snapshots go to every
    /// server, tagged with the ID of the client that asked.
    base: u64,
}

/// The low bits of a client's ID count its server's connections; the high ones name the server.
const CLIENT_BITS: u64 = 0xFFFF_FFFF;

/// Where the next server's client IDs start, so two servers in one app (the phones' and the
/// command line's) never share one.
fn server_base() -> u64 {
    static SERVERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    (SERVERS.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1) << 32
}

/// A client's number among its server's connections, for the log.
fn short(id: u64) -> u64 {
    id & CLIENT_BITS
}

impl Shared {
    /// A client's key among the browser hub's.
    fn hub_key(&self, id: u64) -> u64 {
        self.hub_base + short(id)
    }

    /// Queues `messages` for one client, after `then` changes what it's sent from now on.
    fn send_to(&self, id: u64, messages: &[ToApp], then: impl FnOnce(&mut Client)) {
        let mut clients = self.clients.lock().unwrap();
        let Some(c) = clients.get_mut(&id) else { return };
        for m in messages {
            c.outbox.push(m, || serde_json::to_string(m).expect("messages serialize"));
        }
        then(c);
    }

    /// Queues `message` for the clients `wants` picks, in place of what it makes stale. Written
    /// out once, and only when someone wants it; rows are kept as rows, the newest of each.
    fn send(&self, message: &ToApp, wants: impl Fn(&Client) -> bool) {
        let mut text: Option<String> = None;
        for c in self.clients.lock().unwrap().values().filter(|c| wants(c)) {
            match message {
                ToApp::RowsChanged { thread, count, rows } => c.outbox.push_rows(thread, *count, rows),
                _ => c.outbox.push(message, || text.get_or_insert_with(|| serde_json::to_string(message).expect("messages serialize")).clone()),
            }
        }
    }
}

/// macOS's `TCP_NOTSENT_LOWAT` (netinet/tcp.h; not in the libc crate), and the most unsent data
/// a phone's socket holds before it reads as full.
const TCP_NOTSENT_LOWAT: libc::c_int = 0x201;
const NOT_SENT_LOW: libc::c_int = 16 * 1024;

/// A connection: over TCP (phones, the network) or the local socket (the command line).
trait Stream: Read + Write + AsRawFd + Send + 'static {
    fn set_nonblocking(&self, on: bool) -> std::io::Result<()>;
    /// Where it comes from; `None` for the local socket.
    fn peer_ip(&self) -> Option<IpAddr>;
    fn peer(&self) -> String;
    fn tune(&self) {}
}

impl Stream for TcpStream {
    fn set_nonblocking(&self, on: bool) -> std::io::Result<()> {
        TcpStream::set_nonblocking(self, on)
    }
    fn peer_ip(&self) -> Option<IpAddr> {
        self.peer_addr().ok().map(|a| a.ip())
    }
    fn peer(&self) -> String {
        self.peer_addr().map(|a| a.to_string()).unwrap_or_default()
    }
    fn tune(&self) {
        self.set_nodelay(true).ok();
        // The system's own check of a connection gone quiet, under the keepalive pings.
        let on: libc::c_int = 1;
        unsafe { libc::setsockopt(self.as_raw_fd(), libc::SOL_SOCKET, libc::SO_KEEPALIVE, &on as *const _ as *const libc::c_void, std::mem::size_of_val(&on) as libc::socklen_t) };
        // Little that's not sent yet sits in the system's buffer, where nothing can replace it
        // with a newer copy: what waits stays in the outbox, which can.
        let low: libc::c_int = NOT_SENT_LOW;
        unsafe { libc::setsockopt(self.as_raw_fd(), libc::IPPROTO_TCP, TCP_NOTSENT_LOWAT, &low as *const _ as *const libc::c_void, std::mem::size_of_val(&low) as libc::socklen_t) };
    }
}

impl Stream for UnixStream {
    fn set_nonblocking(&self, on: bool) -> std::io::Result<()> {
        UnixStream::set_nonblocking(self, on)
    }
    fn peer_ip(&self) -> Option<IpAddr> {
        None
    }
    fn peer(&self) -> String {
        "the local socket".into()
    }
}

/// Serves `directory` on `listener` until the process ends.
pub fn serve(listener: TcpListener, directory: PathBuf, options: Options, links: Option<Links>) -> Result<(), String> {
    let (shared, options) = start(directory.clone(), options, links)?;
    let mut next = 0u64;
    // Not blocking, so a stop is seen within a moment.
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    loop {
        if options.stopped() {
            return Ok(());
        }
        let stream = match listener.accept() {
            Ok((s, _)) => s,
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            Err(_) => continue,
        };
        if stream.set_nonblocking(false).is_err() {
            continue;
        }
        next += 1;
        spawn_connection(shared.base + next, stream, &shared, &options, &directory, false);
    }
}

/// Serves `directory` on the local socket `listener` (the command line) until the process
/// ends. Nothing is read or followed until the first connection comes: an app nobody drives
/// from the command line pays for none of it.
pub fn serve_local(listener: UnixListener, directory: PathBuf, options: Options, links: Option<Links>) -> Result<(), String> {
    let mut pending = Some((options, links));
    let mut started: Option<(Arc<Shared>, Arc<Options>)> = None;
    let mut next = 0u64;
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        if started.is_none() {
            let (options, links) = pending.take().expect("started once");
            started = Some(start(directory.clone(), options, links)?);
        }
        let (shared, options) = started.as_ref().expect("started");
        if options.stopped() {
            return Ok(());
        }
        next += 1;
        spawn_connection(shared.base + next, stream, shared, options, &directory, true);
    }
    Ok(())
}

fn spawn_connection<S: Stream>(id: u64, stream: S, shared: &Arc<Shared>, options: &Arc<Options>, directory: &Path, local: bool) {
    let (shared, options, directory) = (shared.clone(), options.clone(), directory.to_path_buf());
    let _ = std::thread::Builder::new().name(format!("client {}", short(id))).spawn(move || {
        if let Err(e) = connection(id, stream, &shared, &options, &directory, local) {
            eprintln!("client {}: {e}", short(id));
        }
        shared.clients.lock().unwrap().remove(&id);
        if let Some(hub) = &shared.hub {
            hub.unwatch(shared.hub_key(id));
        }
    });
}

/// What every connection shares, and the threads that keep it current.
fn start(directory: PathBuf, options: Options, links: Option<Links>) -> Result<(Arc<Shared>, Arc<Options>), String> {
    let (engine, actions, hub, voice) = match links {
        Some(l) => (Some(l.engine), Some(l.actions), l.browser, l.voice),
        None => (None, None, None, None),
    };
    // Subscribed before anyone connects, so no change is missed.
    let told = engine.as_ref().map(|e| e.subscribe());
    let browsers = hub.as_ref().map(|h| h.subscribe());
    let hub_base = hub.as_ref().map_or(0, |h| h.base());
    // A server that only reads takes no actions, and writes nothing.
    let answered = actions.as_ref().map(|_| answered::Answered::at(&directory)).unwrap_or_default();
    let shared = Arc::new(Shared { actions, answered, engine, data_dir: directory.clone(), hub, hub_base, voice, base: server_base(), open_pause: options.open_pause, ..Default::default() });
    // What the engine holds, before anyone connects: which threads may be opened from what's
    // saved. Nobody's connected yet, so nothing else it says is lost.
    if let Some(told) = &told {
        let until = Instant::now() + Duration::from_secs(2);
        while let Ok(output) = told.recv_timeout(until.saturating_duration_since(Instant::now())) {
            match &*output {
                yh_engine::Output::Thread(u) => {
                    shared.told_at.lock().unwrap().insert(u.thread.clone(), Instant::now());
                    shared.live.lock().unwrap().insert(u.thread.clone(), live_of(&u.live));
                }
                yh_engine::Output::Subscribed => {
                    shared.seeded.store(true, std::sync::atomic::Ordering::SeqCst);
                    break;
                }
                _ => {}
            }
        }
    }
    let source = Source::open(&directory)?;
    shared.rev.store(source.max_rev().unwrap_or(0), std::sync::atomic::Ordering::SeqCst);
    // The list is read before anyone connects, so the first `threads` is never empty.
    refresh_listing(&source, &shared, &HashMap::new(), true);
    *shared.power.lock().unwrap() = power::read();
    let options = Arc::new(options);
    std::thread::Builder::new()
        .name("poller".into())
        .spawn({
            let shared = shared.clone();
            let options = options.clone();
            move || poll(source, &shared, &options)
        })
        .map_err(|e| e.to_string())?;
    if let Some(told) = told {
        let source = Source::open(&directory)?;
        std::thread::Builder::new()
            .name("live".into())
            .spawn({
                let shared = shared.clone();
                let options = options.clone();
                move || follow(told, &shared, &source, &options)
            })
            .map_err(|e| e.to_string())?;
    }
    if let Some(changed) = browsers {
        std::thread::Builder::new()
            .name("browsers".into())
            .spawn({
                let shared = shared.clone();
                let options = options.clone();
                move || stream_browsers(changed, &shared, &options)
            })
            .map_err(|e| e.to_string())?;
    }
    Ok((shared, options))
}

/// Threads' browsers to the clients watching them, as the app hands in new pictures and tabs;
/// once a second regardless, for a frame whose ack never came.
fn stream_browsers(changed: flume::Receiver<String>, shared: &Shared, options: &Options) {
    loop {
        if options.stopped() {
            return;
        }
        let threads: std::collections::HashSet<String> = match changed.recv_timeout(Duration::from_secs(1)) {
            Ok(first) => std::iter::once(first).chain(changed.try_iter()).collect(),
            Err(flume::RecvTimeoutError::Timeout) => Default::default(),
            Err(flume::RecvTimeoutError::Disconnected) => return,
        };
        let ids: Vec<u64> = shared.clients.lock().unwrap().iter().filter(|(_, c)| c.browser.as_ref().is_some_and(|w| threads.is_empty() || threads.contains(&w.thread))).map(|(id, _)| *id).collect();
        for id in ids {
            push_browser(shared, id);
        }
        let ids: Vec<u64> = shared.clients.lock().unwrap().iter().filter(|(_, c)| c.watching.iter().any(|(t, _)| threads.contains(t))).map(|(id, _)| *id).collect();
        for id in ids {
            push_summaries(shared, id);
        }
    }
}

/// The browser summaries of the threads a client has open, where they changed since it was told.
fn push_summaries(shared: &Shared, id: u64) {
    let Some(hub) = &shared.hub else { return };
    let mut clients = shared.clients.lock().unwrap();
    let Some(c) = clients.get_mut(&id) else { return };
    let open: Vec<String> = c.watching.iter().map(|(t, _)| t.clone()).filter(|t| !t.starts_with(yh_engine::ids::SIDE)).collect();
    c.summaries.retain(|t, _| open.contains(t));
    for thread in open {
        let summary = hub.summary(&thread);
        if c.summaries.get(&thread).cloned().unwrap_or_default() != summary {
            let m = ToApp::BrowserSummary { thread: thread.clone(), summary: summary.clone() };
            c.outbox.push(&m, || serde_json::to_string(&m).expect("messages serialize"));
            c.summaries.insert(thread, summary);
        }
    }
}

/// What a client watching a browser hasn't had yet: its tabs when they changed, and the newest
/// picture once the last is drawn.
fn push_browser(shared: &Shared, id: u64) {
    let Some(hub) = &shared.hub else { return };
    let mut clients = shared.clients.lock().unwrap();
    let Some(c) = clients.get_mut(&id) else { return };
    let Some(w) = c.browser.as_mut() else { return };
    if let Some(state) = hub.state(&w.thread).filter(|s| w.state.as_ref() != Some(s)) {
        let m = ToApp::Browser { thread: w.thread.clone(), state: state.clone() };
        c.outbox.push(&m, || serde_json::to_string(&m).expect("messages serialize"));
        w.state = Some(state);
    }
    if let Some(frame) = hub.frame(&w.thread).filter(|f| w.due(f)) {
        c.outbox.push_frame((*frame.text).clone());
        (w.sent, w.sent_at) = (frame.seq, Some(Instant::now()));
    }
}

/// What the engine says: snapshots to the clients that asked, each watched thread's rows as they
/// change (gathered, then sent whole at most every `STREAM_EVERY`), a thread's live state to the
/// clients watching it, and the thread list's `running` and `waiting` when those change.
fn follow(told: flume::Receiver<Arc<yh_engine::Output>>, shared: &Shared, source: &Source, options: &Options) {
    let mut changed: HashMap<String, std::collections::BTreeSet<usize>> = HashMap::new();
    // Per thread, the rows whose only change this tick was text added (a reply streaming).
    let mut grown: HashMap<String, HashMap<usize, Growth>> = HashMap::new();
    let mut sent_at = Instant::now();
    // Threads opened from what's saved whose mirror missed a row: asked of the engine, until its
    // snapshot comes.
    let mut resyncing: std::collections::HashSet<String> = Default::default();
    loop {
        if options.stopped() {
            return;
        }
        let first = match told.recv_timeout(STREAM_EVERY) {
            Ok(o) => Some(o),
            Err(flume::RecvTimeoutError::Timeout) => None,
            Err(flume::RecvTimeoutError::Disconnected) => return,
        };
        for output in first.into_iter().chain(told.try_iter()) {
            match &*output {
                yh_engine::Output::Thread(u) => {
                    for e in &u.events {
                        if let yh_core::claude::Event::Limits(info) = e {
                            let windows = source::limit_windows(info);
                            let mut held = shared.limits.lock().unwrap();
                            if !windows.is_empty() && *held != windows {
                                *held = windows;
                                drop(held);
                                shared.send(&shared.limits(), |c| c.app);
                            }
                        }
                    }
                    shared.told_at.lock().unwrap().insert(u.thread.clone(), Instant::now());
                    let mut missed = false;
                    if let Some(m) = shared.mirrors.lock().unwrap().get_mut(&u.thread) {
                        let seqs = changed.entry(u.thread.clone()).or_default();
                        let growth = grown.entry(u.thread.clone()).or_default();
                        // Copied only here, for a thread someone watches.
                        for change in u.changes.iter().cloned() {
                            note_growth(m, &change, growth);
                            missed |= !apply(m, change, seqs) && m.partial;
                        }
                        m.count = u.live.total.unwrap_or(m.count).max(m.count);
                        while m.rows.len() > MIRROR_ROWS {
                            m.rows.pop_first();
                        }
                    }
                    // A thread opened from what's saved changed in a row it doesn't hold: its
                    // watchers get the engine's snapshot instead.
                    if missed && resyncing.insert(u.thread.clone()) {
                        resync(shared, &u.thread);
                    }
                    tell_live(shared, &u.thread, live_of(&u.live));
                }
                yh_engine::Output::Snapshot { thread, tag, first_seq, count, rows, live } => {
                    let (thread, tag, first_seq, count) = (thread.clone(), *tag, *first_seq, *count);
                    resyncing.remove(&thread);
                    // Another server's client asked, or this one has moved on to another thread.
                    if tag & !CLIENT_BITS != shared.base || !shared.clients.lock().unwrap().get(&tag).is_some_and(|c| c.watches(&thread)) {
                        continue;
                    }
                    // Above anything saved by now, so what streams after it wins.
                    let rev = shared.rev.fetch_max(source.max_rev().unwrap_or(0), std::sync::atomic::Ordering::SeqCst).max(source.max_rev().unwrap_or(0));
                    let mut wire_rows: Vec<wire::Row> = rows.iter().map(|r| wire_row(r, rev)).collect();
                    shared.link(source, &thread, &mut wire_rows);
                    shared.mirrors.lock().unwrap().insert(thread.clone(), Mirror { rows: rows.iter().map(|r| (r.seq, r.clone())).collect(), count, partial: false });
                    // The engine may hold rows not saved yet: no `saved_rev`, so the client resumes as before.
                    let snapshot = ToApp::Snapshot { thread: thread.clone(), first_seq: first_seq as i64, count: count as i64, rows: wire_rows, saved_rev: None };
                    let live = live_of(live);
                    shared.live.lock().unwrap().insert(thread.clone(), live.clone());
                    shared.send_to(tag, &[snapshot, ToApp::Live { thread: thread.clone(), live }], |c| {
                        if let Some(w) = c.watching.iter_mut().find(|(t, _)| *t == thread) {
                            w.1 = true;
                        }
                    });
                }
                _ => {}
            }
        }
        if sent_at.elapsed() < STREAM_EVERY {
            continue;
        }
        sent_at = Instant::now();
        for (thread, seqs) in changed.drain() {
            let growth = grown.remove(&thread).unwrap_or_default();
            // Made under the lock, from the rows as held: nothing of the mirror copied.
            let (count, mut rows, ended) = {
                let mirrors = shared.mirrors.lock().unwrap();
                let Some(m) = mirrors.get(&thread) else { continue };
                let mut ended = vec![];
                let rows: Vec<wire::Row> = seqs
                    .iter()
                    .filter_map(|seq| m.rows.get(seq))
                    .enumerate()
                    .map(|(i, r)| {
                        if !r.live {
                            ended.push(i);
                        }
                        wire_row(r, shared.rev.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1)
                    })
                    .collect();
                (m.count, rows, ended)
            };
            // For clients that take them (`patches`): a reply that only grew as what it grew by.
            let patches: Vec<wire::RowPatch> = rows
                .iter()
                .filter_map(|r| growth.get(&(r.seq as usize)).filter(|g| g.only_text).map(|g| wire::RowPatch { seq: r.seq, rev: r.rev, at: g.at as i64, text: g.text.clone() }))
                .collect();
            if rows.is_empty() {
                continue;
            }
            // The files a reply names are linked once it's written, not in every copy as it grows.
            if !ended.is_empty() {
                let mut done: Vec<wire::Row> = ended.iter().map(|&i| std::mem::take(&mut rows[i])).collect();
                shared.link(source, &thread, &mut done);
                for (&i, r) in ended.iter().zip(done) {
                    rows[i] = r;
                }
            }
            if !patches.is_empty() {
                let whole: Vec<wire::Row> = rows.iter().filter(|r| !patches.iter().any(|p| p.seq == r.seq)).cloned().collect();
                if !whole.is_empty() {
                    shared.send(&ToApp::RowsChanged { thread: thread.clone(), count: count as i64, rows: whole }, |c| c.ready_for(&thread) && c.patches);
                }
                shared.send(&ToApp::RowsPatched { thread: thread.clone(), count: count as i64, patches }, |c| c.ready_for(&thread) && c.patches);
            }
            let message = ToApp::RowsChanged { thread: thread.clone(), count: count as i64, rows };
            shared.send(&message, |c| c.ready_for(&thread) && !(c.patches && has_patches(&growth)));
        }
        // Threads nobody watches any more aren't held.
        let watched: std::collections::HashSet<String> = shared.clients.lock().unwrap().values().flat_map(|c| c.watching.iter().map(|(t, _)| t.clone())).collect();
        shared.mirrors.lock().unwrap().retain(|t, _| watched.contains(t));
    }
}

/// How a row changed in one tick: from `at` (its text's length in bytes before), `text` added;
/// `only_text` while that's all that changed (a reply streaming), else it goes whole.
#[derive(Default)]
struct Growth {
    at: usize,
    text: String,
    only_text: bool,
}

fn has_patches(growth: &HashMap<usize, Growth>) -> bool {
    growth.values().any(|g| g.only_text)
}

/// Notes, before `change` goes into the mirror, whether it only adds text to a reply.
fn note_growth(m: &Mirror, change: &yh_core::thread_run::RowChange, growth: &mut HashMap<usize, Growth>) {
    use yh_core::thread_run::{RowChange, TextPatch};
    match change {
        RowChange::Changed { seq, text: TextPatch::Append(more), input: TextPatch::Same, row: None } => {
            let Some(r) = m.rows.get(seq).filter(|r| r.data.kind == yh_core::library::Kind::Assistant) else {
                growth.entry(*seq).or_default().only_text = false;
                return;
            };
            let g = growth.entry(*seq).or_insert_with(|| Growth { at: r.data.text.len(), text: String::new(), only_text: true });
            g.text.push_str(more);
        }
        RowChange::Added(r) => drop(growth.insert(r.seq, Growth::default())),
        RowChange::Changed { seq, .. } => match growth.get_mut(seq) {
            Some(g) => g.only_text = false,
            None => drop(growth.insert(*seq, Growth::default())),
        },
    }
}

/// One change the engine told into a mirror; the row's number goes into `seqs`. False when it
/// was to a row the mirror doesn't hold, so it couldn't be.
fn apply(m: &mut Mirror, change: yh_core::thread_run::RowChange, seqs: &mut std::collections::BTreeSet<usize>) -> bool {
    use yh_core::thread_run::{RowChange, TextPatch};
    match change {
        RowChange::Added(r) => {
            m.count = m.count.max(r.seq + 1);
            seqs.insert(r.seq);
            m.rows.insert(r.seq, r);
        }
        RowChange::Changed { seq, text, input, row } => match row {
            Some(r) => {
                seqs.insert(seq);
                m.rows.insert(seq, *r);
            }
            None => {
                // A row older than what's held: its earlier text isn't here to add to.
                let Some(r) = m.rows.get_mut(&seq) else { return false };
                text.apply_to(&mut r.data.text);
                if input != TextPatch::Same {
                    input.apply_to(r.data.tool_input.get_or_insert_with(String::new));
                }
                seqs.insert(seq);
            }
        },
    }
    true
}

/// The engine's snapshot of `thread` for each client watching it, as it would have been asked
/// had the thread been busy when they opened it.
fn resync(shared: &Shared, thread: &str) {
    let Some(engine) = &shared.engine else { return };
    let mut clients = shared.clients.lock().unwrap();
    for (id, c) in clients.iter_mut().filter(|(_, c)| c.watches(thread)) {
        c.watch(thread, false);
        engine.send(yh_engine::Command::Snapshot { thread: thread.to_string(), limit: DEFAULT_ROWS as usize, tag: *id, known: None });
    }
}

/// Whether `thread` can be opened from what's saved, without the engine: a saved thread the
/// engine holds nothing of now (not running, nothing waiting on you, no jobs, no queue, no loop),
/// and hasn't told of for `QUIET`.
fn idle(shared: &Shared, thread: &str) -> bool {
    shared.seeded.load(std::sync::atomic::Ordering::SeqCst)
        && yh_engine::ids::saved(thread)
        && shared.live.lock().unwrap().get(thread).is_none_or(|l| !l.running && l.requests.is_empty() && l.questions.is_empty() && l.queue.is_empty() && l.jobs.is_empty() && l.wake_loop.is_none())
        && shared.told_at.lock().unwrap().get(thread).is_none_or(|at| at.elapsed() >= QUIET)
}

/// Opens an idle thread for client `id` from what's saved (row heads, no blobs inflated), off
/// the engine's thread. Its mirror is made first, so a turn starting meanwhile streams: rows the
/// engine tells of before the snapshot goes out follow it. False when the thread turned busy.
fn open_saved(id: u64, thread: &str, limit: i64, known: Option<i64>, known_rev: Option<i64>, shared: &Arc<Shared>, source: &Source) -> Result<bool, rusqlite::Error> {
    if let Some(c) = shared.clients.lock().unwrap().get_mut(&id) {
        c.watch(thread, false);
    }
    let count = source.count(thread)?;
    shared.mirrors.lock().unwrap().entry(thread.to_string()).or_insert_with(|| Mirror { rows: Default::default(), count: count as usize, partial: true });
    let pause = || shared.open_pause.map(std::thread::sleep);
    pause();
    if !idle(shared, thread) {
        return Ok(false);
    }
    // As the engine's snapshot: from a little before what the client holds, at most a page.
    let first_seq = match known {
        Some(k) if (0..=count).contains(&k) => (k - 40).max(count - limit).max(0),
        _ => (count - limit).max(0),
    };
    // Read before the rows: a row saved meanwhile is newer than it, so it comes again next time.
    let saved_rev = source.thread_rev(thread)?;
    let mut rows = source.rows(thread, first_seq, count)?;
    // Resuming from a snapshot it holds (`known_rev`): only rows saved since, and any it lacks.
    if let (Some(known), Some(known_rev)) = (known.filter(|k| (0..=count).contains(k)), known_rev) {
        rows.retain(|r| r.rev > known_rev || r.seq >= known);
    }
    pause();
    // Above anything saved by now, so what streams after it wins (and the phone keeps these over
    // older copies it holds).
    let max = source.max_rev()?;
    let rev = shared.rev.fetch_max(max, std::sync::atomic::Ordering::SeqCst).max(max);
    for r in &mut rows {
        r.rev = rev;
    }
    // A folder not read yet (`git ls-files` in a big repo takes a second): the rows go out now,
    // and again with their links once it's read.
    let folder = source.folder_of(thread)?;
    match &folder {
        Some(f) if shared.folders.ready(f) => shared.folders.link_rows(f, &mut rows),
        Some(f) => {
            let (shared, f, thread, mut linked) = (shared.clone(), f.clone(), thread.to_string(), rows.clone());
            shared.folders.clone().warm(&f.clone(), move || {
                shared.folders.link_rows(&f, &mut linked);
                linked.retain(|r| !r.files.is_empty());
                let rev = shared.rev.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                for r in &mut linked {
                    r.rev = rev;
                }
                if !linked.is_empty() {
                    shared.send_to(id, &[ToApp::RowsChanged { thread: thread.clone(), count, rows: linked }], |_| {});
                }
            });
        }
        None => {}
    }
    let live = shared.live.lock().unwrap().get(thread).cloned().unwrap_or_default();
    let snapshot = ToApp::Snapshot { thread: thread.to_string(), first_seq, count, rows, saved_rev: Some(saved_rev) };
    shared.send_to(id, &[snapshot, ToApp::Live { thread: thread.to_string(), live }], |c| {
        if let Some(w) = c.watching.iter_mut().find(|(t, _)| t == thread) {
            w.1 = true;
        }
    });
    // What the engine told since the mirror was made: newer than what was read.
    let since: Vec<wire::Row> = shared.mirrors.lock().unwrap().get(thread).map(|m| m.rows.values().map(|r| wire_row(r, shared.rev.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1)).collect()).unwrap_or_default();
    if !since.is_empty() {
        let count = shared.mirrors.lock().unwrap().get(thread).map_or(count, |m| m.count as i64);
        shared.send_to(id, &[ToApp::RowsChanged { thread: thread.to_string(), count, rows: since }], |_| {});
    }
    Ok(true)
}

/// A thread's live state to the clients watching it when it changed, and the list's `running`
/// and `waiting` to the app subscribers when those did.
fn tell_live(shared: &Shared, thread: &str, live: Live) {
    let was = shared.live.lock().unwrap().insert(thread.to_string(), live.clone());
    if was.as_ref() == Some(&live) {
        return;
    }
    shared.send(&ToApp::Live { thread: thread.to_string(), live: live.clone() }, |c| c.watches(thread));
    let flags = |l: &Live| (l.running, !l.requests.is_empty() || !l.questions.is_empty(), background_of(l), l.wake_loop.clone());
    if was.as_ref().map(flags).unwrap_or((false, false, 0, None)) != flags(&live) {
        let changed = {
            let mut listing = shared.listing.lock().unwrap();
            listing.1.iter_mut().find(|t| t.id == thread).map(|t| {
                // What clients had of it, unless told since: the list as it was.
                shared.told.lock().unwrap().entry(t.id.clone()).or_insert_with(|| (t.clone(), None));
                (t.running, t.waiting, t.jobs, t.wake_loop) = flags(&live);
                t.active = t.running;
                t.clone()
            })
        };
        if let Some(t) = changed {
            tell_threads(shared, vec![t], vec![], vec![], Instant::now());
        }
    }
}

fn poll(source: Source, shared: &Shared, options: &Options) {
    let mut rev = source.max_rev().unwrap_or(0);
    let mut changed_at: HashMap<String, Instant> = HashMap::new();
    let mut tick = 0u32;
    let mut idle = false;
    // The database as of the list's last reading (`PRAGMA data_version`), and when that was.
    let mut version: Option<i64> = None;
    let mut listed_at = Instant::now();
    loop {
        std::thread::sleep(POLL);
        if options.stopped() {
            return;
        }
        // Nobody connected: nothing to tell, so nothing is read. Whoever comes next gets the
        // list as it is then (`SubscribeApp`) and snapshots, not what changed meanwhile.
        if shared.clients.lock().unwrap().is_empty() {
            idle = true;
            continue;
        }
        if std::mem::take(&mut idle) {
            rev = source.max_rev().unwrap_or(rev);
            changed_at.clear();
            version = None;
        }
        tick += 1;
        // With the engine, rows stream from it (`follow`) and `active` is `running`: nothing here
        // needs the rows written since. Without it, they're what clients are sent.
        let changes = if shared.engine.is_some() {
            vec![]
        } else {
            match source.changes_since(rev, 5000) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("poller: {e}");
                    continue;
                }
            }
        };
        let mut threads: Vec<(String, Vec<wire::Row>)> = vec![];
        for change in changes {
            rev = rev.max(change.row.rev);
            match threads.iter_mut().find(|(t, _)| *t == change.thread) {
                Some((_, rows)) => rows.push(change.row),
                None => threads.push((change.thread, vec![change.row])),
            }
        }
        let now = Instant::now();
        let mut became_active = false;
        for (thread, mut rows) in threads {
            became_active |= changed_at.insert(thread.clone(), now).is_none_or(|t| now - t > ACTIVE_FOR);
            // With the engine, its changes stream instead (`follow`).
            let watched = shared.engine.is_none() && shared.clients.lock().unwrap().values().any(|c| c.watches(&thread));
            if !watched {
                continue;
            }
            // A row written twice since the last look is sent once, its newest copy.
            rows.sort_by_key(|r| (r.seq, std::cmp::Reverse(r.rev)));
            rows.dedup_by_key(|r| r.seq);
            let count = source.count(&thread).unwrap_or(0);
            shared.link(&source, &thread, &mut rows);
            let message = ToApp::RowsChanged { thread: thread.clone(), count, rows };
            shared.send(&message, |c| c.watches(&thread));
        }
        // Without the engine, `active` follows rows changing: the list is read again as a thread
        // starts or stops changing. With it, `active` is `running`, told by `tell_live`.
        let went_quiet = changed_at.values().any(|t| (now - *t > ACTIVE_FOR) && (now - *t <= ACTIVE_FOR + POLL * 2));
        if shared.engine.is_none() && (became_active || went_quiet || tick % LIST_EVERY == 0) {
            refresh_listing(&source, shared, &changed_at, false);
        } else if shared.engine.is_some() && tick % LIST_EVERY == 0 {
            // Read again only once the database changed (and at most every `LIST_AGAIN`, as it
            // does all the time while threads stream); else only what was held back is told.
            let now_version = source.data_version().ok();
            if now_version.is_none() || (now_version != version && listed_at.elapsed() >= LIST_AGAIN) {
                (version, listed_at) = (now_version, Instant::now());
                refresh_listing(&source, shared, &changed_at, false);
                shared.listings.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            } else {
                let threads = shared.listing.lock().unwrap().1.clone();
                tell_threads(shared, threads, vec![], vec![], now);
            }
        }
        changed_at.retain(|_, t| now - *t < ACTIVE_FOR * 4);
        if tick % POWER_EVERY == 0 {
            check_power(shared);
        }
    }
}

/// Reads the battery again and tells app subscribers when it changed.
fn check_power(shared: &Shared) {
    let now = power::read();
    let mut held = shared.power.lock().unwrap();
    if *held == now {
        return;
    }
    *held = now.clone();
    drop(held);
    if let Some(power) = now {
        shared.send(&ToApp::Power { power }, |c| c.app);
    }
}

/// Reads projects and threads again and tells app subscribers what changed: the whole list
/// when projects or the order changed, else each thread that did.
fn refresh_listing(source: &Source, shared: &Shared, changed_at: &HashMap<String, Instant>, first: bool) {
    let listed = (source.projects(), source.threads());
    let mut options_changed = false;
    if let Ok(models) = source.models() {
        let mut held = shared.models.lock().unwrap();
        options_changed |= *held != models;
        *held = models;
    }
    if let (Ok(mut commands), Ok(projects)) = (source.commands(), &listed.0) {
        // Only projects that are still there: a removed one's commands stay saved.
        commands.retain(|id, _| projects.iter().any(|p| p.id == *id));
        let mut held = shared.commands.lock().unwrap();
        options_changed |= *held != commands;
        *held = commands;
    }
    if let Ok(agents) = source.agents() {
        let mut held = shared.agents.lock().unwrap();
        options_changed |= *held != agents;
        *held = agents;
    }
    if let Ok(queue) = source.queue_while_working() {
        let mut held = shared.queue_while_working.lock().unwrap();
        options_changed |= *held != queue;
        *held = queue;
    }
    if let Ok(defaults) = source.new_thread_defaults() {
        let mut held = shared.defaults.lock().unwrap();
        options_changed |= *held != defaults;
        *held = defaults;
    }
    if let Ok(agent_limits) = source.agent_limits() {
        let mut held = shared.agent_limits.lock().unwrap();
        if *held != agent_limits {
            *held = agent_limits;
            drop(held);
            if !first {
                shared.send(&shared.limits(), |c| c.app);
            }
        }
    }
    if options_changed && !first {
        shared.send(&shared.options(), |c| c.app);
    }
    if let Ok(state) = source.automations_state() {
        let mut held = shared.automations.lock().unwrap();
        if *held != state {
            *held = state;
            drop(held);
            if !first {
                shared.send(&shared.automations(), |c| c.app);
            }
        }
    }
    // Saved limits, until the engine says newer; all of them again when the Mac signs in to
    // another subscription (it drops the last one's reading).
    if let (Ok(limits), Ok(subscription)) = (source.limits(), source.subscription()) {
        let mut held = shared.limits.lock().unwrap();
        let mut held_sub = shared.subscription.lock().unwrap();
        let changed = *held_sub != subscription;
        let other_account = held_sub.as_ref().is_some_and(|h| subscription.as_ref().is_none_or(|s| (&s.email, &s.org) != (&h.email, &h.org)));
        if changed || (held.is_empty() && !limits.is_empty()) {
            if other_account || held.is_empty() {
                *held = limits;
            }
            *held_sub = subscription;
            drop((held, held_sub));
            if !first {
                shared.send(&shared.limits(), |c| c.app);
            }
        }
    }
    let (Ok(projects), Ok(mut threads)) = listed else { return };
    let now = Instant::now();
    let live = shared.live.lock().unwrap();
    for t in &mut threads {
        if let Some(l) = live.get(&t.id) {
            t.running = l.running;
            t.waiting = !l.requests.is_empty() || !l.questions.is_empty();
            t.jobs = background_of(l);
            t.wake_loop = l.wake_loop.clone();
        }
        t.active = t.running || (shared.engine.is_none() && changed_at.get(&t.id).is_some_and(|at| now - *at <= ACTIVE_FOR));
    }
    drop(live);
    let mut listing = shared.listing.lock().unwrap();
    let (old_projects, old_threads) = std::mem::replace(&mut *listing, (projects.clone(), threads.clone()));
    drop(listing);
    remember_list(shared, &projects, &threads);
    if first {
        return;
    }
    // Projects changed: the whole list. Else each thread by itself: a new one is added, and
    // the phone orders the list itself, so a move needs nothing.
    if old_projects != projects {
        shared.told.lock().unwrap().clear();
        let hash = Some(list_hash(&projects, &threads));
        let all = shared.clients.lock().unwrap().values().any(|c| c.app && !c.settled_later);
        if all {
            shared.send(&whole_list(projects.clone(), threads.clone(), hash.clone(), false), |c| c.app && !c.settled_later);
        }
        shared.send(&whole_list(projects, threads, hash, true), |c| c.app && c.settled_later);
        return;
    }
    let removed: Vec<String> = old_threads.iter().filter(|o| !threads.iter().any(|t| t.id == o.id)).map(|o| o.id.clone()).collect();
    let old: HashMap<&str, &Thread> = old_threads.iter().map(|t| (t.id.as_str(), t)).collect();
    let (known, new): (Vec<Thread>, Vec<Thread>) = threads.into_iter().partition(|t| old.contains_key(t.id.as_str()));
    {
        let mut told = shared.told.lock().unwrap();
        for id in removed.iter().chain(new.iter().map(|t| &t.id)) {
            told.remove(id);
        }
        // Everyone has these as the last whole list or look said, unless told since.
        for t in &known {
            told.entry(t.id.clone()).or_insert_with(|| ((*old[t.id.as_str()]).clone(), None));
        }
    }
    tell_threads(shared, known, new, removed, now);
}

/// Threads' list entries to app subscribers where they differ from what they have, and threads
/// gone, the list's hash on the last. A change goes out at once unless it's only a newer
/// `updated_at` (at most every `UPDATED_EVERY`) or only a count of background jobs going from
/// one number to another (every `JOBS_EVERY`): neither is in the hash. One held back goes out
/// with a later look, compared again.
/// `new`: threads nobody has yet, always sent. Of the rest, one clients aren't known to have
/// otherwise is taken as they have it (the list they were sent).
fn tell_threads(shared: &Shared, threads: Vec<Thread>, new: Vec<Thread>, removed: Vec<String>, now: Instant) {
    let mut batch: Vec<ToApp> = removed.into_iter().map(|id| ToApp::ThreadRemoved { id, list_hash: None }).collect();
    // For clients that take `threads_live`: the same, with threads whose only change is what's
    // working said as that.
    let mut lean: Vec<ToApp> = batch.clone();
    let mut lives: Vec<wire::ThreadLive> = vec![];
    {
        let mut told = shared.told.lock().unwrap();
        for t in new {
            told.insert(t.id.clone(), (t.clone(), Some(now)));
            lean.push(ToApp::ThreadUpserted { thread: t.clone(), list_hash: None });
            batch.push(ToApp::ThreadUpserted { thread: t, list_hash: None });
        }
        for t in threads {
            let Some((had, at)) = told.get(&t.id) else {
                told.insert(t.id.clone(), (t, None));
                continue;
            };
            {
                if *had == t {
                    continue;
                }
                let since = at.map(|at| now.saturating_duration_since(at));
                let only_updated = Thread { updated_at: t.updated_at, ..had.clone() } == t;
                let only_jobs = had.jobs > 0 && t.jobs > 0 && Thread { updated_at: t.updated_at, jobs: t.jobs, ..had.clone() } == t;
                let wait = if only_updated {
                    Some(UPDATED_EVERY)
                } else if only_jobs {
                    Some(JOBS_EVERY)
                } else {
                    None
                };
                if wait.is_some_and(|every| since.is_some_and(|s| s < every)) {
                    continue;
                }
            }
            let had = told.insert(t.id.clone(), (t.clone(), Some(now))).map(|(had, _)| had);
            // Only its count of jobs, from one number to another, while the phone draws the thread
            // as working, waiting or looping and not the count: what comes next carries it.
            let unseen = had.as_ref().is_some_and(|had| had.jobs > 0 && t.jobs > 0 && Thread { jobs: t.jobs, ..had.clone() } == t)
                && (t.running || t.active || t.waiting || t.wake_loop.is_some());
            match had.filter(|had| only_working(had, &t)) {
                Some(_) if unseen => {}
                Some(had) => lives.push(wire::ThreadLive {
                    updated_at: (had.updated_at != t.updated_at).then_some(t.updated_at),
                    ..thread_live(&t).unwrap_or(wire::ThreadLive { id: t.id.clone(), ..Default::default() })
                }),
                None => lean.push(ToApp::ThreadUpserted { thread: t.clone(), list_hash: None }),
            }
            batch.push(ToApp::ThreadUpserted { thread: t, list_hash: None });
        }
    }
    if !batch.is_empty() {
        let hash = shared.list_hash();
        for b in [&mut batch, &mut lean] {
            if let Some(ToApp::ThreadUpserted { list_hash, .. } | ToApp::ThreadRemoved { list_hash, .. }) = b.last_mut() {
                *list_hash = Some(hash.clone());
            }
        }
    }
    if !lives.is_empty() {
        lean.push(ToApp::ThreadsLive { live: lives });
    }
    for m in &batch {
        shared.send(m, |c| c.app && !c.threads_live);
    }
    for m in &lean {
        shared.send(m, |c| c.app && c.threads_live);
    }
}

/// Whether `t` differs from `had` only in what's working (and when it was saved).
fn only_working(had: &Thread, t: &Thread) -> bool {
    Thread { updated_at: t.updated_at, active: t.active, running: t.running, waiting: t.waiting, jobs: t.jobs, wake_loop: t.wake_loop.clone(), ..had.clone() } == *t
}

fn connection<S: Stream>(id: u64, stream: S, shared: &Arc<Shared>, options: &Options, directory: &Path, local: bool) -> Result<(), String> {
    let peer_ip = stream.peer_ip();
    let peer = stream.peer();
    // In: the server's own token, a paired phone's, or a pairing code (`?pair=…&device=<name>`),
    // which pairs this phone and answers with its token.
    let mut device: Option<String> = None;
    let mut paired: Option<(String, String)> = None;
    let source = Source::open(directory)?;
    // permessage-deflate when the phone offers it (they all do), never on the local socket.
    let mut deflate = false;
    // Feature `zstd`: the phone asked for its messages as one Zstandard stream.
    let mut zstd_asked = false;
    let mut zstd_resume: Option<(u64, u64)> = None;
    let may_deflate = !local && !deflate::switched_off() && source.phones_deflate();
    let check = |request: &Request, mut response: Response| -> Result<Response, ErrorResponse> {
        if may_deflate && deflate::offered(request.headers().get_all("Sec-WebSocket-Extensions").iter().filter_map(|v| v.to_str().ok())) {
            deflate = true;
            response.headers_mut().insert("Sec-WebSocket-Extensions", tungstenite::http::HeaderValue::from_static(deflate::ANSWER));
        }
        let query = request.uri().query().unwrap_or("");
        zstd_asked = !local && !zstd_codec::switched_off() && zstd_codec::asked(query);
        zstd_resume = zstd_codec::resume(query);
        let param = |name: &str| query.split('&').find_map(|kv| kv.strip_prefix(name).and_then(|v| v.strip_prefix('='))).map(percent_decode);
        let refuse = |why: &str| Err(tungstenite::http::Response::builder().status(401).body(Some(why.to_string())).unwrap());
        if let Some(ip) = peer_ip {
            if options.tailscale_only && !ip.is_loopback() && !tailscale::is_tailnet(ip) {
                eprintln!("client {}: refused {ip}, not on the tailnet", short(id));
                return Err(tungstenite::http::Response::builder().status(403).body(Some("This Mac takes phones over Tailscale only.".to_string())).unwrap());
            }
            if options.tailscale && tailscale::is_tailnet(ip) {
                let me = tailscale::status().and_then(|s| s.user_id);
                if let Err(why) = tailscale::admit(ip, me, tailscale::whois) {
                    eprintln!("client {}: refused {ip}: {why}", short(id));
                    return Err(tungstenite::http::Response::builder().status(403).body(Some(why.to_string())).unwrap());
                }
            }
        }
        if local || (options.token.is_none() && options.pairing.is_none()) {
            return Ok(response);
        }
        if let Some(given) = param("token") {
            if options.token.as_deref() == Some(given.as_str()) {
                return Ok(response);
            }
            if let Some(id) = options.pairing.as_ref().and_then(|p| p.check(&given)) {
                device = Some(id);
                return Ok(response);
            }
            return refuse("This phone isn't paired with this Mac any more.");
        }
        if let (Some(code), Some(p)) = (param("pair"), options.pairing.as_ref()) {
            let name = param("device").unwrap_or_default();
            let phone = param("device_id");
            return match p.pair(&code, &name, phone.as_deref()) {
                Some((id, token)) => {
                    device = Some(id.clone());
                    paired = Some((id, token));
                    Ok(response)
                }
                None => refuse("That pairing code is used or out of date. Show a new one on the Mac."),
            };
        }
        refuse("wrong or missing token")
    };
    let socket = stream.as_raw_fd();
    let mut ws = tungstenite::accept_hdr(Counted { inner: stream, written: 0 }, check).map_err(|e| format!("handshake from {peer}: {e}"))?;
    ws.get_ref().inner.tune();
    // A message with files (`uploads`) comes in one frame from the phone, over tungstenite's 16 MiB.
    ws.set_config(|c| {
        c.max_frame_size = Some(64 << 20);
        c.max_message_size = Some(64 << 20);
    });
    let mut z = deflate.then(|| {
        ws.set_config(|c| c.accept_compressed = true);
        deflate::Deflate::default()
    });
    // The phone's stream from its last connection when it read all of it, else a new one; said
    // first, outside the stream. Parked when this connection ends, for the next.
    let mut resumed = false;
    let fresh = if zstd_asked {
        let taken = zstd_resume.and_then(|(stream, at)| shared.zstd_parked.take(stream, at, device.as_deref()));
        resumed = taken.is_some();
        let zs = match taken {
            Some(zs) => zs,
            None => zstd_codec::Zstd::new()?,
        };
        put_one(&mut ws, &mut z, zs.announce(resumed))?;
        Some(zs)
    } else {
        None
    };
    let mut held = zstd_codec::Held::new(fresh, &shared.zstd_parked, device.clone());
    let zs = &mut held.zs;
    eprintln!("client {}: connected from {peer}{}", short(id), if zs.is_some() { if resumed { ", zstd resumed" } else { ", zstd" } } else if z.is_some() { ", compressed" } else { "" });
    let (outbox, waits) = outbox::Outbox::new().map_err(|e| e.to_string())?;
    let outbox = Arc::new(outbox);
    shared.clients.lock().unwrap().insert(id, Client { outbox: outbox.clone(), app: false, watching: vec![], browser: None, summaries: HashMap::new(), patches: false, threads_live: false, settled_later: false });
    let hello = ToApp::Hello { protocol: wire::PROTOCOL, server: options.name.clone(), data: name_of(directory), mac: options.mac_id.clone(), hosts: options.hosts.as_ref().map(|h| h()).unwrap_or_default(), version: options.version.clone(), features: [wire::features::LIST_HASH, wire::features::KNOWN_REV, wire::features::SLIM, wire::features::SUBAGENT_FROM, wire::features::MEDIA_WIDTH, wire::features::COMMANDS_TABLE, wire::features::PATCHES, wire::features::AUTOMATION_CHANGES, wire::features::UPLOADS, wire::features::ZSTD, wire::features::THREADS_LIVE, wire::features::LEAN_ROWS, wire::features::THREADS_DELTA, wire::features::SETTLED_LATER, wire::features::COMMANDS_LATER, wire::features::RESEND].map(str::to_string).to_vec() };
    write(&mut ws, &mut z, zs, &hello)?;
    if let Some((device, token)) = paired {
        eprintln!("client {}: paired as {device}", short(id));
        write(&mut ws, &mut z, zs, &ToApp::Paired { device, token })?;
    }
    // From here the socket never blocks: the thread waits on it and on its outbox at once.
    ws.get_ref().inner.set_nonblocking(true).map_err(|e| e.to_string())?;
    let keepalive = options.keepalive.unwrap_or_default();
    let (mut heard, mut pinged) = (Instant::now(), Instant::now());
    // What the client has taken of what was written (its system acknowledged it), pings left out:
    // a slow link draining is alive though a ping waits behind what's queued; pings alone are
    // taken by a phone's system with nobody there to answer.
    let (mut taken, mut pings) = (0u64, 0u64);
    // Since when nothing could be written while something waited, and how much had been.
    let mut stuck: Option<(Instant, u64)> = None;
    loop {
        // Serving stopped, or this phone forgotten: the connection ends.
        let forgotten = device.as_ref().is_some_and(|d| options.pairing.as_ref().is_some_and(|p| !p.has(d)));
        if options.stopped() || forgotten {
            let _ = ws.close(None);
            let _ = ws.flush();
            return Ok(());
        }
        if outbox.dropped() {
            let _ = ws.close(None);
            return Err("asked for more than it reads, dropped".into());
        }
        // What came, all of it; each message answered at once, ahead of what waits.
        loop {
            let text = match ws.read() {
                Ok(Message::Text(text)) => Some(text.to_string()),
                // Compressed (only once permessage-deflate was agreed).
                Ok(Message::Frame(f)) if f.header().rsv1 => match z.as_mut().map(|z| z.decompress(f.payload(), MAX_MESSAGE)) {
                    Some(Ok(bytes)) => Some(String::from_utf8(bytes).map_err(|_| "a compressed message that isn't text".to_string())?),
                    Some(Err(e)) => return Err(e),
                    None => None,
                },
                Ok(Message::Close(_)) | Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                    eprintln!("client {}: closed", short(id));
                    return Ok(());
                }
                Ok(_) => None,
                Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => break,
                Err(e) => return Err(e.to_string()),
            };
            heard = Instant::now();
            if let Some(text) = text {
                let message = serde_json::from_str::<FromApp>(&text).unwrap_or(FromApp::Unknown);
                let replies: Vec<String> = answer(id, message, shared, &source, local).iter().map(|r| serde_json::to_string(r).expect("messages serialize")).collect();
                put(&mut ws, &mut z, zs, replies)?;
            }
        }
        // What waits, once the socket took what was written before and has little left to send
        // (`TCP_NOTSENT_LOWAT`): the newest of everything, not every copy since.
        let mut lingering: Option<Duration> = None;
        let drained = loop {
            match ws.flush() {
                Ok(()) => {}
                Err(tungstenite::Error::Io(e)) if e.kind() == ErrorKind::WouldBlock => break false,
                Err(e) => return Err(e.to_string()),
            }
            if outbox.is_empty() {
                break true;
            }
            // In one zstd frame, what comes within `linger` of the first of it.
            if let Some(left) = zs.as_ref().and_then(|_| outbox.linger(zstd_codec::linger())) {
                lingering = Some(left);
                break true;
            }
            if !writable(socket) {
                break false;
            }
            put(&mut ws, &mut z, zs, outbox.take())?;
        };
        // Progress is what left this Mac: written, less what the system still holds.
        let written = ws.get_ref().written.saturating_sub(unsent(socket));
        let data = written.saturating_sub(PING_BYTES * pings);
        if data > taken {
            (taken, heard) = (data, Instant::now());
        }
        if heard.elapsed() >= keepalive.silent {
            eprintln!("client {}: silent for {:?}, closed", short(id), keepalive.silent);
            return Ok(());
        }
        if heard.elapsed() >= keepalive.ping && pinged.elapsed() >= keepalive.ping {
            pinged = Instant::now();
            pings += 1;
            match ws.write(Message::Ping(Default::default())) {
                Ok(()) => {}
                Err(tungstenite::Error::Io(e)) if e.kind() == ErrorKind::WouldBlock => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        stuck = match stuck {
            _ if drained => None,
            Some((since, at)) if at == written => {
                if since.elapsed() >= keepalive.stalled {
                    eprintln!("client {}: nothing written for {:?}, closed", short(id), keepalive.stalled);
                    return Ok(());
                }
                Some((since, at))
            }
            _ => Some((Instant::now(), written)),
        };
        let until_ping = keepalive.ping.saturating_sub(heard.elapsed().min(pinged.elapsed())).max(Duration::from_millis(10));
        wait(socket, waits.as_raw_fd(), !drained, until_ping.min(Duration::from_secs(1)).min(lingering.unwrap_or(Duration::MAX)));
        let mut drain = [0u8; 64];
        while matches!((&waits).read(&mut drain), Ok(n) if n > 0) {}
    }
}

/// How many settled threads of each project a whole list has for a `settled_later` client:
/// the newest, as the phone's Settled group shows them first.
const SETTLED_FIRST: usize = 5;

/// The whole list, for a client that takes settled threads later (`settled_later`) with each
/// project's `SETTLED_FIRST` newest settled threads and how many more it has.
fn whole_list(projects: Vec<Project>, mut threads: Vec<Thread>, hash: Option<String>, settled_later: bool) -> ToApp {
    let mut settled_more = std::collections::BTreeMap::new();
    if settled_later {
        let mut settled: HashMap<&str, Vec<(f64, &str)>> = HashMap::new();
        for t in threads.iter().filter(|t| t.settled) {
            settled.entry(t.project_id.as_str()).or_default().push((t.settled_at.unwrap_or(t.updated_at), t.id.as_str()));
        }
        let mut left_out: std::collections::HashSet<String> = Default::default();
        for (project, mut ts) in settled {
            if ts.len() <= SETTLED_FIRST {
                continue;
            }
            ts.sort_by(|a, b| b.0.total_cmp(&a.0));
            settled_more.insert(project.to_string(), (ts.len() - SETTLED_FIRST) as u32);
            left_out.extend(ts[SETTLED_FIRST..].iter().map(|(_, id)| id.to_string()));
        }
        threads.retain(|t| !left_out.contains(&t.id));
    }
    ToApp::Threads { projects, threads, hash, settled_more }
}

/// JSON written again without escapes it doesn't need (`\/`, as Swift writes a slash), keys
/// in their order; as it was when it doesn't parse.
fn plain_json(text: String) -> String {
    if !text.contains("\\/") {
        return text;
    }
    serde_json::from_str::<serde_json::Value>(&text).ok().and_then(|v| serde_json::to_string(&v).ok()).unwrap_or(text)
}

/// A connection's stream, counting what's written to it (the write deadline is "no progress").
struct Counted<S> {
    inner: S,
    written: u64,
}

impl<S: Read> Read for Counted<S> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buf)
    }
}

impl<S: Write> Write for Counted<S> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.written += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Whether the socket takes more now: with `TCP_NOTSENT_LOWAT`, once little is left unsent.
fn writable(socket: RawFd) -> bool {
    let mut fd = libc::pollfd { fd: socket, events: libc::POLLOUT, revents: 0 };
    unsafe { libc::poll(&mut fd, 1, 0) > 0 && fd.revents & libc::POLLOUT != 0 }
}

/// What the system still holds of what was written to the socket (sent and not acknowledged,
/// or not sent yet); 0 where it doesn't say.
fn unsent(socket: RawFd) -> u64 {
    let mut n: libc::c_int = 0;
    let mut len = std::mem::size_of_val(&n) as libc::socklen_t;
    let ok = unsafe { libc::getsockopt(socket, libc::SOL_SOCKET, libc::SO_NWRITE, &mut n as *mut _ as *mut libc::c_void, &mut len) } == 0;
    if ok { n.max(0) as u64 } else { 0 }
}

/// Waits until the socket has something to read (or room to write, when `write`), something was
/// added to the outbox, or `timeout`.
fn wait(socket: RawFd, outbox: RawFd, write: bool, timeout: Duration) {
    let mut fds = [
        libc::pollfd { fd: socket, events: libc::POLLIN | if write { libc::POLLOUT } else { 0 }, revents: 0 },
        libc::pollfd { fd: outbox, events: libc::POLLIN, revents: 0 },
    ];
    unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout.as_millis().min(i32::MAX as u128) as i32) };
}

/// What a client's message asks for: the replies to send it now. Subscribing also changes
/// what the poller sends it.
fn answer(id: u64, message: FromApp, shared: &Arc<Shared>, source: &Source, local: bool) -> Vec<ToApp> {
    let set = |f: &dyn Fn(&mut Client)| {
        if let Some(c) = shared.clients.lock().unwrap().get_mut(&id) {
            f(c);
        }
    };
    let failed = |e: rusqlite::Error| vec![ToApp::Error { message: e.to_string() }];
    match message {
        FromApp::SubscribeApp { threads_hash, options_hash, automations_hash, compact_commands, automation_changes, threads_live, lean, threads_delta, settled_later, commands_later } => {
            // The first to subscribe after a quiet spell, when the poller read nothing: the list
            // as it is now.
            let first = !shared.clients.lock().unwrap().values().any(|c| c.app);
            if first {
                refresh_listing(source, shared, &HashMap::new(), true);
            }
            set(&|c| {
                c.app = true;
                c.outbox.set_compact(compact_commands);
                c.outbox.set_automation_changes(automation_changes);
                c.threads_live = threads_live;
                c.settled_later = settled_later;
                c.outbox.set_short_commands(lean);
                c.outbox.set_commands_later(commands_later);
            });
            let (projects, threads) = shared.listing.lock().unwrap().clone();
            let hash = list_hash(&projects, &threads);
            // What the client holds already (`list_hash`) isn't sent again; of the list, only
            // what's working now, which its copy may not say.
            let delta = || threads_delta.then(|| threads_hash.as_deref().and_then(|held| list_delta(shared, held, &projects, &threads, &hash))).flatten();
            let list = if threads_hash.as_deref() == Some(hash.as_str()) {
                ToApp::ThreadsSame { live: threads.iter().filter_map(thread_live).collect(), hash }
            } else if let Some(delta) = delta() {
                delta
            } else {
                whole_list(projects, threads, Some(hash), settled_later)
            };
            let held = |m: &ToApp, h: &Option<String>| match m {
                ToApp::Options { hash, .. } | ToApp::Automations { hash, .. } => hash.is_some() && hash == h,
                _ => false,
            };
            let (options, automations) = (shared.options(), shared.automations());
            let mut first = vec![list];
            if !held(&options, &options_hash) {
                first.push(wire::options_for(&options, lean, compact_commands, commands_later));
            }
            first.push(shared.limits());
            // Sent now or held already, the client has them as they are: changes go from there.
            if let ToApp::Automations { paused_all, hide_threads, automations, .. } = &automations
                && automation_changes
            {
                set(&|c| c.outbox.automations_held((*paused_all, *hide_threads, automations.clone())));
            }
            if !held(&automations, &automations_hash) {
                first.push(automations);
            }
            first.extend(shared.power.lock().unwrap().clone().map(|power| ToApp::Power { power }));
            first
        }
        // A row whole: a tool call's input and result, a thinking row's text (`slim`).
        FromApp::Commands { hash } => {
            let lean = shared.clients.lock().unwrap().get(&id).is_some_and(|c| c.outbox.short_commands());
            wire::commands_for(&shared.options(), lean, hash.as_deref()).into_iter().collect()
        }
        FromApp::SettledThreads { project } => {
            let threads = shared.listing.lock().unwrap().1.iter().filter(|t| t.settled && project.as_ref().is_none_or(|p| *p == t.project_id)).cloned().collect();
            vec![ToApp::SettledThreads { project, threads }]
        }
        FromApp::ToolResult { thread, seq } => match (source.whole(&thread, seq), source.thinking(&thread, seq)) {
            (Ok((input, result)), Ok(text)) => vec![ToApp::ToolResult { thread, seq, input: input.map(plain_json), result, text }],
            (Err(e), _) | (_, Err(e)) => failed(e),
        },
        FromApp::Subagent { thread, seq, from_step } => {
            // Live (with what it's doing now) when the thread is watched, else as saved.
            let live = shared.mirrors.lock().unwrap().get(&thread).and_then(|m| m.rows.get(&(seq as usize)).and_then(|r| r.sub.as_ref().map(|s| subagent_run(s, r.data.tool_input.as_deref(), from_step))));
            let run = match live {
                Some(run) => Some(run),
                None => match source.subagent_run(&thread, seq) {
                    Ok(found) => found.map(|(record, input)| subagent_run(&yh_core::thread_run::Subagent::from_record(record), input.as_deref(), from_step)),
                    Err(e) => return failed(e),
                },
            };
            match run {
                Some((run, first_step)) => vec![ToApp::Subagent { thread, seq, run, first_step }],
                None => vec![ToApp::Error { message: "That row has no sub-agent.".into() }],
            }
        }
        FromApp::Media { thread, seq, index, width } => {
            let held = shared.mirrors.lock().unwrap().get(&thread).and_then(|m| m.rows.get(&(seq as usize)).cloned());
            let row = match held {
                Some(r) => Some((r.row(None).kind, r.data.tool_name.clone(), r.data.tool_input.clone(), r.data.attachments.clone())),
                None => match source.media_of(&thread, seq) {
                    Ok(found) => found,
                    Err(e) => return failed(e),
                },
            };
            let path = row
                .and_then(|(kind, tool, input, attachments)| pictures(&shared.data_dir, &kind, tool.as_deref(), input.as_deref(), &attachments).into_iter().nth(index))
                .ok_or_else(|| "No such picture.".to_string());
            let read = move || {
                let answer = path.and_then(|path| {
                    let size = std::fs::metadata(&path).map_err(|_| "The picture isn't on the Mac any more.".to_string())?.len();
                    if size > MAX_PICTURE {
                        return Err("The picture is too big to send.".into());
                    }
                    let bytes = std::fs::read(&path).map_err(|_| "The picture couldn't be read.".to_string())?;
                    let media_type = picture_type(&path.to_string_lossy()).unwrap_or("image/png").to_string();
                    // Sized for the phone (`media_width`): wider than it shows, scaled down.
                    Ok(match width.and_then(|w| fitted(&bytes, w)) {
                        Some(jpeg) => ("image/jpeg".to_string(), yh_core::attachments::base64(&jpeg)),
                        None => (media_type, yh_core::attachments::base64(&bytes)),
                    })
                });
                match answer {
                    Ok((media_type, data)) => ToApp::Media { thread, seq, index, media_type: Some(media_type), data: Some(data), error: None },
                    Err(error) => ToApp::Media { thread, seq, index, media_type: None, data: None, error: Some(error) },
                }
            };
            // Scaling takes a moment on a big picture: aside, then to this client.
            if width.is_some() {
                let shared = shared.clone();
                std::thread::spawn(move || shared.send_to(id, &[read()], |_| {}));
                return vec![];
            }
            vec![read()]
        }
        FromApp::Search { query } => match source.search(&query, 40) {
            Ok(hits) => vec![ToApp::SearchResults { query, hits }],
            Err(e) => failed(e),
        },
        // Read aside (the forges take a second or two), then sent to this client alone.
        FromApp::Pulls { project, fresh } => {
            let cached = shared.pulls.lock().unwrap().get(&project).filter(|(at, _)| !fresh && at.elapsed() < Duration::from_secs(60)).map(|(_, m)| m.clone());
            if let Some(m) = cached {
                return vec![m];
            }
            let folder = match source.project_folder(&project) {
                Ok(Some(f)) => f,
                Ok(None) => return vec![ToApp::Pulls { project, pulls: vec![], errors: vec!["This project has no folder on the Mac.".into()], accounts: vec![] }],
                Err(e) => return failed(e),
            };
            let shared = shared.clone();
            std::thread::spawn(move || {
                let m = pulls::read(&project, &folder);
                shared.pulls.lock().unwrap().insert(project, (Instant::now(), m.clone()));
                shared.send_to(id, &[m], |_| {});
            });
            vec![]
        }
        // A PR in full and merging it: aside (the forge takes a second or two), to this client.
        FromApp::Pull { url } => {
            let shared = shared.clone();
            std::thread::spawn(move || shared.send_to(id, &[pulls::detail(&url)], |_| {}));
            vec![]
        }
        // Files read anew each time the page asks; a file's diff from what that read kept.
        FromApp::PullFiles { url } => {
            let shared = shared.clone();
            std::thread::spawn(move || {
                let reply = match pulls::files(&url) {
                    Ok(files) => {
                        let listed = files.iter().map(|(f, _)| f.clone()).collect();
                        shared.pull_files.lock().unwrap().insert(url.clone(), (Instant::now(), Arc::new(files)));
                        ToApp::PullFiles { url, files: listed, error: None }
                    }
                    Err(e) => ToApp::PullFiles { url, files: vec![], error: Some(e) },
                };
                shared.send_to(id, &[reply], |_| {});
            });
            vec![]
        }
        FromApp::PullPatch { url, path } => {
            let shared = shared.clone();
            std::thread::spawn(move || {
                let kept = shared.pull_files.lock().unwrap().get(&url).filter(|(at, _)| at.elapsed() < Duration::from_secs(600)).map(|(_, f)| f.clone());
                let files = match kept {
                    Some(f) => Ok(f),
                    None => pulls::files(&url).map(|f| {
                        let f = Arc::new(f);
                        shared.pull_files.lock().unwrap().insert(url.clone(), (Instant::now(), f.clone()));
                        f
                    }),
                };
                let found = files.and_then(|f| f.iter().find(|(file, _)| file.path == path).map(|(_, p)| p.clone()).ok_or_else(|| "That file isn't in this PR any more.".to_string()));
                let reply = match found {
                    Ok(Some(patch)) if patch.len() > MAX_PATCH => ToApp::PullPatch { url, path, patch: None, error: Some("This diff is too big to show here.".into()) },
                    Ok(Some(patch)) => ToApp::PullPatch { url, path, patch: Some(patch), error: None },
                    Ok(None) => ToApp::PullPatch { url, path, patch: None, error: Some("The forge doesn't show this file's diff: it's too big, or not text.".into()) },
                    Err(e) => ToApp::PullPatch { url, path, patch: None, error: Some(e) },
                };
                shared.send_to(id, &[reply], |_| {});
            });
            vec![]
        }
        FromApp::MergePull { id: action, url, method, auto } => {
            if shared.actions.is_none() {
                return match action {
                    Some(a) => vec![ToApp::Done { id: a, error: Some("This server only reads.".into()), thread: None, project: None }],
                    None => vec![ToApp::Error { message: "This server only reads.".into() }],
                };
            }
            let shared = shared.clone();
            std::thread::spawn(move || {
                let answer = shared.answered.once(action.as_deref(), || {
                    let error = pulls::merge(&url, &method, auto).err();
                    eprintln!("client {}: merge {url} {method}: {}", short(id), error.as_deref().unwrap_or("done"));
                    Asking::Answered(Answer { error, ..Default::default() })
                });
                // Its page is drawn again from what the forge says now: merged, or waiting to.
                let mut replies = answer_messages(action, answer);
                replies.push(pulls::detail(&url));
                shared.send_to(id, &replies, |_| {});
            });
            vec![]
        }
        FromApp::Files { thread, query } => {
            let folder = match source.folder_of(&thread) {
                Ok(Some(f)) => f,
                Ok(None) => return vec![ToApp::Files { thread, query, files: vec![] }],
                Err(e) => return failed(e),
            };
            let all = shared.folders.files(&folder);
            vec![ToApp::Files { thread, query: query.clone(), files: yh_core::files::matches(&all, &query, 20) }]
        }
        // The thread's folder, read only: nothing outside it (`files::resolve`).
        FromApp::ListDir { thread, path } => {
            let entries = match source.folder_of(&thread) {
                Ok(Some(folder)) => files::list_dir(&folder, &path, shared.folders.listed(&folder).as_deref()),
                Ok(None) => Err("This thread has no folder on the Mac.".into()),
                Err(e) => return failed(e),
            };
            match entries {
                Ok(entries) => vec![ToApp::Dir { thread, path, entries, error: None }],
                Err(error) => vec![ToApp::Dir { thread, path, entries: vec![], error: Some(error) }],
            }
        }
        FromApp::ReadFile { thread, path, from, count, known } => {
            let page = match source.folder_of(&thread) {
                Ok(Some(folder)) => shared.reads.page(&folder, &path, from, count, known),
                Ok(None) => Err("This thread has no folder on the Mac.".into()),
                Err(e) => return failed(e),
            };
            match page {
                Ok(page) => vec![ToApp::File { thread, path, page: Some(page), error: None }],
                Err(error) => vec![ToApp::File { thread, path, page: None, error: Some(error) }],
            }
        }
        // `git` takes a moment in a big repo: aside, then to this client.
        FromApp::Changes { thread } => {
            let folder = match source.folder_of(&thread) {
                Ok(Some(f)) => f,
                Ok(None) => return vec![ToApp::Changes { thread, files: vec![], branch: None, error: Some("This thread has no folder on the Mac.".into()) }],
                Err(e) => return failed(e),
            };
            let shared = shared.clone();
            std::thread::spawn(move || {
                let reply = match files::changes(&folder) {
                    Ok((files, branch)) => ToApp::Changes { thread, files, branch, error: None },
                    Err(error) => ToApp::Changes { thread, files: vec![], branch: None, error: Some(error) },
                };
                shared.send_to(id, &[reply], |_| {});
            });
            vec![]
        }
        FromApp::ChangePatch { thread, path } => {
            let folder = match source.folder_of(&thread) {
                Ok(Some(f)) => f,
                Ok(None) => return vec![ToApp::ChangePatch { thread, path, patch: None, error: Some("This thread has no folder on the Mac.".into()) }],
                Err(e) => return failed(e),
            };
            let shared = shared.clone();
            std::thread::spawn(move || {
                let reply = match files::change_patch(&folder, &path) {
                    Ok(patch) if patch.len() > MAX_PATCH => ToApp::ChangePatch { thread, path, patch: None, error: Some("This diff is too big to show here.".into()) },
                    Ok(patch) => ToApp::ChangePatch { thread, path, patch: Some(patch), error: None },
                    Err(error) => ToApp::ChangePatch { thread, path, patch: None, error: Some(error) },
                };
                shared.send_to(id, &[reply], |_| {});
            });
            vec![]
        }
        // Written out aside (a second or two on the Mac's model), then sent to this client alone.
        FromApp::Transcribe { key, thread, audio } => {
            let Some(voice) = shared.voice.clone() else { return vec![ToApp::Transcript { key, text: None, error: Some("This Mac can't write out speech.".into()) }] };
            let Some(audio) = decode_base64(&audio).map(|b| pcm16(&b)) else { return vec![ToApp::Transcript { key, text: None, error: Some("The recording couldn't be read.".into()) }] };
            if audio.len() > MAX_AUDIO_SAMPLES {
                return vec![ToApp::Transcript { key, text: None, error: Some("The recording is longer than ten minutes.".into()) }];
            }
            // Words to expect: the project's name, as the Mac's own mic gives it.
            let glossary = thread.and_then(|t| source.folder_of(&t).ok().flatten()).and_then(|f| Path::new(&f).file_name().map(|n| format!("{}, Claude.", n.to_string_lossy()))).unwrap_or_default();
            let shared = shared.clone();
            std::thread::spawn(move || {
                let reply = match voice.transcribe(audio, glossary) {
                    Ok(text) => ToApp::Transcript { key, text: Some(text), error: None },
                    Err(error) => ToApp::Transcript { key, text: None, error: Some(error) },
                };
                shared.send_to(id, &[reply], |_| {});
            });
            vec![]
        }
        FromApp::Diagram { key, source } => match diagram::draw(&source) {
            Ok(drawing) => vec![ToApp::Diagram { key, drawing: Some(drawing), error: None }],
            Err(error) => vec![ToApp::Diagram { key, drawing: None, error: Some(error) }],
        },
        FromApp::SubscribeThread { thread, limit, known, known_rev, slim, patches, lean } => {
            let limit = limit.unwrap_or(DEFAULT_ROWS).clamp(1, MAX_ROWS);
            // Cut for the transcript from now on, or whole (`slim`): each row as it goes out; a
            // growing reply as what it grew by (`patches`).
            set(&|c| {
                c.outbox.set_slim(slim);
                c.outbox.set_lean(lean);
                c.outbox.rows_anew(&thread);
                c.patches = patches;
            });
            // Its browser in a few words, once it's watched.
            if shared.hub.is_some() {
                let shared = shared.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(50));
                    push_summaries(&shared, id);
                });
            }
            // With the engine: a thread nobody's working in from what's saved; a busy one's
            // snapshot, in order with its changes, from `follow`.
            if let Some(engine) = &shared.engine {
                if idle(shared, &thread) {
                    match open_saved(id, &thread, limit, known, known_rev, shared, source) {
                        Ok(true) => return vec![],
                        Ok(false) => {}
                        Err(e) => return failed(e),
                    }
                }
                set(&|c| c.watch(&thread, false));
                engine.send(yh_engine::Command::Snapshot { thread, limit: limit as usize, tag: id, known: known.map(|k| k.max(0) as usize) });
                return vec![];
            }
            // Watch first, then read: a row written in between comes twice, and `rev` sorts it out.
            set(&|c| c.watch(&thread, true));
            let count = match source.count(&thread) {
                Ok(n) => n,
                Err(e) => return failed(e),
            };
            let first_seq = (count - limit).max(0);
            let live = shared.live.lock().unwrap().get(&thread).cloned().unwrap_or_default();
            match source.rows(&thread, first_seq, count) {
                Ok(mut rows) => {
                    shared.link(source, &thread, &mut rows);
                    if slim {
                        rows.iter_mut().for_each(slim::slim);
                    }
                    if lean {
                        rows.iter_mut().for_each(slim::lean);
                    }
                    vec![ToApp::Snapshot { thread: thread.clone(), first_seq, count, rows, saved_rev: None }, ToApp::Live { thread, live }]
                }
                Err(e) => failed(e),
            }
        }
        FromApp::UnsubscribeThread { thread: Some(thread) } => {
            set(&|c| {
                c.watching.retain(|(t, _)| *t != thread);
                c.outbox.forget(&thread);
            });
            vec![]
        }
        FromApp::UnsubscribeThread { thread: None } => {
            set(&|c| {
                for (t, _) in c.watching.drain(..) {
                    c.outbox.forget(&t);
                }
            });
            vec![]
        }
        FromApp::WatchBrowser { thread, width } => {
            let Some(hub) = &shared.hub else { return vec![ToApp::Error { message: "This Mac doesn't show its browser to phones.".into() }] };
            let key = shared.hub_key(id);
            hub.unwatch(key);
            hub.watch(key, &thread, width.unwrap_or(1200).clamp(320, 2400));
            hub.poke(&thread);
            set(&|c| c.browser = Some(browser::Watch { thread: thread.clone(), sent: 0, acked: 0, sent_at: None, state: None }));
            push_browser(shared, id);
            vec![]
        }
        FromApp::UnwatchBrowser => {
            if let Some(hub) = &shared.hub {
                hub.unwatch(shared.hub_key(id));
            }
            set(&|c| c.browser = None);
            vec![]
        }
        FromApp::BrowserAck { seq } => {
            set(&|c| {
                if let Some(w) = c.browser.as_mut() {
                    w.acked = w.acked.max(seq);
                }
            });
            push_browser(shared, id);
            vec![]
        }
        FromApp::Page { thread, before_seq, limit, slim, lean } => {
            let limit = limit.unwrap_or(DEFAULT_ROWS).clamp(1, MAX_ROWS);
            match source.rows(&thread, (before_seq - limit).max(0), before_seq) {
                Ok(mut rows) => {
                    shared.link(source, &thread, &mut rows);
                    if slim {
                        rows.iter_mut().for_each(slim::slim);
                    }
                    if lean {
                        rows.iter_mut().for_each(slim::lean);
                    }
                    vec![ToApp::PageRows { thread, rows }]
                }
                Err(e) => failed(e),
            }
        }
        action => {
            if let (FromApp::BrowserInput { thread, .. }, Some(hub)) = (&action, &shared.hub) {
                hub.poke(thread);
            }
            let id = action.action_id().map(str::to_string);
            let makes_project = matches!(action, FromApp::AddProject { .. });
            // The page may have moved on since: input sent again would land on something else.
            let known_by = id.as_deref().filter(|_| !matches!(action, FromApp::BrowserInput { .. }));
            let answer = match &shared.actions {
                None => Answer::error("This server only reads."),
                Some(actions) => shared.answered.once(known_by, || match to_action(action, local, &shared.data_dir) {
                    Err(e) => Asking::Answered(Answer::error(e)),
                    Ok(action) => {
                        // Taken on the app's main thread, as a click: answered within a frame or two.
                        let (reply, answer) = flume::bounded(1);
                        match actions.send(Asked { action, reply }) {
                            Ok(()) => Asking::Waiting { reply: answer, makes_project },
                            Err(_) => Asking::NotTaken(Answer::error("The app is gone.")),
                        }
                    }
                }),
            };
            answer_messages(id, answer)
        }
    }
}

/// What a client is told of its action: `done` when it gave it an ID, else only what went wrong.
fn answer_messages(id: Option<String>, answer: Answer) -> Vec<ToApp> {
    let Answer { error, thread, project } = answer;
    match id {
        Some(id) => vec![ToApp::Done { id, error, thread, project }],
        None => error.map(|message| vec![ToApp::Error { message }]).unwrap_or_default(),
    }
}

/// Files named by path on the Mac (the command line's), as the composer attaches them: pictures
/// read, to go inline, the rest by path. Only over the local socket.
fn local_files(paths: Vec<String>, local: bool) -> Result<(Vec<(String, Vec<u8>)>, Vec<PathBuf>), String> {
    let (mut images, mut files) = (vec![], vec![]);
    if paths.is_empty() {
        return Ok((images, files));
    }
    if !local {
        return Err("Files on the Mac can be named only from its command line.".into());
    }
    for p in paths {
        let path = PathBuf::from(&p);
        if !path.is_absolute() {
            return Err(format!("Give the whole path: {p}"));
        }
        let meta = std::fs::metadata(&path).map_err(|_| format!("No such file: {p}"))?;
        match picture_type(&p) {
            Some(media_type) if meta.is_file() && meta.len() <= MAX_PICTURE => {
                let bytes = std::fs::read(&path).map_err(|e| format!("{p}: {e}"))?;
                images.push((media_type.to_string(), bytes));
            }
            _ => files.push(path),
        }
    }
    Ok((images, files))
}

/// Files sent whole from the phone (feature `uploads`), written to `attachments/phone/<uuid>/<name>`
/// in the data folder: from there they go as files attached on the Mac do (copied in with the
/// thread's attachments, Claude told where). Ones staged over a week ago are cleared first.
fn save_uploads(data_dir: &Path, uploads: Vec<wire::Upload>) -> Result<Vec<PathBuf>, String> {
    if uploads.is_empty() {
        return Ok(vec![]);
    }
    let staging = data_dir.join("attachments").join("phone");
    if let Ok(entries) = std::fs::read_dir(&staging) {
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(7 * 24 * 3600);
        for e in entries.flatten() {
            if e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t < old) {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
    let mut total = 0;
    let mut paths = vec![];
    for u in uploads {
        let bytes = decode_base64(&u.data).ok_or_else(|| format!("{} couldn't be read.", u.name))?;
        total += bytes.len();
        if total > wire::features::MAX_UPLOAD_BYTES {
            return Err(format!("Files can be up to {} MB together.", wire::features::MAX_UPLOAD_BYTES >> 20));
        }
        let name = upload_name(&u.name);
        let dir = staging.join(yh_core::library::new_uuid());
        std::fs::create_dir_all(&dir).map_err(|e| format!("{name}: {e}"))?;
        let path = dir.join(&name);
        std::fs::write(&path, bytes).map_err(|e| format!("{name}: {e}"))?;
        paths.push(path);
    }
    Ok(paths)
}

/// An uploaded file's name as it's saved: its last part only, never hidden or empty.
fn upload_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or("").trim().trim_start_matches('.');
    let clean: String = last.chars().filter(|c| !c.is_control() && *c != ':').take(200).collect();
    if clean.is_empty() { "file".into() } else { clean }
}

/// A client's action as the app takes it; its pictures decoded, its files read.
fn to_action(m: FromApp, local: bool, data_dir: &Path) -> Result<Action, String> {
    use FromApp as F;
    let only_local = |what: &str| if local { Ok(()) } else { Err(format!("{what} only from the Mac's command line.")) };
    Ok(match m {
        F::Send { thread, text, now, images, files, timing, uploads, .. } => {
            let mut images: Vec<(String, Vec<u8>)> = images.into_iter().map(|i| decode_base64(&i.data).map(|bytes| (i.media_type, bytes)).ok_or_else(|| "A picture couldn't be read.".to_string())).collect::<Result<_, _>>()?;
            let (more, mut files) = local_files(files, local)?;
            images.extend(more);
            files.extend(save_uploads(data_dir, uploads)?);
            let timing = timing.as_deref().and_then(yh_core::claude::Timing::from_name);
            Action::Send { thread, text, now, images, files, timing }
        }
        F::AddProject { path, .. } => {
            only_local("Projects can be added")?;
            if !Path::new(&path).is_dir() {
                return Err(format!("No such folder: {path}"));
            }
            Action::AddProject { path }
        }
        F::Show { thread, project, draft, files, .. } => {
            only_local("The window can be shown")?;
            let files = files.into_iter().map(PathBuf::from).collect();
            Action::Show { thread, project, draft, files }
        }
        F::TriggerAutomation { name, data, files, .. } => {
            if !files.is_empty() {
                only_local("Files on the Mac can be passed to automations")?;
            }
            Action::TriggerAutomation { name, data, files }
        }
        F::RunAutomation { automation_id, data, .. } => Action::RunAutomation { automation_id, data },
        F::ToggleAutomation { automation_id, enabled, .. } => Action::ToggleAutomation { automation_id, enabled },
        F::PauseAllAutomations { paused, .. } => Action::PauseAllAutomations { paused },
        F::SetHideAutomationThreads { hide, .. } => Action::SetHideAutomationThreads { hide },
        F::SaveAutomation { draft, .. } => Action::SaveAutomation { draft },
        F::DeleteAutomation { automation_id, .. } => Action::DeleteAutomation { automation_id },
        F::Stop { thread, .. } => Action::Stop { thread },
        F::StopLoop { thread, .. } => Action::StopLoop { thread },
        F::Respond { thread, request_id, allow, .. } => Action::Respond { thread, request_id, allow },
        F::Withdraw { thread, message, .. } => Action::Withdraw { thread, message },
        F::SendNow { thread, message, .. } => Action::SendNow { thread, message },
        F::Answer { thread, request_id, answers, .. } => Action::Answer { thread, request_id, answers },
        F::SkipQuestion { thread, request_id, .. } => Action::SkipQuestion { thread, request_id },
        F::ApprovePlan { thread, request_id, mode, feedback, .. } => Action::ApprovePlan { thread, request_id, mode, feedback },
        F::KeepPlanning { thread, request_id, feedback, .. } => Action::KeepPlanning { thread, request_id, feedback },
        F::AnswerQuestion { thread, request_id, accept, .. } => Action::AnswerQuestion { thread, request_id, accept },
        F::NewThread { project, text, model, effort, mode, files, agent, images, uploads, .. } => {
            let mut images: Vec<(String, Vec<u8>)> = images.into_iter().map(|i| decode_base64(&i.data).map(|bytes| (i.media_type, bytes)).ok_or_else(|| "A picture couldn't be read.".to_string())).collect::<Result<_, _>>()?;
            let (more, mut files) = local_files(files, local)?;
            images.extend(more);
            files.extend(save_uploads(data_dir, uploads)?);
            let agent = agent.filter(|a| !a.is_empty() && a != "claude");
            if let Some(a) = &agent
                && yh_core::agents::Agent::from_id(Some(a)) == yh_core::agents::Agent::Claude
            {
                return Err(format!("No agent named {a}."));
            }
            Action::NewThread { project, text, model, effort, mode, agent, images, files }
        }
        F::SetModel { thread, model, .. } => Action::SetModel { thread, model },
        F::SetEffort { thread, effort, .. } => Action::SetEffort { thread, effort },
        F::AskAside { thread, text, .. } => Action::AskAside { thread, text },
        F::SetMode { thread, mode, .. } => {
            if !MODES.contains(&mode.as_str()) {
                return Err(format!("No permission mode named {mode}."));
            }
            Action::SetMode { thread, mode }
        }
        F::Rename { thread, title, .. } => Action::Rename { thread, title },
        F::Pin { thread, on, .. } => Action::Pin { thread, on },
        F::Settle { thread, on, .. } => Action::Settle { thread, on },
        F::Delete { thread, .. } => Action::Delete { thread },
        F::BrowserInput { thread, input, .. } => Action::Browser { thread, input },
        F::WatchBrowser { .. } | F::UnwatchBrowser | F::BrowserAck { .. } | F::SubscribeApp { .. } | F::SubscribeThread { .. } | F::UnsubscribeThread { .. } | F::Page { .. } | F::ToolResult { .. } | F::SettledThreads { .. } | F::Commands { .. } | F::Subagent { .. } | F::Media { .. } | F::Diagram { .. } | F::Search { .. } | F::Files { .. } | F::Pulls { .. } | F::Pull { .. } | F::MergePull { .. } | F::PullFiles { .. } | F::PullPatch { .. } | F::ListDir { .. } | F::ReadFile { .. } | F::Changes { .. } | F::ChangePatch { .. } | F::Transcribe { .. } | F::Unknown => return Err("Not an action.".into()),
    })
}

/// 16-bit little-endian samples as -1…1.
fn pcm16(bytes: &[u8]) -> Vec<f32> {
    bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0).collect()
}

/// Standard base64 (padding optional, whitespace skipped); None if it isn't.
fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let value = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        } as u32)
    };
    let digits: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace() && *b != b'=').collect();
    let mut out = Vec::with_capacity(digits.len() * 3 / 4);
    for chunk in digits.chunks(4) {
        let mut n = 0u32;
        for (i, c) in chunk.iter().enumerate() {
            n |= value(*c)? << (18 - 6 * i);
        }
        let bytes = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
        match chunk.len() {
            4 => out.extend_from_slice(&bytes),
            3 => out.extend_from_slice(&bytes[..2]),
            2 => out.push(bytes[0]),
            _ => return None,
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn decodes_base64() {
        assert_eq!(super::decode_base64("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(super::decode_base64("aGVsbG8gd29ybGQ").unwrap(), b"hello world");
        assert!(super::decode_base64("a$b").is_none());
    }

    #[test]
    fn uploads_are_staged_under_their_own_names() {
        let dir = std::env::temp_dir().join(format!("yh-server-uploads-{}", std::process::id()));
        let up = |name: &str, data: &str| yh_proto::Upload { name: name.into(), data: data.into() };
        let paths = super::save_uploads(&dir, vec![up("report.pdf", "aGVsbG8="), up("../../.zshrc", "aGk=")]).unwrap();
        assert_eq!(paths.len(), 2);
        assert!(paths.iter().all(|p| p.starts_with(dir.join("attachments/phone"))));
        assert_eq!(paths[0].file_name().unwrap(), "report.pdf");
        assert_eq!(std::fs::read(&paths[0]).unwrap(), b"hello");
        assert_eq!(paths[1].file_name().unwrap(), "zshrc");
        assert!(super::save_uploads(&dir, vec![up("x", "a$b")]).is_err());
        assert_eq!(super::upload_name(""), "file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn jobs_go_out_with_their_agent_and_count_in_the_list() {
        let mut jobs = yh_core::jobs::Jobs::default();
        assert!(super::jobs_of(&jobs).is_empty());
        jobs.start_agent(Some("a1".into()), "toolu_a".into(), "Survey the docs".into());
        jobs.agent_activity("toolu_a", "Reading a.md");
        jobs.start("b1".into(), Some("toolu_b".into()), Some("Bash"), "npm run dev".into(), true, None);
        jobs.start("b2".into(), None, Some("Bash"), "cargo test".into(), true, Some(("a1".into(), Some("toolu_a".into()))));
        jobs.start("b3".into(), None, Some("Bash"), "make".into(), false, None);
        let wire = super::jobs_of(&jobs);
        let kinds: Vec<(&str, &str, Option<&str>)> = wire.iter().map(|j| (j.id.as_str(), j.kind.as_str(), j.agent.as_deref())).collect();
        assert_eq!(kinds, [("a1", "agent", None), ("b1", "command", None), ("b2", "command", Some("a1")), ("b3", "command", None)]);
        assert_eq!(wire[0].last_line.as_deref(), Some("Reading a.md"));
        // Whole seconds: the same while it runs, so nothing goes out until something changes.
        assert_eq!(wire, super::jobs_of(&jobs));
        // The agent and the thread's own background command; not the agent's, nor the foreground one.
        let live = super::wire::Live { jobs: wire, ..Default::default() };
        assert_eq!(super::background_of(&live), 2);
    }

    fn thread(jobs: u32) -> super::Thread {
        super::Thread { id: "t1".into(), project_id: "p".into(), title: "T".into(), created_at: 0.0, updated_at: 0.0, pinned: false, settled: false, model: None, effort: None, active: true, running: true, waiting: false, jobs, agent: None, automation_id: None, parent_id: None, settled_at: None, wake_loop: None }
    }

    /// A `settled_later` client's whole list has each project's newest settled threads, the
    /// rest counted; threads not settled all come, and nobody else's list is cut.
    #[test]
    fn settled_threads_come_later() {
        let t = |id: &str, project: &str, settled: Option<f64>| super::Thread { id: id.into(), project_id: project.into(), settled: settled.is_some(), settled_at: settled, ..thread(0) };
        let mut threads: Vec<super::Thread> = (0..8).map(|i| t(&format!("s{i}"), "p", Some(i as f64))).collect();
        threads.push(t("live", "p", None));
        threads.extend((0..3).map(|i| t(&format!("q{i}"), "q", Some(i as f64))));
        let super::ToApp::Threads { threads: got, settled_more, .. } = super::whole_list(vec![], threads.clone(), None, true) else { panic!() };
        let ids: Vec<&str> = got.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["s3", "s4", "s5", "s6", "s7", "live", "q0", "q1", "q2"], "the newest settled, in list order");
        assert_eq!(settled_more, [("p".to_string(), 3)].into_iter().collect());
        let super::ToApp::Threads { threads: all, settled_more, .. } = super::whole_list(vec![], threads.clone(), None, false) else { panic!() };
        assert_eq!((all.len(), settled_more.len()), (threads.len(), 0));
    }

    /// A list a client holds from a while ago comes back as what changed since; one never
    /// seen, or from before the projects changed, doesn't.
    #[test]
    fn a_held_list_is_brought_up_to_date() {
        let shared = super::Shared::default();
        let t = |id: &str, title: &str| super::Thread { id: id.into(), title: title.into(), ..thread(0) };
        let projects = vec![super::Project { id: "p".into(), name: "P".into(), mode: None, path: None }];
        let a = vec![t("a", "A"), t("b", "B"), t("c", "C")];
        super::remember_list(&shared, &projects, &a);
        let held = super::list_hash(&projects, &a);
        // Working in a thread doesn't move the hash; renaming, adding and removing do.
        let b = vec![super::Thread { running: false, jobs: 3, ..t("a", "A") }, t("b", "B2"), t("d", "D")];
        super::remember_list(&shared, &projects, &b);
        let now = super::list_hash(&projects, &b);
        let Some(super::ToApp::ThreadsDelta { upserted, removed, live, hash }) = super::list_delta(&shared, &held, &projects, &b, &now) else { panic!() };
        assert_eq!(upserted.iter().map(|t| t.title.as_str()).collect::<Vec<_>>(), ["B2", "D"]);
        assert_eq!((removed, hash), (vec!["c".to_string()], now.clone()));
        assert_eq!(live.iter().find(|l| l.id == "a").map(|l| l.jobs), Some(3), "what's working comes with it");
        assert!(super::list_delta(&shared, "0123456789abcdef", &projects, &b, &now).is_none());
        let moved = vec![super::Project { name: "Renamed".into(), ..projects[0].clone() }];
        assert!(super::list_delta(&shared, &held, &moved, &b, &now).is_none());
    }

    /// How many `thread_upserted` wait for the app subscriber (taken).
    fn upserts(outbox: &super::outbox::Outbox) -> usize {
        outbox.take().iter().filter(|m| m.contains("thread_upserted")).count()
    }

    /// Background jobs coming or going all at once go out at once; a count changing between
    /// non-zero numbers at most every 5 s, its newest value on the next look after.
    #[test]
    fn job_counts_between_non_zero_numbers_go_out_every_5_s() {
        use std::time::{Duration, Instant};
        let shared = super::Shared::default();
        let (outbox, _waits) = super::outbox::Outbox::new().unwrap();
        let rx = std::sync::Arc::new(outbox);
        shared.clients.lock().unwrap().insert(1, super::Client { outbox: rx.clone(), app: true, watching: vec![], browser: None, summaries: Default::default(), patches: false, threads_live: false, settled_later: false });
        let t0 = Instant::now();
        super::tell_threads(&shared, vec![], vec![thread(0)], vec![], t0);
        assert_eq!(upserts(&rx), 1);
        super::tell_threads(&shared, vec![thread(2)], vec![], vec![], t0 + Duration::from_millis(100));
        assert_eq!(upserts(&rx), 1, "0 -> 2: at once");
        for (i, jobs) in [1, 2, 1, 2, 1].into_iter().enumerate() {
            super::tell_threads(&shared, vec![thread(jobs)], vec![], vec![], t0 + Duration::from_millis(600 + 500 * i as u64));
        }
        assert_eq!(upserts(&rx), 0, "2 <-> 1 within 5 s: held");
        super::tell_threads(&shared, vec![thread(1)], vec![], vec![], t0 + Duration::from_millis(5200));
        assert_eq!(upserts(&rx), 1, "the newest, once 5 s passed");
        super::tell_threads(&shared, vec![thread(0)], vec![], vec![], t0 + Duration::from_millis(5300));
        assert_eq!(upserts(&rx), 1, "1 -> 0: at once");
    }

    /// A `threads_live` phone draws a working thread as working, not its count of jobs: a count
    /// moving between non-zero numbers while it works isn't sent; it comes with the next change.
    #[test]
    fn a_working_threads_job_count_waits_for_its_next_change() {
        use std::time::{Duration, Instant};
        let shared = super::Shared::default();
        let (outbox, _waits) = super::outbox::Outbox::new().unwrap();
        let rx = std::sync::Arc::new(outbox);
        shared.clients.lock().unwrap().insert(1, super::Client { outbox: rx.clone(), app: true, watching: vec![], browser: None, summaries: Default::default(), patches: false, threads_live: true, settled_later: false });
        let t0 = Instant::now();
        super::tell_threads(&shared, vec![], vec![thread(0)], vec![], t0);
        rx.take();
        super::tell_threads(&shared, vec![thread(2)], vec![], vec![], t0 + Duration::from_millis(100));
        assert_eq!(rx.take().len(), 1, "0 -> 2: at once");
        super::tell_threads(&shared, vec![thread(1)], vec![], vec![], t0 + Duration::from_secs(6));
        assert!(rx.take().is_empty(), "2 -> 1 while working: not drawn");
        let idle = super::Thread { running: false, active: false, ..thread(1) };
        super::tell_threads(&shared, vec![idle], vec![], vec![], t0 + Duration::from_secs(7));
        let out = rx.take();
        assert!(out.len() == 1 && out[0].contains("threads_live") && out[0].contains(r#""jobs":1"#) && !out[0].contains("running"), "{out:?}");
    }

    /// With the engine, the poller reads the list and settings again only once the database
    /// changed: a quiet app with a phone connected reads nothing (it read it every 0.5 s).
    #[test]
    fn the_list_is_read_again_only_when_the_database_changed() {
        use std::sync::atomic::Ordering;
        use std::time::Duration;
        let dir = std::env::temp_dir().join(format!("yh-server-listings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = std::sync::Arc::new(yh_core::db::Database::open(&dir).unwrap());
        let thread = |title: &str| yh_core::db::ThreadRecord { id: "t1".into(), project_id: "p1".into(), updated_at: Some(1.0), session_id: None, json: format!(r#"{{"title":"{title}"}}"#).into_bytes() };
        let state = |title: &str| yh_core::db::StateRows { projects: vec![("p1".into(), br#"{"name":"p"}"#.to_vec())], threads: vec![thread(title)], ..Default::default() };
        db.save_state(state("one"));
        db.flush();
        let engine = yh_engine::start(Some(db.clone()));
        let (actions, _asked) = flume::unbounded();
        let (shared, _options) = super::start(dir.clone(), super::Options::default(), Some(super::Links { engine, actions, browser: None, voice: None })).unwrap();
        let (outbox, _waits) = super::outbox::Outbox::new().unwrap();
        shared.clients.lock().unwrap().insert(1, super::Client { outbox: std::sync::Arc::new(outbox), app: true, watching: vec![], browser: None, summaries: Default::default(), patches: false, threads_live: false, settled_later: false });
        std::thread::sleep(Duration::from_millis(2500));
        let quiet = shared.listings.load(Ordering::SeqCst);
        assert!(quiet <= 1, "read {quiet} times in 2.5 s with nothing changed");
        db.save_state(state("two"));
        db.flush();
        std::thread::sleep(Duration::from_millis(1600));
        assert!(shared.listings.load(Ordering::SeqCst) > quiet, "read again once it changed");
        assert_eq!(shared.listing.lock().unwrap().1[0].title, "two");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `subagent_from`: steps from the one asked on, numbered as they were ever logged (old ones
    /// drop off the log); the prompt only on the first ask.
    #[test]
    fn a_sub_agent_sends_only_the_steps_since() {
        use yh_core::thread_run::{SubStep, Subagent};
        let mut sub = Subagent::new("Survey".into());
        // 500 logged, the newest 200 kept: steps 300..500.
        sub.log = (300..500).map(|i| SubStep { tool: Some("Read".into()), id: format!("s{i}"), text: format!("step {i}"), result: Some("ok".into()), is_error: false }).collect();
        sub.logged = 500;
        let input = Some(r#"{"description":"Survey","prompt":"Read everything"}"#);
        let (whole, first) = super::subagent_run(&sub, input, None);
        assert_eq!((whole.steps.len(), first, whole.prompt.as_deref()), (200, None, Some("Read everything")));
        let (since, first) = super::subagent_run(&sub, input, Some(499));
        assert_eq!((since.steps.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(), first, since.prompt), (vec!["step 499"], Some(499), None));
        let (gone, first) = super::subagent_run(&sub, input, Some(100));
        assert_eq!((gone.steps.len(), first, gone.steps[0].text.as_str()), (200, Some(300), "step 300"), "dropped off: all that's kept");
        let (none, first) = super::subagent_run(&sub, input, Some(600));
        assert_eq!((none.steps.len(), first), (0, Some(500)));
        let (start, first) = super::subagent_run(&sub, input, Some(0));
        assert_eq!((start.steps.len(), first, start.prompt.is_some()), (200, Some(300), true));
    }

    /// A sub-agent's call with a long run and a big result, as the engine holds it mid-turn.
    fn heavy_row() -> yh_core::thread_run::TranscriptRow {
        use yh_core::thread_run::{SubStep, Subagent, TranscriptRow};
        let mut data = yh_core::library::EntryData::new("toolu_1", yh_core::library::Kind::Tool, "");
        data.tool_name = Some("Agent".into());
        data.tool_input = Some(serde_json::json!({"description": "Survey", "prompt": "x".repeat(20_000), "subagent_type": "Explore"}).to_string());
        data.tool_result = Some("result line\n".repeat(90_000));
        let mut sub = Subagent::new("Survey".into());
        sub.log = (0..200).map(|i| SubStep { tool: Some("Read".into()), id: format!("s{i}"), text: format!("{{\"file_path\":\"/src/{i}.rs\"}}"), result: Some("fn main() {}\n".repeat(400)), is_error: false }).collect();
        sub.steps = 200;
        TranscriptRow { seq: 7, data, live: true, sub: Some(sub), date: Some(1.0), delivery: None }
    }

    /// What a heavy row costs to turn into a wire row, per streamed copy.
    #[test]
    fn a_heavy_row_is_cheap_to_send() {
        let r = heavy_row();
        let w = super::wire_row(&r, 9);
        assert_eq!((w.seq, w.rev, w.kind.as_str(), w.tool_name.as_deref()), (7, 9, "tool", Some("Agent")));
        assert_eq!(w.tool_result.as_ref().map(|t| t.chars().count()), Some(yh_proto::RESULT_LIMIT));
        assert_eq!(w.tool_input.as_ref().map(|t| t.chars().count()), Some(yh_proto::INPUT_LIMIT));
        assert_eq!(w.tool_result_length, Some(12 * 90_000));
        assert_eq!(w.tool_is_error, Some(false));
        assert_eq!(w.subagent.as_ref().map(|s| (s.description.as_str(), s.agent_type.as_deref(), s.tool_uses)), Some(("Survey", Some("Explore"), Some(200))));
        let start = std::time::Instant::now();
        for _ in 0..100 {
            std::hint::black_box(super::wire_row(&r, 9));
        }
        let each = start.elapsed() / 100;
        eprintln!("wire_row of a heavy row: {each:?}");
        assert!(each < std::time::Duration::from_micros(300), "{each:?} per copy");
    }
}

/// A ping on the wire: a frame header, no payload.
const PING_BYTES: u64 = 2;

/// The biggest message a client may send, inflated: as tungstenite's own limit.
const MAX_MESSAGE: usize = 64 << 20;

/// Sends one message now (the socket still blocking).
fn write<S: Read + Write>(ws: &mut WebSocket<S>, z: &mut Option<deflate::Deflate>, zs: &mut Option<zstd_codec::Zstd>, message: &ToApp) -> Result<(), String> {
    put(ws, z, zs, vec![serde_json::to_string(message).expect("messages serialize")])?;
    ws.flush().map_err(|e| e.to_string())
}

/// Queues messages' text for the socket: a frame each, compressed for a client that agreed to it,
/// or all in one binary frame of the connection's Zstandard stream (`zstd`). A socket that can't
/// take it yet keeps it (tungstenite holds what wasn't written).
fn put<S: Read + Write>(ws: &mut WebSocket<S>, z: &mut Option<deflate::Deflate>, zs: &mut Option<zstd_codec::Zstd>, texts: Vec<String>) -> Result<(), String> {
    if texts.is_empty() {
        return Ok(());
    }
    if let Some(zs) = zs {
        let frame = zs.compress(texts.iter().map(|t| t.as_bytes()));
        return match ws.write(Message::binary(frame)) {
            Ok(()) => Ok(()),
            Err(tungstenite::Error::Io(e)) if e.kind() == ErrorKind::WouldBlock => Ok(()),
            Err(e) => Err(e.to_string()),
        };
    }
    for text in texts {
        put_one(ws, z, text)?;
    }
    Ok(())
}

fn put_one<S: Read + Write>(ws: &mut WebSocket<S>, z: &mut Option<deflate::Deflate>, text: String) -> Result<(), String> {
    use tungstenite::protocol::frame::{Frame, coding::{Data, OpCode}};
    let message = match z {
        Some(z) => {
            let mut frame = Frame::message(z.compress(text.as_bytes()), OpCode::Data(Data::Text), true);
            frame.header_mut().rsv1 = true;
            Message::Frame(frame)
        }
        None => Message::text(text),
    };
    match ws.write(message) {
        Ok(()) => Ok(()),
        Err(tungstenite::Error::Io(e)) if e.kind() == ErrorKind::WouldBlock => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

fn name_of(directory: &Path) -> String {
    directory.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// `%20` and `+` back to what they stand for (a phone's name in the pairing link).
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                match u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16) {
                    Ok(b) => {
                        out.push(b);
                        i += 2;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
