//! A PR's checkout in its thread's project, for the PRs tab's menu: the repo or worktree
//! already on its branch, or a new worktree made for it (`gh pr checkout`, `glab mr checkout`).

use std::path::{Path, PathBuf};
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

/// Checks the PR out in a new worktree of `repo` at `folder`: a detached checkout first, then
/// the forge's CLI puts it on the PR's branch (fetching it, from a fork too). What failed when
/// it didn't; the half-made worktree is removed then.
pub fn check_out(repo: &Path, folder: &Path, pr: &PullRequest, path_env: Option<&str>) -> Result<(), String> {
    let git = Git::new(path_env);
    if let Some(parent) = folder.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Couldn't make {}: {e}", parent.display()))?;
    }
    let path = folder.to_string_lossy().into_owned();
    let added = git.run(&["worktree", "add", "--detach", &path], repo, true);
    if !added.succeeded() {
        return Err(yh_core::github::describe_failure(&added, "git", "git").replace("fatal: ", ""));
    }
    let (tool, args): (&str, Vec<String>) = if pr.link.gitlab {
        ("glab", vec!["mr".into(), "checkout".into(), pr.link.number.to_string()])
    } else {
        ("gh", vec!["pr".into(), "checkout".into(), pr.link.url.clone()])
    };
    let result = match Cli::find(tool, path_env) {
        None => Err(format!("{tool} isn't installed.")),
        Some(cli) => {
            let out = cli.run(&args, Some(folder), std::time::Duration::from_secs(120), &[]);
            if out.succeeded() {
                Ok(())
            } else {
                Err(yh_core::github::describe_failure(&out, tool, if pr.link.gitlab { "GitLab" } else { "GitHub" }))
            }
        }
    };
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
}
