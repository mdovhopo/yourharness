//! What waits to go to one client. A client on a slow link (weak cellular, a relayed Tailscale
//! route) falls behind a thread streaming whole rows ten times a second; a queue of every copy
//! would make it read minutes of stale ones before anything new. Here each thing is held once:
//! its newest copy. Replies to what it asked (and snapshots) keep their order and go first; the
//! rest goes in the order of each thing's newest copy, so with nothing replaced it's the order
//! things happened in.

use std::collections::{BTreeMap, VecDeque};
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::sync::Mutex;

use yh_proto::{Row, RowPatch, ToApp};

/// More replies than this waiting (a client asking and never reading): it's dropped.
const MAX_REPLIES: usize = 64 << 20;

pub(crate) struct Outbox {
    pending: Mutex<Pending>,
    /// Rows go out cut for the transcript (protocol 16, `slim`), as the client asked.
    slim: std::sync::atomic::AtomicBool,
    /// Options go out with each slash command once (`commands_table`), as the client asked.
    compact: std::sync::atomic::AtomicBool,
    /// Automations go out as what changed since the last sent (`automation_changes`), as the
    /// client asked; and what was last sent (or what it said it holds).
    automation_changes: std::sync::atomic::AtomicBool,
    automations_sent: Mutex<Option<Automations>>,
    /// Written to when something's added, so the connection's `poll` wakes.
    wake: UnixStream,
}

/// Something held, and when its newest copy came (`Pending::next`).
type Held = (u64, String);
/// Pause All, Hide Threads, and the automations, as a client holds them.
pub(crate) type Automations = (bool, bool, Vec<yh_proto::AutomationInfo>);

#[derive(Default)]
struct Pending {
    replies: VecDeque<String>,
    reply_bytes: usize,
    next: u64,
    removed: Vec<Held>,
    threads: Option<Held>,
    upserts: BTreeMap<String, Held>,
    /// Options, limits, automations, power, the browser's tabs: the newest of each.
    slots: BTreeMap<&'static str, Held>,
    /// The newest automations whole, for a client taking what changed (`automation_changes`).
    automations: Option<(u64, ToApp)>,
    live: BTreeMap<String, Held>,
    /// Each thread's changed rows, the newest copy of each, its row count, and when it changed.
    rows: BTreeMap<String, (u64, i64, BTreeMap<i64, Row>)>,
    /// Each thread's text added to rows (`patches`), joined while it follows on, and when.
    patches: BTreeMap<String, (u64, i64, BTreeMap<i64, RowPatch>)>,
    summaries: BTreeMap<String, Held>,
    /// The browser's newest picture (already written out, it's big).
    frame: Option<Held>,
    dropped: bool,
}

impl Outbox {
    /// An outbox and the end its connection waits on.
    pub(crate) fn new() -> std::io::Result<(Outbox, UnixStream)> {
        let (wake, waits) = UnixStream::pair()?;
        wake.set_nonblocking(true)?;
        waits.set_nonblocking(true)?;
        Ok((Outbox { pending: Mutex::new(Pending::default()), slim: Default::default(), compact: Default::default(), automation_changes: Default::default(), automations_sent: Default::default(), wake }, waits))
    }

