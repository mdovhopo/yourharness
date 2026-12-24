//! Whether the installed Claude Code is behind, and its own `claude update`, run when you ask.
//! The newest version comes from the plain-text file Anthropic publishes for each channel; nothing
//! about you or your install is sent. Blocking: call aside.
//!
//! `YH_CLAUDE_LATEST=<version>` stands in for the published version (tests, with a stand-in
//! `claude` first on `YH_PATH`), and `YH_CLAUDE_AHEAD=<version>` for the latest channel's when
//! that one is the stable channel's.

use crate::updates::Version;
use serde_json::Value;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, UNIX_EPOCH};

const RELEASES: &str = "https://downloads.claude.ai/claude-code-releases";

/// Which install `claude` is now: its real path, size and date. An update, by whatever means,
/// changes it; looking costs a few `stat`s.
pub fn stamp() -> Option<String> {
    stamp_of(&crate::claude::find_claude()?)
}

fn stamp_of(claude: &Path) -> Option<String> {
    let real = std::fs::canonicalize(claude).ok()?;
    let meta = std::fs::metadata(&real).ok()?;
    let at = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs();
    Some(format!("{}|{}|{at}", real.display(), meta.len()))
}

/// `2.1.354 (Claude Code)` → 2.1.354.
pub fn parse_version(text: &str) -> Option<Version> {
    text.split_whitespace().next().and_then(Version::parse).filter(|v| v.numbers.len() >= 3)
}

/// The installed version, as `claude --version` says it.
pub fn installed() -> Option<Version> {
    match crate::agents::probe("claude", Some(&crate::claude::find_claude()?)).state {
        crate::agents::State::Ready(text) => parse_version(&text),
        _ => None,
    }
}

/// The channel this install follows: Homebrew's `claude-code` cask is the stable one, else what
/// Claude Code's settings say, else `latest`.
fn channel(real_path: &str, settings: Option<&Value>) -> &'static str {
    let stable = real_path.contains("/Caskroom/claude-code/") || settings.is_some_and(|s| s["autoUpdatesChannel"] == "stable");
    if stable {
        "stable"
    } else {
        "latest"
    }
}

fn real_path() -> String {
    crate::claude::find_claude().and_then(|p| std::fs::canonicalize(p).ok()).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
}

fn channel_now() -> &'static str {
    let real = real_path();
    let env = crate::shell_env::environment();
    let folder = env.get("CLAUDE_CONFIG_DIR").cloned().unwrap_or_else(|| format!("{}/.claude", std::env::var("HOME").unwrap_or_default()));
    let settings = std::fs::read(Path::new(&folder).join("settings.json")).ok().and_then(|d| serde_json::from_slice(&d).ok());
    channel(&real, settings.as_ref())
}

/// What's published for this install.
#[derive(Clone, Debug, PartialEq)]
pub struct Published {
    /// The newest on its channel: what `claude update` installs.
    pub version: Version,
    /// On the stable channel, what the latest one has. New models come there first (Opus 5.6
    /// needed 2.1.354 while stable was at 2.1.352), and `claude update` never says so.
    pub ahead: Option<Ahead>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Ahead {
    pub version: Version,
    /// What to run to move to the latest channel.
    pub command: &'static str,
}

pub fn published() -> Result<Published, String> {
    let homebrew = real_path().contains("/Caskroom/");
    let ahead = |version| Ahead { version, command: move_command(homebrew) };
    if let Ok(v) = std::env::var("YH_CLAUDE_LATEST") {
        let version = parse_version(&v).ok_or("YH_CLAUDE_LATEST isn't a version.")?;
        return Ok(Published { version, ahead: std::env::var("YH_CLAUDE_AHEAD").ok().and_then(|v| parse_version(&v)).map(ahead) });
    }
    let channel = channel_now();
    let version = newest_on(channel)?;
    // Only a hint: without it, the channel's own version still counts.
    let ahead = (channel == "stable").then(|| newest_on("latest").ok()).flatten().map(ahead);
    Ok(Published { version, ahead })
}

fn move_command(homebrew: bool) -> &'static str {
    if homebrew {
        "brew uninstall --cask claude-code && brew install --cask claude-code@latest"
    } else {
        "claude install latest"
    }
}

