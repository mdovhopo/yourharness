//! Reading a data folder's `harness.sqlite`, read-only. The app writes it (WAL), so reads never
//! wait on it; every row it writes takes the next `rev`, which is how changes are found.

use std::path::Path;

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Map, Value};
use yh_core::library::ThreadMeta;

use yh_proto::{AgentLimits, AgentOption, NewThreadDefaults, AutomationInfo, AutomationRunInfo, INPUT_LIMIT, LimitGroup, LimitWindow, ModelOption, Project, RESULT_LIMIT, Row, SearchHit, SlashCommand, SubagentInfo, Thread, trim};

pub struct Source {
    c: Connection,
}

/// A row that changed, and its thread.
pub struct Change {
    pub thread: String,
    pub row: Row,
}

const COLUMNS: &str = "seq, rev, id, kind, text, tool_name, tool_input, tool_result, tool_result_length, tool_is_error,
                       notice_style, attachments, date, turn_ended_at, changed_files, subagent, subagent_blob";

impl Source {
    pub fn open(directory: &Path) -> Result<Source, String> {
        let path = directory.join("harness.sqlite");
        if !path.exists() {
            return Err(format!("no harness.sqlite in {}", directory.display()));
        }
        let c = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
            .map_err(|e| format!("opening {}: {e}", path.display()))?;
        c.busy_timeout(std::time::Duration::from_secs(2)).map_err(|e| e.to_string())?;
        Ok(Source { c })
    }

    pub fn projects(&self) -> rusqlite::Result<Vec<Project>> {
        let mut s = self.c.prepare_cached("SELECT id, json FROM projects ORDER BY position")?;
        let rows = s.query_map([], |r| Ok((r.get::<_, String>(0)?, bytes(r, 1)?.unwrap_or_default())))?;
        Ok(readable("project", rows)
            .map(|(id, json)| {
                let o = object(&json);
                let name = o.get("name").and_then(Value::as_str).unwrap_or("Project").to_string();
                let mode = Some(o.get("permissionMode").and_then(Value::as_str).unwrap_or("auto").to_string());
                let path = o.get("path").and_then(Value::as_str).filter(|p| !p.is_empty()).map(str::to_string);
                Project { id, name, mode, path }
            })
            .collect())
    }

