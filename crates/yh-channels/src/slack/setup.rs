//! Making a bot's Slack app from the app, nearly one click (docs/bots/README.md, "Identity").
//!
//! Once per Slack workspace you paste an app configuration token's refresh token (Slack makes
//! them at api.slack.com/apps); it's kept in the Keychain and rotated as it's used. Then each
//! new bot is:
//! 1. `create_app`: the bot's own Slack app from a manifest (`manifest`), its Socket Mode
//!    token made with it;
//! 2. its install page opened in your browser (`authorize_url`), where you're signed in;
//! 3. `catch_redirect`: the page sends you back to `127.0.0.1`, where the app waits for the code;
//! 4. `exchange`: the code becomes the bot's token, and yours for posting in your name.
//!
//! Every token goes to the Keychain (`store`); nothing here prints one.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::web::{Args, DEFAULT_BASE_URL, WebClient};
use crate::redact::Secret;

/// Where the install page sends you back to.
pub const REDIRECT_PORT: u16 = 53682;
pub const REDIRECT_PATH: &str = "/yourharness/slack/oauth";

pub fn redirect_uri() -> String {
    format!("http://127.0.0.1:{REDIRECT_PORT}{REDIRECT_PATH}")
}

/// The Keychain service for a Slack workspace's configuration token.
pub const CONFIG_SERVICE: &str = "YourHarness Slack configuration";

pub const BOT_SCOPES: &[&str] = &[
    "app_mentions:read",
    "chat:write",
    "chat:write.customize",
    "im:history",
    "im:read",
    "im:write",
    "channels:history",
    "channels:read",
    "channels:join",
    "groups:history",
    "groups:read",
    "mpim:history",
    "mpim:read",
    "reactions:read",
    "reactions:write",
    "users:read",
    "files:read",
    "assistant:write",
];
/// Yours: posting as you, and hearing what reaches you (your DMs, your channels' messages:
/// mentions of you, threads you're in), for the subscriptions about you.
pub const USER_SCOPES: &[&str] = &["chat:write", "reactions:write", "im:history", "mpim:history", "channels:history", "groups:history", "channels:read", "groups:read"];

/// What reaches you, heard through your sign-in (Slack's events on behalf of users).
pub const USER_EVENTS: &[&str] = &["message.im", "message.mpim", "message.channels", "message.groups"];

/// A bot's Slack app: its name, Socket Mode, the messages tab, the events it hears.
pub fn manifest(name: &str, description: &str) -> Value {
    json!({
        "display_information": { "name": name, "description": description, "background_color": "#2f3542" },
        "features": {
            "app_home": { "home_tab_enabled": false, "messages_tab_enabled": true, "messages_tab_read_only_enabled": false },
            "bot_user": { "display_name": name, "always_online": true },
            "assistant_view": { "assistant_description": description }
        },
        "oauth_config": {
            "redirect_urls": [redirect_uri()],
            "scopes": { "bot": BOT_SCOPES, "user": USER_SCOPES }
        },
        "settings": {
            "event_subscriptions": { "bot_events": ["app_mention", "message.im", "message.channels", "message.groups", "message.mpim", "reaction_added", "assistant_thread_started"], "user_events": USER_EVENTS },
            "interactivity": { "is_enabled": true },
            "org_deploy_enabled": false,
            "socket_mode_enabled": true,
            "token_rotation_enabled": false
        }
    })
}

/// A fresh configuration token from the refresh token; Slack gives a new refresh token each time,
/// which replaces the old one.
pub struct ConfigToken {
    pub access: Secret,
    pub refresh: Secret,
    pub team_id: Option<String>,
    pub expires_at: f64,
}

pub fn rotate(refresh: &Secret, base: Option<&str>) -> Result<ConfigToken, String> {
    let web = WebClient::with_base_url("", base.unwrap_or(DEFAULT_BASE_URL));
    let v = web.call("tooling.tokens.rotate", Args::Form(&[("refresh_token", refresh.expose())])).map_err(|e| crate::redact(&e.to_string()).into_owned())?;
    let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    let (Some(access), Some(refresh)) = (s("token"), s("refresh_token")) else { return Err("Slack didn't return a configuration token.".into()) };
    Ok(ConfigToken { access: Secret::new(access), refresh: Secret::new(refresh), team_id: s("team_id"), expires_at: v.get("exp").and_then(Value::as_f64).unwrap_or(0.) })
}

