//! Pull requests (GitHub) and merge requests (GitLab) as a thread knows them: links found in
//! what was said, what its tool calls did to them (opened, merged, commented on, as against
//! looked at), and what the forge's own CLI says about each now. Never the forge's API with
//! our own credentials: `gh` and `glab` do the talking.

use crate::command_line::{tokens, Token, Word};
use crate::git::{Forge, GitRemote};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::SystemTime;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Link {
    pub host: String,
    /// `owner/repo` (GitLab: `group/sub/repo`).
    pub path: String,
    pub number: u64,
    pub url: String,
    pub gitlab: bool,
}

impl Link {
    pub fn id(&self) -> String {
        format!("{}/{}#{}", self.host, self.path.to_lowercase(), self.number)
    }

    /// GitHub's `…/owner/repo/pull/12` and GitLab's `…/group/repo/-/merge_requests/12`.
    pub fn find(text: &str) -> Vec<Link> {
        if !text.contains("/pull/") && !text.contains("/merge_requests/") {
            return vec![];
        }
        let mut links: Vec<Link> = vec![];
        let mut rest = text;
        while let Some(at) = rest.find("http") {
            let tail = &rest[at..];
            let end = tail.find(|c: char| c.is_whitespace() || "\"'<>)]`,".contains(c)).unwrap_or(tail.len());
            let candidate = &tail[..end];
            if let Some(link) = Link::parse(candidate) {
                if !links.iter().any(|l| l.id() == link.id()) {
                    links.push(link);
                }
            }
            rest = &tail[end.max(4)..];
        }
        links
    }

    pub fn parse(url: &str) -> Option<Link> {
        let after = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
        let (host, path) = after.split_once('/')?;
        if host.is_empty() || !host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-') {
            return None;
        }
        let (repo, number, gitlab) = if let Some((repo, n)) = path.split_once("/-/merge_requests/") {
            (repo, n, true)
        } else {
            let (repo, n) = path.split_once("/pull/")?;
            (repo, n, false)
        };
        let digits: String = number.chars().take_while(|c| c.is_ascii_digit()).collect();
        let number: u64 = digits.parse().ok()?;
        let ok = |p: &str| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c));
        let parts: Vec<&str> = repo.split('/').collect();
        if parts.len() < 2 || !parts.iter().all(|p| ok(p)) {
            return None;
        }
        let kind = if gitlab { "/-/merge_requests/" } else { "/pull/" };
        Some(Link { host: host.to_lowercase(), path: repo.to_string(), number, url: format!("https://{host}/{repo}{kind}{number}"), gitlab })
    }
}

/// A PR a tool call named.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// Named by URL, or linked in its output (`gh pr create` prints it).
    Link(Link),
    /// `gh pr merge 57` (`glab mr merge 57`): with `-R [HOST/]OWNER/REPO` (or `GH_REPO`) when
    /// given, else the repo of `folder`, where the command ran.
    Number { number: u64, repo: Option<String>, gitlab: bool, folder: PathBuf },
    /// `gh pr merge feature-x` (`glab mr merge feature-x`): the PR of that branch, in `repo`
    /// when given, else the repo of `folder`.
    Branch { branch: String, repo: Option<String>, gitlab: bool, folder: PathBuf },
    /// No PR named: the one of the branch checked out in `folder`, in `repo` when given (`gh pr
    /// merge -R acme/other`).
    CurrentBranch { repo: Option<String>, gitlab: bool, folder: PathBuf },
}

/// A PR a tool call named, and whether it worked on it (changed it, or checked it out to work
/// on) rather than only looking at it or mentioning it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Named {
    pub target: Target,
    pub worked: bool,
}

/// Flags of `gh pr <verb>` (`glab mr <verb>`) that take a value, gh's and glab's own per verb:
/// the word after one isn't the PR. A flag that takes one on a verb can be a switch on another
/// (`-s` is `gh pr merge`'s `--squash`), so a shared list swallowed `gh pr merge -s 105`'s 105.
/// `-R`/`--repo` is every verb's, read on its own.
fn value_flags(gitlab: bool, verb: &str) -> &'static [&'static str] {
    if gitlab {
        return match verb {
            "view" => &["-F", "--output", "-p", "--page", "-P", "--per-page"],
            "diff" => &["--color"],
            "merge" => &["-m", "--message", "-i", "--sha", "--squash-message"],
            "checkout" => &["-b", "--branch", "-u", "--set-upstream-to"],
            "note" => &["-m", "--message"],
            "approve" => &["-s", "--sha"],
            "update" => &["-a", "--assignee", "-d", "--description", "-l", "--label", "-m", "--milestone", "-r", "--reviewer", "-t", "--title", "--target-branch", "-u", "--unlabel"],
            "create" => &[
                "-a", "--assignee", "-d", "--description", "-l", "--label", "-m", "--milestone", "-r", "--reviewer", "-t", "--title", "-b", "--target-branch", "-s",
                "--source-branch", "--target-project", "--head",
            ],
            _ => &[],
        };
    }
    match verb {
        "view" => &["-q", "--jq", "--json", "-t", "--template"],
        "checkout" => &["-b", "--branch", "--worktree"],
        "merge" => &["-A", "--author-email", "-b", "--body", "-F", "--body-file", "--match-head-commit", "-t", "--subject"],
        "checks" => &["-i", "--interval", "-q", "--jq", "--json", "-t", "--template"],
        "review" => &["-b", "--body", "-F", "--body-file"],
        "comment" => &["--attach", "-b", "--body", "-F", "--body-file"],
        "edit" => &[
            "--add-assignee", "--add-label", "--add-project", "--add-reviewer", "--attach", "-B", "--base", "-b", "--body", "-F", "--body-file", "-m", "--milestone",
            "--remove-assignee", "--remove-label", "--remove-project", "--remove-reviewer", "-t", "--title",
        ],
        "close" | "reopen" => &["-c", "--comment"],
        "revert" => &["-b", "--body", "-F", "--body-file", "-t", "--title"],
        "diff" => &["--color", "-e", "--exclude"],
        "lock" => &["-r", "--reason"],
        "create" => &[
            "-a", "--assignee", "--attach", "-B", "--base", "-b", "--body", "-F", "--body-file", "-H", "--head", "-l", "--label", "-m", "--milestone", "-p", "--project",
            "--recover", "-r", "--reviewer", "-T", "--template", "-t", "--title",
        ],
        _ => &[],
    }
}

/// Whether the next command runs: surely, perhaps (after `||` or `&&` behind a command whose
/// outcome isn't known, in an `if` or a loop, in a pipeline), or surely not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Runs {
    No,
    Maybe,
    Yes,
}

/// How the last command ended, as far as the line tells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Ok,
    Failed,
    Unknown,
}

impl Runs {
    /// Whether a command runs after `connector` (`&&`, `||`, `;`…) and a command that ended so.
    fn after(connector: &Token, status: Status) -> Runs {
        match (connector, status) {
            (Token::And, Status::Ok) | (Token::Or, Status::Failed) => Runs::Yes,
            (Token::And, Status::Failed) | (Token::Or, Status::Ok) => Runs::No,
            (Token::And | Token::Or, Status::Unknown) => Runs::Maybe,
            _ => Runs::Yes,
        }
    }
}

/// Where the shell is: `folder` None once it went somewhere the line doesn't say (`cd "$DIR"`,
/// a `cd` in an `if`); then a bare `gh pr view 12` names no PR until a `cd` it can follow.
#[derive(Clone, Debug)]
struct Place {
    folder: Option<PathBuf>,
    /// Where `cd -` goes back to.
    previous: Option<PathBuf>,
    /// `pushd`'s folders, for `popd`.
    pushed: Vec<PathBuf>,
}

/// What a line's `(`…`)` and `case` keep while inside them.
enum Context {
    /// A subshell: where it started (its `cd`s end with it) and whether it runs.
    Subshell { saved: Place, runs: Runs },
    Case(CaseAt),
}

#[derive(Clone, Copy, PartialEq)]
enum CaseAt {
    /// `case WORD` before `in`.
    Header,
    /// A pattern, up to its `)`.
    Pattern,
    /// An item's commands, up to `;;`.
    Body,
}

/// Where `cd`'s argument leads.
enum To {
    Known(PathBuf),
    /// Somewhere the line doesn't say: `cd "$DIR"`, `cd $(git rev-parse --show-toplevel)`.
    Unknown,
    /// Nowhere: a folder that isn't there, or one the call's output says it couldn't go to.
    Fails,
}

/// `GH_REPO` (or `-R`) as a command line sets it: unset, a repo, or one it doesn't spell out
/// (`GH_REPO=$R`), which names no PR.
type RepoArg = Result<Option<String>, ()>;

/// The folder Claude Code's Bash tool runs in, followed from one call to the next as it keeps
/// it, and the PRs each tool call named. Commands are read as the shell runs them
/// (`command_line::tokens`): only a `gh`/`glab` where a command starts counts (`echo gh pr
/// view 12` names nothing), never in a heredoc's body or a `$(…)`; `cd` is followed only to a
/// folder that's there (and that the call's output doesn't say it couldn't go to), `&&` and
/// `||` as the shell has them, a subshell's `cd` ending with it. Somewhere the line doesn't
/// spell out leaves the rest of the call naming no bare numbers; the next call starts again in
/// the thread's folder. When in doubt it names nothing: a PR missed beats one made up.
pub struct Shell {
    /// Where the next call starts.
    pub folder: PathBuf,
    /// The thread's folder: where a call starts after one that went somewhere unknown.
    home: PathBuf,
    previous: Option<PathBuf>,
    pushed: Vec<PathBuf>,
    is_dir: Box<dyn Fn(&Path) -> bool>,
}

