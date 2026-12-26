//! Keeping the app current from GitHub Releases: the latest release's
//! disk image downloaded when you ask, its checksum and signature checked, the new app put
//! next to this one, and swapped in on Restart. Blocking steps for a background thread;
//! `/usr/bin/curl`, `hdiutil`, `ditto` and `codesign` do the work.
//!
//! `YH_UPDATE_FEED=<release.json>` reads the release from a file (or a list, for several
//! releases' notes) shaped like GitHub's `releases/latest`; its disk image may be `file://`.

use serde_json::Value;
use std::cmp::Ordering;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const GITHUB_LATEST: &str = "https://api.github.com/repos/mdovhopo/yourharness/releases/latest";
pub const GITHUB_RELEASES: &str = "https://api.github.com/repos/mdovhopo/yourharness/releases?per_page=50";
/// Every release, for "All Releases on GitHub".
pub const RELEASES_PAGE: &str = "https://github.com/mdovhopo/yourharness/releases";

/// One release's notes, as GitHub has them.
#[derive(Clone, Debug, PartialEq)]
pub struct Notes {
    pub version: Version,
    pub text: String,
    pub page: Option<String>,
    /// When it was published (seconds since 1970).
    pub published_at: Option<f64>,
}

/// Every release's notes, newest first: from `feed` (a file or URL, one release or a list), or
/// GitHub's list. Drafts and pre-releases are left out, as the updater never offers them.
pub fn fetch_notes(feed: Option<&str>, current: &str) -> Result<Vec<Notes>, String> {
    let data = match feed {
        Some(f) if !f.contains("://") => std::fs::read(f).map_err(|e| e.to_string())?,
        Some(url) => curl(&[url])?,
        None => curl(&["-H", "Accept: application/vnd.github+json", "-A", &format!("YourHarness/{current}"), GITHUB_RELEASES])?,
    };
    let v: Value = serde_json::from_slice(&data).map_err(|_| "GitHub's answer couldn't be read.".to_string())?;
    let list = match v {
        Value::Array(list) => list,
        other => vec![other],
    };
    let mut notes: Vec<Notes> = list.iter().filter_map(notes_of).collect();
    notes.sort_by(|a, b| b.version.cmp(&a.version));
    Ok(notes)
}

fn notes_of(v: &Value) -> Option<Notes> {
    if v["draft"].as_bool() == Some(true) || v["prerelease"].as_bool() == Some(true) {
        return None;
    }
    Some(Notes {
        version: Version::parse(v["tag_name"].as_str()?)?,
        text: whats_new(v["body"].as_str().unwrap_or("")),
        page: v["html_url"].as_str().map(str::to_string),
        published_at: v["published_at"].as_str().and_then(crate::library::parse_iso),
    })
}

/// The notes of the releases after `after` up to and including `through`, newest first;
/// without `after`, just `through`'s.
pub fn notes_between(all: &[Notes], after: Option<&Version>, through: &Version) -> Vec<Notes> {
    all.iter().filter(|n| n.version <= *through && after.map_or(n.version == *through, |a| n.version > *a)).cloned().collect()
}

#[derive(Clone, Debug)]
pub struct Version {
    pub numbers: Vec<u64>,
    pub prerelease: Option<String>,
}

impl Version {
    pub fn parse(text: &str) -> Option<Version> {
        let text = text.trim().trim_start_matches(['v', 'V']);
        let (core, pre) = match text.split_once('-') {
            Some((c, p)) => (c, Some(p.to_string())),
            None => (text, None),
        };
        let numbers: Option<Vec<u64>> = core.split('.').map(|n| n.parse().ok()).collect();
        let numbers = numbers.filter(|n| !n.is_empty())?;
        Some(Version { numbers, prerelease: pre })
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.numbers.iter().map(u64::to_string).collect::<Vec<_>>().join("."))?;
        if let Some(p) = &self.prerelease {
            write!(f, "-{p}")?;
        }
        Ok(())
    }
}

