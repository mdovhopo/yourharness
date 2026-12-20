//! Chat channels for YourHarness's bots (docs/bots/README.md): what arrives from a chat
//! service, normalized ([`ChannelEvent`]), and the calls that answer there. Slack first:
//! Socket Mode ([`slack::socket`]) and the Web API ([`slack::web`]). Plain threads and `flume`,
//! no async runtime, no GPUI; TLS is the system's (Security.framework, through `native-tls`).
//!
//! Tokens are [`Secret`]s and every error's text goes through [`redact`]: none reaches a log.
//! Tests and launch-hook runs talk to [`fake::FakeSlack`] (feature `fake`), never real Slack.

pub mod connection;
pub mod event;
pub mod redact;
pub mod secrets;
pub mod slack;

#[cfg(any(test, feature = "fake"))]
pub mod fake;

pub use event::{ChannelEvent, ChannelKind, ConnectionState, FileRef, Interaction, Message, Reaction, Stop};
pub use redact::{Secret, redact};
pub use connection::{ChannelInfo, Choice, ChoiceStyle, Connection, Person, Voice, WorkStatus};
