//! A thread's pull requests: the ones its tool calls changed (opened, merged, commented on),
//! the open ones from the branches of every checkout it wrote to (each repo and worktree, as
//! the project's scan last saw them, GitHub and GitLab alike), and the ones that only came up
//! (links pasted, PRs Claude looked at), each as its forge's CLI tells it now. All of it off
//! the main thread. Claude touching PRs (`gh pr …`, `gh stack`, `glab mr`, a push) has them
//! looked at again a moment later (`note_activity`).

use std::path::Path;
use yh_core::db::Database;
use yh_core::forge::{self, Link, PullRequest, Target};
use yh_core::github::LocalStack;
use yh_core::library::{EntryData, Kind};

#[derive(Clone, Debug, PartialEq)]
pub struct ThreadPull {
    pub link: Link,
    /// Its tool calls changed it, rather than only naming it.
    pub worked: bool,
    pub pull: Result<PullRequest, String>,
}

/// A thread's PRs as last looked up, and the `gh stack` stacks not submitted yet on its
/// branches: (repo name, stack).
#[derive(Clone, Debug, Default)]
pub struct ThreadPulls {
    pub pulls: Vec<ThreadPull>,
    pub local: Vec<(String, LocalStack)>,
    /// Why the last lookup couldn't ask about some of them (offline, GitHub's rate limit):
    /// those show as the lookup before saw them.
    pub error: Option<String>,
}

/// What the project's scan says about a thread's branches, taken on the main thread (the scan
/// lives there) for the lookup aside.
#[derive(Clone, Debug, Default)]
pub struct BranchPulls {
    /// Open PRs whose head is the branch of a checkout the thread changed something in (not
    /// a default branch).
    pub pulls: Vec<PullRequest>,
    /// The workspace's open PRs: where each sits in a GitHub stack, which a lookup of one
    /// doesn't say.
    pub open: Vec<PullRequest>,
    /// Stacks made with `gh stack` and not on GitHub yet, on a branch the thread works on.
    pub local: Vec<(String, LocalStack)>,
}

/// The thread's branches' PRs, from the project's scan.
pub fn branch_pulls(scan: &yh_core::workspace::Workspace, thread: &yh_core::workspace::ThreadFolders) -> BranchPulls {
    let mut out = BranchPulls { open: scan.pull_requests().to_vec(), ..Default::default() };
    for checkout in scan.written_checkouts(thread) {
        let Some(branch) = scan.branch_of(&checkout) else { continue };
        if scan.status.default_branches.get(checkout.repo.id()) == Some(&branch) {
            continue;
        }
        for p in scan.pull_requests_for(&checkout.repo) {
            if p.head == branch && !out.pulls.iter().any(|x| x.id() == p.id()) {
                out.pulls.push(p.clone());
            }
        }
    }
    // A branch's PR in a GitHub stack brings the rest of its stack: the card shows it whole.
    let stacks: Vec<String> = out.pulls.iter().filter_map(stack_of).collect();
    for p in scan.pull_requests() {
        if stack_of(p).is_some_and(|k| stacks.contains(&k)) && !out.pulls.iter().any(|x| x.id() == p.id()) {
            out.pulls.push(p.clone());
        }
    }
    let mut seen = std::collections::HashSet::new();
    for checkout in scan.checkouts_for(thread) {
        let Some(branch) = scan.branch_of(&checkout) else { continue };
        for stack in scan.status.local_stacks.get(checkout.repo.id()).into_iter().flatten() {
            if stack.number.is_none() && stack.layers.iter().any(|l| l.branch == branch) && seen.insert(format!("{}{}", checkout.repo.id(), stack.trunk)) {
                out.local.push((checkout.repo.name(), stack.clone()));
            }
        }
    }
    out
}

/// The thread's PR links: worked on first (in the order they came up), then the rest.
/// `branches` are the open PRs of its branches (worked on); `saved` the links its record keeps
/// (`workedPullRequests`, `pullRequests`, as 0.0.x saved them), so a branch's PR
/// that merged and left the open list still shows.
pub fn links(db: &Database, thread: &str, folder: &str, path_env: Option<&str>, branches: &[PullRequest], saved: (&[String], &[String])) -> Links {
    let total = db.transcript_count(thread);
    let rows: Vec<EntryData> = db.read_rows(thread, 0, total).into_iter().filter_map(EntryData::from_row).collect();
    links_in(&rows, Path::new(folder), branches, saved, |ask| branch_pull(ask, path_env, BRANCH_PULL_TIMEOUT))
}

/// What a branch's PR is asked by: `gh pr view <branch>` (`glab mr view`), in `repo` (`-R`'s)
/// when given, else the repo of `folder`; `branch` None: the one `folder` has checked out.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct BranchAsk {
    folder: std::path::PathBuf,
    branch: Option<String>,
    repo: Option<String>,
    gitlab: bool,
}

/// `links` over a thread's rows. `branch_pull` is a branch's PR: asked once per folder,
/// branch, repo and forge, however many calls named it.
fn links_in(rows: &[EntryData], folder: &Path, branches: &[PullRequest], saved: (&[String], &[String]), branch_pull: impl Fn(&BranchAsk) -> Option<Link>) -> Links {
    use std::collections::HashMap;
    let mut resolved: Vec<(Link, bool)> = vec![];
    let mut worked: Vec<Link> = vec![];
    let mut mentioned: Vec<Link> = vec![];
    // Each folder's repo for a bare number: gh's (`forge::gh_repo`: upstream in a fork's clone,
    // or what `gh repo set-default` picked) or, for `glab`, the origin's.
    let mut origins: HashMap<(std::path::PathBuf, bool), Option<(String, String, bool)>> = HashMap::new();
    let mut repo_of = |folder: &Path, gitlab: bool| {
        origins.entry((folder.to_path_buf(), gitlab)).or_insert_with(|| if gitlab { forge::origin(folder) } else { forge::gh_repo(folder) }).clone()
    };
    let mut branch_pulls: HashMap<BranchAsk, Option<Link>> = HashMap::new();
    let mut ask = |ask: BranchAsk| branch_pulls.entry(ask.clone()).or_insert_with(|| branch_pull(&ask)).clone();
    let add = |list: &mut Vec<Link>, link: Link| {
        if !list.iter().any(|l| l.id() == link.id()) {
            list.push(link);
        }
    };
    for p in branches {
        add(&mut worked, p.link.clone());
    }
    for url in saved.0 {
        if let Some(l) = Link::find(url).into_iter().next() {
            add(&mut worked, l);
        }
    }
    let mut shell = forge::Shell::new(folder);
    for e in rows {
        match e.kind {
            Kind::Tool => {
                let name = e.tool_name.as_deref().unwrap_or("");
                let input = e.tool_input.as_deref().unwrap_or("");
                let result = e.tool_result.as_deref().unwrap_or("");
                for named in shell.named(name, input, result) {
                    // Named by the call, by number or branch (or printed so): the PR it meant,
                    // worth keeping. The branch's own (`gh pr merge --auto`, `gh pr create`), looked
                    // up from what the folder has checked out at the time of the look, is shown
                    // but never kept: another branch may be there by then. So a thread that made
                    // its PR with `URL=$(gh pr create)` in a worktree, and printed no number or
                    // link of it (an `--auto` merge that failed), loses that PR once the worktree
                    // is gone: a PR missed beats a wrong one kept for good.
                    let by_call = matches!(named.target, Target::Number { .. } | Target::Branch { .. } | Target::Printed { .. });
                    let link = match named.target {
                        Target::Link(l) => Some(l),
                        Target::Number { number, repo, gitlab, folder } => {
                            let found = match repo {
                                Some(r) => forge::repo_arg(&r, gitlab).map(|(host, path)| (host, path, gitlab)),
                                None => repo_of(&folder, gitlab),
                            };
                            // `glab mr view 12` is a GitLab MR whatever its host is called
                            // (a self-hosted `git.acme.com`): the command says so.
                            found.map(|(host, path, origin_gitlab)| {
                                let gitlab = gitlab || origin_gitlab;
                                let kind = if gitlab { "/-/merge_requests/" } else { "/pull/" };
                                Link { url: format!("https://{host}/{path}{kind}{number}"), host, path, number, gitlab }
                            })
                        }
                        Target::Branch { branch, repo, gitlab, folder } => ask(BranchAsk { folder, branch: Some(branch), repo, gitlab }),
                        Target::CurrentBranch { repo, gitlab, folder } => ask(BranchAsk { folder, branch: None, repo, gitlab }),
                        // On the host the call said, else that of the repo gh took in its folder
                        // (a GitHub one).
                        Target::Printed { number, repo, host, folder } => {
                            let host = host.or_else(|| repo_of(&folder, false).filter(|o| !o.2).map(|o| o.0));
                            host.and_then(|host| Link::parse(&format!("https://{host}/{repo}/pull/{number}")))
                        }
                    };
                    if let Some(l) = link {
                        if by_call {
                            resolved.push((l.clone(), named.worked));
                        }
                        add(if named.worked { &mut worked } else { &mut mentioned }, l);
                    }
                }
            }
            Kind::User | Kind::Assistant => {
                for l in Link::find(&e.text) {
                    add(&mut mentioned, l);
                }
            }
            _ => {}
        }
    }
    for url in saved.1 {
        if let Some(l) = Link::find(url).into_iter().next() {
            add(&mut mentioned, l);
        }
    }
    let mut all: Vec<(Link, bool)> = worked.iter().cloned().map(|l| (l, true)).collect();
    for l in mentioned {
        if !worked.iter().any(|w| w.id() == l.id()) {
            all.push((l, false));
        }
    }
    Links { all, resolved }
}

/// A thread's PRs (`links`): every one, worked on or not, and those its tool calls named by
/// number or branch (or printed as `pull request owner/repo#12`), found through a folder (its
/// repo) that may be gone later: worth saving with the thread (`to_save`).
#[derive(Debug, Default)]
pub struct Links {
    pub all: Vec<(Link, bool)>,
    pub resolved: Vec<(Link, bool)>,
}

/// The links of `resolved` a thread's record doesn't keep yet: (to add to `workedPullRequests`
/// and `pullRequests`, to add to `pullRequests` only), as `saved` has them.
pub fn to_save(resolved: &[(Link, bool)], saved: (&[String], &[String])) -> (Vec<String>, Vec<String>) {
    let (mut worked, mut mentioned): (Vec<String>, Vec<String>) = (vec![], vec![]);
    for (link, w) in resolved {
        let url = &link.url;
        if *w && !saved.0.contains(url) && !worked.contains(url) {
            worked.push(url.clone());
        } else if !w && !saved.0.contains(url) && !saved.1.contains(url) && !mentioned.contains(url) && !resolved.iter().any(|(l, w)| *w && l.url == *url) {
            mentioned.push(url.clone());
        }
    }
    (worked, mentioned)
}

/// How long `gh pr view <branch>` may take: what every other `gh` call gets. It runs on each
/// 15 s poll, and one that hung (a stalled network) held the thread's look-ups for good.
const BRANCH_PULL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// A branch's PR (`branch` None: the one the folder is on), if it has one: `gh pr view`, or
/// `glab mr view` for GitLab, in the login shell's environment (its tokens, proxies; not its
/// `GH_REPO` or `GH_HOST`, which would pick another repo than the folder's). With a
/// repo named it runs anywhere (the folder may be gone); without, in the folder, whose repo it
/// is. None when the CLI doesn't answer within `timeout`.
fn branch_pull(ask: &BranchAsk, path_env: Option<&str>, timeout: std::time::Duration) -> Option<Link> {
    let branch = match &ask.branch {
        Some(b) => b.clone(),
        None => forge::branch(&ask.folder)?,
    };
    // `gh pr view ""` would be the folder's own: never asked for a name that isn't one.
    if branch.trim().is_empty() || branch.contains(char::is_whitespace) {
        return None;
    }
    let (tool, mut args): (&str, Vec<String>) = if ask.gitlab {
        ("glab", ["mr", "view", &branch, "--output", "json"].map(String::from).to_vec())
    } else {
        ("gh", ["pr", "view", &branch, "--json", "url"].map(String::from).to_vec())
    };
    // Without a repo named, the folder's: where a worktree since removed was, the folder above
    // it that's still there (of the same repo, most likely); its branch named, so it doesn't
    // matter which it has checked out.
    let cwd = match &ask.repo {
        Some(r) => {
            args.extend(["-R".into(), r.clone()]);
            None
        }
        None => Some(forge::still_there(&ask.folder)?),
    };
    let cwd = cwd.as_deref();
    let out = yh_core::git::Cli::new(tool, path_env).for_forge().run(&args, cwd, timeout, &[]);
    let v: serde_json::Value = serde_json::from_str(&out.stdout).ok()?;
    Link::find(v["url"].as_str().or(v["web_url"].as_str())?).into_iter().next()
}

/// How many lookups run at once: each is a `gh`/`glab` process with its pipes, and hundreds at
/// once ran out of file descriptors ("Too many open files"), so PRs showed as not found.
const LOOKUPS_AT_ONCE: usize = 8;

/// Each link looked up, in their order, and why some couldn't be (the first such reason).
/// GitHub's in a few batched GraphQL queries (`GitHubClient::look_up`: one `gh pr view` each
/// spent the hourly GraphQL allowance in minutes with a hundred PRs polled every 15 s);
/// GitLab's one `glab` each, a few at once. A PR `previous` saw merged isn't asked again
/// (merged is final), and one whose query failed as a whole (offline, the rate limit) stays
/// as `previous` had it. A worked-on PR in a GitHub stack brings the stack's other PRs, merged
/// layers too. `open` is the workspace's open PRs: a stack's place where the lookup has none
/// (the mock file).
pub fn look_up(links: Vec<(Link, bool)>, path_env: Option<String>, open: &[PullRequest], previous: &[ThreadPull]) -> (Vec<ThreadPull>, Option<String>) {
    let one = |link: &Link| forge::look_up(link, path_env.as_deref());
    if forge::mock_pulls().is_some() {
        return (look_up_with(links, open, one), None);
    }
    let client = yh_core::github::GitHubClient::new(path_env.as_deref());
    look_up_batched(links, open, previous, |l| client.look_up(l), |m| client.stack_members(m), one)
}