/// 1.0 is 1.0.0.
impl PartialEq for Version {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Version {}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, b: &Self) -> Ordering {
        for i in 0..self.numbers.len().max(b.numbers.len()) {
            let (x, y) = (self.numbers.get(i).copied().unwrap_or(0), b.numbers.get(i).copied().unwrap_or(0));
            if x != y {
                return x.cmp(&y);
            }
        }
        // A pre-release comes before its release.
        match (&self.prerelease, &b.prerelease) {
            (Some(x), Some(y)) => x.cmp(y),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: Version,
    pub title: String,
    pub notes: String,
    pub page: Option<String>,
    pub disk_image: String,
    pub disk_image_size: Option<u64>,
    pub checksum: Option<String>,
}

/// GitHub's `releases/latest`; pre-releases and drafts aren't offered.
pub fn parse_release(v: &Value) -> Result<Release, String> {
    let tag = v["tag_name"].as_str().ok_or("The release feed didn't describe a release.")?;
    if v["draft"].as_bool() == Some(true) || v["prerelease"].as_bool() == Some(true) {
        return Err("The release feed didn't describe a release.".into());
    }
    let version = Version::parse(tag).ok_or_else(|| format!("The latest release, {tag}, doesn't have a version number."))?;
    let assets = v["assets"].as_array().cloned().unwrap_or_default();
    let image = assets
        .iter()
        .find(|a| a["name"].as_str().is_some_and(|n| n.to_lowercase().ends_with(".dmg")))
        .ok_or_else(|| format!("The latest release, {tag}, has no disk image to download."))?;
    let image_name = image["name"].as_str().unwrap_or("");
    let checksum = assets.iter().find(|a| a["name"].as_str() == Some(&format!("{image_name}.sha256"))).and_then(|a| a["browser_download_url"].as_str().map(str::to_string));
    Ok(Release {
        title: v["name"].as_str().filter(|n| !n.is_empty()).map(str::to_string).unwrap_or_else(|| format!("YourHarness {version}")),
        version,
        notes: v["body"].as_str().unwrap_or("").to_string(),
        page: v["html_url"].as_str().map(str::to_string),
        disk_image: image["browser_download_url"].as_str().unwrap_or("").to_string(),
        disk_image_size: image["size"].as_u64(),
        checksum,
    })
}

/// The release notes without the install instructions the release page adds below them.
pub fn whats_new(notes: &str) -> String {
    let lower = notes.to_lowercase();
    let cut = ["\n## install", "\n### install"].iter().filter_map(|m| lower.find(m)).min().or_else(|| (lower.starts_with("## install") || lower.starts_with("### install")).then_some(0));
    notes[..cut.unwrap_or(notes.len())].trim().to_string()
}

fn curl(args: &[&str]) -> Result<Vec<u8>, String> {
    let out = Command::new("/usr/bin/curl").args(["-fsSL", "--max-time", "600"]).args(args).stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        let e = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if e.contains("403") || e.contains("429") { "GitHub is limiting requests right now. Try again in a while.".into() } else if e.contains("resolve host") { "You're offline.".into() } else { e })
    }
}

/// The newest release offered: from `feed` (a file or URL; a list offers its newest), or GitHub.
pub fn fetch_latest(feed: Option<&str>, current: &str) -> Result<Release, String> {
    let data = match feed {
        Some(f) if !f.contains("://") => std::fs::read(f).map_err(|e| e.to_string())?,
        Some(url) => curl(&[url])?,
        None => curl(&["-H", "Accept: application/vnd.github+json", "-A", &format!("YourHarness/{current}"), GITHUB_LATEST])?,
    };
    let v: Value = serde_json::from_slice(&data).map_err(|_| "The release feed didn't describe a release.".to_string())?;
    match v.as_array() {
        Some(list) => list.iter().filter_map(|r| parse_release(r).ok()).max_by(|a, b| a.version.cmp(&b.version)).ok_or_else(|| "The release feed didn't describe a release.".into()),
        None => parse_release(&v),
    }
}

/// Downloads to `to` (curl writes as it goes, so its size is the progress).
pub fn download(url: &str, to: &Path) -> Result<(), String> {
    curl(&["-o", &to.to_string_lossy(), url]).map(|_| ())
}

/// As `download`, stopped (curl killed) once `cancel` is set: Err("Cancelled").
pub fn download_cancellable(url: &str, to: &Path, cancel: &std::sync::atomic::AtomicBool) -> Result<(), String> {
    let mut child = Command::new("/usr/bin/curl")
        .args(["-fsSL", "--max-time", "600", "-o"])
        .arg(to)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    loop {
        if cancel.load(std::sync::atomic::Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Cancelled".into());
        }
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) if status.success() => return Ok(()),
            Some(_) => {
                let mut e = String::new();
                if let Some(mut err) = child.stderr.take() {
                    let _ = std::io::Read::read_to_string(&mut err, &mut e);
                }
                let e = e.trim().to_string();
                return Err(if e.contains("resolve host") { "You're offline.".into() } else if e.is_empty() { "The download failed.".into() } else { e });
            }
            None => std::thread::sleep(std::time::Duration::from_millis(100)),
        }
    }
}

