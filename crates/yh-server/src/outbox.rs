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
    /// And without what the client doesn't use (`lean_rows`).
    lean: std::sync::atomic::AtomicBool,
    /// Slash commands' descriptions cut to what the menu shows (`lean_rows`).
    short_commands: std::sync::atomic::AtomicBool,
    commands_later: std::sync::atomic::AtomicBool,
    /// Options go out with each slash command once (`commands_table`), as the client asked.
    compact: std::sync::atomic::AtomicBool,
    /// Automations go out as what changed since the last sent (`automation_changes`), as the
    /// client asked; and what was last sent (or what it said it holds).
    automation_changes: std::sync::atomic::AtomicBool,
    automations_sent: Mutex<Option<Automations>>,
    /// Per thread, each streamed row as last sent (a hash of it, its `rev` and `text_length` left
    /// out): a copy that would change nothing the client draws isn't sent again. Forgotten with a
    /// snapshot of the thread (what the client holds is then the snapshot's) and text added.
    sent_rows: Mutex<std::collections::HashMap<String, std::collections::HashMap<i64, u64>>>,
    /// Written to when something's added, so the connection's `poll` wakes.
    wake: UnixStream,
    /// Since when something waits (`linger`).
    first: Mutex<Option<std::time::Instant>>,
    /// Per thread, its live state as last held for a lean client: one that would draw the same
    /// isn't sent again. Forgotten with a snapshot of the thread.
    sent_live: Mutex<std::collections::HashMap<String, String>>,
}