/// `look_up` with GitHub's batched lookup, its stacks' lookup and one PR's lookup (GitLab's)
/// given.
fn look_up_batched(
    links: Vec<(Link, bool)>,
    open: &[PullRequest],
    previous: &[ThreadPull],
    github: impl Fn(&[Link]) -> Vec<yh_core::github::Looked>,
    stacks: impl Fn(&[Link]) -> Vec<Result<Vec<PullRequest>, String>>,
    one: impl Fn(&Link) -> Result<PullRequest, String> + Sync,
) -> (Vec<ThreadPull>, Option<String>) {
    use std::collections::{HashMap, HashSet};
    use yh_core::github::Looked;
    let known: HashMap<String, &PullRequest> = previous.iter().filter_map(|t| t.pull.as_ref().ok().map(|p| (t.link.id(), p))).collect();
    let mut results: Vec<Option<Result<PullRequest, String>>> = vec![None; links.len()];
    let (mut ask, mut each) = (vec![], vec![]);
    for (i, (link, _)) in links.iter().enumerate() {
        match known.get(&link.id()) {
            Some(p) if p.state == "merged" => results[i] = Some(Ok((*p).clone())),
            _ if link.gitlab => each.push(i),
            _ => ask.push(i),
        }
    }
    let mut error = None;
    let stale = |link: &Link, why: String, error: &mut Option<String>| {
        error.get_or_insert(why.clone());
        known.get(&link.id()).map(|p| Ok((*p).clone())).unwrap_or(Err(why))
    };
    if !ask.is_empty() {
        let asked: Vec<Link> = ask.iter().map(|i| links[*i].0.clone()).collect();
        for (i, looked) in ask.iter().zip(github(&asked)) {
            results[*i] = Some(match looked {
                Looked::Found(p) => Ok(p),
                Looked::Missing(why) => Err(why),
                Looked::Failed(why) => stale(&links[*i].0, why, &mut error),
            });
        }
    }
    let answers = yh_core::workspace::par_map(&each, LOOKUPS_AT_ONCE, |i| one(&links[*i].0));
    for (i, r) in each.iter().zip(answers) {
        results[*i] = Some(r);
    }
    let mut found: Vec<ThreadPull> = links
        .into_iter()
        .zip(results)
        .map(|((link, worked), r)| ThreadPull { link, worked, pull: r.unwrap_or_else(|| Err("not looked up".into())) })
        .collect();
    // The rest of each worked-on PR's GitHub stack, asked of one of its PRs (an open one when
    // there is: what's merged may have been kept from before). A stack whose every layer was
    // merged before, as many as it has now, isn't asked again (merged is final); one with an
    // open PR, or more layers than were known, is.
    let earlier = |key: &str| -> Vec<PullRequest> {
        previous.iter().filter_map(|t| t.pull.as_ref().ok()).filter(|p| stack_of(p).as_deref() == Some(key)).cloned().collect()
    };
    // Each stack: a PR to ask by, its largest size seen, whether any of its PRs is open.
    let mut by_stack: Vec<(String, Link, u64, bool)> = vec![];
    for t in found.iter().filter(|t| t.worked && !t.link.gitlab) {
        let Ok(p) = &t.pull else { continue };
        let (Some(key), Some(place)) = (stack_of(p), p.stack) else { continue };
        let open = p.state != "merged";
        match by_stack.iter_mut().find(|s| s.0 == key) {
            Some(s) => {
                s.2 = s.2.max(place.size);
                if open && !s.3 {
                    (s.1, s.3) = (t.link.clone(), true);
                }
            }
            None => by_stack.push((key, t.link.clone(), place.size, open)),
        }
    }
    let seen: HashSet<String> = by_stack.iter().map(|s| s.0.clone()).collect();
    // What GitHub said of the stacks now, and what's kept from before where it couldn't say.
    let (mut fresh, mut kept): (Vec<PullRequest>, Vec<PullRequest>) = (vec![], vec![]);
    let mut members: Vec<(Link, String)> = vec![];
    for (key, link, size, open) in by_stack {
        let known = earlier(&key);
        let size = size.max(known.iter().filter_map(|p| p.stack.map(|s| s.size)).max().unwrap_or(0));
        // A stack whose size isn't known (0), or of which nothing is known, is asked.
        if !open && size > 0 && known.len() as u64 >= size && known.iter().all(|p| p.state == "merged") {
            fresh.extend(known);
        } else {
            members.push((link, key));
        }
    }
    if !members.is_empty() {
        let asked: Vec<Link> = members.iter().map(|(l, _)| l.clone()).collect();
        for ((_, key), answer) in members.iter().zip(stacks(&asked)) {
            match answer {
                Ok(layers) => fresh.extend(layers),
                Err(why) => {
                    error.get_or_insert(why);
                    // What was known of it, so a stack doesn't fall apart while GitHub can't answer.
                    kept.extend(earlier(key));
                }
            }
        }
    }
    for (p, is_fresh) in fresh.into_iter().map(|p| (p, true)).chain(kept.into_iter().map(|p| (p, false))) {
        if !stack_of(&p).is_some_and(|k| seen.contains(&k)) {
            continue;
        }
        match found.iter_mut().find(|t| t.link.id() == p.id()) {
            // Mentioned earlier, or kept as `previous` had it (a merged layer, its stack's size
            // since grown): a layer of a stack worked on, as GitHub tells it now. What was kept
            // from before never stands over what this lookup found.
            Some(t) => {
                t.worked = true;
                if is_fresh {
                    t.pull = Ok(p);
                }
            }
            None => found.push(ThreadPull { link: p.link.clone(), worked: true, pull: Ok(p) }),
        }
    }
    (with_open_stacks(found, open), error)
}

/// `look_up` with how one PR is looked up given (tests count how many run at once).
fn look_up_with(links: Vec<(Link, bool)>, open: &[PullRequest], one: impl Fn(&Link) -> Result<PullRequest, String> + Sync) -> Vec<ThreadPull> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results: Vec<std::sync::Mutex<Option<Result<PullRequest, String>>>> = links.iter().map(|_| std::sync::Mutex::new(None)).collect();
    std::thread::scope(|scope| {
        for _ in 0..LOOKUPS_AT_ONCE.min(links.len()) {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some((link, _)) = links.get(i) else { break };
                *results[i].lock().unwrap() = Some(one(link));
            });
        }
    });
    let found: Vec<ThreadPull> = links
        .into_iter()
        .zip(results)
        .map(|((link, worked), r)| ThreadPull { link, worked, pull: r.into_inner().unwrap_or_else(|e| e.into_inner()).unwrap_or_else(|| Err("not looked up".into())) })
        .collect();
    with_open_stacks(found, open)
}

/// PRs with their place in a GitHub stack from the workspace's open PRs where the lookup had
/// none, and a worked-on PR in a stack bringing the rest of its open stack, so its card shows
/// the stack whole (it said "3 PRs" over one, "into" the PR below it rather than the trunk).
fn with_open_stacks(mut found: Vec<ThreadPull>, open: &[PullRequest]) -> Vec<ThreadPull> {
    for t in &mut found {
        if let Ok(p) = &mut t.pull {
            if p.stack.is_none() {
                p.stack = open.iter().find(|o| o.id() == p.id()).and_then(|o| o.stack);
            }
        }
    }
    let stacks: Vec<String> = found.iter().filter(|t| t.worked).filter_map(|t| t.pull.as_ref().ok().and_then(stack_of)).collect();
    for o in open {
        if !stack_of(o).is_some_and(|k| stacks.contains(&k)) {
            continue;
        }
        match found.iter_mut().find(|t| t.link.id() == o.link.id()) {
            // Only mentioned earlier: its stack is worked on, so it's in the stack's card.
            Some(t) => t.worked = true,
            None => found.push(ThreadPull { link: o.link.clone(), worked: true, pull: Ok(o.clone()) }),
        }
    }
    found
}

/// Which GitHub stack a PR is in: its host, repo and the stack's number (a GitHub Enterprise
/// server's stack #42 isn't github.com's).
fn stack_of(p: &PullRequest) -> Option<String> {
    p.stack.map(|s| format!("{}/{}#{}", p.link.host, p.link.path.to_lowercase(), s.number))
}

// MARK: The PRs tab's list

/// One line of the PRs tab: a card's header, a PR, a layer of an unsubmitted stack, a
/// section's title. Cards are drawn in slices, one per line, so the list (GPUI's `list`) lays
/// out and draws only the lines that show, however many PRs there are.
#[derive(Clone, Debug, PartialEq)]
pub enum PullLine {
    /// A section's title and how many it holds; folded, its card isn't listed. `foldable`: not
    /// while filtering, which shows every match.
    Section { title: &'static str, count: usize, folded: bool, foldable: bool },
    /// A stack's header: "Stack #7", "25 of 28 open · into main"; folded, its rows aren't listed.
    Stack { title: String, detail: String, folded: bool },
    /// A PR, with its row of the stack's tree and the tree's lanes when it's in a stack.
    Pull { pull: ThreadPull, graph: Option<(yh_core::stacks::GraphRow, usize)>, divider: bool },
    /// A `gh stack` stack not on GitHub yet: its header, then its branches bottom first.
    /// `foldable`: not while filtering, as sections.
    LocalStack { repo: String, trunk: String, folded: bool, foldable: bool },
    LocalLayer { branch: String, number: Option<u64>, index: usize, count: usize },
    /// The filter matched nothing: what was typed.
    NoMatch(String),
}

impl PullLine {
    /// A section's or a card's header, which folds what's under it.
    pub fn folds(&self) -> bool {
        matches!(self, PullLine::Section { foldable: true, .. } | PullLine::Stack { .. } | PullLine::LocalStack { foldable: true, .. })
    }
}

/// A line and its part of a card: the card's first line draws its top edge and rounded
/// corners, the last its bottom ones; a card's first line or a section after another block
/// keeps the gap between blocks above it. `id` says which line it is, whatever it shows now
/// (the same PR, stack or section across look-ups), unique among the lines.
#[derive(Clone, Debug, PartialEq)]
pub struct PanelLine {
    pub line: PullLine,
    pub card: Option<CardPart>,
    pub gap_above: bool,
    pub id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CardPart {
    pub first: bool,
    pub last: bool,
    /// An unsubmitted stack's card, edged in dashes.
    pub dashed: bool,
    /// A stack's card: a little room under its last row, for the tree's end.
    pub tail: bool,
}

impl CardPart {
    /// The corners a row's hover takes (top, bottom) in a card of `radius` with `tail` room
    /// under a stack's last row, so it stays inside the card's rounded edge (drawing is clipped
    /// to rectangles, not rounded corners): the inner radius at the card's edge; above the
    /// tail, a smaller one, which touches the card's curve from inside.
    pub fn hover_corners(self, radius: f32, tail: f32) -> (f32, f32) {
        let inner = radius - 1.;
        let bottom = match (self.last, self.tail) {
            (false, _) => 0.,
            (true, false) => inner,
            (true, true) => (inner - tail).max(0.),
        };
        (if self.first { inner } else { 0. }, bottom)
    }
}

/// What the PRs tab's user chose for a thread: the sections and stacks folded (by their
/// line's id; kept with the thread) and what's typed in the filter.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PanelOptions {
    pub folded: std::collections::HashSet<String>,
    pub filter: String,
}

impl PanelOptions {
    pub fn filtering(&self) -> bool {
        !self.filter.trim().is_empty()
    }
}

/// The words a filter looks for, lowercased: what's typed, whatever its spaces.
pub fn filter_words(filter: &str) -> Vec<String> {
    filter.to_lowercase().split_whitespace().map(str::to_string).collect()
}

/// Each PR's `search_text`, by its link: made once per look-up, aside, so typing in the filter
/// only compares.
pub fn search_texts(found: &ThreadPulls) -> std::collections::HashMap<String, String> {
    found.pulls.iter().map(|t| (t.link.url.clone(), search_text(t))).collect()
}

/// Whether the thread asked you for a review of a PR (someone else's).
fn asks_you(p: &PullRequest) -> bool {
    p.review_requested_from_me && !p.is_mine
}

/// What a PR is found by in the filter, lowercased: its title, number, repo, branches and
/// author, and the words its row shows (draft, merged, conflicts, checks fail…), so "fail"
/// finds the ones whose checks failed.
pub fn search_text(t: &ThreadPull) -> String {
    let mut words = vec![format!("#{}", t.link.number), t.link.path.clone()];
    match &t.pull {
        Ok(p) => {
            words.extend([p.title.clone(), p.head.clone(), p.base.clone(), p.author.clone().unwrap_or_default()]);
            words.push(match p.state.as_str() {
                "merged" => "merged".into(),
                "closed" => "closed".into(),
                _ if p.draft => "open draft".into(),
                _ => "open".into(),
            });
            words.extend(
                [
                    p.auto_merge.then_some("auto-merge"),
                    p.in_merge_queue.then_some("in merge queue"),
                    asks_you(p).then_some("review requested from you"),
                    match p.merge_status.as_deref() {
                        Some("DIRTY") => Some("conflicts"),
                        Some("BEHIND") => Some("behind base"),
                        Some("BLOCKED") => Some("blocked"),
                        _ => None,
                    },
                    match p.review.as_str() {
                        "approved" => Some("approved"),
                        "changesRequested" => Some("changes requested"),
                        "required" => Some("review required"),
                        _ => None,
                    },
                    match p.checks.as_str() {
                        "passing" => Some("checks pass"),
                        "failing" => Some("checks fail failing"),
                        "pending" => Some("checks running pending"),
                        _ => None,
                    },
                ]
                .into_iter()
                .flatten()
                .map(str::to_string),
            );
            if let Some(s) = p.stack {
                words.push(format!("stack #{}", s.number));
            }
        }
        Err(why) => words.push(why.clone()),
    }
    words.join(" \u{1}").to_lowercase()
}

/// Whether every word typed is in `text` (`search_text`'s).
fn matches_words(text: &str, words: &[String]) -> bool {
    words.iter().all(|w| text.contains(w.as_str()))
}

/// The PRs tab's lines for a thread's PRs, as `panel_lines_with` lists them unfolded and
/// unfiltered.
#[cfg(test)]
pub fn panel_lines(found: &ThreadPulls) -> (Vec<PanelLine>, usize) {
    panel_lines_with(found, &PanelOptions::default())
}

/// The PRs tab's lines for a thread's PRs: its open stacks (a GitHub stack still going keeps
/// its merged layers), those asking for your review first, then the newest; unsubmitted
/// stacks; its other open PRs in one card, in that order too; then Couldn't Look Up, Merged
/// and Closed (newest first) and Mentioned, as sections. Folded sections and stacks show only
/// their title. Filtering lists the matches flat, by section (Open first), unfoldable. With
/// how many are open (all of them, whatever the filter).
pub fn panel_lines_with(found: &ThreadPulls, options: &PanelOptions) -> (Vec<PanelLine>, usize) {
    panel_lines_searching(found, options, None)
}

/// `panel_lines_with`, its filter comparing `search` (`search_texts`, made with the look-up)
/// when given.
pub fn panel_lines_searching(found: &ThreadPulls, options: &PanelOptions, search: Option<&std::collections::HashMap<String, String>>) -> (Vec<PanelLine>, usize) {
    use std::collections::HashSet;
    use yh_core::stacks::{Lanes, PullRequestStack, StackGraph};
    let worked: Vec<&ThreadPull> = found.pulls.iter().filter(|p| p.worked).collect();
    let known: Vec<&PullRequest> = worked.iter().filter_map(|p| p.pull.as_ref().ok()).collect();
    let open_count = known.iter().filter(|p| p.is_open()).count();
    let when = |p: &ThreadPull| p.pull.as_ref().ok().and_then(|p| p.merged_at.clone().or(p.updated_at.clone())).unwrap_or_default();
    let by_number = |list: &mut Vec<&ThreadPull>| list.sort_by_key(|p| std::cmp::Reverse(p.link.number));

    let mut lines: Vec<PanelLine> = vec![];
    // A block (a card, or a section's title) after another keeps the gap between them.
    let card = |lines: &mut Vec<PanelLine>, items: Vec<(PullLine, String)>, dashed: bool, tail: bool| {
        let n = items.len();
        let gap = !lines.is_empty();
        for (i, (line, id)) in items.into_iter().enumerate() {
            lines.push(PanelLine { line, card: Some(CardPart { first: i == 0, last: i + 1 == n, dashed, tail: tail && n > 1 }), gap_above: gap && i == 0, id });
        }
    };
    let filtering = options.filtering();
    // A section's title; whether its card follows (not when folded).
    let section = |lines: &mut Vec<PanelLine>, title: &'static str, count: usize| -> bool {
        let gap = !lines.is_empty();
        let id = format!("section {title}");
        let folded = !filtering && options.folded.contains(&id);
        lines.push(PanelLine { line: PullLine::Section { title, count, folded, foldable: !filtering }, card: None, gap_above: gap, id });
        !folded
    };
    // A PR's line is the PR's, in a stack or not (each PR is on one line).
    let pull_id = |link: &Link| format!("pull {}", link.id());
    let row = |p: &ThreadPull, divider: bool| (PullLine::Pull { pull: p.clone(), graph: None, divider }, pull_id(&p.link));
    let rows = |list: &[&ThreadPull]| list.iter().enumerate().map(|(i, p)| row(p, i > 0)).collect::<Vec<_>>();
    // Asking for your review first, then the newest (the highest number): an order that
    // stays put as PRs change.
    let first = |asks: bool, newest: u64| (!asks, std::cmp::Reverse(newest));