/// The hex digest from a `shasum` line (`<digest>  <file name>`).
pub fn digest_in(text: &str) -> Option<String> {
    let word = text.split_whitespace().next()?.to_lowercase();
    (word.len() == 64 && word.chars().all(|c| c.is_ascii_hexdigit())).then_some(word)
}

pub fn verify_checksum(image: &Path, checksum_url: &str) -> Result<(), String> {
    let expected = digest_in(&String::from_utf8_lossy(&curl(&[checksum_url])?)).ok_or("The release's checksum file couldn't be read.")?;
    let out = Command::new("/usr/bin/shasum").args(["-a", "256"]).arg(image).output().map_err(|e| e.to_string())?;
    if digest_in(&String::from_utf8_lossy(&out.stdout)).as_deref() == Some(expected.as_str()) {
        Ok(())
    } else {
        Err("The download doesn't match the release's checksum, so it wasn't installed.".into())
    }
}

/// Text values of an app bundle's Info.plist. Read here: it was `plutil`, a process for each, five
/// of them one after another while the app launched.
pub fn bundle_values(app: &Path) -> std::collections::BTreeMap<String, String> {
    let plist = plist::Value::from_file(app.join("Contents/Info.plist")).ok().and_then(plist::Value::into_dictionary).unwrap_or_default();
    plist.into_iter().filter_map(|(k, v)| Some((k, v.into_string()?.trim().to_string()))).filter(|(_, v)| !v.is_empty()).collect()
}

/// An app bundle's ID and version, from its Info.plist.
pub fn bundle_info(app: &Path) -> Option<(String, Version)> {
    let values = bundle_values(app);
    Some((values.get("CFBundleIdentifier")?.clone(), Version::parse(values.get("CFBundleShortVersionString")?)?))
}

fn run(program: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(program).args(args).stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    if out.status.success() {
        Ok(text)
    } else {
        Err(text.trim().to_string())
    }
}

/// What a build signed with an identity requires of itself; None when signed ad hoc.
/// The Apple team whose Developer ID signs YourHarness from the move on.
pub const DEVELOPER_ID_TEAM: &str = include_str!("../../../scripts/developer-id-team.txt");

/// What a Developer ID build of this app satisfies: Apple's chain, a Developer ID Application
/// certificate, our team.
pub fn developer_id_requirement(bundle_id: &str) -> String {
    format!(
        "identifier \"{bundle_id}\" and anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = \"{}\"",
        DEVELOPER_ID_TEAM.trim()
    )
}

fn designated_requirement(app: &Path) -> Option<String> {
    let text = run("/usr/bin/codesign", &["-d", "-r-", "--verbose=2", &app.to_string_lossy()]).ok()?;
    if text.contains("Signature=adhoc") {
        return None;
    }
    text.lines().find_map(|l| l.strip_prefix("designated => ").map(str::to_string))
}

/// Whether the copy waiting is whole, and signed as an update of `current_app` has to be. Asked
/// again when a launch finds one waiting: the Mac may have gone off while it was being copied.
pub fn check_staged(staged: &Path, bundle_id: &str, current_app: &Path) -> Result<(), String> {
    let staged = staged.to_string_lossy();
    run("/usr/bin/codesign", &["--verify", "--deep", "--strict", &staged]).map_err(|_| "The new version's signature doesn't check out, so it wasn't installed.".to_string())?;
    // Signed with an identity (not ad hoc): only an update signed the same way, or with our
    // team's Developer ID (the move off the self-signed certificate; docs/signing.md).
    if let Some(requirement) = designated_requirement(current_app) {
        let check = |req: &str| run("/usr/bin/codesign", &["--verify", "--deep", "--strict", "-R", &format!("={req}"), &staged]).is_ok();
        if !check(&requirement) && !check(&developer_id_requirement(bundle_id)) {
            return Err("The new version isn't signed the way this one is, so it wasn't installed.".to_string());
        }
    }
    Ok(())
}

