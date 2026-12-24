//! What clients asked for lately, by the ID each action carries, with its answer: a client whose
//! connection dropped sends an action again with the same ID and gets the first answer, and
//! nothing is done twice (feature `resend`).
//!
//! Kept in `actions.jsonl` in the data folder, so it holds over a restart. A line is written
//! *before* the action is done and another with its answer. After a crash in between nobody
//! knows whether it was done, and the client is told so instead of it being done again.
//!
//! Only IDs long enough to be unique (a UUID): `yh` numbers its actions from 1 on every run.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// The file in the data folder.
pub const FILE: &str = "actions.jsonl";
/// Shorter IDs may come again for something else.
const UNIQUE: usize = 32;
/// How long a client waits for the app to take an action.
const WAIT: Duration = Duration::from_secs(10);
/// How many are remembered, and for how long: a phone may be offline for days.
const MOST: usize = 4000;
const KEEP_SECONDS: f64 = 7.0 * 24.0 * 3600.0;

const NO_ANSWER: &str = "The app didn't answer.";
const CUT_OFF: &str = "YourHarness stopped while doing this. Check whether it was done before trying again.";

/// What the app says of an action: the thread or project it made, or why it wasn't done.
type Reply = Result<Option<String>, String>;

/// An action's answer, as `done` carries it.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Answer {
    pub error: Option<String>,
    pub thread: Option<String>,
    pub project: Option<String>,
}

impl Answer {
    pub fn error(e: impl Into<String>) -> Answer {
        Answer { error: Some(e.into()), ..Default::default() }
    }

    fn of(reply: Reply, makes_project: bool) -> Answer {
        match reply {
            Err(e) => Answer::error(e),
            Ok(made) if makes_project => Answer { project: made, ..Default::default() },
            Ok(made) => Answer { thread: made, ..Default::default() },
        }
    }
}

/// How asking the app went.
pub(crate) enum Asking {
    /// Answered without it: the action made no sense, or was done here.
    Answered(Answer),
    /// It has the action, and answers here.
    Waiting { reply: flume::Receiver<Reply>, makes_project: bool },
    /// It never got it, so it may be asked again.
    NotTaken(Answer),
}

enum State {
    /// Being done now, on another connection's thread.
    Doing,
    /// The app had it for `WAIT` and hadn't answered: whoever asks next waits on.
    Late { reply: flume::Receiver<Reply>, makes_project: bool },
    Done(Answer),
    /// Started by a run of the app that ended before its answer.
    CutOff,
}

struct Entry {
    at: f64,
    state: State,
}

#[derive(Default)]
struct Inner {
    entries: HashMap<String, Entry>,
    /// Their IDs, oldest first.
    order: VecDeque<String>,
    /// None when it can't be written: then they're remembered until the app quits.
    file: Option<File>,
    lines: usize,
    path: PathBuf,
}

#[derive(Default)]
pub(crate) struct Answered {
    inner: Mutex<Inner>,
    changed: Condvar,
}

impl Answered {
    /// The data folder's, shared by every server on it (the phones' and the command line's), so
    /// an action asked again over the other one is known too.
    pub fn at(data_dir: &Path) -> Arc<Answered> {
        static OPEN: Mutex<Vec<(PathBuf, Weak<Answered>)>> = Mutex::new(Vec::new());
        let path = data_dir.canonicalize().unwrap_or_else(|_| data_dir.to_path_buf()).join(FILE);
        let mut open = OPEN.lock().unwrap();
        open.retain(|(_, a)| a.strong_count() > 0);
        if let Some(a) = open.iter().find(|(p, _)| *p == path).and_then(|(_, a)| a.upgrade()) {
            return a;
        }
        let a = Arc::new(Answered::open(path.clone()));
        open.push((path, Arc::downgrade(&a)));
        a
    }

    fn open(path: PathBuf) -> Answered {
        let mut inner = Inner { path, ..Default::default() };
        inner.read();
        inner.rewrite();
        Answered { inner: Mutex::new(inner), changed: Condvar::new() }
    }