    /// Every thread in sidebar order, `active`, `running` and `waiting` left false.
    pub fn threads(&self) -> rusqlite::Result<Vec<Thread>> {
        let mut s = self.c.prepare_cached("SELECT id, project_id, updated_at, session_id, json FROM threads ORDER BY position")?;
        let rows = s.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<f64>>(2)?, r.get::<_, Option<String>>(3)?, bytes(r, 4)?.unwrap_or_default()))
        })?;
        Ok(readable("thread", rows)
            .map(|(id, project, updated, session, json)| {
                let m = ThreadMeta::from_record(id, project, updated, session, &object(&json));
                Thread {
                    id: m.id,
                    project_id: m.project_id,
                    title: m.title,
                    created_at: m.created_at,
                    updated_at: m.updated_at,
                    pinned: m.pinned,
                    settled: m.settled_at.is_some(),
                    settled_at: m.settled_at,
                    model: m.model,
                    effort: m.effort,
                    active: false,
                    running: false,
                    waiting: false,
                    jobs: 0,
                    agent: m.agent,
                    automation_id: m.automation_id,
                    parent_id: m.parent_id,
                    wake_loop: None,
                }
            })
            .collect())
    }

    /// Moves when another connection (the app) commits: nothing to read again until it does.
    pub fn data_version(&self) -> rusqlite::Result<i64> {
        self.c.query_row("PRAGMA data_version", [], |r| r.get(0))
    }

    /// A thread's newest saved revision.
    pub fn thread_rev(&self, thread: &str) -> rusqlite::Result<i64> {
        self.c.query_row("SELECT coalesce(max(rev), 0) FROM entries WHERE thread_id = ?", [thread], |r| r.get(0))
    }

    pub fn max_rev(&self) -> rusqlite::Result<i64> {
        self.c.query_row("SELECT coalesce(max(rev), 0) FROM entries", [], |r| r.get(0))
    }

    /// Rows written after `rev`, oldest first, at most `limit`.
    pub fn changes_since(&self, rev: i64, limit: i64) -> rusqlite::Result<Vec<Change>> {
        let mut s = self.c.prepare_cached(&format!("SELECT thread_id, {COLUMNS} FROM entries WHERE rev > ? ORDER BY rev LIMIT ?"))?;
        let rows = s.query_map(params![rev, limit], |r| Ok((r.get::<_, String>(0)?, row(r, 1)?)))?;
        rows.map(|r| r.map(|(thread, raw)| Change { thread, row: self.finish(raw) })).collect()
    }

    /// The models the CLI last listed (the app keeps them as `claudeModels`).
    pub fn models(&self) -> rusqlite::Result<Vec<ModelOption>> {
        let list: Value = self.setting("claudeModels")?.unwrap_or_default();
        Ok(list
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(yh_core::claude::ModelInfo::from_json)
            .map(|m| ModelOption { id: m.value, name: m.display_name, efforts: m.efforts, auto: m.supports_auto_mode })
            .collect())
    }

    /// The other agents new threads can run on, with their models as their sessions last listed
    /// them (Antigravity's `antigravityModels`): only one whose models are known.
    pub fn agents(&self) -> rusqlite::Result<Vec<AgentOption>> {
        let list: Value = self.setting("antigravityModels")?.unwrap_or_default();
        // Its effort isn't Claude's: none is offered (the Mac sends none to it).
        let models: Vec<ModelOption> = list
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(yh_core::claude::ModelInfo::from_json)
            .map(|m| ModelOption { id: m.value, name: m.display_name, efforts: vec![], auto: true })
            .collect();
        if models.is_empty() {
            return Ok(vec![]);
        }
        let agent = yh_core::agents::Agent::Antigravity;
        // As the Mac picks it for a thread with none: the one chosen for the agent, else the one
        // its last session ran.
        let text = |v: Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_string);
        let default_model = match self.setting(&format!("{}Model", agent.id()))?.and_then(text) {
            Some(model) => Some(model),
            None => self.setting("antigravityDefaultModel")?.and_then(text),
        };
        Ok(vec![AgentOption { id: agent.id().into(), name: agent.name().into(), models, default_model }])
    }

    /// What new threads start with on the Mac (protocol 17): the agent last picked for one
    /// (`newThreadAgent`; Claude is none), and Claude's model and effort from Settings
    /// (`defaults`).
    pub fn new_thread_defaults(&self) -> rusqlite::Result<NewThreadDefaults> {
        let agent = self.setting("newThreadAgent")?.and_then(|v| v.as_str().map(str::to_string)).filter(|a| yh_core::agents::Agent::from_id(Some(a)) != yh_core::agents::Agent::Claude);
        let defaults = self.setting("defaults")?.unwrap_or_default();
        let text = |key: &str| defaults[key].as_str().filter(|s| !s.is_empty()).map(str::to_string);
        Ok(NewThreadDefaults { agent, model: text("model"), effort: text("effort") })
    }

    /// Phones' messages compressed when they offer it (permessage-deflate): on unless the
    /// hidden setting `phonesDeflate` is false.
    pub fn phones_deflate(&self) -> bool {
        !matches!(self.setting("phonesDeflate"), Ok(Some(Value::Bool(false))))
    }

    /// Sending while Claude works queues for the turn's end (`sendWhileWorking`), else steers.
    pub fn queue_while_working(&self) -> rusqlite::Result<bool> {
        let setting = self.setting(yh_core::claude::SEND_WHILE_WORKING)?;
        Ok(yh_core::claude::Timing::default_while_working(setting.as_ref()) == yh_core::claude::Timing::Queue)
    }

    /// Other agents' limits as last read (Antigravity's `/usage`: `antigravityUsage`).
    pub fn agent_limits(&self) -> rusqlite::Result<Vec<AgentLimits>> {
        let Some(usage) = self.setting("antigravityUsage")? else { return Ok(vec![]) };
        let groups: Vec<LimitGroup> = yh_core::acp::usage_groups(&usage)
            .into_iter()
            .map(|g| LimitGroup { name: g.name, description: g.description, windows: g.windows.into_iter().map(|w| LimitWindow { name: w.name, used: w.utilization, resets_at: w.resets_at }).collect() })
            .filter(|g| !g.windows.is_empty())
            .collect();
        if groups.is_empty() {
            return Ok(vec![]);
        }
        let plan = self.setting("antigravityPlan")?.and_then(|v| v.as_str().map(str::to_string));
        let updated_at = self.setting("antigravityUsageAt")?.and_then(|v| v.as_f64());
        Ok(vec![AgentLimits { agent: yh_core::agents::Agent::Antigravity.id().into(), plan, groups, updated_at }])
    }

    /// Each project's slash commands as the CLI last listed them (`slashCommands`), the app's own
    /// first (`/btw`, `/mcp`), terminal-only ones left out.
    pub fn commands(&self) -> rusqlite::Result<std::collections::BTreeMap<String, Vec<SlashCommand>>> {
        let all = self.setting("slashCommands")?.unwrap_or_default();
        let app = [
            SlashCommand { name: "btw".into(), hint: "<question>".into(), description: "Ask a side question. Claude sees this thread; nothing is added to it.".into() },
            SlashCommand { name: "mcp".into(), hint: String::new(), description: "See your MCP servers.".into() },
        ];
        let mut out = std::collections::BTreeMap::new();
        for (project, list) in all.as_object().into_iter().flatten() {
            let mut commands: Vec<SlashCommand> = app.to_vec();
            for c in list.as_array().into_iter().flatten().filter_map(yh_core::claude::SlashCommand::from_json) {
                if ["color", "focus", "heapdump"].contains(&c.name.as_str()) || commands.iter().any(|x| x.name == c.name) {
                    continue;
                }
                commands.push(SlashCommand { name: c.name, hint: c.hint, description: c.description });
            }
            out.insert(project.clone(), commands);
        }
        Ok(out)
    }

    /// Usage limits as last saved (`rateLimit`).
    pub fn limits(&self) -> rusqlite::Result<Vec<LimitWindow>> {
        let saved = self.setting("rateLimit")?.unwrap_or_default();
        Ok(yh_core::limits::from_saved(&saved).map(|info| limit_windows(&info)).unwrap_or_default())
    }

    /// Who the Mac's `claude` is signed in as, as last checked (`claudeSubscription`).
    pub fn subscription(&self) -> rusqlite::Result<Option<yh_proto::Subscription>> {
        let saved = self.setting("claudeSubscription")?.unwrap_or_default();
        Ok(yh_core::limits::Subscription::from_saved(&saved).map(|s| yh_proto::Subscription { plan: s.plan_name(), email: s.email, org: s.org }))
    }

    /// Every automation and the global Pause All / Hide Threads flags (protocol 12).
    pub fn automations_state(&self) -> rusqlite::Result<(bool, bool, Vec<AutomationInfo>)> {
        use yh_core::automations::{self, Automation, NotifyPolicy, OverlapPolicy, RepoEventKind, RunStatus, SystemEventKind, ThreadPolicy, Trigger};
        let paused_all = self.setting(automations::PAUSED_SETTING)?.and_then(|v| v.as_bool()).unwrap_or(false);
        let hide_threads = self.setting(automations::HIDE_THREADS_SETTING)?.and_then(|v| v.as_bool()).unwrap_or(false);
        let raw = self.setting(automations::SETTING)?.unwrap_or_default();
        let now = automations::now();
        let list: Vec<Automation> = raw
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| serde_json::from_value::<Automation>(v.clone()).ok())
            .collect();
        let infos = list
            .into_iter()
            .map(|a| {
                let trigger = a.effective_trigger();
                let trigger_summary = trigger.describe(now);
                let mut trigger_kind = "manual".to_string();
                let mut schedule_text = None;
                let mut system_event = None;
                let mut system_app = None;
                let mut system_power = None;
                let mut watch_path = None;
                let mut watch_glob = None;
                let mut repo_event = None;
                let mut repo_branch = None;
                match &trigger {
                    Trigger::Schedule { schedule } => {
                        trigger_kind = "schedule".into();
                        schedule_text = Some(schedule.to_input_string());
                    }
                    Trigger::System(s) => {
                        trigger_kind = "system".into();
                        system_event = Some(
                            match s.event {
                                SystemEventKind::MacWake => "macWake",
                                SystemEventKind::ScreenUnlock => "screenUnlock",
                                SystemEventKind::AppLaunched => "appLaunched",
                                SystemEventKind::AppQuit => "appQuit",
                                SystemEventKind::PowerChanged => "powerChanged",
                                SystemEventKind::NetworkOnline => "networkOnline",
                                SystemEventKind::AppLaunch => "appLaunch",
                            }
                            .into(),
                        );
                        system_app = s.app.clone();
                        system_power = s.power.clone();
                    }
                    Trigger::FileWatch(f) => {
                        trigger_kind = "file_watch".into();
                        watch_path = Some(f.path.clone());
                        watch_glob = f.glob.clone();
                    }
                    Trigger::Repo(r) => {
                        trigger_kind = "repo".into();
                        repo_event = Some(
                            match r.event {
                                RepoEventKind::BranchChanged => "branchChanged",
                                RepoEventKind::CommitMade => "commitMade",
                                RepoEventKind::PrReviewRequested => "prReviewRequested",
                                RepoEventKind::PrChecksFailed => "prChecksFailed",
                                RepoEventKind::PrMerged => "prMerged",
                            }
                            .into(),
                        );
                        repo_branch = r.branch.clone();
                    }
                    Trigger::Manual => {}
                }
                let thread_policy = match a.thread_policy() {
                    ThreadPolicy::New => "new",
                    ThreadPolicy::NewSettlePrevious => "new_settle_previous",
                    ThreadPolicy::Same => "same",
                }
                .to_string();
                let notify = match a.notify {
                    NotifyPolicy::Always => "always",
                    NotifyPolicy::NeedsAttention => "needs_attention",
                    NotifyPolicy::Silent => "silent",
                }
                .to_string();
                let overlap = match a.guardrails.overlap {
                    OverlapPolicy::Skip => "skip",
                    OverlapPolicy::Queue => "queue",
                    OverlapPolicy::Allow => "allow",
                }
                .to_string();
                let runs: Vec<AutomationRunInfo> = a
                    .runs
                    .iter()
                    .rev()
                    .take(25)
                    .map(|r| AutomationRunInfo {
                        at: r.at,
                        thread_id: r.thread_id.clone(),
                        error: r.error.clone(),
                        caught_up: r.caught_up,
                        manual: r.manual,
                        status: match r.effective_status() {
                            RunStatus::Done => "done",
                            RunStatus::Running => "running",
                            RunStatus::Waiting => "waiting",
                            RunStatus::Skipped => "skipped",
                            RunStatus::Error => "error",
                        }
                        .into(),
                        trigger_reason: r.trigger_reason.clone(),
                        duration_secs: r.duration_secs,
                    })
                    .collect();
                let slug = a.slug();
                let done = a.is_done();
                AutomationInfo {
                    id: a.id,
                    name: a.name,
                    prompt: a.prompt,
                    is_global: a.is_global,
                    project_id: (!a.is_global && !a.project_id.is_empty()).then_some(a.project_id),
                    trigger_kind,
                    trigger_summary,
                    schedule_text,
                    system_event,
                    system_app,
                    system_power,
                    watch_path,
                    watch_glob,
                    repo_event,
                    repo_branch,
                    thread_policy,
                    agent: a.agent,
                    model: a.model,
                    effort: a.effort,
                    mode: a.mode,
                    working_dir: a.working_dir,
                    notify,
                    cooldown_secs: a.guardrails.cooldown_secs,
                    ac_power_only: a.guardrails.ac_power_only,
                    overlap,
                    enabled: a.enabled,
                    done,
                    next_run: a.next_run,
                    thread_id: a.thread_id,
                    last_thread_id: a.last_thread_id,
                    slug: (!slug.is_empty()).then_some(slug),
                    runs,
                }
            })
            .collect();
        Ok((paused_all, hide_threads, infos))
    }

    fn setting(&self, key: &str) -> rusqlite::Result<Option<Value>> {
        let json: Option<Vec<u8>> = self.c.query_row("SELECT value FROM settings WHERE key = ?", [key], |r| bytes(r, 0)).optional()?.flatten();
        Ok(json.and_then(|j| serde_json::from_slice(&j).ok()))
    }

    /// Transcript rows with these words (every word, the last as a prefix), best first.
    pub fn search(&self, query: &str, limit: i64) -> rusqlite::Result<Vec<SearchHit>> {
        let Some(expression) = yh_core::db::match_expression(query) else { return Ok(vec![]) };
        let mut s = self.c.prepare_cached(
            "SELECT e.thread_id, e.seq, snippet(entries_fts, 0, '[', ']', '…', 12)
             FROM entries_fts JOIN entries e ON e.rowid = entries_fts.rowid
             WHERE entries_fts MATCH ?1 ORDER BY bm25(entries_fts) LIMIT ?2",
        )?;
        let rows = s.query_map(params![expression, limit], |r| Ok(SearchHit { thread: r.get(0)?, seq: r.get(1)?, snippet: r.get(2)? }))?;
        rows.collect()
    }

    /// Where a thread's `claude` runs: its own folder, else its project's.
    pub fn folder_of(&self, thread: &str) -> rusqlite::Result<Option<String>> {
        let found: Option<(String, Vec<u8>)> = self.c.query_row("SELECT project_id, json FROM threads WHERE id = ?", [thread], |r| Ok((r.get(0)?, bytes(r, 1)?.unwrap_or_default()))).optional()?;
        let Some((project, json)) = found else { return Ok(None) };
        let exists = |p: &String| std::path::Path::new(p).is_dir();
        if let Some(own) = object(&json).get("workingDirectory").and_then(Value::as_str).map(str::to_string).filter(exists) {
            return Ok(Some(own));
        }
        let project: Option<Vec<u8>> = self.c.query_row("SELECT json FROM projects WHERE id = ?", [project], |r| bytes(r, 0)).optional()?.flatten();
        Ok(project.and_then(|j| object(&j).get("path").and_then(Value::as_str).map(str::to_string)).filter(exists))
    }

    /// A project's folder, when it's there.
    pub fn project_folder(&self, project: &str) -> rusqlite::Result<Option<String>> {
        let json: Option<Vec<u8>> = self.c.query_row("SELECT json FROM projects WHERE id = ?", [project], |r| bytes(r, 0)).optional()?.flatten();
        Ok(json.and_then(|j| object(&j).get("path").and_then(Value::as_str).map(str::to_string)).filter(|p| std::path::Path::new(p).is_dir()))
    }

    /// A row's whole tool input and result: the columns, or their blobs when they're long.
    pub fn whole(&self, thread: &str, seq: i64) -> rusqlite::Result<(Option<String>, Option<String>)> {
        let found: Option<(Option<String>, Option<String>, Option<String>, Option<String>)> = self
            .c
            .query_row("SELECT tool_input, tool_input_blob, tool_result, tool_result_blob FROM entries WHERE thread_id = ? AND seq = ?", params![thread, seq], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .optional()?;
        let Some((input, input_blob, result, result_blob)) = found else { return Ok((None, None)) };
        let whole = |head: Option<String>, blob: Option<String>| -> rusqlite::Result<Option<String>> {
            match blob {
                Some(hash) => Ok(yh_core::db::blob(&self.c, &hash)?.map(|b| String::from_utf8_lossy(&b).into_owned()).or(head)),
                None => Ok(head),
            }
        };
        Ok((whole(input, input_blob)?, whole(result, result_blob)?))
    }

    /// A thinking row's text, whole (a slim row keeps only its start); none for other rows.
    pub fn thinking(&self, thread: &str, seq: i64) -> rusqlite::Result<Option<String>> {
        self.c
            .query_row("SELECT text FROM entries WHERE thread_id = ? AND seq = ? AND kind = 'thinking'", params![thread, seq], |r| r.get(0))
            .optional()
    }

    /// How many rows a transcript has (they're numbered from 0 without gaps).
    pub fn count(&self, thread: &str) -> rusqlite::Result<i64> {
        self.c
            .query_row("SELECT max(seq) FROM entries WHERE thread_id = ?", [thread], |r| r.get::<_, Option<i64>>(0))
            .map(|n| n.map_or(0, |n| n + 1))
    }

    /// Rows `from..to`.
    pub fn rows(&self, thread: &str, from: i64, to: i64) -> rusqlite::Result<Vec<Row>> {
        let mut s = self.c.prepare_cached(&format!("SELECT {COLUMNS} FROM entries WHERE thread_id = ? AND seq >= ? AND seq < ? ORDER BY seq"))?;
        let rows = s.query_map(params![thread, from, to], |r| row(r, 0))?;
        rows.map(|r| r.map(|raw| self.finish(raw))).collect()
    }

    /// A row read, its sub-agent's run summarized (read from its blob when it's kept apart).
    fn finish(&self, (mut row, run): (Row, RawRun)) -> Row {
        let bytes = match run {
            RawRun::None => None,
            RawRun::Inline(b) => Some(b),
            RawRun::Blob(hash) => yh_core::db::blob(&self.c, &hash).ok().flatten(),
        };
        let input_model = row
            .tool_input
            .as_deref()
            .and_then(|i| serde_json::from_str::<Value>(i).ok())
            .and_then(|v| v["model"].as_str().map(str::to_string));
        row.subagent = bytes.and_then(|b| yh_core::subagent_record::SubagentRecord::summary(&b)).map(|s| SubagentInfo {
            description: s.description,
            status: s.status,
            agent_type: s.agent_type,
            model: s.model.or(input_model),
            tool_uses: s.tool_uses,
            tokens: s.tokens,
            duration_ms: s.duration_ms,
            activity: None,
            background: s.is_background,
        });
        row
    }

    /// A row's sub-agent run whole, and its call's input, as saved.
    pub fn subagent_run(&self, thread: &str, seq: i64) -> rusqlite::Result<Option<(yh_core::subagent_record::SubagentRecord, Option<String>)>> {
        let found: Option<(Option<Vec<u8>>, Option<String>, Option<String>)> = self
            .c
            .query_row("SELECT subagent, subagent_blob, tool_input FROM entries WHERE thread_id = ? AND seq = ?", params![thread, seq], |r| Ok((bytes(r, 0)?, r.get(1)?, r.get(2)?)))
            .optional()?;
        let Some((inline, hash, input)) = found else { return Ok(None) };
        let bytes = match (inline, hash) {
            (Some(b), _) => Some(b),
            (None, Some(h)) => yh_core::db::blob(&self.c, &h)?,
            _ => None,
        };
        Ok(bytes.and_then(|b| yh_core::subagent_record::SubagentRecord::decode(&b)).map(|r| (r, input)))
    }

    /// A row's kind, tool, whole input and attachments: where its pictures are.
    pub fn media_of(&self, thread: &str, seq: i64) -> rusqlite::Result<Option<(String, Option<String>, Option<String>, Vec<String>)>> {
        let found: Option<(String, Option<String>, Option<String>, Option<String>, Option<String>)> = self
            .c
            .query_row("SELECT kind, tool_name, tool_input, tool_input_blob, attachments FROM entries WHERE thread_id = ? AND seq = ?", params![thread, seq], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .optional()?;
        let Some((kind, tool, input, blob, attachments)) = found else { return Ok(None) };
        let input = match blob {
            Some(h) => yh_core::db::blob(&self.c, &h)?.map(|b| String::from_utf8_lossy(&b).into_owned()).or(input),
            None => input,
        };
        let attachments = attachments.and_then(|a| serde_json::from_str(&a).ok()).unwrap_or_default();
        Ok(Some((kind, tool, input, attachments)))
    }
}

/// A row's sub-agent run as read: in the row, in a blob, or none.
enum RawRun {
    None,
    Inline(Vec<u8>),
    Blob(String),
}

fn row(r: &rusqlite::Row, at: usize) -> rusqlite::Result<(Row, RawRun)> {
    let list = |s: Option<String>| -> Vec<String> { s.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default() };
    let run = match (bytes(r, at + 15)?, r.get::<_, Option<String>>(at + 16)?) {
        (Some(b), _) => RawRun::Inline(b),
        (None, Some(h)) => RawRun::Blob(h),
        _ => RawRun::None,
    };
    // A result kept whole in its column (shorter than a blob) has no length saved: counted here,
    // before it's trimmed, so a trimmed copy says how long the whole is.
    let result: Option<String> = r.get(at + 7)?;
    let result_length = r.get::<_, Option<i64>>(at + 8)?.or_else(|| result.as_ref().map(|s| s.chars().count()).filter(|n| *n > RESULT_LIMIT).map(|n| n as i64));
    let row = Row {
        seq: r.get(at)?,
        rev: r.get(at + 1)?,
        id: r.get(at + 2)?,
        kind: r.get(at + 3)?,
        text: r.get::<_, Option<String>>(at + 4)?.unwrap_or_default(),
        tool_name: r.get(at + 5)?,
        tool_input: r.get::<_, Option<String>>(at + 6)?.map(|s| trim(s, INPUT_LIMIT)),
        tool_result: result.map(|s| trim(s, RESULT_LIMIT)),
        tool_result_length: result_length,
        tool_is_error: r.get::<_, Option<i64>>(at + 9)?.map(|v| v != 0),
        notice_style: r.get(at + 10)?,
        attachments: list(r.get(at + 11)?),
        date: r.get(at + 12)?,
        turn_ended_at: r.get(at + 13)?,
        changed_files: list(r.get(at + 14)?),
        subagent: None,
        files: vec![],
        slim: false,
        text_length: None,
    };
    Ok((row, run))
}

/// The records that could be read; one that can't is left out (and logged), not the whole list.
fn readable<T>(what: &'static str, rows: impl Iterator<Item = rusqlite::Result<T>>) -> impl Iterator<Item = T> {
    rows.filter_map(move |r| r.inspect_err(|e| eprintln!("server: a {what} record left out: {e}")).ok())
}

/// A column's bytes, kept as text or as a blob.
fn bytes(r: &rusqlite::Row, i: usize) -> rusqlite::Result<Option<Vec<u8>>> {
    use rusqlite::types::ValueRef;
    Ok(match r.get_ref(i)? {
        ValueRef::Blob(b) => Some(b.to_vec()),
        ValueRef::Text(t) => Some(t.to_vec()),
        _ => None,
    })
}

fn object(json: &[u8]) -> Map<String, Value> {
    match serde_json::from_slice(json) {
        Ok(Value::Object(o)) => o,
        _ => Map::new(),
    }
}

/// A `rate_limit_info`'s windows as the wire says them.
pub fn limit_windows(info: &Value) -> Vec<LimitWindow> {
    yh_core::limits::windows(info).into_iter().map(|w| LimitWindow { name: w.name, used: w.utilization, resets_at: w.resets_at }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use yh_core::db::{Database, Row};

    /// A thread's newest revision covers every row of it (an early row written again since
    /// counts), and is read from an index (made once the app's writer is idle), not by reading
    /// each of the thread's rows: a settled thread of 32,000 rows opened cold took a second.
    #[test]
    fn a_threads_rev_is_read_from_an_index() {
        let dir = std::env::temp_dir().join(format!("yh-source-rev-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        yh_core::db::INDEX_DELAY_MS.store(0, std::sync::atomic::Ordering::Relaxed);
        let db = Database::open(&dir).unwrap();
        let row = |id: &str, text: &str| Row { id: id.into(), kind: "assistant".into(), text: text.into(), ..Default::default() };
        db.save_rows("t1", 3, (0..3).map(|i| (i, row(&format!("r{i}"), "x"))).collect());
        db.save_rows("t2", 1, vec![(0, row("other", "x"))]);
        db.flush();
        db.save_rows("t1", 3, vec![(0, row("r0", "changed"))]);
        db.flush();
        let source = Source::open(&dir).unwrap();
        // Made once the writer is idle.
        let made = |s: &Source| s.c.query_row("SELECT count(*) FROM sqlite_master WHERE name = 'entries_thread_rev'", [], |r| r.get::<_, i64>(0)).unwrap() == 1;
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !made(&source) && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let newest: i64 = source.c.query_row("SELECT max(rev) FROM entries WHERE thread_id = 't1' AND seq = 0", [], |r| r.get(0)).unwrap();
        assert_eq!(source.thread_rev("t1").unwrap(), newest);
        let plan: String = source.c.query_row("EXPLAIN QUERY PLAN SELECT coalesce(max(rev), 0) FROM entries WHERE thread_id = ?", ["t1"], |r| r.get(3)).unwrap();
        assert!(plan.contains("COVERING INDEX entries_thread_rev"), "{plan}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