/// The configuration token kept in the Keychain, rotated (and the new refresh token kept).
/// `dev_file`: the development secrets file instead (test runs never touch the Keychain).
pub fn config_token(base: Option<&str>, dev_file: Option<&str>) -> Result<ConfigToken, String> {
    if let Some(path) = dev_file {
        let refresh = crate::secrets::config_refresh_from_file(path).ok_or("No configuration token in the secrets file.")?;
        let token = rotate(&refresh, base)?;
        crate::secrets::config_to_file(path, &token.access, &token.refresh, token.expires_at)?;
        return Ok(token);
    }
    let refresh = crate::secrets::keychain_get(CONFIG_SERVICE, "refresh").ok_or("Connect a Slack workspace first: paste a configuration token.")?;
    let token = rotate(&refresh, base)?;
    crate::secrets::keychain_set(CONFIG_SERVICE, "refresh", token.refresh.expose())?;
    Ok(token)
}

/// Keeps a pasted refresh token, after checking it works.
pub fn save_refresh_token(refresh: &str, base: Option<&str>) -> Result<ConfigToken, String> {
    let token = rotate(&Secret::new(refresh.trim()), base)?;
    crate::secrets::keychain_set(CONFIG_SERVICE, "refresh", token.refresh.expose())?;
    Ok(token)
}

pub fn has_config_token() -> bool {
    crate::secrets::keychain_get(CONFIG_SERVICE, "refresh").is_some()
}

/// What making the app gave.
pub struct Created {
    pub app_id: String,
    pub client_id: String,
    pub client_secret: Secret,
    pub app_token: Secret,
}

pub fn create_app(config: &Secret, manifest: &Value, base: Option<&str>) -> Result<Created, String> {
    let web = WebClient::with_base_url(config.expose(), base.unwrap_or(DEFAULT_BASE_URL));
    let text = manifest.to_string();
    let v = web.call("apps.manifest.create", Args::Form(&[("manifest", &text), ("generate_app_token", "true")])).map_err(|e| describe(&e.to_string()))?;
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    let creds = v.get("credentials").cloned().unwrap_or_default();
    match (s(&v, "app_id"), s(&creds, "client_id"), s(&creds, "client_secret"), s(&v, "app_token")) {
        (Some(app_id), Some(client_id), Some(secret), Some(app_token)) => Ok(Created { app_id, client_id, client_secret: Secret::new(secret), app_token: Secret::new(app_token) }),
        _ => Err("Slack made the app but didn't return all its credentials.".into()),
    }
}

/// Brings an app made before up to date: its manifest as Slack has it, with the scopes and
/// events this version needs added (nothing else changed). Whether anything was added: then
/// it must be installed again (`install_page`) for the new access to take.
pub fn update_app(config: &Secret, app_id: &str, base: Option<&str>) -> Result<bool, String> {
    let web = WebClient::with_base_url(config.expose(), base.unwrap_or(DEFAULT_BASE_URL));
    let v = web.call("apps.manifest.export", Args::Form(&[("app_id", app_id)])).map_err(|e| describe(&e.to_string()))?;
    let mut m = v.get("manifest").cloned().ok_or("Slack didn't return the app's manifest.")?;
    let mut added = false;
    let mut add = |path: &[&str], want: &[&str]| {
        let mut at = &mut m;
        for k in path {
            if !at.get(*k).is_some_and(|x| x.is_object() || x.is_array()) {
                at[*k] = if *k == path[path.len() - 1] { json!([]) } else { json!({}) };
            }
            at = at.get_mut(*k).unwrap();
        }
        let list = at.as_array_mut().unwrap();
        for w in want {
            if !list.iter().any(|x| x.as_str() == Some(w)) {
                list.push(json!(w));
                added = true;
            }
        }
    };
    add(&["oauth_config", "scopes", "user"], USER_SCOPES);
    add(&["oauth_config", "scopes", "bot"], BOT_SCOPES);
    add(&["settings", "event_subscriptions", "user_events"], USER_EVENTS);
    if added {
        web.call("apps.manifest.update", Args::Form(&[("app_id", app_id), ("manifest", &m.to_string())])).map_err(|e| describe(&e.to_string()))?;
    }
    Ok(added)
}