impl Shell {
    /// Starting in the thread's folder.
    pub fn new(folder: &Path) -> Shell {
        Shell::with_folders(folder, |p| p.is_dir())
    }

    /// `new`, with which folders are there told by `is_dir` (tests).
    pub fn with_folders(folder: &Path, is_dir: impl Fn(&Path) -> bool + 'static) -> Shell {
        Shell { folder: folder.to_path_buf(), home: folder.to_path_buf(), previous: None, pushed: vec![], is_dir: Box::new(is_dir) }
    }

    /// The PRs a tool call named: the ones it changed or checked out (worked on), and the
    /// ones it looked at (`gh pr view 103`) or that came up in it (links in what it was given
    /// or printed). A call that changed one makes the links it printed worked on too (`gh pr
    /// create` prints its new PR's).
    pub fn named(&mut self, tool: &str, input: &str, result: &str) -> Vec<Named> {
        let v: Value = serde_json::from_str(input).unwrap_or_default();
        let mention = |text: &str| Link::find(text).into_iter().map(|l| Named { target: Target::Link(l), worked: false }).collect::<Vec<_>>();
        if tool == "Bash" {
            let Some(command) = v["command"].as_str() else { return mention(&format!("{input}\n{result}")) };
            let mut named = self.command(command, result);
            if let Some(reset) = result.lines().find_map(|l| l.trim().strip_prefix("Shell cwd was reset to ")) {
                self.folder = PathBuf::from(reset.trim());
            }
            let worked = named.iter().any(|n| n.worked);
            let printed = Link::find(result);
            if worked && !printed.is_empty() && command.contains("gh stack") {
                named.retain(|n| !matches!(n.target, Target::CurrentBranch { .. }));
            }
            named.extend(printed.into_iter().map(|l| Named { target: Target::Link(l), worked }));
            named.extend(mention(input));
            return unique(named);
        }
        let name = tool.to_lowercase();
        let writes = ["create", "merge", "update", "review", "comment", "close", "edit", "request"];
        if !name.starts_with("mcp__")
            || !(name.contains("pull_request") || name.contains("merge_request"))
            || !writes.iter().any(|w| name.contains(w))
            || name.contains("get_")
            || name.contains("list_")
            || name.contains("search_")
        {
            return mention(&format!("{input}\n{result}"));
        }
        let mut targets: Vec<Named> = Link::find(&format!("{input}\n{result}")).into_iter().map(|l| Named { target: Target::Link(l), worked: true }).collect();
        let number = ["pullNumber", "pull_number", "pr_number", "number", "merge_request_iid", "iid"]
            .iter()
            .find_map(|k| v[*k].as_u64().or_else(|| v[*k].as_str().and_then(|s| s.parse().ok())));
        if let Some(n) = number {
            let repo = match (v["owner"].as_str(), v["repo"].as_str()) {
                (Some(o), Some(r)) => Some(format!("{o}/{r}")),
                _ => v["project_id"].as_str().map(str::to_string),
            };
            let target = Target::Number { number: n, repo, gitlab: name.contains("merge_request"), folder: self.folder.clone() };
            targets.push(Named { target, worked: true });
        }
        unique(targets)
    }

