//! Pull requests (GitHub) and merge requests (GitLab) as a thread knows them: links found in
//! what was said, what its tool calls did to them (opened, merged, commented on, as against
//! looked at), and what the forge's own CLI says about each now. Never the forge's API with
//! our own credentials: `gh` and `glab` do the talking.

use crate::command_line::{CaseNext, Token, Word, tokens};
use crate::git::{Forge, GitRemote};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;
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
    /// What `gh pr` said it did, where it printed no link (`✓ Squashed and merged pull request
    /// owner/repo#12`): on `host` when the call said which (`-R`, `GH_HOST`, a link), else on
    /// the host of `folder`'s origin; nothing when that isn't known (never github.com by default).
    Printed { number: u64, repo: String, host: Option<String>, folder: PathBuf },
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

/// The folder Claude Code's Bash tool runs in, followed from one call to the next as it keeps
/// it, and the PRs each tool call named. A command line is parsed as the shell parses it
/// (`command_line::tokens`, then `Parser`) and followed way by way (`Run`): only a `gh`/`glab`
/// where a command starts counts (`echo gh pr view 12` names nothing), never in a heredoc's
/// body or a `$(…)`; `cd` is followed to the folder it names unless the call's output says it
/// couldn't go there (it's read again later, when the folder may be gone, so it's
/// never asked whether it's there); `&&`, `||`, `{ …; }`, `if`, functions and `exit` as the
/// shell has them, a subshell's `cd` ending with it. A PR is named where the ways that reach its
/// command agree on the folder; somewhere the line doesn't spell out names no bare numbers, and
/// the next call starts again in the thread's folder. When in doubt it names nothing: a PR
/// missed beats one made up.
pub struct Shell {
    /// Where the next call starts.
    pub folder: PathBuf,
    /// The thread's folder: where a call starts after one that went somewhere unknown.
    home: PathBuf,
}

/// How a command ended, as far as the line tells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Ok,
    Failed,
    Unknown,
}

/// A variable `gh` or `glab` reads as the command line sets it: unset (`Ok(None)`), a value, or
/// one it doesn't spell out (`GH_REPO=$R`, or set differently on two ways the line may have run).
type Var = Result<Option<String>, ()>;

/// What `gh` and `glab` read from the environment to pick a repo: `GH_REPO`, `GH_HOST`,
/// `GITLAB_HOST`. Unset unless the line sets them (what the shell started with isn't known).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Vars {
    repo: Var,
    gh_host: Var,
    gitlab_host: Var,
}

impl Vars {
    fn unset() -> Vars {
        Vars { repo: Ok(None), gh_host: Ok(None), gitlab_host: Ok(None) }
    }

    fn unknown() -> Vars {
        Vars { repo: Err(()), gh_host: Err(()), gitlab_host: Err(()) }
    }

    fn get_mut(&mut self, name: &str) -> Option<&mut Var> {
        match name {
            "GH_REPO" => Some(&mut self.repo),
            "GH_HOST" => Some(&mut self.gh_host),
            "GITLAB_HOST" | "GL_HOST" => Some(&mut self.gitlab_host),
            _ => None,
        }
    }

    /// Each variable `from` and `to` differ in set as `to` has it: what a command's own
    /// assignments (`GH_REPO=x f`) change for it, and back after.
    fn set_where_changed(&mut self, from: &Vars, to: &Vars) {
        for (mine, (a, b)) in [(&mut self.repo, (&from.repo, &to.repo)), (&mut self.gh_host, (&from.gh_host, &to.gh_host)), (&mut self.gitlab_host, (&from.gitlab_host, &to.gitlab_host))] {
            if a != b {
                *mine = b.clone();
            }
        }
    }

    fn join(&self, o: &Vars) -> Vars {
        let pick = |a: &Var, b: &Var| if a == b { a.clone() } else { Err(()) };
        Vars { repo: pick(&self.repo, &o.repo), gh_host: pick(&self.gh_host, &o.gh_host), gitlab_host: pick(&self.gitlab_host, &o.gitlab_host) }
    }
}

/// A word's value as an assignment gives it: empty is unset, one that expands isn't known.
fn value_of(text: &str, literal: bool) -> Var {
    match (literal, text.is_empty()) {
        (false, _) => Err(()),
        (true, true) => Ok(None),
        (true, false) => Ok(Some(text.to_string())),
    }
}

/// The shell's state, as far as the line tells: None where it doesn't (`cd "$DIR"`, two ways
/// that went to different folders). A bare `gh pr view 12` in an unknown folder names no PR.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Env {
    folder: Option<PathBuf>,
    /// Where `cd -` goes back to.
    previous: Option<PathBuf>,
    /// `pushd`'s folders, for `popd`.
    pushed: Option<Vec<PathBuf>>,
    vars: Vars,
    /// The shell's own variables the line set to something known (`PR=12`, `for pr in 12 13`):
    /// one not here isn't known.
    locals: BTreeMap<String, Local>,
    /// `folder` stands for somewhere in its checkout, which one not known: after `cd "$(git
    /// rev-parse --show-toplevel)"`. Its repo and branch are the folder's; a relative `cd`
    /// from it goes somewhere unknown.
    inexact: bool,
}

/// A variable's value, as the line set it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Local {
    Text(String),
    /// What `gh pr view` printed of the branch's own PR (`PR=$(gh pr view --json number -q
    /// .number)`): it names that PR, whatever field it was.
    CurrentPr,
}

/// What `$PR` becomes when it holds `Local::CurrentPr`: no PR argument, which `gh` reads as the
/// branch's own.
const CURRENT_PR: &str = "\u{0}current-pr";

/// How many of the shell's variables are followed; past it, new ones aren't known.
const MOST_LOCALS: usize = 64;

impl Env {
    fn join(&self, o: &Env) -> Env {
        fn same<T: PartialEq + Clone>(a: &Option<T>, b: &Option<T>) -> Option<T> {
            if a == b { a.clone() } else { None }
        }
        Env {
            folder: same(&self.folder, &o.folder),
            inexact: self.inexact || o.inexact,
            previous: same(&self.previous, &o.previous),
            pushed: same(&self.pushed, &o.pushed),
            vars: self.vars.join(&o.vars),
            locals: self.locals.iter().filter(|(k, v)| o.locals.get(*k) == Some(v)).map(|(k, v)| (k.clone(), v.clone())).collect(),
        }
    }

    /// After something that may have done anything (`eval`, `source`).
    fn forget(&mut self) {
        *self = Env { folder: None, previous: None, pushed: None, vars: Vars::unknown(), locals: BTreeMap::new(), inexact: false };
    }

    /// `name` set to `value` (None: not known).
    fn set_local(&mut self, name: &str, value: Option<Local>) {
        match value {
            Some(v) if self.locals.len() < MOST_LOCALS || self.locals.contains_key(name) => {
                self.locals.insert(name.to_string(), v);
            }
            _ => {
                self.locals.remove(name);
            }
        }
    }
}

/// One way the line may have run up to a point: `a && cd web` is two (`a` failed and the shell
/// stayed; or it went to web), kept apart so what runs after `&&` knows where it is.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Way {
    env: Env,
    /// How its last command ended.
    status: Status,
    /// The shells it's in, a subshell's parent first: what each was before the subshell.
    saved: Vec<Env>,
}

impl Way {
    fn with(mut self, status: Status) -> Way {
        self.status = status;
        self
    }

    fn join(&self, o: &Way) -> Way {
        Way {
            env: self.env.join(&o.env),
            status: if self.status == o.status { self.status } else { Status::Unknown },
            saved: self.saved.iter().zip(&o.saved).map(|(a, b)| a.join(b)).collect(),
        }
    }
}

/// More ways than this become one, what they disagree on unknown.
const MOST_WAYS: usize = 16;

fn join_all(ways: &[Way]) -> Option<Way> {
    let (first, rest) = ways.split_first()?;
    Some(rest.iter().fold(first.clone(), |a, b| a.join(b)))
}

/// The same ways once each; past `MOST_WAYS`, one. Linear: once there are more than
/// `MOST_WAYS` different ones, the rest are joined in without comparing.
fn tidy(ways: Vec<Way>) -> Vec<Way> {
    let mut out: Vec<Way> = Vec::with_capacity(ways.len().min(MOST_WAYS + 1));
    let mut rest = ways.into_iter();
    for w in rest.by_ref() {
        if !out.contains(&w) {
            out.push(w);
            if out.len() > MOST_WAYS {
                break;
            }
        }
    }
    if out.len() > MOST_WAYS {
        let all = join_all(&out).map(|first| rest.fold(first, |a, b| a.join(&b)));
        return all.into_iter().collect();
    }
    out
}

/// The ways that go on past `&&` (`and`) or `||`, and the ones that stop before it. One whose
/// last command's outcome isn't known goes both.
fn split(ways: Vec<Way>, and: bool) -> (Vec<Way>, Vec<Way>) {
    let (pass, stop) = if and { (Status::Ok, Status::Failed) } else { (Status::Failed, Status::Ok) };
    let (mut go, mut stay) = (vec![], vec![]);
    for w in ways {
        if w.status != stop {
            go.push(w.clone().with(pass));
        }
        if w.status != pass {
            stay.push(w.with(stop));
        }
    }
    (go, stay)
}

fn with_all(ways: Vec<Way>, status: Status) -> Vec<Way> {
    ways.into_iter().map(|w| w.with(status)).collect()
}

// MARK: Reading a line's structure

/// A command line's structure, as the shell parses it.
enum Node {
    Simple(Vec<Word>),
    /// `a && b || c`: the first, then each with whether `&&` comes before it.
    AndOr(Box<Node>, Vec<(bool, Node)>),
    /// `a | b`, `! a`.
    Pipeline { not: bool, commands: Vec<Node> },
    /// One after another; `true` for one sent aside with `&`.
    List(Vec<(Node, bool)>),
    /// `{ …; }`.
    Group(Box<Node>),
    /// `( … )`.
    Subshell(Box<Node>),
    /// `if`'s tests and their bodies, and its `else`.
    If(Vec<(Node, Node)>, Option<Box<Node>>),
    /// `while`/`until` (with a test), `for`/`select` (without).
    Loop { test: Option<Box<Node>>, until: bool, body: Box<Node> },
    /// `for x in a b c`: its variable and words (None: `for x do`, `for ((…))`, `select`).
    For { var: Option<String>, items: Option<Vec<Word>>, body: Box<Node> },
    /// `case`'s items' bodies, each with what comes after it (`;;`, `;&`, `;;&`).
    Case(Vec<(Node, CaseNext)>),
    Function(String, Rc<Node>),
    /// A command whose errors a redirection keeps out of the output (`cd x 2>/dev/null`,
    /// `{ …; } &>/dev/null`): a `cd` in it that failed may not have said so.
    Hides(Box<Node>),
}

/// How deep a line's commands may nest (`( ( … ) )`, `if` in `if`): past it, it isn't read.
const MOST_DEPTH: usize = 100;

/// Words that end a list when a command would start: `fi`, `done`, `}`…
const CLOSERS: &[&str] = &["then", "elif", "else", "fi", "do", "done", "esac", "}"];

/// A parser of `tokens`, as the shell's grammar has it. Err: not a line the shell would run.
struct Parser {
    tokens: Vec<Token>,
    i: usize,
    depth: usize,
}

type Parsed = Result<Node, ()>;

impl Parser {
    fn parse(tokens: Vec<Token>) -> Parsed {
        let mut p = Parser { tokens, i: 0, depth: 0 };
        let node = p.list()?;
        if p.i < p.tokens.len() {
            return Err(());
        }
        Ok(node)
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.i)
    }

    fn at(&self, word: &str) -> bool {
        matches!(self.peek(), Some(Token::Word(w)) if w.literal && w.text == word)
    }

    fn skip_lines(&mut self) {
        while matches!(self.peek(), Some(Token::Then)) {
            self.i += 1;
        }
    }

    fn expect(&mut self, word: &str) -> Result<(), ()> {
        self.skip_lines();
        if !self.at(word) {
            return Err(());
        }
        self.i += 1;
        Ok(())
    }

    fn deeper(&mut self) -> Result<(), ()> {
        self.depth += 1;
        if self.depth > MOST_DEPTH { Err(()) } else { Ok(()) }
    }

    fn list(&mut self) -> Parsed {
        self.deeper()?;
        let mut items = vec![];
        loop {
            self.skip_lines();
            match self.peek() {
                None | Some(Token::Close | Token::CaseEnd(_)) => break,
                Some(Token::Word(w)) if w.literal && CLOSERS.contains(&w.text.as_str()) => break,
                _ => {}
            }
            let node = self.and_or()?;
            let aside = matches!(self.peek(), Some(Token::Background));
            items.push((node, aside));
            match self.peek() {
                Some(Token::Then | Token::Background) => self.i += 1,
                _ => break,
            }
        }
        self.depth -= 1;
        Ok(Node::List(items))
    }

    fn and_or(&mut self) -> Parsed {
        let first = self.pipeline()?;
        let mut rest = vec![];
        while let Some(t @ (Token::And | Token::Or)) = self.peek() {
            let and = matches!(t, Token::And);
            self.i += 1;
            self.skip_lines();
            rest.push((and, self.pipeline()?));
        }
        Ok(if rest.is_empty() { first } else { Node::AndOr(Box::new(first), rest) })
    }

    fn pipeline(&mut self) -> Parsed {
        let mut not = false;
        loop {
            if self.at("!") {
                not = !not;
                self.i += 1;
            } else if self.at("time") {
                self.i += 1;
                if self.at("-p") {
                    self.i += 1;
                }
            } else {
                break;
            }
        }
        let mut commands = vec![self.command()?];
        while matches!(self.peek(), Some(Token::Pipe)) {
            self.i += 1;
            self.skip_lines();
            commands.push(self.command()?);
        }
        Ok(if !not && commands.len() == 1 { commands.remove(0) } else { Node::Pipeline { not, commands } })
    }

    fn command(&mut self) -> Parsed {
        self.deeper()?;
        let word = match self.peek() {
            Some(Token::Open) => None,
            Some(Token::Word(w)) if w.literal => Some(w.text.clone()),
            Some(Token::Word(_) | Token::HidesErrors) => Some(String::new()),
            _ => return Err(()),
        };
        let node = match word.as_deref() {
            None => {
                self.i += 1;
                let list = self.list()?;
                self.skip_lines();
                if !matches!(self.peek(), Some(Token::Close)) {
                    return Err(());
                }
                self.i += 1;
                Node::Subshell(Box::new(list))
            }
            Some("{") => {
                self.i += 1;
                let list = self.list()?;
                self.expect("}")?;
                Node::Group(Box::new(list))
            }
            Some("if") => self.if_()?,
            Some(w @ ("while" | "until")) => {
                let until = w == "until";
                self.i += 1;
                let test = self.list()?;
                self.expect("do")?;
                let body = self.list()?;
                self.expect("done")?;
                Node::Loop { test: Some(Box::new(test)), until, body: Box::new(body) }
            }
            Some("for" | "select") => self.for_()?,
            Some("case") => self.case()?,
            Some("function") => {
                self.i += 1;
                let Some(Token::Word(name)) = self.peek() else { return Err(()) };
                let name = name.text.trim_end_matches("()").to_string();
                self.i += 1;
                if matches!((self.peek(), self.tokens.get(self.i + 1)), (Some(Token::Open), Some(Token::Close))) {
                    self.i += 2;
                }
                self.skip_lines();
                Node::Function(name, Rc::new(self.command()?))
            }
            Some(_) => self.simple()?,
        };
        // `{ …; } 2>/dev/null`, `( … ) &>/dev/null`, `done 2>/dev/null`.
        let mut hides = false;
        while matches!(self.peek(), Some(Token::HidesErrors)) {
            self.i += 1;
            hides = true;
        }
        self.depth -= 1;
        Ok(if hides && !matches!(node, Node::Hides(_)) { Node::Hides(Box::new(node)) } else { node })
    }

    fn simple(&mut self) -> Parsed {
        // `f() { …; }`, `f () { …; }`: a function.
        if let Some(Token::Word(w)) = self.peek() {
            // `arr=()` is an empty array, not a function.
            let name = if let Some(n) = w.text.strip_suffix("()").filter(|n| !n.contains('=')).map(str::to_string) {
                self.i += 1;
                Some(n)
            } else if matches!((self.tokens.get(self.i + 1), self.tokens.get(self.i + 2)), (Some(Token::Open), Some(Token::Close))) {
                let n = w.text.clone();
                self.i += 3;
                Some(n)
            } else {
                None
            };
            if let Some(name) = name {
                if name.is_empty() || name.contains(['=', '$', '`', '(']) {
                    return Err(());
                }
                self.skip_lines();
                return Ok(Node::Function(name, Rc::new(self.command()?)));
            }
        }
        let (mut words, mut hides) = (vec![], false);
        loop {
            match self.peek() {
                Some(Token::Word(w)) => words.push(w.clone()),
                Some(Token::HidesErrors) => hides = true,
                _ => break,
            }
            self.i += 1;
        }
        Ok(if hides { Node::Hides(Box::new(Node::Simple(words))) } else { Node::Simple(words) })
    }

    fn if_(&mut self) -> Parsed {
        self.i += 1;
        let mut arms = vec![];
        let test = self.list()?;
        self.expect("then")?;
        arms.push((test, self.list()?));
        let mut otherwise = None;
        loop {
            self.skip_lines();
            if self.at("elif") {
                self.i += 1;
                let test = self.list()?;
                self.expect("then")?;
                arms.push((test, self.list()?));
            } else if self.at("else") && otherwise.is_none() {
                self.i += 1;
                otherwise = Some(Box::new(self.list()?));
            } else {
                break;
            }
        }
        self.expect("fi")?;
        Ok(Node::If(arms, otherwise))
    }

    /// `for x in a b; do …; done`, `for x do`, `for ((…)); do`: the words up to `do` aren't
    /// commands.
    fn for_(&mut self) -> Parsed {
        let select = self.at("select");
        self.i += 1;
        let start = self.i;
        loop {
            match self.peek() {
                Some(Token::Word(w)) if w.literal && w.text == "do" && (self.i == start + 1 || matches!(self.tokens[self.i - 1], Token::Then)) => break,
                Some(Token::Word(_) | Token::Then) => self.i += 1,
                _ => return Err(()),
            }
        }
        let header: Vec<&Word> = self.tokens[start..self.i].iter().filter_map(|t| if let Token::Word(w) = t { Some(w) } else { None }).collect();
        let var = header.first().filter(|v| v.literal && is_name(&v.text)).map(|v| v.text.clone());
        let items = match header.get(1) {
            Some(w) if !select && var.is_some() && w.literal && w.text == "in" => Some(header[2..].iter().map(|w| (*w).clone()).collect()),
            _ => None,
        };
        self.i += 1;
        let body = self.list()?;
        self.expect("done")?;
        Ok(Node::For { var, items, body: Box::new(body) })
    }

    fn case(&mut self) -> Parsed {
        self.i += 1;
        if !matches!(self.peek(), Some(Token::Word(_))) {
            return Err(());
        }
        self.i += 1;
        self.expect("in")?;
        let mut bodies = vec![];
        loop {
            self.skip_lines();
            if self.at("esac") {
                self.i += 1;
                break;
            }
            if matches!(self.peek(), Some(Token::Open)) {
                self.i += 1;
            }
            // Its patterns, to `)`.
            loop {
                match self.peek() {
                    Some(Token::Word(_) | Token::Pipe) => self.i += 1,
                    Some(Token::Close) => {
                        self.i += 1;
                        break;
                    }
                    _ => return Err(()),
                }
            }
            let body = self.list()?;
            self.skip_lines();
            let next = match self.peek() {
                Some(Token::CaseEnd(next)) => {
                    let next = *next;
                    self.i += 1;
                    next
                }
                _ if self.at("esac") => CaseNext::End,
                _ => return Err(()),
            };
            bodies.push((body, next));
        }
        Ok(Node::Case(bodies))
    }
}

