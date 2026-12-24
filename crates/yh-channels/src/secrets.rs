//! Where a bot's tokens live: the login keychain, or a development secrets file. Never
//! settings, logs or exports.
//!
//! In the Keychain they're one item, "YourHarness bots" (JSON: service → account → token),
//! read once a launch and kept in memory. macOS asks before an app it doesn't know reads an
//! item, and with the self-signed certificate every new build is one it doesn't know: one item
//! asks once a build, and Always Allow keeps it quiet until the next. 1.0.0-pre.4 and earlier
//! kept an item a token ("YourHarness bot <id>", account app/bot/user): each is moved into
//! the one the first time it's asked for.
//!
//! Why a token can't be had is told apart ([`SecretsError`]): gone, refused by macOS, locked, or
//! unreadable, since each has its own way back. Nothing is ever written over an item that
//! couldn't be read: tokens saved meanwhile (Restore Slack Access) go to an item of their own
//! beside it (same service, the bot's as account), and move into the one once it opens.

use std::collections::HashSet;
use std::fmt;

use serde_json::{Map, Value, json};

use crate::redact::Secret;

/// Tokens of one Slack link.
#[derive(Clone, Debug, Default)]
pub struct SlackTokens {
    pub app: Option<Secret>,
    pub bot: Option<Secret>,
    pub user: Option<Secret>,
}

/// Why tokens can't be had, or kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecretsError {
    /// They aren't there: deleted, or another Mac's.
    Missing,
    /// They're there, and macOS (or you, at its prompt) refused.
    Denied,
    /// The keychain is locked, or couldn't ask.
    Locked,
    /// The item is there and isn't what this app writes.
    Damaged,
    Other(String),
}

impl fmt::Display for SecretsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            SecretsError::Missing => "Its Slack tokens aren't in the Keychain.",
            SecretsError::Denied => "macOS didn't let YourHarness read the Keychain.",
            SecretsError::Locked => "The Keychain is locked.",
            SecretsError::Damaged => "The Keychain item with the Slack tokens can't be read.",
            SecretsError::Other(e) => return write!(f, "The Keychain didn't open: {e}"),
        })
    }
}

impl From<SecretsError> for String {
    fn from(e: SecretsError) -> String {
        e.to_string()
    }
}

/// Security.framework's codes that mean something to act on.
fn from_status(code: i32, message: String) -> SecretsError {
    match code {
        // errSecItemNotFound
        -25300 => SecretsError::Missing,
        // errSecAuthFailed, errSecUserCanceled: Deny pressed, or a wrong password.
        -25293 | -128 => SecretsError::Denied,
        // errSecInteractionNotAllowed, errSecInteractionRequired
        -25308 | -25315 => SecretsError::Locked,
        _ => SecretsError::Other(message),
    }
}

/// Generic passwords by service and account: the login keychain, or a test's.
trait Keyring {
    fn get(&self, service: &str, account: &str) -> Result<String, SecretsError>;
    fn set(&self, service: &str, account: &str, value: &str) -> Result<(), SecretsError>;
    fn delete(&self, service: &str, account: &str) -> Result<(), SecretsError>;
}

struct Login;

impl Keyring for Login {
    fn get(&self, service: &str, account: &str) -> Result<String, SecretsError> {
        let bytes = security_framework::passwords::get_generic_password(service, account).map_err(|e| from_status(e.code(), e.to_string()))?;
        String::from_utf8(bytes).map_err(|_| SecretsError::Damaged)
    }

    fn set(&self, service: &str, account: &str, value: &str) -> Result<(), SecretsError> {
        security_framework::passwords::set_generic_password(service, account, value.as_bytes()).map_err(|e| from_status(e.code(), e.to_string()))
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), SecretsError> {
        security_framework::passwords::delete_generic_password(service, account).map_err(|e| from_status(e.code(), e.to_string()))
    }
}

const STORE_SERVICE: &str = "YourHarness bots";
const STORE_ACCOUNT: &str = "tokens";
const KINDS: [&str; 4] = ["app", "bot", "user", "refresh"];

/// The one item, as read this launch.
#[derive(Default)]
struct Held {
    tokens: Map<String, Value>,
    /// Services whose items of their own were looked for.
    moved: HashSet<String>,
}

struct Vault<K> {
    ring: K,
    /// `None`: not read yet, or it wasn't there or didn't open. Then it's read again next time,
    /// so an item put back (or allowed) counts without a restart.
    held: Option<Held>,
}

impl<K: Keyring> Vault<K> {
    const fn new(ring: K) -> Self {
        Self { ring, held: None }
    }