    /// The PRs a command line names, following its `cd`s; `result` is what it printed.
    fn command(&mut self, command: &str, result: &str) -> Vec<Named> {
        let mut named = vec![];
        let mut place = Place { folder: Some(self.folder.clone()), previous: self.previous.clone(), pushed: self.pushed.clone() };
        let mut contexts: Vec<Context> = vec![];
        // Inside an `if`, a loop, a `case` or a function: what runs there may not.
        let mut conditional = 0usize;
        let mut words: Vec<Word> = vec![];
        // `for x in …`, `function f`: words that aren't a command.
        let mut header = false;
        let (mut connector, mut status) = (Token::Then, Status::Unknown);
        // In a chain of `&&` behind a command whose outcome isn't known, and where it started.
        let (mut chained, mut chain_start) = (false, place.folder.clone());
        let scope = |contexts: &[Context]| contexts.iter().filter_map(|c| if let Context::Subshell { runs, .. } = c { Some(*runs) } else { None }).min().unwrap_or(Runs::Yes);
        'tokens: for token in tokens(command).into_iter().chain([Token::Then]) {
            // A `case`'s word and patterns aren't commands; its items' commands are.
            if let Some(Context::Case(at)) = contexts.last_mut() {
                match (*at, &token) {
                    (CaseAt::Header, Token::Word(w)) => {
                        if w.literal && w.text == "in" {
                            *at = CaseAt::Pattern;
                        }
                        continue;
                    }
                    (CaseAt::Header, _) => continue,
                    (CaseAt::Pattern, Token::Word(w)) if w.literal && w.text == "esac" => {
                        contexts.pop();
                        conditional = conditional.saturating_sub(1);
                        status = Status::Unknown;
                        continue;
                    }
                    (CaseAt::Pattern, Token::Close) => {
                        *at = CaseAt::Body;
                        connector = Token::Then;
                        continue;
                    }
                    (CaseAt::Pattern, _) => continue,
                    (CaseAt::Body, _) => {}
                }
            }
            if let Token::Word(w) = token {
                // Reserved words where a command starts.
                if words.is_empty() && !header && w.literal {
                    match w.text.as_str() {
                        "if" | "while" | "until" => {
                            conditional += 1;
                            continue;
                        }
                        "then" | "do" | "else" | "elif" | "!" | "{" | "}" => continue,
                        "fi" | "done" => {
                            conditional = conditional.saturating_sub(1);
                            status = Status::Unknown;
                            continue;
                        }
                        "esac" => {
                            if matches!(contexts.last(), Some(Context::Case(_))) {
                                contexts.pop();
                                conditional = conditional.saturating_sub(1);
                            }
                            status = Status::Unknown;
                            continue;
                        }
                        "for" | "select" => {
                            conditional += 1;
                            header = true;
                            continue;
                        }
                        "case" => {
                            conditional += 1;
                            contexts.push(Context::Case(CaseAt::Header));
                            continue;
                        }
                        // A function's body runs when it's called, if ever, and where it ends
                        // isn't followed: the rest of the line only perhaps runs, its `cd`s
                        // anywhere.
                        "function" => {
                            conditional += 1;
                            header = true;
                            place.folder = None;
                            continue;
                        }
                        _ => {}
                    }
                }
                if words.is_empty() && !header && w.text.ends_with("()") {
                    conditional += 1;
                    header = true;
                    place.folder = None;
                    continue;
                }
                if !header {
                    words.push(w);
                }
                continue;
            }
            // An operator: the command before it is whole.
            if !words.is_empty() {
                let mut runs = scope(&contexts).min(Runs::after(&connector, status));
                // A pipeline's commands run in subshells (zsh's last one aside), `&`'s too.
                let aside = conditional > 0 || matches!(connector, Token::Pipe) || matches!(token, Token::Pipe | Token::Background);
                // `gh pr checkout 1 && cd web && gh pr view 2`: what comes after in the chain
                // runs only if the `cd` did, so it runs in web; past the chain, perhaps not.
                if runs == Runs::Maybe && !aside && matches!(connector, Token::And) && scope(&contexts) == Runs::Yes {
                    runs = Runs::Yes;
                    chained = true;
                }
                if aside {
                    runs = runs.min(Runs::Maybe);
                }
                let words = std::mem::take(&mut words);
                if runs != Runs::No {
                    match self.simple(&words, runs, &mut place, result, &mut named) {
                        Some(s) => status = s,
                        // `exit`: nothing after it runs (in a subshell, nothing more of it).
                        None => match contexts.iter_mut().rev().find_map(|c| if let Context::Subshell { runs, .. } = c { Some(runs) } else { None }) {
                            Some(r) => *r = Runs::No,
                            None => break 'tokens,
                        },
                    }
                }
            }
            header = false;
            // The chain ended: whether its `cd`s ran isn't known.
            if chained && !matches!(token, Token::And | Token::Or | Token::Pipe) {
                chained = false;
                if place.folder != chain_start {
                    place.folder = None;
                }
            }
            if !chained {
                chain_start = place.folder.clone();
            }
            match token {
                Token::And | Token::Or | Token::Pipe => connector = token,
                Token::Then | Token::Background => connector = Token::Then,
                Token::CaseEnd => {
                    connector = Token::Then;
                    if let Some(Context::Case(at)) = contexts.last_mut() {
                        *at = CaseAt::Pattern;
                    }
                }
                Token::Open => {
                    let mut runs = scope(&contexts).min(Runs::after(&connector, status));
                    if conditional > 0 || matches!(connector, Token::Pipe) {
                        runs = runs.min(Runs::Maybe);
                    }
                    contexts.push(Context::Subshell { saved: place.clone(), runs });
                    (connector, status) = (Token::Then, Status::Unknown);
                }
                Token::Close => {
                    if let Some(Context::Subshell { .. }) = contexts.last() {
                        if let Some(Context::Subshell { saved, .. }) = contexts.pop() {
                            place = saved;
                        }
                    }
                    status = Status::Unknown;
                }
                Token::Word(_) => {}
            }
        }
        // Somewhere unknown: the next call starts where the thread does, not there.
        self.folder = place.folder.unwrap_or_else(|| self.home.clone());
        (self.previous, self.pushed) = (place.previous, place.pushed);
        named
    }

    /// One simple command (no `;`, `&&`, `|`) that runs (`runs`: perhaps): the PR it names
    /// added to `named`, or where its `cd` goes. How it ended, as far as it's known; None for
    /// `exit`.
    fn simple(&self, words: &[Word], runs: Runs, place: &mut Place, result: &str, named: &mut Vec<Named>) -> Option<Status> {
        let Some((at, env_repo)) = command_at(words) else { return Some(Status::Unknown) };
        let Some(name) = words.get(at).filter(|w| w.literal) else { return Some(Status::Unknown) };
        let args = &words[at + 1..];
        match name.text.as_str() {
            "cd" | "pushd" | "popd" => return Some(self.cd(&name.text, args, runs, place, result)),
            "true" | ":" => return Some(Status::Ok),
            "false" => return Some(Status::Failed),
            "exit" | "return" if runs == Runs::Yes => return None,
            _ => {}
        }
        let found = match name.text.rsplit('/').next().unwrap_or("") {
            "gh" => self.forge_command(args, false, env_repo, place.folder.as_deref()),
            "glab" => self.forge_command(args, true, env_repo, place.folder.as_deref()),
            _ => None,
        };
        named.extend(found);
        Some(Status::Unknown)
    }

    /// The PR `gh …` (`glab …`) names with these arguments, run in `folder` (None: unknown).
    fn forge_command(&self, args: &[Word], gitlab: bool, env_repo: RepoArg, folder: Option<&Path>) -> Option<Named> {
        let first = args.first().filter(|w| w.literal)?;
        match (gitlab, first.text.as_str()) {
            // gh's own alias: `gh co 12` is `gh pr checkout 12`.
            (false, "co") => {
                let target = self.pr_named(&args[1..], "checkout", env_repo, false, folder)?;
                Some(Named { target, worked: true })
            }
            (false, "pr") | (true, "mr") => {
                // `gh pr -R o/r view 12`: `-R` is every verb's, before it too.
                let mut repo = env_repo;
                let mut i = 1;
                while let Some(r) = repo_flag(args, &mut i) {
                    repo = r;
                }
                let verb = args.get(i).filter(|w| w.literal)?.text.as_str();
                let worked = match gitlab {
                    false if GH_WRITES.contains(&verb) => true,
                    false if GH_READS.contains(&verb) => false,
                    true if GLAB_WRITES.contains(&verb) => true,
                    true if GLAB_READS.contains(&verb) => false,
                    _ => return None,
                };
                let target = self.pr_named(&args[i + 1..], verb, repo, gitlab, folder)?;
                // Looking at the branch's own PR (`gh pr view`) says nothing new: no lookup.
                (worked || !matches!(target, Target::CurrentBranch { .. })).then_some(Named { target, worked })
            }
            (false, "stack") if args.get(1).is_some_and(|v| v.literal && STACK_WRITES.contains(&v.text.as_str())) => {
                Some(Named { target: Target::CurrentBranch { repo: None, gitlab: false, folder: folder?.to_path_buf() }, worked: true })
            }
            (false, "api") => {
                let texts: Vec<String> = args[1..].iter().map(|w| w.text.clone()).collect();
                let (number, repo) = api_target(&texts)?;
                let folder = folder.map_or_else(|| self.home.clone(), Path::to_path_buf);
                Some(Named { target: Target::Number { number, repo: Some(repo), gitlab: false, folder }, worked: true })
            }
            _ => None,
        }
    }

    /// The PR `gh pr <verb> …`'s arguments name; None when it can't be told (an argument or
    /// repo that expands, a folder not known).
    fn pr_named(&self, args: &[Word], verb: &str, mut repo: RepoArg, gitlab: bool, folder: Option<&Path>) -> Option<Target> {
        let takes_value = value_flags(gitlab, verb);
        let mut positional: Vec<&Word> = vec![];
        // `gh pr create --head x`: the PR of branch x.
        let mut head: Option<&Word> = None;
        let mut i = 0;
        while i < args.len() {
            if let Some(r) = repo_flag(args, &mut i) {
                repo = r;
                continue;
            }
            let a = &args[i];
            i += 1;
            let text = a.text.as_str();
            if text == "--" && a.literal {
                positional.extend(&args[i..]);
                break;
            }
            if !a.literal || !text.starts_with('-') || text == "-" {
                positional.push(a);
            } else if text.starts_with("--") {
                // `--flag=value` carries its value; `--flag value` takes the next word.
                if !text.contains('=') && takes_value.contains(&text) {
                    if text == "--head" && !gitlab {
                        head = args.get(i);
                    }
                    i += 1;
                }
            } else {
                // `-s`, `-sd` (switches together), `-b text`, `-btext`, `-sR o/r`: the first
                // that takes a value takes the rest of the word, or the next word.
                for (k, c) in text.char_indices().skip(1) {
                    if c != 'R' && !takes_value.contains(&format!("-{c}").as_str()) {
                        continue;
                    }
                    let rest = &text[k + c.len_utf8()..];
                    let value = if rest.is_empty() {
                        i += 1;
                        args.get(i - 1).filter(|w| w.literal).map(|w| w.text.clone()).ok_or(())
                    } else {
                        Ok(rest.trim_start_matches('=').to_string())
                    };
                    match c {
                        'R' => repo = value.map(Some),
                        'H' if verb == "create" && !gitlab && rest.is_empty() => head = args.get(i - 1),
                        _ => {}
                    }
                    break;
                }
            }
        }
        let first = match (positional.first().copied(), head) {
            (Some(w), _) | (None, Some(w)) => w,
            (None, None) => return Some(Target::CurrentBranch { repo: repo.ok()?, gitlab, folder: folder?.to_path_buf() }),
        };
        if !first.literal {
            return None;
        }
        if let Some(link) = Link::find(&first.text).into_iter().next() {
            return Some(Target::Link(link));
        }
        let repo = repo.ok()?;
        // With a repo named the folder doesn't matter; without, it says whose PR it is.
        let folder = match (&repo, folder) {
            (_, Some(f)) => f.to_path_buf(),
            (Some(_), None) => self.home.clone(),
            (None, None) => return None,
        };
        let digits = first.text.strip_prefix('#').or_else(|| first.text.strip_prefix('!')).unwrap_or(&first.text);
        Some(match digits.parse::<u64>() {
            Ok(number) if number > 0 => Target::Number { number, repo, gitlab, folder },
            _ => Target::Branch { branch: first.text.clone(), repo, gitlab, folder },
        })
    }

    /// `cd`, `pushd` or `popd` with its arguments: `cd -` goes back, `--` ends its options. It
    /// goes only to a folder that's there, which the call's output doesn't say it couldn't go to.
    fn cd(&self, how: &str, args: &[Word], runs: Runs, place: &mut Place, result: &str) -> Status {
        let home = || std::env::var_os("HOME").map(PathBuf::from);
        let mut rest = args.iter().skip_while(|a| a.literal && a.text.len() > 1 && a.text.starts_with('-') && a.text != "--" && !a.text[1..].starts_with(|c: char| c.is_ascii_digit()));
        let mut to = rest.next();
        if to.is_some_and(|w| w.literal && w.text == "--") {
            to = rest.next();
        }
        let known = |p: Option<PathBuf>| p.map_or(To::Unknown, To::Known);
        let mut target = if rest.next().is_some() {
            // zsh's `cd old new`.
            To::Unknown
        } else {
            match (how, to) {
                ("popd" | "pushd", None) => place.pushed.last().cloned().map_or(To::Fails, To::Known),
                ("popd", Some(_)) => To::Unknown,
                (_, None) => known(home()),
                (_, Some(w)) if !w.literal => To::Unknown,
                (_, Some(w)) => match w.text.as_str() {
                    "-" => known(place.previous.clone()),
                    "~" => known(home()),
                    t if t.starts_with("~/") => known(home().map(|h| h.join(&t[2..]))),
                    t if t.starts_with(['~', '+', '-']) => To::Unknown,
                    t if t.starts_with('/') => To::Known(PathBuf::from(t)),
                    t => known(place.folder.as_ref().map(|f| f.join(t))),
                },
            }
        };
        if let To::Known(p) = &target {
            let p = crate::github::normalize(p);
            let said = to.map(|w| w.text.as_str()).unwrap_or("");
            target = if (self.is_dir)(&p) && !says_cd_failed(result, said) { To::Known(p) } else { To::Fails };
        }
        match (target, runs) {
            (To::Fails, Runs::Yes) => Status::Failed,
            (To::Fails, _) => Status::Unknown,
            (To::Known(p), Runs::Yes) => {
                let old = place.folder.replace(p);
                match (how, to) {
                    ("popd", _) => {
                        place.pushed.pop();
                    }
                    ("pushd", None) => {
                        place.pushed.pop();
                        place.pushed.extend(old.clone());
                    }
                    ("pushd", _) => place.pushed.extend(old.clone()),
                    _ => {}
                }
                place.previous = old;
                Status::Ok
            }
            (To::Known(p), _) => {
                if place.folder.as_ref() != Some(&p) {
                    place.folder = None;
                }
                Status::Unknown
            }
            (To::Unknown, runs) => {
                place.previous = place.folder.take();
                if runs == Runs::Yes { Status::Ok } else { Status::Unknown }
            }
        }
    }
}

/// Whether a call's output says a `cd` to `target` failed: zsh's `cd: no such file or
/// directory: x`, bash's `cd: x: No such file or directory`.
fn says_cd_failed(result: &str, target: &str) -> bool {
    result.lines().any(|l| {
        let low = l.to_lowercase();
        (low.contains("cd:") || low.contains("pushd:"))
            && ["no such file or directory", "not a directory", "permission denied"].iter().any(|e| low.contains(e))
            && (target.is_empty() || l.contains(target))
    })
}

