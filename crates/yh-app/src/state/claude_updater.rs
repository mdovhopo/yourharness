//! Keeps an eye on the installed Claude Code (`yh_core::claude_update`). Its models are Claude
//! Code's own list, so when the install changes, by our Update or any other way, the list is
//! read again and open threads move to the new one as they go idle. A newer version published
//! shows as a card over the limits, whose Update runs `claude update`.
//!
//! Development runs on scratch data (`YH_DATA_DIR`) ask nothing online, and so never offer to
//! update your real `claude`, unless `YH_CLAUDE_LATEST=<version>` says what's newest.
//! `YH_CLAUDE_UPDATE=1` then presses Update, each step printed as `CLAUDE UPDATE …`.

use crate::state::workspace::Workspace;
use gpui_kit::{Context, WeakEntity};
use std::time::{Duration, Instant};
use yh_core::claude_update::{self, Ahead, Published};
use yh_core::updates::Version;

/// The version you waved away: no card for it again.
const DISMISSED: &str = "claudeUpdateDismissed";
/// How often the install is looked at (a few `stat`s), and the newest version asked for.
const LOOK_EVERY: Duration = Duration::from_secs(60);
const ASK_EVERY: Duration = Duration::from_secs(6 * 3600);

#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    Idle,
    Updating,
    /// Updated to it, said for a little while.
    Updated(Version),
    Failed(String),
}

pub struct ClaudeUpdater {
    workspace: WeakEntity<Workspace>,
    pub phase: Phase,
    pub installed: Option<Version>,
    published: Option<Published>,
    dismissed: Option<Version>,
    stamp: Option<String>,
    asked: Option<Instant>,
}

fn log(text: String) {
    if std::env::var("YH_DATA_DIR").is_ok() {
        eprintln!("CLAUDE UPDATE {text}");
    }
}

fn asks_online() -> bool {
    std::env::var("YH_DATA_DIR").is_err() || std::env::var("YH_CLAUDE_LATEST").is_ok()
}

impl ClaudeUpdater {
    pub fn new(workspace: WeakEntity<Workspace>, library: &yh_core::library::Library, cx: &mut Context<Self>) -> Self {
        let dismissed = library.setting(DISMISSED).and_then(|v| v.as_str().and_then(Version::parse));
        // Neither perf runs nor runs without a `claude` look.
        if std::env::var("YH_PERF").is_err() && std::env::var("YH_NO_CLAUDE").is_err() {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                loop {
                    let stamp = cx.background_executor().spawn(async { claude_update::stamp() }).await;
                    if this.update(cx, |u, cx| u.looked(stamp, cx)).is_err() {
                        break;
                    }
                    cx.background_executor().timer(LOOK_EVERY).await;
                }
            })
            .detach();
        }
        ClaudeUpdater { workspace, phase: Phase::Idle, installed: None, published: None, dismissed, stamp: None, asked: None }
    }

    /// The version to offer, when the installed one is behind it.
    pub fn available(&self) -> Option<&Version> {
        let (installed, latest) = (self.installed.as_ref()?, &self.published.as_ref()?.version);
        (latest > installed).then_some(latest)
    }

    /// On the stable channel, what the latest one has that this install doesn't. No card for it,
    /// stable being a choice: the model menu and Settings → Agents say so.
    pub fn ahead(&self) -> Option<&Ahead> {
        let installed = self.installed.as_ref()?;
        self.published.as_ref()?.ahead.as_ref().filter(|a| a.version > *installed)
    }

    /// As `available`, unless you waved that version away: for the sidebar's card.
    pub fn offered(&self) -> Option<&Version> {
        self.available().filter(|v| self.dismissed.as_ref().is_none_or(|d| *v > d))
    }

    fn looked(&mut self, stamp: Option<String>, cx: &mut Context<Self>) {
        let changed = stamp.is_some() && stamp != self.stamp;
        let due = asks_online() && self.asked.is_none_or(|at| at.elapsed() >= ASK_EVERY);
        // Mid-update the install changes under us: `finished` looks again.
        if self.phase == Phase::Updating || !(changed || due) {
            return;
        }
        if changed {
            let moves = self.stamp.is_some();
            self.stamp = stamp.clone();
            log(format!("install is {}", stamp.as_deref().unwrap_or_default()));
            let _ = self.workspace.update(cx, |ws, cx| ws.claude_install_seen(stamp.unwrap_or_default(), moves, cx));
        }
        if due {
            self.asked = Some(Instant::now());
        }
        cx.spawn(async move |this, cx| {
            let (installed, published) = cx.background_executor().spawn(async move { (claude_update::installed(), due.then(claude_update::published)) }).await;
            let _ = this.update(cx, |u, cx| {
                u.installed = installed;
                match published {
                    Some(Ok(p)) => u.published = Some(p),
                    // Offline, say: asked again in a quarter of an hour, no fuss made.
                    Some(Err(e)) => {
                        log(format!("couldn't ask: {e}"));
                        u.asked = Instant::now().checked_sub(ASK_EVERY - Duration::from_secs(900));
                    }
                    None => {}
                }
                log(format!("installed {:?}, offered {:?}, ahead {:?}", u.installed.as_ref().map(Version::to_string), u.offered().map(Version::to_string), u.ahead().map(|a| a.version.to_string())));
                cx.notify();
                if u.offered().is_some() && u.phase == Phase::Idle && std::env::var("YH_CLAUDE_LATEST").is_ok() && std::env::var("YH_CLAUDE_UPDATE").as_deref() == Ok("1") {
                    u.update(cx);
                }
            });
        })
        .detach();
    }

    /// The button: `claude update`, then the models read again.
    pub fn update(&mut self, cx: &mut Context<Self>) {
        if self.phase == Phase::Updating {
            return;
        }
        log("started".into());
        self.phase = Phase::Updating;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (result, stamp) = cx.background_executor().spawn(async { (claude_update::update(), claude_update::stamp()) }).await;
            let _ = this.update(cx, |u, cx| {
                log(format!("finished {:?}", result.as_ref().map(Version::to_string)));
                u.phase = match result {
                    Ok(v) => {
                        u.installed = Some(v.clone());
                        Phase::Updated(v)
                    }
                    Err(e) => Phase::Failed(e),
                };
                if stamp.is_some() && stamp != u.stamp {
                    u.stamp = stamp.clone();
                    let _ = u.workspace.update(cx, |ws, cx| ws.claude_install_seen(stamp.unwrap_or_default(), true, cx));
                }
                cx.notify();
            });
            cx.background_executor().timer(Duration::from_secs(10)).await;
            let _ = this.update(cx, |u, cx| {
                if matches!(u.phase, Phase::Updated(_)) {
                    u.phase = Phase::Idle;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The card goes: for good for the version it offered.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.phase = Phase::Idle;
        if let Some(v) = self.available().cloned() {
            let _ = self.workspace.update(cx, |ws, _| ws.library.set_setting(DISMISSED, &serde_json::Value::from(v.to_string())));
            self.dismissed = Some(v);
        }
        cx.notify();
    }
}
