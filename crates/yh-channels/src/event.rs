//! What a channel tells the bot runtime, whatever the chat service: [`ChannelEvent`].

use serde::{Deserialize, Serialize};

/// One thing that happened in a channel, normalized. Slack's IDs are kept as Slack gives them
/// (`T…` teams, `C…`/`D…`/`G…` conversations, `U…` users, `ts` strings).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChannelEvent {
    /// Someone wrote: a DM to the bot, a mention, or a message in a channel it's in.
    Message(Message),
    /// A button or menu in one of the bot's messages was used.
    Interaction(Interaction),
    /// A reaction was added to (or removed from) a message.
    Reaction(Reaction),
    /// Someone pressed Stop on the bot's work in a thread (Slack's agent session stop).
    Stop(Stop),
    /// The bot itself was added to a conversation (or joined it): its id.
    Joined(String),
    /// The connection to the service came up, went down, or can't be made.
    Connection(ConnectionState),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    /// A direct message (with the bot, or, heard through its owner, with them).
    Dm,
    /// A public channel.
    Channel,
    /// A private channel (Slack's `group`).
    Group,
    /// A direct message among several people (Slack's `mpim`).
    GroupDm,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub team: String,
    pub channel: String,
    pub channel_kind: ChannelKind,
    /// The thread it was written in; `None` for a message at the top of a channel or DM.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_ts: Option<String>,
    pub ts: String,
    pub user: String,
    /// As written, Slack's markup included (`<@U123>`, `<https://…|label>`).
    pub text: String,
    /// The text names the bot (`<@bot>`), or it came as Slack's `app_mention`. A DM doesn't
    /// count by itself: the runtime knows a DM is addressed to it.
    pub mentions_bot: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileRef>,
    /// Posted through this bot's own Slack app with a person's user token: the bot speaking as
    /// its owner, or a test. The runtime drops the ones it posted itself.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub via_app: bool,
    /// Posted by another app (an integration: alerts, CI, a form): its name. `user` is then its
    /// bot user, or its bot id when it has none. Only channels that take anyone's messages act on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_app: Option<String>,
    /// Who started the reply chain it's in (Slack's `parent_user_id`), when it's a reply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_user: Option<String>,
}

impl Message {
    /// The thread this message belongs to, or starts: its `thread_ts`, else its own `ts`.
    pub fn thread_root(&self) -> &str {
        self.thread_ts.as_deref().unwrap_or(&self.ts)
    }
}

/// A file shared with a message. Downloading `url_private` takes the bot token.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileRef {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mimetype: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url_private: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Interaction {
    pub team: String,
    pub action_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_id: Option<String>,
    /// A button's `value`, or the option a menu picked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    pub user: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// The message the button is in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_ts: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_ts: Option<String>,
    /// Where a reply to this interaction may be posted (Slack: valid 30 minutes, 5 uses).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Reaction {
    pub team: String,
    pub user: String,
    /// Its name without colons: `eyes`, `+1`.
    pub reaction: String,
    pub channel: String,
    /// The message reacted to.
    pub message_ts: String,
    /// Who wrote that message, when Slack says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_user: Option<String>,
    /// Added; `false` when it was taken off.
    pub added: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stop {
    pub team: String,
    pub channel: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_ts: Option<String>,
    pub user: String,
    /// The bot's streaming messages the service already stopped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub streaming_message_ts: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ConnectionState {
    /// At least one connection is open (it was down before).
    Connected,
    /// No connection is open; it keeps trying unless `reason` is final (`link_disabled`).
    Disconnected { reason: String },
    /// A connection can't be made. `fatal`: retrying won't help (a bad or revoked token), and
    /// the client stopped.
    Error { message: String, fatal: bool },
}