/// `-R x`, `--repo x`, `--repo=x`, `-Rx`, `-R=x` at `args[*i]`: the repo (Err when it expands),
/// past it. None when it isn't one.
fn repo_flag(args: &[Word], i: &mut usize) -> Option<RepoArg> {
    let a = args.get(*i).filter(|a| a.literal)?;
    if a.text == "-R" || a.text == "--repo" {
        *i += 2;
        return Some(args.get(*i - 1).filter(|w| w.literal).map(|w| Some(w.text.clone())).ok_or(()));
    }
    let attached = a.text.strip_prefix("--repo=").or_else(|| a.text.strip_prefix("-R=")).or_else(|| a.text.strip_prefix("-R").filter(|r| !r.is_empty()))?;
    *i += 1;
    Some(Ok(Some(attached.to_string())))
}

/// Where a simple command's command is, past variable assignments and what only runs it
/// (`env`, `command`, `sudo`, `nohup`, `timeout 60`…), and `GH_REPO` as it was set there (the
/// last one; empty: unset). None when it runs nothing it names (`command -v gh`, `env -C dir`).
fn command_at(words: &[Word]) -> Option<(usize, RepoArg)> {
    let mut repo: RepoArg = Ok(None);
    let mut i = 0;
    // Options: those in `value` take the next word; one in `stop` makes it nothing to read.
    let options = |i: &mut usize, value: &str, long_value: &[&str], stop: &str| -> bool {
        while let Some(w) = words.get(*i).filter(|w| w.literal && w.text.starts_with('-') && w.text.len() > 1) {
            *i += 1;
            if w.text == "--" {
                break;
            }
            if let Some(long) = w.text.strip_prefix("--") {
                // `env --chdir`, `--split-string`: where it runs, what it runs, aren't followed.
                if !stop.is_empty() && ["chdir", "split-string"].iter().any(|s| long.starts_with(s)) {
                    return false;
                }
                if !long.contains('=') && long_value.contains(&long) {
                    *i += 1;
                }
                continue;
            }
            for (k, c) in w.text.char_indices().skip(1) {
                if stop.contains(c) {
                    return false;
                }
                if value.contains(c) {
                    if k + 1 == w.text.len() {
                        *i += 1;
                    }
                    break;
                }
            }
        }
        true
    };
    loop {
        let w = words.get(i)?;
        let assignment = w.text.split_once('=').filter(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !n.starts_with(|c: char| c.is_ascii_digit()));
        if let Some((name, value)) = assignment {
            if name == "GH_REPO" {
                repo = if !w.literal { Err(()) } else if value.is_empty() { Ok(None) } else { Ok(Some(value.to_string())) };
            }
            i += 1;
            continue;
        }
        if !w.literal {
            return Some((i, repo));
        }
        i += 1;
        let ok = match w.text.as_str() {
            "command" => options(&mut i, "", &[], "vV"),
            "builtin" | "nohup" | "noglob" | "nocorrect" | "time" => options(&mut i, "", &[], ""),
            "exec" => options(&mut i, "a", &[], ""),
            "env" => {
                while words.get(i).is_some_and(|w| w.literal && w.text == "-") {
                    i += 1;
                }
                options(&mut i, "uP", &["unset"], "CS")
            }
            "sudo" | "doas" => options(&mut i, "ughpCDRTUrt", &["user", "group", "host", "prompt", "close-from", "chdir", "role", "type", "other-user", "command-timeout"], ""),
            "nice" => options(&mut i, "n", &["adjustment"], ""),
            "timeout" | "gtimeout" => {
                let ok = options(&mut i, "sk", &["signal", "kill-after"], "");
                // Its duration.
                i += 1;
                ok
            }
            _ => return Some((i - 1, repo)),
        };
        if !ok {
            return None;
        }
    }
}

const GH_WRITES: &[&str] = &["create", "merge", "edit", "ready", "close", "reopen", "review", "comment", "update-branch", "lock", "unlock", "checkout", "revert"];
const GH_READS: &[&str] = &["view", "diff", "checks"];
const STACK_WRITES: &[&str] = &["submit", "merge", "sync", "push", "link", "rebase", "unstack"];
const GLAB_WRITES: &[&str] = &["create", "merge", "update", "close", "reopen", "approve", "unapprove", "note", "rebase", "revoke", "checkout"];
const GLAB_READS: &[&str] = &["view", "diff"];

/// `-R`'s repo, `[HOST/]OWNER/REPO` or a URL, as (host, path): GitHub's host unless it names
/// one (a first part with a dot in it); GitLab's for `glab`.
pub fn repo_arg(repo: &str, gitlab: bool) -> Option<(String, String)> {
    let repo = repo.trim().trim_start_matches("https://").trim_start_matches("http://").trim_end_matches('/').trim_end_matches(".git");
    let parts: Vec<&str> = repo.split('/').filter(|p| !p.is_empty()).collect();
    let (host, path) = match parts.first() {
        Some(h) if h.contains('.') && parts.len() >= 3 => (h.to_lowercase(), parts[1..].join("/")),
        _ => ((if gitlab { "gitlab.com" } else { "github.com" }).to_string(), parts.join("/")),
    };
    (path.split('/').count() >= 2).then_some((host, path))
}

fn unique(named: Vec<Named>) -> Vec<Named> {
    let mut seen: Vec<Named> = vec![];
    for n in named {
        // Worked on beats looked at, for the same PR.
        match seen.iter_mut().find(|s| s.target == n.target) {
            Some(s) => s.worked |= n.worked,
            None => seen.push(n),
        }
    }
    seen
}

fn api_target(args: &[String]) -> Option<(u64, String)> {
    let path = args.iter().find(|a| a.contains("/pulls/"))?;
    let after = path.split("repos/").nth(1)?;
    let mut parts = after.split('/');
    let (owner, repo, pulls, number) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    if pulls != "pulls" {
        return None;
    }
    let number: u64 = number.parse().ok()?;
    let mut method = "GET".to_string();
    for (i, a) in args.iter().enumerate() {
        if (a == "-X" || a == "--method") && i + 1 < args.len() {
            method = args[i + 1].to_uppercase();
        }
        if let Some(m) = a.strip_prefix("--method=") {
            method = m.to_uppercase();
        }
        if ["-f", "-F", "--field", "--raw-field", "--input"].contains(&a.as_str()) && method == "GET" {
            method = "POST".into();
        }
    }
    (method != "GET").then(|| (number, format!("{owner}/{repo}")))
}

/// Words of a command line, quotes taken off: enough to read `gh` arguments.
pub fn shell_words(text: &str) -> Vec<String> {
    let (mut words, mut current, mut quote, mut in_word) = (vec![], String::new(), None::<char>, false);
    for c in text.chars() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else {
                current.push(c);
            }
        } else if c == '"' || c == '\'' {
            quote = Some(c);
            in_word = true;
        } else if c.is_whitespace() {
            if in_word {
                words.push(std::mem::take(&mut current));
            }
            in_word = false;
        } else {
            current.push(c);
            in_word = true;
        }
    }
    if in_word {
        words.push(current);
    }
    words
}

// MARK: Looking them up

#[derive(Clone, Debug, PartialEq)]
pub struct PullRequest {
    /// Its repo (host and path as the repo was asked for, or as its URL spells them), number and URL.
    pub link: Link,
    pub title: String,
    pub author: Option<String>,
    pub draft: bool,
    pub head: String,
    pub base: String,
    /// `open`, `merged`, `closed`.
    pub state: String,
    /// `approved`, `changesRequested`, `required` or empty.
    pub review: String,
    /// `passing`, `failing`, `pending` or empty.
    pub checks: String,
    /// What GitHub says stands between it and merging: `CLEAN`, `BLOCKED`, `BEHIND`, `DIRTY`
    /// (conflicts), `UNSTABLE` (failing checks that aren't required), `DRAFT`.
    pub merge_status: Option<String>,
    /// Auto-merge is on: it merges by itself once checks and reviews allow.
    pub auto_merge: bool,
    /// ISO 8601, as the forge gave it.
    pub updated_at: Option<String>,
    /// Opened by the account the forge's CLI is signed in with.
    pub is_mine: bool,
    pub review_requested_from_me: bool,
    pub in_merge_queue: bool,
    pub merged_at: Option<String>,
    /// Its place in one of GitHub's own stacks (`gh stack`), when it's in one.
    pub stack: Option<StackPlace>,
}

/// Which of a repo's GitHub stacks a PR is in, how many PRs it has, and where this one sits:
/// 1 is the bottom, on the stack's base branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StackPlace {
    pub number: u64,
    pub size: u64,
    pub position: u64,
}

impl PullRequest {
    /// A PR with only what identifies it; the rest empty, open.
    pub fn new(link: Link, head: &str, base: &str) -> PullRequest {
        PullRequest {
            link,
            title: String::new(),
            author: None,
            draft: false,
            head: head.into(),
            base: base.into(),
            state: "open".into(),
            review: String::new(),
            checks: String::new(),
            merge_status: None,
            auto_merge: false,
            updated_at: None,
            is_mine: false,
            review_requested_from_me: false,
            in_merge_queue: false,
            merged_at: None,
            stack: None,
        }
    }

    /// `host/owner/repo#12`, the path lowercased.
    pub fn id(&self) -> String {
        self.link.id()
    }

    pub fn number(&self) -> u64 {
        self.link.number
    }

    pub fn is_open(&self) -> bool {
        self.state == "open"
    }

    pub fn remote(&self) -> GitRemote {
        self.link.remote()
    }

    /// Whether it's in the repo `remote` points at (case aside).
    pub fn is_in(&self, remote: &GitRemote) -> bool {
        remote.same_repo(&self.link.host, &self.link.path)
    }

    /// Seconds since 1970 it was last updated, for sorting.
    pub fn updated_seconds(&self) -> f64 {
        self.updated_at.as_deref().and_then(crate::library::parse_iso).unwrap_or(f64::MIN)
    }
}

