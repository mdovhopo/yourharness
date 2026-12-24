//! A thread an agent started (`start_thread`) tells that thread when its turn ends, it needs an
//! answer, or it fails: a short message of its own, `<thread-notification thread="…" state="…">`,
//! with the start of its last reply and how to read the rest, so the agent wakes up without
//! polling `wait_for_threads`. Several close together go as one message; while the parent works
//! they wait for its turn's end (as a queued message would), and what it has read meanwhile
//! (`wait_for_threads`, `read_thread`) is dropped. `notify_parent: false` on start_thread, and a
//! deleted parent, tell nothing.

use crate::state::thread::ThreadState;
use crate::state::thread_tools;
use crate::state::workspace::{Workspace, SIDE};
use gpui_kit::{Context, Entity};
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use yh_core::claude::Timing;
use yh_engine::TurnEnd;

/// How long notifications gather before they go: workers finishing together are one message.
const GATHER: Duration = Duration::from_secs(2);
/// How much of the last reply a notification shows.
const PREVIEW: usize = 300;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum State {
    Done,
    Waiting,
    Stopped,
}

#[derive(Clone, Debug)]
struct Nudge {
    child: String,
    state: State,
    /// Waiting: the request it waits on.
    ask: Option<String>,
}

#[derive(Default)]
pub struct Nudges {
    /// By parent, oldest first; one per child, the latest.
    pending: HashMap<String, Vec<Nudge>>,
    /// Parents whose notifications are gathering.
    scheduled: HashSet<String>,
    /// Each child's request the parent was told of, so a card redrawn isn't told twice.
    asked: HashMap<String, String>,
    /// Stopped by the thread that started it (stop_thread): it knows.
    stopped_by_parent: HashSet<String>,
}

impl Workspace {
    /// The thread to tell about `child`: the one that started it, there still, wanting to be told.
    fn parent_to_notify(&self, child: &str, cx: &gpui_kit::App) -> Option<String> {
        if child.starts_with(SIDE) {
            return None;
        }
        let parent = self.thread(child)?.read(cx).meta.parent_id.clone()?;
        self.thread(&parent)?;
        let wanted = self.library.thread_record(child).and_then(|r| r.get("notifyParent").and_then(|v| v.as_bool())) != Some(false);
        wanted.then_some(parent)
    }

    /// start_thread's `notify_parent`.
    pub(crate) fn set_notify_parent(&mut self, id: &str, on: bool) {
        self.library.update_thread(id, |r| {
            if on {
                r.remove("notifyParent");
            } else {
                r.insert("notifyParent".into(), false.into());
            }
        });
    }

    /// A turn ended: as a worker, its parent is told; as a parent, what waited for its turn's end goes.
    pub(crate) fn nudge_turn_ended(&mut self, thread: &Entity<ThreadState>, end: &TurnEnd, cx: &mut Context<Self>) {
        let id = thread.read(cx).id().to_string();
        if self.nudges.pending.contains_key(&id) {
            self.schedule_nudges(&id, cx);
        }
        // Not over: jobs report later, or a queued message starts the next turn.
        if end.waiting_on_jobs || end.followed_by.is_some() {
            return;
        }
        self.nudges.asked.remove(&id);
        let by_parent = self.nudges.stopped_by_parent.remove(&id);
        if end.stopped_by_you && by_parent {
            return;
        }
        let Some(parent) = self.parent_to_notify(&id, cx) else { return };
        let state = if end.stopped_by_you { State::Stopped } else { State::Done };
        self.queue_nudge(parent, Nudge { child: id, state, ask: None }, cx);
    }

