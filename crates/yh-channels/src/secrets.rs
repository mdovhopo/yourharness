//! Where a bot's tokens live: the login keychain, or a development secrets file. Never
//! settings, logs or exports.
//!
//! In the Keychain they're one item, "YourHarness bots" (JSON: service → account → token),
//! read once a launch and kept in memory. macOS asks before an app it doesn't know reads an
//! item, and with the self-signed certificate every new build is one it doesn't know: one item
//! asks once a build, and Always Allow keeps it quiet until the next. 1.0.0-pre.4 and earlier
//! kept an item a token ("YourHarness bot <id>", account app/bot/user): each is moved into
//! the one the first time it's asked for.

use crate::redact::Secret;

/// Tokens of one Slack link.
#[derive(Clone, Debug, Default)]
pub struct SlackTokens {
    pub app: Option<Secret>,
    pub bot: Option<Secret>,
    pub user: Option<Secret>,
}

fn keychain_get(service: &str, account: &str) -> Option<Secret> {
    security_framework::passwords::get_generic_password(service, account).ok().and_then(|b| String::from_utf8(b).ok()).map(Secret::new)
}

fn keychain_set(service: &str, account: &str, value: &str) -> Result<(), String> {
    security_framework::passwords::set_generic_password(service, account, value.as_bytes()).map_err(|e| e.to_string())
}

fn keychain_delete(service: &str, account: &str) {
    let _ = security_framework::passwords::delete_generic_password(service, account);
}

const STORE_SERVICE: &str = "YourHarness bots";
const STORE_ACCOUNT: &str = "tokens";

/// The one item, as read this launch; services whose old items were looked for.
struct Store {
    tokens: serde_json::Map<String, serde_json::Value>,
    moved: std::collections::HashSet<String>,
}

static STORE: std::sync::Mutex<Option<Store>> = std::sync::Mutex::new(None);

/// The one item read (once a launch). `None`: the Keychain wouldn't say (you denied it, or it's
/// locked): asked again next time, and nothing written over it meanwhile.
fn with_store<T>(f: impl FnOnce(&mut Store) -> T) -> Option<T> {
    let mut held = STORE.lock().unwrap_or_else(|e| e.into_inner());
    if held.is_none() {
        let tokens = match security_framework::passwords::get_generic_password(STORE_SERVICE, STORE_ACCOUNT) {
            Ok(bytes) => serde_json::from_slice::<serde_json::Value>(&bytes).ok().and_then(|v| v.as_object().cloned()).unwrap_or_default(),
            // errSecItemNotFound: none yet.
            Err(e) if e.code() == -25300 => serde_json::Map::new(),
            Err(_) => return None,
        };
        *held = Some(Store { tokens, moved: Default::default() });
    }
    held.as_mut().map(f)
}

fn save_store(store: &Store) -> Result<(), String> {
    let text = serde_json::Value::Object(store.tokens.clone()).to_string();
    keychain_set(STORE_SERVICE, STORE_ACCOUNT, &text)
}

/// A token from the one item (`service` a bot's or the configuration token's, `account` its
/// kind), moving that service's old items into it the first time.
pub fn stored(service: &str, account: &str) -> Option<Secret> {
    with_store(|store| {
        if store.moved.insert(service.to_string()) {
            let old: Vec<(&str, Secret)> = ["app", "bot", "user", "refresh"].into_iter().filter_map(|a| keychain_get(service, a).map(|s| (a, s))).collect();
            if !old.is_empty() {
                let entry = store.tokens.entry(service.to_string()).or_insert_with(|| serde_json::json!({}));
                for (a, s) in &old {
                    if entry.get(*a).is_none() {
                        entry[*a] = s.expose().into();
                    }
                }
                if save_store(store).is_ok() {
                    for (a, _) in &old {
                        keychain_delete(service, a);
                    }
                }
            }
        }
        store.tokens.get(service).and_then(|e| e.get(account)).and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(Secret::new)
    })
    .flatten()
}

/// Tokens into the one item, kept with the rest.
pub fn store(service: &str, tokens: &[(&str, &str)]) -> Result<(), String> {
    with_store(|store| {
        store.moved.insert(service.to_string());
        let entry = store.tokens.entry(service.to_string()).or_insert_with(|| serde_json::json!({}));
        for (account, value) in tokens {
            entry[*account] = (*value).into();
        }
        save_store(store)
    })
    .unwrap_or_else(|| Err("The Keychain didn't open (denied or locked).".into()))
}

pub fn from_keychain(service: &str) -> SlackTokens {
    SlackTokens { app: stored(service, "app"), bot: stored(service, "bot"), user: stored(service, "user") }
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