    /// The one item, out of `held` while it's worked on. No item yet is an empty one.
    fn take(&mut self) -> Result<Held, SecretsError> {
        if let Some(h) = self.held.take() {
            return Ok(h);
        }
        match self.ring.get(STORE_SERVICE, STORE_ACCOUNT) {
            Ok(text) => match serde_json::from_str::<Value>(&text) {
                Ok(Value::Object(tokens)) => Ok(Held { tokens, ..Held::default() }),
                _ => Err(SecretsError::Damaged),
            },
            Err(SecretsError::Missing) => Ok(Held::default()),
            Err(e) => Err(e),
        }
    }

    /// Held on to, unless there's nothing in it.
    fn keep(&mut self, held: Held) {
        self.held = (!held.tokens.is_empty()).then_some(held);
    }

    fn save(&self, held: &Held) -> Result<(), SecretsError> {
        self.ring.set(STORE_SERVICE, STORE_ACCOUNT, &Value::Object(held.tokens.clone()).to_string())
    }

    /// What was saved for `service` beside the one item while that didn't open.
    fn aside(&self, service: &str) -> Option<Map<String, Value>> {
        serde_json::from_str::<Value>(&self.ring.get(STORE_SERVICE, service).ok()?).ok()?.as_object().cloned()
    }

    /// A service's tokens by kind (empty: none kept).
    fn tokens(&mut self, service: &str) -> Result<Map<String, Value>, SecretsError> {
        let mut held = match self.take() {
            Ok(h) => h,
            Err(e) => return self.aside(service).ok_or(e),
        };
        let mut refused = None;
        if !held.moved.contains(service) {
            let mut entry = held.tokens.get(service).and_then(Value::as_object).cloned().unwrap_or_default();
            let aside = self.aside(service);
            let mut old = Vec::new();
            for kind in KINDS {
                match self.ring.get(service, kind) {
                    Ok(token) => old.push((kind, token)),
                    Err(SecretsError::Missing) => {}
                    Err(e) => refused = Some(e),
                }
            }
            for (kind, token) in &old {
                entry.entry(*kind).or_insert_with(|| token.as_str().into());
            }
            // Saved later than what the one item holds.
            entry.extend(aside.clone().unwrap_or_default());
            let saved = if aside.is_some() || !old.is_empty() {
                held.tokens.insert(service.to_string(), Value::Object(entry));
                self.save(&held).is_ok()
            } else {
                true
            };
            if saved {
                if aside.is_some() {
                    let _ = self.ring.delete(STORE_SERVICE, service);
                }
                for (kind, _) in &old {
                    let _ = self.ring.delete(service, kind);
                }
                if refused.is_none() {
                    held.moved.insert(service.to_string());
                }
            }
        }
        let found = held.tokens.get(service).and_then(Value::as_object).cloned().unwrap_or_default();
        self.keep(held);
        match refused {
            Some(e) if found.is_empty() => Err(e),
            _ => Ok(found),
        }
    }

    fn put(&mut self, service: &str, tokens: &[(&str, &str)]) -> Result<(), SecretsError> {
        let set = |entry: &mut Map<String, Value>| {
            for (kind, token) in tokens {
                entry.insert((*kind).to_string(), (*token).into());
            }
        };
        // What it has already goes in with them (a token not given now stays). A refusal is
        // asked about once.
        let opened = match self.take() {
            Ok(h) => {
                self.keep(h);
                true
            }
            Err(_) => false,
        };
        let mut entry = if opened { self.tokens(service).unwrap_or_default() } else { self.aside(service).unwrap_or_default() };
        set(&mut entry);
        if opened && let Ok(mut held) = self.take() {
            let before = held.tokens.insert(service.to_string(), Value::Object(entry.clone()));
            let saved = self.save(&held).is_ok();
            if saved {
                let _ = self.ring.delete(STORE_SERVICE, service);
                held.moved.insert(service.to_string());
            } else {
                match before {
                    Some(b) => held.tokens.insert(service.to_string(), b),
                    None => held.tokens.remove(service),
                };
                // Read again next time: what's saved aside below counts from then.
                held.moved.remove(service);
            }
            self.keep(held);
            if saved {
                return Ok(());
            }
        }
        // The one item doesn't open: beside it, never over it (it has other bots' tokens).
        let text = Value::Object(entry).to_string();
        self.ring.set(STORE_SERVICE, service, &text).or_else(|_| {
            // One of ours macOS won't let us change: it's being replaced whole.
            let _ = self.ring.delete(STORE_SERVICE, service);
            self.ring.set(STORE_SERVICE, service, &text)
        })
    }
}

static VAULT: std::sync::Mutex<Vault<Login>> = std::sync::Mutex::new(Vault::new(Login));

fn vault() -> std::sync::MutexGuard<'static, Vault<Login>> {
    VAULT.lock().unwrap_or_else(|e| e.into_inner())
}

fn pick(tokens: &Map<String, Value>, kind: &str) -> Option<Secret> {
    tokens.get(kind).and_then(Value::as_str).filter(|s| !s.is_empty()).map(Secret::new)
}