/// How long list changes may wait for a zstd client (`linger`).
const LIST_LINGER: std::time::Duration = std::time::Duration::from_secs(1);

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
    /// What's working in threads (`threads_live`): each thread's newest, sent as one message.
    working: BTreeMap<String, (u64, yh_proto::ThreadLive)>,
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
        Ok((Outbox { pending: Mutex::new(Pending::default()), slim: Default::default(), lean: Default::default(), short_commands: Default::default(), commands_later: Default::default(), compact: Default::default(), automation_changes: Default::default(), automations_sent: Default::default(), sent_rows: Default::default(), wake, first: Default::default(), sent_live: Default::default() }, waits))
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

    pub(crate) fn set_commands_later(&self, on: bool) {
        self.commands_later.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn short_commands(&self) -> bool {
        self.short_commands.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(crate) fn set_short_commands(&self, on: bool) {
        self.short_commands.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn set_lean(&self, on: bool) {
        self.lean.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    fn lean(&self) -> bool {
        self.lean.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// A row as this client gets it.
    fn cut(&self, r: &mut Row) {
        if self.slim() {
            crate::slim::slim(r);
        }
        if self.lean() {
            crate::slim::lean(r);
        }
    }

    /// Holds `message`, in place of what it makes stale; `text` writes it out when needed.
    pub(crate) fn push(&self, message: &ToApp, text: impl FnOnce() -> String) {
        // Rows cut for a slim client: written out from the cut copy instead.
        if let ToApp::Snapshot { rows, .. } | ToApp::PageRows { rows, .. } | ToApp::RowsChanged { rows, .. } = message
            && (self.lean() && !rows.is_empty() || self.slim() && rows.iter().any(|r| matches!(r.kind.as_str(), "tool" | "thinking")))
        {
            let mut cut = message.clone();
            if let ToApp::Snapshot { rows, .. } | ToApp::PageRows { rows, .. } | ToApp::RowsChanged { rows, .. } = &mut cut {
                rows.iter_mut().for_each(|r| self.cut(r));
            }
            let text = serde_json::to_string(&cut).expect("messages serialize");
            return self.hold(&cut, move || text);
        }
        // A lean client's live state as it draws it: the context as the whole percent it shows
        // (rounded up to that percent's first token), and nothing when that's what it has.
        if self.lean()
            && let ToApp::Live { thread, live } = message
        {
            let mut live = live.clone();
            if let (Some(t), Some(w)) = (live.context_tokens, live.context_window)
                && w >= 100
            {
                let percent = t.min(w) * 100 / w;
                live.context_tokens = Some((percent * w).div_ceil(100));
            }
            let cut = ToApp::Live { thread: thread.clone(), live };
            let text = serde_json::to_string(&cut).expect("messages serialize");
            if self.sent_live.lock().unwrap().insert(thread.clone(), text.clone()).as_ref() == Some(&text) {
                return;
            }
            return self.hold(&cut, move || text);
        }
        if matches!(message, ToApp::Options { .. }) {
            let at = std::sync::atomic::Ordering::Relaxed;
            let m = yh_proto::options_for(message, self.short_commands.load(at), self.compact.load(at), self.commands_later.load(at));
            let text = serde_json::to_string(&m).expect("messages serialize");
            return self.hold(&m, move || text);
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
                p.working.clear();
            }
            ToApp::ThreadUpserted { thread, .. } => {
                p.working.remove(&thread.id);
                p.upserts.insert(thread.id.clone(), (n, text()));
            }
            ToApp::ThreadsLive { live } => {
                for l in live {
                    // When it was saved, if a copy waiting said so and this one doesn't.
                    let updated_at = l.updated_at.or_else(|| p.working.get(&l.id).and_then(|(_, w)| w.updated_at));
                    p.working.insert(l.id.clone(), (n, yh_proto::ThreadLive { updated_at, ..l.clone() }));
                }
            }
            ToApp::ThreadRemoved { id, .. } => {
                p.upserts.remove(id);
                p.working.remove(id);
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
                self.rows_anew(thread);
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
        if self.slim() || self.lean() {
            let mut cut = rows.to_vec();
            cut.iter_mut().for_each(|r| self.cut(r));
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
        drop(p);
        self.rows_anew(thread);
    }

    /// The client is about to hold `thread`'s rows as a snapshot gives them: rows streamed after
    /// go whole again.
    pub(crate) fn rows_anew(&self, thread: &str) {
        self.sent_rows.lock().unwrap().remove(thread);
        self.sent_live.lock().unwrap().remove(thread);
    }

    /// A row as the client draws it: what's compared to the copy sent before.
    fn drawn(r: &Row) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        serde_json::to_string(&Row { rev: 0, text_length: None, ..r.clone() }).expect("rows serialize").hash(&mut h);
        h.finish()
    }

    pub(crate) fn is_empty(&self) -> bool {
        let p = self.pending.lock().unwrap();
        p.replies.is_empty() && p.removed.is_empty() && p.threads.is_none() && p.upserts.is_empty() && p.working.is_empty() && p.slots.is_empty() && p.automations.is_none() && p.live.is_empty() && p.rows.is_empty() && p.patches.is_empty() && p.summaries.is_empty() && p.frame.is_none()
    }

    pub(crate) fn dropped(&self) -> bool {
        self.pending.lock().unwrap().dropped
    }

    /// Everything waiting, in the order it goes out, written out; held no more.
    pub(crate) fn take(&self) -> Vec<String> {
        let p = std::mem::take(&mut *self.pending.lock().unwrap());
        *self.first.lock().unwrap() = None;
        let mut rest: Vec<Held> = p.removed;
        rest.extend(p.threads);
        rest.extend(p.upserts.into_values());
        if let Some(n) = p.working.values().map(|(n, _)| *n).max() {
            let mut live: Vec<(u64, yh_proto::ThreadLive)> = p.working.into_values().collect();
            live.sort_by_key(|(n, _)| *n);
            let message = ToApp::ThreadsLive { live: live.into_iter().map(|(_, l)| l).collect() };
            rest.push((n, serde_json::to_string(&message).expect("messages serialize")));
        }
        rest.extend(p.slots.into_values());
        rest.extend(p.automations.and_then(|(n, whole)| self.automation_text(whole).map(|text| (n, text))));
        rest.extend(p.live.into_values());
        // (A snapshot or a whole copy may have left a thread with nothing waiting.) Rows the client
        // holds as they are stay behind.
        let mut sent = self.sent_rows.lock().unwrap();
        for (thread, (n, count, rows)) in p.rows.into_iter().filter(|(_, (_, _, r))| !r.is_empty()) {
            let had = sent.entry(thread.clone()).or_default();
            let rows: Vec<Row> = rows
                .into_values()
                .filter(|r| {
                    let h = Self::drawn(r);
                    had.insert(r.seq, h) != Some(h)
                })
                .collect();
            // A new row is never held already, so nothing left means the count didn't move.
            if rows.is_empty() {
                continue;
            }
            let message = ToApp::RowsChanged { thread, count, rows };
            rest.push((n, serde_json::to_string(&message).expect("messages serialize")));
        }
        for (thread, (_, _, patches)) in &p.patches {
            if let Some(had) = sent.get_mut(thread) {
                for seq in patches.keys() {
                    had.remove(seq);
                }
            }
        }
        drop(sent);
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

    /// How much longer what waits may: held up to `linger` after the first of it came, so what
    /// comes in that time goes in the same frame (a frame costs a zstd block's overhead). None:
    /// send now (a reply waits, or the time's up).
    /// `linger` is for what's read as it comes (a reply's text, a message, the live state with
    /// its cards); a turn's steps alone (tool calls, thinking, notices), the list and the rest
    /// (what's working, limits) may wait `LIST_LINGER`, as they're glanced at, not followed.
    pub(crate) fn linger(&self, linger: std::time::Duration) -> Option<std::time::Duration> {
        let linger = {
            let p = self.pending.lock().unwrap();
            if !p.replies.is_empty() || p.frame.is_some() || linger.is_zero() {
                return None;
            }
            let read = |r: &Row| !matches!(r.kind.as_str(), "tool" | "thinking" | "notice");
            let followed = !p.patches.is_empty() || !p.live.is_empty() || p.rows.values().any(|(_, _, rows)| rows.values().any(read));
            if followed { linger } else { linger.max(LIST_LINGER) }
        };
        let first = (*self.first.lock().unwrap())?;
        linger.checked_sub(first.elapsed()).filter(|d| !d.is_zero())
    }

    fn poke(&self) {
        self.first.lock().unwrap().get_or_insert_with(std::time::Instant::now);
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

    /// A row whose new copy draws as the one sent (only its `rev` or a cut thinking row's length
    /// moved) isn't sent again; one that changed is; a snapshot or added text starts over.
    #[test]
    fn rows_the_client_holds_as_they_are_stay_behind() {
        let (o, _waits) = Outbox::new().unwrap();
        o.set_slim(true);
        let think = |rev, n| Row { seq: 4, rev, kind: "thinking".into(), text: "t".repeat(n), ..Default::default() };
        o.push_rows("t", 5, &[think(1, 300), row(3, 1, "a")]);
        assert_eq!(kinds(&o.take()), ["rows_changed"]);
        o.push_rows("t", 5, &[think(2, 400), row(3, 2, "a")]);
        assert!(o.take().is_empty(), "only rev and the cut length moved");
        o.push_rows("t", 5, &[think(3, 500), row(3, 3, "ab")]);
        let out = o.take();
        let ToApp::RowsChanged { rows, .. } = serde_json::from_str(&out[0]).unwrap() else { panic!() };
        assert_eq!(rows.iter().map(|r| r.seq).collect::<Vec<_>>(), [3]);
        // A snapshot: the client holds what it says, so the next copy goes whole.
        let snapshot = ToApp::Snapshot { thread: "t".into(), first_seq: 0, count: 5, rows: vec![], saved_rev: None };
        o.push(&snapshot, || serde_json::to_string(&snapshot).unwrap());
        let _ = o.take();
        o.push_rows("t", 5, &[row(3, 4, "ab")]);
        assert_eq!(kinds(&o.take()), ["rows_changed"]);
        // Text added: the client's copy is longer than the one sent, so the next whole one goes.
        let patch = ToApp::RowsPatched { thread: "t".into(), count: 5, patches: vec![RowPatch { seq: 3, rev: 5, at: 2, text: "c".into() }] };
        o.push(&patch, || serde_json::to_string(&patch).unwrap());
        assert_eq!(kinds(&o.take()), ["rows_patched"]);
        o.push_rows("t", 5, &[row(3, 6, "ab")]);
        assert_eq!(kinds(&o.take()), ["rows_changed"]);
        o.forget("t");
        o.push_rows("t", 5, &[row(3, 7, "ab")]);
        assert_eq!(kinds(&o.take()), ["rows_changed"], "watched again: whole");
    }

    /// What's working in threads waits as each thread's newest, all in one message; a whole
    /// thread after makes its copy stale.
    #[test]
    fn whats_working_goes_as_one() {
        use yh_proto::ThreadLive;
        let (o, _waits) = Outbox::new().unwrap();
        let send = |m: ToApp| o.push(&m, || serde_json::to_string(&m).unwrap());
        let live = |id: &str, jobs, updated_at| ThreadLive { id: id.into(), jobs, updated_at, ..Default::default() };
        send(ToApp::ThreadsLive { live: vec![live("a", 1, Some(5.0)), live("b", 2, None)] });
        send(ToApp::ThreadsLive { live: vec![live("a", 3, None), live("c", 0, None)] });
        let out = o.take();
        assert_eq!(kinds(&out), ["threads_live"]);
        let ToApp::ThreadsLive { live: got } = serde_json::from_str(&out[0]).unwrap() else { panic!() };
        assert_eq!(got, vec![live("b", 2, None), live("a", 3, Some(5.0)), live("c", 0, None)]);
        send(ToApp::ThreadsLive { live: vec![live("a", 4, None)] });
        let thread = yh_proto::Thread { id: "a".into(), project_id: "p".into(), title: "A".into(), created_at: 0.0, updated_at: 0.0, pinned: false, settled: false, model: None, effort: None, active: false, running: false, waiting: false, jobs: 0, agent: None, automation_id: None, parent_id: None, settled_at: None, wake_loop: None };
        send(ToApp::ThreadUpserted { thread, list_hash: None });
        assert_eq!(kinds(&o.take()), ["thread_upserted"]);
    }

    /// A lean client's live state goes with its context as the percent it shows, and not again
    /// when that draws the same; a snapshot of the thread sends it again.
    #[test]
    fn live_state_goes_as_it_draws() {
        let (o, _waits) = Outbox::new().unwrap();
        o.set_lean(true);
        let live = |tokens| ToApp::Live { thread: "t".into(), live: yh_proto::Live { running: true, context_tokens: Some(tokens), context_window: Some(1234), ..Default::default() } };
        let send = |m: ToApp| o.push(&m, || serde_json::to_string(&m).unwrap());
        send(live(500));
        let out = o.take();
        let ToApp::Live { live: got, .. } = serde_json::from_str(&out[0]).unwrap() else { panic!() };
        let shown = |t: u64| t * 100 / 1234;
        assert_eq!(shown(got.context_tokens.unwrap()), shown(500), "{got:?}");
        send(live(501));
        assert!(o.take().is_empty(), "the same percent");
        send(live(520));
        assert_eq!(o.take().len(), 1, "the next percent");
        o.rows_anew("t");
        send(live(520));
        assert_eq!(o.take().len(), 1, "after a snapshot");
    }

    /// What waits is held a moment so what follows shares its frame: rows briefly, the list
    /// longer, a reply not at all.
    #[test]
    fn what_waits_lingers_by_kind() {
        use std::time::Duration;
        let (o, _waits) = Outbox::new().unwrap();
        let short = Duration::from_millis(300);
        assert_eq!(o.linger(short), None, "nothing waits");
        o.push(&ToApp::ThreadsLive { live: vec![yh_proto::ThreadLive { id: "a".into(), ..Default::default() }] }, || "{}".into());
        assert!(o.linger(short).unwrap() > Duration::from_millis(500), "the list waits longer");
        let step = Row { kind: "tool".into(), ..row(0, 1, "") };
        o.push_rows("t", 1, &[step]);
        assert!(o.linger(short).unwrap() > Duration::from_millis(500), "a step alone waits longer too");
        o.push_rows("t", 2, &[row(1, 1, "x")]);
        assert!(o.linger(short).unwrap() <= short, "a reply's text waits less");
        assert_eq!(o.linger(Duration::ZERO), None, "switched off");
        o.push(&ToApp::Error { message: "m".into() }, || "{}".into());
        assert_eq!(o.linger(short), None, "a reply goes now");
        o.take();
        assert_eq!(o.linger(short), None, "taken");
    }
}
