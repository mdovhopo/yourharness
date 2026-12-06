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

use yh_proto::{Row, ToApp};

/// More replies than this waiting (a client asking and never reading): it's dropped.
const MAX_REPLIES: usize = 64 << 20;

pub(crate) struct Outbox {
    pending: Mutex<Pending>,
    /// Rows go out cut for the transcript (protocol 16, `slim`), as the client asked.
    slim: std::sync::atomic::AtomicBool,
    /// Options go out with each slash command once (`commands_table`), as the client asked.
    compact: std::sync::atomic::AtomicBool,
    /// Written to when something's added, so the connection's `poll` wakes.
    wake: UnixStream,
}

/// Something held, and when its newest copy came (`Pending::next`).
type Held = (u64, String);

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
    live: BTreeMap<String, Held>,
    /// Each thread's changed rows, the newest copy of each, its row count, and when it changed.
    rows: BTreeMap<String, (u64, i64, BTreeMap<i64, Row>)>,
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
        Ok((Outbox { pending: Mutex::new(Pending::default()), slim: Default::default(), compact: Default::default(), wake }, waits))
    }

    pub(crate) fn set_compact(&self, on: bool) {
        self.compact.store(on, std::sync::atomic::Ordering::Relaxed);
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
            ToApp::Automations { .. } => drop(p.slots.insert("automations", (n, text()))),
            ToApp::Power { .. } => drop(p.slots.insert("power", (n, text()))),
            ToApp::Browser { .. } => drop(p.slots.insert("browser", (n, text()))),
            ToApp::Live { thread, .. } => drop(p.live.insert(thread.clone(), (n, text()))),
            ToApp::BrowserSummary { thread, .. } => drop(p.summaries.insert(thread.clone(), (n, text()))),
            ToApp::RowsChanged { thread, count, rows } => p.rows(thread, *count, rows),
            ToApp::Snapshot { thread, first_seq, .. } => {
                // What it holds from here on is newer than any copy still waiting.
                if let Some((_, _, rows)) = p.rows.get_mut(thread) {
                    rows.retain(|seq, _| seq < first_seq);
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
        p.live.remove(thread);
        p.summaries.remove(thread);
    }

    pub(crate) fn is_empty(&self) -> bool {
        let p = self.pending.lock().unwrap();
        p.replies.is_empty() && p.removed.is_empty() && p.threads.is_none() && p.upserts.is_empty() && p.slots.is_empty() && p.live.is_empty() && p.rows.is_empty() && p.summaries.is_empty() && p.frame.is_none()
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
        rest.extend(p.live.into_values());
        for (thread, (n, count, rows)) in p.rows {
            let message = ToApp::RowsChanged { thread, count, rows: rows.into_values().collect() };
            rest.push((n, serde_json::to_string(&message).expect("messages serialize")));
        }
        rest.extend(p.summaries.into_values());
        rest.extend(p.frame);
        rest.sort_by_key(|(n, _)| *n);
        let mut out: Vec<String> = p.replies.into();
        out.extend(rest.into_iter().map(|(_, text)| text));
        out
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
