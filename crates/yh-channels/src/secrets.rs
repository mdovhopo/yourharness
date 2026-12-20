//! Where a bot's tokens live: the login keychain (generic passwords, one service a bot, one
//! account a token kind), or a development secrets file. Never settings, logs or exports.

use crate::redact::Secret;

/// Tokens of one Slack link.
#[derive(Clone, Debug, Default)]
pub struct SlackTokens {
    pub app: Option<Secret>,
    pub bot: Option<Secret>,
    pub user: Option<Secret>,
}

pub fn keychain_get(service: &str, account: &str) -> Option<Secret> {
    security_framework::passwords::get_generic_password(service, account).ok().and_then(|b| String::from_utf8(b).ok()).map(Secret::new)
}

pub fn keychain_set(service: &str, account: &str, value: &str) -> Result<(), String> {
    security_framework::passwords::set_generic_password(service, account, value.as_bytes()).map_err(|e| e.to_string())
}

pub fn keychain_delete(service: &str, account: &str) {
    let _ = security_framework::passwords::delete_generic_password(service, account);
}

pub fn from_keychain(service: &str) -> SlackTokens {
    SlackTokens { app: keychain_get(service, "app"), bot: keychain_get(service, "bot"), user: keychain_get(service, "user") }
}

/// `scripts/bots/slack_dev.py`'s file: `{"bots": {"<key>": {"app_token", "bot_token", "user_token"}}}`.
pub fn from_file(path: &str, key: &str) -> Result<SlackTokens, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("Can't read the secrets file: {e}"))?;
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|_| "The secrets file isn't JSON.".to_string())?;
    let b = v.pointer(&format!("/bots/{key}")).ok_or_else(|| format!("No bot {key} in the secrets file."))?;
    let get = |k: &str| b.get(k).and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(Secret::new);
    Ok(SlackTokens { app: get("app_token"), bot: get("bot_token"), user: get("user_token") })
}
