//! The line between the app and its backend (docs/backend-split.md), counted: how often each file
//! of the app reaches past it, against `boundary.txt`. The numbers only go down, until the app
//! needs nothing but the protocol.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// What a client may not do, by column: each use counts.
const CLIENT: &[(&str, &[&str])] = &[
    // The state objects themselves, rather than a message and its answer.
    ("state", &["crate::state", "Workspace", "ThreadState", "workspace", "ws"]),
    // The backend's crates.
    ("core", &["yh_core", "yh_engine", "yh_channels", "yh_server"]),
    // What's saved.
    ("store", &["library", "db"]),
    // This Mac's disk: the project may be on another machine.
    ("disk", &["std::fs", "fs::read", "fs::write", "File::open", "exists()", "is_dir()", "is_file()", "read_to_string"]),
    ("process", &["Command::new"]),
];

/// What the backend may not do: reach into the app, or hold what's only for drawing.
const BACKEND: &[(&str, &[&str])] = &[
    ("app", &["crate::ui", "crate::platform", "crate::browser", "crate::webview", "crate::keep_awake", "crate::theme", "crate::probe"]),
    ("view", &["ListState", "ListOffset", "Window", "px", "WorkspaceEvent"]),
];

type Counts = BTreeMap<String, usize>;

fn source() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn saved_file() -> PathBuf {
    source().join("boundary.txt")
}

/// `text` without comments and tests.
fn code(text: &str) -> String {
    let text = text.split("#[cfg(test)]\nmod tests").next().unwrap_or_default();
    text.lines().filter(|l| !l.trim_start().starts_with("//")).map(|l| l.split(" // ").next().unwrap_or_default()).collect::<Vec<_>>().join("\n")
}

/// How often `word` stands in `text` on its own (`ws` isn't in `rows`).
fn count(text: &str, word: &str) -> usize {
    let part = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(word)
        .filter(|(at, _)| {
            let after = &text[at + word.len()..];
            !text[..*at].chars().next_back().is_some_and(part) && (word.ends_with(')') || !after.chars().next().is_some_and(part))
        })
        .count()
}

fn files(folder: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().path()).collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") && path.file_name().is_some_and(|n| n != "boundary.rs") {
            out.push(path);
        }
    }
}

fn counted() -> BTreeMap<String, Counts> {
    let root = source();
    let mut all = vec![];
    files(&root, &mut all);
    all.iter()
        .map(|path| {
            let name = path.strip_prefix(&root).unwrap().to_string_lossy().into_owned();
            let text = code(&std::fs::read_to_string(path).unwrap());
            let kinds = if name.starts_with("state/") { BACKEND } else { CLIENT };
            (name, kinds.iter().map(|(kind, words)| (kind.to_string(), words.iter().map(|w| count(&text, w)).sum())).collect())
        })
        .collect()
}

fn parse(text: &str) -> BTreeMap<String, Counts> {
    text.lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let mut words = l.split_whitespace();
            let name = words.next().unwrap().to_string();
            (name, words.filter_map(|w| w.split_once('=')).map(|(k, n)| (k.to_string(), n.parse().unwrap())).collect())
        })
        .collect()
}

fn print(all: &BTreeMap<String, Counts>) -> String {
    let mut out = String::from("# How often each file reaches past the line between app and backend (boundary.rs).\n# Written by YH_BOUNDARY=save cargo test -p yh-app boundary\n");
    for (name, counts) in all {
        let line: Vec<String> = counts.iter().filter(|(_, n)| **n > 0).map(|(k, n)| format!("{k}={n}")).collect();
        out += format!("{name} {}", line.join(" ")).trim_end();
        out.push('\n');
    }
    out
}