/// The app's install page on Slack, where you install it again after its access changed: the
/// tokens stay the same and gain the new scopes.
pub fn install_page(app_id: &str) -> String {
    format!("https://api.slack.com/apps/{app_id}/install-on-team")
}

/// Removes an app made here (a setup given up halfway).
pub fn delete_app(config: &Secret, app_id: &str, base: Option<&str>) -> Result<(), String> {
    let web = WebClient::with_base_url(config.expose(), base.unwrap_or(DEFAULT_BASE_URL));
    web.call("apps.manifest.delete", Args::Form(&[("app_id", app_id)])).map(|_| ()).map_err(|e| describe(&e.to_string()))
}

/// The install page: the bot's scopes and yours, back to `redirect_uri` with `state`.
pub fn authorize_url(client_id: &str, state: &str, team: Option<&str>) -> String {
    let enc = |s: &str| s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect::<String>();
    let mut url = format!(
        "https://slack.com/oauth/v2/authorize?client_id={}&scope={}&user_scope={}&redirect_uri={}&state={}",
        enc(client_id),
        enc(&BOT_SCOPES.join(",")),
        enc(&USER_SCOPES.join(",")),
        enc(&redirect_uri()),
        enc(state)
    );
    if let Some(t) = team {
        url += &format!("&team={}", enc(t));
    }
    url
}

/// Waits on `127.0.0.1` for the install page to send you back; the code it carries, once
/// `state` matches. Answers the browser with a page saying it can be closed.
pub fn catch_redirect(state: &str, timeout: Duration, cancel: &std::sync::atomic::AtomicBool) -> Result<String, String> {
    let listener = TcpListener::bind(("127.0.0.1", REDIRECT_PORT)).map_err(|e| format!("Couldn't listen for Slack's answer on port {REDIRECT_PORT}: {e}"))?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let started = Instant::now();
    loop {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("Cancelled.".into());
        }
        if started.elapsed() > timeout {
            return Err("Slack's install page didn't answer in time.".into());
        }
        let (mut stream, _) = match listener.accept() {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(150));
                continue;
            }
            Err(e) => return Err(e.to_string()),
        };
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let mut line = String::new();
        let _ = BufReader::new(&stream).read_line(&mut line);
        let target = line.split_whitespace().nth(1).unwrap_or("");
        let Some(query) = target.strip_prefix(REDIRECT_PATH).and_then(|r| r.strip_prefix('?')) else {
            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            continue;
        };
        let param = |k: &str| query.split('&').find_map(|p| p.strip_prefix(&format!("{k}="))).map(decode);
        let (page, result) = match (param("code"), param("state"), param("error")) {
            (_, _, Some(e)) => ("Slack said no. You can close this tab.", Err(format!("Slack: {e}"))),
            (Some(code), Some(s), _) if s == state => ("Connected. You can close this tab and go back to YourHarness.", Ok(code)),
            _ => ("That wasn't the answer this setup waits for. You can close this tab.", Err(String::new())),
        };
        let body = format!("<!doctype html><meta charset=utf-8><title>YourHarness</title><body style=\"font:15px -apple-system;padding:48px;color:#333\"><p>{page}</p>");
        let _ = stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes());
        match result {
            Err(e) if e.is_empty() => continue,
            other => return other,
        }
    }
}

fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                out.push(u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("3F"), 16).unwrap_or(b'?'));
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// What installing gave: the bot's token, yours, who and where.
pub struct Installed {
    pub bot_token: Secret,
    pub user_token: Option<Secret>,
    pub team_id: String,
    pub team_name: String,
    pub bot_user_id: String,
    pub owner_user_id: String,
}