/// A token (`service` a bot's or the configuration token's, `account` its kind); `None`: there
/// isn't one. Can wait on a macOS prompt: never on the main thread.
pub fn stored(service: &str, account: &str) -> Result<Option<Secret>, SecretsError> {
    Ok(pick(&vault().tokens(service)?, account))
}

/// Keeps tokens with the rest. Can wait on a macOS prompt.
pub fn store(service: &str, tokens: &[(&str, &str)]) -> Result<(), SecretsError> {
    vault().put(service, tokens)
}

/// The Keychain read again next time (Try Again): an item deleted, put back or changed since
/// counts. Can wait for a read that's at a macOS prompt.
pub fn reread() {
    vault().held = None;
}

/// A bot's tokens; `Missing` without the two it can't connect without.
pub fn from_keychain(service: &str) -> Result<SlackTokens, SecretsError> {
    let t = vault().tokens(service)?;
    complete(SlackTokens { app: pick(&t, "app"), bot: pick(&t, "bot"), user: pick(&t, "user") })
}

fn complete(tokens: SlackTokens) -> Result<SlackTokens, SecretsError> {
    if tokens.app.is_some() && tokens.bot.is_some() { Ok(tokens) } else { Err(SecretsError::Missing) }
}

/// `scripts/bots/slack_dev.py`'s file: `{"bots": {"<key>": {"app_token", "bot_token", "user_token"}}}`.
/// `YH_BOT_SECRETS_FAIL=denied|locked|damaged` answers as a Keychain that won't open (test runs).
pub fn from_file(path: &str, key: &str) -> Result<SlackTokens, SecretsError> {
    match std::env::var("YH_BOT_SECRETS_FAIL").as_deref() {
        Ok("denied") => return Err(SecretsError::Denied),
        Ok("locked") => return Err(SecretsError::Locked),
        Ok("damaged") => return Err(SecretsError::Damaged),
        _ => {}
    }
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(SecretsError::Missing),
        Err(e) => return Err(SecretsError::Other(format!("can't read the secrets file: {e}"))),
    };
    let v: Value = serde_json::from_str(&text).map_err(|_| SecretsError::Damaged)?;
    let b = v.pointer(&format!("/bots/{key}")).ok_or(SecretsError::Missing)?;
    let get = |k: &str| b.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(Secret::new);
    complete(SlackTokens { app: get("app_token"), bot: get("bot_token"), user: get("user_token") })
}

/// Edits the development secrets file in place (kept 0600), other entries untouched.
fn edit_file(path: &str, change: impl FnOnce(&mut Value)) -> Result<(), String> {
    let mut v: Value = std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_else(|| json!({}));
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
            v["bots"] = json!({});
        }
        v["bots"][key] = json!({ "app_token": app.expose(), "bot_token": bot.expose(), "user_token": user.map(|u| u.expose()) });
    })
}

/// The development file's configuration refresh token (`config.refresh`).
pub fn config_refresh_from_file(path: &str) -> Option<Secret> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    v.pointer("/config/refresh").and_then(|r| r.as_str()).map(Secret::new)
}