fn newest_on(channel: &str) -> Result<Version, String> {
    let url = format!("{RELEASES}/{channel}");
    let out = Command::new("/usr/bin/curl").args(["-fsSL", "--max-time", "20", &url]).stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    parse_version(&String::from_utf8_lossy(&out.stdout)).ok_or_else(|| "The published version couldn't be read.".into())
}

/// Runs `claude update` and says which version is installed after it: an error when it failed, or
/// finished without changing anything (with the last thing it said).
pub fn update() -> Result<Version, String> {
    let claude = crate::claude::find_claude().ok_or(crate::claude::CLAUDE_NOT_FOUND)?;
    let before = installed();
    let mut command = Command::new(claude);
    command.arg("update");
    crate::shell_env::apply(&mut command);
    let (ok, said) = run(command, Duration::from_secs(600))?;
    let after = installed();
    result(ok, &said, before, after)
}

fn result(ok: bool, said: &str, before: Option<Version>, after: Option<Version>) -> Result<Version, String> {
    let last = said.lines().map(str::trim).filter(|l| !l.is_empty()).last().unwrap_or("It said nothing.");
    if !ok {
        return Err(last.to_string());
    }
    let after = after.ok_or("Claude Code doesn't answer after the update.")?;
    match before {
        Some(b) if after <= b => Err(format!("Still on {after}. {last}")),
        _ => Ok(after),
    }
}

/// (succeeded, everything it printed), stopped after `limit`. Its output goes to a file, so a
/// chatty one never blocks on a full pipe.
fn run(mut command: Command, limit: Duration) -> Result<(bool, String), String> {
    let path = std::env::temp_dir().join(format!("yh-claude-update-{}.log", std::process::id()));
    let log = std::fs::File::create(&path).map_err(|e| e.to_string())?;
    let errors = log.try_clone().map_err(|e| e.to_string())?;
    let mut child = command.stdin(Stdio::null()).stdout(log).stderr(errors).spawn().map_err(|e| e.to_string())?;
    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let said = String::from_utf8_lossy(&std::fs::read(&path).unwrap_or_default()).into_owned();
    let _ = std::fs::remove_file(&path);
    status.map(|s| (s.success(), said)).ok_or_else(|| "claude update didn't finish in ten minutes.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn reads_versions() {
        assert_eq!(parse_version("2.1.354 (Claude Code)"), Some(v("2.1.354")));
        assert_eq!(parse_version("2.1.354\n"), Some(v("2.1.354")));
        assert_eq!(parse_version("<html> 404"), None);
        assert_eq!(parse_version(""), None);
        assert!(v("2.1.354") > v("2.1.99"));
    }

    #[test]
    fn follows_the_installs_channel() {
        let stable = serde_json::json!({"autoUpdatesChannel": "stable"});
        assert_eq!(channel("/Users/a/.local/share/claude/versions/2.1.354", None), "latest");
        assert_eq!(channel("/Users/a/.local/share/claude/versions/2.1.354", Some(&stable)), "stable");
        assert_eq!(channel("/opt/homebrew/Caskroom/claude-code/2.1.352/claude", None), "stable");
        assert_eq!(channel("/opt/homebrew/Caskroom/claude-code@latest/2.1.354/claude", None), "latest");
    }

    #[test]
    fn an_update_that_changed_nothing_is_a_failure() {
        assert_eq!(result(true, "Successfully updated", Some(v("2.1.337")), Some(v("2.1.354"))), Ok(v("2.1.354")));
        assert_eq!(result(true, "Managed by nix\n\n", Some(v("2.1.337")), Some(v("2.1.337"))), Err("Still on 2.1.337. Managed by nix".into()));
        assert_eq!(result(false, "Checking\nNo permission\n", Some(v("2.1.337")), Some(v("2.1.337"))), Err("No permission".into()));
        assert!(result(true, "", Some(v("2.1.337")), None).is_err());
    }

    #[test]
    fn the_stamp_changes_with_the_install() {
        let dir = std::env::temp_dir().join(format!("yh-claude-stamp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b, link) = (dir.join("2.1.337"), dir.join("2.1.354"), dir.join("claude"));
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();
        std::os::unix::fs::symlink(&a, &link).unwrap();
        let before = stamp_of(&link).unwrap();
        assert_eq!(stamp_of(&link).unwrap(), before);
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&b, &link).unwrap();
        assert_ne!(stamp_of(&link).unwrap(), before);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
