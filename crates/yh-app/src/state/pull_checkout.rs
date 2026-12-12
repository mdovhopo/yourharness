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
    let cli = Cli::find(tool, path_env).map(Cli::for_forge).ok_or_else(|| format!("{tool} isn't installed."))?;
    Ok((cli, args))
}

/// Checks the PR out in a new worktree of `repo` at `folder`: a detached checkout first, then
/// the forge's CLI puts it on the PR's branch (fetching it, from a fork too). What failed when
/// it didn't; nothing is left behind then, not a half-made folder nor git's record of it.
pub fn check_out(repo: &Path, folder: &Path, pr: &PullRequest, path_env: Option<&str>) -> Result<(), String> {
    // The forge's CLI first: without it there's nothing to make a worktree for.
    let (cli, args) = checkout_command(pr, path_env)?;
    let git = Git::new(path_env);
    if let Some(parent) = folder.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Couldn't make {}: {e}", parent.display()))?;
    }
    // The folder made here, empty, before git fills it (it takes an empty one): one that
    // something else made meanwhile stops this checkout instead of being deleted by it.
    match std::fs::create_dir(folder) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(format!("{} is taken.", folder.display())),
        Err(e) => return Err(format!("Couldn't make {}: {e}", folder.display())),
    }
    let path = folder.to_string_lossy().into_owned();
    let added = git.cli.run(&git_in(repo, &["worktree", "add", "--detach", &path]), Some(repo), ADD_TIMEOUT, &[]);
    if !added.succeeded() {
        discard(&git, repo, folder);
        return Err(yh_core::github::describe_failure(&added, "git", "git").replace("fatal: ", ""));
    }
    let out = cli.run(&args, Some(folder), Duration::from_secs(120), &[]);
    if out.succeeded() {
        return Ok(());
    }
    discard(&git, repo, folder);
    Err(yh_core::github::describe_failure(&out, &cli.program, if pr.link.gitlab { "GitLab" } else { "GitHub" }))
}

fn git_in(repo: &Path, args: &[&str]) -> Vec<String> {
    let mut all = vec!["-C".to_string(), repo.to_string_lossy().into_owned()];
    all.extend(args.iter().map(|a| a.to_string()));
    all
}