    /// Does `ask` once for `id`: asked again it isn't called, and the first answer comes back,
    /// waited for if it's still being done.
    pub fn once(&self, id: Option<&str>, ask: impl FnOnce() -> Asking) -> Answer {
        let Some(id) = id.filter(|i| i.len() >= UNIQUE) else {
            return match ask() {
                Asking::Answered(a) | Asking::NotTaken(a) => a,
                Asking::Waiting { reply, makes_project } => reply.recv_timeout(WAIT).map_or_else(|_| Answer::error(NO_ANSWER), |r| Answer::of(r, makes_project)),
            };
        };
        let until = Instant::now() + WAIT;
        let mut inner = self.inner.lock().unwrap();
        let late = loop {
            let Some(entry) = inner.entries.get_mut(id) else {
                inner.start(id);
                break None;
            };
            match &entry.state {
                State::Done(a) => return a.clone(),
                State::CutOff => return Answer::error(CUT_OFF),
                State::Late { .. } => {
                    let State::Late { reply, makes_project } = std::mem::replace(&mut entry.state, State::Doing) else { unreachable!() };
                    break Some(Asking::Waiting { reply, makes_project });
                }
                State::Doing => {
                    let left = until.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Answer::error(NO_ANSWER);
                    }
                    inner = self.changed.wait_timeout(inner, left).unwrap().0;
                }
            }
        };
        drop(inner);
        let asking = late.unwrap_or_else(ask);
        let (answer, state) = match asking {
            Asking::Answered(a) => (a.clone(), Some(State::Done(a))),
            Asking::NotTaken(a) => (a, None),
            Asking::Waiting { reply, makes_project } => match reply.recv_timeout(WAIT) {
                Ok(r) => {
                    let a = Answer::of(r, makes_project);
                    (a.clone(), Some(State::Done(a)))
                }
                Err(flume::RecvTimeoutError::Timeout) => (Answer::error(NO_ANSWER), Some(State::Late { reply, makes_project })),
                // The app dropped it unanswered, as it quit: whether it was done, nobody knows.
                Err(flume::RecvTimeoutError::Disconnected) => (Answer::error(CUT_OFF), Some(State::CutOff)),
            },
        };
        self.inner.lock().unwrap().finish(id, state);
        self.changed.notify_all();
        answer
    }
}

impl Inner {
    fn start(&mut self, id: &str) {
        let at = yh_core::automations::now();
        self.entries.insert(id.to_string(), Entry { at, state: State::Doing });
        self.order.push_back(id.to_string());
        self.forget_old(at);
        self.write(&json!({ "id": id, "at": at }));
    }

    /// `state` for `id`, or, with none, as if it was never asked.
    fn finish(&mut self, id: &str, state: Option<State>) {
        let Some(entry) = self.entries.get_mut(id) else { return };
        let line = match state {
            Some(state) => {
                entry.state = state;
                line(id, entry)
            }
            None => {
                self.entries.remove(id);
                self.order.retain(|i| i != id);
                json!({ "id": id, "never": true })
            }
        };
        self.write(&line);
        if self.lines > MOST * 4 {
            self.rewrite();
        }
    }

    /// Forgets what's too old or too many, but for what's still being done.
    fn forget_old(&mut self, now: f64) {
        while let Some(first) = self.order.front() {
            let known = self.entries.get(first);
            let old = self.order.len() > MOST || known.is_none_or(|e| now - e.at > KEEP_SECONDS);
            if !old || known.is_some_and(|e| matches!(e.state, State::Doing)) {
                break;
            }
            self.entries.remove(first);
            self.order.pop_front();
        }
    }

    fn write(&mut self, line: &Value) {
        self.lines += 1;
        if let Some(Err(e)) = self.file.as_mut().map(|f| f.write_all(format!("{line}\n").as_bytes())) {
            eprintln!("{FILE}: {e}");
        }
    }

    /// What earlier runs left. A line cut short by a crash is skipped.
    fn read(&mut self) {
        let text = std::fs::read(&self.path).unwrap_or_default();
        for v in text.split(|b| *b == b'\n').filter_map(|l| serde_json::from_slice::<Value>(l).ok()) {
            let Some(id) = v["id"].as_str() else { continue };
            if v["never"] == true {
                self.entries.remove(id);
                self.order.retain(|i| i != id);
                continue;
            }
            let text = |k: &str| v[k].as_str().map(str::to_string);
            let state = if v["done"] == true { State::Done(Answer { error: text("error"), thread: text("thread"), project: text("project") }) } else { State::CutOff };
            let at = v["at"].as_f64().unwrap_or(0.0);
            if self.entries.insert(id.to_string(), Entry { at, state }).is_none() {
                self.order.push_back(id.to_string());
            }
        }
        self.forget_old(yh_core::automations::now());
    }

    /// The file written again with one line for each remembered, and open to add to.
    fn rewrite(&mut self) {
        use std::os::unix::fs::OpenOptionsExt;
        let text: String = self.order.iter().filter_map(|id| self.entries.get(id).map(|e| format!("{}\n", line(id, e)))).collect();
        let new = self.path.with_extension("jsonl.new");
        let written = (|| {
            let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&new)?;
            f.write_all(text.as_bytes())?;
            // Renamed under the open file: what's added goes on into it.
            std::fs::rename(&new, &self.path)?;
            Ok::<_, std::io::Error>(f)
        })();
        match written {
            Ok(f) => {
                self.file = Some(f);
                self.lines = self.order.len();
            }
            // The old file, if there's one open, is still added to.
            Err(e) => {
                self.lines = 0;
                eprintln!("{FILE}: {e}");
            }
        }
    }
}