impl Link {
    /// The link to PR `number` in `remote`; its URL made up unless given.
    pub fn to(remote: &GitRemote, number: u64, url: Option<&str>) -> Link {
        let gitlab = remote.forge == Some(Forge::GitLab);
        let kind = if gitlab { "/-/merge_requests/" } else { "/pull/" };
        Link {
            host: remote.host.clone(),
            path: remote.path.clone(),
            number,
            url: url.map(str::to_string).unwrap_or_else(|| format!("https://{}/{}{kind}{number}", remote.host, remote.path)),
            gitlab,
        }
    }

    pub fn remote(&self) -> GitRemote {
        GitRemote::new(&self.host, &self.path, Some(if self.gitlab { Forge::GitLab } else { Forge::GitHub }))
    }

    /// Its number as its forge writes it: `#12` (GitHub), `!12` (GitLab, where `#` is an issue).
    pub fn reference(&self) -> String {
        format!("{}{}", if self.gitlab { '!' } else { '#' }, self.number)
    }

    /// Whether `pull` is the PR this links to.
    pub fn matches(&self, pull: &PullRequest) -> bool {
        pull.link.number == self.number && self.remote().same_repo(&pull.link.host, &pull.link.path)
    }
}

/// What `gh pr view --json` is asked for: all `from_github` reads that it has (gh 2.102 has no
/// `isInMergeQueue`, and asking for a field it doesn't know fails the call; GitHub's PRs are
/// looked up through `GitHubClient::look_up`'s GraphQL, which has it).
pub const FIELDS: &str = "number,title,url,author,isDraft,headRefName,baseRefName,updatedAt,reviewDecision,statusCheckRollup,state,mergeStateStatus,autoMergeRequest,mergedAt";

/// A PR as `gh pr view` (or `glab mr view`) tells it now; an error when the CLI can't.
/// `YH_MOCK_PULLS=<file.json>` reads them from a file instead (see `mock_pulls`).
pub fn look_up(link: &Link, path_env: Option<&str>) -> Result<PullRequest, String> {
    if let Some(mock) = mock_pulls() {
        return mock?.into_iter().find(|p| link.matches(p)).ok_or_else(|| "not in the mock file".to_string());
    }
    let (tool, args): (&str, Vec<String>) = if link.gitlab {
        ("glab", vec!["mr".into(), "view".into(), link.url.clone(), "--output".into(), "json".into()])
    } else {
        ("gh", vec!["pr".into(), "view".into(), link.url.clone(), "--json".into(), FIELDS.into()])
    };
    let mut command = Command::new(tool);
    command.args(&args).current_dir(std::env::temp_dir());
    // The login shell's environment: opened from the Dock the app's own PATH has no Homebrew,
    // so `gh` and `glab` aren't found (and their tokens' variables are missing).
    crate::shell_env::apply(&mut command);
    if let Some(p) = path_env {
        command.env("PATH", p);
    }
    let output = command.output().map_err(|e| format!("{tool}: {e}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }
    let v: Value = serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())?;
    Ok(if link.gitlab { from_gitlab(link, &v) } else { from_github(link, &v) })
}

fn from_github(link: &Link, v: &Value) -> PullRequest {
    let checks = v["statusCheckRollup"].as_array().map(|runs| {
        let states: Vec<String> =
            runs.iter().map(|r| r["conclusion"].as_str().filter(|c| !c.is_empty()).or(r["state"].as_str()).or(r["status"].as_str()).unwrap_or("").to_uppercase()).collect();
        if states.is_empty() {
            ""
        } else if states.iter().any(|s| ["FAILURE", "ERROR", "CANCELLED", "TIMED_OUT", "ACTION_REQUIRED"].contains(&s.as_str())) {
            "failing"
        } else if states.iter().any(|s| ["PENDING", "IN_PROGRESS", "QUEUED", "EXPECTED", ""].contains(&s.as_str())) {
            "pending"
        } else {
            "passing"
        }
    });
    PullRequest {
        link: link.clone(),
        title: v["title"].as_str().unwrap_or("").to_string(),
        author: v["author"]["login"].as_str().map(str::to_string),
        draft: v["isDraft"].as_bool().unwrap_or(false),
        head: v["headRefName"].as_str().unwrap_or("").to_string(),
        base: v["baseRefName"].as_str().unwrap_or("").to_string(),
        state: v["state"].as_str().unwrap_or("OPEN").to_lowercase(),
        review: match v["reviewDecision"].as_str() {
            Some("APPROVED") => "approved",
            Some("CHANGES_REQUESTED") => "changesRequested",
            Some("REVIEW_REQUIRED") => "required",
            _ => "",
        }
        .into(),
        checks: checks.unwrap_or("").into(),
        merge_status: v["mergeStateStatus"].as_str().map(str::to_string),
        auto_merge: !v["autoMergeRequest"].is_null(),
        updated_at: v["updatedAt"].as_str().map(str::to_string),
        is_mine: false,
        review_requested_from_me: false,
        in_merge_queue: v["isInMergeQueue"].as_bool().unwrap_or(false),
        merged_at: v["mergedAt"].as_str().map(str::to_string),
        stack: None,
    }
}

fn from_gitlab(link: &Link, v: &Value) -> PullRequest {
    PullRequest {
        link: link.clone(),
        title: v["title"].as_str().unwrap_or("").to_string(),
        author: v["author"]["username"].as_str().map(str::to_string),
        draft: v["draft"].as_bool().or(v["work_in_progress"].as_bool()).unwrap_or(false),
        head: v["source_branch"].as_str().unwrap_or("").to_string(),
        base: v["target_branch"].as_str().unwrap_or("").to_string(),
        state: match v["state"].as_str() {
            Some("merged") => "merged",
            Some("closed") => "closed",
            _ => "open",
        }
        .into(),
        review: String::new(),
        checks: String::new(),
        merge_status: None,
        auto_merge: false,
        updated_at: v["updated_at"].as_str().map(str::to_string),
        is_mine: false,
        review_requested_from_me: false,
        in_merge_queue: false,
        merged_at: v["merged_at"].as_str().map(str::to_string),
        stack: None,
    }
}

/// The repo a folder's `origin` points at, as `host`, `owner/repo` and whether it's GitLab.
pub fn origin(folder: &Path) -> Option<(String, String, bool)> {
    let out = Command::new("git").args(["remote", "get-url", "origin"]).current_dir(folder).output().ok()?;
    let remote = GitRemote::parse(&String::from_utf8_lossy(&out.stdout))?;
    let gitlab = remote.host.contains("gitlab");
    Some((remote.host, remote.path, gitlab))
}

/// The current branch of a folder's checkout.
pub fn branch(folder: &Path) -> Option<String> {
    let out = Command::new("git").args(["rev-parse", "--abbrev-ref", "HEAD"]).current_dir(folder).output().ok()?;
    let b = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!b.is_empty() && b != "HEAD").then_some(b)
}

// MARK: The mock file

/// Development: `YH_MOCK_PULLS=<file.json>` serves pull requests from a file instead of
/// asking `gh`/`glab`, both for looking one up (`look_up`, `github::GitHubClient::fetch_links`)
/// and for a workspace's open PRs (`workspace::read_pulls`, which keeps the open ones whose
/// repo is one of the workspace's). The file is read again whenever it changes, so editing it
/// (a PR merged, one gone) shows at the next refresh. Two shapes:
///
/// - 0.0.x's list, one entry per PR:
///   `[{"repo": "github.com/acme/api", "number": 57, "title": "…", "head": "feature/login",
///   "base": "main", "draft": false, "review": "approved", "checks": "passing",
///   "state": "open", "author": "you", "mine": true}]`, optionally with `"reviewRequested"`,
///   `"mergeStatus": "BLOCKED"`, `"autoMerge"`, `"mergeQueue"`, `"ageMinutes": 90` and
///   `"stack": {"number": 4, "size": 3, "position": 1}` for a GitHub stack. `review` is
///   `approved|changesRequested|required|none`, `checks` `passing|failing|pending|none`,
///   `state` `open|merged|closed`; a `repo` whose host has `gitlab` in it is a GitLab project.
/// - An object of PR URLs to what `gh pr view --json …` prints: `{"<url>": {…}}`.
///
/// None when it isn't set; an error when the file can't be read or is neither shape.
pub fn mock_pulls() -> Option<Result<Vec<PullRequest>, String>> {
    let path = std::env::var("YH_MOCK_PULLS").ok().filter(|p| !p.is_empty())?;
    type Cached = Option<(String, Option<SystemTime>, Vec<PullRequest>)>;
    static CACHE: Mutex<Cached> = Mutex::new(None);
    let modified = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    if let Some((p, m, pulls)) = CACHE.lock().unwrap().as_ref() {
        if *p == path && *m == modified && modified.is_some() {
            return Some(Ok(pulls.clone()));
        }
    }
    let read = std::fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|text| parse_mock(&text));
    if let Ok(pulls) = &read {
        *CACHE.lock().unwrap() = Some((path, modified, pulls.clone()));
    }
    Some(read)
}

/// The mock file's contents (see `mock_pulls`). Unknown fields are ignored, and so are entries
/// without a repo and number.
pub fn parse_mock(text: &str) -> Result<Vec<PullRequest>, String> {
    let now = SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
    match serde_json::from_str::<Value>(text).map_err(|e| e.to_string())? {
        Value::Array(items) => Ok(items.iter().filter_map(|item| mock_item(item, now)).collect()),
        Value::Object(map) => Ok(map
            .iter()
            .filter_map(|(url, v)| {
                let link = Link::parse(url)?;
                Some(if link.gitlab { from_gitlab(&link, v) } else { from_github(&link, v) })
            })
            .collect()),
        _ => Err("the mock file is neither a list of PRs nor an object of URLs".into()),
    }
}