// MARK: Following a line as it runs

/// What a call ran, followed way by way: the PRs it named, where `exit` ended which ways.
struct Run<'a> {
    shell: &'a Shell,
    /// The folders its output says a `cd` (`pushd`, `popd`) couldn't go to, as it spelled them.
    cd_failed: Vec<&'a str>,
    /// Claude Code says the call failed.
    call_failed: bool,
    /// How many commands around the one being run keep their errors out of the output: a
    /// `cd` that failed in them, in a call that failed, may not have said so.
    hiding: usize,
    /// How many `$(…)` deep the one being read is.
    subs: usize,
    /// Each function being run: the variables it declared `local`, which end with it.
    function_locals: Vec<Vec<String>>,
    /// The line has one `cd` (`pushd`, `popd`): an error the output shows is that one's.
    one_cd: bool,
    named: Vec<Named>,
    /// The ways `exit` (true) or `return` ended, one frame for each subshell or function being
    /// run, the line itself first.
    ended: Vec<Vec<(Way, bool)>>,
    /// The loops being run, innermost last.
    loops: Vec<LoopFrame>,
    /// `for` passes run one item at a time, in all: past `MOST_PASSES`, a loop's items aren't.
    passes: usize,
    functions: HashMap<String, Rc<Node>>,
    /// Each function defined or undefined, with what its name meant before: a subshell's are
    /// undone when it ends.
    defined: Vec<(String, Option<Rc<Node>>)>,
    /// Calls being run, and calls run in all.
    calls: usize,
    calls_run: usize,
}

/// A loop being run: how many `ended` frames there were when it started, and the ways `break`
/// and `continue` took out of its body.
#[derive(Default)]
struct LoopFrame {
    depth: usize,
    broke: Vec<Way>,
    continued: Vec<Way>,
}

/// How many `$(…)` deep their commands are read.
const MOST_SUBS: usize = 4;

/// A `for` with up to `MOST_ITEMS` words it spells out runs once per word, its variable set to
/// it; a line runs up to `MOST_PASSES` such passes in all (nested loops multiply).
const MOST_ITEMS: usize = 16;
const MOST_PASSES: usize = 256;

/// How deep functions may call functions, and how many calls a line may run in all (`f() { f;
/// f; f; }` is exponential), before what they do is left unknown.
const MOST_CALLS: usize = 8;
const MOST_CALLS_RUN: usize = 256;

impl Run<'_> {
    /// `name` now means `body` (None: no function).
    fn define(&mut self, name: &str, body: Option<Rc<Node>>) {
        let before = match body {
            Some(b) => self.functions.insert(name.to_string(), b),
            None => self.functions.remove(name),
        };
        self.defined.push((name.to_string(), before));
    }

    /// Functions back as they were when `defined` was `mark` long.
    fn undefine_to(&mut self, mark: usize) {
        while self.defined.len() > mark {
            let Some((name, before)) = self.defined.pop() else { break };
            match before {
                Some(b) => self.functions.insert(name, b),
                None => self.functions.remove(&name),
            };
        }
    }

    fn end(&mut self, way: Way, exit: bool) {
        if let Some(frame) = self.ended.last_mut() {
            frame.push((way, exit));
        }
    }

    fn eval(&mut self, node: &Node, ways: Vec<Way>) -> Vec<Way> {
        if ways.is_empty() {
            return ways;
        }
        let out = match node {
            Node::Simple(words) => self.simple(words, ways),
            Node::List(items) => {
                let mut ways = ways;
                for (node, aside) in items {
                    if *aside {
                        self.subshell(node, ways.clone());
                        ways = with_all(ways, Status::Ok);
                    } else {
                        ways = self.eval(node, ways);
                    }
                }
                ways
            }
            Node::AndOr(first, rest) => {
                let mut ways = self.eval(first, ways);
                for (and, node) in rest {
                    let (go, stay) = split(ways, *and);
                    let ran = self.eval(node, go);
                    ways = tidy(stay.into_iter().chain(ran).collect());
                }
                ways
            }
            Node::Pipeline { not, commands } => {
                let mut ways = if let [only] = commands.as_slice() {
                    self.eval(only, ways)
                } else {
                    let mut moved = false;
                    for node in commands {
                        moved = self.subshell(node, ways.clone()).1;
                    }
                    let mut ways = with_all(ways, Status::Unknown);
                    // zsh runs a pipeline's last command in the shell itself: its `cd` may stay.
                    if moved {
                        ways.iter_mut().for_each(|w| w.env.forget());
                    }
                    ways
                };
                if *not {
                    for w in &mut ways {
                        w.status = match w.status {
                            Status::Ok => Status::Failed,
                            Status::Failed => Status::Ok,
                            Status::Unknown => Status::Unknown,
                        };
                    }
                }
                ways
            }
            Node::Group(list) => self.eval(list, ways),
            Node::Subshell(list) => self.subshell(list, ways).0,
            Node::Hides(node) => {
                self.hiding += 1;
                let out = self.eval(node, ways);
                self.hiding -= 1;
                out
            }
            Node::If(arms, otherwise) => {
                let (mut rest, mut out) = (ways, vec![]);
                for (test, body) in arms {
                    let (go, stay) = split(self.eval(test, rest), true);
                    out.extend(self.eval(body, go));
                    rest = stay;
                }
                match otherwise {
                    Some(e) => out.extend(self.eval(e, rest)),
                    None => out.extend(with_all(rest, Status::Ok)),
                }
                out
            }
            Node::Loop { test, until, body } => self.any_times(test.as_deref(), *until, body, ways),
            Node::For { var, items, body } => {
                let spelled = items.as_ref().filter(|items| items.len() <= MOST_ITEMS && self.passes + items.len() <= MOST_PASSES && items.iter().all(|w| w.literal));
                match (var, spelled) {
                    // `for pr in 12 13 14`: once for each, one after another.
                    (Some(var), Some(items)) => {
                        self.passes += items.len();
                        let (mut now, mut out) = (with_all(ways, Status::Ok), vec![]);
                        for item in items {
                            let set = now
                                .into_iter()
                                .map(|mut w| {
                                    w.env.set_local(var, Some(Local::Text(item.text.clone())));
                                    w
                                })
                                .collect();
                            self.loops.push(LoopFrame { depth: self.ended.len(), ..Default::default() });
                            let ran = self.eval(body, set);
                            let frame = self.loops.pop().unwrap_or_default();
                            out.extend(frame.broke);
                            now = tidy(ran.into_iter().chain(frame.continued).collect());
                        }
                        out.extend(now);
                        out
                    }
                    // Its words aren't known (or too many): its variable isn't either.
                    _ => {
                        let ways = ways
                            .into_iter()
                            .map(|mut w| {
                                if let Some(var) = var {
                                    w.env.set_local(var, None);
                                }
                                w
                            })
                            .collect();
                        self.any_times(None, false, body, ways)
                    }
                }
            }
            Node::Case(items) => {
                // No item matched; each item's body from the start, or from the one before it
                // that fell into it (`;&`) or went on testing (`;;&`).
                let mut out = with_all(ways.clone(), Status::Ok);
                let (mut fell, mut tested) = (vec![], vec![]);
                for (body, next) in items {
                    let from = tidy(ways.iter().cloned().chain(std::mem::take(&mut fell)).chain(tested.iter().cloned()).collect());
                    let ran = self.eval(body, from);
                    match next {
                        CaseNext::End => out.extend(ran),
                        CaseNext::Fall => fell = ran,
                        CaseNext::Test => {
                            out.extend(ran.iter().cloned());
                            tested = tidy(tested.into_iter().chain(ran).collect());
                        }
                    }
                }
                out.extend(fell);
                out
            }
            Node::Function(name, body) => {
                self.define(name, Some(body.clone()));
                with_all(ways, Status::Ok)
            }
        };
        tidy(out)
    }

    /// A loop that runs `body` some number of times (while `test` passes): what the body
    /// changes isn't known after, since it may go round again from where the body left it (or
    /// `break` or `continue` did).
    fn any_times(&mut self, test: Option<&Node>, until: bool, body: &Node, ways: Vec<Way>) -> Vec<Way> {
        self.loops.push(LoopFrame { depth: self.ended.len(), ..Default::default() });
        let (go, stay) = match test {
            Some(t) => split(self.eval(t, ways), !until),
            None => (ways.clone(), ways),
        };
        let ran = self.eval(body, go);
        let frame = self.loops.pop().unwrap_or_default();
        let all: Vec<Way> = stay.into_iter().chain(ran).chain(frame.broke).chain(frame.continued).collect();
        join_all(&all).map(|w| vec![w.with(Status::Unknown)]).unwrap_or_default()
    }

    /// `node` in a subshell of each way: what it changes ends with it (its folder, variables,
    /// functions), `exit` too. Whether its folder or variables changed on any way.
    fn subshell(&mut self, node: &Node, ways: Vec<Way>) -> (Vec<Way>, bool) {
        let ways = ways
            .into_iter()
            .map(|mut w| {
                w.saved.push(w.env.clone());
                w
            })
            .collect();
        self.ended.push(vec![]);
        let mark = self.defined.len();
        let ran = self.eval(node, ways);
        self.undefine_to(mark);
        let ended = self.ended.pop().unwrap_or_default();
        let mut changed = false;
        let out = ran
            .into_iter()
            .chain(ended.into_iter().map(|(w, _)| w))
            .map(|mut w| {
                if let Some(env) = w.saved.pop() {
                    changed |= env.folder != w.env.folder || env.vars != w.env.vars;
                    w.env = env;
                }
                w
            })
            .collect();
        (tidy(out), changed)
    }

    fn call(&mut self, body: &Node, ways: Vec<Way>) -> Vec<Way> {
        if self.calls >= MOST_CALLS || self.calls_run >= MOST_CALLS_RUN {
            return ways
                .into_iter()
                .map(|mut w| {
                    w.env.forget();
                    w.with(Status::Unknown)
                })
                .collect();
        }
        self.calls += 1;
        self.calls_run += 1;
        self.ended.push(vec![]);
        // What its `local`s hide, back when it returns.
        let before = join_all(&ways).map(|w| w.env.locals).unwrap_or_default();
        self.function_locals.push(vec![]);
        let mut out = self.eval(body, ways);
        let locals = self.function_locals.pop().unwrap_or_default();
        let ended = self.ended.pop().unwrap_or_default();
        self.calls -= 1;
        for (w, exit) in ended {
            if exit {
                self.end(w, true);
            } else {
                out.push(w);
            }
        }
        for w in out.iter_mut() {
            for name in &locals {
                w.env.set_local(name, before.get(name).cloned());
            }
        }
        tidy(out)
    }

    /// One simple command on each way: the PR it names (where the ways that reach it are, all
    /// of them: one place or none), and where its `cd` goes on each.
    fn simple(&mut self, words: &[Word], ways: Vec<Way>) -> Vec<Way> {
        let Some(here) = join_all(&ways) else { return ways };
        // What its `$(…)`s run, before it (`OUT=$(gh pr merge 12 2>&1)`, `URL=$(gh pr create)`):
        // each in a subshell, for the PRs it names.
        if self.subs < MOST_SUBS {
            for inner in words.iter().flat_map(|w| &w.subs).filter(|i| i.contains("gh") || i.contains("glab")) {
                if let Ok(node) = Parser::parse(tokens(inner)) {
                    self.subs += 1;
                    self.subshell(&node, ways.clone());
                    self.subs -= 1;
                }
            }
        }
        // `$PR` of `PR=12` or `for pr in 12 13`, `$(gh pr view …)`: what they stand for.
        let expanded: Vec<Word>;
        let words = if here.env.locals.is_empty() && words.iter().all(|w| w.subs.is_empty()) {
            words
        } else {
            expanded = words.iter().map(|w| self.shell.expand(w, &here.env)).collect();
            &expanded
        };
        let (at, vars, wrapped, exec) = match command_at(words, &here.env.vars) {
            Call::Nothing => return with_all(ways, Status::Unknown),
            Call::Assignments(set) => {
                // `x=$(cmd)` ends as cmd did.
                let status = if words.iter().all(|w| w.literal) { Status::Ok } else { Status::Unknown };
                return ways
                    .into_iter()
                    .map(|mut w| {
                        set_locals(words, &mut w.env, true);
                        for (name, value) in &set {
                            // A variable not in the environment stays out of it: only `export`
                            // puts it there.
                            if let Some(v) = w.env.vars.get_mut(name).filter(|v| **v != Ok(None)) {
                                *v = value.clone();
                            }
                        }
                        w.with(status)
                    })
                    .collect();
            }
            Call::Command { at, vars, wrapped, exec } => (at, vars, wrapped, exec),
        };
        let Some(name) = words.get(at).filter(|w| w.literal) else {
            // `(( PR = 5 ))`, `$CMD`: what it sets isn't known.
            return ways
                .into_iter()
                .map(|mut w| {
                    w.env.locals.clear();
                    w.with(Status::Unknown)
                })
                .collect();
        };
        let args = &words[at + 1..];
        // A function, unless `command`, `env` and the like run the program of that name. It gets
        // the variables set before it (`GH_REPO=x f`), for the call only.
        if let Some(body) = self.functions.get(&name.text).cloned().filter(|_| !wrapped) {
            let before = here.env.vars.clone();
            let given = ways
                .into_iter()
                .map(|mut w| {
                    w.env.vars.set_where_changed(&before, &vars);
                    w
                })
                .collect();
            return self
                .call(&body, given)
                .into_iter()
                .map(|mut w| {
                    w.env.vars.set_where_changed(&vars, &before);
                    w
                })
                .collect();
        }
        let status = match name.text.as_str() {
            "cd" | "pushd" | "popd" => return ways.into_iter().flat_map(|w| self.cd(&name.text, args, w)).collect(),
            // The rest of the loop's body doesn't run. In a subshell or function run in the loop,
            // that ends; outside a loop it does nothing.
            "break" | "continue" if !wrapped => {
                let depth = self.ended.len();
                let broke = name.text == "break";
                match self.loops.last_mut() {
                    Some(frame) if frame.depth == depth => {
                        let into = if broke { &mut frame.broke } else { &mut frame.continued };
                        into.extend(with_all(ways, Status::Ok));
                    }
                    Some(_) => {
                        for w in ways {
                            self.end(w.with(Status::Ok), false);
                        }
                    }
                    None => return with_all(ways, Status::Ok),
                }
                return vec![];
            }
            "unset" | "unfunction" if name.text == "unfunction" || args.iter().any(|a| a.literal && a.text.starts_with('-') && a.text.contains('f')) => {
                for a in args.iter().filter(|a| a.literal && !a.text.starts_with('-')) {
                    self.define(&a.text, None);
                }
                return with_all(ways, Status::Ok);
            }
            // `set -e` included: Claude Code runs the line as `eval '…' && pwd -P`, left of an `&&`,
            // where zsh never ends the shell for a failure (bash does): what follows a failure
            // perhaps runs, as after any command.
            "true" | ":" | "break" | "continue" | "set" => Status::Ok,
            "false" => Status::Failed,
            "exit" | "return" => {
                let exit = name.text == "exit" || self.calls == 0;
                let code = args.first().map(|a| match a.text.as_str() {
                    _ if !a.literal => Status::Unknown,
                    "0" => Status::Ok,
                    _ => Status::Failed,
                });
                for w in ways {
                    let status = code.unwrap_or(w.status);
                    self.end(w.with(status), exit);
                }
                return vec![];
            }
            "export" | "unset" | "declare" | "typeset" | "local" | "readonly" => {
                // In a function, `local` (`declare`, `typeset`) ends with it.
                if !["export", "readonly", "unset"].contains(&name.text.as_str()) {
                    if let Some(top) = self.function_locals.last_mut() {
                        top.extend(args.iter().filter(|a| !a.text.starts_with(['-', '+'])).map(|a| a.text.split_once('=').map_or(a.text.clone(), |(n, _)| n.to_string())));
                    }
                }
                return ways
                    .into_iter()
                    .map(|mut w| {
                        set_vars(&name.text, args, &mut w.env.vars);
                        if name.text == "unset" {
                            for a in args.iter().filter(|a| !a.text.starts_with('-')) {
                                w.env.set_local(&a.text, None);
                            }
                        } else {
                            // `declare -i PR=12+1`, `local -a`: what a flag makes of it isn't followed.
                            let flagged = args.iter().any(|a| a.text.starts_with(['-', '+']));
                            set_locals(args, &mut w.env, !flagged);
                        }
                        w.with(Status::Ok)
                    })
                    .collect();
            }
            // These set variables of their own: which, and to what, isn't followed.
            "read" | "getopts" | "printf" | "mapfile" | "readarray" | "let" | "vared" | "zparseopts" => {
                return ways
                    .into_iter()
                    .map(|mut w| {
                        w.env.locals.clear();
                        w.with(Status::Unknown)
                    })
                    .collect();
            }
            // What these run isn't read.
            "eval" | "source" | "." => {
                return ways
                    .into_iter()
                    .map(|mut w| {
                        w.env.forget();
                        w.with(Status::Unknown)
                    })
                    .collect();
            }
            _ => Status::Unknown,
        };
        let tool = name.text.rsplit('/').next().unwrap_or("");
        let found = match tool {
            "gh" => self.shell.forge_command(args, false, &vars, here.env.folder.as_deref()),
            "glab" => self.shell.forge_command(args, true, &vars, here.env.folder.as_deref()),
            _ => None,
        };
        self.named.extend(found);
        // `exec`: the shell is now that command, and ends with it.
        if exec {
            for w in ways {
                self.end(w.with(Status::Unknown), true);
            }
            return vec![];
        }
        with_all(ways, status)
    }

    /// `cd`, `pushd` or `popd` with its arguments on one way: `cd -` goes back, `--` ends its
    /// options. It goes to the folder it names unless the call's output says it couldn't (a `cd`
    /// that fails always says so, and Claude Code keeps what it said): whether the folder is
    /// there now says nothing of then, when a worktree since removed was. Where the line
    /// doesn't say, it both went there (somewhere unknown) and failed, as far as the line tells.
    fn cd(&self, how: &str, args: &[Word], way: Way) -> Vec<Way> {
        let home = || std::env::var_os("HOME").map(PathBuf::from);
        let env = &way.env;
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
                ("popd" | "pushd", None) => match &env.pushed {
                    Some(pushed) => pushed.last().cloned().map_or(To::Fails, To::Known),
                    None => To::Unknown,
                },
                ("popd", Some(_)) => To::Unknown,
                (_, None) => known(home()),
                // The top of the checkout it's in: the same repo and branch.
                ("cd" | "pushd", Some(w)) if w.whole_sub().is_some_and(is_show_toplevel) => env.folder.clone().map_or(To::Unknown, To::SameCheckout),
                (_, Some(w)) if !w.literal => To::Unknown,
                (_, Some(w)) => match w.text.as_str() {
                    "-" => known(env.previous.clone()),
                    "~" if w.tilde => known(home()),
                    t if w.tilde && t.starts_with("~/") => known(home().map(|h| h.join(&t[2..]))),
                    t if w.tilde || t.starts_with(['+', '-']) || t.contains(CURRENT_PR) => To::Unknown,
                    t if t.starts_with('/') => To::Known(PathBuf::from(t)),
                    t => known(env.folder.as_ref().filter(|_| !env.inexact).map(|f| f.join(t))),
                },
            }
        };
        let said = to.map(|w| w.text.as_str()).unwrap_or("");
        if let To::Known(p) = &target {
            let p = crate::github::normalize(p);
            let shown = p.to_string_lossy().into_owned();
            target = if self.says_cd_failed(&[said, &shown]) || (self.call_failed && self.hiding > 0) { To::Fails } else { To::Known(p) };
        }
        let went = |folder: Option<PathBuf>, inexact: bool| {
            let mut w = way.clone().with(Status::Ok);
            let old = std::mem::replace(&mut w.env.folder, folder);
            let old = old.filter(|_| !std::mem::replace(&mut w.env.inexact, inexact));
            w.env.pushed = match (how, to, w.env.pushed.take(), &old) {
                ("popd", _, Some(mut p), _) => {
                    p.pop();
                    Some(p)
                }
                ("pushd", None, Some(mut p), Some(old)) => {
                    p.pop();
                    p.push(old.clone());
                    Some(p)
                }
                ("pushd", Some(_), Some(mut p), Some(old)) => {
                    p.push(old.clone());
                    Some(p)
                }
                ("pushd" | "popd", ..) => None,
                (_, _, p, _) => p,
            };
            w.env.previous = old;
            w
        };
        match target {
            To::Known(p) => vec![went(Some(p), false)],
            To::Fails => vec![way.with(Status::Failed)],
            // The output says a `cd` failed and this is the line's only one.
            To::Unknown | To::SameCheckout(_) if self.one_cd && self.says_cd_failed(&[]) => vec![way.with(Status::Failed)],
            To::SameCheckout(_) if self.call_failed && self.hiding > 0 => vec![way.with(Status::Failed)],
            To::SameCheckout(p) => vec![went(Some(p), true)],
            To::Unknown => vec![went(None, false), way.clone().with(Status::Failed)],
        }
    }

    /// Whether the call's output says a `cd` to one of `targets` failed (any, when none are
    /// given): the folder its error names, exactly.
    fn says_cd_failed(&self, targets: &[&str]) -> bool {
        let targets: Vec<&&str> = targets.iter().filter(|t| !t.is_empty()).collect();
        self.cd_failed.iter().any(|f| targets.is_empty() || targets.iter().any(|t| *f == **t))
    }
}

