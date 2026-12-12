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
    let stacks: Vec<(String, u64)> = out.pulls.iter().filter_map(|p| p.stack.map(|s| (p.link.path.to_lowercase(), s.number))).collect();
    for p in scan.pull_requests() {
        if p.stack.is_some_and(|s| stacks.contains(&(p.link.path.to_lowercase(), s.number))) && !out.pulls.iter().any(|x| x.id() == p.id()) {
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
pub fn links(db: &Database, thread: &str, folder: &str, path_env: Option<&str>, branches: &[PullRequest], saved: (&[String], &[String])) -> Vec<(Link, bool)> {
    let total = db.transcript_count(thread);
    let rows: Vec<EntryData> = db.read_rows(thread, 0, total).into_iter().filter_map(EntryData::from_row).collect();
    let folder = Path::new(folder);
    let mut worked: Vec<Link> = vec![];
    let mut mentioned: Vec<Link> = vec![];
    let mut origin = None;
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
    for e in &rows {
        match e.kind {
            Kind::Tool => {
                let name = e.tool_name.as_deref().unwrap_or("");
                let input = e.tool_input.as_deref().unwrap_or("");
                let result = e.tool_result.as_deref().unwrap_or("");
                if let Some(targets) = forge::activity(name, input, result) {
                    for t in targets {
                        let link = match t {
                            Target::Link(l) => Some(l),
                            Target::Number(n, repo) => {
                                let (host, path, gitlab) = match repo {
                                    Some(r) => ("github.com".to_string(), r, false),
                                    None => match origin.get_or_insert_with(|| forge::origin(folder)) {
                                        Some(o) => o.clone(),
                                        None => continue,
                                    },
                                };
                                let kind = if gitlab { "/-/merge_requests/" } else { "/pull/" };
                                Some(Link { url: format!("https://{host}/{path}{kind}{n}"), host, path, number: n, gitlab })
                            }
                            Target::CurrentBranch => branch_pull(folder, path_env),
                        };
                        if let Some(l) = link {
                            add(&mut worked, l);
                        }
                    }
                } else {
                    for l in Link::find(&format!("{input}\n{result}")) {
                        add(&mut mentioned, l);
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
    all
}

/// The PR of the branch the folder is on, if it has one.
fn branch_pull(folder: &Path, path_env: Option<&str>) -> Option<Link> {
    let branch = forge::branch(folder)?;
    let mut command = std::process::Command::new("gh");
    command.args(["pr", "view", &branch, "--json", "url"]).current_dir(folder);
    yh_core::shell_env::apply(&mut command);
    if let Some(p) = path_env {
        command.env("PATH", p);
    }
    let out = command.output().ok()?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    Link::find(v["url"].as_str()?).into_iter().next()
}

/// How many lookups run at once: each is a `gh`/`glab` process with its pipes, and hundreds at
/// once ran out of file descriptors ("Too many open files"), so PRs showed as not found.
const LOOKUPS_AT_ONCE: usize = 8;

/// Each link looked up, a few at once, in their order. `open` is the workspace's open PRs: a
/// PR in a GitHub stack gets its place in it from there.
pub fn look_up(links: Vec<(Link, bool)>, path_env: Option<String>, open: &[PullRequest]) -> Vec<ThreadPull> {
    look_up_with(links, open, |link| forge::look_up(link, path_env.as_deref()))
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
    let mut found: Vec<ThreadPull> = links
        .into_iter()
        .zip(results)
        .map(|((link, worked), r)| ThreadPull { link, worked, pull: r.into_inner().unwrap_or_else(|e| e.into_inner()).unwrap_or_else(|| Err("not looked up".into())) })
        .collect();
    for t in &mut found {
        if let Ok(p) = &mut t.pull {
            if p.stack.is_none() {
                p.stack = open.iter().find(|o| o.id() == p.id()).and_then(|o| o.stack);
            }
        }
    }
    // A worked-on PR in a GitHub stack brings the rest of its open stack, so its card shows
    // the stack whole (it said "3 PRs" over one, "into" the PR below it rather than the trunk).
    let stacks: Vec<(String, u64)> = found
        .iter()
        .filter(|t| t.worked)
        .filter_map(|t| t.pull.as_ref().ok().and_then(|p| p.stack.map(|s| (p.link.path.to_lowercase(), s.number))))
        .collect();
    for o in open {
        let in_stack = o.stack.is_some_and(|s| stacks.contains(&(o.link.path.to_lowercase(), s.number)));
        if in_stack && !found.iter().any(|t| t.link.id() == o.link.id()) {
            found.push(ThreadPull { link: o.link.clone(), worked: true, pull: Ok(o.clone()) });
        }
    }
    found
}

// MARK: The PRs tab's list

/// One line of the PRs tab: a card's header, a PR, a layer of an unsubmitted stack, a
/// section's title. Cards are drawn in slices, one per line, so the list (GPUI's `list`) lays
/// out and draws only the lines that show, however many PRs there are.
#[derive(Clone, Debug, PartialEq)]
pub enum PullLine {
    Section(&'static str),
    /// A stack's header: "Stack #7", "25 of 28 open · into main".
    Stack { title: String, detail: String },
    /// A PR, with its row of the stack's tree and the tree's lanes when it's in a stack.
    Pull { pull: ThreadPull, graph: Option<(yh_core::stacks::GraphRow, usize)>, divider: bool },
    /// A `gh stack` stack not on GitHub yet: its header, then its branches bottom first.
    LocalStack { repo: String, trunk: String },
    LocalLayer { branch: String, number: Option<u64>, index: usize, count: usize },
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

/// The PRs tab's lines for a thread's PRs: open ones as stacks (a PR on its own is a stack of
/// one, a GitHub stack still going keeps its merged layers), unsubmitted stacks, then Merged
/// and Closed (newest first), those it couldn't look up, and Mentioned. With how many are open.
pub fn panel_lines(found: &ThreadPulls) -> (Vec<PanelLine>, usize) {
    use std::collections::HashSet;
    use yh_core::stacks::{Lanes, PullRequestStack, StackGraph};
    let worked: Vec<&ThreadPull> = found.pulls.iter().filter(|p| p.worked).collect();
    let known: Vec<&PullRequest> = worked.iter().filter_map(|p| p.pull.as_ref().ok()).collect();
    let stack_key = |p: &PullRequest| p.stack.map(|s| format!("{}#{}", p.link.path.to_lowercase(), s.number));
    let live: HashSet<String> = known.iter().filter(|p| p.is_open()).filter_map(|p| stack_key(p)).collect();
    let in_live = |p: &PullRequest| stack_key(p).is_some_and(|k| live.contains(&k));
    let open: Vec<PullRequest> = known.iter().filter(|p| p.is_open() || in_live(p)).map(|p| (*p).clone()).collect();
    let mut done: Vec<&ThreadPull> = worked.iter().copied().filter(|t| t.pull.as_ref().is_ok_and(|p| !p.is_open() && !in_live(p))).collect();
    let when = |p: &ThreadPull| p.pull.as_ref().ok().and_then(|p| p.merged_at.clone().or(p.updated_at.clone())).unwrap_or_default();
    done.sort_by_key(|p| std::cmp::Reverse(when(p)));
    let unknown: Vec<&ThreadPull> = worked.iter().copied().filter(|t| t.pull.is_err()).collect();
    let mentioned: Vec<&ThreadPull> = found.pulls.iter().filter(|p| !p.worked).collect();

    let mut lines: Vec<PanelLine> = vec![];
    // A block (a card, or a section's title) after another keeps the gap between them.
    let card = |lines: &mut Vec<PanelLine>, items: Vec<(PullLine, String)>, dashed: bool, tail: bool| {
        let n = items.len();
        let gap = !lines.is_empty();
        for (i, (line, id)) in items.into_iter().enumerate() {
            lines.push(PanelLine { line, card: Some(CardPart { first: i == 0, last: i + 1 == n, dashed, tail }), gap_above: gap && i == 0, id });
        }
    };
    let section = |lines: &mut Vec<PanelLine>, title: &'static str| {
        let gap = !lines.is_empty();
        lines.push(PanelLine { line: PullLine::Section(title), card: None, gap_above: gap, id: format!("section {title}") });
    };
    // A PR's line is the PR's, in a stack or not (each PR is on one line).
    let pull_id = |link: &Link| format!("pull {}", link.id());
    let row = |p: &ThreadPull, divider: bool| (PullLine::Pull { pull: p.clone(), graph: None, divider }, pull_id(&p.link));
    for stack in PullRequestStack::build(&open) {
        let is_stack = stack.is_stacked() || stack.number().is_some();
        let mut items = vec![];
        if is_stack {
            let all = stack.all();
            let open = all.iter().filter(|p| p.is_open()).count();
            let size = stack.pull_request.stack.map(|s| s.size as usize).unwrap_or(all.len());
            let count = if open == all.len() { format!("{size} PRs") } else { format!("{open} of {size} open") };
            let root = &stack.pull_request;
            // GitHub's stack by its number in its repo (its bottom layers merge and stay); a
            // stack of branches by the PR at its bottom.
            let id = match stack.number() {
                Some(n) => format!("stack {}/{}#{n}", root.link.host, root.link.path.to_lowercase()),
                None => format!("stack on {}", root.link.id()),
            };
            items.push((
                PullLine::Stack { title: stack.number().map_or_else(|| "Stack".to_string(), |n| format!("Stack #{n}")), detail: format!("{count} · into {}", root.base) },
                id,
            ));
        }
        let graph = StackGraph::layout(&stack, Lanes::Compact);
        let lanes = graph.lane_count;
        for g in graph.rows {
            let pull = ThreadPull { link: g.pull_request.link.clone(), worked: true, pull: Ok(g.pull_request.clone()) };
            let id = pull_id(&pull.link);
            items.push((PullLine::Pull { pull, graph: is_stack.then_some((g, lanes)), divider: false }, id));
        }
        card(&mut lines, items, false, is_stack);
    }
    for (repo, local) in &found.local {
        let count = local.layers.len();
        // By its repo, trunk and bottom branch: a branch is in one stack of its repo.
        let key = format!("{repo} {} {}", local.trunk, local.layers.first().map_or("", |l| l.branch.as_str()));
        let mut items = vec![(PullLine::LocalStack { repo: repo.clone(), trunk: local.trunk.clone() }, format!("local {key}"))];
        items.extend(local.layers.iter().enumerate().map(|(index, l)| {
            (PullLine::LocalLayer { branch: l.branch.clone(), number: l.pull_request_number, index, count }, format!("layer {repo} {} {}", local.trunk, l.branch))
        }));
        card(&mut lines, items, true, true);
    }
    if !done.is_empty() {
        section(&mut lines, "Merged and Closed");
        card(&mut lines, done.iter().enumerate().map(|(i, p)| row(p, i > 0)).collect(), false, false);
    }
    for p in &unknown {
        card(&mut lines, vec![row(p, false)], false, false);
    }
    if !mentioned.is_empty() {
        section(&mut lines, "Mentioned");
        card(&mut lines, mentioned.iter().enumerate().map(|(i, p)| row(p, i > 0)).collect(), false, false);
    }
    // Unique whatever comes (two repos' folders of one name with the same unsubmitted stack):
    // a repeat gets its count.
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for l in &mut lines {
        let n = seen.entry(l.id.clone()).or_insert(0);
        *n += 1;
        if *n > 1 {
            l.id = format!("{} ({n})", l.id);
        }
    }
    let open_count = open.iter().filter(|p| p.is_open()).count();
    (lines, open_count)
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
    shown: Option<(String, std::time::Instant)>,
}

impl PanelState {
    /// Whether it shows that thread's look-up made then.
    pub fn shows(&self, thread: &str, at: std::time::Instant) -> bool {
        self.shown.as_ref().is_some_and(|(t, a)| t == thread && *a == at)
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

    /// The lines of a thread's look-up made at `at`. `top` is the list's line on top, and
    /// whether it's at the very top of the list (then it stays there, with what's new above).
    pub fn show(&mut self, thread: &str, at: std::time::Instant, lines: std::rc::Rc<Vec<PanelLine>>, open: usize, top: (usize, bool)) -> ListChange {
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
        (self.lines, self.open, self.shown) = (lines, open, Some((thread.to_string(), at)));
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
            PullLine::Section(s) => section = s,
            PullLine::Pull { pull, .. } if pull.pull.is_ok() => {
                let p = pull.pull.as_ref().ok();
                let name = format!("#{}{}", pull.link.number, p.and_then(|p| p.stack).map(|s| format!(" (stack {} {}/{})", s.number, s.position, s.size)).unwrap_or_default());
                match section {
                    "" => open.push(name),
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
        let (lines, open) = panel_lines(&ThreadPulls { pulls, local: vec![("api".into(), local)] });
        check_cards(&lines);
        assert_eq!(open, 200 + 25);
        // 200 cards of one, the stack's header and 28 rows, the local stack's header and 6
        // layers, a section and 40, the one it couldn't look up, a section and 30.
        assert_eq!(lines.len(), 200 + 29 + 7 + 41 + 1 + 31);
        let stack: Vec<&PanelLine> = lines.iter().filter(|l| matches!(&l.line, PullLine::Pull { graph: Some(_), .. })).collect();
        assert_eq!(stack.len(), 28);
        assert!(matches!(&stack[0].line, PullLine::Pull { graph: Some((g, 1)), .. } if g.layer == 1));
        assert!(stack.iter().all(|l| l.card.is_some_and(|c| c.tail && !c.first)));
        assert!(matches!(&lines.iter().find(|l| matches!(l.line, PullLine::Stack { .. })).unwrap().line, PullLine::Stack { detail, .. } if detail == "25 of 28 open · into main"));
        let sections: Vec<&str> = lines.iter().filter_map(|l| if let PullLine::Section(s) = l.line { Some(s) } else { None }).collect();
        assert_eq!(sections, ["Merged and Closed", "Mentioned"]);
        let summary = panel_summary(&ThreadPulls::default(), &lines);
        assert!(summary.starts_with(&format!("{} lines; open [#1, #2", lines.len())), "{summary}");
    }

    #[test]
    fn a_new_look_up_changes_only_its_lines() {
        let pulls = |n: u64, merged: Option<u64>| ThreadPulls {
            pulls: (1..=n).map(|i| found(pr(i, &format!("f/{i}"), "main", if Some(i) == merged { "merged" } else { "open" }), true)).collect(),
            local: vec![],
        };
        let (a, _) = panel_lines(&pulls(50, None));
        assert_eq!(changed_range(&a, &a), (50..50, 0));
        // #20 merged: its line leaves the open ones, a section and a card come at the end.
        let (b, _) = panel_lines(&pulls(50, Some(20)));
        let (range, count) = changed_range(&a, &b);
        assert_eq!(range.start, 19);
        assert_eq!(range.end, 50);
        assert_eq!(count, b.len() - 19);
        // One more at the end: only it is new.
        let (c, _) = panel_lines(&pulls(51, None));
        assert_eq!(changed_range(&a, &c), (50..50, 1));
        assert_eq!(changed_range(&c, &a), (50..51, 0));
        // #20's checks now pass: that line only, the ones after it kept.
        let mut pulls = pulls(50, None);
        if let Ok(p) = &mut pulls.pulls[19].pull {
            p.checks = "passing".into();
        }
        let (d, _) = panel_lines(&pulls);
        assert_eq!(changed_range(&a, &d), (19..20, 1));
    }

    #[test]
    fn the_line_on_top_is_found_after_a_reorder() {
        let lines = |order: &[u64]| panel_lines(&ThreadPulls { pulls: order.iter().map(|n| found(pr(*n, &format!("f/{n}"), "main", "open"), true)).collect(), local: vec![] }).0;
        let (a, b) = (lines(&[1, 2, 3, 4, 5, 6]), lines(&[4, 5, 6, 1, 2, 3]));
        assert_eq!(place_of(&a, 4, &b), Some(1));
        assert_eq!(place_of(&a, 0, &b), Some(3));
        // #2 gone: the line above it stands in.
        let c = lines(&[3, 1, 4]);
        assert_eq!(place_of(&a, 1, &c), Some(1));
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
        let two = |repos: [&str; 2]| panel_lines(&ThreadPulls { pulls: vec![], local: repos.iter().map(|r| (r.to_string(), local("l"))).collect() }).0;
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
        let (before, _) = panel_lines(&ThreadPulls { pulls: vec![other(1), found(alone, true), other(2)], local: vec![] });
        let (after, _) = panel_lines(&ThreadPulls { pulls: vec![other(1), found(stacked, true), other(2)], local: vec![] });
        assert!(matches!(&after[2].line, PullLine::Pull { graph: Some(_), .. }), "{:?}", after.iter().map(|l| &l.id).collect::<Vec<_>>());
        assert_eq!(place_of(&before, 1, &after), Some(2));
    }

    fn some(n: u64) -> std::rc::Rc<Vec<PanelLine>> {
        std::rc::Rc::new(panel_lines(&ThreadPulls { pulls: (1..=n).map(|i| found(pr(i, &format!("f/{i}"), "main", "open"), true)).collect(), local: vec![] }).0)
    }

    /// A thread that has no PRs for a while (still looking, or none) forgets the last lines:
    /// its next ones start over at the top, not spliced into the old ones.
    #[test]
    fn lines_after_none_start_over() {
        let mut panel = PanelState::default();
        let t = std::time::Instant::now();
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
        let t = std::time::Instant::now();
        let lines = |order: &[u64]| std::rc::Rc::new(panel_lines(&ThreadPulls { pulls: order.iter().map(|n| found(pr(*n, &format!("f/{n}"), "main", "open"), true)).collect(), local: vec![] }).0);
        let mut panel = PanelState::default();
        panel.show("a", t, lines(&[1, 2, 3, 4]), 4, (0, true));
        // #1 is no longer first (the gap above it now differs): it and the two new ones.
        assert_eq!(panel.show("a", t, lines(&[8, 9, 1, 2, 3, 4]), 6, (0, true)), ListChange::Splice { range: 0..1, count: 3, top: None });
        // Scrolled to #2: it stays on top, one line further down.
        assert_eq!(panel.show("a", t, lines(&[7, 8, 9, 1, 2, 3, 4]), 7, (3, false)), ListChange::Splice { range: 0..1, count: 2, top: Some((4, true)) });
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
        let (lines, open) = panel_lines(&ThreadPulls { pulls: vec![found(pr(1, "a", "main", "open"), true)], local: vec![] });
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
        let (lines, _) = panel_lines(&ThreadPulls { pulls, local: vec![] });
        check_cards(&lines);
        assert_eq!(lines.len(), 8);
        let lanes: Vec<usize> = lines.iter().filter_map(|l| if let PullLine::Pull { graph: Some((_, n)), .. } = &l.line { Some(*n) } else { None }).collect();
        assert_eq!(lanes.len(), 7);
        assert!(lanes.iter().all(|n| *n == lanes[0] && *n >= 2));
    }

    #[test]
    fn knows_commands_that_touch_pull_requests() {
        assert!(touches_pull_requests(r#"{"command":"gh pr merge 12 --squash"}"#));
        assert!(touches_pull_requests(r#"{"command":"git push -u origin feature"}"#));
        assert!(touches_pull_requests(r#"{"command":"glab mr create"}"#));
        assert!(!touches_pull_requests(r#"{"command":"git status"}"#));
        assert!(!touches_pull_requests("not json"));
    }
}