fn mock_item(item: &Value, now: f64) -> Option<PullRequest> {
    let repo = item["repo"].as_str()?;
    let number = item["number"].as_u64()?;
    let (host, path) = repo.split_once('/')?;
    let forge = if host.contains("gitlab") { Forge::GitLab } else { Forge::GitHub };
    let remote = GitRemote::new(host, path, Some(forge));
    let mut pull = PullRequest::new(Link::to(&remote, number, None), item["head"].as_str().unwrap_or(""), item["base"].as_str().unwrap_or("main"));
    let text = |k: &str| item[k].as_str().map(str::to_string);
    let flag = |k: &str| item[k].as_bool().unwrap_or(false);
    pull.title = text("title").unwrap_or_default();
    pull.author = text("author");
    pull.draft = flag("draft");
    pull.review = text("review").filter(|r| ["approved", "changesRequested", "required"].contains(&r.as_str())).unwrap_or_default();
    pull.checks = text("checks").filter(|c| ["passing", "failing", "pending"].contains(&c.as_str())).unwrap_or_default();
    pull.state = text("state").filter(|s| ["open", "merged", "closed"].contains(&s.as_str())).unwrap_or_else(|| "open".into());
    pull.is_mine = flag("mine");
    pull.review_requested_from_me = flag("reviewRequested");
    pull.merge_status = text("mergeStatus");
    pull.auto_merge = flag("autoMerge");
    pull.in_merge_queue = flag("mergeQueue");
    let age = item["ageMinutes"].as_f64().unwrap_or(0.0);
    pull.updated_at = Some(crate::library::iso((now - age * 60.0) as i64));
    if pull.state == "merged" {
        pull.merged_at = pull.updated_at.clone();
    }
    let stack = &item["stack"];
    if let (Some(n), Some(position)) = (stack["number"].as_u64(), stack["position"].as_u64()) {
        pull.stack = Some(StackPlace { number: n, size: stack["size"].as_u64().unwrap_or(position), position });
    }
    Some(pull)
}

/// A shell command (a `Bash` call's input) that changes or reads pull requests: the right
/// sidebar looks the thread's PRs up again after it.
pub fn touches_pull_requests(input_json: &str) -> bool {
    let v: serde_json::Value = serde_json::from_str(input_json).unwrap_or_default();
    let command = v["command"].as_str().unwrap_or("");
    ["gh pr", "gh stack", "glab mr", "git push", "gh api", "gh co "].iter().any(|c| command.contains(c)) || pushes(command)
}