/// The folder a line of output says `cd`, `pushd` or `popd` couldn't go to: zsh's `cd: no such
/// file or directory: x` (at the end), bash's `cd: x: No such file or directory`.
fn cd_error_folder(line: &str) -> Option<&str> {
    const ERRORS: &[&str] = &["no such file or directory", "not a directory", "permission denied"];
    let low = line.to_ascii_lowercase();
    let after_cd = ["cd:", "pushd:", "popd:"].iter().filter_map(|c| low.find(c).map(|i| i + c.len())).min()?;
    let (at, error) = ERRORS.iter().find_map(|e| low[after_cd..].find(e).map(|i| (after_cd + i, *e)))?;
    let line = line.trim_end_matches(['\r', '\n']);
    if let Some(folder) = line.get(at + error.len()..).and_then(|rest| rest.strip_prefix(": ")) {
        return Some(folder);
    }
    line[after_cd..at].trim_start().strip_suffix(": ").filter(|f| !f.is_empty())
}

/// The one host a call's `gh` commands worked on, as (Some(host)) the call said it (`-R`,
/// `GH_HOST`, a link) or (None) that of the folder they ran in's origin, with that folder. None
/// when nothing was worked on through `gh`, or on more than one (`glab` too, or two folders).
fn worked_host(named: &[Named]) -> Option<(Option<String>, PathBuf)> {
    let mut found: Option<(Option<String>, PathBuf)> = None;
    for n in named.iter().filter(|n| n.worked) {
        let this = match &n.target {
            Target::Link(l) if !l.gitlab => (Some(l.host.to_lowercase()), PathBuf::new()),
            Target::Number { repo: Some(r), gitlab: false, .. } | Target::Branch { repo: Some(r), gitlab: false, .. } | Target::CurrentBranch { repo: Some(r), gitlab: false, .. } => (Some(repo_arg(r, false)?.0), PathBuf::new()),
            Target::Number { repo: None, gitlab: false, folder, .. } | Target::Branch { repo: None, gitlab: false, folder, .. } | Target::CurrentBranch { repo: None, gitlab: false, folder } => (None, folder.clone()),
            _ => return None,
        };
        match &found {
            Some(f) if *f != this => return None,
            _ => found = Some(this),
        }
    }
    found
}

/// The PRs `gh pr` says it acted on, in its own result lines only (not a PR body `gh pr view`
/// echoed): `✓ Squashed and merged pull request owner/repo#12 (title)`, `✓ Pull request
/// owner/repo#12 will be automatically merged …`, `- Reviewed pull request …`: (repo, number).
fn printed_pulls(result: &str) -> Vec<(String, u64)> {
    // Each of gh's marks with what follows it: `… pull request REF` (and its title), or
    // `Pull request REF is/was/will …`.
    const DONE: &[&str] = &["Merged", "Squashed and merged", "Rebased and merged", "Closed", "Reopened", "Approved"];
    const NOW: &[&str] = &["will be ", "was already ", "is marked as ", "is converted to ", "is already "];
    let mut found: Vec<(String, u64)> = vec![];
    for line in result.lines() {
        let line = line.trim();
        let did: &[&str] = match line.split_once(' ') {
            Some(("✓", _)) => DONE,
            Some(("-", _)) => &["Reviewed"],
            Some(("+", _)) => &["Requested changes to"],
            Some(("!", _)) => &[],
            _ => continue,
        };
        let text = &line[line.find(' ').unwrap_or(0) + 1..];
        let (after, now) = match text.strip_prefix("Pull request ") {
            Some(after) => (after, true),
            None => match did.iter().find_map(|d| text.strip_prefix(d).and_then(|t| t.strip_prefix(" pull request "))) {
                Some(after) => (after, false),
                None => continue,
            },
        };
        let (reference, rest) = after.split_once(' ').unwrap_or((after, ""));
        let ends = if now { NOW.iter().any(|a| rest.starts_with(a)) } else { rest.is_empty() || (rest.starts_with('(') && rest.ends_with(')')) };
        let Some((repo, number)) = reference.split_once('#').filter(|_| ends) else { continue };
        let name_ok = |p: &str| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
        let ok = repo.split_once('/').is_some_and(|(o, r)| name_ok(o) && name_ok(r));
        if let (true, Ok(n)) = (ok, number.parse::<u64>()) {
            if n > 0 && !found.iter().any(|(r, m)| r == repo && *m == n) {
                found.push((repo.to_string(), n));
            }
        }
    }
    found
}

/// Whether Claude Code says a Bash call failed: `Exit code 1` before its output, or it timed
/// out (its folder wasn't kept either way).
fn call_failed(result: &str) -> bool {
    let start = result.trim_start();
    (start.starts_with("Exit code ") && !start.starts_with("Exit code 0")) || start.starts_with("Command timed out") || start.starts_with("<tool_use_error>")
}

/// Where `cd`'s argument leads.
enum To {
    Known(PathBuf),
    /// Somewhere the line doesn't say: `cd "$DIR"`, `cd $(git rev-parse --show-toplevel)`.
    Unknown,
    /// Nowhere: a folder that isn't there, or one the call's output says it couldn't go to.
    Fails,
    /// The top of the checkout this folder is in (`"$(git rev-parse --show-toplevel)"`).
    SameCheckout(PathBuf),
}

/// `git rev-parse --show-toplevel` alone (errors sent away or not).
fn is_show_toplevel(inner: &str) -> bool {
    let words: Vec<String> = tokens(inner)
        .into_iter()
        .filter_map(|t| match t {
            Token::Word(w) if w.literal => Some(Some(w.text)),
            Token::HidesErrors => None,
            _ => Some(None),
        })
        .collect::<Option<_>>()
        .unwrap_or_default();
    words == ["git", "rev-parse", "--show-toplevel"]
}

/// `export GH_REPO=x`, `unset GH_HOST`, `declare -x …`: the variables `gh` and `glab` read, as
/// these leave them (`declare` and the like: not known).
fn set_vars(how: &str, args: &[Word], vars: &mut Vars) {
    let unexport = how == "export" && args.iter().any(|a| a.literal && a.text.starts_with('-') && a.text.contains('n'));
    for a in args {
        if a.literal && a.text.starts_with('-') {
            continue;
        }
        let (name, value, append) = match a.text.split_once('=') {
            Some((n, v)) => n.strip_suffix('+').map_or((n, Some(v), false), |n| (n, Some(v), true)),
            None => (a.text.as_str(), None, false),
        };
        // `export "$NAME=x"`, `unset "$NAME"`: which one isn't known.
        if !is_name(name) {
            if !a.literal {
                *vars = Vars::unknown();
                return;
            }
            continue;
        }
        let Some(v) = vars.get_mut(name) else { continue };
        *v = match (how, value) {
            ("unset", _) => Ok(None),
            ("export", _) if unexport => Ok(None),
            ("export", Some(_)) if append => Err(()),
            ("export", Some(value)) => value_of(value, a.literal),
            // `export GH_REPO` of a variable set before, or `declare` and the like.
            _ => Err(()),
        };
    }
}

/// `PR=12`, `local PR=12`, `PR=$(gh pr view …)`: the shell's own variables as these words set
/// them (one that expands to something else, or appends, isn't known after).
fn set_locals(words: &[Word], env: &mut Env, plain: bool) {
    for w in words {
        let Some((name, value, append)) = assignment(&w.text) else { continue };
        let local = match () {
            _ if append || !plain => None,
            _ if value == CURRENT_PR => Some(Local::CurrentPr),
            _ if w.literal => Some(Local::Text(value.to_string())),
            _ => None,
        };
        env.set_local(name, local);
    }
}

