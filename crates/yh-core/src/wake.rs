//! Claude working without a message of yours: what woke it, and the loop it keeps.
//!
//! Claude Code wakes itself: a background command or sub-agent ends, a watch sees something, a
//! `/loop` tick comes due (`ScheduleWakeup`, `CronCreate`). The app wakes it too, with a
//! `<thread-notification>` when a thread it started ends. Each such turn starts with a quiet
//! marker row ("Background task finished", "Loop tick"), so the turn before keeps its answer
//! and the new work folds on its own. A marker is a `user` row whose id starts with `auto-`
//! and whose text is the line drawn: 0.0.x reads `delivery` as a closed set, so it can't say so.

use crate::automations::Schedule;
use serde_json::Value;

/// The id of a marker row starts with this.
pub const MARKER_ID: &str = "auto-";

/// A row Claude's own wake-up (or the app's automatic message) starts: drawn as a marker.
pub fn is_marker(id: &str) -> bool {
    id.starts_with(MARKER_ID)
}

/// Longest description a marker names.
const NAME_LIMIT: usize = 60;

fn short(text: &str) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    if line.chars().count() <= NAME_LIMIT {
        line.to_string()
    } else {
        format!("{}…", line.chars().take(NAME_LIMIT - 1).collect::<String>().trim_end())
    }
}

/// What a job's end says as it wakes Claude.
pub fn job_label(status: &str) -> String {
    match status {
        "failed" => "Background task failed",
        "killed" | "stopped" => "Background task stopped",
        _ => "Background task finished",
    }
    .into()
}

/// What a watch saw, as it wakes Claude.
pub fn watch_label(description: &str) -> String {
    let name = short(description);
    if name.is_empty() { "Watch event".into() } else { format!("Watch event · {name}") }
}

/// A scheduled wake-up as it fires: a loop's tick, or a one-off.
pub fn tick_label(in_loop: bool) -> String {
    if in_loop { "Loop tick".into() } else { "Scheduled wake-up".into() }
}

/// An attribute of the first tag in `text`: `name="value"`.
fn attribute(text: &str, name: &str) -> Option<String> {
    let tag = &text[..text.find('>')?];
    let at = tag.find(&format!(" {name}=\""))? + name.len() + 3;
    let value = &tag[at..];
    Some(value[..value.find('"')?].replace("&quot;", "\"").replace("&amp;", "&"))
}

/// `<thread-notification thread="…" state="…">“Title” (…) finished its turn…</thread-notification>`,
/// which the app sends a thread when one it started ends or needs it (`state/nudges.rs`; several
/// can come in one message): the marker's line ("Worker “Fix CI” finished").
pub fn thread_notification_label(text: &str) -> Option<String> {
    let text = text.trim_start();
    if !text.starts_with("<thread-notification") {
        return None;
    }
    let count = text.matches("<thread-notification ").count().max(1);
    // A title when it names one: an attribute, else the first “…” of its text; an id says
    // nothing to you.
    let quoted = || {
        let body = &text[text.find('>')? + 1..];
        let start = body.find('“')? + '“'.len_utf8();
        Some(body[start..start + body[start..].find('”')?].to_string())
    };
    let name = attribute(text, "title").or_else(|| attribute(text, "thread").filter(|t| !looks_like_id(t))).or_else(quoted).filter(|t| !t.is_empty());
    let state = match attribute(text, "state").as_deref().unwrap_or("") {
        "failed" | "error" => "failed",
        "stopped" | "interrupted" => "stopped",
        "waiting" | "needs_input" | "needs-input" | "blocked" | "question" | "permission" => "needs you",
        "working" | "running" | "started" => "started",
        _ => "finished",
    };
    Some(match name {
        _ if count > 1 => format!("{count} workers reported back"),
        Some(n) => format!("Worker “{}” {state}", short(&n)),
        None => format!("Worker thread {state}"),
    })
}