/// Whether a command line runs `git push`, global options and all (`git -C app push`).
fn pushes(command: &str) -> bool {
    command.contains("push")
        && crate::command_line::simple_commands(command).iter().any(|words| {
            let Some((at, _)) = command_at(words) else { return false };
            if !words.get(at).is_some_and(|w| w.literal && w.text.rsplit('/').next() == Some("git")) {
                return false;
            }
            let mut i = at + 1;
            while let Some(w) = words.get(i).filter(|w| w.text.starts_with('-')) {
                // `-C dir`, `-c key=value` take the next word; `--git-dir=…` carries its own.
                i += if ["-C", "-c", "--git-dir", "--work-tree", "--namespace", "--exec-path", "--config-env"].contains(&w.text.as_str()) { 2 } else { 1 };
            }
            words.get(i).is_some_and(|w| w.text == "push")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The folders the tests' commands find: `/w` and some of its subfolders.
    const FOLDERS: &[&str] = &["/w", "/w/app", "/w/web", "/w/lib", "/w/app/sub", "/w/fallback"];

    fn test_shell(at: &str) -> Shell {
        Shell::with_folders(Path::new(at), |p| FOLDERS.iter().any(|f| Path::new(f) == p))
    }

    #[test]
    fn reads_the_mock_file() {
        let list = r#"[
            {"repo": "github.com/acme/api", "number": 57, "title": "Login", "head": "feature/login", "base": "main",
             "draft": true, "review": "approved", "checks": "passing", "state": "open", "author": "you", "mine": true,
             "ageMinutes": 90, "stack": {"number": 4, "size": 3, "position": 1}, "somethingNew": [1, 2]},
            {"repo": "gitlab.com/g/sub/hooks", "number": 3, "head": "x", "state": "merged", "review": "bogus"},
            {"repo": "nohost", "number": 1}
        ]"#;
        let pulls = parse_mock(list).unwrap();
        assert_eq!(pulls.len(), 2);
        let p = &pulls[0];
        assert_eq!((p.link.url.as_str(), p.head.as_str(), p.base.as_str()), ("https://github.com/acme/api/pull/57", "feature/login", "main"));
        assert!(p.draft && p.is_mine && p.is_open());
        assert_eq!((p.review.as_str(), p.checks.as_str()), ("approved", "passing"));
        assert_eq!(p.stack, Some(StackPlace { number: 4, size: 3, position: 1 }));
        assert!(p.updated_at.is_some());
        let m = &pulls[1];
        assert!(m.link.gitlab && m.link.url.ends_with("/g/sub/hooks/-/merge_requests/3"));
        assert_eq!((m.state.as_str(), m.review.as_str(), m.base.as_str()), ("merged", "", "main"));
        assert!(m.merged_at.is_some());

        let object = r#"{"https://github.com/o/r/pull/9": {"title": "T", "headRefName": "h", "baseRefName": "main", "state": "MERGED", "isDraft": false}}"#;
        let pulls = parse_mock(object).unwrap();
        assert_eq!((pulls[0].link.number, pulls[0].state.as_str(), pulls[0].head.as_str()), (9, "merged", "h"));
        assert!(Link::find("https://github.com/O/R/pull/9")[0].matches(&pulls[0]));
        assert!(parse_mock("3").is_err());
    }

    /// GitLab's MRs are `!12`; `gh pr view` is asked for `mergedAt` (merged PRs sort by it) and
    /// not for a field gh doesn't have.
    #[test]
    fn references_and_fields() {
        let links = Link::find("https://github.com/o/r/pull/12 https://gitlab.com/g/r/-/merge_requests/7");
        assert_eq!((links[0].reference().as_str(), links[1].reference().as_str()), ("#12", "!7"));
        assert!(FIELDS.split(',').any(|f| f == "mergedAt"));
        assert!(!FIELDS.contains("isInMergeQueue"));
    }

    #[test]
    fn finds_links() {
        let links = Link::find("see https://github.com/o/r/pull/12, and https://gitlab.com/g/s/r/-/merge_requests/3).");
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].path, "o/r");
        assert_eq!(links[0].number, 12);
        assert!(links[1].gitlab);
        assert_eq!(links[1].path, "g/s/r");
    }

    #[test]
    fn reads_commands() {
        let input = |c: &str| serde_json::json!({ "command": c }).to_string();
        let here = Path::new("/w/app");
        let named = |c: &str, result: &str| test_shell("/w/app").named("Bash", &input(c), result);
        let number = |n: u64, repo: Option<&str>| Target::Number { number: n, repo: repo.map(str::to_string), gitlab: false, folder: here.into() };
        let worked = |t: Target| Named { target: t, worked: true };
        let looked = |t: Target| Named { target: t, worked: false };
        assert_eq!(named("git status", ""), vec![]);
        assert_eq!(named("gh pr merge 57 -R o/r --squash", ""), vec![worked(number(57, Some("o/r")))]);
        assert_eq!(named("git push && gh pr create --fill", "https://github.com/o/r/pull/9\n").len(), 2);
        assert_eq!(named("gh api repos/o/r/pulls/5/merge -X PUT", ""), vec![worked(number(5, Some("o/r")))]);
        assert_eq!(named("gh api repos/o/r/pulls/5", ""), vec![]);
        let mcp = test_shell("/w/app").named("mcp__github__merge_pull_request", r#"{"owner":"o","repo":"r","pullNumber":4}"#, "");
        assert_eq!(mcp, vec![worked(number(4, Some("o/r")))]);
        // Only looked at: still named.
        assert_eq!(named("gh pr view 3", ""), vec![looked(number(3, None))]);
        assert_eq!(named("gh pr view", ""), vec![]);
        assert_eq!(named("gh pr view 3 --json title,url -q .url", "https://github.com/o/r/pull/3").len(), 2);
    }

    /// A bare number (`gh pr view 103`, `--repo`, `checkout`, `merge`), any flag before it, is
    /// the PR of the repo the command ran in: after a `cd`, in that call or an earlier one.
    #[test]
    fn bare_numbers_name_the_pr_of_the_folder_the_command_ran_in() {
        let input = |c: &str| serde_json::json!({ "command": c }).to_string();
        let mut shell = test_shell("/w");
        let at = |n: u64, repo: Option<&str>, folder: &str| Target::Number { number: n, repo: repo.map(str::to_string), gitlab: false, folder: folder.into() };
        assert_eq!(shell.named("Bash", &input("gh pr view 103"), "")[0], Named { target: at(103, None, "/w"), worked: false });
        assert_eq!(shell.named("Bash", &input("cd app && gh pr checkout 104"), "")[0], Named { target: at(104, None, "/w/app"), worked: true });
        // The `cd` stays for the next call.
        assert_eq!(shell.named("Bash", &input("gh pr merge --squash -t 'Ship 9' 105 --delete-branch"), "")[0].target, at(105, None, "/w/app"));
        assert_eq!(shell.named("Bash", &input("gh pr view 106 --repo github.com/o/r"), "")[0].target, at(106, Some("github.com/o/r"), "/w/app"));
        assert_eq!(shell.named("Bash", &input("GH_REPO=o/r gh pr diff '#107'"), "")[0].target, at(107, Some("o/r"), "/w/app"));
        assert_eq!(shell.named("Bash", &input("cd ../web; gh pr comment -b 'see 5' 108"), "")[0].target, at(108, None, "/w/web"));
        assert_eq!(shell.named("Bash", &input("ls"), "Shell cwd was reset to /w\n").len(), 0);
        assert_eq!(shell.named("Bash", &input("gh pr merge feature/x"), "")[0].target, Target::Branch { branch: "feature/x".into(), repo: None, gitlab: false, folder: "/w".into() });
        assert_eq!(repo_arg("github.com/o/r", false), Some(("github.com".into(), "o/r".into())));
        assert_eq!(repo_arg("https://ghe.acme.com/o/r.git", false), Some(("ghe.acme.com".into(), "o/r".into())));
        assert_eq!(repo_arg("g/sub/r", true), Some(("gitlab.com".into(), "g/sub/r".into())));
        assert_eq!(repo_arg("r", false), None);
    }
    /// A flag takes a value or not as that verb of `gh`/`glab` has it: `-s` is `gh pr merge`'s
    /// `--squash` (a switch), `-i` `gh pr checks`' interval (a value).
    #[test]
    fn flags_are_read_as_each_verb_has_them() {
        let input = |c: &str| serde_json::json!({ "command": c }).to_string();
        let target = |c: &str| test_shell("/w").named("Bash", &input(c), "").first().map(|n| n.target.clone());
        let n = |number: u64, repo: Option<&str>| Some(Target::Number { number, repo: repo.map(str::to_string), gitlab: false, folder: "/w".into() });
        for c in ["gh pr merge -s 105", "gh pr merge -m 105", "gh pr merge -r 105", "gh pr merge -d 105", "gh pr merge -sd 105", "gh pr merge --squash --delete-branch 105"] {
            assert_eq!(target(c), n(105, None), "{c}");
        }
        assert_eq!(target("gh pr review -a 105"), n(105, None));
        assert_eq!(target("gh pr review -r -b 'needs tests' 105"), n(105, None));
        assert_eq!(target("gh pr checks -i 10 103"), n(103, None));
        assert_eq!(target("gh pr checks --watch --interval 10 103"), n(103, None));
        assert_eq!(target("gh pr checks --watch -i 10"), None);
        assert_eq!(target("gh pr checks --interval=10 103"), n(103, None));
        assert_eq!(target("gh pr merge --author-email me@x.com 105"), n(105, None));
        assert_eq!(target("gh pr merge -A me@x.com -t 'Ship it' -b body 105"), n(105, None));
        assert_eq!(target("gh pr merge --match-head-commit abc123 105"), n(105, None));
        assert_eq!(target("gh pr close -c 'not needed' -d 105"), n(105, None));
        assert_eq!(target("gh pr view --json title -q .title 105"), n(105, None));
        assert_eq!(target("gh pr checkout -b local 104"), n(104, None));
        assert_eq!(target("gh pr diff --color always 105"), n(105, None));
        assert_eq!(target("gh pr edit -t T -m v1 --add-label bug 105"), n(105, None));
        assert_eq!(target("gh pr view -R=o/r 7"), n(7, Some("o/r")));
        assert_eq!(target("gh pr view -Ro/r 7"), n(7, Some("o/r")));
        assert_eq!(target("gh pr view --repo=o/r 7"), n(7, Some("o/r")));
        assert_eq!(target("gh pr merge -btext 105"), n(105, None));
        assert_eq!(target("gh pr merge -- 105"), n(105, None));
        let mr = |number: u64| Some(Target::Number { number, repo: None, gitlab: true, folder: "/w".into() });
        assert_eq!(target("glab mr merge -s -d 12"), mr(12));
        assert_eq!(target("glab mr merge -m 'Ship' 12"), mr(12));
        assert_eq!(target("glab mr view -F json 12"), mr(12));
        assert_eq!(target("glab mr approve 12"), mr(12));
        // A branch names its repo too.
        assert_eq!(
            target("gh pr merge feature-x -R acme/other"),
            Some(Target::Branch { branch: "feature-x".into(), repo: Some("acme/other".into()), gitlab: false, folder: "/w".into() })
        );
    }

    /// Quotes are read before a command line is split into commands; subshells keep their
    /// `cd`; `cd --`, `cd -`, `pushd`/`popd` go where the shell goes.
    #[test]
    fn command_lines_are_read_as_the_shell_reads_them() {
        let input = |c: &str| serde_json::json!({ "command": c }).to_string();
        let at = |n: u64, folder: &str| Target::Number { number: n, repo: None, gitlab: false, folder: folder.into() };
        let targets = |shell: &mut Shell, c: &str| shell.named("Bash", &input(c), "").into_iter().map(|n| n.target).collect::<Vec<_>>();
        let mut shell = test_shell("/w");
        assert_eq!(targets(&mut shell, r#"gh pr comment -b "fix A & B; then | C" 105"#), vec![at(105, "/w")]);
        assert_eq!(targets(&mut shell, "gh pr view --jq '.title | .' 106"), vec![at(106, "/w")]);
        assert_eq!(targets(&mut shell, r#"echo "foo; gh pr view 12""#), vec![]);
        assert_eq!(targets(&mut shell, "echo 'a && gh pr merge 13'"), vec![]);
        assert_eq!(targets(&mut shell, "gh pr view 14 2>&1 | head"), vec![at(14, "/w")]);
        assert_eq!(targets(&mut shell, "x=$(gh pr view 15 --json url); echo $x"), vec![]);
        assert_eq!(targets(&mut shell, "# gh pr merge 16\ngh pr view 17"), vec![at(17, "/w")]);
        // A subshell's `cd` ends with it.
        assert_eq!(targets(&mut shell, "(cd app && gh pr view 103) && gh pr view 104"), vec![at(103, "/w/app"), at(104, "/w")]);
        assert_eq!(shell.folder, Path::new("/w"));
        assert_eq!(targets(&mut shell, "cd -- app && gh pr view 1"), vec![at(1, "/w/app")]);
        assert_eq!(targets(&mut shell, "cd ../web && cd - && gh pr view 2"), vec![at(2, "/w/app")]);
        assert_eq!(targets(&mut shell, "cd -P /w; pushd sub && popd; gh pr view 3"), vec![at(3, "/w")]);
        assert_eq!(targets(&mut shell, "{ cd lib; gh pr view 4; }"), vec![at(4, "/w/lib")]);
    }

    /// A target in a line: `W` worked on or `L` looked at, then `#12` / `!12` (GitLab), `branch x`,
    /// `current` or the link, with `-R repo` when named, and `@folder` where it ran.
    fn show(n: &Named) -> String {
        let how = if n.worked { "W" } else { "L" };
        let repo = |r: &Option<String>| r.as_ref().map(|r| format!(" -R {r}")).unwrap_or_default();
        match &n.target {
            Target::Link(l) => format!("{how} {}", l.url),
            Target::Number { number, repo: r, gitlab, folder } => format!("{how} {}{number}{} @{}", if *gitlab { '!' } else { '#' }, repo(r), folder.display()),
            Target::Branch { branch, repo: r, gitlab, folder } => format!("{how} {}branch {branch}{} @{}", if *gitlab { "glab " } else { "" }, repo(r), folder.display()),
            Target::CurrentBranch { repo: r, gitlab, folder } => format!("{how} {}current{} @{}", if *gitlab { "glab " } else { "" }, repo(r), folder.display()),
        }
    }

    /// Real-looking Bash calls of Claude's, each read in a thread whose folder is `/w`: what
    /// they name. Every hole a review found is here: heredocs, `echo gh …`, quotes in `$(…)`,
    /// backticks, redirections, `cd` to nowhere or to `$VAR`, `||`, `-R` before the verb and
    /// in a cluster, `GH_REPO`, wrappers.
    #[test]
    fn reads_what_claudes_commands_name() {
        let cases: &[(&str, &str, &[&str])] = &[
            // Plain.
            ("gh pr view 12", "", &["L #12 @/w"]),
            ("gh pr view '#107'", "", &["L #107 @/w"]),
            ("gh pr checkout 104", "", &["W #104 @/w"]),
            ("gh pr list --state open", "", &[]),
            ("gh pr status", "", &[]),
            ("gh pr view", "", &[]),
            ("gh pr view https://github.com/o/r/pull/9", "", &["L https://github.com/o/r/pull/9"]),
            ("/opt/homebrew/bin/gh pr view 6", "", &["L #6 @/w"]),
            ("gh pr view 12 \\\n  --json title,url", "", &["L #12 @/w"]),
            ("gh pr diff 12 | grep TODO", "", &["L #12 @/w"]),
            ("gh pr view 12 --json title -q .title || echo \"no PR\"", "", &["L #12 @/w"]),
            ("gh pr merge 12 --squash --delete-branch && git checkout main && git pull", "", &["W #12 @/w"]),
            ("echo \"looks good\" | gh pr comment 12 -F -", "", &["W #12 @/w"]),
            ("gh pr create --title \"Add X\" --body \"Closes #12\" --base main --head feature/x", "", &["W branch feature/x @/w"]),
            ("gh pr create --fill", "", &["W current @/w"]),
            ("gh stack submit", "", &["W current @/w"]),
            // Not at a command's start.
            ("echo gh pr view 12", "", &[]),
            ("echo Running gh pr merge 99", "", &[]),
            ("printf '%s\\n' gh pr view 12", "", &[]),
            ("git commit -m \"gh pr merge 12\"", "", &[]),
            ("echo done # gh pr merge 1", "", &[]),
            ("bash -c \"gh pr view 12\"", "", &[]),
            ("echo \"x; gh pr view 12\"", "", &[]),
            // Heredocs.
            ("gh pr create --body-file - <<'EOF'\nFixes bug\ngh pr view 12\nEOF", "", &["W current @/w"]),
            ("cat <<'EOF'\ndon't break\nEOF\ngh pr view 5", "", &["L #5 @/w"]),
            ("cat > /tmp/notes.md <<-EOF\n\tgh pr merge 9\n\tEOF\ngh pr view 5", "", &["L #5 @/w"]),
            (
                "gh pr create --title \"Fix login\" --body \"$(cat <<'EOF'\n## Summary\n- Don't crash (finally)\n- then gh pr merge 99\n\n🤖 Generated with Claude Code\nEOF\n)\"",
                "",
                &["W current @/w"],
            ),
            ("gh pr comment 108 --body-file - <<EOF\nLGTM, but gh pr close 9 later\nEOF", "", &["W #108 @/w"]),
            // `$(…)` and backticks are opaque, quotes inside them too.
            ("echo \"$(foo \"a; gh pr view 12\")\"", "", &[]),
            ("gh pr comment -b \"$(echo \"a; b\")\" 105", "", &["W #105 @/w"]),
            ("x=$(echo ')'); gh pr view 12", "", &["L #12 @/w"]),
            ("x=$(echo '('); gh pr view 12", "", &["L #12 @/w"]),
            ("x=`echo a; gh pr view 15 --json url`", "", &[]),
            ("x=$(gh pr view 15 --json url); echo $x", "", &[]),
            ("diff <(gh pr diff 1) <(gh pr diff 2)", "", &[]),
            ("gh pr view \"$(gh pr list -q '.[0].number' --json number)\"", "", &[]),
            ("gh pr view $N", "", &[]),
            ("$GH pr view 6", "", &[]),
            // Redirections aren't arguments.
            ("gh pr view 2>&1", "", &[]),
            ("gh pr create --fill > /tmp/out", "", &["W current @/w"]),
            ("gh pr view 14 2>&1 | head", "", &["L #14 @/w"]),
            ("gh pr merge 12 &>/dev/null", "", &["W #12 @/w"]),
            // `cd`: only to a folder that's there.
            ("cd app && gh pr view 103", "", &["L #103 @/w/app"]),
            ("cd nonexistent && gh pr view 12", "", &[]),
            ("cd nonexistent; gh pr view 12", "", &["L #12 @/w"]),
            ("cd app && gh pr view 3", "(eval):cd:1: no such file or directory: app", &[]),
            ("cd ~/yh-surely-not-a-folder && gh pr view 7", "", &[]),
            ("cd $(git rev-parse --show-toplevel) && gh pr view 12", "", &[]),
            ("cd \"$WORKTREE\" && gh pr view 12", "", &[]),
            ("cd \"$WORKTREE\" && gh pr view 12 -R o/r", "", &["L #12 -R o/r @/w"]),
            ("cd app || cd fallback; gh pr view 12", "", &["L #12 @/w/app"]),
            ("cd nonexistent || cd web; gh pr view 12", "", &["L #12 @/w/web"]),
            ("cd app || exit 1\ngh pr view 3", "", &["L #3 @/w/app"]),
            ("cd nonexistent || exit 1\ngh pr view 3", "", &[]),
            ("make test || cd app; gh pr view 2", "", &[]),
            ("true && cd app && gh pr view 1", "", &["L #1 @/w/app"]),
            ("CDPATH= cd app && gh pr view 3", "", &["L #3 @/w/app"]),
            ("command cd app && gh pr view 3", "", &["L #3 @/w/app"]),
            ("cd app; cd -; gh pr view 6", "", &["L #6 @/w"]),
            ("pushd app && gh pr view 4 && popd && gh pr view 5", "", &["L #4 @/w/app", "L #5 @/w"]),
            ("cd app && git push -u origin HEAD && gh pr create --fill", "", &["W current @/w/app"]),
            ("gh pr checkout 104 && cd web && gh pr view 5", "", &["W #104 @/w", "L #5 @/w/web"]),
            // Subshells, `if`, loops, `case`.
            ("(cd app && gh pr view 103) && gh pr view 104", "", &["L #103 @/w/app", "L #104 @/w"]),
            ("(cd app && arr=(a b) && gh pr view 103)", "", &["L #103 @/w/app"]),
            ("cd app && (cd sub && gh pr view 1) && gh pr view 2", "", &["L #1 @/w/app/sub", "L #2 @/w/app"]),
            ("(cd app; exit 1); gh pr view 9", "", &["L #9 @/w"]),
            ("if gh pr view 12 >/dev/null 2>&1; then gh pr merge 12 --squash; fi", "", &["W #12 @/w"]),
            ("if [ -d app ]; then cd app; fi; gh pr view 4", "", &[]),
            ("for n in 1 2 3; do gh pr view $n; done", "", &[]),
            ("for n in 101 102; do echo $n; done; gh pr view 103", "", &["L #103 @/w"]),
            ("case $x in a) gh pr view 1;; esac", "", &["L #1 @/w"]),
            ("(case $x in a) cd app;; esac; gh pr view 2); gh pr view 3", "", &["L #3 @/w"]),
            ("{ cd lib; gh pr view 4; }", "", &["L #4 @/w/lib"]),
            ("go() { cd app; }; go; gh pr view 5", "", &[]),
            ("gh pr view 5 -R o/r; function go { cd app; }", "", &["L #5 -R o/r @/w"]),
            // `-R` and `GH_REPO`.
            ("gh pr -R o/r view 12", "", &["L #12 -R o/r @/w"]),
            ("gh pr merge -sR o/r 105", "", &["W #105 -R o/r @/w"]),
            ("gh pr view -cR o/r 105", "", &["L #105 -R o/r @/w"]),
            ("gh pr merge -R acme/other", "", &["W current -R acme/other @/w"]),
            ("GH_REPO=acme/other gh pr merge", "", &["W current -R acme/other @/w"]),
            ("GH_REPO=a/b GH_REPO=c/d gh pr view 5", "", &["L #5 -R c/d @/w"]),
            ("GH_REPO=\"\" gh pr view 5", "", &["L #5 @/w"]),
            ("GH_REPO=$REPO gh pr view 5", "", &[]),
            ("GH_REPO=o/r gh pr view https://github.com/x/y/pull/3", "", &["L https://github.com/x/y/pull/3"]),
            ("env GH_REPO=o/r gh pr view 9", "", &["L #9 -R o/r @/w"]),
            // Wrappers.
            ("command gh pr checkout 104", "", &["W #104 @/w"]),
            ("command -v gh && gh pr view 7", "", &["L #7 @/w"]),
            ("sudo -u me gh pr view 8", "", &["L #8 @/w"]),
            ("timeout 60 gh pr checks 103 --watch", "", &["L #103 @/w"]),
            ("nohup gh pr merge 5 --auto &", "", &["W #5 @/w"]),
            ("env -C app gh pr view 5", "", &[]),
            // The rest of gh and glab.
            ("gh pr revert 77 -t \"Revert login\"", "", &["W #77 @/w"]),
            ("gh pr revert -b \"why\" 77", "", &["W #77 @/w"]),
            ("gh co 12", "", &["W #12 @/w"]),
            ("gh api repos/o/r/pulls/5/merge -X PUT", "", &["W #5 -R o/r @/w"]),
            ("gh api repos/o/r/pulls/5", "", &[]),
            ("glab mr merge feature-x", "", &["W glab branch feature-x @/w"]),
            ("glab mr view !12", "", &["L !12 @/w"]),
            ("glab mr merge", "", &["W glab current @/w"]),
            ("glab mr -R g/r view 3", "", &["L !3 -R g/r @/w"]),
        ];
        let mut wrong = vec![];
        for (command, result, want) in cases {
            let input = serde_json::json!({ "command": command }).to_string();
            let got: Vec<String> = test_shell("/w").named("Bash", &input, result).iter().map(show).collect();
            if got != *want {
                wrong.push(format!("{command:?}\n    want {want:?}\n    got  {got:?}"));
            }
        }
        assert!(cases.len() >= 50);
        assert!(wrong.is_empty(), "{} of {} wrong:\n{}", wrong.len(), cases.len(), wrong.join("\n"));
    }

    /// A `cd` that failed, or went where the line doesn't say, doesn't follow into the next
    /// calls: they start where the thread does.
    #[test]
    fn a_cd_that_failed_or_went_nowhere_known_leaves_later_calls_alone() {
        let mut shell = test_shell("/w");
        let mut run = |c: &str, result: &str| shell.named("Bash", &serde_json::json!({ "command": c }).to_string(), result).iter().map(show).collect::<Vec<_>>();
        assert_eq!(run("cd nonexistent", "(eval):cd:1: no such file or directory: nonexistent"), Vec::<String>::new());
        assert_eq!(run("gh pr view 42", ""), ["L #42 @/w"]);
        assert_eq!(run("cd \"$WT\"", ""), Vec::<String>::new());
        assert_eq!(run("gh pr view 43", ""), ["L #43 @/w"]);
        assert_eq!(run("cd app", ""), Vec::<String>::new());
        assert_eq!(run("gh pr view 44", ""), ["L #44 @/w/app"]);
        assert_eq!(run("cd web", "Shell cwd was reset to /w"), Vec::<String>::new());
        assert_eq!(run("gh pr view 45", ""), ["L #45 @/w"]);
        // `pushd` alone swaps with the last one pushed.
        assert_eq!(run("pushd app; pushd /w/web; pushd; gh pr view 46", ""), ["L #46 @/w/app"]);
    }

    #[test]
    fn knows_a_push_with_gits_own_options() {
        let touches = |c: &str| touches_pull_requests(&serde_json::json!({ "command": c }).to_string());
        assert!(touches("git -C app push"));
        assert!(touches("git -c push.default=current push"));
        assert!(touches("gh co 12"));
        assert!(!touches("git -C app status"));
        assert!(!touches("echo push"));
    }

}