    pub(crate) fn set_compact(&self, on: bool) {
        self.compact.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn set_automation_changes(&self, on: bool) {
        self.automation_changes.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// The automations the client has (`subscribe_app`'s reply, or held as its hash said):
    /// changes go from them.
    pub(crate) fn automations_held(&self, held: Automations) {
        *self.automations_sent.lock().unwrap() = Some(held);
    }

    pub(crate) fn set_slim(&self, on: bool) {
        self.slim.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    fn slim(&self) -> bool {
        self.slim.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Holds `message`, in place of what it makes stale; `text` writes it out when needed.
    pub(crate) fn push(&self, message: &ToApp, text: impl FnOnce() -> String) {
        // Rows cut for a slim client: written out from the cut copy instead.
        if self.slim()
            && let ToApp::Snapshot { rows, .. } | ToApp::PageRows { rows, .. } | ToApp::RowsChanged { rows, .. } = message
            && rows.iter().any(|r| matches!(r.kind.as_str(), "tool" | "thinking"))
        {
            let mut cut = message.clone();
            if let ToApp::Snapshot { rows, .. } | ToApp::PageRows { rows, .. } | ToApp::RowsChanged { rows, .. } = &mut cut {
                rows.iter_mut().for_each(crate::slim::slim);
            }
            let text = serde_json::to_string(&cut).expect("messages serialize");
            return self.hold(&cut, move || text);
        }
        if self.compact.load(std::sync::atomic::Ordering::Relaxed) && matches!(message, ToApp::Options { .. }) {
            let compact = yh_proto::compact_commands(message);
            let text = serde_json::to_string(&compact).expect("messages serialize");
            return self.hold(&compact, move || text);
        }
        self.hold(message, text);
    }

    fn hold(&self, message: &ToApp, text: impl FnOnce() -> String) {
        let mut p = self.pending.lock().unwrap();
        p.next += 1;
        let n = p.next;
        match message {
            ToApp::Threads { .. } | ToApp::ThreadsSame { .. } => {
                p.threads = Some((n, text()));
                p.upserts.clear();
            }
            ToApp::ThreadUpserted { thread, .. } => drop(p.upserts.insert(thread.id.clone(), (n, text()))),
            ToApp::ThreadRemoved { id, .. } => {
                p.upserts.remove(id);
                p.removed.push((n, text()));
            }
            ToApp::Options { .. } => drop(p.slots.insert("options", (n, text()))),
            ToApp::Limits { .. } => drop(p.slots.insert("limits", (n, text()))),
            ToApp::Automations { .. } if self.automation_changes.load(std::sync::atomic::Ordering::Relaxed) => p.automations = Some((n, message.clone())),
            ToApp::Automations { .. } => drop(p.slots.insert("automations", (n, text()))),
            ToApp::Power { .. } => drop(p.slots.insert("power", (n, text()))),
            ToApp::Browser { .. } => drop(p.slots.insert("browser", (n, text()))),
            ToApp::Live { thread, .. } => drop(p.live.insert(thread.clone(), (n, text()))),
            ToApp::BrowserSummary { thread, .. } => drop(p.summaries.insert(thread.clone(), (n, text()))),
            ToApp::RowsChanged { thread, count, rows } => p.rows(thread, *count, rows),
            ToApp::RowsPatched { thread, count, patches } => p.patches(thread, *count, patches),
            ToApp::Snapshot { thread, first_seq, .. } => {
                // What it holds from here on is newer than any copy still waiting.
                if let Some((_, _, rows)) = p.rows.get_mut(thread) {
                    rows.retain(|seq, _| seq < first_seq);
                }
                if let Some((_, _, patches)) = p.patches.get_mut(thread) {
                    patches.retain(|seq, _| seq < first_seq);
                }
                p.reply(text());
            }
            _ => p.reply(text()),
        }
        drop(p);
        self.poke();
    }

    /// Rows changed in `thread`: each kept as its newest copy.
    pub(crate) fn push_rows(&self, thread: &str, count: i64, rows: &[Row]) {
        if self.slim() {
            let mut cut = rows.to_vec();
            cut.iter_mut().for_each(crate::slim::slim);
            self.pending.lock().unwrap().rows(thread, count, &cut);
        } else {
            self.pending.lock().unwrap().rows(thread, count, rows);
        }
        self.poke();
    }

    /// The browser's newest picture, in place of one not sent yet.
    pub(crate) fn push_frame(&self, text: String) {
        let mut p = self.pending.lock().unwrap();
        p.next += 1;
        p.frame = Some((p.next, text));
        drop(p);
        self.poke();
    }

    /// What was held for `thread`, which the client stopped watching.
    pub(crate) fn forget(&self, thread: &str) {
        let mut p = self.pending.lock().unwrap();
        p.rows.remove(thread);
        p.patches.remove(thread);
        p.live.remove(thread);
        p.summaries.remove(thread);
    }

    pub(crate) fn is_empty(&self) -> bool {
        let p = self.pending.lock().unwrap();
        p.replies.is_empty() && p.removed.is_empty() && p.threads.is_none() && p.upserts.is_empty() && p.slots.is_empty() && p.automations.is_none() && p.live.is_empty() && p.rows.is_empty() && p.patches.is_empty() && p.summaries.is_empty() && p.frame.is_none()
    }

    pub(crate) fn dropped(&self) -> bool {
        self.pending.lock().unwrap().dropped
    }

    /// Everything waiting, in the order it goes out, written out; held no more.
    pub(crate) fn take(&self) -> Vec<String> {
        let p = std::mem::take(&mut *self.pending.lock().unwrap());
        let mut rest: Vec<Held> = p.removed;
        rest.extend(p.threads);
        rest.extend(p.upserts.into_values());
        rest.extend(p.slots.into_values());
        rest.extend(p.automations.and_then(|(n, whole)| self.automation_text(whole).map(|text| (n, text))));
        rest.extend(p.live.into_values());
        // (A snapshot or a whole copy may have left a thread with nothing waiting.)
        for (thread, (n, count, rows)) in p.rows.into_iter().filter(|(_, (_, _, r))| !r.is_empty()) {
            let message = ToApp::RowsChanged { thread, count, rows: rows.into_values().collect() };
            rest.push((n, serde_json::to_string(&message).expect("messages serialize")));
        }
        for (thread, (n, count, patches)) in p.patches.into_iter().filter(|(_, (_, _, p))| !p.is_empty()) {
            let message = ToApp::RowsPatched { thread, count, patches: patches.into_values().collect() };
            rest.push((n, serde_json::to_string(&message).expect("messages serialize")));
        }
        rest.extend(p.summaries.into_values());
        rest.extend(p.frame);
        rest.sort_by_key(|(n, _)| *n);
        let mut out: Vec<String> = p.replies.into();
        out.extend(rest.into_iter().map(|(_, text)| text));
        out
    }

    /// The automations whole, written out as what changed since the last sent when that says
    /// it (None: nothing did), else whole.
    fn automation_text(&self, whole: ToApp) -> Option<String> {
        let ToApp::Automations { paused_all, hide_threads, automations, .. } = &whole else { return None };
        let now = (*paused_all, *hide_threads, automations.clone());
        let before = self.automations_sent.lock().unwrap().replace(now.clone());
        let message = match before {
            Some(before) if before == now => return None,
            Some((_, _, before)) => yh_proto::automation_changes(&before, &whole).unwrap_or(whole),
            None => whole,
        };
        Some(serde_json::to_string(&message).expect("messages serialize"))
    }

    fn poke(&self) {
        // Full means a wake is already waiting.
        let _ = (&self.wake).write(&[1]);
    }
}

impl Pending {
    fn reply(&mut self, text: String) {
        self.reply_bytes += text.len();
        self.replies.push_back(text);
        if self.reply_bytes > MAX_REPLIES {
            self.dropped = true;
        }
    }

    fn rows(&mut self, thread: &str, count: i64, rows: &[Row]) {
        self.next += 1;
        let next = self.next;
        let (at, held_count, held) = self.rows.entry(thread.to_string()).or_default();
        *at = next;
        *held_count = (*held_count).max(count);
        for r in rows {
            if held.get(&r.seq).is_none_or(|h| h.rev <= r.rev) {
                held.insert(r.seq, r.clone());
            }
        }
        // A row whole is newer than text added to it before.
        if let Some((_, _, patches)) = self.patches.get_mut(thread) {
            patches.retain(|seq, p| rows.iter().all(|r| r.seq != *seq || r.rev < p.rev));
        }
    }

    /// Text added to rows: onto a copy of the row waiting whole, or after text waiting for it
    /// (when it follows on), else the newest alone (the client checks `at` and asks again).
    fn patches(&mut self, thread: &str, count: i64, patches: &[RowPatch]) {
        self.next += 1;
        let next = self.next;
        let mut rest = vec![];
        if let Some((_, held_count, held)) = self.rows.get_mut(thread) {
            *held_count = (*held_count).max(count);
            for p in patches {
                match held.get_mut(&p.seq) {
                    Some(r) if r.text.len() as i64 == p.at => {
                        r.text.push_str(&p.text);
                        r.rev = r.rev.max(p.rev);
                    }
                    _ => rest.push(p.clone()),
                }
            }
        } else {
            rest = patches.to_vec();
        }
        if rest.is_empty() {
            return;
        }
        let (at, held_count, held) = self.patches.entry(thread.to_string()).or_default();
        *at = next;
        *held_count = (*held_count).max(count);
        for p in rest {
            match held.get_mut(&p.seq) {
                Some(h) if h.at + h.text.len() as i64 == p.at => {
                    h.text.push_str(&p.text);
                    h.rev = p.rev;
                }
                _ => drop(held.insert(p.seq, p)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(seq: i64, rev: i64, text: &str) -> Row {
        Row { seq, rev, kind: "assistant".into(), text: text.into(), ..Default::default() }
    }

    fn kinds(out: &[String]) -> Vec<String> {
        out.iter().map(|t| serde_json::from_str::<serde_json::Value>(t).unwrap()["type"].as_str().unwrap().to_string()).collect()
    }

    /// Every copy of a growing row, the list, a thread's state: one each, the newest; replies
    /// first and in order; a snapshot makes the rows it covers stale.
    #[test]
    fn only_the_newest_copy_waits() {
        let (o, _waits) = Outbox::new().unwrap();
        let send = |m: ToApp| o.push(&m, || serde_json::to_string(&m).unwrap());
        for i in 1..=50 {
            send(ToApp::RowsChanged { thread: "t".into(), count: 3, rows: vec![row(2, i, &"x".repeat(i as usize))] });
            send(ToApp::Live { thread: "t".into(), live: Default::default() });
        }
        send(ToApp::RowsChanged { thread: "t".into(), count: 4, rows: vec![row(3, 51, "new")] });
        send(ToApp::RowsChanged { thread: "u".into(), count: 9, rows: vec![row(8, 52, "other")] });
        send(ToApp::Error { message: "first".into() });
        send(ToApp::Error { message: "second".into() });
        let out = o.take();
        assert_eq!(kinds(&out), ["error", "error", "live", "rows_changed", "rows_changed"], "replies, then by newest copy");
        assert!(out[0].contains("first") && out[1].contains("second"));
        let ToApp::RowsChanged { count, rows, .. } = serde_json::from_str(&out[3]).unwrap() else { panic!() };
        assert_eq!((count, rows.iter().map(|r| (r.seq, r.rev)).collect::<Vec<_>>()), (4, vec![(2, 50), (3, 51)]));
        assert!(o.take().is_empty());

        send(ToApp::RowsChanged { thread: "t".into(), count: 4, rows: vec![row(1, 60, "old"), row(3, 61, "covered")] });
        send(ToApp::Snapshot { thread: "t".into(), first_seq: 2, count: 4, rows: vec![], saved_rev: None });
        let out = o.take();
        assert_eq!(kinds(&out), ["snapshot", "rows_changed"]);
        let ToApp::RowsChanged { rows, .. } = serde_json::from_str(&out[1]).unwrap() else { panic!() };
        assert_eq!(rows.iter().map(|r| r.seq).collect::<Vec<_>>(), [1], "rows before the snapshot's stay");
    }

    /// Automations for a client taking what changed: the first whole, then only what changed
    /// since the last sent, two changes waiting going as one; nothing when nothing did.
    #[test]
    fn automations_go_as_what_changed() {
        use yh_proto::AutomationInfo;
        let (outbox, _wake) = Outbox::new().unwrap();
        outbox.set_automation_changes(true);
        let auto = |id: &str, name: &str| AutomationInfo { id: id.into(), name: name.into(), ..Default::default() };
        let send = |list: Vec<AutomationInfo>, paused: bool| {
            let m = ToApp::Automations { paused_all: paused, hide_threads: false, automations: list, hash: Some(format!("h{paused}")) };
            outbox.push(&m, || serde_json::to_string(&m).unwrap());
        };
        send(vec![auto("a", "A"), auto("b", "B"), auto("c", "C")], false);
        assert_eq!(kinds(&outbox.take()), ["automations"]);
        send(vec![auto("a", "A"), auto("b", "B2"), auto("c", "C")], false);
        send(vec![auto("a", "A"), auto("b", "B2"), auto("d", "D")], true);
        let out = outbox.take();
        let ToApp::AutomationsChanged { paused_all, upserted, removed, hash, .. } = serde_json::from_str(&out[0]).unwrap() else { panic!("{out:?}") };
        assert_eq!(out.len(), 1);
        assert_eq!((paused_all, upserted.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), removed, hash.as_deref()), (true, vec!["B2", "D"], vec!["c".to_string()], Some("htrue")));
        send(vec![auto("a", "A"), auto("b", "B2"), auto("d", "D")], true);
        assert!(outbox.take().is_empty() && outbox.is_empty());
    }

    /// Text added to a growing reply joins while the client is slow: onto the text waiting, or
    /// onto the row waiting whole; a whole copy replaces the text before it.
    #[test]
    fn growing_text_joins() {
        let (o, _waits) = Outbox::new().unwrap();
        let patch = |rev, at, text: &str| ToApp::RowsPatched { thread: "t".into(), count: 3, patches: vec![RowPatch { seq: 2, rev, at, text: text.into() }] };
        let send = |m: ToApp| o.push(&m, || serde_json::to_string(&m).unwrap());
        send(patch(1, 5, "Hello"));
        send(patch(2, 10, ", wor"));
        send(patch(3, 15, "ld"));
        let out = o.take();
        let ToApp::RowsPatched { patches, .. } = serde_json::from_str(&out[0]).unwrap() else { panic!() };
        assert_eq!((patches.len(), patches[0].at, patches[0].text.as_str(), patches[0].rev), (1, 5, "Hello, world", 3));

        o.push_rows("t", 3, &[row(2, 4, "Hi")]);
        send(patch(5, 2, " there"));
        let out = o.take();
        assert_eq!(kinds(&out), ["rows_changed"]);
        let ToApp::RowsChanged { rows, .. } = serde_json::from_str(&out[0]).unwrap() else { panic!() };
        assert_eq!((rows[0].text.as_str(), rows[0].rev), ("Hi there", 5));

        send(patch(6, 8, "!"));
        o.push_rows("t", 3, &[row(2, 7, "Hi there!")]);
        assert_eq!(kinds(&o.take()), ["rows_changed"], "the whole copy replaces the text before it");
    }

    /// A slim client's streamed rows and snapshots are cut as they're held.
    #[test]
    fn a_slim_client_gets_rows_cut() {
        let (o, _waits) = Outbox::new().unwrap();
        o.set_slim(true);
        let tool = Row { seq: 1, rev: 1, kind: "tool".into(), tool_name: Some("Bash".into()), tool_input: Some(r#"{"command":"ls"}"#.into()), tool_result: Some("a".repeat(500)), ..Default::default() };
        o.push_rows("t", 2, std::slice::from_ref(&tool));
        let snapshot = ToApp::Snapshot { thread: "u".into(), first_seq: 0, count: 2, rows: vec![tool.clone()], saved_rev: None };
        o.push(&snapshot, || serde_json::to_string(&snapshot).unwrap());
        for text in o.take() {
            let rows = match serde_json::from_str(&text).unwrap() {
                ToApp::Snapshot { rows, .. } | ToApp::RowsChanged { rows, .. } => rows,
                other => panic!("{other:?}"),
            };
            assert_eq!((rows[0].slim, rows[0].tool_result.is_none(), rows[0].tool_result_length), (true, true, Some(500)));
        }
    }
}