/// Opens the disk image, checks the app in it is `version` of this app (same bundle ID,
/// signed the way this one is), and copies it to `staged`, next to this one.
pub fn stage(image: &Path, version: &Version, bundle_id: &str, current_app: &Path, staged: &Path, scratch: &Path) -> Result<(), String> {
    let mount = scratch.join("mount");
    std::fs::create_dir_all(&mount).map_err(|e| e.to_string())?;
    run("/usr/bin/hdiutil", &["attach", "-nobrowse", "-readonly", "-noautoopen", "-noverify", "-mountpoint", &mount.to_string_lossy(), &image.to_string_lossy()])
        .map_err(|e| format!("The disk image wouldn't open: {e}"))?;
    let result = (|| {
        let app = std::fs::read_dir(&mount)
            .map_err(|e| e.to_string())?
            .flatten()
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|x| x == "app") && bundle_info(p).is_some_and(|(id, _)| id == bundle_id))
            .ok_or("The disk image has no YourHarness in it.")?;
        if bundle_info(&app).map(|(_, v)| v).as_ref() != Some(version) {
            return Err(format!("The app in the disk image isn't version {version}."));
        }
        let _ = std::fs::remove_dir_all(staged);
        run("/usr/bin/ditto", &[&app.to_string_lossy(), &staged.to_string_lossy()]).map_err(|e| format!("The new version couldn't be copied: {e}"))?;
        check_staged(staged, bundle_id, current_app)
    })();
    let _ = run("/usr/bin/hdiutil", &["detach", &mount.to_string_lossy(), "-force"]);
    if result.is_err() {
        let _ = std::fs::remove_dir_all(staged);
    }
    result
}

/// Why this account leaves updating the app to someone else.
#[derive(Clone, Debug, PartialEq)]
pub enum Held {
    /// The app belongs to another person's account on this Mac (its name).
    ByAccount(String),
    /// Only an administrator can change the folder it's in.
    ByFolder(PathBuf),
}

/// Whether this account may replace `app`; None when it may. Two accounts sharing an app each put
/// copies next to it that the other can't delete, so one of them updates it: whoever it belongs to.
/// An owner who can't come back to do it (the system, an account deleted since) holds nothing up.
pub fn held(app: &Path) -> Option<Held> {
    let owner = std::fs::symlink_metadata(app).ok()?.uid();
    held_from(app, owner, unsafe { libc::geteuid() }, account_name)
}

fn held_from(app: &Path, owner: u32, me: u32, name: impl Fn(u32) -> Option<String>) -> Option<Held> {
    // Accounts for people start at 501.
    if let Some(name) = (owner != me && owner > 500).then(|| name(owner)).flatten() {
        return Some(Held::ByAccount(name));
    }
    let folder = app.parent()?;
    // What this account may do, not only what the folder's mode says to someone.
    let path = std::ffi::CString::new(folder.as_os_str().as_encoded_bytes()).ok()?;
    (unsafe { libc::access(path.as_ptr(), libc::W_OK) } != 0).then(|| Held::ByFolder(folder.to_path_buf()))
}

/// The person's name, else the account's; None when there's no such account (any more).
fn account_name(uid: u32) -> Option<String> {
    let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
    let mut found = std::ptr::null_mut();
    let mut text = vec![0 as libc::c_char; 16 * 1024];
    if unsafe { libc::getpwuid_r(uid, &mut entry, text.as_mut_ptr(), text.len(), &mut found) } != 0 || found.is_null() {
        return None;
    }
    let read = |p: *const libc::c_char| if p.is_null() { String::new() } else { unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().trim().to_string() };
    let full = read(entry.pw_gecos).split(',').next().unwrap_or_default().trim().to_string();
    Some(if full.is_empty() { read(entry.pw_name) } else { full }).filter(|n| !n.is_empty())
}

/// `/Applications/.YourHarness.app.<what>`.
fn beside(app: &Path, what: &str) -> PathBuf {
    app.with_file_name(format!(".{}.{what}", app.file_name().unwrap_or_default().to_string_lossy()))
}

/// Where a downloaded update waits: `/Applications/.YourHarness.app.update.<user ID>`. Each
/// account has its own: up to 1.0.6 they shared one, and what one had downloaded the other
/// could neither replace nor delete, so it never updated again.
pub fn staged_path(app: &Path) -> PathBuf {
    beside(app, &format!("update.{}", unsafe { libc::geteuid() }))
}

/// Where the replaced copy goes until it's deleted: a name nothing has yet.
fn old_path(app: &Path) -> PathBuf {
    let id = unsafe { libc::geteuid() };
    (0..).map(|n| beside(app, &format!("old.{id}.{}.{n}", std::process::id()))).find(|p| p.symlink_metadata().is_err()).expect("a free name")
}

/// Puts a waiting update that's no use aside, for `leftovers` to find.
pub fn discard_staged(app: &Path) {
    let staged = staged_path(app);
    if staged.symlink_metadata().is_ok() {
        let _ = std::fs::rename(staged, old_path(app));
    }
}