/// A worktree made for a checkout that failed, gone: git removes it (given as long as adding
/// it took), whatever's still in its folder after that (an add stopped halfway) is deleted, and
/// git forgets a worktree whose folder is gone. `folder` is one `check_out` made itself.
fn discard(git: &Git, repo: &Path, folder: &Path) {
    let path = folder.to_string_lossy().into_owned();
    let _ = git.cli.run(&git_in(repo, &["worktree", "remove", "--force", &path]), Some(repo), ADD_TIMEOUT, &[]);
    if taken(folder) {
        let _ = if folder.is_dir() && !folder.is_symlink() { std::fs::remove_dir_all(folder) } else { std::fs::remove_file(folder) };
    }
    let _ = git.cli.run(&git_in(repo, &["worktree", "prune"]), Some(repo), ADD_TIMEOUT, &[]);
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
        assert!(cli.login_env && cli.unset.iter().any(|v| v == "GH_REPO"));
        assert_eq!((cli.program.as_str(), args), ("gh", vec!["pr".to_string(), "checkout".into(), "https://github.com/acme/api/pull/12".into()]));
        let gl = PullRequest::new(link("https://gitlab.com/acme/api/-/merge_requests/7"), "feature", "main");
        let (cli, args) = checkout_command(&gl, Some(&path)).unwrap();
        assert!(cli.login_env && cli.unset.iter().any(|v| v == "GH_REPO"));
        assert_eq!((cli.program.as_str(), args), ("glab", vec!["mr".to_string(), "checkout".into(), "7".into()]));
        assert_eq!(checkout_command(&gh, Some("/nowhere")).unwrap_err(), "gh isn't installed.");
        let _ = std::fs::remove_dir_all(&dir);
    }
    /// A repo with one commit, and stand-ins for the forge CLIs that fail (or succeed) as told.
    fn sandbox(name: &str, gh_exit: i32) -> (PathBuf, PathBuf, String) {
        let dir = std::env::temp_dir().join(format!("yh-pull-checkout-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let gh = bin.join("gh");
        std::fs::write(&gh, format!("#!/bin/sh\necho 'no such PR' >&2\nexit {gh_exit}\n")).unwrap();
        std::fs::set_permissions(&gh, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let path = format!("{}:/usr/bin:/bin", bin.display());
        let git = |args: &[&str]| assert!(std::process::Command::new("/usr/bin/git").args(args).current_dir(&repo).output().unwrap().status.success(), "git {args:?}");
        git(&["init", "-q", "-b", "main"]);
        git(&["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false", "commit", "-q", "--allow-empty", "-m", "init"]);
        (dir, repo, path)
    }

    fn worktrees(repo: &Path) -> usize {
        let out = std::process::Command::new("/usr/bin/git").args(["worktree", "list", "--porcelain"]).current_dir(repo).output().unwrap();
        String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.starts_with("worktree ")).count()
    }

    fn github_pr() -> PullRequest {
        PullRequest::new(yh_core::forge::Link::find("https://github.com/acme/api/pull/12").into_iter().next().unwrap(), "feature", "main")
    }

    #[test]
    fn without_the_forges_cli_no_worktree_is_made() {
        let (dir, repo, _) = sandbox("no-cli", 0);
        let folder = dir.join("worktrees/repo/feature");
        assert_eq!(check_out(&repo, &folder, &github_pr(), Some("/usr/bin:/bin")).unwrap_err(), "gh isn't installed.");
        assert!(!taken(&folder));
        assert!(!taken(&dir.join("worktrees")), "not even its parent");
        assert_eq!(worktrees(&repo), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_checkout_that_fails_leaves_nothing_behind() {
        let (dir, repo, path) = sandbox("fails", 1);
        let folder = dir.join("worktrees/repo/feature");
        let error = check_out(&repo, &folder, &github_pr(), Some(&path)).unwrap_err();
        assert!(error.contains("no such PR"), "{error}");
        assert!(!taken(&folder));
        assert_eq!(worktrees(&repo), 1);
        // And one that works stays.
        let (dir2, repo2, path2) = sandbox("works", 0);
        let folder2 = dir2.join("worktrees/repo/feature");
        check_out(&repo2, &folder2, &github_pr(), Some(&path2)).unwrap();
        assert!(folder2.join(".git").exists());
        assert_eq!(worktrees(&repo2), 2);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }

    #[test]
    fn an_add_that_fails_cleans_up_its_folder_and_gits_record() {
        let (dir, repo, path) = sandbox("add-fails", 0);
        // What an add stopped halfway leaves: the folder, and git's record of a worktree there.
        let folder = dir.join("worktrees/repo/feature");
        let git_dir = repo.join(".git/worktrees/feature");
        std::fs::create_dir_all(&git_dir).unwrap();
        std::fs::write(git_dir.join("gitdir"), format!("{}/.git\n", folder.display())).unwrap();
        std::fs::write(git_dir.join("HEAD"), "0000000000000000000000000000000000000000\n").unwrap();
        discard(&Git::new(Some(&path)), &repo, &folder);
        assert!(!git_dir.exists(), "pruned");
        // An add that fails outright (not a repo) makes nothing either.
        let not_repo = dir.join("plain");
        std::fs::create_dir_all(&not_repo).unwrap();
        assert!(check_out(&not_repo, &folder, &github_pr(), Some(&path)).is_err());
        assert!(!taken(&folder));
        // A taken folder is never touched.
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("keep"), "x").unwrap();
        assert!(check_out(&repo, &folder, &github_pr(), Some(&path)).unwrap_err().contains("is taken"));
        assert!(folder.join("keep").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
