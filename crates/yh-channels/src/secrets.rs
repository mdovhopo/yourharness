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

/// Edits the development secrets file in place (kept 0600), other entries untouched.
fn edit_file(path: &str, change: impl FnOnce(&mut serde_json::Value)) -> Result<(), String> {
    let mut v: serde_json::Value = std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_else(|| serde_json::json!({}));
    change(&mut v);
    let text = serde_json::to_string_pretty(&v).map_err(|e| e.to_string())?;
    let tmp = format!("{path}.tmp");
    std::fs::write(&tmp, text).map_err(|e| format!("Can't write the secrets file: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path).map_err(|e| format!("Can't write the secrets file: {e}"))
}

/// A bot's tokens into the development file, as `from_file` reads them.
pub fn to_file(path: &str, key: &str, app: &Secret, bot: &Secret, user: Option<&Secret>) -> Result<(), String> {
    edit_file(path, |v| {
        if !v.get("bots").is_some_and(|b| b.is_object()) {
            v["bots"] = serde_json::json!({});
        }
        v["bots"][key] = serde_json::json!({ "app_token": app.expose(), "bot_token": bot.expose(), "user_token": user.map(|u| u.expose()) });
    })
}

/// The development file's configuration refresh token (`config.refresh`).
pub fn config_refresh_from_file(path: &str) -> Option<Secret> {
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    v.pointer("/config/refresh").and_then(|r| r.as_str()).map(Secret::new)
}

/// A rotated configuration token back into the development file, so its script keeps working.
pub fn config_to_file(path: &str, access: &Secret, refresh: &Secret, exp: f64) -> Result<(), String> {
    edit_file(path, |v| {
        if !v.get("config").is_some_and(|c| c.is_object()) {
            v["config"] = serde_json::json!({});
        }
        v["config"]["access"] = access.expose().into();
        v["config"]["refresh"] = refresh.expose().into();
        v["config"]["exp"] = exp.into();
    })
}