impl Shell {
    /// `word` with what the line knows of its expansions put in: `$PR` and `${PR}` the line
    /// set, all the word is (or all an assignment's value is: `X=$PR`), and `$(gh pr view …)`,
    /// which prints of the PR it names.
    fn expand(&self, word: &Word, env: &Env) -> Word {
        if word.literal {
            return word.clone();
        }
        let (prefix, value) = match assignment(&word.text) {
            Some((name, value, false)) => (format!("{name}="), value),
            _ => (String::new(), word.text.as_str()),
        };
        let local = match word.whole_sub() {
            Some(inner) => self.stands_for(inner, env),
            _ => value
                .strip_prefix("${")
                .and_then(|v| v.strip_suffix('}'))
                .or_else(|| value.strip_prefix('$'))
                .filter(|n| is_name(n))
                .and_then(|n| env.locals.get(n).cloned()),
        };
        match local {
            Some(Local::Text(t)) => Word { text: format!("{prefix}{t}"), literal: true, tilde: false, subs: vec![] },
            Some(Local::CurrentPr) => Word { text: format!("{prefix}{CURRENT_PR}"), literal: false, tilde: false, subs: vec![] },
            None => word.clone(),
        }
    }

    /// What `$(…)` holding `inner` prints, as far as it names a PR: `gh pr view` (`glab mr
    /// view`) alone or through filters (`| jq -r .number`), of the branch's own PR or one it
    /// names in the folder's repo. (`URL=$(gh pr create)`'s PR is named by the `gh pr create`
    /// itself, read where it runs.)
    fn stands_for(&self, inner: &str, env: &Env) -> Option<Local> {
        const FILTERS: &[&str] = &["grep", "egrep", "sed", "awk", "cut", "tr", "tail", "head", "jq", "xargs", "basename"];
        let mut parts: Vec<Vec<Word>> = vec![vec![]];
        for t in tokens(inner) {
            match t {
                // Inside, `$PR` is known too; a `$(…)` in it isn't followed.
                Token::Word(w) if w.subs.is_empty() => parts.last_mut()?.push(self.expand(&w, env)),
                Token::Pipe => parts.push(vec![]),
                Token::HidesErrors => {}
                _ => return None,
            }
        }
        let filters_only = parts[1..].iter().all(|p| p.first().is_some_and(|w| w.literal && FILTERS.contains(&w.text.as_str())));
        let words = parts.first().filter(|_| filters_only)?;
        let Call::Command { at, vars, .. } = command_at(words, &env.vars) else { return None };
        let gitlab = match words.get(at).filter(|w| w.literal)?.text.rsplit('/').next()? {
            "gh" => false,
            "glab" => true,
            _ => return None,
        };
        let args = &words[at + 1..];
        if !args.first().is_some_and(|w| w.literal && w.text == if gitlab { "mr" } else { "pr" }) {
            return None;
        }
        let mut repo = vars.repo.clone();
        let mut i = 1;
        while let Some(r) = repo_flag(args, &mut i) {
            repo = r;
        }
        let verb = args.get(i).filter(|w| w.literal && w.text == "view")?.text.as_str();
        let host = if gitlab { &vars.gitlab_host } else { &vars.gh_host };
        // Of another repo, its number or branch means something else where it's used.
        match self.pr_named(&args[i + 1..], verb, repo, host, gitlab, env.folder.as_deref())? {
            Target::CurrentBranch { repo: None, .. } => Some(Local::CurrentPr),
            Target::Number { number, repo: None, .. } => Some(Local::Text(number.to_string())),
            Target::Branch { branch, repo: None, .. } => Some(Local::Text(branch)),
            Target::Link(link) => Some(Local::Text(link.url)),
            _ => None,
        }
    }

    /// Starting in the thread's folder.
    pub fn new(folder: &Path) -> Shell {
        Shell { folder: folder.to_path_buf(), home: folder.to_path_buf() }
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
            // `gh pr merge` says which PR it merged (`✓ Squashed and merged pull request
            // owner/repo#12`) where it prints no link: `gh pr merge "$URL"` of a `$(gh pr
            // create)`. A PR the call names, not one looked up from a branch later, on the host
            // its `gh` commands worked on, when they agree on one.
            if let Some((host, folder)) = worked_host(&named) {
                for (repo, number) in printed_pulls(result) {
                    named.push(Named { target: Target::Printed { number, repo, host: host.clone(), folder: folder.clone() }, worked: true });
                }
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
        // Nothing in it names a PR or moves the shell (`cd`, or `source`, `eval` and `.`, which
        // may go anywhere): not worth reading. Variables don't last past the call.
        let dot = command.split(|c: char| c.is_whitespace() || ";&|(){}".contains(c)).any(|w| w == ".");
        if !dot && !["gh", "glab", "cd", "pushd", "popd", "source", "eval"].iter().any(|n| command.contains(n)) {
            return vec![];
        }
        let tokens = tokens(command);
        let cds = tokens.iter().filter(|t| matches!(t, Token::Word(w) if w.literal && ["cd", "pushd", "popd"].contains(&w.text.as_str()))).count();
        let Ok(line) = Parser::parse(tokens) else {
            // Not a line the shell would run as read: what it ran, and where it went, aren't known.
            if cds > 0 {
                self.folder = self.home.clone();
            }
            return vec![];
        };
        let cd_failed = result.lines().filter_map(cd_error_folder).collect();
        let start = Way {
            env: Env { folder: Some(self.folder.clone()), previous: None, pushed: Some(vec![]), vars: Vars::unset(), locals: BTreeMap::new(), inexact: false },
            status: Status::Ok,
            saved: vec![],
        };
        let mut run = Run {
            shell: self,
            cd_failed,
            call_failed: call_failed(result),
            hiding: 0,
            subs: 0,
            function_locals: vec![],
            one_cd: cds == 1,
            named: vec![],
            ended: vec![vec![]],
            loops: vec![],
            functions: HashMap::new(),
            defined: vec![],
            calls: 0,
            calls_run: 0,
            passes: 0,
        };
        let mut ways = run.eval(&line, vec![start]);
        ways.extend(run.ended.pop().unwrap_or_default().into_iter().map(|(w, _)| w));
        let named = run.named;
        // Claude Code keeps the folder a call ended in only when it succeeded (`eval '…' && pwd
        // -P`): one that failed leaves the next where this one started. One that succeeded
        // didn't end on a way whose last command failed.
        if !call_failed(result) {
            let succeeded: Vec<Way> = ways.iter().filter(|w| w.status != Status::Failed).cloned().collect();
            let ways = if succeeded.is_empty() { ways } else { succeeded };
            // Somewhere unknown, or different places on different ways: the next call starts
            // where the thread does.
            self.folder = join_all(&ways).filter(|w| !w.env.inexact).and_then(|w| w.env.folder).unwrap_or_else(|| self.home.clone());
        }
        named
    }

    /// The PR `gh …` (`glab …`) names with these arguments, run in `folder` (None: unknown).
    fn forge_command(&self, args: &[Word], gitlab: bool, vars: &Vars, folder: Option<&Path>) -> Option<Named> {
        let first = args.first().filter(|w| w.literal)?;
        // Its help, or a dry run: nothing changes, nothing is looked at.
        if args.iter().take_while(|w| !(w.literal && w.text == "--")).any(|w| w.literal && ["--help", "-h", "--dry-run"].contains(&w.text.as_str())) {
            return None;
        }
        let host = if gitlab { &vars.gitlab_host } else { &vars.gh_host };
        match (gitlab, first.text.as_str()) {
            // gh's own alias: `gh co 12` is `gh pr checkout 12`.
            (false, "co") => {
                let target = self.pr_named(&args[1..], "checkout", vars.repo.clone(), host, false, folder)?;
                Some(Named { target, worked: true })
            }
            (false, "pr") | (true, "mr") => {
                // `gh pr -R o/r view 12`: `-R` is every verb's, before it too.
                let mut repo = vars.repo.clone();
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
                let target = self.pr_named(&args[i + 1..], verb, repo, host, gitlab, folder)?;
                // Looking at the branch's own PR (`gh pr view`) says nothing new: no lookup.
                (worked || !matches!(target, Target::CurrentBranch { .. })).then_some(Named { target, worked })
            }
            (false, "stack") if args.get(1).is_some_and(|v| v.literal && STACK_WRITES.contains(&v.text.as_str())) => {
                let repo = hosted(Ok(None), host, false).ok()?;
                Some(Named { target: Target::CurrentBranch { repo, gitlab: false, folder: folder?.to_path_buf() }, worked: true })
            }
            (false, "api") => {
                let (number, repo) = api_target(&args[1..], host, &vars.repo)?;
                // `{owner}/{repo}`: the folder's repo, so the folder must be known.
                let folder = match (&repo, folder) {
                    (_, Some(f)) => f.to_path_buf(),
                    (Some(_), None) => self.home.clone(),
                    (None, None) => return None,
                };
                Some(Named { target: Target::Number { number, repo, gitlab: false, folder }, worked: true })
            }
            _ => None,
        }
    }

    /// The PR `gh pr <verb> …`'s arguments name; None when it can't be told (an argument or
    /// repo that expands, a folder not known).
    fn pr_named(&self, args: &[Word], verb: &str, mut repo: Var, host: &Var, gitlab: bool, folder: Option<&Path>) -> Option<Target> {
        let takes_value = value_flags(gitlab, verb);
        // `gh pr create --head x`, `glab mr create --source-branch x`: the PR of branch x.
        let heads: &[&str] = match (gitlab, verb) {
            (false, "create") => &["-H", "--head"],
            (true, "create") => &["-s", "--source-branch"],
            _ => &[],
        };
        let mut positional: Vec<&Word> = vec![];
        let mut head: Option<Word> = None;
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
            // `$PR` of `PR=$(gh pr view)`: the branch's own, as if not given.
            if text == CURRENT_PR {
                continue;
            }
            if !text.starts_with('-') || text == "-" {
                positional.push(a);
                continue;
            }
            // A flag that expands (`--$FLAG`, `-$F`) may take the next word, the PR, as its
            // value: which PR isn't known. `--squash="$S"` carries its own.
            let known = if a.literal { text } else { &text[..text.find(['$', '`']).unwrap_or(text.len())] };
            if !a.literal && (known == "-" || (known.starts_with("--") && !known.contains('='))) {
                return None;
            }
            if text.starts_with("--") {
                // `--flag=value` carries its value; `--flag value` takes the next word.
                match text.split_once('=') {
                    Some((flag, value)) => {
                        if heads.contains(&flag) {
                            head = Some(Word { text: value.to_string(), literal: a.literal, tilde: false, subs: vec![] });
                        }
                    }
                    None if takes_value.contains(&text) => {
                        if heads.contains(&text) {
                            head = args.get(i).cloned();
                        }
                        i += 1;
                    }
                    None => {}
                }
                continue;
            }
            // `-s`, `-sd` (switches together), `-b text`, `-btext`, `-sR o/r`, `-Hbranch`: the
            // first that takes a value takes the rest of the word, or the next word. Of a word
            // that expands, only what's before the expansion is known: switches, then what may
            // be more flags.
            let mut valued = false;
            for (k, c) in known.char_indices().skip(1) {
                let flag = format!("-{c}");
                if c != 'R' && !takes_value.contains(&flag.as_str()) {
                    continue;
                }
                let rest = &text[k + c.len_utf8()..];
                let value = if rest.is_empty() {
                    i += 1;
                    args.get(i - 1).cloned()
                } else {
                    Some(Word { text: rest.trim_start_matches('=').to_string(), literal: a.literal, tilde: false, subs: vec![] })
                };
                if c == 'R' {
                    repo = value.filter(|w| w.literal).map(|w| Some(w.text)).ok_or(());
                } else if heads.contains(&flag.as_str()) {
                    head = value;
                }
                valued = true;
                break;
            }
            if !a.literal && !valued {
                return None;
            }
        }
        let first = match (positional.first().map(|w| (*w).clone()), head) {
            (Some(w), _) | (None, Some(w)) => w,
            (None, None) => return Some(Target::CurrentBranch { repo: hosted(repo, host, gitlab).ok()?, gitlab, folder: folder?.to_path_buf() }),
        };
        // `gh pr merge ""`, `"13 14"`: not a PR's name.
        if !first.literal || first.text.trim().is_empty() || first.text.contains(char::is_whitespace) {
            return None;
        }
        if let Some(link) = Link::find(&first.text).into_iter().next() {
            return Some(Target::Link(link));
        }
        let repo = hosted(repo, host, gitlab).ok()?;
        // With a repo named the folder doesn't matter; without, it says whose PR it is.
        let folder = match (&repo, folder) {
            (_, Some(f)) => f.to_path_buf(),
            (Some(_), None) => self.home.clone(),
            (None, None) => return None,
        };
        let digits = first.text.strip_prefix('#').or_else(|| first.text.strip_prefix('!')).unwrap_or(&first.text);
        Some(match digits.parse::<u64>() {
            Ok(0) => return None,
            Ok(number) => Target::Number { number, repo, gitlab, folder },
            _ => Target::Branch { branch: first.text.clone(), repo, gitlab, folder },
        })
    }
}

/// The repo `-R`/`GH_REPO` names, on the host `GH_HOST` (`GITLAB_HOST`) names: Err when that
/// can't be told (a host that expands; a host set but no repo, where which remote gh picks
/// isn't followed).
fn hosted(repo: Var, host: &Var, gitlab: bool) -> Var {
    let default = if gitlab { "gitlab.com" } else { "github.com" };
    let names_host = |r: &str| {
        let r = r.trim_start_matches("https://").trim_start_matches("http://");
        let parts: Vec<&str> = r.split('/').filter(|p| !p.is_empty()).collect();
        parts.len() >= 3 && parts[0].contains('.')
    };
    match (repo?, host) {
        (r, Ok(None)) => Ok(r),
        (r, Ok(Some(h))) if h.eq_ignore_ascii_case(default) => Ok(r),
        (Some(r), _) if names_host(&r) => Ok(Some(r)),
        (Some(r), Ok(Some(h))) => Ok(Some(format!("{h}/{r}"))),
        _ => Err(()),
    }
}

/// `-R x`, `--repo x`, `--repo=x`, `-Rx`, `-R=x` at `args[*i]`: the repo (Err when it expands),
/// past it. None when it isn't one.
fn repo_flag(args: &[Word], i: &mut usize) -> Option<Var> {
    let a = args.get(*i)?;
    if a.literal && (a.text == "-R" || a.text == "--repo") {
        *i += 2;
        return Some(args.get(*i - 1).filter(|w| w.literal).map(|w| Some(w.text.clone())).ok_or(()));
    }
    let attached = a.text.strip_prefix("--repo=").or_else(|| a.text.strip_prefix("-R=")).or_else(|| a.text.strip_prefix("-R").filter(|r| !r.is_empty()))?;
    *i += 1;
    Some(if a.literal { Ok(Some(attached.to_string())) } else { Err(()) })
}

/// What a simple command is, past variable assignments and what only runs it.
enum Call {
    /// It runs nothing read here: `command -v gh`, `env -C dir gh …`.
    Nothing,
    /// Only assignments: the variables `gh` reads among them.
    Assignments(Vec<(String, Var)>),
    /// The command's word, `gh`'s variables as it gets them, whether something runs it
    /// (`command`, `env`: not a function of the line's), and whether `exec` does (the shell
    /// ends with it).
    Command { at: usize, vars: Vars, wrapped: bool, exec: bool },
}

/// `NAME=value` or `NAME+=value`: the name, the value, whether it appends.
fn assignment(text: &str) -> Option<(&str, &str, bool)> {
    let (name, value) = text.split_once('=')?;
    let (name, append) = name.strip_suffix('+').map_or((name, false), |n| (n, true));
    is_name(name).then_some((name, value, append))
}

fn is_name(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !name.starts_with(|c: char| c.is_ascii_digit())
}

