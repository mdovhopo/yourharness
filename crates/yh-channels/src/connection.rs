//! What a bot needs from any chat service, whatever it is: the runtime (yh-app's `state/bots.rs`)
//! only ever speaks this. Slack is the first ([`crate::slack::SlackConnection`]); Telegram,
//! Discord, Teams or a plain webhook fit the same shape: events in over a channel
//! ([`ChannelEvent`]), these calls out.
//!
//! Conventions every service maps to its own:
//! - A **conversation** is where messages go (a Slack channel or DM, a Telegram chat); a
//!   **thread** is a reply chain in it (Slack's `thread_ts`, a Telegram topic), `None` for the top.
//! - A **message id** is whatever names one message (Slack's `ts`).
//! - **Emoji** are named by their common shortcode without colons (`eyes`, `white_check_mark`,
//!   `+1`); a service without names maps them to Unicode.
//! - **Text** is Markdown; each service converts it.

use crate::event::Message;

/// A button, for a question the bot puts to someone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    /// Comes back as `Interaction::action_id`.
    pub id: String,
    pub label: String,
    /// Comes back as `Interaction::value`.
    pub value: String,
    pub style: ChoiceStyle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChoiceStyle {
    Plain,
    Primary,
    Danger,
}

/// What a conversation shows about the bot's work, where the service can show it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkStatus {
    /// Working on it (Slack: "Working…" and a Stop button).
    Working,
    /// Waiting on a person.
    Waiting,
    /// Done for now.
    Idle,
}

/// Who someone is, to name them to the agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Person {
    pub id: String,
    pub name: String,
    pub is_bot: bool,
    pub timezone: Option<String>,
}

/// Who posts. The bot under its own name, or its owner (the service's user token: the bot
/// speaks as you, by your choice).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Voice {
    Bot,
    Owner,
}

/// A channel a bot could watch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelInfo {
    pub id: String,
    /// As people know it: `#alerts`.
    pub name: String,
    /// The bot is in it (it hears what's said there, and can speak under its own name).
    pub member: bool,
    /// Its owner is in it (the bot hears it through them, when it listens for them).
    pub owner_in: bool,
    pub private: bool,
}

/// A live connection to one service, for one bot. Calls block (they're made off the main
/// thread); errors are plain text, already free of tokens.
pub trait Connection: Send + Sync {
    /// `"slack"`, `"telegram"`…
    fn service(&self) -> &'static str;
    /// The bot's own user id there, and its owner's (who installed it), if known.
    fn bot_user(&self) -> Option<String>;
    fn owner_user(&self) -> Option<String>;
    /// Whether it can post as its owner (`Voice::Owner`).
    fn can_speak_as_owner(&self) -> bool;
    /// Posts Markdown `text`; the new message's id.
    fn post(&self, conversation: &str, thread: Option<&str>, text: &str, voice: Voice) -> Result<String, String>;
    /// Replaces a message's text (one the bot posted).
    fn update(&self, conversation: &str, message: &str, text: &str, voice: Voice) -> Result<(), String>;
    /// A question with buttons; the new message's id. Answers come as `ChannelEvent::Interaction`.
    fn ask(&self, conversation: &str, thread: Option<&str>, text: &str, choices: &[Choice]) -> Result<String, String>;
    fn react(&self, conversation: &str, message: &str, emoji: &str, add: bool, voice: Voice) -> Result<(), String>;
    /// Shows the bot working, waiting or done in that thread, where the service has a place for
    /// it; a no-op elsewhere.
    fn set_status(&self, conversation: &str, thread: &str, status: WorkStatus) -> Result<(), String>;
    /// The latest messages of a thread (or the conversation's top), oldest first.
    fn history(&self, conversation: &str, thread: Option<&str>, limit: usize) -> Result<Vec<Message>, String>;
    fn person(&self, user: &str) -> Option<Person>;
    /// A conversation's name as people know it (`#eng`), when it has one.
    fn conversation_name(&self, _conversation: &str) -> Option<String> {
        None
    }
    /// The channels it could watch: those it's in, and public ones it could join.
    fn channels(&self) -> Result<Vec<ChannelInfo>, String> {
        Err("This service doesn't list its channels.".into())
    }
    /// One channel, named by its id (`C0123…`), a link to it or a message in it, or its exact
    /// name (`#eng`, `eng`): for channels the list leaves out (a big workspace) and pasted names.
    fn find_channel(&self, _query: &str) -> Result<ChannelInfo, String> {
        Err("This service can't look a channel up.".into())
    }
    /// Joins a public channel, so it hears what's said there.
    fn join(&self, _conversation: &str) -> Result<(), String> {
        Err("This service can't join channels by itself: invite the bot there.".into())
    }
    /// Whether the bot itself is in a conversation: it can speak there under its own name. A
    /// message it hears only through its owner (their DMs, channels it isn't in) is in one it
    /// isn't. Blocks (a lookup, cached).
    fn bot_in(&self, _conversation: &str) -> bool {
        true
    }
    /// The same asked of the service again, for when it matters now (it was tagged, or just
    /// added): what's cached may be from before someone added or removed it.
    fn bot_in_now(&self, conversation: &str) -> bool {
        self.bot_in(conversation)
    }
    /// Whether it hears what reaches its owner too (their DMs, mentions, channels), through
    /// their sign-in: Slack's events on behalf of users. `recheck` asks the service again (after
    /// its access was updated).
    fn hears_for_owner(&self, _recheck: bool) -> bool {
        false
    }
    /// What reached its owner after `after` (a message id: a time), across their DMs and the
    /// conversations they see, oldest first, at most `limit`: to catch up on what it missed
    /// while away. Empty where it can't look.
    fn search_since(&self, _after: &str, _limit: usize) -> Result<Vec<Message>, String> {
        Ok(vec![])
    }
    /// A link to a message, to point someone at it.
    fn link(&self, _conversation: &str, _message: &str) -> Option<String> {
        None
    }
    /// A message's link as its conversation, its id and the reply chain it's in.
    fn parse_link(&self, _url: &str) -> Option<(String, String, Option<String>)> {
        None
    }
    /// Opens (or finds) the direct conversation with a person.
    fn direct(&self, user: &str) -> Result<String, String>;
    /// Closes the connection: no more events.
    fn stop(&self);
    /// Connections open right now (0 while reconnecting).
    fn connected(&self) -> bool;
}