    if filtering {
        let words = filter_words(&options.filter);
        let hit = |t: &&ThreadPull| match search.and_then(|s| s.get(&t.link.url)) {
            Some(text) => matches_words(text, &words),
            None => matches_words(&search_text(t), &words),
        };
        let mut open_hits: Vec<&ThreadPull> = worked.iter().copied().filter(|t| t.pull.as_ref().is_ok_and(|p| p.is_open())).filter(hit).collect();
        open_hits.sort_by_key(|t| t.pull.as_ref().map(|p| first(asks_you(p), p.link.number)).unwrap_or(first(false, 0)));
        let mut done_hits: Vec<&ThreadPull> = worked.iter().copied().filter(|t| t.pull.as_ref().is_ok_and(|p| !p.is_open())).filter(hit).collect();
        done_hits.sort_by_key(|p| (std::cmp::Reverse(when(p)), std::cmp::Reverse(p.link.number)));
        let mut unknown_hits: Vec<&ThreadPull> = worked.iter().copied().filter(|t| t.pull.is_err()).filter(hit).collect();
        by_number(&mut unknown_hits);
        let mut mentioned_hits: Vec<&ThreadPull> = found.pulls.iter().filter(|p| !p.worked).filter(hit).collect();
        by_number(&mut mentioned_hits);
        if !open_hits.is_empty() && section(&mut lines, "Open", open_hits.len()) {
            card(&mut lines, rows(&open_hits), false, false);
        }
        for (repo, local) in &found.local {
            let count = local.layers.len();
            let layers: Vec<(usize, &yh_core::github::StackLayer)> = local.layers.iter().enumerate().filter(|(_, l)| matches_words(&l.branch.to_lowercase(), &words)).collect();
            if layers.is_empty() {
                continue;
            }
            let key = format!("{repo} {} {}", local.trunk, local.layers.first().map_or("", |l| l.branch.as_str()));
            let mut items = vec![(PullLine::LocalStack { repo: repo.clone(), trunk: local.trunk.clone(), folded: false, foldable: false }, format!("local {key}"))];
            items.extend(layers.into_iter().map(|(index, l)| (PullLine::LocalLayer { branch: l.branch.clone(), number: l.pull_request_number, index, count }, format!("layer {repo} {} {}", local.trunk, l.branch))));
            card(&mut lines, items, true, true);
        }
        for (title, list) in [(COULDNT_LOOK_UP, unknown_hits), ("Merged and Closed", done_hits), ("Mentioned", mentioned_hits)] {
            if !list.is_empty() && section(&mut lines, title, list.len()) {
                card(&mut lines, rows(&list), false, false);
            }
        }
        if lines.is_empty() {
            lines.push(PanelLine { line: PullLine::NoMatch(options.filter.trim().to_string()), card: None, gap_above: false, id: "no match".into() });
        }
        return (unique_ids(lines), open_count);
    }

    // A GitHub stack still going keeps its merged layers with it.
    let live: HashSet<String> = known.iter().filter(|p| p.is_open()).filter_map(|p| stack_of(p)).collect();
    let in_live = |p: &PullRequest| stack_of(p).is_some_and(|k| live.contains(&k));
    let open: Vec<PullRequest> = known.iter().filter(|p| p.is_open() || in_live(p)).map(|p| (*p).clone()).collect();
    let mut done: Vec<&ThreadPull> = worked.iter().copied().filter(|t| t.pull.as_ref().is_ok_and(|p| !p.is_open() && !in_live(p))).collect();
    // Newest first (then by number), whatever order the thread came across them in.
    done.sort_by_key(|p| (std::cmp::Reverse(when(p)), std::cmp::Reverse(p.link.number)));
    let mut unknown: Vec<&ThreadPull> = worked.iter().copied().filter(|t| t.pull.is_err()).collect();
    by_number(&mut unknown);
    let mut mentioned: Vec<&ThreadPull> = found.pulls.iter().filter(|p| !p.worked).collect();
    by_number(&mut mentioned);

    // Stacks of more than one repo say whose they are (two repos' stack #7).
    let repos: HashSet<String> = open.iter().map(|p| format!("{}/{}", p.link.host, p.link.path.to_lowercase())).collect();
    let several_repos = repos.len() > 1;
    let mut stacks: Vec<PullRequestStack> = PullRequestStack::build(&open);
    stacks.sort_by_cached_key(|s| {
        let all = s.all();
        first(all.iter().any(|p| asks_you(p)), all.iter().map(|p| p.link.number).max().unwrap_or(0))
    });
    let (stacks, singles): (Vec<PullRequestStack>, Vec<PullRequestStack>) = stacks.into_iter().partition(|s| s.is_stacked() || s.number().is_some());
    for stack in stacks {
        let all = stack.all();
        let open = all.iter().filter(|p| p.is_open()).count();
        let root = &stack.pull_request;
        let count = stack_count(all.len(), open, stack.pull_request.stack.map(|s| s.size as usize), root.link.gitlab);
        let count = if several_repos { format!("{} · {count}", root.link.path.rsplit('/').next().unwrap_or(&root.link.path)) } else { count };
        // GitHub's stack by its number in its repo (its bottom layers merge and stay); a
        // stack of branches by the PR at its bottom.
        let id = match stack.number() {
            Some(n) => format!("stack {}/{}#{n}", root.link.host, root.link.path.to_lowercase()),
            None => format!("stack on {}", root.link.id()),
        };
        let folded = options.folded.contains(&id);
        let mut items = vec![(
            PullLine::Stack { title: stack.number().map_or_else(|| "Stack".to_string(), |n| format!("Stack #{n}")), detail: format!("{count} · into {}", root.base), folded },
            id,
        )];
        if !folded {
            let graph = StackGraph::layout(&stack, Lanes::Compact);
            let lanes = graph.lane_count;
            for g in graph.rows {
                let pull = ThreadPull { link: g.pull_request.link.clone(), worked: true, pull: Ok(g.pull_request.clone()) };
                let id = pull_id(&pull.link);
                items.push((PullLine::Pull { pull, graph: Some((g, lanes)), divider: false }, id));
            }
        }
        card(&mut lines, items, false, true);
    }
    for (repo, local) in &found.local {
        let count = local.layers.len();
        // By its repo, trunk and bottom branch: a branch is in one stack of its repo.
        let key = format!("{repo} {} {}", local.trunk, local.layers.first().map_or("", |l| l.branch.as_str()));
        let id = format!("local {key}");
        let folded = options.folded.contains(&id);
        let mut items = vec![(PullLine::LocalStack { repo: repo.clone(), trunk: local.trunk.clone(), folded, foldable: true }, id)];
        if !folded {
            items.extend(local.layers.iter().enumerate().map(|(index, l)| {
                (PullLine::LocalLayer { branch: l.branch.clone(), number: l.pull_request_number, index, count }, format!("layer {repo} {} {}", local.trunk, l.branch))
            }));
        }
        card(&mut lines, items, true, true);
    }
    // The open PRs on their own, together in one card.
    if !singles.is_empty() {
        let items = singles
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let p = &s.pull_request;
                (PullLine::Pull { pull: ThreadPull { link: p.link.clone(), worked: true, pull: Ok(p.clone()) }, graph: None, divider: i > 0 }, pull_id(&p.link))
            })
            .collect();
        card(&mut lines, items, false, false);
    }
    // Worked-on PRs it couldn't look up: neither open nor done, so a section of their own.
    for (title, list) in [(COULDNT_LOOK_UP, unknown), ("Merged and Closed", done), ("Mentioned", mentioned)] {
        if !list.is_empty() && section(&mut lines, title, list.len()) {
            card(&mut lines, rows(&list), false, false);
        }
    }
    (unique_ids(lines), open_count)
}

/// Each line's id made unique whatever comes (two repos' folders of one name with the same
/// unsubmitted stack): a repeat gets its count.
fn unique_ids(mut lines: Vec<PanelLine>) -> Vec<PanelLine> {
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for l in &mut lines {
        let n = seen.entry(l.id.clone()).or_insert(0);
        *n += 1;
        if *n > 1 {
            l.id = format!("{} ({n})", l.id);
        }
    }
    lines
}

/// The lines the keyboard stops on in the PRs tab: PRs and the headers that fold. The one
/// `step` lines from `at` (an id), stopping at either end. Without `at` among them, it steps
/// in from the end it goes away from: ↓ to the first, ↑ to the last, and a step as long as
/// Home's or End's to that end.
pub fn step_stop(lines: &[PanelLine], at: Option<&str>, step: isize) -> Option<usize> {
    let stops: Vec<usize> = lines.iter().enumerate().filter(|(_, l)| matches!(l.line, PullLine::Pull { .. }) || l.line.folds()).map(|(i, _)| i).collect();
    let last = stops.len().checked_sub(1)?;
    let here = at.and_then(|id| stops.iter().position(|i| lines[*i].id == id));
    let from = match here {
        Some(h) => h as isize,
        None if step < 0 => stops.len() as isize,
        None => -1,
    };
    Some(stops[from.saturating_add(step).clamp(0, last as isize) as usize])
}

/// A PR's row as VoiceOver reads it: its title, number, state, then what stands in its way
/// and where it goes. "Fix login, PR 12 in api, open, draft, conflicts, checks fail, approved,
/// feature/login into main".
pub fn spoken(t: &ThreadPull) -> String {
    let noun = if t.link.gitlab { "MR" } else { "PR" };
    let repo = t.link.path.rsplit('/').next().unwrap_or(&t.link.path);
    let Ok(p) = &t.pull else {
        return format!("{noun} {} in {repo}, couldn't look it up", t.link.number);
    };
    let mut parts = vec![];
    if !p.title.trim().is_empty() {
        parts.push(p.title.trim().to_string());
    }
    parts.push(format!("{noun} {} in {repo}", t.link.number));
    parts.push(match p.state.as_str() {
        "merged" => "merged".into(),
        "closed" => "closed".into(),
        _ => "open".into(),
    });
    if p.is_open() {
        let facts = [
            p.draft.then_some("draft"),
            p.in_merge_queue.then_some("in merge queue"),
            (p.auto_merge && !p.in_merge_queue).then_some("auto-merge on"),
            asks_you(p).then_some("review requested from you"),
            match p.merge_status.as_deref() {
                Some("DIRTY") => Some("conflicts"),
                Some("BEHIND") => Some("behind base"),
                Some("BLOCKED") => Some("blocked"),
                _ => None,
            },
            match p.checks.as_str() {
                "passing" => Some("checks pass"),
                "failing" => Some("checks fail"),
                "pending" => Some("checks running"),
                _ => None,
            },
            match p.review.as_str() {
                "approved" => Some("approved"),
                "changesRequested" => Some("changes requested"),
                "required" => Some("review required"),
                _ => None,
            },
        ];
        parts.extend(facts.into_iter().flatten().map(str::to_string));
    }
    if let Some(s) = p.stack {
        parts.push(format!("layer {} of {} in stack {}", s.position, s.size, s.number));
    }
    if !p.head.trim().is_empty() && !p.base.trim().is_empty() {
        parts.push(format!("{} into {}", p.head.trim(), p.base.trim()));
    }
    parts.join(", ")
}