    /// It waits for an answer (a permission, a question, a plan, an MCP server's question).
    pub(crate) fn nudge_waiting(&mut self, thread: &Entity<ThreadState>, cx: &mut Context<Self>) {
        let (id, ask) = {
            let t = thread.read(cx);
            let ask = t.run.permissions.first().map(|p| p.id.clone()).or_else(|| t.run.elicitations.first().map(|e| e.id.clone()));
            (t.id().to_string(), ask)
        };
        let Some(ask) = ask else { return };
        if self.nudges.asked.get(&id) == Some(&ask) {
            return;
        }
        let Some(parent) = self.parent_to_notify(&id, cx) else { return };
        self.nudges.asked.insert(id.clone(), ask.clone());
        self.queue_nudge(parent, Nudge { child: id, state: State::Waiting, ask: Some(ask) }, cx);
    }

    /// The parent read where the child stands: nothing new to tell it.
    pub(crate) fn nudge_seen(&mut self, caller: &str, thread: &str) {
        if let Some(list) = self.nudges.pending.get_mut(caller) {
            list.retain(|n| n.child != thread);
        }
    }

    /// Its parent stops it with stop_thread: no telling it so.
    pub(crate) fn nudge_stopped_by_parent(&mut self, thread: &str, cx: &gpui_kit::App) {
        if self.thread(thread).is_some_and(|t| t.read(cx).run.running) {
            self.nudges.stopped_by_parent.insert(thread.to_string());
        }
    }

    fn queue_nudge(&mut self, parent: String, nudge: Nudge, cx: &mut Context<Self>) {
        if std::env::var("YH_DATA_DIR").is_ok() {
            eprintln!("NUDGE queued {:?} {} → {}", nudge.state, nudge.child, parent);
        }
        let list = self.nudges.pending.entry(parent.clone()).or_default();
        list.retain(|n| n.child != nudge.child);
        list.push(nudge);
        self.schedule_nudges(&parent, cx);
    }

    fn schedule_nudges(&mut self, parent: &str, cx: &mut Context<Self>) {
        if !self.nudges.scheduled.insert(parent.to_string()) {
            return;
        }
        let parent = parent.to_string();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(GATHER).await;
            let _ = this.update(cx, |ws, cx| {
                ws.nudges.scheduled.remove(&parent);
                ws.deliver_nudges(&parent, cx);
            });
        })
        .detach();
    }

    /// What gathered for `parent`, still true, as one message; held while its turn runs.
    fn deliver_nudges(&mut self, parent: &str, cx: &mut Context<Self>) {
        let Some(p) = self.thread(parent) else {
            self.nudges.pending.remove(parent);
            return;
        };
        if p.read(cx).run.running {
            // Its turn's end sends them.
            return;
        }
        let Some(list) = self.nudges.pending.remove(parent) else { return };
        let mut items = vec![];
        for n in list {
            let Some(t) = self.thread(&n.child) else { continue };
            let t = t.read(cx);
            let still = match n.state {
                State::Waiting => {
                    let first = t.run.permissions.first().map(|p| p.id.clone()).or_else(|| t.run.elicitations.first().map(|e| e.id.clone()));
                    first.is_some() && first == n.ask
                }
                State::Done | State::Stopped => !t.run.running,
            };
            if !still {
                continue;
            }
            let asks = if n.state == State::Waiting { crate::state::workspace::tool_asks(t) } else { vec![] };
            let short: String = n.child.to_lowercase().chars().take(8).collect();
            items.push(Item { id: n.child.clone(), short, title: t.title.clone(), state: n.state, asks });
        }
        if items.is_empty() {
            return;
        }
        let db = self.library.db.clone();
        let parent = parent.to_string();
        cx.spawn(async move |this, cx| {
            let text = cx.background_executor().spawn(async move { message(&items, db.as_deref()) }).await;
            let _ = this.update(cx, |ws, cx| {
                let Some(p) = ws.thread(&parent) else { return };
                if std::env::var("YH_DATA_DIR").is_ok() {
                    eprintln!("NUDGE sent to {parent}: {}", text.replace('\n', "⏎"));
                }
                // A bot's session reports what its sub-threads did in its chat.
                ws.bot_turn_for_chat(&parent);
                // Queued if a turn started meanwhile: it goes at that turn's end.
                ws.send_message(&p, &text, vec![], vec![], Timing::Queue, cx);
            });
        })
        .detach();
    }
}