/// Where a simple command's command is, past variable assignments and what only runs it
/// (`env`, `command`, `sudo`, `nohup`, `timeout 60`…), and the variables `gh` and `glab` read as
/// they are there (`GH_REPO=x gh …`: the last one; empty: unset; `env -u`, `env -i`: unset).
fn command_at(words: &[Word], vars: &Vars) -> Call {
    let mut vars = vars.clone();
    let mut assigned = vec![];
    let (mut i, mut wrapped, mut exec) = (0, false, false);
    // Options: those in `value` take the next word; one in `stop` makes it nothing to read.
    let options = |i: &mut usize, value: &str, long_value: &[&str], stop: &str| -> bool {
        while let Some(w) = words.get(*i).filter(|w| w.literal && w.text.starts_with('-') && w.text.len() > 1) {
            *i += 1;
            if w.text == "--" {
                break;
            }
            if let Some(long) = w.text.strip_prefix("--") {
                // `env --chdir`, `--split-string`, `sudo --chdir`: where it runs, what it runs,
                // aren't followed.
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
        let Some(w) = words.get(i) else {
            // `env GH_REPO=x` alone prints the environment: it sets nothing.
            return if i == 0 || wrapped { Call::Nothing } else { Call::Assignments(assigned) };
        };
        if let Some((name, value, append)) = assignment(&w.text) {
            if let Some(v) = vars.get_mut(name) {
                // `GH_REPO+=x`: what it ends as isn't known.
                *v = if append { Err(()) } else { value_of(value, w.literal) };
                assigned.push((name.to_string(), v.clone()));
            }
            i += 1;
            continue;
        }
        if !w.literal {
            return Call::Command { at: i, vars, wrapped, exec };
        }
        i += 1;
        let runner = !matches!(w.text.as_str(), "command" | "builtin" | "nohup" | "noglob" | "nocorrect" | "time" | "exec" | "env" | "sudo" | "doas" | "nice" | "timeout" | "gtimeout");
        if runner {
            return Call::Command { at: i - 1, vars, wrapped, exec };
        }
        wrapped = true;
        exec |= w.text == "exec";
        let ok = match w.text.as_str() {
            "command" => options(&mut i, "", &[], "vV"),
            "builtin" | "nohup" | "noglob" | "nocorrect" | "time" => options(&mut i, "", &[], ""),
            "exec" => options(&mut i, "a", &[], ""),
            "env" => {
                // `-i`, `-`: an empty environment; `-u NAME`: NAME unset.
                let mut ok = true;
                while let Some(o) = words.get(i).filter(|w| w.text.starts_with('-')) {
                    i += 1;
                    let t = o.text.as_str();
                    if !o.literal {
                        vars = Vars::unknown();
                        continue;
                    }
                    if t == "--" {
                        break;
                    }
                    if t == "-" || t == "--ignore-environment" {
                        vars = Vars::unset();
                        continue;
                    }
                    if let Some(long) = t.strip_prefix("--") {
                        let (flag, value) = long.split_once('=').map_or((long, None), |(f, v)| (f, Some(v)));
                        match flag {
                            "chdir" | "split-string" => ok = false,
                            "unset" => {
                                let name = match value {
                                    Some(v) => Some(v.to_string()),
                                    None => {
                                        i += 1;
                                        words.get(i - 1).map(|w| if w.literal { w.text.clone() } else { "$".into() })
                                    }
                                };
                                match name {
                                    // A name that expands: any of them.
                                    Some(n) if n.contains('$') || n.contains('`') => vars = Vars::unknown(),
                                    Some(n) => {
                                        if let Some(v) = vars.get_mut(&n) {
                                            *v = Ok(None);
                                        }
                                    }
                                    None => {}
                                }
                            }
                            _ => {}
                        }
                        continue;
                    }
                    for (k, c) in t.char_indices().skip(1) {
                        match c {
                            'i' => vars = Vars::unset(),
                            'C' | 'S' => ok = false,
                            'u' | 'P' => {
                                let rest = &t[k + 1..];
                                let name = if rest.is_empty() {
                                    i += 1;
                                    words.get(i - 1).map(|w| if w.literal { w.text.clone() } else { "$".into() })
                                } else {
                                    Some(rest.to_string())
                                };
                                if c == 'u' {
                                    match name {
                                        Some(n) if n.contains('$') => vars = Vars::unknown(),
                                        Some(n) => {
                                            if let Some(v) = vars.get_mut(&n) {
                                                *v = Ok(None);
                                            }
                                        }
                                        None => {}
                                    }
                                }
                                break;
                            }
                            _ => {}
                        }
                    }
                }
                ok
            }
            "sudo" | "doas" => options(&mut i, "ughpCRTUrt", &["user", "group", "host", "prompt", "close-from", "role", "type", "other-user", "command-timeout"], "D"),
            "nice" => options(&mut i, "n", &["adjustment"], ""),
            "timeout" | "gtimeout" => {
                let ok = options(&mut i, "sk", &["signal", "kill-after"], "");
                // Its duration.
                i += 1;
                ok
            }
            _ => true,
        };
        if !ok {
            return Call::Nothing;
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

/// `gh api repos/o/r/pulls/5/merge -X PUT`: the PR a call to GitHub's API changes (a method
/// other than GET, or fields, which make it POST), on `--hostname`'s host or `GH_HOST`'s, and
/// its repo: None for `repos/{owner}/{repo}/…`, the folder's (or `GH_REPO`'s, `repo`). Only
/// words that don't expand count, and a flag's value is never the path.
fn api_target(args: &[Word], host: &Var, repo: &Var) -> Option<(u64, Option<String>)> {
    const TAKES_VALUE: &[&str] = &["-X", "--method", "-f", "--raw-field", "-F", "--field", "-H", "--header", "--input", "-q", "--jq", "-t", "--template", "--cache", "-p", "--preview", "--hostname"];
    let (mut method, mut fields, mut path, mut host) = (None::<String>, false, None::<&Word>, host.clone());
    let mut i = 0;
    while let Some(a) = args.get(i) {
        i += 1;
        let t = a.text.as_str();
        if !t.starts_with('-') || t == "-" {
            path = path.or(Some(a));
            continue;
        }
        // `--flag=value`; `-Xvalue`, `-X=value` (its second character may not be ASCII).
        let short = t.char_indices().nth(2).map(|(k, _)| k).filter(|_| !t.starts_with("--"));
        let (flag, attached) = match (t.split_once('='), short) {
            (Some((f, v)), _) if t.starts_with("--") => (f, Some(v)),
            (_, Some(k)) => (&t[..k], Some(t[k..].strip_prefix('=').unwrap_or(&t[k..]))),
            _ => (t, None),
        };
        if !TAKES_VALUE.contains(&flag) {
            continue;
        }
        let value = match attached {
            Some(v) => Some((v.to_string(), a.literal)),
            None => {
                i += 1;
                args.get(i - 1).map(|w| (w.text.clone(), w.literal))
            }
        };
        match flag {
            "-X" | "--method" => method = Some(value.filter(|(_, literal)| *literal)?.0.to_uppercase()),
            "-f" | "--raw-field" | "-F" | "--field" | "--input" => fields = true,
            "--hostname" => host = value.map_or(Err(()), |(v, literal)| value_of(&v, literal)),
            _ => {}
        }
    }
    let path = path.filter(|p| p.literal)?;
    let after = path.text.trim_start_matches('/').strip_prefix("repos/")?;
    let mut parts = after.split('/');
    let (owner, name, pulls, number) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    if pulls != "pulls" {
        return None;
    }
    let number: u64 = number.parse().ok()?;
    let method = method.unwrap_or_else(|| (if fields { "POST" } else { "GET" }).to_string());
    if method == "GET" {
        return None;
    }
    let named = match (owner, name) {
        ("{owner}", "{repo}") => repo.clone(),
        (o, r) if o.contains(['{', '}']) || r.contains(['{', '}']) => return None,
        (o, r) => Ok(Some(format!("{o}/{r}"))),
    };
    Some((number, hosted(named, &host, false).ok()?))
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
    look_up_within(link, path_env, LOOK_UP_TIMEOUT)
}

/// How long a lookup may take before it's given up (and its process group ended): a `gh`
/// waiting on a network that's gone shouldn't hold the PRs tab's lookups forever.
pub const LOOK_UP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// `look_up`, given up after `timeout`.
pub fn look_up_within(link: &Link, path_env: Option<&str>, timeout: std::time::Duration) -> Result<PullRequest, String> {
    if let Some(mock) = mock_pulls() {
        return mock?.into_iter().find(|p| link.matches(p)).ok_or_else(|| "not in the mock file".to_string());
    }
    let (tool, args): (&str, Vec<String>) = if link.gitlab {
        ("glab", vec!["mr".into(), "view".into(), link.url.clone(), "--output".into(), "json".into()])
    } else {
        ("gh", vec!["pr".into(), "view".into(), link.url.clone(), "--json".into(), FIELDS.into()])
    };
    // The login shell's environment (opened from the Dock the app's own PATH has no Homebrew,
    // and the tokens' variables are missing), without `GH_REPO` and the like: the link names
    // its repo. In a process group of its own, ended with everything it started on a timeout.
    let output = crate::git::Cli::new(tool, path_env).for_forge().run(&args, None, timeout, &[]);
    if output.launch_failed {
        return Err(output.stderr);
    }
    if output.timed_out {
        return Err(format!("{tool} took longer than {} s", timeout.as_secs()));
    }
    if output.status != Some(0) {
        return Err(output.stderr.trim().to_string());
    }
    let v: Value = serde_json::from_str(&output.stdout).map_err(|e| e.to_string())?;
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
    let out = Command::new("git").args(["remote", "get-url", "origin"]).current_dir(still_there(folder)?).output().ok()?;
    let remote = GitRemote::parse(&String::from_utf8_lossy(&out.stdout))?;
    let gitlab = remote.host.contains("gitlab");
    Some((remote.host, remote.path, gitlab))
}

/// The repo `gh` takes a bare number for in `folder` (`gh pr merge 12`), as `origin` gives it,
/// chosen as gh does without a terminal (its `BaseRepo`): the remote `gh repo set-default`
/// marked (`remote.<name>.gh-resolved`: `base`, or `owner/repo` on that remote's host), else
/// the first of `upstream`, `github`, `origin` and then the rest, among remotes not on GitLab.
/// A fork's clone (origin `me/proj`, upstream `acme/proj`) is upstream's: gh merges acme/proj#12.
/// With no such remote, the origin's (a GitLab one, for `glab`).
pub fn gh_repo(folder: &Path) -> Option<(String, String, bool)> {
    let at = still_there(folder)?;
    let git = |args: &[&str]| {
        Command::new("git").args(args).current_dir(&at).output().ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    };
    // Each remote's URL and resolution, in the config's order: (name, url, gh-resolved).
    let mut remotes: Vec<(String, Option<String>, Option<String>)> = vec![];
    for line in git(&["config", "--get-regexp", r"^remote\..*\.(url|gh-resolved)$"]).unwrap_or_default().lines() {
        let Some((key, value)) = line.split_once(' ') else { continue };
        let Some((name, field)) = key.strip_prefix("remote.").and_then(|k| k.rsplit_once('.')) else { continue };
        let at = match remotes.iter().position(|(n, ..)| n == name) {
            Some(i) => i,
            None => {
                remotes.push((name.to_string(), None, None));
                remotes.len() - 1
            }
        };
        match field {
            "url" => remotes[at].1 = remotes[at].1.take().or(Some(value.trim().to_string())),
            _ => remotes[at].2 = Some(value.trim().to_string()),
        }
    }
    // Not GitLab's (a URL `insteadOf` rewrites, not parsed here, may be GitHub's).
    remotes.retain(|(_, url, _)| url.as_deref().and_then(GitRemote::parse).is_none_or(|r| r.forge != Some(Forge::GitLab)));
    let score = |name: &str| match name.to_ascii_lowercase().as_str() {
        "upstream" => 3,
        "github" => 2,
        "origin" => 1,
        _ => 0,
    };
    remotes.sort_by_key(|(name, ..)| std::cmp::Reverse(score(name)));
    let url_of = |name: &str| git(&["remote", "get-url", name]).and_then(|u| GitRemote::parse(&u));
    let found = match remotes.iter().find(|(.., resolved)| resolved.as_deref().is_some_and(|r| !r.is_empty())) {
        Some((name, _, Some(resolved))) => {
            let remote = url_of(name)?;
            match resolved.as_str() {
                "base" => remote,
                full => GitRemote::new(&remote.host, full, remote.forge),
            }
        }
        _ => match remotes.first() {
            Some((name, ..)) => url_of(name)?,
            None => return origin(folder),
        },
    };
    let gitlab = found.host.contains("gitlab");
    Some((found.host, found.path, gitlab))
}

/// `folder`, or when it's gone (a worktree removed since a call ran in it) the checkout it was
/// made from, when the path says which: Claude Code's `<repo>/.claude/worktrees/<name>`, if
/// `<repo>` is still the top of a checkout. Any other folder above it may be another repo's
/// (a clone inside a clone): None.
pub fn still_there(folder: &Path) -> Option<PathBuf> {
    if folder.is_dir() {
        return Some(folder.to_path_buf());
    }
    let text = folder.to_str()?;
    let main = Path::new(&text[..text.find("/.claude/worktrees/")?]);
    let out = Command::new("git").args(["rev-parse", "--show-toplevel"]).current_dir(main).output().ok().filter(|o| o.status.success())?;
    let top = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    (top.canonicalize().ok()? == main.canonicalize().ok()?).then(|| main.to_path_buf())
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
            let Call::Command { at, .. } = command_at(words, &Vars::unset()) else { return false };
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

    /// A shell in `at`, a folder that isn't there: the reader never asks.
    fn test_shell(at: &str) -> Shell {
        Shell::new(Path::new(at))
    }

    /// A branch's own PR is the folder's current branch's, looked up when it's shown: what
    /// the thread's `git` commands did to the branch isn't followed (`checkout -`, a file
    /// restored, a switch that failed, a subfolder's), so it's never kept as another's.
    #[test]
    fn a_branchs_own_pr_is_the_current_branchs() {
        let cases: &[(&[(&str, &str)], &str)] = &[
            (&[("git checkout -b feat-a", ""), ("git checkout -b feat-b", ""), ("git checkout -", "")], "W current @/w"),
            (&[("git switch -c feat-a", ""), ("git switch main", ""), ("git switch -", "")], "W current @/w"),
            (&[("git checkout -b feat-a", ""), ("git checkout src/lib.rs", "")], "W current @/w"),
            (&[("git checkout -b feat-a", ""), ("git checkout -b feat-b", "Exit code 128\nfatal: a branch named 'feat-b' already exists")], "W current @/w"),
            (&[("cd packages/api && git checkout -b feat-a", ""), ("cd /w && git checkout -b feat-b", ""), ("cd packages/api", "")], "W current @/w/packages/api"),
            (&[("git worktree add .claude/worktrees/x -b yhpr/x && cd .claude/worktrees/x", "")], "W current @/w/.claude/worktrees/x"),
        ];
        for (before, want) in cases {
            let mut shell = test_shell("/w");
            for (c, result) in *before {
                shell.named("Bash", &serde_json::json!({ "command": c }).to_string(), result);
            }
            let got: Vec<String> = shell.named("Bash", &serde_json::json!({ "command": "gh pr merge --auto --squash" }).to_string(), "").iter().map(show).collect();
            assert_eq!(got, [*want], "after {before:?}");
        }
    }

    /// A folder that's gone stands for the checkout it came from only when its path says which
    /// (`<repo>/.claude/worktrees/x`) and that's still the top of a checkout: never a folder
    /// above it that's another repo's (a clone inside a clone).
    #[test]
    fn a_gone_folder_stands_only_for_its_own_checkout() {
        let dir = std::env::temp_dir().join(format!("yh-still-there-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let b = dir.join("b");
        std::fs::create_dir_all(b.join("vendor").join("sub")).unwrap();
        assert!(Command::new("git").args(["init", "-q"]).current_dir(&b).status().unwrap().success());
        assert_eq!(still_there(&b), Some(b.clone()), "there: itself");
        assert_eq!(still_there(&b.join("vendor/a")), None, "a clone inside B, gone: not B");
        assert_eq!(still_there(&b.join("a")), None, "a clone right inside B, gone: not B");
        assert_eq!(still_there(&b.join(".claude/worktrees/x")), Some(b.clone()));
        assert_eq!(still_there(&b.join(".claude/worktrees/x/app")), Some(b.clone()));
        assert_eq!(still_there(&b.join("vendor/sub/.claude/worktrees/x")), None, "vendor/sub isn't a checkout's top");
        assert_eq!(still_there(&dir.join("gone/.claude/worktrees/x")), None);
        assert_eq!(still_there(&dir.join("b-feat")), None, "a sibling worktree, gone");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A `gh` that hangs (a network gone) is given up after the timeout, with what it started;
    /// one that answers is read, with the shell's `GH_REPO` not passed on.
    #[test]
    fn a_lookup_that_hangs_is_given_up() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("yh-look-up-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let gh = dir.join("gh");
        let link = Link::parse("https://github.com/o/r/pull/7").unwrap();
        let path = format!("{}:/usr/bin:/bin", dir.display());
        std::fs::write(&gh, "#!/bin/sh\nsleep 30 &\nwait\n").unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let start = std::time::Instant::now();
        let got = look_up_within(&link, Some(&path), std::time::Duration::from_secs(1));
        assert!(start.elapsed() < std::time::Duration::from_secs(5), "took {:?}", start.elapsed());
        assert!(got.as_ref().is_err_and(|e| e.contains("longer than")), "{got:?}");
        std::fs::write(&gh, "#!/bin/sh\n[ -n \"$GH_REPO\" ] && exit 3\necho '{\"number\": 7, \"title\": \"T\", \"state\": \"OPEN\"}'\n").unwrap();
        let got = look_up_within(&link, Some(&path), std::time::Duration::from_secs(10));
        assert_eq!(got.map(|p| p.title), Ok("T".to_string()));
        let _ = std::fs::remove_dir_all(&dir);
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
        // What `$(…)` runs is read too.
        assert_eq!(targets(&mut shell, "x=$(gh pr view 15 --json url); echo $x"), vec![at(15, "/w")]);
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
            Target::Printed { number, repo, host, folder } => format!("{how} printed {repo}#{number} on {} @{}", host.as_deref().unwrap_or("origin"), folder.display()),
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
            // Folders as named: a worktree since removed was there when the call ran (the
            // reader never asks whether it's there now), unless the call's output says the
            // `cd` failed.
            ("cd .claude/worktrees/agent-1 && gh pr merge 12 --squash", "", &["W #12 @/w/.claude/worktrees/agent-1"]),
            ("cd .claude/worktrees/agent-1 && gh pr merge 12", "Exit code 1\n(eval):cd:1: no such file or directory: .claude/worktrees/agent-1", &[]),
            ("cd /gone/wt && gh pr merge --squash", "", &["W current @/gone/wt"]),
            // A failed call whose `cd` would have said so: it went there (the merge did, the
            // branch's deletion didn't). One that hid its errors: not known.
            ("cd .claude/worktrees/a && gh pr merge 12 --delete-branch", "Exit code 1\nfailed to delete local branch a: checked out", &["W #12 @/w/.claude/worktrees/a"]),
            ("cd .claude/worktrees/a 2>/dev/null && gh pr merge 12", "Exit code 1", &[]),
            ("cd .claude/worktrees/a &>/dev/null && gh pr merge 12", "Exit code 1", &[]),
            ("cd .claude/worktrees/a 2>/dev/null && gh pr merge 12", "", &["W #12 @/w/.claude/worktrees/a"]),
            ("cd .claude/worktrees/a 2>&1 && gh pr merge 12", "Exit code 1\nmerge failed", &["W #12 @/w/.claude/worktrees/a"]),
            // Errors kept out of the output: only those of the `cd`, or of a group or subshell
            // around it, say nothing of whether it failed.
            ("cd .claude/worktrees/a && gh pr merge 12 --squash --delete-branch 2>/dev/null", "Exit code 1", &["W #12 @/w/.claude/worktrees/a"]),
            ("cd .claude/worktrees/a && gh pr checks 12 2>/dev/null", "Exit code 8", &["L #12 @/w/.claude/worktrees/a"]),
            ("{ cd .claude/worktrees/a; } 2>/dev/null && gh pr merge 12", "Exit code 1", &[]),
            ("( cd .claude/worktrees/a && gh pr merge 12 ) &>/dev/null", "Exit code 1", &[]),
            ("cd .claude/worktrees/a >/dev/null 2>&1 && gh pr merge 12", "Exit code 1", &[]),
            ("2>/dev/null cd .claude/worktrees/a && gh pr merge 12", "Exit code 1", &[]),
            ("cd .claude/worktrees/a 2>&- && gh pr merge 12", "Exit code 1", &[]),
            ("cd .claude/worktrees/a 2>&1 >/dev/null && gh pr merge 12", "Exit code 1", &["W #12 @/w/.claude/worktrees/a"]),
            ("cd .claude/worktrees/a >/dev/null && gh pr merge 12", "Exit code 1", &["W #12 @/w/.claude/worktrees/a"]),
            ("cd .claude/worktrees/a 2>/dev/null\ngh pr view 3", "", &["L #3 @/w/.claude/worktrees/a"]),
            ("cd .claude/worktrees/a 2>/dev/null; gh pr view 3 2>/dev/null", "", &["L #3 @/w/.claude/worktrees/a"]),
            // What `$(…)` runs names PRs too; `gh pr create`'s output is its PR.
            ("URL=$(gh pr create --fill) && gh pr merge \"$URL\" --auto --squash", "", &["W current @/w"]),
            ("URL=$(gh pr create --fill --head feat-x); gh pr merge $URL", "", &["W branch feat-x @/w"]),
            ("PR_NUM=$(gh pr create --fill | grep -o '[0-9]*$') && gh pr merge $PR_NUM --auto", "", &["W current @/w"]),
            ("OUT=$(gh pr merge 12 --squash 2>&1)", "", &["W #12 @/w"]),
            ("echo \"merged: $(gh pr merge 12 --squash)\"", "", &["W #12 @/w"]),
            ("x=$(echo $(gh pr merge 3))", "", &["W #3 @/w"]),
            ("x=$(cd app && gh pr merge 3); gh pr view 4", "", &["W #3 @/w/app", "L #4 @/w"]),
            ("echo `gh pr merge 3`", "", &[]),
            ("OUT=$(glab mr create --fill); glab mr merge $OUT", "", &["W glab current @/w"]),
            // What `gh pr` says it did, where it prints no link.
            // On the host of the folder's origin, or the one the call named; none when its
            // `gh` commands worked on two, or on GitLab too: never github.com by default.
            ("URL=$(gh pr create --fill) && gh pr merge \"$URL\" --auto --squash", "✓ Pull request acme/top#78 will be automatically merged via squash when all requirements are met", &["W current @/w", "W printed acme/top#78 on origin @/w"]),
            ("gh pr merge 12 --squash", "✓ Squashed and merged pull request acme/top#12 (Fix it)", &["W #12 @/w", "W printed acme/top#12 on origin @/w"]),
            ("cd app && gh pr merge 12", "✓ Merged pull request acme/top#12 (Fix it)", &["W #12 @/w/app", "W printed acme/top#12 on origin @/w/app"]),
            ("gh pr merge 12 -R ghe.corp/corp/api", "✓ Merged pull request corp/api#12 (x)", &["W #12 -R ghe.corp/corp/api @/w", "W printed corp/api#12 on ghe.corp @"]),
            ("GH_HOST=ghe.corp gh pr merge 12 -R corp/api", "✓ Merged pull request corp/api#12 (x)", &["W #12 -R ghe.corp/corp/api @/w", "W printed corp/api#12 on ghe.corp @"]),
            ("gh pr merge 12 -R corp/api", "✓ Merged pull request corp/api#12 (x)", &["W #12 -R corp/api @/w", "W printed corp/api#12 on github.com @"]),
            ("gh pr merge https://ghe.corp/corp/api/pull/12", "✓ Merged pull request corp/api#12 (x)", &["W https://ghe.corp/corp/api/pull/12", "W printed corp/api#12 on ghe.corp @"]),
            ("GH_HOST=ghe.corp gh pr merge 12", "✓ Merged pull request corp/api#12 (x)", &[]),
            ("gh pr merge 1 && cd app && gh pr merge 2", "✓ Merged pull request a/b#1 (x)\n✓ Merged pull request a/b#2 (y)", &["W #1 @/w", "W #2 @/w/app"]),
            ("gh pr merge 1 -R ghe.corp/a/b && gh pr merge 2", "✓ Merged pull request a/b#1 (x)", &["W #1 -R ghe.corp/a/b @/w", "W #2 @/w"]),
            ("gh pr merge 1 && glab mr merge 2", "✓ Merged pull request a/b#1 (x)", &["W #1 @/w", "W !2 @/w"]),
            // Only gh's own lines: not a PR body `gh pr view` echoed.
            ("gh pr edit 12 --add-label x && gh pr view 12", "https://github.com/o/r/pull/12\ntitle:\tx\n--\nFollows pull request o/r#40\n- Merged pull request o/r#41 earlier\n* ✓ Merged pull request o/r#42 (x)\n✓ Merged pull request o/r#43 too\n> Merged pull request o/r#44 (x)", &["W #12 @/w", "W https://github.com/o/r/pull/12"]),
            ("gh pr review 12 --comment -b ok", "- Reviewed pull request o/r#12", &["W #12 @/w", "W printed o/r#12 on origin @/w"]),
            ("gh pr review 12 -r -b no", "+ Requested changes to pull request o/r#12", &["W #12 @/w", "W printed o/r#12 on origin @/w"]),
            ("gh pr merge 12", "! Pull request o/r#12 was already merged", &["W #12 @/w", "W printed o/r#12 on origin @/w"]),
            ("gh pr merge 12", "- Merged pull request o/r#12\n! Merged pull request o/r#13\n✓ Pull request o/r#14 (x)\n✓ Pull request #15 will be merged", &["W #12 @/w"]),
            ("gh pr view 3 && git log -1", "Merge pull request acme/x#5 from y\npull request #6", &["L #3 @/w"]),
            ("glab mr merge 3", "pull request acme/top#9", &["W !3 @/w"]),
            // The top of the checkout it's in: the same repo and branch, the folder not known.
            ("cd \"$(git rev-parse --show-toplevel)\" && gh pr merge 4", "", &["W #4 @/w"]),
            ("cd \"$(git rev-parse --show-toplevel 2>/dev/null)\" && gh pr merge --squash", "", &["W current @/w"]),
            ("cd /w/app && cd $(git rev-parse --show-toplevel) && gh pr merge 4", "", &["W #4 @/w/app"]),
            ("cd $(git rev-parse --show-toplevel) && cd app && gh pr view 4", "", &[]),
            ("cd \"$(git rev-parse --show-toplevel)/app\" && gh pr view 4", "", &[]),
            ("cd \"$(git rev-parse --show-toplevel)\" && cd /w/web && gh pr view 4", "", &["L #4 @/w/web"]),
            // Values that name no PR: nothing asked.
            ("for pr in 12 ''; do gh pr merge \"$pr\"; done", "", &["W #12 @/w"]),
            ("for pr in 12 '13 14'; do gh pr view $pr; done", "", &["L #12 @/w"]),
            ("for pr in 0; do gh pr view $pr; done", "", &[]),
            ("PR=; gh pr merge \"$PR\"", "", &[]),
            ("PR=' '; gh pr merge \"$PR\"", "", &[]),
            ("gh pr view 0", "", &[]),
            ("gh pr view \"\"", "", &[]),
            // `local` ends with its function.
            ("PR=12; f() { local PR=13; }; f; gh pr merge $PR", "", &["W #12 @/w"]),
            ("f() { local PR=13; gh pr merge $PR; }; f; gh pr view $PR", "", &["W #13 @/w"]),
            ("f() { typeset PR=13; }; PR=12; f; gh pr merge $PR", "", &["W #12 @/w"]),
            ("f() { PR=13; }; PR=12; f; gh pr merge $PR", "", &["W #13 @/w"]),
            // Loop variables: once per word spelled out.
            ("for pr in 12 13 14; do gh pr merge $pr --squash; done", "", &["W #12 @/w", "W #13 @/w", "W #14 @/w"]),
            ("for pr in 12 13 14\ndo\n  gh pr merge \"$pr\" --squash --delete-branch\ndone", "", &["W #12 @/w", "W #13 @/w", "W #14 @/w"]),
            ("for pr in 12 13; do gh pr merge ${pr} --squash; done", "", &["W #12 @/w", "W #13 @/w"]),
            ("for pr in 12 13; do gh pr view $pr || break; done", "", &["L #12 @/w", "L #13 @/w"]),
            ("for pr in 12 13; do gh pr view $pr; continue; gh pr close $pr; done; gh pr view 9", "", &["L #12 @/w", "L #13 @/w", "L #9 @/w"]),
            ("for pr in 12 13; do gh pr view $pr; break; done; gh pr view 9", "", &["L #12 @/w", "L #9 @/w"]),
            ("for pr in {12..14}; do gh pr merge $pr; done", "", &[]),
            ("for pr in 12 $MORE; do gh pr merge $pr; done", "", &[]),
            ("for pr in $(gh pr list -q .number); do gh pr merge $pr; done", "", &[]),
            ("for pr in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17; do gh pr view $pr; done", "", &[]),
            ("for pr; do gh pr view $pr; done", "", &[]),
            ("select pr in 12 13; do gh pr view $pr; done", "", &[]),
            ("for d in app web; do (cd $d && gh pr view 1); done", "", &["L #1 @/w/app", "L #1 @/w/web"]),
            ("for pr in 12 13; do gh pr view $pr; done; gh pr view $pr", "", &["L #12 @/w", "L #13 @/w"]),
            ("for a in 1 2; do for b in 3 4; do gh pr view $a$b; done; done", "", &[]),
            ("for a in 1 2; do for b in 3 4; do gh pr view $b; done; done", "", &["L #3 @/w", "L #4 @/w"]),
            // The shell's own variables.
            ("PR=12; gh pr merge $PR --squash", "", &["W #12 @/w"]),
            ("PR=12 && gh pr merge \"${PR}\"", "", &["W #12 @/w"]),
            ("export PR=12; gh pr view $PR", "", &["L #12 @/w"]),
            ("PR=12; unset PR; gh pr merge $PR", "", &[]),
            ("PR=12; read PR; gh pr merge $PR", "", &[]),
            ("(PR=12); gh pr merge $PR", "", &[]),
            ("if [ -n \"$X\" ]; then PR=12; else PR=13; fi; gh pr merge $PR", "", &[]),
            ("PR=12; PR+=3; gh pr merge $PR", "", &[]),
            ("declare -i PR=12+1; gh pr merge $PR", "", &[]),
            ("PR=12; local -i PR=7*2; gh pr merge $PR", "", &[]),
            ("local PR=12; gh pr merge $PR", "", &["W #12 @/w"]),
            ("PR=12; (( PR = 5 )); gh pr merge $PR", "", &[]),
            ("PR=12 gh pr merge $PR", "", &[]),
            ("gh pr view {12,13}", "", &[]),
            // What `$(gh pr view …)` prints names that PR.
            ("PR=$(gh pr view --json number -q .number) && gh pr merge $PR --squash", "", &["W current @/w"]),
            ("PR=$(gh pr view --json number -q .number)\ngh pr merge \"$PR\" --squash --delete-branch", "", &["W current @/w"]),
            ("gh pr merge \"$(gh pr view --json number -q .number)\" --squash", "", &["W current @/w"]),
            ("cd /w/app && PR=$(gh pr view --json number -q .number) && gh pr merge $PR", "", &["W current @/w/app"]),
            ("PR=$(gh pr view feat-x --json number -q .number); gh pr merge $PR", "", &["W branch feat-x @/w"]),
            ("PR=$(gh pr view --json number | jq -r .number) && gh pr merge $PR --squash", "", &["W current @/w"]),
            ("PR=$(gh pr view --json number | jq -r .number | sh) && gh pr merge $PR", "", &[]),
            ("PR=$(gh pr view 12 --json url -q .url); gh pr merge $PR", "", &["W #12 @/w"]),
            ("PR=$(gh pr view -R o/r --json number -q .number); gh pr merge $PR", "", &[]),
            ("PR=$(gh pr list --json number -q '.[0].number'); gh pr merge $PR", "", &[]),
            ("PR=$(gh pr view --json number -q .number); gh pr merge $PR -R o/r", "", &["W current -R o/r @/w"]),
            ("GH_REPO=$(gh pr view --json number -q .number) gh pr view 4", "", &[]),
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
            ("x=$(gh pr view 15 --json url); echo $x", "", &["L #15 @/w"]),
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
            ("cd nonexistent && gh pr view 12", "(eval):cd:1: no such file or directory: nonexistent", &[]),
            ("cd nonexistent; gh pr view 12", "(eval):cd:1: no such file or directory: nonexistent", &["L #12 @/w"]),
            ("cd app && gh pr view 3", "(eval):cd:1: no such file or directory: app", &[]),
            ("cd $(git rev-parse --show-toplevel) && gh pr view 12", "", &["L #12 @/w"]),
            ("cd \"$WORKTREE\" && gh pr view 12", "", &[]),
            ("cd \"$WORKTREE\" && gh pr view 12 -R o/r", "", &["L #12 -R o/r @/w"]),
            ("cd app || cd fallback; gh pr view 12", "", &["L #12 @/w/app"]),
            ("cd nonexistent || cd web; gh pr view 12", "(eval):cd:1: no such file or directory: nonexistent", &["L #12 @/w/web"]),
            ("cd app || exit 1\ngh pr view 3", "", &["L #3 @/w/app"]),
            ("cd nonexistent || exit 1\ngh pr view 3", "(eval):cd:1: no such file or directory: nonexistent", &[]),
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
            ("for n in 1 2 3; do gh pr view $n; done", "", &["L #1 @/w", "L #2 @/w", "L #3 @/w"]),
            ("for n in 101 102; do echo $n; done; gh pr view 103", "", &["L #103 @/w"]),
            ("case $x in a) gh pr view 1;; esac", "", &["L #1 @/w"]),
            ("(case $x in a) cd app;; esac; gh pr view 2); gh pr view 3", "", &["L #3 @/w"]),
            ("{ cd lib; gh pr view 4; }", "", &["L #4 @/w/lib"]),
            ("go() { cd app; }; go; gh pr view 5", "", &["L #5 @/w/app"]),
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
            // From the second review: a `$(…)` on a heredoc's line kept that heredoc's body
            // from being skipped.
            ("cat <<'EOF' > \"/tmp/$(date +%s).md\"\ngh pr merge 99\nEOF", "", &[]),
            ("gh pr create --body-file - <<'EOF' --title \"$(git log -1 --format=%s)\"\ngh pr merge 99\nEOF", "", &["W current @/w"]),
            ("cat <<'EOF' | tee \"$(mktemp)\"\ngh pr merge 99\nEOF\ngh pr view 4", "", &["L #4 @/w"]),
            // Claude Code's own way of writing a PR's body.
            (
                "gh pr create --title \"Fix it\" --body \"$(cat <<'EOF'\n## Summary\n- don't gh pr view 12\ngh pr merge 13\n\n## Test plan\n- [ ] cd app && gh pr view 14\nEOF\n)\"",
                "",
                &["W current @/w"],
            ),
            (
                "git push -u origin HEAD && gh pr create --head yhpr/x --title \"x\" --body \"$(cat <<'EOF'\ngh pr view 12\nEOF\n)\"",
                "",
                &["W branch yhpr/x @/w"],
            ),
            // `$'…'` and `'` are plain characters inside `"…"`.
            ("echo \"foo $'bar\" 'baz \"; gh pr view 12; echo \"'", "", &[]),
            ("echo \"cost $'5\" && gh pr view 12", "", &["L #12 @/w"]),
            ("echo \"${MSG:-don't}\" 'foo }\"; gh pr view 12; echo \"'", "", &[]),
            ("echo \"${MSG:-don't}\" && gh pr view 12", "", &["L #12 @/w"]),
            // A `case` after `then` in a `$(…)`: its pattern's `)` doesn't end the `$(…)`.
            ("x=$(if false; then case $a in x) gh pr view 12;; esac; fi)", "", &[]),
            // Quotes in `arr=(…)`, a backtick inside quotes in backticks.
            ("arr=(\"a\\\" ) ; gh pr view 12; ( \\\"\")", "", &[]),
            ("arr=(\"$(echo \"a)\")\" \"; gh pr view 12\")", "", &[]),
            ("x=`echo '`'` ; echo 'gh pr view 12'", "", &[]),
            // `GH_HOST`, `GITLAB_HOST`, `export`, `env -u`, `env -i`.
            ("GH_HOST=ghe.corp gh pr view 5 -R acme/api", "", &["L #5 -R ghe.corp/acme/api @/w"]),
            ("GH_HOST=ghe.corp GH_REPO=acme/api gh pr view 5", "", &["L #5 -R ghe.corp/acme/api @/w"]),
            ("GH_HOST=ghe.corp gh pr view 5", "", &[]),
            ("GH_HOST=github.com gh pr view 5", "", &["L #5 @/w"]),
            ("GH_HOST=$H gh pr view 5 -R o/r", "", &[]),
            ("GH_HOST=ghe.corp gh pr view 5 -R gh.other.com/o/r", "", &["L #5 -R gh.other.com/o/r @/w"]),
            ("GITLAB_HOST=gl.corp glab mr view 5 -R g/r", "", &["L !5 -R gl.corp/g/r @/w"]),
            ("GH_REPO=o/r env -u GH_REPO gh pr view 5", "", &["L #5 @/w"]),
            ("GH_REPO=o/r env -i gh pr view 5", "", &["L #5 @/w"]),
            ("export GH_REPO=other/repo; gh pr view 5", "", &["L #5 -R other/repo @/w"]),
            ("export GH_HOST=ghe.corp\ngh pr view 5 -R o/r", "", &["L #5 -R ghe.corp/o/r @/w"]),
            ("export GH_REPO=o/r; unset GH_REPO; gh pr view 5", "", &["L #5 @/w"]),
            ("export GH_REPO=o/r; GH_REPO=p/q; gh pr view 5", "", &["L #5 -R p/q @/w"]),
            ("GH_REPO=p/q; gh pr view 5", "", &["L #5 @/w"]),
            ("(export GH_REPO=o/r); gh pr view 5", "", &["L #5 @/w"]),
            // A repo flag that expands names no repo it knows.
            ("gh pr view 12 --repo=\"$REPO\"", "", &[]),
            ("gh pr merge 12 -R\"$REPO\"", "", &[]),
            ("gh pr merge 12 -sR\"$REPO\"", "", &[]),
            ("gh pr merge 12 -t\"$TITLE\" --squash", "", &["W #12 @/w"]),
            // `{ …; }` as one command of `&&` and `||`.
            ("cd nonexistent && { echo ok; gh pr view 12; }", "(eval):cd:1: no such file or directory: nonexistent", &[]),
            ("cd app || { echo \"cd failed\" >&2; exit 1; }\ngh pr view 12", "", &["L #12 @/w/app"]),
            ("cd nonexistent || { echo \"cd failed\" >&2; exit 1; }\ngh pr view 12", "(eval):cd:1: no such file or directory: nonexistent", &[]),
            ("cd app || { echo fail; cd fallback; }; gh pr view 12", "", &["L #12 @/w/app"]),
            ("cd \"$WT\" || { echo fail; exit 1; }\ngh pr view 12", "", &[]),
            ("cd \"$WT\" || { echo fail; exit 1; }\ngh pr view 12 -R o/r", "", &["L #12 -R o/r @/w"]),
            // `||` after a chain: reached from more than one place.
            ("git fetch && cd app && gh pr view 12 || gh pr view 13", "", &["L #12 @/w/app"]),
            ("git fetch && cd app && false || gh pr view 13", "", &[]),
            ("git fetch && cd app || gh pr view 13", "", &["L #13 @/w"]),
            // A `cd` the line doesn't spell out perhaps failed.
            ("cd \"$MAYBE_MISSING\" && cd /w/app; gh pr view 12", "", &[]),
            ("cd \"$MISSING\" && gh pr view 12 -R o/r", "cd: no such file or directory: /nope", &[]),
            ("cd app; cd \"$MISSING\"; cd -; gh pr view 12", "", &[]),
            // `set -e`: Claude Code runs the line left of an `&&` (`eval '…' && pwd -P`), where
            // zsh never ends the shell for a failure (a real turn's `set -e; false; gh pr view
            // 30` printed PR 30), bash does: what follows perhaps runs.
            ("set -e\ncd nonexistent\ngh pr view 12", "(eval):cd:1: no such file or directory: nonexistent", &["L #12 @/w"]),
            ("set -e; false; gh pr view 12", "", &["L #12 @/w"]),
            ("set -o errexit; cd nonexistent; gh pr view 4", "(eval):cd:1: no such file or directory: nonexistent", &["L #4 @/w"]),
            ("set -euo pipefail\nmake test\ngh pr view 12", "", &["L #12 @/w"]),
            ("set -e; make; cd app; gh pr view 3", "", &["L #3 @/w/app"]),
            ("set -e; false || true; gh pr view 4", "", &["L #4 @/w"]),
            ("set -e; false && true; gh pr view 4", "", &["L #4 @/w"]),
            ("set -e; if false; then cd app; fi; gh pr view 4", "", &["L #4 @/w"]),
            ("set -e; set +e; cd nonexistent; gh pr view 4", "(eval):cd:1: no such file or directory: nonexistent", &["L #4 @/w"]),
            ("set -e; (cd nonexistent; gh pr view 5); gh pr view 6", "(eval):cd:1: no such file or directory: nonexistent", &["L #5 @/w", "L #6 @/w"]),
            // Functions run when they're called, where they're called.
            ("f() { exit 1; }; f; gh pr view 3", "", &[]),
            ("f() { cd app; return 0; gh pr view 9; }; f; gh pr view 3", "", &["L #3 @/w/app"]),
            ("f() { f; }; f; gh pr view 2", "", &[]),
            ("function f { gh pr merge 8; }; gh pr view 3", "", &["L #3 @/w"]),
            // Loops, pipelines, `&`, `!`.
            ("while read d; do cd app; done; gh pr view 2", "", &[]),
            ("cd app | true; gh pr view 2", "", &["L #2 @/w"]),
            ("true | cd app; gh pr view 2", "", &[]),
            ("cd app & gh pr view 2", "", &["L #2 @/w"]),
            ("! cd app; gh pr view 2", "", &["L #2 @/w/app"]),
            // The nits: `--head=`, `-Hbranch`, `sudo -D`, a quoted `~`, `gh api`'s own flags.
            ("gh pr create --head=yhpr/x --fill", "", &["W branch yhpr/x @/w"]),
            ("gh pr create -Hyhpr/x --fill", "", &["W branch yhpr/x @/w"]),
            ("glab mr create --source-branch feat --fill", "", &["W glab branch feat @/w"]),
            ("sudo -D /w/app gh pr view 5", "", &[]),
            ("sudo --chdir=/w/app gh pr view 5", "", &[]),
            ("cd \"~\" && gh pr view 5", "", &["L #5 @/w/~"]),
            ("gh api \"repos/$OWNER/r/pulls/5/merge\" -X PUT", "", &[]),
            ("gh api repos/a/b/issues/1/comments -f body=\"repos/o/r/pulls/5/merge\"", "", &[]),
            ("gh api -X PUT repos/o/r/pulls/5/merge", "", &["W #5 -R o/r @/w"]),
            ("gh api --hostname ghe.corp -X PUT repos/o/r/pulls/5/merge", "", &["W #5 -R ghe.corp/o/r @/w"]),
            ("gh api -X GET -f q=1 repos/o/r/pulls/5", "", &[]),
            ("gh api -XPUT /repos/o/r/pulls/5/merge", "", &["W #5 -R o/r @/w"]),
            // From the third review. A flag that isn't ASCII, `-X=GET`.
            ("gh api -é repos/o/r/pulls/5/merge -X PUT", "", &["W #5 -R o/r @/w"]),
            ("gh api -— repos/o/r/pulls/5/merge", "", &[]),
            ("gh api -X=GET -f q=1 repos/o/r/pulls/5", "", &[]),
            ("gh api -X=PUT repos/o/r/pulls/5/merge", "", &["W #5 -R o/r @/w"]),
            // Help and dry runs change nothing; `{owner}/{repo}` is the folder's repo.
            ("gh pr merge --help", "", &[]),
            ("gh pr merge 12 -h", "", &[]),
            ("gh pr create --dry-run --fill", "", &[]),
            ("gh stack submit --help", "", &[]),
            ("gh api repos/o/r/pulls/5/merge -X PUT --help", "", &[]),
            ("gh pr comment 12 --body \"see --help\"", "", &["W #12 @/w"]),
            ("gh api repos/{owner}/{repo}/pulls/5/merge -X PUT", "", &["W #5 @/w"]),
            ("GH_REPO=o/r gh api repos/{owner}/{repo}/pulls/5/merge -X PUT", "", &["W #5 -R o/r @/w"]),
            ("cd \"$X\" && gh api repos/{owner}/{repo}/pulls/5/merge -X PUT", "", &[]),
            ("gh api repos/{owner}/x/pulls/5/merge -X PUT", "", &[]),
            // A `{` in `${…}` doesn't nest; comments and `$'…'` in `arr=(…)`.
            ("echo \"${a:-{}\" 'a\"}\" ; gh pr view 12 #'", "", &[]),
            ("echo \"${a:-{}\" && gh pr view 12", "", &["L #12 @/w"]),
            ("arr=(\n  # foo ) ; gh pr view 12 && (\n  a\n)", "", &[]),
            ("arr=($'foo\\' ) ; gh pr view 12 #')", "", &[]),
            ("arr=(a # b )\n c) && gh pr view 12", "", &["L #12 @/w"]),
            // `break` and `continue` end the body's pass; functions end with their subshell,
            // `unset -f`; a function called with `GH_REPO=…` gets it.
            ("for x in 1; do break; gh pr view 12; done", "", &[]),
            ("for d in nonexistent; do cd nonexistent || continue; gh pr view 12; done", "(eval):cd:1: no such file or directory: nonexistent", &[]),
            ("for x in 1; do gh pr view 12; break; done", "", &["L #12 @/w"]),
            ("while true; do cd app; break; done; gh pr view 12", "", &["L #12 @/w/app"]),
            ("while read x; do cd app; break; done; gh pr view 12", "", &[]),
            ("(f() { gh pr view 12; }); f", "", &[]),
            ("(gh() { echo hi; }); gh pr view 12", "", &["L #12 @/w"]),
            ("f() { gh pr view 12; }; unset -f f; f", "", &[]),
            ("f() { gh pr view 12; }; unfunction f; f", "", &[]),
            ("f() { gh pr view 5; }; GH_REPO=o/r f", "", &["L #5 -R o/r @/w"]),
            ("f() { gh pr view 5; }; GH_REPO=o/r f; gh pr view 6", "", &["L #5 -R o/r @/w", "L #6 @/w"]),
            ("f() { cd app; }; command f; gh pr view 7", "", &["L #7 @/w"]),
            // `cd`'s error names its folder exactly, at the end (zsh) or after `cd:` (bash).
            ("cd app && (cd app/missing); gh pr view 12", "(eval):cd:1: no such file or directory: app/missing", &["L #12 @/w/app"]),
            ("cd dir && cd missing; gh pr view 12", "(eval):cd:1: no such file or directory: missing", &["L #12 @/w/dir"]),
            ("cd app && cd missing; gh pr view 12", "bash: line 1: cd: missing: No such file or directory", &["L #12 @/w/app"]),
            ("cd app && gh pr view 3", "bash: line 1: cd: app: No such file or directory", &[]),
            // `env` without a command changes nothing; a name that expands, anything.
            ("export GH_REPO=a/b; env GH_REPO=c/d; gh pr view 5", "", &["L #5 -R a/b @/w"]),
            ("export GH_REPO=a/b; env -u \"$VAR\" gh pr view 5", "", &[]),
            ("export GH_REPO=a/b; env --unset \"$VAR\" gh pr view 5", "", &[]),
            ("export GH_REPO=a/b; env --unset=\"$VAR\" gh pr view 5", "", &[]),
            ("export \"$VAR=o/r\"; gh pr view 5", "", &[]),
            ("export GH_REPO=a/b; GH_REPO+=c; gh pr view 5", "", &[]),
            ("GH_REPO+=o/r gh pr view 5", "", &[]),
            // `arr=()`, `$((1 << 2))`, `((` that's two subshells, `[[ ( ) ]]`, a `case` after
            // `f() {` or `for x do` in `$(…)`.
            ("arr=(); gh pr view 12", "", &["L #12 @/w"]),
            ("args=() && gh pr merge 12", "", &["W #12 @/w"]),
            ("x=$((1 << 2))\ngh pr view 12", "", &["L #12 @/w"]),
            ("((cd app && gh pr view 12); gh pr view 13)", "", &["L #12 @/w/app", "L #13 @/w"]),
            ("echo $(((1 + 2) + 3)); gh pr view 12", "", &["L #12 @/w"]),
            ("(((1 + 2))) && gh pr view 12", "", &["L #12 @/w"]),
            ("if [[ (a == b) ]]; then gh pr view 12; fi", "", &["L #12 @/w"]),
            ("if [[ $x =~ (a|b) ]]; then gh pr view 12; fi", "", &["L #12 @/w"]),
            ("[[ -d app && -d web ]] && gh pr view 12", "", &["L #12 @/w"]),
            ("[[ -n \"$x\" || $y > 2 ]]; gh pr view 12", "", &["L #12 @/w"]),
            ("x=$(f() { case $1 in a) echo hi;; esac; }); gh pr view 12", "", &["L #12 @/w"]),
            ("x=$(for x do case $x in a) echo hi;; esac; done); gh pr view 12", "", &["L #12 @/w"]),
            ("x=$(function f { case $1 in a) echo hi;; esac; }); gh pr view 12", "", &["L #12 @/w"]),
            ("echo { case; gh pr view 12", "", &["L #12 @/w"]),
            // `exec` ends the shell; `;&` falls into the next item; a pipeline's last command
            // (zsh) may set variables; a flag that expands may take the PR as its value.
            ("exec gh pr view 12; gh pr view 13", "", &["L #12 @/w"]),
            ("exec 2>&1; gh pr view 13", "", &["L #13 @/w"]),
            ("case a in a) cd app ;& b) gh pr view 12 ;; esac", "", &[]),
            ("case a in a) cd app ;; b) gh pr view 12 ;; esac", "", &["L #12 @/w"]),
            ("true | export GH_REPO=o/r; gh pr view 5", "", &[]),
            ("gh pr merge --$FLAG 12", "", &[]),
            ("gh pr merge -$F 12", "", &[]),
            ("gh pr merge --squash=\"$S\" 12", "", &["W #12 @/w"]),
            // What the shell couldn't read runs nothing.
            ("gh pr view 12 'unclosed", "", &[]),
            ("gh pr view 12 $(echo", "", &[]),
            ("if true; then gh pr view 12", "", &[]),
        ];
        let mut wrong = vec![];
        for (command, result, want) in cases {
            let input = serde_json::json!({ "command": command }).to_string();
            // A panic is one more wrong case, not the end of the list.
            let got = std::panic::catch_unwind(|| test_shell("/w").named("Bash", &input, result).iter().map(show).collect::<Vec<String>>());
            match got {
                Ok(got) if got == *want => {}
                Ok(got) => wrong.push(format!("{command:?}\n    want {want:?}\n    got  {got:?}")),
                Err(_) => wrong.push(format!("{command:?}\n    want {want:?}\n    panicked")),
            }
        }
        assert!(cases.len() >= 240);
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
        // Claude Code keeps a call's folder only when it succeeded.
        assert_eq!(run("cd /w", ""), Vec::<String>::new());
        assert_eq!(run("cd app && make", "Exit code 2\nmake: *** [all] Error 1"), Vec::<String>::new());
        assert_eq!(run("gh pr view 47", ""), ["L #47 @/w"]);
        assert_eq!(run("cd app && make", "built"), Vec::<String>::new());
        assert_eq!(run("gh pr view 48", ""), ["L #48 @/w/app"]);
        // It succeeded: not on the way where the `cd` failed and `exit 1` ended it.
        assert_eq!(run("cd /w/web || exit 1", ""), Vec::<String>::new());
        assert_eq!(run("gh pr view 49", ""), ["L #49 @/w/web"]);
        assert_eq!(run("cd \"$WT\" || exit 1", ""), Vec::<String>::new());
        assert_eq!(run("gh pr view 50", ""), ["L #50 @/w"]);
        // It succeeded, so `test` did and the `cd` after it ran.
        assert_eq!(run("cd /w/app; test -d .git && cd /w/web", ""), Vec::<String>::new());
        assert_eq!(run("gh pr view 51", ""), ["L #51 @/w/web"]);
        assert_eq!(run("cd /w/app; test -d .git && cd /w/web", "Exit code 1"), Vec::<String>::new());
        assert_eq!(run("gh pr view 52", ""), ["L #52 @/w/web"]);
        // `source`, `eval` and `.` may go anywhere, named PR or not: the next call starts over.
        for jump in ["source ./jump.sh", "eval \"$JUMP\"", ". ./jump.sh", "make && . ~/.cdrc"] {
            assert_eq!(run("cd /w/app", ""), Vec::<String>::new());
            assert_eq!(run(jump, ""), Vec::<String>::new(), "{jump}");
            assert_eq!(run("gh pr view 53", ""), ["L #53 @/w"], "after {jump}");
        }
        // A line without any of them leaves the folder alone.
        assert_eq!(run("cd /w/app", ""), Vec::<String>::new());
        assert_eq!(run("ls -la ./src && cat a.txt", ""), Vec::<String>::new());
        assert_eq!(run("gh pr view 54", ""), ["L #54 @/w/app"]);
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

    /// A small random source with a fixed seed (xorshift), so a failing case comes back.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }

        fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
            items[self.below(items.len())]
        }
    }

    /// Well-formed pieces of real command lines, the tricky ones included: none names PR 4242
    /// nor moves the shell for good, and none can end it.
    const NOISE: &[&str] = &[
        "true", ":", "echo hi", "x=1", "export FOO=bar", "echo \"${MSG:-don't}\"", "echo $'it\\'s'", "echo 'it''s'", "echo \"$(echo \"a)\")\"",
        "x=`echo hi`", "arr=(\"a\\\" )\")", "diff <(true) <(true)", "make 2>&1", "make &>/dev/null", "(( i++ ))", "case $x in a) true;; (b) :;; esac",
        "{ true; }", "if false; then cd app; fi", "(cd app)", "x=$(echo ')')", "arr=(a b)", "cat <<'EOF'\ncd app; gh pr view 1\nEOF", "cat <<-E\n\tx\n\tE",
        "for i in 1 2; do echo $i; done", "echo a | cat", "false || true", "true && true", "f() { cd app; }", "echo \"a\\\nb\"", "# cd app",
        "x=$(cat <<'E'\n)\nE\n)", "set -e", "set -euo pipefail", "! false", "while false; do cd app; done", "cd /w", "pushd /w/app >/dev/null && popd >/dev/null",
    ];

    const SEPARATORS: &[&str] = &["; ", "\n", " && ", ";\n", "\n\n"];

    /// What goes after `piece`: a heredoc's last line or a comment needs the line to end there.
    fn separator(rng: &mut Rng, piece: &str) -> &'static str {
        if piece.contains("<<") || piece.contains('#') { "\n" } else { rng.pick(SEPARATORS) }
    }

    fn runs(command: &str) -> Vec<String> {
        test_shell("/w").named("Bash", &serde_json::json!({ "command": command }).to_string(), "").iter().map(show).collect()
    }

    /// (c) A plain `gh pr view 4242` after any preamble that can't fail or move the shell is
    /// always read, where it ran.
    #[test]
    fn a_plain_call_after_any_harmless_preamble_is_read() {
        let mut rng = Rng(0x5eed_1234_abcd_0001);
        for case in 0..3000 {
            let mut line = String::new();
            for _ in 0..rng.below(6) {
                let piece = rng.pick(NOISE);
                line.push_str(piece);
                line.push_str(separator(&mut rng, piece));
            }
            line.push_str("gh pr view 4242");
            assert_eq!(runs(&line), ["L #4242 @/w"], "case {case}: {line:?}");
        }
    }

    /// (b) A `gh pr view 4242` inside quotes, a heredoc's body, a comment or `echo`'s arguments,
    /// anywhere among other commands, is never read.
    #[test]
    fn a_call_that_is_only_text_is_never_read() {
        const HIDDEN: &[&str] = &[
            "echo 'gh pr view 4242'",
            "echo \"gh pr view 4242\"",
            "echo \"x; gh pr view 4242\"",
            "echo 'a && gh pr view 4242'",
            "cat <<'EOF'\ngh pr view 4242\nEOF",
            "cat <<EOF\ngh pr view 4242\nEOF",
            "cat <<-EOF\n\tgh pr view 4242\n\tEOF",
            "cat <<\"EOF\" > /tmp/x\ngh pr view 4242\nEOF",
            "gh pr comment 1 --body \"$(cat <<'EOF'\ngh pr view 4242\nEOF\n)\"",
            "# gh pr view 4242",
            "echo ok # gh pr view 4242",
            "echo gh pr view 4242",
            "printf '%s\\n' gh pr view 4242",
            "git commit -m \"fix; gh pr view 4242\"",
            "echo \"${X:-don't}\" 'a }\"; gh pr view 4242; echo \"'",
            "echo \"foo $'bar\" 'baz \"; gh pr view 4242; echo \"'",
        ];
        let mut rng = Rng(0x5eed_1234_abcd_0002);
        for case in 0..3000 {
            let mut line = String::new();
            let mut last = "";
            for _ in 0..rng.below(4) {
                let piece = rng.pick(NOISE);
                line.push_str(piece);
                line.push_str(separator(&mut rng, piece));
            }
            let mut pieces = vec![rng.pick(HIDDEN)];
            for _ in 0..rng.below(3) {
                pieces.push(rng.pick(NOISE));
            }
            for piece in pieces {
                if !last.is_empty() {
                    line.push_str(separator(&mut rng, last));
                }
                line.push_str(piece);
                last = piece;
            }
            assert!(!runs(&line).iter().any(|n| n.contains("4242")), "case {case}: {line:?}");
        }
    }

    /// (a) Random and deeply nested lines: never a panic, never a stack overflow (on a small
    /// stack), and time that grows with the line, not faster.
    #[test]
    fn any_line_is_read_quickly_and_safely() {
        const ATOMS: &[&str] = &[
            "$(", "${", "<(", ")", "}", "(", "{", "'", "\"", "`", "\\", "\n", "\r\n", ";", ";;", "&", "&&", "|", "||", "<<", "<<-", "<<<", ">", "2>&1", "#", "~",
            "*", " ", "gh", "pr", "view", "12", "cd", "app", "EOF", "case", "in", "esac", "if", "then", "fi", "do", "done", "for", "while", "$'", "=", "-R",
            "set", "-e", "exit", "f()", "function", "export", "GH_REPO=o/r", "!", "time", "env", "-u", "sudo", "-D",
        ];
        let small_stack = std::thread::Builder::new().stack_size(256 * 1024);
        let handle = small_stack
            .spawn(|| {
                let mut rng = Rng(0x5eed_1234_abcd_0003);
                for _ in 0..4000 {
                    let line: String = (0..rng.below(80)).map(|_| rng.pick(ATOMS)).collect();
                    let _ = crate::command_line::tokens(&line);
                    let _ = runs(&line);
                }
                for unit in ["$(", "${", "<(", "\"$(", "$(\"", "(", "{ ", "if true; then ", "arr=(", "`", "f() { "] {
                    let line = format!("{} gh pr view 12", unit.repeat(20_000));
                    let _ = runs(&line);
                }
            })
            .unwrap();
        assert!(handle.join().is_ok(), "a line overflowed the stack or panicked");
        // Linear: 8× the line takes well under 64× (quadratic) the time.
        let time = |n: usize| {
            let line = format!("{}\n", "x=$(echo \"${A:-'b'}\" `c`) && cd app || { gh pr view 1; }; ".repeat(n));
            let start = std::time::Instant::now();
            let _ = runs(&line);
            start.elapsed().as_secs_f64()
        };
        let (small, big) = (time(500), time(4000));
        assert!(big < small * 30.0 + 0.05, "{small} s for 500, {big} s for 4000");
    }

    /// Functions that call themselves or each other many times over, and a `case` of thousands
    /// of items: bounded work, never exponential, never quadratic.
    #[test]
    fn calls_and_wide_cases_are_read_quickly() {
        let timed = |line: &str| {
            let start = std::time::Instant::now();
            let got = runs(line);
            (got, start.elapsed().as_secs_f64())
        };
        // `f() { f; f; …; }`, 2 to 30 wide: 30^8 calls if every one were followed.
        for k in 2..=30 {
            let line = format!("f() {{ {} }}; f; gh pr view 1", "f; ".repeat(k));
            let (_, took) = timed(&line);
            assert!(took < 0.25, "{k} wide: {took} s");
        }
        // A chain of 6 functions, each calling the next 10 times (a million calls), the last
        // naming a PR: named once the first call gets there.
        let mut line = String::new();
        for level in 0..6 {
            let body = if level == 5 { "gh pr view 1;".to_string() } else { format!("f{};", level + 1).repeat(10) };
            line.push_str(&format!("f{level}() {{ {body} }}\n"));
        }
        line.push_str("f0; gh pr view 2");
        let (got, took) = timed(&line);
        assert!(took < 0.25, "chain: {took} s");
        assert!(got.contains(&"L #1 @/w".to_string()), "{got:?}");
        // Random mixes of definitions and calls, fixed seed.
        let mut rng = Rng(0x5eed_1234_abcd_0004);
        for case in 0..300 {
            let names = ["a", "b", "c", "d"];
            let mut line = String::new();
            for n in names {
                let calls: String = (0..rng.below(12)).map(|_| format!("{}; ", rng.pick(&names))).collect();
                line.push_str(&format!("{n}() {{ {calls}cd app; }}; "));
            }
            for _ in 0..rng.below(8) {
                line.push_str(&format!("{}; ", rng.pick(&names)));
            }
            line.push_str("gh pr view 3");
            let (_, took) = timed(&line);
            assert!(took < 0.25, "case {case}: {took} s: {line}");
        }
        // A `case` of 500 and 4,000 items, each setting `GH_REPO` its own way.
        let wide = |n: usize| {
            let items: String = (0..n).map(|i| format!("a{i}) export GH_REPO=o/r{i};; ")).collect();
            timed(&format!("case $x in {items}esac; gh pr view 1")).1
        };
        let (small, big) = (wide(500), wide(4000));
        assert!(big < small * 20.0 + 0.01, "{small} s for 500 items, {big} s for 4000");
    }

    /// A bare number is the repo gh takes it for: upstream in a fork's clone, what `gh repo
    /// set-default` picked (`base`, or a repo on that remote's host), never a GitLab remote;
    /// a GitLab-only folder its origin.
    #[test]
    fn a_bare_number_is_in_the_repo_gh_picks() {
        let dir = std::env::temp_dir().join(format!("yh-gh-repo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let repo = |name: &str, remotes: &[(&str, &str)], config: &[(&str, &str)]| {
            let at = dir.join(name);
            std::fs::create_dir_all(&at).unwrap();
            let git = |args: &[&str]| assert!(Command::new("git").args(args).current_dir(&at).output().unwrap().status.success(), "{args:?}");
            git(&["init", "-q"]);
            for (n, url) in remotes {
                git(&["remote", "add", n, url]);
            }
            for (k, v) in config {
                git(&["config", k, v]);
            }
            at
        };
        let got = |at: &Path| gh_repo(at).map(|(h, p, gl)| format!("{h}/{p}{}", if gl { " (gitlab)" } else { "" }));
        let fork = repo("fork", &[("origin", "https://github.com/me/proj.git"), ("upstream", "git@github.com:acme/proj.git")], &[]);
        assert_eq!(got(&fork).as_deref(), Some("github.com/acme/proj"), "a fork's clone: upstream, as gh");
        assert_eq!(origin(&fork).map(|o| o.1).as_deref(), Some("me/proj"), "origin stays the origin");
        let chosen = repo("chosen", &[("origin", "https://github.com/me/proj.git"), ("upstream", "https://github.com/acme/proj.git")], &[("remote.origin.gh-resolved", "base")]);
        assert_eq!(got(&chosen).as_deref(), Some("github.com/me/proj"), "gh repo set-default picked origin");
        let named = repo("named", &[("origin", "git@ghe.corp:me/proj.git")], &[("remote.origin.gh-resolved", "corp/proj")]);
        assert_eq!(got(&named).as_deref(), Some("ghe.corp/corp/proj"), "set-default to a repo: on its remote's host");
        let github = repo("github", &[("origin", "https://github.com/me/proj.git"), ("github", "https://github.com/acme/proj.git")], &[]);
        assert_eq!(got(&github).as_deref(), Some("github.com/acme/proj"));
        let mixed = repo("mixed", &[("upstream", "https://gitlab.com/g/proj.git"), ("origin", "https://github.com/me/proj.git")], &[]);
        assert_eq!(got(&mixed).as_deref(), Some("github.com/me/proj"), "a GitLab remote isn't gh's");
        let gitlab = repo("gitlab", &[("origin", "https://gitlab.com/g/proj.git")], &[]);
        assert_eq!(got(&gitlab).as_deref(), Some("gitlab.com/g/proj (gitlab)"), "GitLab only: its origin");
        let other = repo("other", &[("mine", "https://github.com/me/other.git")], &[]);
        assert_eq!(got(&other).as_deref(), Some("github.com/me/other"), "one remote of another name");
        assert_eq!(got(&repo("none", &[], &[])), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