/// Why the last look-up couldn't ask, in a few words for the header (the whole of it goes in
/// its tooltip): "offline", "rate limited", "signed out".
pub fn short_error(error: &str) -> &'static str {
    let e = error.to_lowercase();
    if e.contains("rate limit") {
        "rate limited"
    } else if e.contains("auth login") || e.contains("signed in") || e.contains("not logged") {
        "signed out"
    } else if e.contains("connect") || e.contains("network") || e.contains("resolve host") || e.contains("timed out") || e.contains("didn't respond") || e.contains("offline") {
        "offline"
    } else {
        "couldn't check"
    }
}

const COULDNT_LOOK_UP: &str = "Couldn't Look Up";

/// Whether text has right-to-left letters (Hebrew, Arabic and their neighbours): GPUI wraps
/// such a title a visual run at a time, so its second line comes out first.
pub fn has_rtl(text: &str) -> bool {
    text.chars().any(|c| matches!(c as u32, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF | 0x10800..=0x10FFF | 0x1E800..=0x1EFFF))
}

/// A stack's count for its header: how many PRs (GitHub's size for it, never fewer than it
/// shows), how many open when some aren't, and how many it can't show (GitHub said more than
/// came).
pub fn stack_count(shown: usize, open: usize, size: Option<usize>, gitlab: bool) -> String {
    let size = size.unwrap_or(shown).max(shown);
    let noun = |n: usize| match (n, gitlab) {
        (1, false) => "1 PR".to_string(),
        (1, true) => "1 MR".to_string(),
        (n, false) => format!("{n} PRs"),
        (n, true) => format!("{n} MRs"),
    };
    let count = if open == shown { noun(size) } else { format!("{open} of {size} open") };
    match size - shown {
        0 => count,
        missing => format!("{count} · {missing} not shown"),
    }
}

/// The header's count: open PRs the thread worked on; with none, the ones that came up.
pub fn count_label(found: &ThreadPulls, open: usize) -> String {
    let mentioned = found.pulls.iter().filter(|p| !p.worked).count();
    match (open, mentioned) {
        (0, 0) => "None open".into(),
        (0, m) => format!("{m} mentioned"),
        (n, _) => format!("{n} open"),
    }
}

/// Where the line that was at `old_ix` is among `new` lines, so the list keeps showing it
/// when a look-up moves lines around (the project's first scan puts the thread's own branches'
/// PRs first); the nearest line still there above it when it's gone.
pub fn place_of(old: &[PanelLine], old_ix: usize, new: &[PanelLine]) -> Option<usize> {
    let at: std::collections::HashMap<&str, usize> = new.iter().enumerate().map(|(i, l)| (l.id.as_str(), i)).collect();
    old.get(..=old_ix.min(old.len().checked_sub(1)?))?.iter().rev().find_map(|l| at.get(l.id.as_str()).copied())
}

/// How the PRs tab's list changes to show new lines.
#[derive(Clone, Debug, PartialEq)]
pub enum ListChange {
    /// The same lines.
    None,
    /// Another thread's, or lines after none: from the top.
    Reset(usize),
    /// Lines `range` replaced by `count` new ones; then, unless it was at the very top, the
    /// line that was on top goes back on top: its place now, and whether it's that line still
    /// (keeping how far into it the list was) or the nearest one above it that's left.
    Splice { range: std::ops::Range<usize>, count: usize, top: Option<(usize, bool)> },
}

/// What the PRs tab shows: the lines, how many PRs are open, and the thread and look-up they
/// came from. The list (GPUI's) follows it through `show`'s `ListChange`s.
#[derive(Default)]
pub struct PanelState {
    pub lines: std::rc::Rc<Vec<PanelLine>>,
    pub open: usize,
    shown: Option<(String, u64)>,
}

impl PanelState {
    /// Whether it shows that thread's lines of that revision (a look-up, a fold, the filter).
    pub fn shows(&self, thread: &str, rev: u64) -> bool {
        self.shown.as_ref().is_some_and(|(t, r)| t == thread && *r == rev)
    }

    /// Whether it shows lines (of any thread).
    pub fn has_lines(&self) -> bool {
        self.shown.is_some()
    }

    /// Nothing to list (still looking, or no PRs): forgets the lines, so the next ones start
    /// over. Whether there were any, for the list to be emptied too.
    pub fn clear(&mut self) -> bool {
        let had = self.shown.is_some();
        *self = PanelState::default();
        had
    }

    /// A thread's lines of revision `rev`. `top` is the list's line on top, and whether it's
    /// at the very top of the list (then it stays there, with what's new above).
    pub fn show(&mut self, thread: &str, rev: u64, lines: std::rc::Rc<Vec<PanelLine>>, open: usize, top: (usize, bool)) -> ListChange {
        let change = if self.shown.as_ref().is_none_or(|(t, _)| t != thread) {
            ListChange::Reset(lines.len())
        } else if lines == self.lines {
            ListChange::None
        } else {
            let (range, count) = changed_range(&self.lines, &lines);
            let place = if top.1 { None } else { place_of(&self.lines, top.0, &lines) };
            let top = place.map(|ix| (ix, self.lines.get(top.0).map(|l| &l.id) == lines.get(ix).map(|l| &l.id)));
            ListChange::Splice { range, count, top }
        };
        (self.lines, self.open, self.shown) = (lines, open, Some((thread.to_string(), rev)));
        change
    }
}

/// The threads whose PRs are being looked up, and those asked for again meanwhile: looked up
/// once more when the running look-up ends, so what changed during it (a merge, a push) shows.
#[derive(Default)]
pub struct Lookups {
    running: std::collections::HashSet<String>,
    again: std::collections::HashSet<String>,
}

impl Lookups {
    /// Whether to look the thread's PRs up now: not while a look-up of them runs; then, when
    /// `again` (asked for: Refresh, Claude touching PRs, a turn's end, the project's scan in;
    /// not the 15-second poll), once more when it ends.
    pub fn start(&mut self, thread: &str, again: bool) -> bool {
        if self.running.insert(thread.to_string()) {
            return true;
        }
        if again {
            self.again.insert(thread.to_string());
        }
        false
    }

    /// The thread's look-up ended: whether to look again (asked for while it ran).
    pub fn finish(&mut self, thread: &str) -> bool {
        self.running.remove(thread);
        self.again.remove(thread)
    }

    pub fn is_running(&self, thread: &str) -> bool {
        self.running.contains(thread)
    }
}

/// The lines a new look-up changed: the old range they replace and how many new ones take its
/// place (the lines before and after it are the same), so the list keeps its place in the rest.
pub fn changed_range(old: &[PanelLine], new: &[PanelLine]) -> (std::ops::Range<usize>, usize) {
    let before = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let after = old[before..].iter().rev().zip(new[before..].iter().rev()).take_while(|(a, b)| a == b).count();
    (before..old.len() - after, new.len() - before - after)
}

/// What the PRs tab lists, in a line, for `YH_PR_PANEL_LOG`.
pub fn panel_summary(found: &ThreadPulls, lines: &[PanelLine]) -> String {
    let mut open = vec![];
    let (mut done, mut mentioned) = (vec![], vec![]);
    let mut section = "";
    for l in lines {
        match &l.line {
            PullLine::Section { title, .. } => section = title,
            PullLine::Pull { pull, .. } if pull.pull.is_ok() => {
                let p = pull.pull.as_ref().ok();
                let name = format!("#{}{}", pull.link.number, p.and_then(|p| p.stack).map(|s| format!(" (stack {} {}/{})", s.number, s.position, s.size)).unwrap_or_default());
                match section {
                    "" | "Open" => open.push(name),
                    "Merged and Closed" => done.push(name),
                    _ => mentioned.push(name),
                }
            }
            _ => {}
        }
    }
    let local: Vec<String> = found.local.iter().map(|(r, s)| format!("{r}: {}", s.layers.iter().map(|l| l.branch.clone()).collect::<Vec<_>>().join(" ← "))).collect();
    let failed: Vec<String> = found.pulls.iter().filter_map(|p| p.pull.as_ref().err().map(|e| format!("#{}: {}", p.link.number, e.lines().next().unwrap_or("")))).collect();
    format!("{} lines; open [{}] local [{}] done [{}] mentioned [{}] not found [{}]", lines.len(), open.join(", "), local.join(", "), done.join(", "), mentioned.join(", "), failed.join(", "))
}

// MARK: Claude touching PRs

/// Whether a command changes PRs: merging, opening, pushing to one (its state is about to
/// change).
fn activity() -> &'static (flume::Sender<String>, flume::Receiver<String>) {
    static CHANNEL: std::sync::OnceLock<(flume::Sender<String>, flume::Receiver<String>)> = std::sync::OnceLock::new();
    CHANNEL.get_or_init(flume::unbounded)
}

/// Threads whose `claude` just touched PRs, as they come: the right sidebar looks their PRs up
/// again 3 and 12 seconds later.
pub fn activity_feed() -> flume::Receiver<String> {
    activity().1.clone()
}

