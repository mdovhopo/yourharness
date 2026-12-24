//! The messages YourHarness and its clients trade (the phone app, the `watch` example): JSON
//! text frames tagged with `type`. The phone's development server spoke the first version
//! (docs/mobile.md, "The wire"); this one adds what the engine knows live (a thread working, what
//! waits on you, the queue) and what a client may ask (send, stop, allow or deny, withdraw, send
//! now). Additions only, so a client of either version reads the other. Unknown messages and
//! fields are ignored on both sides.

use serde::{Deserialize, Serialize};

/// 2: `live`, `done`, the actions, a thread's `running` and `waiting`.
/// 3: answering questions and plans, MCP questions, new threads, model, effort and mode, thread
/// actions, whole tool output, photos with a message, `options`, and `done` once the app took
/// the action (with the thread it made).
/// 4: a row's sub-agent summary, a sub-agent's whole run, a row's pictures, a diagram drawn.
/// 5: search across threads, files for `@`, slash commands in `options`, usage limits, asking on
/// the side, and a snapshot from what the client already holds.
/// 6: one PR in full (`pull`: its description, checks, comments and reviews) and merging it
/// (`merge_pull`), for reviewing a PR on the phone; its files changed (`pull_files`) and each
/// one's diff (`pull_patch`).
/// 7: a thread's browser on the phone: what it shows streamed as pictures (`watch_browser`,
/// `browser`, `browser_frame`, `browser_ack`), and taps, scrolls, typing and going places sent
/// back (`browser_input`).
/// 8: a thread's folder, read only: its tree (`list_dir`), a file a page of lines at a time,
/// coloured (`read_file`), what's changed in it since the last commit (`changes`) and each one's
/// diff (`change_patch`); the files a reply names, on its row (`files`), for links.
/// 9: what you said on the phone, written out by the Mac's voice model (`transcribe`,
/// `transcript`).
/// 10: the command line (`yh`, over the app's local socket only): a project's folder, files by
/// path with `send` and `new_thread`, `add_project`, `show` (the Mac's window), the app's
/// `version` in `hello`.
/// 11: other agents (Antigravity): a thread's `agent`, each agent's models in `options`
/// (`agents`) and its limits in `limits`, and `new_thread` on an agent, with pictures.
/// 12: automations on the phone: `automation_id` on threads, `automations` pushed with global
/// pause and hide-threads flags, and remote `run_automation`, `toggle_automation`,
/// `pause_all_automations`, `set_hide_automation_threads`, `save_automation`, `delete_automation`.
/// 13: a thread's `parent_id`, the thread whose agent started it, so the phone lists it under.
/// 14: a thread's `/loop` (`loop` on `thread` and `live`: its next run, how often, why) and
/// `stop_loop`. Rows whose id starts with `auto-` are where Claude went on by itself (a job's
/// end, a loop's tick): a marker line, not a message of yours.
/// 15: what sending does while Claude works: `queue_while_working` in `options` (the Mac's
/// setting), and `timing` on `send` (`steer` or `queue`) for the other one.
/// 17: what the Mac's new threads start with (`defaults` in `options`): the agent, Claude's
/// model and effort, as its Settings have them.
pub const PROTOCOL: u32 = 17;

/// Where the app listens for the command line (`yh`): `yh.sock` in its data folder, or, when
/// that path is too long for a socket, one in the temporary folder named after it.
pub fn local_socket(data_dir: &std::path::Path) -> std::path::PathBuf {
    let path = data_dir.join("yh.sock");
    // A socket's path holds at most 104 bytes on macOS.
    if path.as_os_str().len() < 100 {
        return path;
    }
    // FNV-1a: the same name in every process, unlike `DefaultHasher`'s.
    let hash = data_dir.as_os_str().as_encoded_bytes().iter().fold(0xcbf29ce484222325u64, |h, b| (h ^ *b as u64).wrapping_mul(0x100000001b3));
    std::env::temp_dir().join(format!("yh-{hash:016x}.sock"))
}

/// A slash command the composer offers: `/name hint`, and what it does.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SlashCommand {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hint: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

/// The Claude subscription a Mac's `claude` is signed in with: whose limits they are.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Subscription {
    /// "Claude Max", "Claude Pro", "API key".
    pub plan: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org: Option<String>,
}

/// The Mac's battery, as its menu bar shows it (0.1.11 and later; a Mac without one never says).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Power {
    /// 0 to 100.
    pub percent: u8,
    pub charging: bool,
    /// On a charger, charging or not (full, or held back by Optimized Charging).
    pub plugged_in: bool,
}

/// A usage window: how much of it is used (0 to 1) and when it starts over.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LimitWindow {
    /// `five_hour`, `seven_day`, `seven_day_opus`…
    pub name: String,
    pub used: f64,
    /// Seconds since 1970.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<f64>,
}

/// One open PR as a project's page lists it (protocol 5): in a stack (`stack` is its bottom PR's
/// `repo#number`, `depth` how far up), in a section (`review`: waits for your review, `mine`,
/// `others`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PullInfo {
    /// `owner/repo`.
    pub repo: String,
    pub number: u64,
    pub title: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    pub draft: bool,
    /// `approved`, `changesRequested`, `required` or empty.
    #[serde(default)]
    pub review: String,
    /// `passing`, `failing`, `pending` or empty.
    #[serde(default)]
    pub checks: String,
    /// `CLEAN`, `BLOCKED`, `BEHIND`, `DIRTY` (conflicts), `UNSTABLE`, `DRAFT`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_status: Option<String>,
    #[serde(default)]
    pub auto_merge: bool,
    #[serde(default)]
    pub in_merge_queue: bool,
    /// ISO 8601.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    pub head: String,
    pub base: String,
    pub mine: bool,
    pub section: String,
    pub stack: String,
    pub depth: u32,
}

/// One PR as its review page shows it (protocol 6), read through `gh` (or `glab`) on the Mac.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PullDetail {
    /// `owner/repo`.
    pub repo: String,
    pub number: u64,
    pub title: String,
    pub url: String,
    /// `open`, `merged`, `closed`.
    pub state: String,
    pub draft: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// The description, markdown.
    #[serde(default)]
    pub body: String,
    pub head: String,
    pub base: String,
    #[serde(default)]
    pub additions: u64,
    #[serde(default)]
    pub deletions: u64,
    #[serde(default)]
    pub changed_files: u64,
    #[serde(default)]
    pub commits: u64,
    /// ISO 8601.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_at: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    /// `approved`, `changesRequested`, `required` or empty.
    #[serde(default)]
    pub review: String,
    /// `CLEAN`, `BLOCKED`, `BEHIND`, `DIRTY` (conflicts), `UNSTABLE`, `DRAFT`, `UNKNOWN`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_status: Option<String>,
    #[serde(default)]
    pub auto_merge: bool,
    /// Every check, failing first.
    #[serde(default)]
    pub checks: Vec<PullCheck>,
    /// Comments, reviews and comments on lines of code, oldest first.
    #[serde(default)]
    pub comments: Vec<PullComment>,
    /// How the repo lets it be merged, of `squash`, `merge`, `rebase`; the default first.
    #[serde(default)]
    pub merge_methods: Vec<String>,
}

/// A check on a PR: a CI job or a commit status.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PullCheck {
    pub name: String,
    /// The workflow it's part of, when it's an Actions job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
    /// `passing`, `failing`, `pending`, `skipped`.
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// A file a PR changes, as its Files tab lists it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PullFile {
    pub path: String,
    /// Where it was before, when it was renamed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_path: Option<String>,
    /// `added`, `removed`, `modified`, `renamed`, `copied`, `changed`.
    pub status: String,
    #[serde(default)]
    pub additions: u64,
    #[serde(default)]
    pub deletions: u64,
    /// Whether its diff can be shown (the forge leaves out huge and binary ones).
    #[serde(default)]
    pub has_patch: bool,
}

/// Something said on a PR.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PullComment {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// Markdown.
    pub body: String,
    /// ISO 8601.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    /// `comment`, `review` or `code` (on a line of the diff).
    pub kind: String,
    /// A review's verdict: `approved`, `changesRequested`, `commented`, `dismissed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<String>,
    /// A code comment's file and line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// Where a search found its words: a thread's row, the words around them in `[brackets]`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    pub thread: String,
    pub seq: i64,
    pub snippet: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    /// Its permission mode: `auto`, `ask`, `acceptEdits`, `plan`, `bypass`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Protocol 10: its folder on the Mac (Home has none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Thread {
    pub id: String,
    pub project_id: String,
    pub title: String,
    /// Milliseconds since 1970.
    pub created_at: f64,
    pub updated_at: f64,
    pub pinned: bool,
    pub settled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The effort chosen for it, when one was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Working now (`running`), or its rows changed in the last few seconds.
    pub active: bool,
    /// A turn is under way, as the engine says.
    #[serde(default)]
    pub running: bool,
    /// Something waits on you: a tool to allow, a question, a plan.
    #[serde(default)]
    pub waiting: bool,
    /// Commands and sub-agents running in the background: what goes on after its turn.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub jobs: u32,
    /// Protocol 11: the agent it runs on (`antigravity`); none is Claude.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Protocol 12: the automation that created this thread, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation_id: Option<String>,
    /// Protocol 13: the thread whose agent started this one (`start_thread`), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// When it was settled (milliseconds since 1970): the shelf's order, as on the Mac. Older
    /// Macs send none, and older phones ignore it, so the protocol stays 13.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_at: Option<f64>,
    /// Protocol 14: the `/loop` it runs, waiting for its next tick.
    #[serde(rename = "loop", default, skip_serializing_if = "Option::is_none")]
    pub wake_loop: Option<LoopInfo>,
}

