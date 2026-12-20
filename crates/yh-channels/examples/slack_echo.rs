//! Answers each DM and mention in its thread with `echo: <text>`, a 👀 first.
//!
//! ```sh
//! SLACK_APP_TOKEN=xapp-… SLACK_BOT_TOKEN=xoxb-… cargo run -p yh-channels --example slack_echo
//! ```
//!
//! The app needs Socket Mode on, an app-level token with `connections:write`, and a bot token
//! with `app_mentions:read`, `im:history`, `chat:write` and `reactions:write`, subscribed to the
//! `app_mention` and `message.im` events. Optional: `SLACK_API_URL` (another Web API base).

use yh_channels::slack::{Identity, SocketClient, SocketConfig, WebClient};
use yh_channels::{ChannelEvent, ChannelKind, Secret};

fn main() {
    let token = |name: &str| match std::env::var(name) {
        Ok(t) if !t.is_empty() => Secret::new(t),
        _ => {
            eprintln!("Set {name}.");
            std::process::exit(2);
        }
    };
    let app_token = token("SLACK_APP_TOKEN");
    let bot_token = token("SLACK_BOT_TOKEN");
    if !app_token.is_app_token() {
        eprintln!("SLACK_APP_TOKEN should be an app-level token (xapp-…), it's {app_token}.");
        std::process::exit(2);
    }
    let base = std::env::var("SLACK_API_URL").unwrap_or_else(|_| yh_channels::slack::web::DEFAULT_BASE_URL.to_string());
    let web = WebClient::with_base_url(bot_token, &base);
    let me = match web.auth_test() {
        Ok(me) => me,
        Err(e) => {
            eprintln!("auth.test failed: {e}");
            std::process::exit(1);
        }
    };
    println!("Signed in as {} ({}) in {}", me.user, me.user_id, me.team);

    let (tx, rx) = flume::unbounded();
    let config = SocketConfig {
        base_url: base.clone(),
        identity: Identity { bot_user_id: Some(me.user_id.clone()), bot_id: me.bot_id.clone(), app_id: std::env::var("SLACK_APP_ID").ok() },
        ..SocketConfig::default()
    };
    let _socket = SocketClient::start_with(app_token, config, tx);
    let mention = format!("<@{}>", me.user_id);

    for event in rx.iter() {
        match event {
            ChannelEvent::Message(m) if m.channel_kind == ChannelKind::Dm || m.mentions_bot => {
                println!("{} in {}: {}", m.user, m.channel, m.text);
                if let Err(e) = web.add_reaction(&m.channel, &m.ts, "eyes") {
                    eprintln!("reactions.add: {e}");
                }
                let text = m.text.replace(&mention, "");
                let reply = format!("echo: {}", text.trim());
                if let Err(e) = web.post_message(&m.channel, &reply, None, Some(m.thread_root())) {
                    eprintln!("chat.postMessage: {e}");
                }
            }
            ChannelEvent::Connection(state) => println!("connection: {state:?}"),
            other => println!("{other:?}"),
        }
    }
}
