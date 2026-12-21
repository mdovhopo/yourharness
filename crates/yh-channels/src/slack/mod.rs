//! Slack: Socket Mode in ([`socket`]), the Web API out ([`web`]), and what an envelope means
//! ([`normalize`]).

pub mod connection;
pub mod normalize;
pub mod setup;
pub mod socket;
pub mod web;

#[cfg(test)]
mod tests;

pub use normalize::Identity;
pub use socket::{SocketClient, SocketConfig, SocketHandle};
pub use web::{Posted, Recipient, SessionStatus, SlackError, StatusApi, WebClient};
pub use connection::{SlackConfig, SlackConnection};

/// Slack's message ids are times (`1797784329.825109`): whether `a` came after `b`. Compared
/// as whole seconds and microseconds (an f64 can't tell two a microsecond apart).
pub fn ts_after(a: &str, b: &str) -> bool {
    fn parts(t: &str) -> Option<(u64, u64)> {
        let (s, f) = t.split_once('.').unwrap_or((t, "0"));
        Some((s.parse().ok()?, format!("{f:0<6}").get(..6)?.parse().ok()?))
    }
    match (parts(a), parts(b)) {
        (Some(x), Some(y)) => x > y,
        _ => a > b,
    }
}
