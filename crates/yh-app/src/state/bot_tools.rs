//! The `bot` tools a bot's session thread is given: react, post, read its conversation, look
//! someone up. They speak through the bot's live `Connection`, whatever the chat service is.
//! Its reply at a turn's end is posted for it; these are for what a reply can't do.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use yh_channels::{Connection, Voice};
use yh_core::mcp::{ToolResult, ToolServer, schema, tool};

/// Where the session's conversation is: shared with the runtime, which moves it on as
/// messages come in.
#[derive(Clone, Debug, Default)]
pub struct Here {
    pub conversation: String,
    /// The reply chain it answers in; `None`: the top of the conversation.
    pub thread: Option<String>,
    /// What `post` said here this turn (its id, words and voice): the turn's reply isn't posted
    /// again if it's the same, and replaces the last one if not (one message, not two).
    pub said: Vec<(String, String, Voice)>,
}

pub struct BotTools {
    pub conn: Option<Arc<dyn Connection>>,
    pub here: Arc<Mutex<Here>>,
    pub voice: Voice,
    /// What it posted as the owner: their echo isn't a message to act on.
    pub posted: Arc<Mutex<HashSet<String>>>,
}

pub const INSTRUCTIONS: &str = "## Chat tools (mcp__bot__*)\n\
Your final reply each turn is posted for you in the conversation: never `post` your answer, just reply. Use these only for what a reply can't do: \
`react` to acknowledge a message with an emoji instead of words (✅ `white_check_mark` done, 👍 `+1` agreed, 👀 `eyes` looking), \
`read_conversation` for earlier messages you weren't sent, `lookup_person` to know who someone is, \
`post` to say something now, mid-turn (a short progress note on long work), or in another conversation (asks the owner first).";

impl BotTools {
    fn conn(&self) -> Result<&Arc<dyn Connection>, ToolResult> {
        self.conn.as_ref().filter(|c| c.connected()).ok_or_else(|| ToolResult::error("The bot isn't connected to its chat right now."))
    }
}

impl ToolServer for BotTools {
    fn name(&self) -> &str {
        "bot"
    }

    fn tools(&self) -> Vec<Value> {
        vec![
            tool(
                "react",
                "Add (or remove) an emoji reaction on a message in this conversation: the quiet way to acknowledge. `emoji` is its shortcode name without colons: white_check_mark, +1, eyes, tada, x.",
                schema(json!({ "message": { "type": "string", "description": "The message's id (`id` in <message>)." }, "emoji": { "type": "string" }, "remove": { "type": "boolean" } }), &["message", "emoji"]),
                false,
                true,
            ),
            tool(
                "post",
                "Post a message now. Without `to`: in this conversation (in its current reply chain). With `to`: another conversation id (asks the owner first). Markdown. Keep it short.",
                schema(json!({ "text": { "type": "string" }, "to": { "type": "string" }, "thread": { "type": "string", "description": "A reply chain's id in that conversation." } }), &["text"]),
                false,
                true,
            ),
            tool(
                "read_conversation",
                "Read this conversation's latest messages (or a reply chain's), newest last.",
                schema(json!({ "thread": { "type": "string" }, "limit": { "type": "integer", "minimum": 1, "maximum": 100 } }), &[]),
                true,
                false,
            ),
            tool("lookup_person", "Who a chat user id is: name, whether a bot, time zone.", schema(json!({ "user": { "type": "string" } }), &["user"]), true, false),
        ]
    }

    fn call(&self, name: &str, args: &Value, _tool_use_id: Option<&str>) -> ToolResult {
        let conn = match self.conn() {
            Ok(c) => c.clone(),
            Err(e) => return e,
        };
        let here = self.here.lock().unwrap().clone();
        let s = |k: &str| args.get(k).and_then(Value::as_str).map(str::to_string);
        match name {
            "react" => {
                let (Some(message), Some(emoji)) = (s("message"), s("emoji")) else { return ToolResult::error("Give `message` and `emoji`.") };
                let emoji = emoji.trim_matches(':').to_string();
                let add = !args.get("remove").and_then(Value::as_bool).unwrap_or(false);
                match conn.react(&here.conversation, &message, &emoji, add, Voice::Bot) {
                    Ok(()) => ToolResult::text("Done."),
                    Err(e) => ToolResult::error(e),
                }
            }
            "post" => {
                let Some(text) = s("text").filter(|t| !t.trim().is_empty()) else { return ToolResult::error("Give `text`.") };
                let (to, thread) = match s("to") {
                    Some(to) if to != here.conversation => (to, s("thread")),
                    _ => (here.conversation.clone(), s("thread").or(here.thread.clone())),
                };
                match conn.post(&to, thread.as_deref(), &text, self.voice) {
                    Ok(ts) => {
                        if to == here.conversation {
                            self.here.lock().unwrap().said.push((ts.clone(), text.trim().to_string(), self.voice));
                        }
                        if self.voice == Voice::Owner {
                            self.posted.lock().unwrap().insert(ts.clone());
                        }
                        ToolResult::text(format!("Posted ({ts})."))
                    }
                    Err(e) => ToolResult::error(e),
                }
            }
            "read_conversation" => {
                let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(20).clamp(1, 100) as usize;
                let thread = s("thread");
                match conn.history(&here.conversation, thread.as_deref(), limit) {
                    Ok(list) => {
                        let mut out = String::new();
                        for m in list {
                            let who = conn.person(&m.user).map(|p| p.name).unwrap_or(m.user.clone());
                            out.push_str(&format!("<message id=\"{}\" from=\"{}\"{}>{}</message>\n", m.ts, who, m.thread_ts.as_deref().map(|t| format!(" thread=\"{t}\"")).unwrap_or_default(), m.text));
                        }
                        ToolResult::text(if out.is_empty() { "No messages.".into() } else { out })
                    }
                    Err(e) => ToolResult::error(e),
                }
            }
            "lookup_person" => {
                let Some(user) = s("user") else { return ToolResult::error("Give `user`.") };
                match conn.person(&user) {
                    Some(p) => ToolResult::text(format!("{} ({}){}{}", p.name, p.id, if p.is_bot { ", a bot" } else { "" }, p.timezone.map(|t| format!(", {t}")).unwrap_or_default())),
                    None => ToolResult::error("No one by that id."),
                }
            }
            _ => ToolResult::error(format!("No tool {name}.")),
        }
    }
}
