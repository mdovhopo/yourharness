//! Prints what a bot's Socket Mode connection hears, normalized, and answers nothing: for
//! checking which events arrive (the bot's own, and its owner's through the user token's
//! event subscriptions).
//!
//! ```sh
//! SLACK_APP_TOKEN=xapp-… SLACK_BOT_TOKEN=xoxb-… cargo run -p yh-channels --example slack_listen
//! ```

use yh_channels::slack::{Identity, SocketClient, SocketConfig, WebClient};
use yh_channels::{ChannelEvent, Secret};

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
    let base = std::env::var("SLACK_API_URL").unwrap_or_else(|_| yh_channels::slack::web::DEFAULT_BASE_URL.to_string());
    let web = WebClient::with_base_url(bot_token, &base);
    let me = web.auth_test().unwrap_or_else(|e| {
        eprintln!("auth.test failed: {e}");
        std::process::exit(1);
    });
    println!("Listening as {} ({})", me.user, me.user_id);
    let (tx, rx) = flume::unbounded();
    let config = SocketConfig {
        base_url: base,
        identity: Identity { bot_user_id: Some(me.user_id.clone()), bot_id: me.bot_id.clone(), app_id: std::env::var("SLACK_APP_ID").ok() },
        ..SocketConfig::default()
    };
    let _socket = SocketClient::start_with(app_token, config, tx);
    for event in rx.iter() {
        match event {
            ChannelEvent::Message(m) => {
                let text: String = m.text.chars().take(80).collect();
                println!("message {:?} in {} thread {:?} from {} app {:?}: {text}", m.channel_kind, m.channel, m.thread_ts, m.user, m.from_app);
            }
            other => println!("{other:?}"),
        }
    }
}
