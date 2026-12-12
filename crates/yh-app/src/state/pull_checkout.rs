//! A PR's checkout in its thread's project, for the PRs tab's menu: the repo or worktree
//! already on its branch, or a new worktree made for it (`gh pr checkout`, `glab mr checkout`).

use std::path::{Path, PathBuf};
use std::time::Duration;
use yh_core::forge::PullRequest;
use yh_core::git::{Cli, Git};

/// The folder of the project's checkout on the PR's branch: its repo's own checkout, or one of
/// its worktrees (not one whose folder is gone).
pub fn checkout_of(scan: &yh_core::workspace::Workspace, pr: &PullRequest) -> Option<String> {
    let repo = scan.repo_for(pr)?;
    let head = pr.head.trim();
    if head.is_empty() {
        return None;
    }
    if scan.status.statuses.get(repo.id()).and_then(|s| s.branch.as_deref()) == Some(head) {
        return Some(repo.real_path());
    }
    scan.worktrees_of(repo).iter().find(|w| !w.is_missing && w.branch.as_deref() == Some(head)).map(|w| w.path.clone())
}

/// Where a new worktree for a branch goes: where New Worktree puts one, the data folder's
/// `worktrees/<repo>/<branch>` (its slashes as dashes), with `-2`, `-3`… when that's taken.
pub fn worktree_folder(data_dir: &Path, repo: &Path, branch: &str, taken: impl Fn(&Path) -> bool) -> PathBuf {
    let slug = match branch.trim() {
        "" => "pr".to_string(),
        b => b.replace(['/', ' ', '\\', ':'], "-"),
    };
    let parent = data_dir.join("worktrees").join(repo.file_name().unwrap_or_default());
    let mut n = 1;
    loop {
        let folder = parent.join(if n == 1 { slug.clone() } else { format!("{slug}-{n}") });
        if !taken(&folder) {
            return folder;
        }
        n += 1;
    }
}

/// Whether a new worktree can't go at `folder`: something's there, a link that leads nowhere
/// included (`exists` follows links, and says no for a broken one).
pub fn taken(folder: &Path) -> bool {
    folder.symlink_metadata().is_ok()
}

/// How long `git worktree add` may take: a big repo's checkout takes a while.
const ADD_TIMEOUT: Duration = Duration::from_secs(120);

/// The forge's CLI that puts a worktree on the PR's branch, and its arguments: `gh pr
/// checkout <url>` or `glab mr checkout <n>`, in the login shell's environment (its tokens,
/// `SSH_AUTH_SOCK`, proxies), as every other forge call is.
pub fn checkout_command(pr: &PullRequest, path_env: Option<&str>) -> Result<(Cli, Vec<String>), String> {
    let (tool, args): (&str, Vec<String>) = if pr.link.gitlab {
        ("glab", vec!["mr".into(), "checkout".into(), pr.link.number.to_string()])
    } else {
        ("gh", vec!["pr".into(), "checkout".into(), pr.link.url.clone()])
    };
    let cli = Cli::find(tool, path_env).map(Cli::in_login_shell_env).ok_or_else(|| format!("{tool} isn't installed."))?;
    Ok((cli, args))
}

/// Checks the PR out in a new worktree of `repo` at `folder`: a detached checkout first, then
/// the forge's CLI puts it on the PR's branch (fetching it, from a fork too). What failed when
/// it didn't; the half-made worktree is removed then.
pub fn check_out(repo: &Path, folder: &Path, pr: &PullRequest, path_env: Option<&str>) -> Result<(), String> {
    let git = Git::new(path_env);
    if let Some(parent) = folder.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Couldn't make {}: {e}", parent.display()))?;
    }
    let path = folder.to_string_lossy().into_owned();
    let repo_arg = repo.to_string_lossy().into_owned();
    let add: Vec<String> = ["-C", &repo_arg, "worktree", "add", "--detach", &path].map(String::from).to_vec();
    let added = git.cli.run(&add, Some(repo), ADD_TIMEOUT, &[]);
    if !added.succeeded() {
        return Err(yh_core::github::describe_failure(&added, "git", "git").replace("fatal: ", ""));
    }
    let result = checkout_command(pr, path_env).and_then(|(cli, args)| {
        let out = cli.run(&args, Some(folder), Duration::from_secs(120), &[]);
        if out.succeeded() {
            Ok(())
        } else {
            Err(yh_core::github::describe_failure(&out, &cli.program, if pr.link.gitlab { "GitLab" } else { "GitHub" }))
        }
    });
    if result.is_err() {
        let _ = git.run(&["worktree", "remove", "--force", &path], repo, true);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_worktree_goes_where_new_worktree_puts_one() {
        let data = Path::new("/data");
        let repo = Path::new("/code/api");
        let none = |_: &Path| false;
        assert_eq!(worktree_folder(data, repo, "feature/login", none), PathBuf::from("/data/worktrees/api/feature-login"));
        assert_eq!(worktree_folder(data, repo, "  ", none), PathBuf::from("/data/worktrees/api/pr"));
        let taken = |p: &Path| !p.ends_with("feature-login-3");
        assert_eq!(worktree_folder(data, repo, "feature/login", taken), PathBuf::from("/data/worktrees/api/feature-login-3"));
    }

    #[test]
    fn a_link_that_leads_nowhere_takes_the_folder() {
        let dir = std::env::temp_dir().join(format!("yh-pull-checkout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let broken = dir.join("feature-login");
        std::os::unix::fs::symlink(dir.join("gone"), &broken).unwrap();
        assert!(!broken.exists(), "exists() follows the link");
        assert!(taken(&broken));
        assert!(!taken(&dir.join("free")));
        assert_eq!(worktree_folder(&dir, Path::new("/code/x"), "b", |p| taken(p)), dir.join("worktrees/x/b"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_checkout_runs_in_the_login_shells_environment() {
        // A folder holding stand-ins for both CLIs, as YH_PATH would.
        let dir = std::env::temp_dir().join(format!("yh-pull-checkout-cli-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for tool in ["gh", "glab"] {
            let f = dir.join(tool);
            std::fs::write(&f, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&f, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        }
        let path = dir.to_string_lossy().into_owned();
        let link = |url: &str| yh_core::forge::Link::find(url).into_iter().next().unwrap();
        let gh = PullRequest::new(link("https://github.com/acme/api/pull/12"), "feature", "main");
        let (cli, args) = checkout_command(&gh, Some(&path)).unwrap();
        assert!(cli.login_env);
        assert_eq!((cli.program.as_str(), args), ("gh", vec!["pr".to_string(), "checkout".into(), "https://github.com/acme/api/pull/12".into()]));
        let gl = PullRequest::new(link("https://gitlab.com/acme/api/-/merge_requests/7"), "feature", "main");
        let (cli, args) = checkout_command(&gl, Some(&path)).unwrap();
        assert!(cli.login_env);
        assert_eq!((cli.program.as_str(), args), ("glab", vec!["mr".to_string(), "checkout".into(), "7".into()]));
        assert_eq!(checkout_command(&gh, Some("/nowhere")).unwrap_err(), "gh isn't installed.");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
