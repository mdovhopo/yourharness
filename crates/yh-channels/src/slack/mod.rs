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