pub fn exchange(client_id: &str, client_secret: &Secret, code: &str, base: Option<&str>) -> Result<Installed, String> {
    let web = WebClient::with_base_url("", base.unwrap_or(DEFAULT_BASE_URL));
    let redirect = redirect_uri();
    let v = web
        .call("oauth.v2.access", Args::Form(&[("client_id", client_id), ("client_secret", client_secret.expose()), ("code", code), ("redirect_uri", &redirect)]))
        .map_err(|e| describe(&e.to_string()))?;
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    let team = v.get("team").cloned().unwrap_or_default();
    let user = v.get("authed_user").cloned().unwrap_or_default();
    Ok(Installed {
        bot_token: Secret::new(s(&v, "access_token").ok_or("Slack didn't return the bot's token.")?),
        user_token: s(&user, "access_token").map(Secret::new),
        team_id: s(&team, "id").unwrap_or_default(),
        team_name: s(&team, "name").unwrap_or_default(),
        bot_user_id: s(&v, "bot_user_id").unwrap_or_default(),
        owner_user_id: s(&user, "id").unwrap_or_default(),
    })
}

/// The Keychain service a bot's tokens live under.
pub fn bot_service(bot_id: &str) -> String {
    format!("YourHarness bot {bot_id}")
}

/// Keeps a bot's tokens in the Keychain (`app`, `bot`, `user`).
pub fn store(bot_id: &str, app_token: &Secret, installed: &Installed) -> Result<String, String> {
    let service = bot_service(bot_id);
    crate::secrets::keychain_set(&service, "app", app_token.expose())?;
    crate::secrets::keychain_set(&service, "bot", installed.bot_token.expose())?;
    if let Some(u) = &installed.user_token {
        crate::secrets::keychain_set(&service, "user", u.expose())?;
    }
    Ok(service)
}

/// An error worth showing: Slack's code in words where it's a common one.
fn describe(raw: &str) -> String {
    let raw = crate::redact(raw).into_owned();
    if raw.contains("token_expired") || raw.contains("invalid_auth") {
        "The Slack configuration token no longer works: paste a new one.".into()
    } else if raw.contains("invalid_code") || raw.contains("code_already_used") {
        "That install code was already used or expired: try again.".into()
    } else {
        raw
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_install_page_asks_for_both_sets_of_scopes_and_comes_back_here() {
        let url = authorize_url("123.456", "s t", Some("T1"));
        assert!(url.starts_with("https://slack.com/oauth/v2/authorize?client_id=123.456&scope=app_mentions%3Aread%2Cchat%3Awrite"));
        assert!(url.contains("&user_scope=chat%3Awrite%2Creactions%3Awrite"));
        assert!(url.contains("&redirect_uri=http%3A%2F%2F127.0.0.1%3A53682%2Fyourharness%2Fslack%2Foauth"));
        assert!(url.contains("&state=s%20t&team=T1"));
    }

    #[test]
    fn the_manifest_is_a_socket_mode_bot_that_hears_dms_and_mentions() {
        let m = manifest("Scout", "A teammate");
        assert_eq!(m["settings"]["socket_mode_enabled"], true);
        assert_eq!(m["features"]["bot_user"]["display_name"], "Scout");
        assert!(m["settings"]["event_subscriptions"]["bot_events"].as_array().unwrap().iter().any(|e| e == "message.im"));
        assert_eq!(m["oauth_config"]["redirect_urls"][0], redirect_uri());
    }

    #[test]
    fn the_redirect_is_caught_only_with_its_state() {
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let waiter = std::thread::spawn(move || catch_redirect("abc", Duration::from_secs(10), &cancel));
        std::thread::sleep(Duration::from_millis(300));
        let get = |path: &str| {
            let mut s = std::net::TcpStream::connect(("127.0.0.1", REDIRECT_PORT)).unwrap();
            s.write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes()).unwrap();
            let mut out = String::new();
            let _ = std::io::Read::read_to_string(&mut s, &mut out);
            out
        };
        assert!(get("/favicon.ico").starts_with("HTTP/1.1 404"));
        assert!(get(&format!("{REDIRECT_PATH}?code=nope&state=other")).contains("wasn't the answer"));
        assert!(get(&format!("{REDIRECT_PATH}?code=12%2E34&state=abc")).contains("Connected"));
        assert_eq!(waiter.join().unwrap().unwrap(), "12.34");
    }
}