fn line(id: &str, entry: &Entry) -> Value {
    let mut v = json!({ "id": id, "at": entry.at });
    if let State::Done(a) = &entry.state {
        v["done"] = true.into();
        for (k, text) in [("error", &a.error), ("thread", &a.thread), ("project", &a.project)] {
            if let Some(t) = text {
                v[k] = t.as_str().into();
            }
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("yh-answered-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn id(n: usize) -> String {
        format!("00000000-0000-4000-8000-{n:012}")
    }

    fn made(thread: &str) -> Answer {
        Answer { thread: Some(thread.into()), ..Default::default() }
    }

    #[test]
    fn asked_again_it_gets_the_first_answer_after_a_restart_too() {
        let dir = folder("again");
        let a = Answered::at(&dir);
        assert_eq!(a.once(Some(&id(1)), || Asking::Answered(made("t1"))), made("t1"));
        assert_eq!(a.once(Some(&id(2)), || Asking::Answered(Answer::error("No such thread."))), Answer::error("No such thread."));
        // Never reached the app: asked again, it's done.
        a.once(Some(&id(3)), || Asking::NotTaken(Answer::error("The app is gone.")));
        assert!(Arc::ptr_eq(&a, &Answered::at(&dir)), "one for the folder");
        drop(a);
        let a = Answered::at(&dir);
        assert_eq!(a.once(Some(&id(1)), || panic!("done twice")), made("t1"));
        assert_eq!(a.once(Some(&id(2)), || panic!("done twice")), Answer::error("No such thread."));
        assert_eq!(a.once(Some(&id(3)), || Asking::Answered(made("t3"))), made("t3"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn short_ids_and_none_are_done_every_time() {
        let dir = folder("short");
        let a = Answered::at(&dir);
        let times = AtomicUsize::new(0);
        for id in [Some("yh1"), Some("yh1"), None, None] {
            a.once(id, || {
                times.fetch_add(1, Ordering::SeqCst);
                Asking::Answered(Answer::default())
            });
        }
        assert_eq!(times.load(Ordering::SeqCst), 4);
        assert_eq!(std::fs::read_to_string(dir.join(FILE)).unwrap(), "");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn cut_off_by_a_crash_it_says_so_and_isnt_done_again() {
        let dir = folder("crash");
        // A run that ended while doing 1, and while writing 2's line.
        std::fs::write(dir.join(FILE), format!("{}\n{{\"id\":\"{}\",\"at", json!({ "id": id(1), "at": yh_core::automations::now() }), id(2))).unwrap();
        for _ in 0..2 {
            let a = Answered::at(&dir);
            assert_eq!(a.once(Some(&id(1)), || panic!("maybe done twice")), Answer::error(CUT_OFF));
        }
        // 2 was never begun: its line comes first.
        assert_eq!(Answered::at(&dir).once(Some(&id(2)), || Asking::Answered(made("t2"))), made("t2"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn asked_again_while_its_being_done_waits_for_the_same_answer() {
        let dir = folder("meanwhile");
        let a = Answered::at(&dir);
        let (reply, answer) = flume::bounded(1);
        let (began, begun) = flume::bounded(1);
        let first = std::thread::spawn({
            let a = a.clone();
            move || {
                a.once(Some(&id(1)), || {
                    began.send(()).unwrap();
                    Asking::Waiting { reply: answer, makes_project: true }
                })
            }
        });
        begun.recv().unwrap();
        let second = std::thread::spawn({
            let a = a.clone();
            move || a.once(Some(&id(1)), || panic!("done twice"))
        });
        std::thread::sleep(Duration::from_millis(50));
        reply.send(Ok(Some("p1".into()))).unwrap();
        let project = Answer { project: Some("p1".into()), ..Default::default() };
        assert_eq!((first.join().unwrap(), second.join().unwrap()), (project.clone(), project));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_file_and_what_its_held_stay_bounded() {
        let dir = folder("bounded");
        let old = yh_core::automations::now() - KEEP_SECONDS - 60.0;
        std::fs::write(dir.join(FILE), format!("{}\n", json!({ "id": id(999_999), "at": old, "done": true }))).unwrap();
        let a = Answered::at(&dir);
        assert!(a.inner.lock().unwrap().entries.is_empty(), "a week old");
        for n in 0..MOST * 3 {
            a.once(Some(&id(n)), || Asking::Answered(Answer::default()));
        }
        let inner = a.inner.lock().unwrap();
        assert_eq!((inner.entries.len(), inner.order.len()), (MOST, MOST));
        let lines = std::fs::read_to_string(dir.join(FILE)).unwrap().lines().count();
        assert!(lines <= MOST * 4 + 1 && lines == inner.lines, "{lines} lines, {} counted", inner.lines);
        assert!(!inner.entries.contains_key(&id(0)) && inner.entries.contains_key(&id(MOST * 3 - 1)));
        let _ = std::fs::remove_dir_all(dir);
    }
}