/// Each count that went up: (file, column, saved, now).
fn risen<'a>(saved: &BTreeMap<String, Counts>, now: &'a BTreeMap<String, Counts>) -> Vec<(&'a str, &'a str, usize, usize)> {
    let mut out = vec![];
    for (name, counts) in now {
        for (kind, n) in counts {
            let was = saved.get(name).and_then(|c| c.get(kind)).copied().unwrap_or(0);
            if *n > was {
                out.push((name.as_str(), kind.as_str(), was, *n));
            }
        }
    }
    out
}

/// Files already converted: on record with nothing left.
fn converted(saved: &BTreeMap<String, Counts>, name: &str) -> bool {
    saved.get(name).is_some_and(|c| c.values().all(|n| *n == 0))
}

#[test]
fn the_app_reaches_past_the_line_no_more_than_before() {
    let saved = parse(&std::fs::read_to_string(saved_file()).unwrap_or_default());
    let now = counted();
    let up = risen(&saved, &now);
    let back: Vec<_> = up.iter().filter(|(name, ..)| converted(&saved, name)).collect();
    assert!(back.is_empty(), "These files need nothing but the protocol already, and stay so: {back:?}\nAdd a message to yh-proto instead (docs/backend-split.md).");
    if std::env::var("YH_BOUNDARY").as_deref() == Ok("save") {
        std::fs::write(saved_file(), print(&now)).unwrap();
        return;
    }
    let list: Vec<String> = up.iter().map(|(name, kind, was, n)| format!("  {name}: {kind} {was} → {n}")).collect();
    assert!(
        list.is_empty(),
        "The app and its backend are being taken apart (docs/backend-split.md), and these files now reach further across:\n{}\n\
         If there's a message for it in yh-proto, use that. If its area isn't converted yet and there's no other way,\n\
         save the new numbers and say why in the commit: YH_BOUNDARY=save cargo test -p yh-app boundary",
        list.join("\n")
    );
}

#[test]
fn backend_crates_know_nothing_of_the_app() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
    let names = |name: &str| -> Vec<String> {
        let text = std::fs::read_to_string(crates.join(name).join("Cargo.toml")).unwrap();
        text.lines().filter_map(|l| l.split(['=', '.', ' ']).next()).filter(|w| !w.is_empty() && !w.starts_with(['#', '['])).map(str::to_string).collect()
    };
    for name in ["yh-core", "yh-engine", "yh-channels", "yh-server", "yh-proto", "yh-cli"] {
        let bad: Vec<String> = names(name).into_iter().filter(|d| d == "yh-app" || d.starts_with("gpui")).collect();
        assert!(bad.is_empty(), "{name} depends on the app's side: {bad:?}");
    }
    // Clients in any language start from these: nothing of ours under them.
    let ours: Vec<String> = names("yh-proto").into_iter().filter(|d| d.starts_with("yh-")).collect();
    assert!(ours.is_empty(), "yh-proto depends on {ours:?}");
    let ours: Vec<String> = names("yh-cli").into_iter().filter(|d| d.starts_with("yh-") && d != "yh-proto" && d != "yh-client").collect();
    assert!(ours.is_empty(), "yh depends on more than the protocol: {ours:?}");
}

#[test]
fn counting() {
    let text = code("let ws = rows; // ws in a comment\n// ws\nws.go(); a.exists(); b_ws; ws2;\n#[cfg(test)]\nmod tests { ws }");
    assert_eq!(count(&text, "ws"), 2);
    assert_eq!(count(&text, "exists()"), 1);
    let saved = parse("# note\nui/a.rs state=2 disk=1\nui/done.rs\n");
    assert!(converted(&saved, "ui/done.rs") && !converted(&saved, "ui/a.rs") && !converted(&saved, "ui/new.rs"));
    let now = parse("ui/a.rs state=3 disk=1\nui/new.rs core=1\n");
    assert_eq!(risen(&saved, &now), [("ui/a.rs", "state", 2, 3), ("ui/new.rs", "core", 0, 1)]);
    assert_eq!(parse(&print(&now)), now);
}