fn looks_like_id(text: &str) -> bool {
    text.len() >= 16 && !text.contains(' ') && text.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

/// A loop Claude keeps in its session (`/loop`): woken by `ScheduleWakeup` (it picks each delay)
/// or by `CronCreate` jobs (a fixed schedule). Gone with its `claude`: both live only there.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Loop {
    /// The next `ScheduleWakeup`, when one is set (seconds since 1970).
    pub wakeup_at: Option<f64>,
    /// What Claude said of its delay (`reason`), and the delay it asked for.
    pub reason: Option<String>,
    pub delay: Option<u64>,
    /// Its cron jobs, by the id `CronDelete` takes.
    pub crons: Vec<CronJob>,
    /// What each tick runs (the loop's prompt), for the tooltip.
    pub prompt: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CronJob {
    pub id: String,
    pub expr: String,
    /// "Every minute": what Claude Code called its schedule.
    pub every: Option<String>,
    pub recurring: bool,
    /// When it was made: a one-off runs once after it.
    pub created: f64,
}

impl CronJob {
    fn next_after(&self, now: f64) -> Option<f64> {
        let schedule = Schedule::Cron { expr: self.expr.clone() };
        if self.recurring {
            schedule.next_after(now)
        } else {
            schedule.next_after(self.created).filter(|at| *at > now - 1.0)
        }
    }
}

impl Loop {
    /// Nothing left to wake Claude.
    pub fn is_empty(&self) -> bool {
        self.wakeup_at.is_none() && self.crons.is_empty()
    }

    /// When Claude is next woken, after `now`; None while a tick runs (or nothing's set).
    pub fn next_run(&self, now: f64) -> Option<f64> {
        let wakeup = self.wakeup_at.filter(|at| *at > now - 1.0);
        let cron = self.crons.iter().filter_map(|c| c.next_after(now)).reduce(f64::min);
        [wakeup, cron].into_iter().flatten().reduce(f64::min)
    }

    /// How often it runs: "Every minute", "about every 60s".
    pub fn every(&self) -> Option<String> {
        if let Some(c) = self.crons.iter().find(|c| c.recurring) {
            return Some(c.every.clone().unwrap_or_else(|| format!("Cron {}", c.expr)));
        }
        self.delay.map(|d| format!("Every {}", span(d)))
    }

    /// One line for a tooltip or the phone: how often, and why.
    pub fn detail(&self) -> String {
        let mut parts = vec![];
        if let Some(e) = self.every() {
            parts.push(e);
        }
        if let Some(r) = self.reason.as_deref().filter(|r| !r.is_empty()) {
            parts.push(short(r));
        }
        if parts.is_empty() {
            if let Some(p) = &self.prompt {
                parts.push(short(p));
            }
        }
        parts.join(" · ")
    }

    /// A tool call of the thread's own finished: the loop as it is after it. `at` is when its
    /// result came (seconds since 1970). False when it isn't a loop tool.
    pub fn apply_tool(this: &mut Option<Loop>, tool: &str, input: &str, result: &str, is_error: bool, at: f64) -> bool {
        if is_error || !matches!(tool, "ScheduleWakeup" | "CronCreate" | "CronDelete") {
            return false;
        }
        let input: Value = serde_json::from_str(input).unwrap_or_default();
        match tool {
            "ScheduleWakeup" if input["stop"] == true => {
                if let Some(l) = this.as_mut() {
                    l.wakeup_at = None;
                }
            }
            "ScheduleWakeup" => {
                // "Next wakeup scheduled for 18:00:00 (in 117s)": the CLI rounds to its clock.
                let delay = input["delaySeconds"].as_f64().map(|d| d.max(0.0) as u64);
                let wait = seconds_in(result).map(|s| s as f64).or(delay.map(|d| d as f64));
                let Some(wait) = wait else { return true };
                let l = this.get_or_insert_with(Loop::default);
                l.wakeup_at = Some(at + wait);
                l.delay = delay;
                l.reason = input["reason"].as_str().map(str::to_string).filter(|r| !r.is_empty());
                l.prompt = loop_prompt(&input["prompt"]).or(l.prompt.take());
            }
            "CronCreate" => {
                // "Scheduled recurring job a5c8bab2 (Every minute). Next run: …"
                let Some(id) = job_id(result) else { return true };
                let Some(expr) = input["cron"].as_str() else { return true };
                let every = result.find('(').and_then(|s| result[s + 1..].find(')').map(|e| result[s + 1..s + 1 + e].to_string()));
                let l = this.get_or_insert_with(Loop::default);
                l.crons.retain(|c| c.id != id);
                l.crons.push(CronJob { id, expr: expr.into(), every, recurring: input["recurring"] != false, created: at });
                l.prompt = loop_prompt(&input["prompt"]).or(l.prompt.take());
            }
            _ => {
                if let (Some(l), Some(id)) = (this.as_mut(), input["id"].as_str()) {
                    l.crons.retain(|c| c.id != id);
                }
            }
        }
        if this.as_ref().is_some_and(Loop::is_empty) {
            *this = None;
        }
        true
    }

    /// A turn ended: what's due and wasn't set again is over (a `ScheduleWakeup` loop that
    /// didn't schedule its next tick, a one-off job that ran).
    pub fn turn_ended(this: &mut Option<Loop>, now: f64) {
        let Some(l) = this.as_mut() else { return };
        if l.wakeup_at.is_some_and(|at| at <= now) {
            l.wakeup_at = None;
        }
        l.crons.retain(|c| c.recurring || c.next_after(now).is_some());
        if l.is_empty() {
            *this = None;
        }
    }
}

/// 45 → "45s", 60 → "1m", 90 → "1m 30s", 3600 → "1h".
fn span(seconds: u64) -> String {
    let (h, m, s) = (seconds / 3600, seconds % 3600 / 60, seconds % 60);
    let parts: Vec<String> = [(h, "h"), (m, "m"), (s, "s")].iter().filter(|(n, _)| *n > 0).map(|(n, u)| format!("{n}{u}")).collect();
    if parts.is_empty() { "0s".into() } else { parts.join(" ") }
}

/// `(in 117s)`, `(in 2m)`: the wait a result names, in seconds.
fn seconds_in(text: &str) -> Option<u64> {
    let rest = &text[text.find("(in ")? + 4..];
    let rest = &rest[..rest.find(')')?];
    let mut total = 0u64;
    let mut number = String::new();
    for c in rest.chars() {
        match c {
            '0'..='9' => number.push(c),
            'h' | 'm' | 's' => {
                let n: u64 = number.parse().ok()?;
                total += n * match c {
                    'h' => 3600,
                    'm' => 60,
                    _ => 1,
                };
                number.clear();
            }
            _ => {}
        }
    }
    (total > 0 || rest.contains('0')).then_some(total)
}

/// "Scheduled recurring job a5c8bab2 (…)", "Scheduled one-shot job …": the job's id.
fn job_id(text: &str) -> Option<String> {
    let rest = &text[text.find(" job ")? + 5..];
    let id: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
    (!id.is_empty()).then_some(id)
}

/// The prompt each tick runs, without the `/loop` that started it.
fn loop_prompt(v: &Value) -> Option<String> {
    let p = v.as_str()?.trim();
    let p = p.strip_prefix("/loop").map(str::trim_start).unwrap_or(p);
    (!p.is_empty()).then(|| p.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_what_woke_claude() {
        assert_eq!(job_label("failed"), "Background task failed");
        assert_eq!(job_label("completed"), "Background task finished");
        assert_eq!(watch_label("CI status"), "Watch event · CI status");
        assert_eq!(
            thread_notification_label(r#"<thread-notification thread="Fix &quot;CI&quot;" state="finished">done</thread-notification>"#).as_deref(),
            Some("Worker “Fix \"CI\"” finished")
        );
        assert_eq!(
            thread_notification_label(r#"<thread-notification thread="0b7c4f7e-5c55-4bd4-9a8a-7f0a1d2e3f40" state="waiting">…"#).as_deref(),
            Some("Worker thread needs you")
        );
        // As `state/nudges.rs` writes them: the id in the tag, the title in the text.
        let done = "<thread-notification thread=\"0B7C4F7E-5C55-4BD4-9A8A-7F0A1D2E3F40\" state=\"done\">\n“Fix CI” (0b7c4f7e) finished its turn.\n</thread-notification>";
        assert_eq!(thread_notification_label(done).as_deref(), Some("Worker “Fix CI” finished"));
        assert_eq!(thread_notification_label(&format!("{done}\n\n{done}")).as_deref(), Some("2 workers reported back"));
        assert_eq!(thread_notification_label("hello"), None);
        assert!(is_marker("auto-123") && !is_marker("u1"));
    }

    #[test]
    fn keeps_a_schedule_wakeup_loop_until_it_stops_scheduling() {
        let mut l = None;
        let input = r#"{"delaySeconds":60,"reason":"Shortest delay","prompt":"/loop say a number"}"#;
        assert!(Loop::apply_tool(&mut l, "ScheduleWakeup", input, "Next wakeup scheduled for 18:00:00 (in 117s). If you owe…", false, 1000.0));
        let lp = l.clone().unwrap();
        assert_eq!(lp.wakeup_at, Some(1117.0));
        assert_eq!(lp.next_run(1050.0), Some(1117.0));
        assert_eq!(lp.detail(), "Every 1m · Shortest delay");
        assert_eq!(lp.prompt.as_deref(), Some("say a number"));
        // A turn before it's due keeps it; the tick's turn that didn't schedule again ends it.
        Loop::turn_ended(&mut l, 1010.0);
        assert!(l.is_some());
        Loop::turn_ended(&mut l, 1120.0);
        assert!(l.is_none());
        assert!(!Loop::apply_tool(&mut l, "Bash", "{}", "", false, 0.0));
    }

    #[test]
    fn keeps_cron_jobs_until_deleted() {
        let mut l = None;
        let input = r#"{"cron":"*/1 * * * *","prompt":"reply tick","recurring":true}"#;
        Loop::apply_tool(&mut l, "CronCreate", input, "Scheduled recurring job a5c8bab2 (Every minute). Next run: Dec 5 5:59pm.", false, 1_796_486_000.0);
        let lp = l.clone().unwrap();
        assert_eq!(lp.crons[0].id, "a5c8bab2");
        assert_eq!(lp.every().as_deref(), Some("Every minute"));
        let next = lp.next_run(1_796_486_000.0).unwrap();
        assert!(next > 1_796_486_000.0 && next <= 1_796_486_060.0);
        Loop::turn_ended(&mut l, 1_796_486_100.0);
        assert!(l.is_some(), "a recurring job goes on");
        Loop::apply_tool(&mut l, "CronDelete", r#"{"id":"a5c8bab2"}"#, "Cancelled job a5c8bab2.", false, 1_796_486_100.0);
        assert!(l.is_none());
    }

    #[test]
    fn reads_waits() {
        assert_eq!(seconds_in("(in 117s)"), Some(117));
        assert_eq!(seconds_in("x (in 2m 5s) y"), Some(125));
        assert_eq!(seconds_in("nothing"), None);
    }
}