/// From the thread's event handling, when a batch of tool results had a `Bash` call (the
/// thread's own, or a sub-agent's: its work is the thread's) that touched PRs and didn't fail
/// (`ThreadRun`'s `Outcome::pulls`): sends the thread to `activity_feed`.
pub fn note_activity(thread_id: &str) {
    if std::env::var("YH_PR_PANEL_LOG").is_ok() {
        eprintln!("PRS activity in {thread_id}");
    }
    let _ = activity().0.send(thread_id.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;
    use yh_core::forge::{touches_pull_requests, StackPlace};
    use yh_core::git::{Forge, GitRemote};

    fn pr(n: u64, head: &str, base: &str, state: &str) -> PullRequest {
        let remote = GitRemote::new("github.com", "acme/api", Some(Forge::GitHub));
        let mut p = PullRequest::new(Link::to(&remote, n, None), head, base);
        p.state = state.into();
        p.updated_at = Some(format!("2026-12-{:02}T00:00:00Z", 1 + n % 28));
        p
    }

    fn found(p: PullRequest, worked: bool) -> ThreadPull {
        ThreadPull { link: p.link.clone(), worked, pull: Ok(p) }
    }

    /// `found`, where a `found` of the test's own hides it.
    fn found_pull(p: PullRequest, worked: bool) -> ThreadPull {
        found(p, worked)
    }

    /// Cards are whole: each starts with `first`, ends with `last`, nothing else between;
    /// sections stand outside them; every block but the first keeps the gap above it.
    fn check_cards(lines: &[PanelLine]) {
        let mut inside = false;
        for (i, l) in lines.iter().enumerate() {
            match l.card {
                Some(c) => {
                    assert_eq!(c.first, !inside, "line {i}: a card starts only after the last one ended");
                    assert_eq!(l.gap_above, c.first && i > 0, "line {i}");
                    inside = !c.last;
                }
                None => {
                    assert!(!inside, "line {i}: a section inside a card");
                    assert_eq!(l.gap_above, i > 0);
                }
            }
        }
        assert!(!inside, "the last card ends");
    }

    #[test]
    fn hundreds_of_prs_and_a_tall_stack_make_whole_cards() {
        let mut pulls: Vec<ThreadPull> = (1..=200).map(|n| found(pr(n, &format!("feature/{n}"), "main", "open"), true)).collect();
        for i in 1..=28u64 {
            let mut p = pr(1000 + i, &format!("stack/{i}"), &if i == 1 { "main".into() } else { format!("stack/{}", i - 1) }, if i <= 3 { "merged" } else { "open" });
            p.stack = Some(StackPlace { number: 7, size: 28, position: i });
            pulls.push(found(p, true));
        }
        pulls.extend((1..=40).map(|n| found(pr(2000 + n, &format!("fix/{n}"), "main", if n % 3 == 0 { "closed" } else { "merged" }), true)));
        pulls.push(ThreadPull { link: pr(9999, "x", "main", "open").link, worked: true, pull: Err("not found".into()) });
        pulls.extend((1..=30).map(|n| found(pr(3000 + n, &format!("other/{n}"), "main", "open"), false)));
        let local = LocalStack { number: None, trunk: "main".into(), layers: (1..=6).map(|i| yh_core::github::StackLayer { branch: format!("local/{i}"), pull_request_number: None }).collect() };
        let (lines, open) = panel_lines(&ThreadPulls { pulls, local: vec![("api".into(), local)], error: None });
        check_cards(&lines);
        assert_eq!(open, 200 + 25);
        // The stack's header and 28 rows, the local stack's header and 6 layers, one card of
        // 200, a section and the one it couldn't look up, a section and 40, a section and 30.
        assert_eq!(lines.len(), 29 + 7 + 200 + 2 + 41 + 31);
        assert!(matches!(lines[0].line, PullLine::Stack { .. }));
        assert!(matches!(lines[29].line, PullLine::LocalStack { .. }));
        let singles = &lines[36..236];
        assert!(singles[0].card.is_some_and(|c| c.first) && singles[199].card.is_some_and(|c| c.last));
        assert!(singles[1..199].iter().all(|l| l.card.is_some_and(|c| !c.first && !c.last)));
        // Newest first.
        assert!(matches!(&singles[0].line, PullLine::Pull { pull, divider: false, .. } if pull.link.number == 200));
        assert!(matches!(&singles[199].line, PullLine::Pull { pull, divider: true, .. } if pull.link.number == 1));
        let stack: Vec<&PanelLine> = lines.iter().filter(|l| matches!(&l.line, PullLine::Pull { graph: Some(_), .. })).collect();
        assert_eq!(stack.len(), 28);
        assert!(matches!(&stack[0].line, PullLine::Pull { graph: Some((g, 1)), .. } if g.layer == 1));
        assert!(stack.iter().all(|l| l.card.is_some_and(|c| c.tail && !c.first)));
        assert!(matches!(&lines.iter().find(|l| matches!(l.line, PullLine::Stack { .. })).unwrap().line, PullLine::Stack { detail, .. } if detail == "25 of 28 open · into main"));
        let sections: Vec<&str> = lines.iter().filter_map(|l| if let PullLine::Section { title, .. } = l.line { Some(title) } else { None }).collect();
        assert_eq!(sections, ["Couldn't Look Up", "Merged and Closed", "Mentioned"]);
        let summary = panel_summary(&ThreadPulls::default(), &lines);
        assert!(summary.starts_with(&format!("{} lines; open [#1001 (stack 7 1/28), #1002", lines.len())), "{summary}");
    }

    #[test]
    fn a_new_look_up_changes_only_its_lines() {
        let pulls = |n: u64, merged: Option<u64>| ThreadPulls {
            pulls: (1..=n).map(|i| found(pr(i, &format!("f/{i}"), "main", if Some(i) == merged { "merged" } else { "open" }), true)).collect(),
            local: vec![],
            error: None,
        };
        let (a, _) = panel_lines(&pulls(50, None));
        assert_eq!(changed_range(&a, &a), (50..50, 0));
        // Newest first: #20 is line 30. Merged, its line leaves the open ones, a section and a
        // card come at the end.
        let (b, _) = panel_lines(&pulls(50, Some(20)));
        let (range, count) = changed_range(&a, &b);
        assert_eq!(range.start, 30);
        assert_eq!(range.end, 50);
        assert_eq!(count, b.len() - 30);
        // A newer one: on top, and the old top line (no longer the card's first).
        let (c, _) = panel_lines(&pulls(51, None));
        assert_eq!(changed_range(&a, &c), (0..1, 2));
        assert_eq!(changed_range(&c, &a), (0..2, 1));
        // #20's checks now pass: that line only, the ones after it kept.
        let mut pulls = pulls(50, None);
        if let Ok(p) = &mut pulls.pulls[19].pull {
            p.checks = "passing".into();
        }
        let (d, _) = panel_lines(&pulls);
        assert_eq!(changed_range(&a, &d), (30..31, 1));
    }

    #[test]
    fn the_line_on_top_is_found_after_a_reorder() {
        // PRs asking for your review come first: asked of #2 and #1, they move up.
        let lines = |numbers: &[u64], asking: &[u64]| {
            let pulls = numbers
                .iter()
                .map(|n| {
                    let mut p = pr(*n, &format!("f/{n}"), "main", "open");
                    p.review_requested_from_me = asking.contains(n);
                    found(p, true)
                })
                .collect();
            panel_lines(&ThreadPulls { pulls, local: vec![], error: None }).0
        };
        let (a, b) = (lines(&[1, 2, 3, 4, 5, 6], &[]), lines(&[1, 2, 3, 4, 5, 6], &[1, 2]));
        assert_eq!(numbers(&b), [2, 1, 6, 5, 4, 3]);
        assert_eq!(place_of(&a, 2, &b), Some(4), "#4");
        assert_eq!(place_of(&a, 0, &b), Some(2), "#6");
        // #2 gone: the line above it stands in.
        let c = lines(&[1, 3, 4], &[]);
        assert_eq!(place_of(&a, 4, &c), Some(1));
        assert_eq!(place_of(&a, 99, &c), Some(2));
        assert_eq!(place_of(&[], 0, &c), None);
    }

    /// Many links are all looked up, never more than `LOOKUPS_AT_ONCE` at a time (yet several
    /// at once), and come back in their order.
    #[test]
    fn looks_up_many_a_few_at_a_time_in_order() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (now, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let links: Vec<(Link, bool)> = (1..=60).rev().map(|n| (pr(n, "x", "main", "open").link, n % 2 == 0)).collect();
        let found = look_up_with(links, &[], |link| {
            let running = now.fetch_add(1, Ordering::SeqCst) + 1;
            most.fetch_max(running, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(5));
            now.fetch_sub(1, Ordering::SeqCst);
            let mut p = pr(link.number, &format!("f/{}", link.number), "main", "open");
            p.title = format!("PR {}", link.number);
            Ok(p)
        });
        let most = most.load(Ordering::SeqCst);
        assert!((2..=LOOKUPS_AT_ONCE).contains(&most), "{most} at once");
        assert_eq!(found.iter().map(|p| p.link.number).collect::<Vec<_>>(), (1..=60).rev().collect::<Vec<_>>());
        assert!(found.iter().all(|p| p.pull.as_ref().is_ok_and(|pr| pr.title == format!("PR {}", p.link.number))));
        assert!(found.iter().all(|p| p.worked == (p.link.number % 2 == 0)));
    }

    fn in_repo(repo: &str, n: u64, head: &str, base: &str) -> PullRequest {
        let remote = GitRemote::new("github.com", &format!("acme/{repo}"), Some(Forge::GitHub));
        let mut p = PullRequest::new(Link::to(&remote, n, None), head, base);
        p.state = "open".into();
        p
    }

    /// Two stacks of branches, two GitHub stacks of one number in two repos, and unsubmitted
    /// stacks of two repos' folders of one name: every line's id is its own, and a stack's
    /// header lower down is found again as itself, not as the first stack's.
    #[test]
    fn every_line_has_its_own_id() {
        let gh = |repo: &str, n: u64, at: u64| {
            let mut p = in_repo(repo, n, &format!("g{n}"), if at == 1 { "main" } else { "x" });
            p.stack = Some(StackPlace { number: 4, size: 2, position: at });
            p
        };
        let pulls = vec![
            in_repo("api", 1, "a1", "main"),
            in_repo("api", 2, "a2", "a1"),
            in_repo("api", 3, "b1", "main"),
            in_repo("api", 4, "b2", "b1"),
            gh("api", 10, 1),
            gh("api", 11, 2),
            gh("web", 10, 1),
            gh("web", 11, 2),
        ];
        let layer = |b: &str| yh_core::github::StackLayer { branch: b.into(), pull_request_number: None };
        let local = |b: &str| LocalStack { number: None, trunk: "main".into(), layers: vec![layer(b), layer(&format!("{b}-2"))] };
        let found = ThreadPulls {
            pulls: pulls.into_iter().map(|p| found(p, true)).collect(),
            local: vec![("app".into(), local("l")), ("app".into(), local("l"))],
            error: None,
        };
        let (lines, _) = panel_lines(&found);
        let ids: std::collections::HashSet<&str> = lines.iter().map(|l| l.id.as_str()).collect();
        assert_eq!(ids.len(), lines.len(), "{:#?}", lines.iter().map(|l| &l.id).collect::<Vec<_>>());
        let headers: Vec<usize> = lines.iter().enumerate().filter(|(_, l)| matches!(l.line, PullLine::Stack { .. })).map(|(i, _)| i).collect();
        assert_eq!(headers.len(), 4);
        for h in headers {
            assert_eq!(place_of(&lines, h, &lines), Some(h));
        }
        // Two repos' unsubmitted stacks of the same branches, listed the other way round next
        // time: each layer is found again as its own repo's.
        let two = |repos: [&str; 2]| panel_lines(&ThreadPulls { pulls: vec![], local: repos.iter().map(|r| (r.to_string(), local("l"))).collect(), error: None }).0;
        let (a, b) = (two(["app", "web"]), two(["web", "app"]));
        let at = |lines: &[PanelLine], repo: &str| lines.iter().position(|l| matches!(&l.line, PullLine::LocalStack { repo: r, .. } if r == repo)).unwrap();
        for repo in ["app", "web"] {
            assert_eq!(place_of(&a, at(&a, repo) + 1, &b), Some(at(&b, repo) + 1), "{repo}'s first layer");
        }
    }

    /// A PR that comes into a stack (the project's scan says where it sits) is still the same
    /// line, so the list keeps it on top.
    #[test]
    fn a_pr_joining_a_stack_keeps_its_line() {
        let alone = in_repo("api", 7, "x", "main");
        let mut stacked = alone.clone();
        stacked.stack = Some(StackPlace { number: 3, size: 2, position: 1 });
        let other = |n: u64| found(in_repo("api", n, &format!("o{n}"), "main"), true);
        let (before, _) = panel_lines(&ThreadPulls { pulls: vec![other(1), found(alone, true), other(2)], local: vec![], error: None });
        let (after, _) = panel_lines(&ThreadPulls { pulls: vec![other(1), found(stacked, true), other(2)], local: vec![], error: None });
        // Before, #7 on top of the one card; after, in its stack's card, first, under its header.
        assert!(matches!(&before[0].line, PullLine::Pull { pull, graph: None, .. } if pull.link.number == 7));
        assert!(matches!(&after[1].line, PullLine::Pull { graph: Some(_), .. }), "{:?}", after.iter().map(|l| &l.id).collect::<Vec<_>>());
        assert_eq!(place_of(&before, 0, &after), Some(1));
    }

    fn some(n: u64) -> std::rc::Rc<Vec<PanelLine>> {
        std::rc::Rc::new(panel_lines(&ThreadPulls { pulls: (1..=n).map(|i| found(pr(i, &format!("f/{i}"), "main", "open"), true)).collect(), local: vec![], error: None }).0)
    }

    /// A thread that has no PRs for a while (still looking, or none) forgets the last lines:
    /// its next ones start over at the top, not spliced into the old ones.
    #[test]
    fn lines_after_none_start_over() {
        let mut panel = PanelState::default();
        let t = 1;
        assert_eq!(panel.show("a", t, some(5), 5, (0, true)), ListChange::Reset(5));
        assert_eq!(panel.show("a", t, some(5), 5, (3, false)), ListChange::None);
        assert!(panel.clear());
        assert!(!panel.has_lines() && panel.lines.is_empty() && panel.open == 0);
        assert!(!panel.clear());
        assert_eq!(panel.show("a", t, some(6), 6, (3, false)), ListChange::Reset(6));
        assert_eq!(panel.show("b", t, some(6), 6, (3, false)), ListChange::Reset(6));
    }

    /// At the very top, PRs that come above stay in view; scrolled down, the line on top stays.
    #[test]
    fn new_prs_above_keep_the_top_or_the_line_on_top() {
        let t = 1;
        let lines = |order: &[u64]| std::rc::Rc::new(panel_lines(&ThreadPulls { pulls: order.iter().map(|n| found(pr(*n, &format!("f/{n}"), "main", "open"), true)).collect(), local: vec![], error: None }).0);
        let mut panel = PanelState::default();
        panel.show("a", t, lines(&[1, 2, 3, 4]), 4, (0, true));
        // Newest first: #4 is no longer the card's first line: it and the two new ones above it.
        assert_eq!(panel.show("a", t, lines(&[8, 9, 1, 2, 3, 4]), 6, (0, true)), ListChange::Splice { range: 0..1, count: 3, top: None });
        // Scrolled to #3: it stays on top, one line further down.
        assert_eq!(panel.show("a", t, lines(&[7, 8, 9, 1, 2, 3, 4]), 7, (3, false)), ListChange::Splice { range: 2..2, count: 1, top: Some((4, true)) });
    }

    /// A refresh asked for while a look-up runs runs once more after it; the 15-second poll
    /// doesn't pile up.
    #[test]
    fn a_refresh_asked_for_meanwhile_runs_after() {
        let mut lookups = Lookups::default();
        assert!(lookups.start("a", true));
        assert!(lookups.is_running("a"));
        assert!(!lookups.start("a", false));
        assert!(!lookups.finish("a"), "the poll alone doesn't look again");
        assert!(lookups.start("a", false));
        assert!(!lookups.start("a", true));
        assert!(!lookups.start("a", true));
        assert!(lookups.start("b", true), "another thread's runs alongside");
        assert!(lookups.finish("a"), "asked for meanwhile: once more");
        assert!(!lookups.is_running("a"));
        assert!(!lookups.finish("a"));
    }

    /// The last row of a stack's card (room under it) hovers inside the card's rounded bottom.
    #[test]
    fn hover_keeps_inside_the_cards_corners() {
        let part = |first, last, tail| CardPart { first, last, dashed: false, tail };
        assert_eq!(part(true, true, false).hover_corners(12., 3.), (11., 11.));
        assert_eq!(part(false, true, true).hover_corners(12., 3.), (0., 8.));
        assert_eq!(part(false, false, true).hover_corners(12., 3.), (0., 0.));
        assert_eq!(part(true, false, false).hover_corners(12., 3.), (11., 0.));
    }

    #[test]
    fn one_pr_is_one_card_of_one() {
        let (lines, open) = panel_lines(&ThreadPulls { pulls: vec![found(pr(1, "a", "main", "open"), true)], local: vec![], error: None });
        assert_eq!(open, 1);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].card, Some(CardPart { first: true, last: true, dashed: false, tail: false }));
        assert!(!lines[0].gap_above);
        assert!(matches!(&lines[0].line, PullLine::Pull { graph: None, divider: false, .. }));
    }

    #[test]
    fn forked_stacks_keep_their_lanes() {
        let edges = [("a", "main"), ("b", "a"), ("c", "b"), ("d", "a"), ("e", "d"), ("f", "c"), ("g", "c")];
        let pulls = edges.iter().enumerate().map(|(i, (h, b))| found(pr(i as u64 + 1, h, b, "open"), true)).collect();
        let (lines, _) = panel_lines(&ThreadPulls { pulls, local: vec![], error: None });
        check_cards(&lines);
        assert_eq!(lines.len(), 8);
        let lanes: Vec<usize> = lines.iter().filter_map(|l| if let PullLine::Pull { graph: Some((_, n)), .. } = &l.line { Some(*n) } else { None }).collect();
        assert_eq!(lanes.len(), 7);
        assert!(lanes.iter().all(|n| *n == lanes[0] && *n >= 2));
    }

    /// `gh pr view 103` (looked at) and `gh pr checkout 104` (worked on) after `cd app`: the
    /// PRs of app's repo, not the thread folder's. Many `gh stack submit`s ask for the branch's
    /// PR once.
    #[test]
    fn bare_numbers_resolve_against_the_folder_the_command_ran_in() {
        let dir = std::env::temp_dir().join(format!("yh-pulls-cd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (sub, url) in [("", "https://github.com/acme/top.git"), ("app", "git@github.com:acme/app.git")] {
            let d = dir.join(sub);
            std::fs::create_dir_all(&d).unwrap();
            let git = |args: &[&str]| assert!(std::process::Command::new("git").args(args).current_dir(&d).output().unwrap().status.success());
            git(&["init", "-q"]);
            git(&["remote", "add", "origin", url]);
        }
        let tool = |i: usize, command: &str| {
            let mut e = EntryData::new(format!("t{i}"), Kind::Tool, "");
            e.tool_name = Some("Bash".into());
            e.tool_input = Some(serde_json::json!({ "command": command }).to_string());
            e.tool_result = Some(String::new());
            e
        };
        let rows: Vec<EntryData> = ["gh pr view 100", "cd app && gh pr view 103", "gh pr checkout 104", "gh pr merge 105 --repo acme/other", "gh stack submit", "gh stack submit", "gh stack submit"]
            .iter()
            .enumerate()
            .map(|(i, c)| tool(i, c))
            .collect();
        let asked = std::sync::atomic::AtomicUsize::new(0);
        let links = links_in(&rows, &dir, &[], (&[], &[]), |ask| {
            asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            assert!(ask.folder.ends_with("app") && ask.branch.is_none());
            Link::parse("https://github.com/acme/app/pull/200")
        })
        .all;
        let ids: Vec<(String, bool)> = links.iter().map(|(l, w)| (l.id(), *w)).collect();
        assert_eq!(
            ids,
            [
                ("github.com/acme/app#104".to_string(), true),
                ("github.com/acme/other#105".to_string(), true),
                ("github.com/acme/app#200".to_string(), true),
                ("github.com/acme/top#100".to_string(), false),
                ("github.com/acme/app#103".to_string(), false),
            ]
        );
        assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 1, "the branch's PR asked for once");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A worktree removed since a call ran in it: what the call named there is still found, the
    /// number through the repo it was in (the folder above it, still there), a named branch
    /// asked there; and what was found through a folder is what the record keeps.
    #[test]
    fn a_removed_worktree_keeps_what_was_named_in_it() {
        let dir = std::env::temp_dir().join(format!("yh-pulls-gone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| assert!(std::process::Command::new("git").args(args).current_dir(&dir).output().unwrap().status.success());
        git(&["init", "-q"]);
        git(&["remote", "add", "origin", "https://github.com/acme/top.git"]);
        let tool = |i: usize, command: &str| {
            let mut e = EntryData::new(format!("t{i}"), Kind::Tool, "");
            e.tool_name = Some("Bash".into());
            e.tool_input = Some(serde_json::json!({ "command": command }).to_string());
            e.tool_result = Some(String::new());
            e
        };
        let rows = vec![
            tool(0, "cd .claude/worktrees/agent-1 && gh pr merge 12 --squash"),
            tool(1, "gh pr view feat-x"),
            tool(2, "gh pr view https://github.com/acme/top/pull/5"),
            tool(3, "for pr in 13 14; do gh pr merge $pr; done"),
        ];
        let asked = std::cell::RefCell::new(vec![]);
        let found = links_in(&rows, &dir, &[], (&["https://github.com/acme/top/pull/14".into()], &[]), |ask| {
            asked.borrow_mut().push(ask.folder.clone());
            Link::parse("https://github.com/acme/top/pull/30")
        });
        let ids: Vec<(String, bool)> = found.all.iter().map(|(l, w)| (l.id(), *w)).collect();
        assert_eq!(
            ids,
            [
                ("github.com/acme/top#14".to_string(), true),
                ("github.com/acme/top#12".to_string(), true),
                ("github.com/acme/top#13".to_string(), true),
                ("github.com/acme/top#30".to_string(), false),
                ("github.com/acme/top#5".to_string(), false),
            ]
        );
        assert_eq!(*asked.borrow(), [dir.join(".claude/worktrees/agent-1")]);
        let (worked, mentioned) = to_save(&found.resolved, (&["https://github.com/acme/top/pull/14".into()], &[]));
        assert_eq!(worked, ["https://github.com/acme/top/pull/12", "https://github.com/acme/top/pull/13"]);
        assert_eq!(mentioned, ["https://github.com/acme/top/pull/30"]);
        // A branch named in it is asked of the folder above, still there.
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("gh"), "#!/bin/sh\npwd -P > \"$(dirname \"$0\")/ran-in\"\necho '{\"url\": \"https://github.com/acme/top/pull/31\"}'\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("gh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!("{}:/usr/bin:/bin", bin.display());
        let gone = BranchAsk { folder: dir.join(".claude/worktrees/agent-1"), branch: Some("feat-x".into()), repo: None, gitlab: false };
        let got = branch_pull(&gone, Some(&path), std::time::Duration::from_secs(10));
        assert_eq!(got.map(|l| l.url).as_deref(), Some("https://github.com/acme/top/pull/31"));
        let ran_in = std::fs::read_to_string(bin.join("ran-in")).unwrap();
        assert_eq!(Path::new(ran_in.trim()), dir.canonicalize().unwrap());
        // Its own branch can't be told once it's gone.
        assert_eq!(branch_pull(&BranchAsk { branch: None, ..gone }, Some(&path), std::time::Duration::from_secs(10)), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A branch's own PR (`gh pr merge --auto`, `gh pr create`) is looked up from what the
    /// folder has checked out at the time of the look, which may be another branch by then:
    /// shown, never kept. What the call printed (`pull request owner/repo#20`) is kept. A
    /// folder gone inside another repo (a clone in a clone) names nothing of that repo.
    #[test]
    fn only_what_a_call_named_is_kept() {
        let dir = std::env::temp_dir().join(format!("yh-pulls-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| assert!(std::process::Command::new("git").args(args).current_dir(&dir).output().unwrap().status.success());
        git(&["init", "-q"]);
        git(&["remote", "add", "origin", "https://github.com/acme/b.git"]);
        let tool = |i: usize, command: &str, result: &str| {
            let mut e = EntryData::new(format!("t{i}"), Kind::Tool, "");
            e.tool_name = Some("Bash".into());
            e.tool_input = Some(serde_json::json!({ "command": command }).to_string());
            e.tool_result = Some(result.into());
            e
        };
        let rows = vec![
            tool(0, "gh pr merge --auto --squash", ""),
            tool(1, "URL=$(gh pr create --fill) && gh pr merge \"$URL\" --auto", "✓ Pull request acme/b#20 will be automatically merged via squash when all requirements are met"),
            tool(2, "cd vendor/a && gh pr merge 7 --squash", ""),
        ];
        let found = links_in(&rows, &dir, &[], (&[], &[]), |_| Link::parse("https://github.com/acme/b/pull/21"));
        let ids: Vec<(String, bool)> = found.all.iter().map(|(l, w)| (l.id(), *w)).collect();
        assert_eq!(ids, [("github.com/acme/b#21".to_string(), true), ("github.com/acme/b#20".to_string(), true)]);
        let (worked, mentioned) = to_save(&found.resolved, (&[], &[]));
        assert_eq!((worked, mentioned), (vec!["https://github.com/acme/b/pull/20".to_string()], vec![]));

        // What gh printed is on its folder's origin's host (an Enterprise one), or the host the
        // call named; with no origin known it's nothing, never github.com's.
        let ghe = dir.join("ghe");
        let bare = dir.join("bare");
        for (folder, origin) in [(&ghe, Some("git@ghe.corp:corp/api.git")), (&bare, None)] {
            std::fs::create_dir_all(folder).unwrap();
            assert!(std::process::Command::new("git").args(["init", "-q"]).current_dir(folder).status().unwrap().success());
            if let Some(o) = origin {
                assert!(std::process::Command::new("git").args(["remote", "add", "origin", o]).current_dir(folder).status().unwrap().success());
            }
        }
        let rows = vec![
            tool(0, "cd ghe && gh pr merge 12", "✓ Merged pull request corp/api#12 (x)"),
            tool(1, "cd ../bare && gh pr merge 13", "✓ Merged pull request corp/api#13 (x)"),
            tool(2, "gh pr merge 14 -R ghe.corp/corp/api", "✓ Merged pull request corp/api#14 (x)"),
            tool(3, "cd ../ghe && gh pr view 15 && gh pr edit 16 --add-label x", "✓ Merged pull request corp/api#17 too"),
        ];
        let found = links_in(&rows, &dir, &[], (&[], &[]), |_| None);
        let (worked, _) = to_save(&found.resolved, (&[], &[]));
        assert_eq!(worked, ["https://ghe.corp/corp/api/pull/12", "https://ghe.corp/corp/api/pull/14", "https://ghe.corp/corp/api/pull/16"]);

        // The branch's own PR of a worktree since removed, made by `URL=$(gh pr create)` with
        // nothing printed of it: shown while it's looked up, never kept (the loss accepted).
        let rows = vec![tool(0, "git worktree add .claude/worktrees/x -b feat-x && cd .claude/worktrees/x && URL=$(gh pr create --fill) && gh pr merge \"$URL\" --auto", "")];
        let found = links_in(&rows, &dir, &[], (&[], &[]), |_| Link::parse("https://github.com/acme/b/pull/22"));
        assert_eq!(found.all.len(), 1);
        assert_eq!(found.resolved, vec![]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Saving: worked-on links once, mentioned ones only when not worked on or kept already.
    #[test]
    fn keeps_only_new_links() {
        let l = |n: u64| Link::parse(&format!("https://github.com/o/r/pull/{n}")).unwrap();
        let resolved = vec![(l(1), true), (l(2), false), (l(1), true), (l(3), false), (l(3), true), (l(4), false), (l(5), true)];
        let saved: (&[String], &[String]) = (&["https://github.com/o/r/pull/5".to_string()], &["https://github.com/o/r/pull/4".to_string()]);
        let (worked, mentioned) = to_save(&resolved, saved);
        assert_eq!(worked, ["https://github.com/o/r/pull/1", "https://github.com/o/r/pull/3"]);
        assert_eq!(mentioned, ["https://github.com/o/r/pull/2"]);
    }

    /// GitHub's PRs go in batches; one merged last time isn't asked again; a failed query
    /// keeps what was known (and says why), a missing PR is an error; a worked-on PR in a
    /// GitHub stack brings its other layers, merged ones too.
    #[test]
    fn batched_look_up_keeps_what_it_knew() {
        use yh_core::github::Looked;
        let stacked = |n: u64, state: &str| {
            let mut p = pr(n, &format!("s/{n}"), "main", state);
            p.stack = Some(StackPlace { number: 9, size: 4, position: n - 10 });
            p
        };
        let previous = vec![found(pr(1, "a", "main", "merged"), true), found(pr(2, "b", "main", "open"), true)];
        let links: Vec<(Link, bool)> = [1, 2, 3, 4, 12].iter().map(|n| (pr(*n, "x", "main", "open").link, true)).collect();
        let asked = std::cell::RefCell::new(vec![]);
        let (found, error) = look_up_batched(
            links,
            &[],
            &previous,
            |links| {
                asked.borrow_mut().extend(links.iter().map(|l| l.number));
                links
                    .iter()
                    .map(|l| match l.number {
                        2 => Looked::Failed("GitHub's rate limit: trying again later.".into()),
                        3 => Looked::Missing("no such PR".into()),
                        12 => Looked::Found(stacked(12, "open")),
                        n => Looked::Found(pr(n, "x", "main", "open")),
                    })
                    .collect()
            },
            |members| {
                assert_eq!(members.iter().map(|l| l.number).collect::<Vec<_>>(), [12]);
                vec![Ok((11..=14).map(|n| stacked(n, if n == 11 { "merged" } else { "open" })).collect())]
            },
            |_| unreachable!("no GitLab links"),
        );
        assert_eq!(*asked.borrow(), [2, 3, 4, 12], "merged #1 not asked again");
        let state = |n: u64| found.iter().find(|t| t.link.number == n).map(|t| t.pull.clone().map(|p| p.state));
        assert_eq!(state(1), Some(Ok("merged".into())));
        assert_eq!(state(2), Some(Ok("open".into())), "the failed query kept #2 as it was");
        assert_eq!(state(3), Some(Err("no such PR".into())));
        assert_eq!(state(11), Some(Ok("merged".into())), "the stack's merged layer");
        assert_eq!(found.len(), 5 + 3);
        assert_eq!(error.as_deref(), Some("GitHub's rate limit: trying again later."));
    }

    /// A GitHub Enterprise stack #42 still open doesn't keep github.com's all-merged stack
    /// #42 among the open ones.
    #[test]
    fn stacks_of_two_hosts_with_one_number_stay_apart() {
        let on = |host: &str, n: u64, state: &str, at: u64| {
            let remote = GitRemote::new(host, "acme/api", Some(Forge::GitHub));
            let mut p = PullRequest::new(Link::to(&remote, n, None), &format!("{host}-{n}"), "main");
            p.state = state.into();
            p.stack = Some(StackPlace { number: 42, size: 2, position: at });
            found(p, true)
        };
        let pulls = vec![on("github.com", 1, "merged", 1), on("github.com", 2, "merged", 2), on("ghe.acme.corp", 7, "open", 1), on("ghe.acme.corp", 8, "open", 2)];
        let (lines, open) = panel_lines(&ThreadPulls { pulls, local: vec![], error: None });
        assert_eq!(open, 2);
        let headers: Vec<&String> = lines.iter().filter_map(|l| if let PullLine::Stack { detail, .. } = &l.line { Some(detail) } else { None }).collect();
        assert_eq!(headers, ["2 PRs · into main"]);
        assert!(lines.iter().any(|l| matches!(l.line, PullLine::Section { title: "Merged and Closed", .. })));
    }

    /// "1 PR", never fewer than it shows, and the layers GitHub has that didn't come.
    #[test]
    fn stack_counts_say_what_shows() {
        assert_eq!(stack_count(1, 1, None, false), "1 PR");
        assert_eq!(stack_count(1, 1, None, true), "1 MR");
        assert_eq!(stack_count(4, 4, Some(2), false), "4 PRs", "a stale size smaller than the rows");
        assert_eq!(stack_count(5, 5, Some(8), false), "8 PRs · 3 not shown");
        assert_eq!(stack_count(26, 23, Some(26), false), "23 of 26 open");
        assert_eq!(stack_count(3, 1, Some(5), false), "1 of 5 open · 2 not shown");
    }

    /// Stacks of two repos say whose they are; one repo's don't.
    #[test]
    fn stacks_of_two_repos_name_their_repo() {
        let gh = |repo: &str, n: u64, at: u64| {
            let mut p = in_repo(repo, n, &format!("{repo}{n}"), "main");
            p.stack = Some(StackPlace { number: 7, size: 2, position: at });
            found(p, true)
        };
        let (lines, _) = panel_lines(&ThreadPulls { pulls: vec![gh("api", 1, 1), gh("api", 2, 2), gh("web", 1, 1), gh("web", 2, 2)], local: vec![], error: None });
        let details: Vec<&String> = lines.iter().filter_map(|l| if let PullLine::Stack { detail, .. } = &l.line { Some(detail) } else { None }).collect();
        assert_eq!(details, ["api · 2 PRs · into main", "web · 2 PRs · into main"]);
    }

    /// Worked-on PRs it couldn't look up have a section of their own, before Merged and Closed.
    #[test]
    fn prs_it_couldnt_look_up_have_their_own_section() {
        let failed = ThreadPull { link: pr(404, "x", "main", "open").link, worked: true, pull: Err("Could not resolve".into()) };
        let (lines, _) = panel_lines(&ThreadPulls { pulls: vec![found(pr(1, "a", "main", "merged"), true), failed], local: vec![], error: None });
        check_cards(&lines);
        let order: Vec<String> = lines.iter().map(|l| match &l.line {
            PullLine::Section { title, .. } => title.to_string(),
            PullLine::Pull { pull, .. } => format!("#{}", pull.link.number),
            _ => String::new(),
        }).collect();
        assert_eq!(order, ["Couldn't Look Up", "#404", "Merged and Closed", "#1"]);
    }

    /// The header counts open PRs it worked on; with none, the ones that came up.
    #[test]
    fn the_header_counts_mentioned_prs_when_none_are_worked_on() {
        let mentioned = ThreadPulls { pulls: (1..=10).map(|n| found(pr(n, "m", "main", "open"), false)).collect(), local: vec![], error: None };
        let (_, open) = panel_lines(&mentioned);
        assert_eq!(count_label(&mentioned, open), "10 mentioned");
        assert_eq!(count_label(&ThreadPulls::default(), 0), "None open");
        let worked = ThreadPulls { pulls: vec![found(pr(1, "a", "main", "open"), true)], local: vec![], error: None };
        assert_eq!(count_label(&worked, panel_lines(&worked).1), "1 open");
    }

    #[test]
    fn knows_right_to_left_titles() {
        assert!(has_rtl("إصلاح مشكلة تسجيل الدخول"));
        assert!(has_rtl("תיקון באג"));
        assert!(!has_rtl("Fix the login 修正 ✨ 2\u{fe0f}\u{20e3}"));
    }

    #[test]
    fn knows_commands_that_touch_pull_requests() {
        assert!(touches_pull_requests(r#"{"command":"gh pr merge 12 --squash"}"#));
        assert!(touches_pull_requests(r#"{"command":"git push -u origin feature"}"#));
        assert!(touches_pull_requests(r#"{"command":"glab mr create"}"#));
        assert!(!touches_pull_requests(r#"{"command":"git status"}"#));
        assert!(!touches_pull_requests("not json"));
    }
    /// `glab mr view 12` in a self-hosted GitLab (no "gitlab" in its host) is a GitLab MR; a
    /// branch's PR is asked of `-R`'s repo; `gh` that hangs is given up on.
    #[test]
    fn named_repos_and_hosts_hold() {
        let dir = std::env::temp_dir().join(format!("yh-pulls-glab-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| assert!(std::process::Command::new("git").args(args).current_dir(&dir).output().unwrap().status.success());
        git(&["init", "-q"]);
        git(&["remote", "add", "origin", "https://git.acme.com/g/r.git"]);
        let tool = |i: usize, command: &str| {
            let mut e = EntryData::new(format!("t{i}"), Kind::Tool, "");
            e.tool_name = Some("Bash".into());
            e.tool_input = Some(serde_json::json!({ "command": command }).to_string());
            e.tool_result = Some(String::new());
            e
        };
        let rows = vec![tool(0, "glab mr merge -s 12"), tool(1, "gh pr merge feature-x -R acme/other")];
        let asked = std::cell::RefCell::new(vec![]);
        let links = links_in(&rows, &dir, &[], (&[], &[]), |ask| {
            asked.borrow_mut().push((ask.branch.clone(), ask.repo.clone()));
            None
        })
        .all;
        assert_eq!(links.len(), 1);
        assert!(links[0].0.gitlab);
        assert_eq!(links[0].0.url, "https://git.acme.com/g/r/-/merge_requests/12");
        assert_eq!(*asked.borrow(), [(Some("feature-x".to_string()), Some("acme/other".to_string()))]);
        // A `gh` that never answers.
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("gh"), "#!/bin/sh\nexec sleep 20\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("gh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!("{}:/usr/bin:/bin", bin.display());
        let start = std::time::Instant::now();
        let ask = |folder: &Path, repo: Option<&str>, gitlab: bool| BranchAsk { folder: folder.into(), branch: Some("feature-x".into()), repo: repo.map(str::to_string), gitlab };
        assert_eq!(branch_pull(&ask(&dir, None, false), Some(&path), std::time::Duration::from_millis(500)), None);
        assert!(start.elapsed() < std::time::Duration::from_secs(5), "gave up after {:?}", start.elapsed());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A layer of a stack the thread works on that it had only mentioned before is in the
    /// stack's card, not left under Mentioned (the card said "1 not shown").
    #[test]
    fn a_mentioned_layer_of_a_worked_stack_is_in_its_card() {
        use yh_core::github::Looked;
        let stacked = |n: u64| {
            let mut p = pr(n, &format!("s/{n}"), if n == 11 { "main".into() } else { format!("s/{}", n - 1) }.as_str(), "open");
            p.stack = Some(StackPlace { number: 9, size: 2, position: n - 10 });
            p
        };
        let links: Vec<(Link, bool)> = vec![(stacked(11).link, false), (stacked(12).link, true)];
        let (found, _) = look_up_batched(links, &[], &[], |l| l.iter().map(|l| Looked::Found(stacked(l.number))).collect(), |m| m.iter().map(|_| Ok(vec![stacked(11), stacked(12)])).collect(), |_| unreachable!());
        assert!(found.iter().all(|t| t.worked), "{:?}", found.iter().map(|t| (t.link.number, t.worked)).collect::<Vec<_>>());
        let (lines, _) = panel_lines(&ThreadPulls { pulls: found, local: vec![], error: None });
        let headers: Vec<&String> = lines.iter().filter_map(|l| if let PullLine::Stack { detail, .. } = &l.line { Some(detail) } else { None }).collect();
        assert_eq!(headers, ["2 PRs · into main"]);
        assert!(!lines.iter().any(|l| matches!(l.line, PullLine::Section { title: "Mentioned", .. })));
        // The open PRs' stacks too (the mock file's lookups).
        let found = with_open_stacks(vec![found_pull(stacked(11), false), found_pull(stacked(12), true)], &[stacked(11), stacked(12)]);
        assert!(found.iter().all(|t| t.worked));
    }

    /// A stack GitHub couldn't give this time keeps the layers known before (only it); one
    /// whose every layer was merged isn't asked again.
    #[test]
    fn stacks_keep_their_layers_when_github_cant_answer() {
        use yh_core::github::Looked;
        let stacked = |n: u64, stack: u64, state: &str| {
            let mut p = pr(n, &format!("s/{n}"), "main", state);
            p.stack = Some(StackPlace { number: stack, size: 2, position: n % 10 });
            p
        };
        let previous = vec![
            found_pull(stacked(11, 1, "open"), true),
            found_pull(stacked(12, 1, "open"), true),
            found_pull(stacked(21, 2, "merged"), true),
            found_pull(stacked(22, 2, "merged"), true),
        ];
        let links: Vec<(Link, bool)> = vec![(stacked(12, 1, "open").link, true), (stacked(22, 2, "merged").link, true)];
        let asked = std::cell::RefCell::new(vec![]);
        let (found, error) = look_up_batched(
            links,
            &[],
            &previous,
            |l| l.iter().map(|l| Looked::Found(stacked(l.number, 1, "open"))).collect(),
            |m| {
                asked.borrow_mut().extend(m.iter().map(|l| l.number));
                m.iter().map(|_| Err("GitHub's rate limit: trying again later.".to_string())).collect()
            },
            |_| unreachable!(),
        );
        assert_eq!(*asked.borrow(), [12], "the merged stack isn't asked again");
        let mut numbers: Vec<u64> = found.iter().map(|t| t.link.number).collect();
        numbers.sort();
        assert_eq!(numbers, [11, 12, 21, 22]);
        assert!(error.is_some());
    }

    /// A demanding thread's PRs: a 26-layer stack, PRs of its own and of others (one asking
    /// for your review), finished ones and ones that only came up.
    fn busy_thread() -> ThreadPulls {
        let mut pulls: Vec<ThreadPull> = vec![];
        for i in 1..=26u64 {
            let mut p = pr(100 + i, &format!("stack/{i}"), &if i == 1 { "main".into() } else { format!("stack/{}", i - 1) }, if i <= 2 { "merged" } else { "open" });
            p.stack = Some(StackPlace { number: 7, size: 26, position: i });
            pulls.push(found(p, true));
        }
        for n in 1..=60 {
            let mut p = pr(n, &format!("feature/{n}"), "main", "open");
            p.title = format!("Make thing {n} faster");
            p.is_mine = n != 30;
            p.author = Some(if n == 30 { "teammate".into() } else { "me".into() });
            p.review_requested_from_me = n == 30;
            if n % 10 == 0 {
                p.checks = "failing".into();
            }
            pulls.push(found(p, true));
        }
        pulls.extend((1..=20).map(|n| found(pr(500 + n, &format!("fix/{n}"), "main", "merged"), true)));
        pulls.extend((1..=14).map(|n| found(pr(600 + n, &format!("other/{n}"), "main", "open"), false)));
        ThreadPulls { pulls, local: vec![], error: None }
    }

    fn numbers(lines: &[PanelLine]) -> Vec<u64> {
        lines.iter().filter_map(|l| if let PullLine::Pull { pull, .. } = &l.line { Some(pull.link.number) } else { None }).collect()
    }

    /// The stack first, then the PR asking for your review, then the newest: the order stays
    /// put whatever order the thread came across them in.
    #[test]
    fn open_prs_ask_for_you_first_then_newest() {
        let mut found = busy_thread();
        let (a, open) = panel_lines(&found);
        assert_eq!(open, 24 + 60 + 14 - 14, "the mentioned ones don't count");
        check_cards(&a);
        let n = numbers(&a);
        assert_eq!(&n[..26], &(101..=126).collect::<Vec<_>>()[..], "the stack, bottom first");
        assert_eq!(n[26], 30, "asks for your review");
        assert_eq!(&n[27..30], &[60, 59, 58]);
        found.pulls.reverse();
        assert_eq!(panel_lines(&found).0, a, "the same, whatever order they came in");
    }

    /// Folded, a stack shows its header alone, a section its title alone; the rest is as it was.
    #[test]
    fn folded_stacks_and_sections_show_their_header_alone() {
        let found = busy_thread();
        let (all, _) = panel_lines(&found);
        let stack_id = all[0].id.clone();
        assert_eq!(stack_id, "stack github.com/acme/api#7");
        let options = PanelOptions { folded: [stack_id.clone(), "section Merged and Closed".to_string()].into(), filter: String::new() };
        let (lines, open) = panel_lines_with(&found, &options);
        check_cards(&lines);
        assert_eq!(open, 84);
        assert!(matches!(&lines[0].line, PullLine::Stack { folded: true, .. }));
        assert_eq!(lines[0].card, Some(CardPart { first: true, last: true, dashed: false, tail: false }), "a card of its header alone");
        assert!(!numbers(&lines).contains(&110));
        let merged = lines.iter().position(|l| l.id == "section Merged and Closed").unwrap();
        assert!(matches!(lines[merged].line, PullLine::Section { folded: true, count: 20, foldable: true, .. }));
        assert!(matches!(lines[merged + 1].line, PullLine::Section { title: "Mentioned", folded: false, .. }), "nothing of Merged and Closed listed");
        assert_eq!(lines.len(), all.len() - 26 - 20);
        // Unfolding the stack again changes its lines only: the list keeps its place in the rest.
        let (range, count) = changed_range(&lines, &panel_lines_with(&found, &PanelOptions { folded: ["section Merged and Closed".to_string()].into(), filter: String::new() }).0);
        assert_eq!((range, count), (0..1, 27));
    }

    /// The filter finds PRs by title, number, branch, author and what their rows say, listed
    /// flat by section; nothing found says so; folds don't hide matches.
    #[test]
    fn the_filter_finds_by_title_number_branch_and_state() {
        let found = busy_thread();
        let filter = |text: &str, folded: &[&str]| panel_lines_with(&found, &PanelOptions { folded: folded.iter().map(|s| s.to_string()).collect(), filter: text.into() }).0;
        // Every word, anywhere: "thing" and a 4 (in its title, number or branch).
        let lines = filter("thing 4", &[]);
        assert!(matches!(lines[0].line, PullLine::Section { title: "Open", count: 15, foldable: false, .. }), "{:?}", lines[0].line);
        assert_eq!(numbers(&lines), [54, 49, 48, 47, 46, 45, 44, 43, 42, 41, 40, 34, 24, 14, 4]);
        check_cards(&lines);
        assert_eq!(numbers(&filter("#105", &[])), [105]);
        assert_eq!(numbers(&filter("stack/12", &["stack github.com/acme/api#7"])), [113, 112], "a folded stack's layers are found, by head or base");
        assert!(matches!(&filter("stack/12", &[])[1].line, PullLine::Pull { graph: None, .. }), "flat, no tree");
        assert_eq!(numbers(&filter("TEAMMATE", &[])), [30]);
        assert_eq!(numbers(&filter("review requested", &[])), [30]);
        assert_eq!(numbers(&filter("fail", &[])), [30, 60, 50, 40, 20, 10], "asking for your review first");
        assert_eq!(numbers(&filter("fix/1", &[]))[..2], [501, 519], "merged ones, the last changed first");
        assert!(matches!(filter("fix/1", &[])[0].line, PullLine::Section { title: "Merged and Closed", .. }));
        assert_eq!(numbers(&filter("other/3", &[])), [603], "mentioned ones too");
        assert_eq!(filter("nothing like it", &[]).iter().map(|l| &l.line).collect::<Vec<_>>(), [&PullLine::NoMatch("nothing like it".into())]);
        assert_eq!(filter("   ", &[]), panel_lines(&found).0, "spaces aren't a filter");
    }

    /// ↑ ↓ stop at PRs and headers that fold, never at a section that can't, a layer of an
    /// unsubmitted stack or nothing; at either end they stay.
    #[test]
    fn the_keyboard_steps_through_prs_and_headers() {
        let found = busy_thread();
        let (lines, _) = panel_lines_with(&found, &PanelOptions { folded: ["stack github.com/acme/api#7".to_string()].into(), filter: String::new() });
        assert_eq!(step_stop(&lines, None, 1), Some(0), "the folded stack's header first");
        assert_eq!(step_stop(&lines, Some(&lines[0].id), 1), Some(1));
        assert_eq!(step_stop(&lines, Some(&lines[0].id), -1), Some(0));
        assert_eq!(step_stop(&lines, None, -1), Some(lines.len() - 1));
        assert_eq!(step_stop(&lines, Some("gone"), 1), Some(0), "a line that's gone starts over");
        let end = step_stop(&lines, Some(&lines[0].id), isize::MAX / 2).unwrap();
        assert_eq!(end, lines.len() - 1);
        let section = lines.iter().position(|l| l.id == "section Merged and Closed").unwrap();
        assert_eq!(step_stop(&lines, Some(&lines[section - 1].id), 1), Some(section), "a section folds: a stop");
        let filtered = panel_lines_with(&found, &PanelOptions { folded: Default::default(), filter: "thing 4".into() }).0;
        assert!(matches!(filtered[0].line, PullLine::Section { .. }));
        assert_eq!(step_stop(&filtered, None, 1), Some(1), "not the Open section's title");
        assert_eq!(step_stop(&[], None, 1), None);
        // Home and End with no line chosen (a click on the list's empty space, the line gone
        // after a refresh): the top and the bottom, not the other way round.
        for at in [None, Some("gone")] {
            assert_eq!(step_stop(&lines, at, isize::MIN / 2), Some(0), "Home from {at:?}");
            assert_eq!(step_stop(&lines, at, isize::MAX / 2), Some(lines.len() - 1), "End from {at:?}");
        }
    }

    /// While filtering, an unsubmitted stack's header shows its matching branches and doesn't
    /// fold (a fold then would be saved without showing), as sections don't.
    #[test]
    fn an_unsubmitted_stack_doesnt_fold_while_filtering() {
        let mut found = busy_thread();
        let layer = |b: &str| yh_core::github::StackLayer { branch: b.into(), pull_request_number: None };
        found.local = vec![("api".into(), LocalStack { number: None, trunk: "main".into(), layers: vec![layer("local/one"), layer("local/two")] })];
        let (lines, _) = panel_lines(&found);
        let header = lines.iter().find(|l| matches!(l.line, PullLine::LocalStack { .. })).unwrap();
        assert!(header.line.folds());
        let filtered = panel_lines_with(&found, &PanelOptions { folded: Default::default(), filter: "local".into() }).0;
        let header = filtered.iter().find(|l| matches!(l.line, PullLine::LocalStack { .. })).unwrap();
        assert!(matches!(header.line, PullLine::LocalStack { folded: false, foldable: false, .. }));
        assert!(!header.line.folds());
        assert_eq!(step_stop(&filtered, None, 1), None, "nothing to stop at: its layers aren't stops either");
        // Folded before filtering: it shows its matches all the same.
        let folded = panel_lines_with(&found, &PanelOptions { folded: [header.id.clone()].into(), filter: "local".into() }).0;
        assert_eq!(folded, filtered);
    }

    /// Typing in the filter compares the search text made with the look-up: the same lines as
    /// making it then and there.
    #[test]
    fn the_filter_uses_the_search_text_made_with_the_look_up() {
        let found = busy_thread();
        let search = search_texts(&found);
        assert_eq!(search.len(), found.pulls.len());
        for text in ["thing 4", "fail", "fix/1", "other/3", "nothing like it", "stack #7"] {
            let options = PanelOptions { folded: Default::default(), filter: text.into() };
            assert_eq!(panel_lines_searching(&found, &options, Some(&search)), panel_lines_with(&found, &options), "{text}");
        }
        assert_eq!(filter_words("  Fail  Thing "), ["fail", "thing"]);
        assert_eq!(filter_words("fail "), filter_words("fail"), "a space more is the same filter");
    }

    /// VoiceOver reads a PR's title, number, state and what stands in its way.
    #[test]
    fn rows_read_aloud_say_what_they_show() {
        let mut p = pr(12, "feature/login", "main", "open");
        p.title = "Fix login".into();
        p.draft = true;
        p.merge_status = Some("DIRTY".into());
        p.checks = "failing".into();
        p.review = "approved".into();
        assert_eq!(spoken(&found(p.clone(), true)), "Fix login, PR 12 in api, open, draft, conflicts, checks fail, approved, feature/login into main");
        p.state = "merged".into();
        p.stack = Some(StackPlace { number: 7, size: 26, position: 3 });
        assert_eq!(spoken(&found(p, true)), "Fix login, PR 12 in api, merged, layer 3 of 26 in stack 7, feature/login into main");
        let failed = ThreadPull { link: pr(9, "x", "main", "open").link, worked: true, pull: Err("gone".into()) };
        assert_eq!(spoken(&failed), "PR 9 in api, couldn't look it up");
    }

    #[test]
    fn errors_come_down_to_a_word() {
        assert_eq!(short_error("GitHub's rate limit: trying again later."), "rate limited");
        assert_eq!(short_error("error connecting to api.github.com"), "offline");
        assert_eq!(short_error("GitHub didn't respond in time."), "offline");
        assert_eq!(short_error("gh isn't signed in. Run `gh auth login`."), "signed out");
        assert_eq!(short_error("Something went wrong"), "couldn't check");
    }

    /// Folding and filtering make the lines on the main thread: a thousand PRs and a stack of
    /// 105 take a few milliseconds at most (debug build: well under a frame in release).
    #[test]
    fn lines_are_made_quickly_enough_to_fold_and_filter_on_a_click() {
        let mut found = busy_thread();
        found.pulls.extend((1..=900).map(|n| found_pull(pr(10_000 + n, &format!("bulk/{n}"), "main", "open"), true)));
        for i in 1..=105u64 {
            let mut p = pr(20_000 + i, &format!("tall/{i}"), &if i == 1 { "main".into() } else { format!("tall/{}", i - 1) }, "open");
            p.stack = Some(StackPlace { number: 9, size: 105, position: i });
            found.pulls.push(found_pull(p, true));
        }
        let started = std::time::Instant::now();
        for filter in ["", "bulk 5", "tall/1"] {
            let _ = panel_lines_with(&found, &PanelOptions { folded: Default::default(), filter: filter.into() });
        }
        let took = started.elapsed();
        eprintln!("three layouts of {} PRs in {took:?}", found.pulls.len());
        assert!(took.as_millis() < 500, "{took:?}");
    }
    /// A branch's PR: with `-R` it's asked anywhere, the folder gone or not; without, a
    /// folder that's gone isn't asked unless its path says which checkout it came from
    /// (`.claude/worktrees/x`, in `a_removed_worktree_keeps_what_was_named_in_it`); GitLab's
    /// through `glab`, its `web_url` read.
    #[test]
    fn a_branchs_pr_is_asked_where_it_can_be() {
        let dir = std::env::temp_dir().join(format!("yh-pulls-branch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        use std::os::unix::fs::PermissionsExt;
        for (tool, answer) in [("gh", r#"{"url":"https://github.com/acme/other/pull/31"}"#), ("glab", r#"{"web_url":"https://gitlab.com/g/r/-/merge_requests/8"}"#)] {
            std::fs::write(bin.join(tool), format!("#!/bin/sh\necho \"$*\" >> '{}/asked'\necho '{answer}'\n", dir.display())).unwrap();
            std::fs::set_permissions(bin.join(tool), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = format!("{}:/usr/bin:/bin", bin.display());
        let gone = dir.join("deleted-worktree");
        let ask = |repo: Option<&str>, gitlab: bool| BranchAsk { folder: gone.clone(), branch: Some("feature-x".into()), repo: repo.map(str::to_string), gitlab };
        let timeout = std::time::Duration::from_secs(10);
        assert_eq!(branch_pull(&ask(Some("acme/other"), false), Some(&path), timeout).map(|l| l.id()), Some("github.com/acme/other#31".into()));
        assert_eq!(branch_pull(&ask(None, false), Some(&path), timeout), None, "no folder, no repo: not asked");
        let blank = |b: &str| BranchAsk { folder: dir.clone(), branch: Some(b.into()), repo: Some("acme/other".into()), gitlab: false };
        assert_eq!(branch_pull(&blank(""), Some(&path), timeout), None, "`gh pr view \"\"` is never asked");
        assert_eq!(branch_pull(&blank("13 14"), Some(&path), timeout), None);
        assert_eq!(branch_pull(&ask(Some("g/r"), true), Some(&path), timeout).map(|l| l.id()), Some("gitlab.com/g/r#8".into()));
        let asked = std::fs::read_to_string(dir.join("asked")).unwrap();
        assert_eq!(asked.lines().collect::<Vec<_>>(), ["pr view feature-x --json url -R acme/other", "mr view feature-x --output json -R g/r"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A stack whose query failed keeps its layers as they were, but never over what this
    /// lookup found fresh: #12 merged now stays merged.
    #[test]
    fn a_failed_stack_query_doesnt_undo_fresh_prs() {
        use yh_core::github::Looked;
        let stacked = |n: u64, state: &str| {
            let mut p = pr(n, &format!("s/{n}"), "main", state);
            p.stack = Some(StackPlace { number: 1, size: 2, position: n - 10 });
            p
        };
        let previous = vec![found_pull(stacked(11, "open"), true), found_pull(stacked(12, "open"), true)];
        let links: Vec<(Link, bool)> = vec![(stacked(12, "open").link, true)];
        let (found, error) = look_up_batched(
            links,
            &[],
            &previous,
            |l| l.iter().map(|l| Looked::Found(stacked(l.number, "merged"))).collect(),
            |m| m.iter().map(|_| Err("GitHub's rate limit: trying again later.".to_string())).collect(),
            |_| unreachable!(),
        );
        let state = |n: u64| found.iter().find(|t| t.link.number == n).and_then(|t| t.pull.clone().ok()).map(|p| p.state);
        assert_eq!(state(12).as_deref(), Some("merged"), "the fresh #12 stands");
        assert_eq!(state(11).as_deref(), Some("open"), "#11 kept as it was");
        assert!(error.is_some());
    }

    /// A stack merged whole before that has since grown (a new open layer) is asked again,
    /// whichever of its PRs comes first.
    #[test]
    fn a_merged_stack_that_grew_is_asked_again() {
        use yh_core::github::Looked;
        let stacked = |n: u64, size: u64, state: &str| {
            let mut p = pr(n, &format!("s/{n}"), "main", state);
            p.stack = Some(StackPlace { number: 2, size, position: n - 20 });
            p
        };
        let previous = vec![found_pull(stacked(21, 2, "merged"), true), found_pull(stacked(22, 2, "merged"), true)];
        let links: Vec<(Link, bool)> = vec![(stacked(22, 2, "merged").link, true), (stacked(23, 3, "open").link, true)];
        let asked = std::cell::RefCell::new(vec![]);
        let (found, _) = look_up_batched(
            links,
            &[],
            &previous,
            |l| l.iter().map(|l| Looked::Found(stacked(l.number, 4, "open"))).collect(),
            |m| {
                asked.borrow_mut().extend(m.iter().map(|l| l.number));
                m.iter().map(|_| Ok(vec![stacked(21, 4, "merged"), stacked(22, 4, "merged"), stacked(23, 4, "open"), stacked(24, 4, "open")])).collect()
            },
            |_| unreachable!(),
        );
        assert_eq!(*asked.borrow(), [23], "asked by its open PR");
        let mut numbers: Vec<u64> = found.iter().map(|t| t.link.number).collect();
        numbers.sort();
        assert_eq!(numbers, [21, 22, 23, 24]);
        assert!(found.iter().all(|t| t.pull.as_ref().is_ok_and(|p| p.stack.unwrap().size == 4)), "every layer's size as it is now");
    }

    /// A merged stack whose size came as 0, nothing of it known: asked, not taken for whole.
    #[test]
    fn a_merged_stack_of_no_known_size_is_asked() {
        use yh_core::github::Looked;
        let mut merged = pr(21, "s/21", "main", "merged");
        merged.stack = Some(StackPlace { number: 2, size: 0, position: 1 });
        let asked = std::cell::RefCell::new(vec![]);
        let one = merged.clone();
        look_up_batched(
            vec![(merged.link.clone(), true)],
            &[],
            &[],
            |l| l.iter().map(|_| Looked::Found(one.clone())).collect(),
            |m| {
                asked.borrow_mut().extend(m.iter().map(|l| l.number));
                m.iter().map(|_| Ok(vec![])).collect()
            },
            |_| unreachable!(),
        );
        assert_eq!(*asked.borrow(), [21]);
    }


    /// A bare number in a fork's clone is upstream's PR, as gh merged it, shown and kept so; with
    /// `gh repo set-default` on origin, origin's. What gh printed is on that repo's host.
    #[test]
    fn a_bare_number_in_a_forks_clone_is_upstreams() {
        let dir = std::env::temp_dir().join(format!("yh-pulls-fork-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| assert!(std::process::Command::new("git").args(args).current_dir(&dir).output().unwrap().status.success());
        git(&["init", "-q"]);
        git(&["remote", "add", "origin", "https://github.com/me/proj.git"]);
        git(&["remote", "add", "upstream", "https://github.com/acme/proj.git"]);
        let tool = |i: usize, command: &str, result: &str| {
            let mut e = EntryData::new(format!("t{i}"), Kind::Tool, "");
            e.tool_name = Some("Bash".into());
            e.tool_input = Some(serde_json::json!({ "command": command }).to_string());
            e.tool_result = Some(result.into());
            e
        };
        let rows = vec![tool(0, "gh pr merge 12 --squash", ""), tool(1, "gh pr view 13", ""), tool(2, "gh pr close 14", "✓ Closed pull request acme/proj#14 (x)")];
        let read = || {
            let found = links_in(&rows, &dir, &[], (&[], &[]), |_| None);
            let all: Vec<(String, bool)> = found.all.iter().map(|(l, w)| (l.id(), *w)).collect();
            (all, to_save(&found.resolved, (&[], &[])))
        };
        let (all, (worked, mentioned)) = read();
        assert_eq!(all, [("github.com/acme/proj#12".to_string(), true), ("github.com/acme/proj#14".to_string(), true), ("github.com/acme/proj#13".to_string(), false)]);
        assert_eq!(worked, ["https://github.com/acme/proj/pull/12", "https://github.com/acme/proj/pull/14"]);
        assert_eq!(mentioned, ["https://github.com/acme/proj/pull/13"]);
        // `gh repo set-default` picked the fork.
        git(&["config", "remote.origin.gh-resolved", "base"]);
        let (all, _) = read();
        assert_eq!(all[0], ("github.com/me/proj#12".to_string(), true));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