/// Protocol 14: a `/loop` Claude keeps (`ScheduleWakeup` or `CronCreate`), alive until it stops
/// scheduling, is stopped, or its `claude` ends. The phone counts down to `next_at` itself.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LoopInfo {
    /// Its next run, in seconds since 1970 (whole); none while a tick runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_at: Option<f64>,
    /// How often and why: "Every minute · checking CI".
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
}

/// One run in an automation's history (protocol 12).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AutomationRunInfo {
    /// Seconds since 1970.
    pub at: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub caught_up: bool,
    #[serde(default)]
    pub manual: bool,
    /// `done`, `running`, `waiting`, `skipped`, `error`.
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<f64>,
}

/// One automation as the phone lists, inspects and edits it (protocol 12).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AutomationInfo {
    pub id: String,
    pub name: String,
    pub prompt: String,
    pub is_global: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// `schedule`, `system`, `file_watch`, `repo`, `manual`.
    pub trigger_kind: String,
    /// Human-readable trigger summary ("Every hour", "Mac wakes from sleep", "Manual / CLI").
    pub trigger_summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_event: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_power: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch_glob: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_event: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_branch: Option<String>,
    /// `new`, `new_settle_previous`, or `same`.
    pub thread_policy: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    /// `always`, `needs_attention`, `silent`.
    pub notify: String,
    #[serde(default)]
    pub cooldown_secs: u32,
    #[serde(default)]
    pub ac_power_only: bool,
    /// `skip`, `queue`, `allow`.
    pub overlap: String,
    pub enabled: bool,
    #[serde(default)]
    pub done: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    /// Recent runs, newest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runs: Vec<AutomationRunInfo>,
}

/// Payload sent by the phone to create (`id` is None) or update an automation (protocol 12).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AutomationDraft {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    pub prompt: String,
    pub is_global: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// `schedule`, `system`, `file_watch`, `repo`, `manual`.
    pub trigger_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_event: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_power: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch_glob: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_event: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_branch: Option<String>,
    /// `new`, `new_settle_previous`, or `same`.
    pub thread_policy: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify: Option<String>,
    #[serde(default)]
    pub cooldown_secs: u32,
    #[serde(default)]
    pub ac_power_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlap: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// One transcript row, as much of it as the phone draws.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Row {
    pub seq: i64,
    /// The database's change counter when it was written: of two copies, the higher is newer,
    /// whichever message brought it.
    pub rev: i64,
    /// Left out (`lean_rows`) where the client doesn't use it: only a marker's (`auto-…`) goes.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    /// `user`, `assistant`, `thinking`, `tool`, `notice`, `commandOutput`, or newer kinds.
    pub kind: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    /// Trimmed to `INPUT_LIMIT` characters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_input: Option<String>,
    /// Trimmed to `RESULT_LIMIT` characters; `tool_result_length` is the whole one's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_result: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_result_length: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_is_error: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice_style: Option<String>,
    /// Seconds since 1970.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_ended_at: Option<f64>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub attachments: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub changed_files: Vec<String>,
    /// A sub-agent's call (`Agent`, `Task`): its run summarized.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<SubagentInfo>,
    /// Protocol 8: the thread's files a reply names, for links.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileRef>,
    /// Protocol 16 (`slim`): this copy was cut for the transcript (a tool call's input to what
    /// says what it was about, no result; thinking to its start): `tool_result` brings the whole.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub slim: bool,
    /// With `slim`: how long the whole text is, in characters, when it was cut.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_length: Option<i64>,
}

/// A file of the thread's folder named in a reply: `text` as it's written there (`app.rs:12`),
/// the path it is (relative to the folder) and the lines it points at.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FileRef {
    pub text: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<u32>,
}

/// One entry of a folder in the thread's folder: folders first, then as Finder sorts.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DirEntry {
    pub name: String,
    #[serde(default)]
    pub folder: bool,
    /// Git ignores it (shown dimmed).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ignored: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

/// A page of a file: `lines` are its lines `from..from + lines.len()` of `total`, each with its
/// colours (`spans`: `[start, end, kind]` in UTF-16 units; kind 0 keyword, 1 string, 2 comment,
/// 3 number).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FilePage {
    /// `text`, `binary` or `image`.
    pub kind: String,
    pub size: u64,
    /// When it last changed, milliseconds since 1970: asked with `known`, an unchanged file
    /// comes back `unchanged` and empty.
    pub modified: f64,
    #[serde(default)]
    pub total: u64,
    #[serde(default)]
    pub from: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spans: Vec<Vec<[u32; 3]>>,
    /// Why not all of it shows (only its first 8 MB, long lines cut).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// A picture, base64, when it's small enough to send.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unchanged: bool,
}

/// A sub-agent's run as its card shows it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SubagentInfo {
    pub description: String,
    /// `running`, `completed`, `failed`, `stopped`.
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_uses: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// What it's doing now ("Reading a.txt").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<String>,
    #[serde(default)]
    pub background: bool,
}

/// One thing a sub-agent did: a message (`tool` none) or a tool call and its result.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SubagentStep {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// The message, or the call's input (JSON), trimmed to `INPUT_LIMIT` characters.
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    #[serde(default)]
    pub is_error: bool,
}

/// A sub-agent's whole run: what it was asked, its steps (the newest few hundred) and its report.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SubagentRun {
    pub info: SubagentInfo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default)]
    pub steps: Vec<SubagentStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<String>,
}

/// A diagram as shapes to draw: paths in the diagram's own points (y down), then labels.
/// Colours are roles the client resolves in its own light or dark (`text` at an alpha, the
/// `canvas` and `card` backgrounds, the `accent`), or an author's colour.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Drawing {
    pub width: f64,
    pub height: f64,
    /// "Flowchart", or a sequence diagram's title.
    pub kind: String,
    pub paths: Vec<DrawnPath>,
    pub labels: Vec<DrawnLabel>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DrawnPath {
    /// `M x y`, `L x y`, `A rx ry x y` (a clockwise elliptical arc to the point), `Z`.
    pub d: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill: Option<Ink>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stroke: Option<Ink>,
    #[serde(default)]
    pub width: f32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dashed: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DrawnLabel {
    pub lines: Vec<String>,
    pub x: f64,
    pub y: f64,
    /// Centred in this width from `x`; left-aligned from `x` without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<f64>,
    pub size: f32,
    pub line_height: f64,
    /// 400 regular, 500 medium, 600 semibold.
    pub weight: u16,
    pub color: Ink,
}

/// A colour: a role and an alpha (`text`, `canvas`, `card`, `accent`), or red, green, blue, alpha.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Ink {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rgba: Option<[f32; 4]>,
    pub alpha: f32,
}

/// A request waiting on you, as the app's card shows it: a tool to allow, Claude's question, or
/// a plan to approve (`tool` says which: `AskUserQuestion`, `ExitPlanMode`, a tool's name).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub id: String,
    pub tool: String,
    pub description: String,
    /// The tool's input as JSON, trimmed to `INPUT_LIMIT` characters.
    pub input: String,
}

/// An MCP server's question mid-call: `form` (accepted with its defaults, or declined) or `url`
/// (a page to visit, on the Mac).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Question {
    pub id: String,
    pub server: String,
    pub message: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// A model a thread can use, as the Mac's picker lists it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelOption {
    /// What the app keeps (`opus`, an alias, or a full ID).
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub efforts: Vec<String>,
    /// Whether the `auto` permission mode works with it.
    #[serde(default)]
    pub auto: bool,
}

/// Protocol 11: an agent other than Claude a new thread can run on, with its own models.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentOption {
    /// As threads carry it (`antigravity`).
    pub id: String,
    pub name: String,
    pub models: Vec<ModelOption>,
    /// The model it runs when none is chosen, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
}

/// Protocol 17: what a new thread on the Mac starts with when nothing is chosen: the agent last
/// picked for one (none: Claude), Claude's model and effort from Settings → General (none: Claude
/// Code's own). Another agent's default model is its `AgentOption::default_model`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NewThreadDefaults {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