/// Copies left next to `app` that this account may delete: replaced ones and updates that waited
/// under the name everyone shared, never the one waiting now. Another account's stay for it.
pub fn leftovers(app: &Path) -> Vec<PathBuf> {
    let (Some(folder), Some(name)) = (app.parent(), app.file_name()) else { return vec![] };
    let name = name.to_string_lossy();
    let me = unsafe { libc::geteuid() };
    let ours = |file: &str| {
        let Some(rest) = file.strip_prefix(&format!(".{name}.")) else { return false };
        let numbers = |t: &str| t.split('.').all(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
        matches!(rest, "update" | "old") || rest.strip_prefix("old.").is_some_and(numbers)
    };
    let Ok(entries) = std::fs::read_dir(folder) else { return vec![] };
    entries
        .flatten()
        .filter(|e| ours(&e.file_name().to_string_lossy()))
        .map(|e| e.path())
        .filter(|p| p.symlink_metadata().is_ok_and(|m| m.is_dir() && m.uid() == me))
        .collect()
}

/// `YH_UPDATE_FAILED=<version>` in the app `swap_after_quit` opens says that version couldn't be
/// put in place.
pub const FAILED: &str = "YH_UPDATE_FAILED";

const SWAP: &str = r#"pid=$1 app=$2 staged=$3 old=$4 version=$5 job=$6; shift 6
trap '' HUP TERM
[ -z "$job" ] || trap 'launchctl remove "$job"' EXIT
i=0
while kill -0 "$pid" 2>/dev/null; do
  sleep 0.1; i=$((i+1)); [ $i -gt 600 ] && exit 1
done
if [ -n "$staged" ]; then
  done=
  # Cut off between the two moves, and run again.
  [ -e "$app" ] || mv "$old" "$app"
  if [ -d "$staged/Contents/MacOS" ] && [ ! -e "$old" ] && mv "$app" "$old"; then
    if mv "$staged" "$app"; then done=1; rm -rf "$old"; else mv "$old" "$app"; fi
  fi
  xattr -dr com.apple.quarantine "$app" 2>/dev/null
  [ -n "$done" ] || set -- "$@" --env "YH_UPDATE_FAILED=$version"
fi
export exe="$app/Contents/MacOS/YourHarness"
runs() { ps -xwwo args= | awk 'index($0, ENVIRON["exe"]) == 1 { f = 1 } END { exit !f }'; }
for wait in 0.2 0.5 1 2 4; do
  open "$@" "$app"
  runs && exit 0
  sleep $wait
  runs && exit 0
done
exit 1"#;

/// Once this process is gone, swaps the staged app in for `app` and opens it, with
/// `open_args` (a development run's `-g --env …`), until it runs. The old copy comes back if the
/// swap fails, told so (`FAILED`). When what's in place is `version` already, or newer (another
/// account updated it, or you did in Finder), it's only opened again: never swapped for an older
/// one.
///
/// The script is launchd's, not this app's: while a child of an app that quit lives, macOS counts
/// the app as running (`open` then starts nothing, at times without an error), and it may end the
/// child at any point, between the two moves too.
pub fn swap_after_quit(app: &Path, version: &Version, open_args: &[String]) -> Result<(), String> {
    let placed = bundle_info(app).is_some_and(|(_, v)| v >= *version);
    let staged = if placed { String::new() } else { staged_path(app).to_string_lossy().into_owned() };
    let old = old_path(app);
    let script = |job: &str| {
        let mut args: Vec<String> = vec!["-c".into(), SWAP.into(), "sh".into(), std::process::id().to_string(), app.to_string_lossy().into(), staged.clone(), old.to_string_lossy().into(), version.to_string(), job.into()];
        args.extend(open_args.iter().cloned());
        args
    };
    let job = format!("com.mdovhopo.yourharness.update.{}", std::process::id());
    if run("/bin/launchctl", &["submit", "-l", &job, "--", "/bin/sh"].into_iter().chain(script(&job).iter().map(String::as_str)).collect::<Vec<_>>()).is_ok() {
        return Ok(());
    }
    Command::new("/bin/sh").args(script("")).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map(|_| ()).map_err(|e| format!("Couldn't restart: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_developer_id_requirement_names_our_team_and_compiles() {
        let team = DEVELOPER_ID_TEAM.trim();
        assert!(team.len() == 10 && team.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()), "a Team ID: {team}");
        let req = developer_id_requirement("com.mdovhopo.yourharness");
        assert!(req.contains(&format!("certificate leaf[subject.OU] = \"{team}\"")));
        // Apple's own compiler of requirements takes it as written.
        let out = std::process::Command::new("/usr/bin/csreq").args([&format!("-r={req}"), "-t"]).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn versions() {
        let v = |s| Version::parse(s).unwrap();
        assert!(v("0.0.10") > v("0.0.9"));
        assert!(v("v1.0") == v("1.0.0"));
        assert!(v("1.0.0-beta.2") < v("1.0.0"));
        assert!(Version::parse("next").is_none());
    }

    #[test]
    fn releases() {
        let r = parse_release(&json!({
            "tag_name": "v0.1.0", "name": "", "body": "Faster.\n\n## Install\nDrag it.",
            "assets": [{ "name": "YourHarness-0.1.0.dmg", "browser_download_url": "file:///tmp/a.dmg", "size": 10 },
                       { "name": "YourHarness-0.1.0.dmg.sha256", "browser_download_url": "file:///tmp/a.sha" }]
        }))
        .unwrap();
        assert_eq!(r.version.to_string(), "0.1.0");
        assert_eq!(r.title, "YourHarness 0.1.0");
        assert_eq!(r.checksum.as_deref(), Some("file:///tmp/a.sha"));
        assert_eq!(whats_new(&r.notes), "Faster.");
        assert!(parse_release(&json!({ "tag_name": "v1", "assets": [] })).is_err());
        assert_eq!(digest_in(&format!("{}  x.dmg", "a".repeat(64))), Some("a".repeat(64)));
    }

    #[test]
    fn notes_for_a_range() {
        let dir = std::env::temp_dir().join(format!("yh-notes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let feed = dir.join("releases.json");
        std::fs::write(&feed, json!([
            {"tag_name": "v0.1.0", "body": "B\n\n## Install\nx", "published_at": "2026-11-01T00:00:00Z"},
            {"tag_name": "v0.0.16", "body": "A"},
            {"tag_name": "v0.2.0-beta", "prerelease": true, "body": "no"},
            {"tag_name": "v0.0.15", "body": "old"}
        ]).to_string()).unwrap();
        let all = fetch_notes(Some(feed.to_str().unwrap()), "0.0.16").unwrap();
        assert_eq!(all.iter().map(|n| n.version.to_string()).collect::<Vec<_>>(), ["0.1.0", "0.0.16", "0.0.15"]);
        assert_eq!(all[0].text, "B");
        let v = |s| Version::parse(s).unwrap();
        assert_eq!(notes_between(&all, Some(&v("0.0.15")), &v("0.1.0")).len(), 2);
        assert_eq!(notes_between(&all, None, &v("0.0.16"))[0].text, "A");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Info.plist as XML and as the binary kind, both read here.
    #[test]
    fn reads_a_bundles_values() {
        let app = std::env::temp_dir().join(format!("yh-plist-{}.app", std::process::id()));
        std::fs::create_dir_all(app.join("Contents")).unwrap();
        let file = app.join("Contents/Info.plist");
        let mut d = plist::Dictionary::new();
        for (k, v) in [("CFBundleIdentifier", "com.example.a"), ("CFBundleShortVersionString", "1.2.3-next.4"), ("CFBundleVersion", " 702 "), ("Empty", "")] {
            d.insert(k.into(), v.into());
        }
        d.insert("LSUIElement".into(), true.into());
        let d = plist::Value::Dictionary(d);
        for binary in [false, true] {
            if binary { d.to_file_binary(&file) } else { d.to_file_xml(&file) }.unwrap();
            let (id, version) = bundle_info(&app).unwrap();
            assert_eq!((id.as_str(), version.to_string().as_str()), ("com.example.a", "1.2.3-next.4"));
            let values = bundle_values(&app);
            assert_eq!(values.get("CFBundleVersion").map(String::as_str), Some("702"));
            assert!(!values.contains_key("Empty") && !values.contains_key("LSUIElement"));
        }
        std::fs::write(&file, "not a plist").unwrap();
        assert!(bundle_info(&app).is_none() && bundle_info(Path::new("/nowhere.app")).is_none());
        let _ = std::fs::remove_dir_all(app);
    }

    fn bundle(app: &Path, version: &str) {
        std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        let mut d = plist::Dictionary::new();
        d.insert("CFBundleIdentifier".into(), "com.example.app".into());
        d.insert("CFBundleShortVersionString".into(), version.into());
        plist::Value::Dictionary(d).to_file_xml(app.join("Contents/Info.plist")).unwrap();
    }

    fn version_of(app: &Path) -> String {
        bundle_info(app).map(|(_, v)| v.to_string()).unwrap_or_default()
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("yh-{name}-{}", crate::library::new_uuid()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Two people sharing the app: whoever it belongs to updates it.
    #[test]
    fn the_app_is_updated_by_the_account_it_belongs_to() {
        let dir = folder("held");
        let app = dir.join("App.app");
        bundle(&app, "1.0");
        let name = |id: u32| (id < 503).then(|| format!("Person {id}"));
        assert_eq!(held_from(&app, 501, 501, name), None);
        assert_eq!(held_from(&app, 502, 501, name), Some(Held::ByAccount("Person 502".into())));
        // Nobody signs in as the system, or as an account that's gone, to update it.
        assert_eq!(held_from(&app, 0, 501, name), None);
        assert_eq!(held_from(&app, 503, 501, name), None);
        assert_eq!(held(&app), None);
        // A folder this account can't change, though someone can: a standard account's /Applications.
        assert_eq!(held_from(Path::new("/usr/App.app"), 501, 501, name), Some(Held::ByFolder("/usr".into())));
        assert!(account_name(unsafe { libc::geteuid() }).is_some() && account_name(0).is_some());
        assert_eq!(account_name(3_999_999), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn leftovers_are_this_accounts_and_never_the_one_waiting() {
        let dir = folder("leftovers");
        let app = dir.join("App.app");
        for name in ["App.app", ".App.app.update", ".App.app.old", ".App.app.old.501.77.0", ".App.app.new", ".App.app.old.mine", ".App.app.old.", ".Other.app.old", "App.app.old"] {
            bundle(&dir.join(name), "1.0");
        }
        std::os::unix::fs::symlink(&app, dir.join(".App.app.old.501.78.0")).unwrap();
        bundle(&staged_path(&app), "2.0");
        let names = || {
            let mut found: Vec<String> = leftovers(&app).iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
            found.sort();
            found
        };
        assert_eq!(names(), [".App.app.old", ".App.app.old.501.77.0", ".App.app.update"]);
        // One that's no use is put aside at once, and found.
        discard_staged(&app);
        assert!(!staged_path(&app).exists());
        assert_eq!(names().len(), 4);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Runs the swap as after a quit, `open` a stand-in that writes down what it was given.
    fn swap(app: &Path, staged: &str, old: &Path) -> String {
        let (opened, ran) = swap_opening(app, staged, old, 1);
        assert_eq!((opened.len(), ran), (1, true));
        opened.into_iter().next().unwrap()
    }

    /// The same when the app runs only from the `works`th `open` on: what each was given, and
    /// whether it ran in the end.
    fn swap_opening(app: &Path, staged: &str, old: &Path, works: usize) -> (Vec<String>, bool) {
        let tools = app.with_file_name("tools");
        let _ = std::fs::remove_dir_all(&tools);
        std::fs::create_dir_all(&tools).unwrap();
        let said = tools.join("opened");
        for (name, does) in [
            ("open", format!("echo \"$@\" >> '{}'", said.display())),
            ("ps", format!("[ $(wc -l < '{}') -lt {works} ] || echo '{}/Contents/MacOS/YourHarness'", said.display(), app.display())),
        ] {
            std::fs::write(tools.join(name), format!("#!/bin/sh\n{does}\n")).unwrap();
            std::fs::set_permissions(tools.join(name), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        }
        let mut gone = Command::new("/usr/bin/true").spawn().unwrap();
        let pid = gone.id().to_string();
        gone.wait().unwrap();
        let done = Command::new("/bin/sh")
            .args(["-c", SWAP, "sh", &pid, &app.to_string_lossy(), staged, &old.to_string_lossy(), "2.0", "", "-g"])
            .env("PATH", format!("{}:/usr/bin:/bin", tools.display()))
            .stderr(Stdio::null())
            .status()
            .unwrap();
        (std::fs::read_to_string(said).unwrap().lines().map(str::to_string).collect(), done.success())
    }

    /// `open` right after a quit may start nothing: the app must still come back.
    #[test]
    fn an_app_that_didnt_open_is_opened_again() {
        let dir = folder("reopen");
        let app = dir.join("App.app");
        bundle(&app, "2.0");
        let opened = format!("-g {}", app.display());
        assert_eq!(swap_opening(&app, "", &old_path(&app), 3), (vec![opened; 3], true));
        // Never running: it stops trying.
        let (tried, ran) = swap_opening(&app, "", &old_path(&app), 100);
        assert_eq!((tried.len(), ran), (5, false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A copy cut off partway is told from a whole one, wherever it was cut.
    #[test]
    fn half_a_copy_isnt_ready() {
        let dir = folder("half");
        let (app, whole) = (dir.join("App.app"), dir.join("whole.app"));
        bundle(&whole, "2.0");
        std::fs::copy("/usr/bin/true", whole.join("Contents/MacOS/YourHarness")).unwrap();
        std::fs::create_dir_all(whole.join("Contents/Resources")).unwrap();
        std::fs::write(whole.join("Contents/Resources/a.txt"), "a longer text").unwrap();
        let mut d = plist::Value::from_file(whole.join("Contents/Info.plist")).unwrap().into_dictionary().unwrap();
        d.insert("CFBundleExecutable".into(), "YourHarness".into());
        d.insert("CFBundlePackageType".into(), "APPL".into());
        plist::Value::Dictionary(d).to_file_xml(whole.join("Contents/Info.plist")).unwrap();
        run("/usr/bin/codesign", &["-s", "-", "--force", &whole.to_string_lossy()]).unwrap();
        run("/usr/bin/ditto", &[&whole.to_string_lossy(), &app.to_string_lossy()]).unwrap();
        let staged = staged_path(&app);
        let check = |cut: &dyn Fn(&Path)| {
            let _ = std::fs::remove_dir_all(&staged);
            run("/usr/bin/ditto", &[&whole.to_string_lossy(), &staged.to_string_lossy()]).unwrap();
            cut(&staged);
            assert_eq!(version_of(&staged), "2.0");
            check_staged(&staged, "com.example.app", &app).is_ok()
        };
        assert!(check(&|_| {}));
        assert!(!check(&|s| std::fs::remove_file(s.join("Contents/MacOS/YourHarness")).unwrap()));
        assert!(!check(&|s| std::fs::remove_file(s.join("Contents/Resources/a.txt")).unwrap()));
        assert!(!check(&|s| std::fs::write(s.join("Contents/Resources/a.txt"), "a lon").unwrap()));
        assert!(!check(&|s| std::fs::remove_dir_all(s.join("Contents/_CodeSignature")).unwrap()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Whatever goes wrong, there's an app in its place afterwards, and it's opened.
    #[test]
    fn a_swap_always_leaves_an_app_in_place() {
        let dir = folder("swap");
        let app = dir.join("App.app");
        let (staged, old) = (staged_path(&app), old_path(&app));
        let opened = format!("-g {}", app.display());
        let failed = format!("-g --env {FAILED}=2.0 {}", app.display());
        bundle(&app, "1.0");
        // Nothing waiting after all, or only half of it.
        assert_eq!(swap(&app, &staged.to_string_lossy(), &old), failed);
        std::fs::create_dir_all(staged.join("Contents")).unwrap();
        assert_eq!(swap(&app, &staged.to_string_lossy(), &old), failed);
        assert_eq!((version_of(&app).as_str(), old.exists()), ("1.0", false));
        // The way it should go.
        bundle(&staged, "2.0");
        assert_eq!(swap(&app, &staged.to_string_lossy(), &old), opened);
        assert_eq!((version_of(&app).as_str(), old.exists(), staged.exists()), ("2.0", false, false));
        // Cut off between the two moves, run again: the app is back, and updated.
        std::fs::rename(&app, &old).unwrap();
        bundle(&staged, "2.0");
        assert_eq!(swap(&app, &staged.to_string_lossy(), &old), opened);
        assert_eq!((version_of(&app).as_str(), old.exists(), staged.exists()), ("2.0", false, false));
        std::fs::rename(&app, &old).unwrap();
        assert_eq!(swap(&app, &staged.to_string_lossy(), &old), failed);
        assert_eq!((version_of(&app).as_str(), old.exists()), ("2.0", false));
        // A copy left in the way (it was moved into, and every update after failed).
        bundle(&old, "0.9");
        bundle(&staged, "3.0");
        assert_eq!(swap(&app, &staged.to_string_lossy(), &old), failed);
        assert_eq!((version_of(&app).as_str(), version_of(&old).as_str()), ("2.0", "0.9"));
        assert_ne!(old_path(&app), old, "a name nothing has");
        // Replaced already: only opened.
        assert_eq!(swap(&app, "", &old), opened);
        // An old copy that can't be deleted (another account's) doesn't undo the update.
        let other = old_path(&app);
        let inside = app.join("Contents/MacOS");
        std::fs::write(inside.join("App"), "x").unwrap();
        let mode = |p: &Path, m: u32| std::fs::set_permissions(p, std::os::unix::fs::PermissionsExt::from_mode(m)).unwrap();
        mode(&inside, 0o555);
        assert_eq!(swap(&app, &staged.to_string_lossy(), &other), opened);
        assert_eq!((version_of(&app).as_str(), other.exists()), ("3.0", true));
        mode(&other.join("Contents/MacOS"), 0o755);
        // The folder can't be changed: nothing moved.
        bundle(&staged, "4.0");
        mode(&dir, 0o555);
        let kept = swap(&app, &staged.to_string_lossy(), &old_path(&app));
        mode(&dir, 0o755);
        assert_eq!((kept, version_of(&app)), (failed, "3.0".into()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