struct Item {
    id: String,
    short: String,
    title: String,
    state: State,
    asks: Vec<thread_tools::Ask>,
}

/// The notification message: one `<thread-notification>` per thread.
fn message(items: &[Item], db: Option<&yh_core::db::Database>) -> String {
    items.iter().map(|i| notification(i, db)).collect::<Vec<_>>().join("\n\n")
}

fn notification(i: &Item, db: Option<&yh_core::db::Database>) -> String {
    let reply = db.and_then(|db| thread_tools::last_reply_in(db, &i.id));
    let failed = i.state == State::Done && reply.as_ref().is_some_and(|r| r.failed);
    let state = match i.state {
        State::Done if failed => "failed",
        State::Done => "done",
        State::Waiting => "waiting",
        State::Stopped => "stopped",
    };
    let short = &i.short;
    let mut body = match i.state {
        State::Waiting => {
            let mut b = format!("“{}” ({short}) is waiting for an answer:", i.title);
            for a in &i.asks {
                b += &format!("\n- {} {}: {}", a.kind, a.id, preview(&a.detail));
            }
            b + &format!("\nanswer_thread with thread_id=\"{short}\" answers it (as the user would); wait_for_threads lists the details.")
        }
        State::Done if failed => format!("“{}” ({short}) ended its turn on an error.", i.title),
        State::Done => format!("“{}” ({short}) finished its turn.", i.title),
        State::Stopped => format!("“{}” ({short}) was stopped before it finished.", i.title),
    };
    if i.state != State::Waiting {
        match &reply {
            Some(r) => {
                let n = r.text.chars().count();
                let what = if r.failed { "The error" } else { "Its last reply" };
                body += &format!("\n{what} (entry {}, {n} characters):\n{}", r.index, preview(&r.text));
                if n > PREVIEW {
                    body += &format!("\nRead all of it: read_thread with thread_id=\"{short}\", entry={}, full=true.", r.index);
                }
            }
            None => body += &format!("\nIt wrote no reply; read_thread with thread_id=\"{short}\" shows what it did."),
        }
    }
    // A reply can't close the block and speak outside it, where the user does.
    let body = yh_core::bots::defuse(&body);
    format!("<thread-notification thread=\"{}\" state=\"{state}\">\n{body}\n</thread-notification>", i.id)
}

fn preview(text: &str) -> String {
    let text = text.trim();
    if text.chars().count() <= PREVIEW {
        text.to_string()
    } else {
        format!("{}…", text.chars().take(PREVIEW).collect::<String>().trim_end())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(state: State) -> Item {
        Item { id: "0123456789abcdef".into(), short: "01234567".into(), title: "Fix the parser".into(), state, asks: vec![] }
    }

    #[test]
    fn a_finished_turn_without_history_says_how_to_look() {
        let text = message(&[item(State::Done)], None);
        assert!(text.starts_with("<thread-notification thread=\"0123456789abcdef\" state=\"done\">\n"), "{text}");
        assert!(text.ends_with("</thread-notification>"));
        assert!(text.contains("read_thread with thread_id=\"01234567\""));
    }

    #[test]
    fn several_go_as_one_message() {
        let mut waiting = item(State::Waiting);
        waiting.asks = vec![thread_tools::Ask { id: "r1".into(), kind: "permission", detail: "Bash: rm -rf build".into() }];
        let text = message(&[item(State::Stopped), waiting], None);
        assert_eq!(text.matches("<thread-notification ").count(), 2);
        assert!(text.contains("state=\"stopped\""));
        assert!(text.contains("state=\"waiting\""));
        assert!(text.contains("- permission r1: Bash: rm -rf build"));
    }

    #[test]
    fn a_long_reply_is_previewed() {
        let long = "word ".repeat(200);
        let p = preview(&long);
        assert!(p.chars().count() <= PREVIEW + 1 && p.ends_with('…'));
    }
}