impl NewThreadDefaults {
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// Protocol 11: an agent's usage limits: each group of models that shares them, and the plan.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentLimits {
    pub agent: String,
    /// "Google AI Pro".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    pub groups: Vec<LimitGroup>,
    /// When they were read (seconds since 1970).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<f64>,
}

/// Models that share limits ("Gemini Models"), and their windows.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LimitGroup {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    pub windows: Vec<LimitWindow>,
}

/// A picture sent with a message: JPEG or PNG, base64.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Image {
    pub media_type: String,
    pub data: String,
}

/// Feature `uploads`: any other file sent with a message from the phone, base64. The Mac keeps
/// it with the thread's attachments and tells Claude where it is, as a file attached on the Mac.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Upload {
    /// Its file name (no folders), as picked.
    pub name: String,
    pub data: String,
}

/// Your message waiting for Claude's current step.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Queued {
    pub id: String,
    pub text: String,
}

/// Something Claude left running: a command (in the background, or a foreground one that's
/// taking a while), a watch (Monitor) or a sub-agent in the background. Only its start and
/// what it says change it: the phone ticks its clock itself.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    /// `command`, `watch` or `agent`.
    pub kind: String,
    pub description: String,
    #[serde(default)]
    pub background: bool,
    /// When it started, in seconds since 1970 (whole, so it never changes while it runs).
    pub started_at: f64,
    /// What a watch last saw, or what a sub-agent is doing now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_line: Option<String>,
    /// The running sub-agent that started it (that job's `id`): it shows with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

/// What a thread's run is doing, beyond its rows.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Live {
    pub running: bool,
    /// What the CLI says it's doing between messages ("Compacting the conversation…").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity: Option<String>,
    /// Oldest first; the app answers the first.
    #[serde(default)]
    pub requests: Vec<Request>,
    #[serde(default)]
    pub questions: Vec<Question>,
    #[serde(default)]
    pub queue: Vec<Queued>,
    /// What's running, oldest first: sub-agents, then commands and watches.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jobs: Vec<Job>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// Protocol 14: the `/loop` it runs.
    #[serde(rename = "loop", default, skip_serializing_if = "Option::is_none")]
    pub wake_loop: Option<LoopInfo>,
}

/// One tab of a thread's browser (protocol 7).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BrowserTab {
    pub id: u32,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub loading: bool,
}

/// A thread's browser around its pictures (protocol 7): its tabs, where the shown one is, and
/// the page's size in CSS pixels, which is where a tap on a picture lands.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BrowserState {
    #[serde(default)]
    pub tabs: Vec<BrowserTab>,
    /// The tab shown (and streamed); None with no tabs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<u32>,
    #[serde(default)]
    pub can_back: bool,
    #[serde(default)]
    pub can_forward: bool,
    #[serde(default)]
    pub width: f64,
    #[serde(default)]
    pub height: f64,
    /// Taken over on the Mac (Take Control): the agent's actions wait; yours still work.
    #[serde(default)]
    pub user_control: bool,
    /// The focused element takes typing (a field, a text area, something editable).
    #[serde(default)]
    pub editing: bool,
    /// An alert, confirm or prompt the page waits on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dialog: Option<BrowserDialog>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BrowserDialog {
    /// `alert`, `confirm` or `prompt`.
    pub kind: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_text: Option<String>,
}

/// A thread's browser in a few words (protocol 7), for a client with the thread open: whether
/// pages are open, the shown one, and when the agent last opened one (seconds since 1970), so the
/// phone can offer to show it. No pictures.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BrowserSummary {
    pub tabs: u32,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened_at: Option<f64>,
}