/// A rotated configuration token back into the development file, so its script keeps working.
pub fn config_to_file(path: &str, access: &Secret, refresh: &Secret, exp: f64) -> Result<(), String> {
    edit_file(path, |v| {
        if !v.get("config").is_some_and(|c| c.is_object()) {
            v["config"] = json!({});
        }
        v["config"]["access"] = access.expose().into();
        v["config"]["refresh"] = refresh.expose().into();
        v["config"]["exp"] = exp.into();
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    const BOT: &str = "YourHarness bot scout-1";
    const OTHER: &str = "YourHarness bot pip-2";

    /// A keychain in memory; items by (service, account), and those it refuses to open.
    #[derive(Default)]
    struct Ring {
        items: RefCell<HashMap<(String, String), String>>,
        refuse: RefCell<HashMap<(String, String), SecretsError>>,
    }

    fn at(s: &str, a: &str) -> (String, String) {
        (s.into(), a.into())
    }

    impl Ring {
        fn check(&self, s: &str, a: &str) -> Result<(), SecretsError> {
            self.refuse.borrow().get(&at(s, a)).cloned().map_or(Ok(()), Err)
        }
    }

    impl Keyring for Ring {
        fn get(&self, s: &str, a: &str) -> Result<String, SecretsError> {
            self.check(s, a)?;
            self.items.borrow().get(&at(s, a)).cloned().ok_or(SecretsError::Missing)
        }
        fn set(&self, s: &str, a: &str, v: &str) -> Result<(), SecretsError> {
            self.check(s, a)?;
            self.items.borrow_mut().insert(at(s, a), v.into());
            Ok(())
        }
        fn delete(&self, s: &str, a: &str) -> Result<(), SecretsError> {
            self.items.borrow_mut().remove(&at(s, a)).map(|_| ()).ok_or(SecretsError::Missing)
        }
    }

    fn vault() -> Vault<Ring> {
        let mut v = Vault::new(Ring::default());
        v.put(BOT, &[("app", "a1"), ("bot", "b1"), ("user", "u1")]).unwrap();
        v.put(OTHER, &[("app", "a2"), ("bot", "b2")]).unwrap();
        v.held = None;
        v
    }

    fn token(v: &mut Vault<Ring>, service: &str, kind: &str) -> Option<String> {
        v.tokens(service).unwrap().get(kind).and_then(Value::as_str).map(str::to_string)
    }

    #[test]
    fn a_deleted_item_is_none_kept_and_one_put_back_counts_without_a_restart() {
        let mut v = vault();
        let item = v.ring.items.borrow_mut().remove(&at(STORE_SERVICE, STORE_ACCOUNT)).unwrap();
        assert!(v.tokens(BOT).unwrap().is_empty());
        v.ring.items.borrow_mut().insert(at(STORE_SERVICE, STORE_ACCOUNT), item);
        assert_eq!(token(&mut v, BOT, "bot").as_deref(), Some("b1"));
    }

    #[test]
    fn restoring_after_a_deletion_makes_the_item_again() {
        let mut v = vault();
        v.ring.items.borrow_mut().clear();
        v.put(BOT, &[("app", "a9"), ("bot", "b9")]).unwrap();
        v.held = None;
        assert_eq!(token(&mut v, BOT, "app").as_deref(), Some("a9"));
        assert_eq!(v.ring.items.borrow().len(), 1);
    }

    #[test]
    fn refused_and_damaged_are_told_apart_from_missing() {
        for e in [SecretsError::Denied, SecretsError::Locked] {
            let mut v = vault();
            v.ring.refuse.borrow_mut().insert(at(STORE_SERVICE, STORE_ACCOUNT), e.clone());
            assert_eq!(v.tokens(BOT), Err(e));
        }
        let mut v = vault();
        v.ring.items.borrow_mut().insert(at(STORE_SERVICE, STORE_ACCOUNT), "not json".into());
        assert_eq!(v.tokens(BOT), Err(SecretsError::Damaged));
        assert_eq!(from_status(-25293, String::new()), SecretsError::Denied);
        assert_eq!(from_status(-25300, String::new()), SecretsError::Missing);
    }

    #[test]
    fn restoring_while_refused_goes_beside_the_item_then_into_it() {
        let mut v = vault();
        let before = v.ring.items.borrow()[&at(STORE_SERVICE, STORE_ACCOUNT)].clone();
        v.ring.refuse.borrow_mut().insert(at(STORE_SERVICE, STORE_ACCOUNT), SecretsError::Denied);
        v.put(BOT, &[("app", "a9"), ("bot", "b9")]).unwrap();
        assert_eq!(v.ring.items.borrow()[&at(STORE_SERVICE, STORE_ACCOUNT)], before, "the item that didn't open is untouched");
        assert_eq!(token(&mut v, BOT, "bot").as_deref(), Some("b9"));
        assert_eq!(v.tokens(OTHER), Err(SecretsError::Denied));
        // It opens again: the newer tokens win, the rest is as it was.
        v.ring.refuse.borrow_mut().clear();
        assert_eq!(token(&mut v, BOT, "bot").as_deref(), Some("b9"));
        assert_eq!(token(&mut v, BOT, "user").as_deref(), Some("u1"));
        assert_eq!(token(&mut v, OTHER, "bot").as_deref(), Some("b2"));
        assert_eq!(v.ring.items.borrow().len(), 1, "moved into the one item");
    }

    #[test]
    fn a_token_not_given_again_stays() {
        let mut v = vault();
        v.put(BOT, &[("app", "a9"), ("bot", "b9")]).unwrap();
        assert_eq!(token(&mut v, BOT, "user").as_deref(), Some("u1"));
    }

    #[test]
    fn items_of_the_early_versions_move_in() {
        let mut v = Vault::new(Ring::default());
        v.ring.set(BOT, "app", "a0").unwrap();
        v.ring.set(BOT, "bot", "b0").unwrap();
        assert_eq!(token(&mut v, BOT, "app").as_deref(), Some("a0"));
        assert_eq!(v.ring.items.borrow().keys().cloned().collect::<Vec<_>>(), [at(STORE_SERVICE, STORE_ACCOUNT)]);
        // One macOS refuses isn't taken for a missing one.
        let mut v = Vault::new(Ring::default());
        v.ring.refuse.borrow_mut().insert(at(BOT, "bot"), SecretsError::Denied);
        assert_eq!(v.tokens(BOT), Err(SecretsError::Denied));
    }
}