/// What the phone does to a thread's browser (protocol 7), as you'd do it in the Mac's panel.
/// Points are in the page's CSS pixels (`BrowserState`'s `width` × `height`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BrowserInput {
    Tap { x: f64, y: f64 },
    /// Scrolls what's under the point (the page when nothing there scrolls) by `dx`, `dy`.
    Scroll { x: f64, y: f64, dx: f64, dy: f64 },
    /// Text typed into the focused element.
    Text { text: String },
    /// A key with modifiers, named as the agent's `press` names them (`Enter`, `Backspace`,
    /// `Shift+Tab`).
    Key { key: String },
    /// The shown tab goes to an address (a new tab when there's none).
    Navigate { url: String },
    Back,
    Forward,
    Reload,
    /// A new tab at an address, shown: a `localhost` link tapped on the phone.
    Open { url: String },
    SelectTab { tab: u32 },
    CloseTab { tab: u32 },
    /// The page laid out at a size: `phone`, `tablet`, `laptop`, `desktop`, or `fit` (the Mac's
    /// panel), as the agent's `resize` presets; `width` × `height` CSS pixels instead when given
    /// (the phone's own screen, so the page fits it exactly).
    Size { preset: String, #[serde(default, skip_serializing_if = "Option::is_none")] width: Option<f64>, #[serde(default, skip_serializing_if = "Option::is_none")] height: Option<f64> },
    /// The waiting alert, confirm or prompt answered.
    Dialog { accept: bool, #[serde(default, skip_serializing_if = "Option::is_none")] text: Option<String> },
}

pub const INPUT_LIMIT: usize = 4000;
pub const RESULT_LIMIT: usize = 2000;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToApp {
    /// `mac` (protocol 5): this Mac's lasting ID, the same whatever address it's reached at, so a
    /// phone knows a Mac it paired with before.
    Hello { protocol: u32, server: String, data: String, #[serde(default, skip_serializing_if = "Option::is_none")] mac: Option<String>,
        /// Every address the Mac can be reached at (local network, tailnet), the likeliest first:
        /// a phone tries them all and keeps the one that answers.
        #[serde(default, skip_serializing_if = "Vec::is_empty")] hosts: Vec<String>,
        /// Protocol 10: the app's version.
        #[serde(default, skip_serializing_if = "Option::is_none")] version: Option<String>,
        /// Protocol 16: what this Mac does beyond its protocol number, each named (`FEATURES`);
        /// a client uses only what's listed, and a Mac that lists nothing does none of it.
        #[serde(default, skip_serializing_if = "Vec::is_empty")] features: Vec<String> },
    /// Every project and thread, in sidebar order. `hash` (`list_hash`): of what doesn't change
    /// as threads work, for `subscribe_app`'s `threads_hash` next time.
    /// `settled_more` (`settled_later`): settled threads left out, per project; asked for with
    /// `settled_threads`.
    Threads { projects: Vec<Project>, threads: Vec<Thread>, #[serde(default, skip_serializing_if = "Option::is_none")] hash: Option<String>, #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")] settled_more: std::collections::BTreeMap<String, u32> },
    /// Feature `zstd`: first on a connection that asked for it, as a text frame outside the
    /// stream: which stream follows (`id`, sent back as `zstream` with what was inflated of it as
    /// `zat` on the next connection) and whether it's the one the phone held (`resumed`: its
    /// decoder goes on) or a new one (a new decoder).
    Zstream { id: String, resumed: bool },
    /// Feature `settled_later`: a project's settled threads (every project's without one), all of
    /// them, asked with `settled_threads`.
    SettledThreads { #[serde(default, skip_serializing_if = "Option::is_none")] project: Option<String>, threads: Vec<Thread> },
    /// `list_hash` (`list_hash`): the list's hash once this is applied, on the last of a batch.
    ThreadUpserted { thread: Thread, #[serde(default, skip_serializing_if = "Option::is_none")] list_hash: Option<String> },
    ThreadRemoved { id: String, #[serde(default, skip_serializing_if = "Option::is_none")] list_hash: Option<String> },
    /// `list_hash`: the list is as the client holds it (its `threads_hash` matched), so it isn't
    /// sent; what's working now is (every thread not listed is idle).
    ThreadsSame { hash: String, live: Vec<ThreadLive> },
    /// Feature `threads_live`, asked with `subscribe_app`'s `threads_live`: threads whose only
    /// change is what's working (and when they were saved), each as its `ThreadLive` (what's not
    /// said is off); in place of `thread_upserted`. The list's hash doesn't move.
    ThreadsLive { live: Vec<ThreadLive> },
    /// Feature `threads_delta`, asked with `subscribe_app`'s `threads_delta`: the list the client
    /// holds (its `threads_hash`, a recent one) brought up to date: threads added or changed in
    /// what the hash covers, whole; threads gone; what's working now (every thread not listed is
    /// idle, as `threads_same`); the hash once applied. In place of `threads`.
    ThreadsDelta { #[serde(default, skip_serializing_if = "Vec::is_empty")] upserted: Vec<Thread>, #[serde(default, skip_serializing_if = "Vec::is_empty")] removed: Vec<String>, live: Vec<ThreadLive>, hash: String },
    /// The newest rows of the thread subscribed to: `rows` are `first_seq..count`. `saved_rev`
    /// (`known_rev`): the thread's newest saved revision when these were read, for
    /// `subscribe_thread`'s `known_rev`; none when it holds rows not saved yet. Asked with
    /// `known_rev`, `rows` are only those saved after it (and any after `known`).
    Snapshot { thread: String, first_seq: i64, count: i64, rows: Vec<Row>, #[serde(default, skip_serializing_if = "Option::is_none")] saved_rev: Option<i64> },
    /// Rows added or changed, oldest first; `count` is how many the transcript has now.
    RowsChanged { thread: String, count: i64, rows: Vec<Row> },
    /// Protocol 16 (`patches`), asked with `subscribe_thread`'s `patches`: replies that only grew,
    /// as the text added to each (the rest of what changed comes as `rows_changed`).
    RowsPatched { thread: String, count: i64, patches: Vec<RowPatch> },
    /// Earlier rows asked for with `page`.
    PageRows { thread: String, rows: Vec<Row> },
    /// The subscribed thread's live state: after `snapshot`, and whenever it changes.
    Live { thread: String, live: Live },
    /// An action was taken (`error`: why not), for the action that carried this `id`; `thread`:
    /// the one it made (`new_thread`); `project` (protocol 10): the one it added or found
    /// (`add_project`).
    Done { id: String, #[serde(skip_serializing_if = "Option::is_none")] error: Option<String>, #[serde(default, skip_serializing_if = "Option::is_none")] thread: Option<String>, #[serde(default, skip_serializing_if = "Option::is_none")] project: Option<String> },
    /// The models and permission modes to choose from, and each project's slash commands: after
    /// `threads`, and when they change. `models` are Claude's; `agents` (protocol 11) the other
    /// agents a new thread can run on, with theirs.
    Options {
        models: Vec<ModelOption>,
        modes: Vec<String>,
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        commands: std::collections::BTreeMap<String, Vec<SlashCommand>>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        agents: Vec<AgentOption>,
        /// Protocol 15: sending while Claude works queues the message for the turn's end (the
        /// Mac's setting); else it steers into the turn.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        queue_while_working: bool,
        /// Protocol 17: what new threads start with on the Mac.
        #[serde(default, skip_serializing_if = "NewThreadDefaults::is_empty")]
        defaults: NewThreadDefaults,
        /// `list_hash`: of this message, for `subscribe_app`'s `options_hash` next time.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hash: Option<String>,
        /// Protocol 16 (`commands_table`), asked with `compact_commands`: each distinct command
        /// once, and each project's commands as places in it, in place of `commands` (projects
        /// share most of theirs). `hash` is the same as the whole message's.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        command_table: Vec<SlashCommand>,
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        project_commands: std::collections::BTreeMap<String, Vec<u32>>,
        /// `commands_later`, asked with `subscribe_app`'s `commands_later`: the commands left
        /// out, and this, what they hash to; `commands` brings them when the menu needs them.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commands_hash: Option<String>,
    },
    /// `commands_later`: the slash commands (as `options`' `command_table` and
    /// `project_commands`), answering `commands`. `same`: the client's `hash` is theirs still.
    Commands {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        command_table: Vec<SlashCommand>,
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        project_commands: std::collections::BTreeMap<String, Vec<u32>>,
        hash: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        same: bool,
    },
    /// Usage limits as Claude last reported them: after `options`, and when they change. With
    /// the subscription they belong to (one per Mac for now), from Macs that know it; `agents`
    /// (protocol 11): other agents' limits.
    Limits { windows: Vec<LimitWindow>, #[serde(default, skip_serializing_if = "Option::is_none")] subscription: Option<Subscription>, #[serde(default, skip_serializing_if = "Vec::is_empty")] agents: Vec<AgentLimits> },
    /// The Mac's battery: after `limits`, and when it changes (a point, charging or not). Never
    /// sent by a Mac without one.
    Power { power: Power },
    /// What `search` found, best first.
    SearchResults { query: String, hits: Vec<SearchHit> },
    /// A thread's files matching `query`, for `@`.
    Files { thread: String, query: String, files: Vec<String> },
    /// A sub-agent's whole run, asked for with `subagent`.
    /// `first_step` (protocol 16, `subagent_from`): asked with `from_step`, `run.steps` are from
    /// this step on (numbered from the run's first, as it was ever logged) and `prompt` is left
    /// out; the client keeps the steps it holds before it.
    Subagent { thread: String, seq: i64, run: SubagentRun, #[serde(default, skip_serializing_if = "Option::is_none")] first_step: Option<i64> },
    /// A row's picture (`index`: which of its pictures), asked for with `media`: base64, or why not.
    Media { thread: String, seq: i64, index: usize, #[serde(default, skip_serializing_if = "Option::is_none")] media_type: Option<String>, #[serde(default, skip_serializing_if = "Option::is_none")] data: Option<String>, #[serde(default, skip_serializing_if = "Option::is_none")] error: Option<String> },
    /// Protocol 9: what `transcribe` heard, under its `key` (`error`: why it couldn't).
    Transcript { key: String, #[serde(default, skip_serializing_if = "Option::is_none")] text: Option<String>, #[serde(default, skip_serializing_if = "Option::is_none")] error: Option<String> },
    /// A Mermaid diagram laid out and drawn, asked for with `diagram` (`error`: why it can't be).
    Diagram { key: String, #[serde(default, skip_serializing_if = "Option::is_none")] drawing: Option<Drawing>, #[serde(default, skip_serializing_if = "Option::is_none")] error: Option<String> },
    /// A row's whole tool input and result, asked for with `tool_result`.
    /// `text` (protocol 16, `slim`): a thinking row's whole text.
    ToolResult { thread: String, seq: i64, #[serde(skip_serializing_if = "Option::is_none")] input: Option<String>, #[serde(skip_serializing_if = "Option::is_none")] result: Option<String>, #[serde(default, skip_serializing_if = "Option::is_none")] text: Option<String> },
    Error { message: String },
    /// Protocol 5: a project's open PRs, as its page on the Mac lists them; `errors` say why some
    /// couldn't be read (`gh` missing, offline), `accounts` who the forges know you as.
    Pulls { project: String, pulls: Vec<PullInfo>, #[serde(default)] errors: Vec<String>, #[serde(default)] accounts: Vec<String> },
    /// Protocol 5: paired with this Mac (the connection carried a pairing code): connect with
    /// `?token=` from now on. Sent once, right after `hello`.
    Paired { device: String, token: String },
    /// Protocol 6: one PR in full, asked for with `pull` (`error`: why it couldn't be read).
    Pull { url: String, #[serde(default, skip_serializing_if = "Option::is_none")] pull: Option<PullDetail>, #[serde(default, skip_serializing_if = "Option::is_none")] error: Option<String> },
    /// Protocol 6: the files a PR changes, asked for with `pull_files`.
    PullFiles { url: String, #[serde(default)] files: Vec<PullFile>, #[serde(default, skip_serializing_if = "Option::is_none")] error: Option<String> },
    /// Protocol 6: one file's unified diff (its hunks, as `git diff` prints them after the
    /// header), asked for with `pull_patch`.
    PullPatch { url: String, path: String, #[serde(default, skip_serializing_if = "Option::is_none")] patch: Option<String>, #[serde(default, skip_serializing_if = "Option::is_none")] error: Option<String> },
    /// Protocol 7: the watched browser's tabs and page: after `watch_browser`, and when they change.
    Browser { thread: String, state: BrowserState },
    /// Protocol 7: what the watched browser's shown tab looks like now, a JPEG (base64)
    /// `width` × `height` pixels. The next comes once this one's `browser_ack` is in, and only
    /// when the page changed.
    BrowserFrame { thread: String, tab: u32, seq: u64, width: u32, height: u32, data: String },
    /// Protocol 7: the open thread's browser in a few words: after `subscribe_thread`, and when
    /// it changes (the agent opened a page, a tab closed).
    BrowserSummary { thread: String, summary: BrowserSummary },
    /// Protocol 8: a folder of the thread's folder (`path` relative to it, `""` the folder
    /// itself), asked for with `list_dir`.
    Dir { thread: String, path: String, #[serde(default)] entries: Vec<DirEntry>, #[serde(default, skip_serializing_if = "Option::is_none")] error: Option<String> },
    /// Protocol 8: a page of a file, asked for with `read_file` (`path` as asked).
    File { thread: String, path: String, #[serde(default, skip_serializing_if = "Option::is_none")] page: Option<FilePage>, #[serde(default, skip_serializing_if = "Option::is_none")] error: Option<String> },
    /// Protocol 8: what changed in the thread's folder since its last commit, as `git status`
    /// says (`status` as a PR's files have it), on `branch`.
    Changes { thread: String, #[serde(default)] files: Vec<PullFile>, #[serde(default, skip_serializing_if = "Option::is_none")] branch: Option<String>, #[serde(default, skip_serializing_if = "Option::is_none")] error: Option<String> },
    /// Protocol 8: one changed file's diff (its hunks), asked for with `change_patch`.
    ChangePatch { thread: String, path: String, #[serde(default, skip_serializing_if = "Option::is_none")] patch: Option<String>, #[serde(default, skip_serializing_if = "Option::is_none")] error: Option<String> },
    /// Protocol 12: every automation on the Mac, plus global Pause All and Hide Automation Threads.
    Automations { paused_all: bool, hide_threads: bool, automations: Vec<AutomationInfo>, #[serde(default, skip_serializing_if = "Option::is_none")] hash: Option<String> },
    /// Protocol 16 (`automation_changes`): what changed since the last `automations` or
    /// `automations_changed`: each automation changed or added (in place, added ones at the
    /// end) and each removed, the flags, and the hash of the whole as it is now.
    AutomationsChanged {
        paused_all: bool,
        hide_threads: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        upserted: Vec<AutomationInfo>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        removed: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hash: Option<String>,
    },
}

/// Protocol 16's features, as `hello` names them.
pub mod features {
    /// `threads`, `options` and `automations` carry hashes; `subscribe_app` with them skips what
    /// the client holds already (`threads_same`).
    pub const LIST_HASH: &str = "list_hash";
    /// Snapshots carry `saved_rev`; `subscribe_thread` with `known_rev` gets only what changed.
    pub const KNOWN_REV: &str = "known_rev";
    /// `subscribe_thread` and `page` with `slim` get rows cut for the transcript; `tool_result`
    /// brings a row whole (thinking's text too).
    pub const SLIM: &str = "slim";
    /// `subagent` with `from_step` sends only the steps since (`first_step`).
    pub const SUBAGENT_FROM: &str = "subagent_from";
    /// `media` with `width` sends a picture scaled down to it.
    pub const MEDIA_WIDTH: &str = "media_width";
    /// `subscribe_app` with `compact_commands` gets options' commands once each
    /// (`command_table`, `project_commands`).
    pub const COMMANDS_TABLE: &str = "commands_table";
    /// `subscribe_thread` with `patches` gets a growing reply as the text added (`rows_patched`).
    pub const PATCHES: &str = "patches";
    /// `subscribe_app` with `automation_changes` gets automations, after the first whole, as
    /// what changed (`automations_changed`).
    pub const AUTOMATION_CHANGES: &str = "automation_changes";
    /// `send` and `new_thread` take `uploads`: any file, not only pictures.
    pub const UPLOADS: &str = "uploads";
    /// Asked with `codec=zstd` in the connection's query: what the Mac sends comes as binary
    /// frames of one Zstandard stream (8 MB window), each inflating to messages ending in `\n`.
    pub const ZSTD: &str = "zstd";
    /// `subscribe_app` with `threads_live` gets changes to what's working as `threads_live`.
    pub const THREADS_LIVE: &str = "threads_live";
    /// `subscribe_thread` and `page` with `lean` get rows without what the phone doesn't use:
    /// their `id` and `date` (but a marker's, `auto-…`), `turn_ended_at`, a `false` `tool_is_error`.
    pub const LEAN_ROWS: &str = "lean_rows";
    /// `subscribe_app` with `threads_delta` and a recent `threads_hash` gets `threads_delta`.
    pub const THREADS_DELTA: &str = "threads_delta";
    /// `subscribe_app` with `settled_later` gets a whole list with few settled threads (`threads`'
    /// `settled_more`); `settled_threads` asks for the rest.
    pub const SETTLED_LATER: &str = "settled_later";
    /// `options` without the slash commands, which `commands` asks for when the menu needs them.
    pub const COMMANDS_LATER: &str = "commands_later";
    /// An action sent again with the same `id`, after the connection dropped, say, gets the first
    /// one's `done` and isn't done twice, for a week and over restarts. For unique IDs, 32
    /// characters or more (a UUID); `browser_input` is taken each time.
    pub const RESEND: &str = "resend";
    /// The most an upload message may carry, all files together, before base64.
    pub const MAX_UPLOAD_BYTES: usize = 40 * 1024 * 1024;
}

/// `now` (`automations`) as what changed since `before` (`automations_changed`), or None when
/// that wouldn't make it (the order moved): send it whole.
pub fn automation_changes(before: &[AutomationInfo], now: &ToApp) -> Option<ToApp> {
    let ToApp::Automations { paused_all, hide_threads, automations, hash } = now else { return None };
    let removed: Vec<String> = before.iter().filter(|b| !automations.iter().any(|a| a.id == b.id)).map(|b| b.id.clone()).collect();
    let upserted: Vec<AutomationInfo> = automations.iter().filter(|a| !before.contains(a)).cloned().collect();
    let changes = ToApp::AutomationsChanged { paused_all: *paused_all, hide_threads: *hide_threads, upserted, removed, hash: hash.clone() };
    let mut held = before.to_vec();
    apply_automation_changes(&mut held, &changes);
    (held == *automations).then_some(changes)
}

/// `changes` (`automations_changed`) made to the automations held, as the phone makes them.
pub fn apply_automation_changes(held: &mut Vec<AutomationInfo>, changes: &ToApp) {
    let ToApp::AutomationsChanged { upserted, removed, .. } = changes else { return };
    held.retain(|a| !removed.contains(&a.id));
    for u in upserted {
        match held.iter_mut().find(|a| a.id == u.id) {
            Some(a) => *a = u.clone(),
            None => held.push(u.clone()),
        }
    }
}

/// Options with each distinct slash command once (`commands_table`): `commands` moved into
/// `command_table` and `project_commands`. Anything else is left as it is.
pub fn compact_commands(options: &ToApp) -> ToApp {
    let mut m = options.clone();
    if let ToApp::Options { commands, command_table, project_commands, .. } = &mut m {
        let mut at: std::collections::HashMap<(String, String, String), u32> = Default::default();
        for (project, list) in std::mem::take(commands) {
            let ids = list
                .into_iter()
                .map(|c| {
                    *at.entry((c.name.clone(), c.hint.clone(), c.description.clone())).or_insert_with(|| {
                        command_table.push(c);
                        command_table.len() as u32 - 1
                    })
                })
                .collect();
            project_commands.insert(project, ids);
        }
    }
    m
}

/// What a set of slash commands hashes to (`commands_later`): FNV-1a over each project's and
/// command's fields, as hex.
pub fn commands_hash(commands: &std::collections::BTreeMap<String, Vec<SlashCommand>>) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |s: &str| {
        for b in s.bytes().chain([0xff]) {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    for (project, list) in commands {
        eat(project);
        for c in list {
            eat(&c.name);
            eat(&c.hint);
            eat(&c.description);
        }
        eat("\u{1}");
    }
    format!("{h:016x}")
}

/// Options as a client asked for them: descriptions cut (`short`, `lean_rows`), commands as a
/// table (`compact`), or left out for `commands` to bring (`later`, with their hash).
pub fn options_for(options: &ToApp, short: bool, compact: bool, later: bool) -> ToApp {
    if later {
        let mut m = options.clone();
        if let ToApp::Options { commands, command_table, project_commands, commands_hash: h, .. } = &mut m {
            // Of the whole commands, as `commands_for` hashes them.
            *h = Some(self::commands_hash(&std::mem::take(commands)));
            command_table.clear();
            project_commands.clear();
        }
        return m;
    }
    let m = if short { short_descriptions(options) } else { options.clone() };
    if compact { compact_commands(&m) } else { m }
}

/// The slash commands for `commands` (`commands_later`), from the whole options: as a table, cut
/// for a lean client; only `same` when they hash to `held`.
pub fn commands_for(options: &ToApp, short: bool, held: Option<&str>) -> Option<ToApp> {
    let ToApp::Options { commands, .. } = options else { return None };
    let hash = commands_hash(commands);
    if held == Some(hash.as_str()) {
        return Some(ToApp::Commands { command_table: vec![], project_commands: Default::default(), hash, same: true });
    }
    let ToApp::Options { command_table, project_commands, .. } = compact_commands(&if short { short_descriptions(options) } else { options.clone() }) else { return None };
    Some(ToApp::Commands { command_table, project_commands, hash, same: false })
}

/// How much of a slash command's description a lean client gets (`lean_rows`): the phone's
/// menu shows two lines of it.
pub const COMMAND_DESCRIPTION: usize = 120;

/// Options with each command's description cut to `COMMAND_DESCRIPTION` characters, at a space
/// when there's one near, with an ellipsis.
pub fn short_descriptions(options: &ToApp) -> ToApp {
    let mut m = options.clone();
    let cut = |c: &mut SlashCommand| {
        if c.description.chars().count() > COMMAND_DESCRIPTION {
            let head: String = c.description.chars().take(COMMAND_DESCRIPTION).collect();
            let at = head.rfind(' ').filter(|&i| i > head.len() * 3 / 4).unwrap_or(head.len());
            c.description = format!("{}…", head[..at].trim_end());
        }
    };
    if let ToApp::Options { commands, command_table, .. } = &mut m {
        command_table.iter_mut().for_each(cut);
        commands.values_mut().flatten().for_each(cut);
    }
    m
}

/// Text added to a row (`rows_patched`): `at` is how long its text was before, in UTF-8 bytes; a
/// client whose copy isn't that long missed something and asks again.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RowPatch {
    pub seq: i64,
    pub rev: i64,
    pub at: i64,
    pub text: String,
}

/// What's working in a thread now: the part of its list entry that changes as it works.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ThreadLive {
    pub id: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub active: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub running: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub waiting: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub jobs: u32,
    #[serde(rename = "loop", default, skip_serializing_if = "Option::is_none")]
    pub wake_loop: Option<LoopInfo>,
    /// In `threads_live`: when it was last saved, when that moved (`threads_same` leaves it out).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromApp {
    /// The list, options, automations and what else the app shows. Protocol 16 (`list_hash`):
    /// the hashes of what the client holds, each skipped when it matches.
    SubscribeApp {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        threads_hash: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        options_hash: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        automations_hash: Option<String>,
        /// `commands_table`: options with each distinct command once.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        compact_commands: bool,
        /// `automation_changes`: automations, once had whole, as what changed.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        automation_changes: bool,
        /// `threads_live`: what's working in threads as `threads_live`, not whole threads.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        threads_live: bool,
        /// `lean_rows`: slash commands' descriptions cut to what the menu shows
        /// (`COMMAND_DESCRIPTION`).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        lean: bool,
        /// `threads_delta`: a list held that isn't the Mac's comes as what changed since.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        threads_delta: bool,
        /// `settled_later`: a whole list has each project's few newest settled threads, the rest
        /// counted (`settled_more`) and sent when asked (`settled_threads`).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        settled_later: bool,
        /// `commands_later`: `options` without the slash commands, which `commands` brings.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        commands_later: bool,
    },
    /// Feature `settled_later`: a project's settled threads (every project's without one), answered
    /// with `settled_threads`.
    SettledThreads { #[serde(default, skip_serializing_if = "Option::is_none")] project: Option<String> },
    /// `commands_later`: the slash commands, answered with `commands`; `hash`: those held.
    Commands { #[serde(default, skip_serializing_if = "Option::is_none")] hash: Option<String> },
    /// Watch this thread (one at a time, plus a side chat beside it: `side:<thread>`; protocol
    /// 5): answered with a `snapshot`, then `rows_changed`. `unsubscribe_thread` stops both.
    /// `known`: how many rows the client holds already (reconnecting): the snapshot then starts
    /// a little before them, and the client keeps what it has before that.
    /// `known_rev` (protocol 16, `known_rev`): the `saved_rev` of the snapshot the held rows came
    /// from: only rows saved since come.
    /// `slim` (protocol 16, `slim`): rows cut for the transcript (`Row::slim`), from now on.
    SubscribeThread { thread: String, #[serde(default)] limit: Option<i64>, #[serde(default)] known: Option<i64>, #[serde(default, skip_serializing_if = "Option::is_none")] known_rev: Option<i64>, #[serde(default, skip_serializing_if = "std::ops::Not::not")] slim: bool,
        /// `patches` (protocol 16): replies that only grew come as the text added (`rows_patched`).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")] patches: bool,
        /// `lean_rows`: rows without what the client doesn't draw (`lean`), from now on.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")] lean: bool },
    /// Stop watching: `thread` alone (a side chat closed; protocol 5), or everything watched.
    UnsubscribeThread { #[serde(default, skip_serializing_if = "Option::is_none")] thread: Option<String> },
    /// Rows before `before_seq`, at most `limit`.
    /// `slim` (protocol 16): rows cut for the transcript, as `subscribe_thread`'s.
    Page { thread: String, before_seq: i64, #[serde(default)] limit: Option<i64>, #[serde(default, skip_serializing_if = "std::ops::Not::not")] slim: bool,
        /// `lean_rows`, as `subscribe_thread`'s.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")] lean: bool },
    /// Your message, as typed in the app's composer: it starts a turn, or steers into the one
    /// under way (`now`: stops it for this message). Commands the app answers (`/model`…) work.
    /// `files` (protocol 10, the command line only): paths on the Mac, attached as the composer
    /// attaches them (pictures inline, the rest by path). `timing` (protocol 15): `steer` or
    /// `queue` while Claude works; none does what the Mac's setting says (`queue_while_working`).
    Send {
        #[serde(default)]
        id: Option<String>,
        thread: String,
        text: String,
        #[serde(default)]
        now: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<Image>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timing: Option<String>,
        /// Feature `uploads`: other files, sent whole.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        uploads: Vec<Upload>,
    },
    /// Stop, as ⌘. does: queued messages go back to the Mac's composer.
    Stop { #[serde(default)] id: Option<String>, thread: String },
    /// Protocol 14: ends the thread's `/loop`, as the Mac's Loop strip's Stop does.
    StopLoop { #[serde(default)] id: Option<String>, thread: String },
    /// Allows or denies a request waiting on you, by its id.
    Respond { #[serde(default)] id: Option<String>, thread: String, request_id: String, allow: bool },
    /// Takes back a queued message.
    Withdraw { #[serde(default)] id: Option<String>, thread: String, message: String },
    /// A queued message, right away: the turn is stopped for it.
    SendNow { #[serde(default)] id: Option<String>, thread: String, message: String },
    /// Answers Claude's question (`AskUserQuestion`): each question's text, and its answer (the
    /// options chosen, joined with ", ", or what was written).
    Answer { #[serde(default)] id: Option<String>, thread: String, request_id: String, answers: std::collections::BTreeMap<String, String> },
    /// Declines Claude's question: it carries on with its best judgment.
    SkipQuestion { #[serde(default)] id: Option<String>, thread: String, request_id: String },
    /// Approves Claude's plan into a permission mode (which becomes the project's); `feedback`
    /// follows as your next message.
    ApprovePlan { #[serde(default)] id: Option<String>, thread: String, request_id: String, mode: String, #[serde(default)] feedback: Option<String> },
    /// Keeps planning, with what to change.
    KeepPlanning { #[serde(default)] id: Option<String>, thread: String, request_id: String, #[serde(default)] feedback: Option<String> },
    /// An MCP server's question: accepted (a form with its defaults) or declined.
    AnswerQuestion { #[serde(default)] id: Option<String>, thread: String, request_id: String, accept: bool },
    /// A new thread in a project (`text`: its first message), with the model, effort and
    /// permission mode (its project's) chosen for it; `done` names it.
    NewThread {
        #[serde(default)]
        id: Option<String>,
        project: String,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        effort: Option<String>,
        #[serde(default)]
        mode: Option<String>,
        /// Protocol 10, the command line only: paths on the Mac attached to the first message.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<String>,
        /// Protocol 11: the agent it runs on (an `options` agent's `id`); none is Claude.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
        /// Protocol 11: pictures with the first message.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<Image>,
        /// Feature `uploads`: other files with the first message, sent whole.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        uploads: Vec<Upload>,
    },
    /// Protocol 10, the command line only: a folder as a project (the one it already is, or
    /// added); `done` names it in `project`.
    AddProject { #[serde(default)] id: Option<String>, path: String },
    /// Protocol 10, the command line only: the Mac's window brought forward, on `thread`, or on
    /// a new thread in `project` (nothing sent: `draft` typed in its composer, `files`
    /// attached); neither, as it was.
    Show {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        thread: Option<String>,
        #[serde(default)]
        project: Option<String>,
        #[serde(default)]
        draft: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<String>,
    },
    /// Trigger an automation by id, slug or name, with optional payload text and file paths
    /// (`files` local CLI only); `done.thread` returns the thread started or sent to.
    TriggerAutomation {
        #[serde(default)]
        id: Option<String>,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<String>,
    },
    /// Protocol 12: run an automation right now by ID; `done.thread` returns the thread started.
    RunAutomation {
        #[serde(default)]
        id: Option<String>,
        automation_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<String>,
    },
    /// Protocol 12: enable or pause one automation.
    ToggleAutomation {
        #[serde(default)]
        id: Option<String>,
        automation_id: String,
        enabled: bool,
    },
    /// Protocol 12: global Pause All kill-switch for automations.
    PauseAllAutomations {
        #[serde(default)]
        id: Option<String>,
        paused: bool,
    },
    /// Protocol 12: toggle "Do not show threads from automations" setting on the Mac.
    SetHideAutomationThreads {
        #[serde(default)]
        id: Option<String>,
        hide: bool,
    },
    /// Protocol 12: create (`draft.id` is None) or update an automation on the Mac.
    SaveAutomation {
        #[serde(default)]
        id: Option<String>,
        draft: AutomationDraft,
    },
    /// Protocol 12: delete an automation on the Mac.
    DeleteAutomation {
        #[serde(default)]
        id: Option<String>,
        automation_id: String,
    },
    SetModel { #[serde(default)] id: Option<String>, thread: String, #[serde(default)] model: Option<String> },
    SetEffort { #[serde(default)] id: Option<String>, thread: String, #[serde(default)] effort: Option<String> },
    /// The permission mode of the thread's project.
    SetMode { #[serde(default)] id: Option<String>, thread: String, mode: String },
    Rename { #[serde(default)] id: Option<String>, thread: String, title: String },
    Pin { #[serde(default)] id: Option<String>, thread: String, on: bool },
    /// On its project's Settled shelf (`on`), or back.
    Settle { #[serde(default)] id: Option<String>, thread: String, on: bool },
    Delete { #[serde(default)] id: Option<String>, thread: String },
    /// A row's whole tool input and result: answered with `tool_result`.
    ToolResult { thread: String, seq: i64 },
    /// A sub-agent's whole run (its call's row): answered with `subagent`.
    /// `from_step` (protocol 16, `subagent_from`): only the steps from this one on (the last one
    /// held, which may have its result now).
    Subagent { thread: String, seq: i64, #[serde(default, skip_serializing_if = "Option::is_none")] from_step: Option<i64> },
    /// A row's picture: yours (an attachment) or one Claude showed (`show_media`), by its place
    /// among the row's pictures. Answered with `media`.
    /// `width` (protocol 16, `media_width`): the most pixels wide the client shows it; a picture
    /// wider comes scaled down (JPEG).
    Media { thread: String, seq: i64, index: usize, #[serde(default, skip_serializing_if = "Option::is_none")] width: Option<u32> },
    /// A Mermaid block's source, laid out and drawn as the Mac draws it: answered with `diagram`
    /// under the same `key`.
    Diagram { key: String, source: String },
    /// Words across every thread's transcript: answered with `search_results`.
    Search { query: String },
    /// A thread's files matching `query` (for `@`): answered with `files`.
    Files { thread: String, query: String },
    /// A question on the side of `thread`, as `/btw` asks it: in its side chat (`side:<thread>`).
    AskAside { #[serde(default)] id: Option<String>, thread: String, text: String },
    /// Protocol 5: a project's open PRs (`fresh`: asked of the forges again, not the last
    /// minute's answer); answered with `pulls`.
    Pulls { project: String, #[serde(default)] fresh: bool },
    /// Protocol 6: a PR by its URL, read from its forge: answered with `pull`.
    Pull { url: String },
    /// Protocol 6: merges a PR (`method`: `squash`, `merge` or `rebase`; `auto`: once its checks
    /// and reviews allow), as `gh pr merge` does: answered with `done`, then a fresh `pull`.
    MergePull { #[serde(default)] id: Option<String>, url: String, method: String, #[serde(default)] auto: bool },
    /// Protocol 6: the files a PR changes: answered with `pull_files`.
    PullFiles { url: String },
    /// Protocol 6: one of them's diff: answered with `pull_patch`.
    PullPatch { url: String, path: String },
    /// Protocol 7: streams a thread's browser to this client (one at a time): `browser`, then
    /// `browser_frame`s. `width`: the most pixels across it can use.
    WatchBrowser { thread: String, #[serde(default)] width: Option<u32> },
    UnwatchBrowser,
    /// Protocol 7: the frame `seq` is drawn: the next may come.
    BrowserAck { seq: u64 },
    /// Protocol 7: a tap, scroll, typing or going somewhere in a thread's browser; `done` when
    /// it carries an `id`.
    BrowserInput { #[serde(default)] id: Option<String>, thread: String, input: BrowserInput },
    /// Protocol 8: a folder of the thread's folder: answered with `dir`.
    ListDir { thread: String, #[serde(default)] path: String },
    /// Protocol 8: a file of the thread's folder (relative, or absolute inside it), `count`
    /// lines from `from` (1000 by default); `known`: the `modified` held, for `unchanged`.
    /// Answered with `file`.
    ReadFile { thread: String, path: String, #[serde(default)] from: Option<u64>, #[serde(default)] count: Option<u64>, #[serde(default)] known: Option<f64> },
    /// Protocol 8: what changed in the thread's folder: answered with `changes`.
    Changes { thread: String },
    /// Protocol 8: one changed file's diff: answered with `change_patch`.
    ChangePatch { thread: String, path: String },
    /// Protocol 9: a recording written out by the Mac's voice model (Settings → Voice): `audio`
    /// is base64 of 16 kHz mono 16-bit little-endian samples; `thread`, where it goes (its
    /// project's name helps the model spell it). Answered with `transcript` under the same `key`.
    Transcribe { key: String, #[serde(default)] thread: Option<String>, audio: String },
    #[serde(other)]
    Unknown,
}

impl FromApp {
    /// The id an action carries, for its `done`. A new one for each action, and the same when it's
    /// sent again (`features::RESEND`).
    pub fn action_id(&self) -> Option<&str> {
        use FromApp::*;
        match self {
            Send { id, .. } | Stop { id, .. } | StopLoop { id, .. } | Respond { id, .. } | Withdraw { id, .. } | SendNow { id, .. } | AskAside { id, .. } | Answer { id, .. } | SkipQuestion { id, .. } | ApprovePlan { id, .. } | KeepPlanning { id, .. } | AnswerQuestion { id, .. } | NewThread { id, .. } | AddProject { id, .. } | Show { id, .. } | TriggerAutomation { id, .. } | RunAutomation { id, .. } | ToggleAutomation { id, .. } | PauseAllAutomations { id, .. } | SetHideAutomationThreads { id, .. } | SaveAutomation { id, .. } | DeleteAutomation { id, .. } | SetModel { id, .. } | SetEffort { id, .. } | SetMode { id, .. } | Rename { id, .. } | Pin { id, .. } | Settle { id, .. } | Delete { id, .. } | MergePull { id, .. } | BrowserInput { id, .. } => id.as_deref(),
            _ => None,
        }
    }
}

/// `s` cut to at most `limit` characters, on a character boundary.
pub fn trim(s: String, limit: usize) -> String {
    match s.char_indices().nth(limit) {
        Some((at, _)) => s[..at].to_string(),
        None => s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every message with an optional `id` is an action, answered by it: one left out of
    /// `action_id` would never get its `done`.
    #[test]
    fn every_action_says_its_id() {
        let source = include_str!("lib.rs");
        let part = |from: &str, to: &str| {
            let start = source.find(from).unwrap();
            &source[start..start + source[start..].find(to).unwrap()]
        };
        let with_id = part("pub enum FromApp {", "\n}\n").matches(" id: Option<String>").count();
        let said = part("pub fn action_id", "=> id.as_deref()").matches("{ id, .. }").count();
        assert_eq!(with_id, said);
        let m: FromApp = serde_json::from_str(r#"{"type":"stop_loop","id":"a","thread":"t"}"#).unwrap();
        assert_eq!(m.action_id(), Some("a"));
    }

    #[test]
    fn unknown_messages_and_fields_are_ignored() {
        let m: FromApp = serde_json::from_str(r#"{"type":"sing","text":"hi"}"#).unwrap();
        assert_eq!(m, FromApp::Unknown);
        let m: FromApp = serde_json::from_str(r#"{"type":"subscribe_thread","thread":"t","extra":1}"#).unwrap();
        assert_eq!(m, FromApp::SubscribeThread { thread: "t".into(), limit: None, known: None, known_rev: None, slim: false, patches: false, lean: false });
        // An older phone's `subscribe_app`, with none of protocol 16's hashes.
        let m: FromApp = serde_json::from_str(r#"{"type":"subscribe_app"}"#).unwrap();
        assert_eq!(m, FromApp::SubscribeApp { threads_hash: None, options_hash: None, automations_hash: None, compact_commands: false, automation_changes: false, threads_live: false, lean: false, threads_delta: false, settled_later: false, commands_later: false });
    }

    #[test]
    fn commands_come_later_when_asked() {
        let c = |name: &str| SlashCommand { name: name.into(), hint: String::new(), description: "x".repeat(300) };
        let options = ToApp::Options { models: vec![], modes: vec![], commands: [("p1".to_string(), vec![c("a"), c("b")]), ("p2".to_string(), vec![c("a")])].into(), agents: vec![], queue_while_working: false, defaults: Default::default(), hash: Some("h".into()), command_table: vec![], project_commands: Default::default(), commands_hash: None };
        let ToApp::Options { commands, command_table, project_commands, commands_hash: Some(held), hash, .. } = options_for(&options, true, true, true) else { panic!("a hash for the commands left out") };
        assert!(commands.is_empty() && command_table.is_empty() && project_commands.is_empty());
        assert_eq!(hash.as_deref(), Some("h"), "the options' own hash kept");
        let Some(ToApp::Commands { command_table, project_commands, hash, same: false }) = commands_for(&options, true, None) else { panic!() };
        assert_eq!((command_table.len(), project_commands["p2"].clone(), hash.as_str()), (2, vec![0], held.as_str()));
        assert!(command_table[0].description.chars().count() <= COMMAND_DESCRIPTION + 1, "cut for a lean client");
        assert!(matches!(commands_for(&options, true, Some(&held)), Some(ToApp::Commands { same: true, .. })));
        // Without `later`: as before.
        assert!(matches!(options_for(&options, false, true, false), ToApp::Options { commands_hash: None, ref command_table, .. } if command_table.len() == 2));
    }

    #[test]
    fn tagged_as_the_app_reads_them() {
        let s = serde_json::to_string(&ToApp::ThreadRemoved { id: "a".into(), list_hash: None }).unwrap();
        assert_eq!(s, r#"{"type":"thread_removed","id":"a"}"#);
    }

    #[test]
    fn actions_as_a_client_writes_them() {
        let m: FromApp = serde_json::from_str(r#"{"type":"send","id":"a1","thread":"t","text":"hi"}"#).unwrap();
        assert_eq!(m, FromApp::Send { id: Some("a1".into()), thread: "t".into(), text: "hi".into(), now: false, images: vec![], files: vec![], timing: None, uploads: vec![] });
        assert_eq!(m.action_id(), Some("a1"));
        let m: FromApp = serde_json::from_str(r#"{"type":"respond","thread":"t","request_id":"r","allow":true}"#).unwrap();
        assert_eq!(m, FromApp::Respond { id: None, thread: "t".into(), request_id: "r".into(), allow: true });
        let s = serde_json::to_string(&ToApp::Done { id: "a1".into(), error: None, thread: None, project: None }).unwrap();
        assert_eq!(s, r#"{"type":"done","id":"a1"}"#);
        let m: FromApp = serde_json::from_str(r#"{"type":"answer","id":"a2","thread":"t","request_id":"r","answers":{"Which?":"Rust"}}"#).unwrap();
        assert_eq!(m.action_id(), Some("a2"));
        let m: FromApp = serde_json::from_str(r#"{"type":"new_thread","project":"p","text":"hi"}"#).unwrap();
        assert_eq!(m, FromApp::NewThread { id: None, project: "p".into(), text: Some("hi".into()), model: None, effort: None, mode: None, files: vec![], agent: None, images: vec![], uploads: vec![] });
        let m: FromApp = serde_json::from_str(r#"{"type":"new_thread","project":"p","text":"hi","model":"haiku","effort":"low","mode":"plan"}"#).unwrap();
        assert!(matches!(m, FromApp::NewThread { model: Some(ref m), effort: Some(ref e), mode: Some(ref p), .. } if m == "haiku" && e == "low" && p == "plan"));
        // Protocol 11: on another agent, with a picture.
        let m: FromApp = serde_json::from_str(r#"{"type":"new_thread","project":"p","text":"hi","agent":"antigravity","images":[{"media_type":"image/jpeg","data":"AA=="}]}"#).unwrap();
        assert!(matches!(m, FromApp::NewThread { agent: Some(ref a), ref images, .. } if a == "antigravity" && images.len() == 1));
        // An older Mac's options and limits read as before; a newer one's carry the agents.
        let m: ToApp = serde_json::from_str(r#"{"type":"options","models":[],"modes":["auto"]}"#).unwrap();
        assert!(matches!(m, ToApp::Options { ref agents, .. } if agents.is_empty()));
        let m: ToApp = serde_json::from_str(r#"{"type":"limits","windows":[],"agents":[{"agent":"antigravity","groups":[{"name":"Gemini Models","windows":[{"name":"five_hour","used":0.25}]}]}]}"#).unwrap();
        assert!(matches!(m, ToApp::Limits { ref agents, .. } if agents[0].groups[0].windows[0].used == 0.25));
        // Protocol 10, the command line's.
        let m: FromApp = serde_json::from_str(r#"{"type":"add_project","id":"a3","path":"/tmp/x"}"#).unwrap();
        assert_eq!(m.action_id(), Some("a3"));
        let m: FromApp = serde_json::from_str(r#"{"type":"show","id":"a4","project":"p","draft":"hi","files":["/tmp/a.png"]}"#).unwrap();
        assert!(matches!(m, FromApp::Show { project: Some(ref p), ref files, .. } if p == "p" && files.len() == 1));
    }

    #[test]
    fn the_local_socket_fits_a_sockets_path() {
        let short = std::path::Path::new("/Users/me/Library/Application Support/YourHarness");
        assert_eq!(local_socket(short), short.join("yh.sock"));
        let long = std::path::PathBuf::from(format!("/Users/me/{}", "deep/".repeat(30)));
        let s = local_socket(&long);
        assert!(s.as_os_str().len() < 104 && s.to_string_lossy().ends_with(".sock"), "{}", s.display());
        assert_eq!(s, local_socket(&long), "the same name every time");
    }

    #[test]
    fn browser_messages() {
        let m: FromApp = serde_json::from_str(r#"{"type":"browser_input","id":"b1","thread":"t","input":{"kind":"tap","x":10,"y":20.5}}"#).unwrap();
        assert_eq!(m, FromApp::BrowserInput { id: Some("b1".into()), thread: "t".into(), input: BrowserInput::Tap { x: 10., y: 20.5 } });
        assert_eq!(m.action_id(), Some("b1"));
        let m: FromApp = serde_json::from_str(r#"{"type":"browser_input","thread":"t","input":{"kind":"back"}}"#).unwrap();
        assert_eq!(m, FromApp::BrowserInput { id: None, thread: "t".into(), input: BrowserInput::Back });
        let m: FromApp = serde_json::from_str(r#"{"type":"watch_browser","thread":"t","width":1179}"#).unwrap();
        assert_eq!(m, FromApp::WatchBrowser { thread: "t".into(), width: Some(1179) });
        let m: FromApp = serde_json::from_str(r#"{"type":"browser_ack","seq":3}"#).unwrap();
        assert_eq!(m, FromApp::BrowserAck { seq: 3 });
        let s = serde_json::to_string(&ToApp::Browser { thread: "t".into(), state: BrowserState { selected: Some(1), ..Default::default() } }).unwrap();
        assert_eq!(s, r#"{"type":"browser","thread":"t","state":{"tabs":[],"selected":1,"can_back":false,"can_forward":false,"width":0.0,"height":0.0,"user_control":false,"editing":false}}"#);
    }

    #[test]
    fn pull_messages() {
        let m: FromApp = serde_json::from_str(r#"{"type":"merge_pull","id":"m1","url":"https://github.com/o/r/pull/1","method":"squash"}"#).unwrap();
        assert_eq!(m, FromApp::MergePull { id: Some("m1".into()), url: "https://github.com/o/r/pull/1".into(), method: "squash".into(), auto: false });
        assert_eq!(m.action_id(), Some("m1"));
        let s = serde_json::to_string(&ToApp::Pull { url: "u".into(), pull: None, error: Some("no".into()) }).unwrap();
        assert_eq!(s, r#"{"type":"pull","url":"u","error":"no"}"#);
    }

    /// A first-version client's thread (no `running`, `waiting`) still reads.
    #[test]
    fn reads_a_thread_without_live_fields() {
        let t: Thread = serde_json::from_str(r#"{"id":"t","project_id":"p","title":"T","created_at":1,"updated_at":2,"pinned":false,"settled":false,"active":true}"#).unwrap();
        assert!(t.active && !t.running && !t.waiting);
    }

    #[test]
    fn trims_on_character_boundaries() {
        assert_eq!(trim("héllo".into(), 2), "hé");
        assert_eq!(trim("hi".into(), 5), "hi");
    }

    /// A long description is cut near a word's end with an ellipsis; short ones stay as they are.
    #[test]
    fn descriptions_are_cut_to_what_the_menu_shows() {
        let long = "word ".repeat(100);
        let options = ToApp::Options { models: vec![], modes: vec![], commands: Default::default(), agents: vec![], queue_while_working: false, defaults: Default::default(), hash: None,
            command_table: vec![SlashCommand { name: "a".into(), hint: String::new(), description: long }, SlashCommand { name: "b".into(), hint: String::new(), description: "short".into() }], project_commands: Default::default(), commands_hash: None };
        let ToApp::Options { command_table, .. } = short_descriptions(&options) else { panic!() };
        assert!(command_table[0].description.ends_with("word…"), "{}", command_table[0].description);
        assert!(command_table[0].description.chars().count() <= COMMAND_DESCRIPTION + 1);
        assert_eq!(command_table[1].description, "short");
    }
}
