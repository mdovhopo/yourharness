//! GitHub through `gh`: every repo's open PRs in one GraphQL query per batch of 20 repos
//! (`GitHubClient::fetch`), specific PRs by link in any state (`fetch_links`), and GitHub's
//! own stacks (`LocalStack`, what `gh stack` keeps in a repo; `GitHubStacks`, its commands).
//! Uses whatever account `gh` is signed in with; never its credentials. All of it blocks.

use crate::forge::{Link, PullRequest, StackPlace};
use crate::git::{Cli, CommandOutput, Forge, GitRemote};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Everything one forge reported in a refresh.
#[derive(Clone, Debug, PartialEq)]
pub struct ForgeSnapshot {
    pub forge: Forge,
    /// The signed-in user, per host.
    pub accounts: BTreeMap<String, String>,
    pub pull_requests: Vec<PullRequest>,
    /// Repos the forge couldn't resolve (no access, renamed, deleted).
    pub unreachable: HashSet<GitRemote>,
    /// Set when a whole request failed: CLI missing, signed out, offline.
    pub error: Option<String>,
    /// Repos with more open PRs than the first page held, and where the next page starts.
    pub more: Vec<(GitRemote, String)>,
    /// Repos whose open PRs didn't all come (their batch, or a later page, failed): keep what
    /// was known past what came.
    pub partial: HashSet<GitRemote>,
}

impl ForgeSnapshot {
    pub fn new(forge: Forge) -> ForgeSnapshot {
        ForgeSnapshot { forge, accounts: BTreeMap::new(), pull_requests: vec![], unreachable: HashSet::new(), error: None, more: vec![], partial: HashSet::new() }
    }
}

/// One batch's answer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Page {
    pub login: Option<String>,
    pub pull_requests: Vec<PullRequest>,
    pub unreachable: HashSet<GitRemote>,
    /// Repos with more open PRs than this page held: where their next page starts.
    pub more: Vec<(GitRemote, String)>,
    /// Repos whose PRs didn't come for something other than there being no such repo (the
    /// rate limit, an error GitHub had), and why: what was known of them stands.
    pub failed: Vec<(GitRemote, String)>,
}

pub const BATCH_SIZE: usize = 20;
const PULLS_PER_REPO: usize = 20;
/// A repo's open PRs past the first page come 100 a page (GraphQL's most), up to this many in
/// all: a thread's branch PR, its place in a stack and whether a worktree still has an open PR
/// mustn't depend on being among the 20 updated last.
const MOST_PULLS_PER_REPO: usize = 1000;
/// PRs looked up by link per GraphQL query.
const LINKS_PER_QUERY: usize = 40;
/// Batches in flight at once.
const CONCURRENCY: usize = 3;

#[derive(Clone, Debug)]
pub struct GitHubClient {
    pub cli: Cli,
}

impl GitHubClient {
    /// `gh` in the login shell's environment, as 0.9's lookups ran it: its token and config
    /// folder (`GH_TOKEN`, `GH_CONFIG_DIR`) and proxies, not only its PATH; never its
    /// `GH_HOST` or `GH_REPO` (`Cli::for_forge`): every query names its host.
    pub fn new(path_env: Option<&str>) -> GitHubClient {
        GitHubClient { cli: Cli::new("gh", path_env).for_forge() }
    }

    /// Open PRs of every repo, a GraphQL query per 20 repos of a host, 3 at a time. Up to 30 s
    /// per query (a second or two usually). A repo with more comes a page of 100 at a time, up
    /// to `MOST_PULLS_PER_REPO` in all; one whose next page failed is `partial` (its PRs past
    /// what came are kept as they were), with the error said.
    pub fn fetch(&self, remotes: &[GitRemote]) -> ForgeSnapshot {
        let snapshot = fetch_batches(Forge::GitHub, remotes, &self.cli, query, parse_output);
        self.more_pages(snapshot, |remote, first, cursor| {
            let batch = [remote.clone()];
            later_page(&self.cli.run(&page_args(&batch, first, cursor), None, Duration::from_secs(30), &[]), &batch)
        })
    }

    /// `fetch`'s pages after the first, each `page(remote, how many, after)`. A page that
    /// brings nothing new ends its repo's paging, so a cursor that never moves can't spin; it,
    /// and a repo still paging when the rounds run out, are partial: what was known past what
    /// came stays.
    fn more_pages(&self, mut snapshot: ForgeSnapshot, page: impl Fn(&GitRemote, usize, &str) -> Result<Page, String> + Sync) -> ForgeSnapshot {
        let mut seen: HashSet<String> = snapshot.pull_requests.iter().map(PullRequest::id).collect();
        let mut more = std::mem::take(&mut snapshot.more);
        // However pages come, never more rounds than a repo's most PRs take, and one more.
        let mut rounds = 0;
        while !more.is_empty() && rounds <= MOST_PULLS_PER_REPO / 100 {
            rounds += 1;
            let count = |r: &GitRemote| snapshot.pull_requests.iter().filter(|p| p.is_in(r)).count();
            let asks: Vec<(GitRemote, String, usize)> =
                more.drain(..).map(|(r, c)| (r.clone(), c, MOST_PULLS_PER_REPO.saturating_sub(count(&r)).min(100))).filter(|(_, _, n)| *n > 0).collect();
            let results = crate::workspace::par_map(&asks, CONCURRENCY, |(remote, cursor, first)| (remote.clone(), page(remote, *first, cursor)));
            for (remote, result) in results {
                match result {
                    Ok(p) => {
                        // A PR updated between two pages comes on both: once.
                        let before = snapshot.pull_requests.len();
                        snapshot.pull_requests.extend(p.pull_requests.into_iter().filter(|p| seen.insert(p.id())));
                        if snapshot.pull_requests.len() > before {
                            more.extend(p.more);
                        } else if !p.more.is_empty() {
                            snapshot.partial.insert(remote);
                        }
                    }
                    Err(why) => {
                        snapshot.error.get_or_insert(why);
                        snapshot.partial.insert(remote);
                    }
                }
            }
        }
        snapshot.partial.extend(more.into_iter().map(|(r, _)| r));
        snapshot
    }

    /// PRs by link (GitHub's only), whatever their state, `LINKS_PER_QUERY` to a GraphQL
    /// query, a few queries at once: one answer per link, in their order. A query that fails
    /// as a whole (offline, signed out, the rate limit) makes its links `Failed`, not
    /// `Missing`: what was known of them still stands.
    pub fn look_up(&self, links: &[Link]) -> Vec<Looked> {
        let mut batches: Vec<Vec<usize>> = vec![];
        let mut by_host: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (i, l) in links.iter().enumerate() {
            by_host.entry(l.host.as_str()).or_default().push(i);
        }
        for (_, ids) in by_host {
            batches.extend(ids.chunks(LINKS_PER_QUERY).map(<[usize]>::to_vec));
        }
        let answers = crate::workspace::par_map(&batches, CONCURRENCY, |ids| {
            let group: Vec<Link> = ids.iter().map(|i| links[*i].clone()).collect();
            let out = self.graphql(&query_links(&group), &group[0].host, 30);
            (ids.clone(), read_links(&out, &group))
        });
        let mut found: Vec<Option<Looked>> = vec![None; links.len()];
        for (ids, looked) in answers {
            for (i, l) in ids.into_iter().zip(looked) {
                found[i] = Some(l);
            }
        }
        found.into_iter().map(|l| l.unwrap_or_else(|| Looked::Failed("not looked up".into()))).collect()
    }

    /// Every PR of the GitHub stacks these PRs are in (one link per stack), merged layers
    /// too, each with its place: one answer per link, in their order, so a query that failed
    /// costs only its own stacks. Ten stacks to a query, a host's at a time.
    pub fn stack_members(&self, members: &[Link]) -> Vec<Result<Vec<PullRequest>, String>> {
        let mut answers: Vec<Option<Result<Vec<PullRequest>, String>>> = vec![None; members.len()];
        let mut by_host: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (i, l) in members.iter().enumerate() {
            by_host.entry(l.host.as_str()).or_default().push(i);
        }
        for (host, ids) in by_host {
            for chunk in ids.chunks(10) {
                let group: Vec<Link> = chunk.iter().map(|i| members[*i].clone()).collect();
                let out = self.graphql(&query_stacks(&group), host, 30);
                for (i, answer) in chunk.iter().zip(read_stacks(&out, &group)) {
                    answers[*i] = Some(answer);
                }
            }
        }
        answers.into_iter().map(|a| a.unwrap_or_else(|| Err("not looked up".into()))).collect()
    }

    fn graphql(&self, query: &str, host: &str, seconds: u64) -> CommandOutput {
        self.cli.run(&graphql_args(query, host), None, Duration::from_secs(seconds), &[])
    }

    /// Specific PRs a thread links to, whatever their state: one query per host, up to 20 s.
    /// `YH_MOCK_PULLS` answers from its file instead.
    pub fn fetch_links(&self, links: &[Link]) -> Vec<PullRequest> {
        if let Some(mock) = crate::forge::mock_pulls() {
            let all = mock.unwrap_or_default();
            return links.iter().filter_map(|l| all.iter().find(|p| l.matches(p)).cloned()).collect();
        }
        let mut groups: BTreeMap<String, Vec<Link>> = BTreeMap::new();
        for link in links.iter().filter(|l| !l.gitlab) {
            groups.entry(link.host.clone()).or_default().push(link.clone());
        }
        let mut found = vec![];
        for (host, group) in groups {
            let out = self.cli.run(&graphql_args(&query_links(&group), &host), None, Duration::from_secs(20), &[]);
            // One PR or repo that doesn't resolve makes `gh` exit non-zero, but it still
            // prints the rest: read them.
            found.extend(parse_links(&out.stdout, &group));
        }
        found
    }
}

/// `gh api graphql` (`glab api graphql`) with `query`, on `host`, named even when it's the
/// default: a `GH_HOST` (`GITLAB_HOST`) in the environment would send it elsewhere.
pub(crate) fn graphql_args(query: &str, host: &str) -> Vec<String> {
    vec!["api".into(), "graphql".into(), "-f".into(), format!("query={query}"), "--hostname".into(), host.into()]
}

/// The arguments for a repo's page of `first` open PRs after `cursor`.
fn page_args(batch: &[GitRemote], first: usize, cursor: &str) -> Vec<String> {
    graphql_args(&query_page(batch, first, Some(cursor)), batch.first().map_or("github.com", |r| r.host.as_str()))
}

/// A PR's place in a GitHub stack. Only github.com has it: an Enterprise server without the
/// fields would fail the whole query.
fn stack_fields(host: Option<&str>) -> &'static str {
    if host == Some("github.com") { "\n      stack { number size } stackEntry { position }" } else { "" }
}

/// The open PRs of a batch of repos (all on one host), `r0`, `r1`… in order.
pub fn query(batch: &[GitRemote]) -> String {
    query_page(batch, PULLS_PER_REPO, None)
}

/// `query`, `first` PRs per repo, after `after` (a page's end cursor).
fn query_page(batch: &[GitRemote], first: usize, after: Option<&str>) -> String {
    let stack = stack_fields(batch.first().map(|r| r.host.as_str()));
    let after = after.map(|a| format!(", after: {}", quoted(a))).unwrap_or_default();
    let repos: Vec<String> = batch
        .iter()
        .enumerate()
        .map(|(i, r)| {
            format!(
                "r{i}: repository(owner: {}, name: {}) {{
  pullRequests(states: OPEN, first: {first}{after}, orderBy: {{field: UPDATED_AT, direction: DESC}}) {{
    pageInfo {{ hasNextPage endCursor }}
    nodes {{
      number title url isDraft headRefName baseRefName updatedAt reviewDecision mergeStateStatus{stack}
      author {{ login }}
      reviewRequests(first: 20) {{ nodes {{ requestedReviewer {{ ... on User {{ login }} }} }} }}
      commits(last: 1) {{ nodes {{ commit {{ statusCheckRollup {{ state }} }} }} }}
    }}
  }}
}}",
                quoted(r.owner()),
                quoted(r.name())
            )
        })
        .collect();
    format!("query {{\n  viewer {{ login }}\n{}\n}}", repos.join("\n"))
}

/// `gh api graphql`'s answer for `query(batch)`; None when it isn't one (an error message).
/// A repo GitHub says it has no such of is unreachable; one that didn't come for something else
/// (its alias or its `pullRequests` null with an error: the rate limit, GitHub's own) failed.
pub fn parse(json: &str, batch: &[GitRemote]) -> Option<Page> {
    parse_output(&CommandOutput { stdout: json.to_string(), ..Default::default() }, batch)
}

/// `parse` of what `gh` printed, its stderr and exit code there to say why when GitHub's error
/// has no words of its own.
pub fn parse_output(out: &CommandOutput, batch: &[GitRemote]) -> Option<Page> {
    let v: Value = serde_json::from_str(&out.stdout).ok()?;
    let data = v.get("data")?.as_object()?;
    let mut page = Page { login: data.get("viewer").and_then(|u| u["login"].as_str()).map(str::to_string), ..Default::default() };
    for (i, remote) in batch.iter().enumerate() {
        let alias = format!("r{i}");
        let Some(repo) = data.get(&alias).filter(|r| r["pullRequests"].is_object()) else {
            match alias_failure(&v, out, &alias) {
                Some(Err(why)) => page.failed.push((remote.clone(), why)),
                _ => {
                    page.unreachable.insert(remote.clone());
                }
            }
            continue;
        };
        // `nodes` null with an error of its own: the PRs didn't come, which isn't none open.
        if !repo["pullRequests"]["nodes"].is_array() {
            if let Some(Err(why)) = alias_failure(&v, out, &alias) {
                page.failed.push((remote.clone(), why));
                continue;
            }
        }
        let nodes = repo["pullRequests"]["nodes"].as_array().cloned().unwrap_or_default();
        let info = &repo["pullRequests"]["pageInfo"];
        if let (Some(true), Some(cursor)) = (info["hasNextPage"].as_bool(), info["endCursor"].as_str()) {
            page.more.push((remote.clone(), cursor.to_string()));
        }
        page.pull_requests.extend(nodes.iter().filter_map(|n| pull_request(n, remote, page.login.as_deref())));
    }
    Some(page)
}

/// A page after the first, for one repo (`r0`): the page, or why it didn't come. The repo's
/// alias null (the rate limit, an error GitHub had) is a failure, not an empty page: the PRs
/// past the first page mustn't vanish without a word.
fn later_page(out: &CommandOutput, batch: &[GitRemote]) -> Result<Page, String> {
    let v: Value = serde_json::from_str(&out.stdout).unwrap_or_default();
    match parse_output(out, batch) {
        Some(page) if page.unreachable.is_empty() && page.failed.is_empty() => Ok(page),
        _ => Err(match alias_failure(&v, out, "r0") {
            Some(Ok(why) | Err(why)) => why,
            None => graphql_failure(&v, out),
        }),
    }
}

/// One PR node of either query.
pub fn pull_request(node: &Value, remote: &GitRemote, login: Option<&str>) -> Option<PullRequest> {
    let number = node["number"].as_u64()?;
    let url = node["url"].as_str()?;
    let (head, base) = (node["headRefName"].as_str()?, node["baseRefName"].as_str()?);
    let author = node["author"]["login"].as_str().map(str::to_string);
    let reviewers: Vec<&str> =
        node["reviewRequests"]["nodes"].as_array().map(|a| a.iter().filter_map(|n| n["requestedReviewer"]["login"].as_str()).collect()).unwrap_or_default();
    let rollup = node["commits"]["nodes"].get(0).map(|n| &n["commit"]["statusCheckRollup"]["state"]).and_then(Value::as_str);
    let mut pull = PullRequest::new(Link::to(remote, number, Some(url)), head, base);
    pull.title = node["title"].as_str().unwrap_or("").to_string();
    pull.is_mine = login.is_some() && author.as_deref() == login;
    pull.author = author;
    pull.draft = node["isDraft"].as_bool().unwrap_or(false);
    pull.updated_at = node["updatedAt"].as_str().map(str::to_string);
    pull.review = review(node["reviewDecision"].as_str()).into();
    pull.checks = checks(rollup).into();
    pull.review_requested_from_me = login.is_some_and(|l| reviewers.contains(&l));
    pull.merge_status = node["mergeStateStatus"].as_str().map(str::to_string);
    if let (Some(n), Some(position)) = (node["stack"]["number"].as_u64(), node["stackEntry"]["position"].as_u64()) {
        pull.stack = Some(StackPlace { number: n, size: node["stack"]["size"].as_u64().unwrap_or(position), position });
    }
    Some(pull)
}

/// What's asked of a PR looked up by link: all `detail_pull` reads.
fn detail_fields(stack: &str) -> String {
    format!(
        "number title url isDraft headRefName baseRefName updatedAt reviewDecision state
    mergedAt mergeStateStatus isInMergeQueue autoMergeRequest {{ enabledAt }}{stack}
    author {{ login }}
    commits(last: 1) {{ nodes {{ commit {{ statusCheckRollup {{ state }} }} }} }}"
    )
}

/// Specific PRs (all on one host), `p0`, `p1`… in order, whatever their state.
pub fn query_links(links: &[Link]) -> String {
    let fields = detail_fields(stack_fields(links.first().map(|l| l.host.as_str())));
    let parts: Vec<String> = links
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let remote = l.remote();
            format!("p{i}: repository(owner: {}, name: {}) {{\n  pullRequest(number: {}) {{\n    {fields}\n  }}\n}}", quoted(remote.owner()), quoted(remote.name()), l.number)
        })
        .collect();
    format!("query {{\n  viewer {{ login }}\n{}\n}}", parts.join("\n"))
}

/// The stacks of these PRs (github.com's), `s0`, `s1`…: every entry, with its PR's details.
pub fn query_stacks(members: &[Link]) -> String {
    let fields = detail_fields(stack_fields(Some("github.com")));
    let parts: Vec<String> = members
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let remote = l.remote();
            format!(
                "s{i}: repository(owner: {}, name: {}) {{\n  pullRequest(number: {}) {{\n    stack {{ entries(first: 100) {{ nodes {{ pullRequest {{\n    {fields}\n    }} }} }} }}\n  }}\n}}",
                quoted(remote.owner()),
                quoted(remote.name()),
                l.number
            )
        })
        .collect();
    format!("query {{\n  viewer {{ login }}\n{}\n}}", parts.join("\n"))
}

/// What looking up a PR came to.
#[derive(Clone, Debug, PartialEq)]
pub enum Looked {
    Found(PullRequest),
    /// GitHub says there's no such PR or repo (or no access).
    Missing(String),
    /// The question didn't get through (offline, signed out, the rate limit): try again later.
    Failed(String),
}

/// `gh api graphql`'s answer for `query_links(links)`, one per link. Only GitHub saying there's
/// no such PR (`NOT_FOUND`) makes one `Missing`; any other error (the rate limit, a timeout,
/// SAML SSO's `FORBIDDEN`, one about the whole query) leaves it `Failed`: what was known of
/// it stands.
pub fn read_links(out: &CommandOutput, links: &[Link]) -> Vec<Looked> {
    let v: Value = serde_json::from_str(&out.stdout).unwrap_or_default();
    let Some(data) = v.get("data").and_then(Value::as_object) else {
        let why = graphql_failure(&v, out);
        return links.iter().map(|_| Looked::Failed(why.clone())).collect();
    };
    let login = data.get("viewer").and_then(|u| u["login"].as_str());
    links
        .iter()
        .enumerate()
        .map(|(i, link)| {
            let alias = format!("p{i}");
            let node = data.get(&alias).map(|r| &r["pullRequest"]).filter(|n| n.is_object());
            match node.and_then(|n| detail_pull(n, &link.remote(), login)) {
                Some(p) => Looked::Found(p),
                None => match alias_failure(&v, out, &alias) {
                    Some(Err(why)) => Looked::Failed(why),
                    Some(Ok(missing)) => Looked::Missing(missing),
                    None => Looked::Missing("GitHub has no such pull request.".into()),
                },
            }
        })
        .collect()
}

/// Why `alias` of a query has no answer: `Ok` GitHub's words when it says there's no such
/// thing, `Err` when something else stood in the way (an error of its own, or one of the
/// whole query's); None when nothing was said.
fn alias_failure(v: &Value, out: &CommandOutput, alias: &str) -> Option<Result<String, String>> {
    let errors = v["errors"].as_array().cloned().unwrap_or_default();
    let own: Vec<&Value> = errors.iter().filter(|e| e["path"].get(0).and_then(Value::as_str) == Some(alias)).collect();
    if let Some(other) = own.iter().find(|e| e["type"].as_str() != Some("NOT_FOUND")) {
        return Some(Err(error_words(other, out)));
    }
    // Errors about no alias in particular: the query as a whole.
    let aliased = |e: &Value| e["path"].get(0).and_then(Value::as_str).is_some_and(|p| p.len() > 1 && p.as_bytes()[1..].iter().all(u8::is_ascii_digit));
    if errors.iter().any(|e| !aliased(e)) {
        return Some(Err(graphql_failure(v, out)));
    }
    own.first().map(|e| Ok(e["message"].as_str().unwrap_or("GitHub has no such pull request.").to_string()))
}

/// One GraphQL error in words.
fn error_words(e: &Value, out: &CommandOutput) -> String {
    let message = e["message"].as_str().unwrap_or("");
    if e["type"].as_str() == Some("RATE_LIMITED") || is_rate_limit(message) || is_rate_limit(&out.stderr) {
        return RATE_LIMITED.into();
    }
    if message.is_empty() { describe_failure(out, "gh", "GitHub") } else { message.to_string() }
}

const RATE_LIMITED: &str = "GitHub's rate limit: trying again later.";

fn is_rate_limit(text: &str) -> bool {
    text.to_lowercase().contains("rate limit")
}

/// `gh api graphql`'s answer for `query_stacks(members)`: each stack's PRs, or why not. A stack
/// GitHub couldn't give (an error, its alias null) is an error, not an empty stack: its layers
/// mustn't vanish from the card.
pub fn read_stacks(out: &CommandOutput, members: &[Link]) -> Vec<Result<Vec<PullRequest>, String>> {
    let v: Value = serde_json::from_str(&out.stdout).unwrap_or_default();
    let Some(data) = v.get("data").and_then(Value::as_object) else {
        let why = graphql_failure(&v, out);
        return members.iter().map(|_| Err(why.clone())).collect();
    };
    let login = data.get("viewer").and_then(|u| u["login"].as_str());
    members
        .iter()
        .enumerate()
        .map(|(i, link)| {
            let alias = format!("s{i}");
            match data.get(&alias).and_then(|r| r["pullRequest"]["stack"]["entries"]["nodes"].as_array()) {
                Some(entries) => Ok(entries.iter().filter_map(|e| detail_pull(&e["pullRequest"], &link.remote(), login)).collect()),
                None => match alias_failure(&v, out, &alias) {
                    Some(Err(why)) => Err(why),
                    // Gone, or no longer in a stack: nothing more to show.
                    _ => Ok(vec![]),
                },
            }
        })
        .collect()
}

/// Why a GraphQL query failed as a whole, in words: the rate limit when any error or `gh`'s
/// own message says so, else the query's own error before one of an alias's.
fn graphql_failure(v: &Value, out: &CommandOutput) -> String {
    let errors = v["errors"].as_array().cloned().unwrap_or_default();
    if errors.iter().any(|e| e["type"].as_str() == Some("RATE_LIMITED") || is_rate_limit(e["message"].as_str().unwrap_or(""))) || is_rate_limit(&out.stderr) {
        return RATE_LIMITED.into();
    }
    let first = errors.iter().find(|e| e["path"].is_null()).or_else(|| errors.first());
    match first.and_then(|e| e["message"].as_str()) {
        Some(m) if !m.is_empty() => m.to_string(),
        _ => describe_failure(out, "gh", "GitHub"),
    }
}

pub fn parse_links(json: &str, links: &[Link]) -> Vec<PullRequest> {
    let Ok(v) = serde_json::from_str::<Value>(json) else { return vec![] };
    let Some(data) = v.get("data").and_then(Value::as_object) else { return vec![] };
    let login = data.get("viewer").and_then(|u| u["login"].as_str());
    links.iter().enumerate().filter_map(|(i, link)| detail_pull(data.get(&format!("p{i}")).map(|r| &r["pullRequest"])?, &link.remote(), login)).collect()
}

/// A PR node of `detail_fields`, in any state.
fn detail_pull(node: &Value, remote: &GitRemote, login: Option<&str>) -> Option<PullRequest> {
    if !node.is_object() {
        return None;
    }
    let mut pull = pull_request(node, remote, login)?;
    pull.state = node["state"].as_str().unwrap_or("OPEN").to_lowercase();
    if !["open", "merged", "closed"].contains(&pull.state.as_str()) {
        pull.state = "open".into();
    }
    pull.auto_merge = node["autoMergeRequest"].is_object();
    pull.in_merge_queue = node["isInMergeQueue"].as_bool().unwrap_or(false);
    pull.merged_at = node["mergedAt"].as_str().map(str::to_string);
    Some(pull)
}

pub fn review(decision: Option<&str>) -> &'static str {
    match decision {
        Some("APPROVED") => "approved",
        Some("CHANGES_REQUESTED") => "changesRequested",
        Some("REVIEW_REQUIRED") => "required",
        _ => "",
    }
}

pub fn checks(state: Option<&str>) -> &'static str {
    match state {
        Some("SUCCESS") => "passing",
        Some("FAILURE" | "ERROR") => "failing",
        Some("PENDING" | "EXPECTED") => "pending",
        _ => "",
    }
}

/// What a failed forge CLI call means, in words.
pub fn describe_failure(out: &CommandOutput, tool: &str, service: &str) -> String {
    if out.timed_out {
        return format!("{service} didn't respond in time.");
    }
    let message = out.stderr.trim();
    if message.contains("auth login") || message.contains("not logged") {
        return format!("{tool} isn't signed in. Run `{tool} auth login`.");
    }
    if out.launch_failed {
        return format!("{tool} couldn't be started.");
    }
    message.lines().next().map(str::to_string).unwrap_or_else(|| format!("{tool} exited with code {}.", out.status.unwrap_or(-1)))
}

/// What the forges said, as one: a forge that failed outright keeps `previous`'s PRs, and a
/// repo whose batch or later pages failed keeps those of them past what came.
pub fn merge_snapshots(snapshots: &[ForgeSnapshot], previous: &[PullRequest]) -> crate::workspace::PullsSnapshot {
    let mut out = crate::workspace::PullsSnapshot::default();
    for s in snapshots {
        if let Some(e) = &s.error {
            out.errors.insert(s.forge, e.clone());
        }
        if let Some(a) = s.accounts.values().next() {
            out.accounts.insert(s.forge, a.clone());
        }
        out.pull_requests.extend(s.pull_requests.iter().cloned());
        out.unreachable.extend(s.unreachable.iter().cloned());
    }
    // A forge that failed with nothing to show and no repo to blame keeps all it had.
    let failed: HashSet<Forge> = out.errors.keys().copied().filter(|f| !snapshots.iter().any(|s| s.forge == *f && (!s.pull_requests.is_empty() || !s.partial.is_empty()))).collect();
    out.pull_requests.extend(previous.iter().filter(|p| failed.contains(&if p.link.gitlab { Forge::GitLab } else { Forge::GitHub })).cloned());
    // A repo whose later pages failed: the PRs past what came, as they were.
    let partial: HashSet<&GitRemote> = snapshots.iter().filter(|s| !failed.contains(&s.forge)).flat_map(|s| s.partial.iter()).collect();
    if !partial.is_empty() {
        let have: HashSet<String> = out.pull_requests.iter().map(PullRequest::id).collect();
        out.pull_requests.extend(previous.iter().filter(|p| !have.contains(&p.id()) && partial.iter().any(|r| p.is_in(r))).cloned());
    }
    out.pull_requests.sort_by(|a, b| b.updated_seconds().total_cmp(&a.updated_seconds()));
    out
}

/// A GraphQL string literal.
pub fn quoted(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\r', "\\r").replace('\t', "\\t"))
}

/// Each repo once, whatever case its URL spells it in (`Acme/api` and `acme/api` are one repo
/// on GitHub and GitLab both), in order.
fn unique_remotes(remotes: &[GitRemote]) -> Vec<GitRemote> {
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut unique: Vec<GitRemote> = remotes.iter().filter(|r| seen.insert((r.host.to_lowercase(), r.path.to_lowercase()))).cloned().collect();
    unique.sort_by(|a, b| (&a.host, a.path.to_lowercase()).cmp(&(&b.host, b.path.to_lowercase())));
    unique
}

/// Runs the batched queries through a forge CLI, a few at a time, and merges the pages.
pub(crate) fn fetch_batches(
    forge: Forge,
    remotes: &[GitRemote],
    cli: &Cli,
    query: fn(&[GitRemote]) -> String,
    parse: fn(&CommandOutput, &[GitRemote]) -> Option<Page>,
) -> ForgeSnapshot {
    let unique = unique_remotes(remotes);
    let mut batches: Vec<(String, Vec<GitRemote>)> = vec![];
    for remote in unique {
        match batches.last_mut() {
            Some((host, list)) if *host == remote.host && list.len() < BATCH_SIZE => list.push(remote),
            _ => batches.push((remote.host.clone(), vec![remote])),
        }
    }
    let results = crate::workspace::par_map(&batches, CONCURRENCY, |(host, batch)| {
        let out = cli.run(&graphql_args(&query(batch), host), None, Duration::from_secs(30), &[]);
        // The CLI exits non-zero when any repo fails to resolve, but still prints the rest.
        (host.clone(), batch.clone(), parse(&out, batch), out)
    });
    let mut snapshot = ForgeSnapshot::new(forge);
    for (host, batch, page, out) in results {
        let Some(page) = page else {
            // GitHub's own words when it gave any (the rate limit, said on stdout alone).
            snapshot.error = Some(match forge {
                Forge::GitHub => graphql_failure(&serde_json::from_str(&out.stdout).unwrap_or_default(), &out),
                _ => describe_failure(&out, forge.cli_name(), forge.display_name()),
            });
            // Its repos keep the PRs known before, as a failed later page's do.
            snapshot.partial.extend(batch);
            continue;
        };
        for (remote, why) in page.failed {
            snapshot.error.get_or_insert(why);
            snapshot.partial.insert(remote);
        }
        if let Some(login) = page.login {
            snapshot.accounts.insert(host, login);
        }
        let have: HashSet<String> = snapshot.pull_requests.iter().map(PullRequest::id).collect();
        snapshot.pull_requests.extend(page.pull_requests.into_iter().filter(|p| !have.contains(&p.id())));
        snapshot.unreachable.extend(page.unreachable);
        snapshot.more.extend(page.more);
    }
    snapshot
}

// MARK: gh stack

/// A stack `gh stack` keeps in a repo: its branches bottom to top and, once submitted, each
/// one's PR and the stack's number on GitHub. Read from gh-stack's own file in the repo's git
/// folder (`gh-stack`), leniently: it's the extension's format, not ours.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LocalStack {
    /// GitHub's number for it; None until it's submitted.
    pub number: Option<u64>,
    /// The branch the bottom layer goes into.
    pub trunk: String,
    pub layers: Vec<StackLayer>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct StackLayer {
    pub branch: String,
    /// Set once `gh stack submit` opened its PR.
    pub pull_request_number: Option<u64>,
}

impl LocalStack {
    pub fn id(&self) -> String {
        match self.number {
            Some(n) => format!("#{n}"),
            None => format!("{}:{}", self.trunk, self.layers.iter().map(|l| l.branch.as_str()).collect::<Vec<_>>().join(",")),
        }
    }

    /// The stacks in a repo's checkout (a linked worktree reads its main repo's).
    pub fn read(repo: &Path) -> Vec<LocalStack> {
        git_folder(repo).and_then(|f| std::fs::read_to_string(f.join("gh-stack")).ok()).map(|t| LocalStack::parse(&t)).unwrap_or_default()
    }

    pub fn parse(text: &str) -> Vec<LocalStack> {
        let Ok(v) = serde_json::from_str::<Value>(text) else { return vec![] };
        let Some(stacks) = v["stacks"].as_array() else { return vec![] };
        stacks
            .iter()
            .filter_map(|s| {
                let trunk = s["trunk"]["branch"].as_str().unwrap_or("main").to_string();
                let layers: Vec<StackLayer> = s["branches"]
                    .as_array()
                    .map(|bs| {
                        bs.iter()
                            .filter_map(|b| Some(StackLayer { branch: b["branch"].as_str()?.to_string(), pull_request_number: b["pullRequest"]["number"].as_u64() }))
                            .collect()
                    })
                    .unwrap_or_default();
                (!layers.is_empty()).then(|| LocalStack { number: s["number"].as_u64(), trunk, layers })
            })
            .collect()
    }
}

/// The repo's shared git folder: `.git`, or for a linked worktree the main repo's.
pub fn git_folder(repo: &Path) -> Option<PathBuf> {
    let dot_git = repo.join(".git");
    let meta = std::fs::metadata(&dot_git).ok()?;
    if meta.is_dir() {
        return Some(dot_git);
    }
    // A worktree's `.git` file points at its own folder, which says where the shared one is.
    let pointer = std::fs::read_to_string(&dot_git).ok()?;
    let own = pointer.lines().find_map(|l| l.strip_prefix("gitdir:")).map(str::trim)?;
    let own = normalize(&repo.join(own));
    match std::fs::read_to_string(own.join("commondir")) {
        Ok(common) => Some(normalize(&own.join(common.trim()))),
        Err(_) => Some(own),
    }
}

/// A path with its `.` and `..` worked out, without asking the disk.
pub(crate) fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

/// GitHub's stacked pull requests, through the official `gh stack` extension. Each command
/// runs in a checkout of the repo, never waits on a prompt, and blocks until it's done (up to
/// five minutes for merge, submit and sync, which push and wait on GitHub); Err says what
/// went wrong in words.
#[derive(Clone, Debug)]
pub struct GitHubStacks {
    pub cli: Cli,
}

pub const STACK_INSTALL_COMMAND: &str = "gh extension install github/gh-stack";

/// Whether gh-stack is in gh's extensions folder (`$GH_DATA_DIR`, `$XDG_DATA_HOME/gh` or
/// `~/.local/share/gh`, then `extensions/gh-stack`): a quick look for before `gh extension list`
/// has answered, so a thread started at launch isn't told less than the next one.
pub fn stack_extension_on_disk() -> bool {
    let data = std::env::var_os("GH_DATA_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("XDG_DATA_HOME").map(|d| std::path::PathBuf::from(d).join("gh")))
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/share/gh")));
    data.is_some_and(|d| d.join("extensions").join("gh-stack").exists())
}

impl GitHubStacks {
    pub fn new(path_env: Option<&str>) -> GitHubStacks {
        GitHubStacks { cli: Cli::new("gh", path_env).for_forge() }
    }

    /// Whether `gh stack` is there to run.
    pub fn is_installed(&self) -> bool {
        self.cli.run(&["extension".into(), "list".into()], None, Duration::from_secs(15), &[]).stdout.contains("gh-stack")
    }

    pub fn install(&self) -> Result<(), String> {
        let out = self.cli.run(&["extension".into(), "install".into(), "github/gh-stack".into()], None, Duration::from_secs(120), &[]);
        if out.succeeded() { Ok(()) } else { Err(out.stderr.trim().to_string()) }
    }

    /// Merges a stack, or the layers up to and including `pull_request`, squashed. All or
    /// nothing; GitHub rebases and retargets what stays open.
    pub fn merge(&self, stack: Option<u64>, up_to: Option<u64>, repo: &Path) -> Result<(), String> {
        let mut args = vec!["stack".to_string(), "merge".into()];
        args.extend(up_to.or(stack).map(|n| n.to_string()));
        args.extend(["--squash".into(), "--yes".into()]);
        self.run(args, repo, 300)
    }

    /// Pushes the stack's branches and opens or updates their PRs, ready for review.
    pub fn submit(&self, checkout: &Path) -> Result<(), String> {
        self.run(vec!["stack".into(), "submit".into(), "--auto".into(), "--open".into()], checkout, 300)
    }

    /// Makes existing branches a stack, bottom first, onto `base` (the repo's default branch
    /// when None). Nothing goes to GitHub until it's submitted.
    pub fn create(&self, branches: &[String], base: Option<&str>, repo: &Path) -> Result<(), String> {
        let mut args = vec!["stack".to_string(), "init".into()];
        if let Some(b) = base {
            args.extend(["--base".into(), b.into()]);
        }
        args.extend(branches.iter().cloned());
        self.run(args, repo, 60)
    }

    /// A new branch on top of the stack, at HEAD of `checkout` (on the stack's top branch).
    pub fn add(&self, branch: &str, checkout: &Path) -> Result<(), String> {
        self.run(vec!["stack".into(), "add".into(), branch.into()], checkout, 60)
    }

    /// Makes PRs that already exist one GitHub stack, bottom first. Branches and PRs stay as
    /// they are; GitHub only learns they're a stack.
    pub fn link(&self, urls: &[String], repo: &Path) -> Result<(), String> {
        let mut args = vec!["stack".to_string(), "link".into()];
        args.extend(urls.iter().cloned());
        self.run(args, repo, 120)
    }

    /// Fetches, rebases what needs it, pushes and brings PR state up to date.
    pub fn sync(&self, checkout: &Path) -> Result<(), String> {
        self.run(vec!["stack".into(), "sync".into()], checkout, 300)
    }

    fn run(&self, args: Vec<String>, folder: &Path, seconds: u64) -> Result<(), String> {
        let out = self.cli.run(&args, Some(folder), Duration::from_secs(seconds), &[("GH_PROMPT_DISABLED", "1")]);
        if out.succeeded() { Ok(()) } else { Err(describe_stack_failure(&out)) }
    }
}

/// What a failed `gh stack` command means, by its documented exit codes.
pub fn describe_stack_failure(out: &CommandOutput) -> String {
    let said = out.stderr.trim();
    let detail = said.lines().last().unwrap_or("");
    if out.timed_out {
        return "gh stack didn't finish in time.".into();
    }
    if out.launch_failed {
        return "gh couldn't be started.".into();
    }
    if said.contains("official extension") || said.contains("unknown command \"stack\"") {
        return format!("gh stack isn't installed. Run `{STACK_INSTALL_COMMAND}`.");
    }
    match out.status {
        Some(2) => "That isn't a stack, or the stack wasn't found.".into(),
        Some(3) => "A rebase hit conflicts. Resolve them in the repo (or ask Claude), then run `gh stack rebase --continue`.".into(),
        Some(4) => format!("GitHub didn't accept it: {detail}"),
        Some(6) => "A branch is in more than one stack.".into(),
        Some(7) => "A rebase is already in progress in this repo.".into(),
        Some(8) => "Another gh stack command is running in this repo.".into(),
        Some(9) => "Stacked pull requests aren't turned on for this repository.".into(),
        code if detail.is_empty() => format!("gh stack exited with code {}.", code.unwrap_or(-1)),
        _ => detail.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn api() -> GitRemote {
        GitRemote::new("github.com", "acme/api", Some(Forge::GitHub))
    }

    #[test]
    fn parses_a_batch_with_a_missing_repo() {
        let gone = GitRemote::new("github.com", "acme/gone", Some(Forge::GitHub));
        let page = parse(include_str!("../fixtures/github-pulls.json"), &[api(), gone.clone()]).unwrap();
        assert_eq!(page.login.as_deref(), Some("me"));
        assert_eq!(page.unreachable, [gone].into());
        assert_eq!(page.pull_requests.iter().map(|p| p.number()).collect::<Vec<_>>(), [12, 13, 9]);
        let first = &page.pull_requests[0];
        assert!(first.is_mine && first.review == "approved" && first.checks == "passing" && first.updated_at.is_some());
        assert!(first.is_in(&api()) && first.link.url == "https://github.com/acme/api/pull/12");
        assert!(page.pull_requests[1].draft && page.pull_requests[1].checks == "failing");
        let theirs = &page.pull_requests[2];
        assert!(!theirs.is_mine && theirs.review_requested_from_me && theirs.checks.is_empty());
        assert!(parse("gh: not logged in", &[api()]).is_none());
    }

    #[test]
    fn queries() {
        let q = query(&[GitRemote::new("github.com", "acme/we\"ird", Some(Forge::GitHub))]);
        assert!(q.contains(r#"name: "we\"ird""#) && q.contains("viewer { login }"));
        assert!(query(&[api()]).contains("stackEntry { position }"));
        assert!(!query(&[GitRemote::new("github.acme.com", "acme/api", Some(Forge::GitHub))]).contains("stackEntry"));
        let links = Link::find("https://github.com/acme/api/pull/5");
        assert!(query_links(&links).contains("pullRequest(number: 5)"));
    }

    #[test]
    fn reads_a_place_in_a_stack_and_linked_pulls() {
        let node = serde_json::json!({
            "number": 2, "title": "Layer B", "url": "https://github.com/acme/api/pull/2", "isDraft": false,
            "headRefName": "stack-b", "baseRefName": "stack-a", "mergeStateStatus": "CLEAN",
            "stack": {"number": 4, "size": 3}, "stackEntry": {"position": 2}, "brandNewField": {"x": 1}
        });
        let pull = pull_request(&node, &api(), Some("me")).unwrap();
        assert_eq!(pull.stack, Some(StackPlace { number: 4, size: 3, position: 2 }));
        assert_eq!(pull.merge_status.as_deref(), Some("CLEAN"));
        let mut alone = node.clone();
        alone["stack"] = Value::Null;
        alone["stackEntry"] = Value::Null;
        assert_eq!(pull_request(&alone, &api(), None).unwrap().stack, None);

        let links = Link::find("https://github.com/acme/api/pull/2 https://github.com/acme/api/pull/404");
        let mut merged = node.clone();
        merged["state"] = "MERGED".into();
        merged["mergedAt"] = "2026-10-17T15:26:56Z".into();
        merged["autoMergeRequest"] = serde_json::json!({"enabledAt": "x"});
        let answer = serde_json::json!({"data": {"viewer": {"login": "me"}, "p0": {"pullRequest": merged}, "p1": {"pullRequest": null}}}).to_string();
        let pulls = parse_links(&answer, &links);
        assert_eq!(pulls.len(), 1);
        assert!(pulls[0].state == "merged" && pulls[0].auto_merge && pulls[0].merged_at.is_some());
    }

    /// A query that failed as a whole (the rate limit, offline) leaves every PR `Failed`; one
    /// PR GitHub doesn't have is `Missing`; the rest found, with their stack.
    #[test]
    fn reads_batched_lookups() {
        let links = Link::find("https://github.com/acme/api/pull/2 https://github.com/acme/api/pull/404");
        let limited = CommandOutput { status: Some(1), stdout: r#"{"errors":[{"type":"RATE_LIMITED","message":"API rate limit exceeded for user ID 1."}]}"#.into(), ..Default::default() };
        assert!(read_links(&limited, &links).iter().all(|l| matches!(l, Looked::Failed(m) if m.contains("rate limit"))));
        let offline = CommandOutput { status: Some(1), stderr: "error connecting to api.github.com".into(), ..Default::default() };
        assert!(read_links(&offline, &links).iter().all(|l| matches!(l, Looked::Failed(_))));
        let node = serde_json::json!({"number": 2, "title": "B", "url": "https://github.com/acme/api/pull/2", "headRefName": "b", "baseRefName": "a", "state": "OPEN",
            "stack": {"number": 4, "size": 3}, "stackEntry": {"position": 2}});
        let answer = serde_json::json!({"data": {"viewer": {"login": "me"}, "p0": {"pullRequest": node}, "p1": {"pullRequest": null}},
            "errors": [{"type": "NOT_FOUND", "path": ["p1", "pullRequest"], "message": "Could not resolve to a PullRequest with the number of 404."}]});
        let out = CommandOutput { status: Some(1), stdout: answer.to_string(), ..Default::default() };
        let looked = read_links(&out, &links);
        assert!(matches!(&looked[0], Looked::Found(p) if p.stack == Some(StackPlace { number: 4, size: 3, position: 2 })));
        assert!(matches!(&looked[1], Looked::Missing(m) if m.contains("404")));
        assert!(!query_links(&links).contains("rateLimit") && query_stacks(&links[..1]).contains("entries(first: 100)"));
        let stacks = serde_json::json!({"data": {"s0": {"pullRequest": {"stack": {"entries": {"nodes": [{"pullRequest": node}]}}}}}});
        let read = read_stacks(&CommandOutput { stdout: stacks.to_string(), ..Default::default() }, &links[..1]);
        assert_eq!(read[0].as_ref().unwrap().len(), 1);
        assert!(read_stacks(&limited, &links[..1])[0].is_err());
    }

    /// The open PRs past the first page: a repo whose page has more says where it goes on.
    #[test]
    fn pages_through_many_open_prs() {
        let answer = serde_json::json!({"data": {"viewer": {"login": "me"},
            "r0": {"pullRequests": {"pageInfo": {"hasNextPage": true, "endCursor": "Y3Vy"}, "nodes": []}}}});
        let page = parse(&answer.to_string(), &[api()]).unwrap();
        assert_eq!(page.more, vec![(api(), "Y3Vy".to_string())]);
        assert!(query_page(&[api()], 100, Some("Y3Vy")).contains(r#"first: 100, after: "Y3Vy""#));
        assert!(query(&[api()]).contains("pageInfo"));
    }

    #[test]
    fn reads_gh_stack_files() {
        let text = r#"{"stacks": [
            {"number": 4, "trunk": {"branch": "main"}, "branches": [{"branch": "a", "pullRequest": {"number": 1}}, {"branch": "b"}]},
            {"branches": []}
        ], "version": 9}"#;
        let stacks = LocalStack::parse(text);
        assert_eq!(stacks.len(), 1);
        assert_eq!(stacks[0].id(), "#4");
        assert_eq!(stacks[0].layers[1], StackLayer { branch: "b".into(), pull_request_number: None });
        assert!(LocalStack::parse("nope").is_empty());
    }

    #[test]
    fn describes_stack_failures() {
        let out = CommandOutput { status: Some(3), ..Default::default() };
        assert!(describe_stack_failure(&out).contains("conflicts"));
        let out = CommandOutput { status: Some(1), stderr: "unknown command \"stack\" for \"gh\"".into(), ..Default::default() };
        assert!(describe_stack_failure(&out).contains("isn't installed"));
    }
    fn answer(v: serde_json::Value) -> CommandOutput {
        CommandOutput { status: Some(1), stdout: v.to_string(), ..Default::default() }
    }

    /// Only GitHub saying there's no such PR makes one missing: an error of its own that's
    /// something else (the rate limit, SSO, a timeout), or the whole query's, keeps what was
    /// known of it. Every error is read, not the first, and "Rate limit" in any case.
    #[test]
    fn only_not_found_is_missing() {
        let links = Link::find("https://github.com/acme/api/pull/1 https://github.com/acme/api/pull/2 https://github.com/acme/api/pull/3");
        let read = |v: serde_json::Value| read_links(&answer(v), &links);
        let looked = read(serde_json::json!({"data": {"p0": null, "p1": {"pullRequest": null}, "p2": {"pullRequest": null}}, "errors": [
            {"type": "NOT_FOUND", "path": ["p2", "pullRequest"], "message": "Could not resolve to a PullRequest with the number of 3."},
            {"type": "RATE_LIMITED", "path": ["p0"], "message": "API rate limit exceeded"},
            {"type": "FORBIDDEN", "path": ["p1", "pullRequest"], "message": "Resource protected by organization SAML enforcement."}]}));
        assert_eq!(looked[0], Looked::Failed(RATE_LIMITED.into()));
        assert!(matches!(&looked[1], Looked::Failed(m) if m.contains("SAML")));
        assert!(matches!(&looked[2], Looked::Missing(m) if m.contains("number of 3")));
        // An error about the whole query (no path), the aliases null.
        let looked = read(serde_json::json!({"data": {"p0": null, "p1": null, "p2": null}, "errors": [{"type": "INTERNAL", "message": "Something went wrong"}]}));
        assert!(looked.iter().all(|l| matches!(l, Looked::Failed(m) if m == "Something went wrong")), "{looked:?}");
        // Nothing said at all: no such PR.
        assert!(matches!(&read(serde_json::json!({"data": {"p0": {"pullRequest": null}}}))[0], Looked::Missing(_)));
        // The rate limit, said by `gh` alone, capitalized.
        let out = CommandOutput { status: Some(1), stderr: "HTTP 403: API Rate Limit Exceeded for user".into(), ..Default::default() };
        assert!(read_links(&out, &links).iter().all(|l| *l == Looked::Failed(RATE_LIMITED.into())));
        let v = serde_json::json!({"errors": [{"type": "NOT_FOUND", "path": ["p0"], "message": "Could not resolve"}, {"type": "RATE_LIMITED", "message": "limit"}]});
        assert_eq!(graphql_failure(&v, &CommandOutput::default()), RATE_LIMITED);
        // A stack GitHub couldn't give is an error, not an empty stack; one that's gone is empty.
        let stacks = read_stacks(
            &answer(serde_json::json!({"data": {"s0": null, "s1": {"pullRequest": null}}, "errors": [
                {"type": "RATE_LIMITED", "path": ["s0"], "message": "API rate limit exceeded"},
                {"type": "NOT_FOUND", "path": ["s1", "pullRequest"], "message": "Could not resolve"}]})),
            &links[..2],
        );
        assert_eq!(stacks[0], Err(RATE_LIMITED.to_string()));
        assert_eq!(stacks[1], Ok(vec![]));
    }

    /// Pages past the first: a failed one is said, its repo partial (what was known past it
    /// kept); a PR on two pages comes once; 1,000 a repo at most, exactly.
    #[test]
    fn pages_after_the_first_say_when_they_fail() {
        let client = GitHubClient::new(None);
        let pr = |n: u64| PullRequest::new(Link::to(&api(), n, None), "h", "main");
        let first = |n: u64| {
            let mut s = ForgeSnapshot::new(Forge::GitHub);
            s.pull_requests = (1..=n).map(pr).collect();
            s.more = vec![(api(), "c0".into())];
            s
        };
        let next = std::sync::atomic::AtomicU64::new(0);
        let failing = client.more_pages(first(20), |_, _, _| {
            if next.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                // The second page; one PR of the first moved onto it.
                Ok(Page { pull_requests: (20..120).map(pr).collect(), more: vec![(api(), "c1".into())], ..Default::default() })
            } else {
                Err(RATE_LIMITED.to_string())
            }
        });
        assert_eq!(failing.pull_requests.len(), 119);
        assert_eq!(failing.error.as_deref(), Some(RATE_LIMITED));
        assert!(failing.partial.contains(&api()));
        let start = std::sync::atomic::AtomicU64::new(1000);
        let many = client.more_pages(first(20), |_, n, _| {
            let from = start.fetch_add(n as u64, std::sync::atomic::Ordering::SeqCst);
            Ok(Page { pull_requests: (from..from + n as u64).map(pr).collect(), more: vec![(api(), "c".into())], ..Default::default() })
        });
        assert_eq!(many.pull_requests.len(), 1000);
        assert!(many.error.is_none());
        // What a repo's failed page left out comes from before.
        let previous: Vec<PullRequest> = (1..=150).map(pr).collect();
        let merged = merge_snapshots(&[failing], &previous);
        assert_eq!(merged.pull_requests.len(), 150);
    }

    /// Stacks of two hosts go in queries of their own: one host failing costs only its stacks.
    #[test]
    fn stacks_are_asked_per_host() {
        let dir = std::env::temp_dir().join(format!("yh-stacks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let gh = dir.join("gh");
        let node = r#"{"number":2,"title":"B","url":"https://github.com/acme/api/pull/2","headRefName":"b","baseRefName":"a","state":"OPEN"}"#;
        std::fs::write(
            &gh,
            format!(
                "#!/bin/sh\ncase \"$*\" in *--hostname\\ ghe*) echo 'HTTP 502' >&2; exit 1;; esac\necho '{{\"data\":{{\"s0\":{{\"pullRequest\":{{\"stack\":{{\"entries\":{{\"nodes\":[{{\"pullRequest\":{node}}}]}}}}}}}}}}}}'\n"
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let client = GitHubClient { cli: Cli::new(gh.to_str().unwrap(), None) };
        let members = Link::find("https://ghe.acme.com/acme/api/pull/7 https://github.com/acme/api/pull/2");
        let answers = client.stack_members(&members);
        assert!(answers[0].is_err());
        assert_eq!(answers[1].as_ref().map(Vec::len), Ok(1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn quotes_line_ends() {
        assert_eq!(quoted("a\r\nb\"c"), r#""a\r\nb\"c""#);
    }

    /// A later page whose repo came back null with an error (the rate limit, GitHub's own) is a
    /// failure, not an empty page.
    #[test]
    fn a_later_page_that_came_back_null_failed() {
        let out = |v: serde_json::Value| CommandOutput { status: Some(1), stdout: v.to_string(), ..Default::default() };
        let batch = [api()];
        let limited = out(serde_json::json!({"data": {"viewer": {"login": "me"}, "r0": null}, "errors": [{"type": "RATE_LIMITED", "path": ["r0"], "message": "API rate limit exceeded"}]}));
        assert_eq!(later_page(&limited, &batch), Err(RATE_LIMITED.to_string()));
        let internal = out(serde_json::json!({"data": {"r0": null}, "errors": [{"type": "INTERNAL", "path": ["r0"], "message": "Something went wrong"}]}));
        assert_eq!(later_page(&internal, &batch), Err("Something went wrong".to_string()));
        let bare = out(serde_json::json!({"data": {"r0": null}}));
        assert!(later_page(&bare, &batch).is_err());
        let fine = out(serde_json::json!({"data": {"r0": {"pullRequests": {"pageInfo": {"hasNextPage": false}, "nodes": [
            {"number": 7, "title": "T", "url": "https://github.com/acme/api/pull/7", "headRefName": "h", "baseRefName": "main"}]}}}}));
        assert_eq!(later_page(&fine, &batch).map(|p| p.pull_requests.len()), Ok(1));
        // Through `more_pages`: the repo is partial, the error said, what was known kept.
        let client = GitHubClient::new(None);
        let mut first = ForgeSnapshot::new(Forge::GitHub);
        first.pull_requests = (1..=20).map(|n| PullRequest::new(Link::to(&api(), n, None), "h", "main")).collect();
        first.more = vec![(api(), "c0".into())];
        let after = client.more_pages(first, |remote, _, _| later_page(&limited, std::slice::from_ref(remote)));
        assert!(after.partial.contains(&api()));
        assert_eq!(after.error.as_deref(), Some(RATE_LIMITED));
    }

    /// A page that says there's more but brings nothing new ends the paging.
    #[test]
    fn paging_that_doesnt_move_ends() {
        let client = GitHubClient::new(None);
        let pr = |n: u64| PullRequest::new(Link::to(&api(), n, None), "h", "main");
        let mut first = ForgeSnapshot::new(Forge::GitHub);
        first.pull_requests = (1..=20).map(pr).collect();
        first.more = vec![(api(), "c0".into())];
        let asked = std::sync::atomic::AtomicUsize::new(0);
        let done = client.more_pages(first.clone(), |_, _, _| {
            assert!(asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 50, "paging spins");
            // The same PRs again, and "more" still.
            Ok(Page { pull_requests: (1..=20).map(pr).collect(), more: vec![(api(), "c0".into())], ..Default::default() })
        });
        assert_eq!(done.pull_requests.len(), 20);
        assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 1);
        // What GitHub had past it didn't come: partial, what was known kept.
        assert!(done.partial.contains(&api()));
        let empty = client.more_pages(first.clone(), |_, _, _| Ok(Page { more: vec![(api(), "c1".into())], ..Default::default() }));
        assert_eq!(empty.pull_requests.len(), 20);
        assert!(empty.partial.contains(&api()));
        // A last page with nothing new and nothing after it: all came.
        let last = client.more_pages(first.clone(), |_, _, _| Ok(Page::default()));
        assert!(last.partial.is_empty());
        // Pages a PR at a time: the rounds run out before the PRs do.
        let next = std::sync::atomic::AtomicU64::new(100);
        let slow = client.more_pages(first, |_, _, _| {
            let n = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(Page { pull_requests: vec![pr(n)], more: vec![(api(), "c".into())], ..Default::default() })
        });
        assert!(slow.pull_requests.len() < 100);
        assert!(slow.partial.contains(&api()));
    }

    /// A repo whose `pullRequests` came back null with an error, or whose alias did for the
    /// rate limit on the first page, failed: partial, said, not "not visible to you".
    #[test]
    fn a_repo_that_didnt_come_failed() {
        let out = |v: serde_json::Value| CommandOutput { status: Some(1), stdout: v.to_string(), ..Default::default() };
        let web = GitRemote::new("github.com", "acme/web", Some(Forge::GitHub));
        let null_pulls = out(serde_json::json!({"data": {"r0": {"pullRequests": null}}, "errors": [{"type": "INTERNAL", "path": ["r0", "pullRequests"], "message": "Something went wrong"}]}));
        assert_eq!(later_page(&null_pulls, &[api()]), Err("Something went wrong".to_string()));
        let first = parse(&null_pulls.stdout, &[api()]).unwrap();
        assert_eq!(first.failed, vec![(api(), "Something went wrong".to_string())]);
        assert!(first.unreachable.is_empty());
        let limited = serde_json::json!({"data": {"r0": null, "r1": {"pullRequests": {"pageInfo": {"hasNextPage": false}, "nodes": []}}}, "errors": [
            {"type": "RATE_LIMITED", "path": ["r0"], "message": "API rate limit exceeded"}]});
        let page = parse(&limited.to_string(), &[api(), web.clone()]).unwrap();
        assert_eq!(page.failed, vec![(api(), RATE_LIMITED.to_string())]);
        assert!(page.unreachable.is_empty());
        // An alias that isn't ASCII doesn't trip the reading of its errors.
        let odd = serde_json::json!({"data": {"r0": null}, "errors": [{"path": ["é1"], "message": "x"}, {"type": "NOT_FOUND", "path": ["r0"], "message": "no"}]});
        let _ = parse(&odd.to_string(), &[api()]);
    }

    /// A fake `gh` that prints `stdout` and exits 1.
    fn fake_gh(name: &str, stdout: &str) -> (std::path::PathBuf, GitHubClient) {
        let dir = std::env::temp_dir().join(format!("yh-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let gh = dir.join("gh");
        std::fs::write(&gh, format!("#!/bin/sh\ncat <<'JSON'\n{stdout}\nJSON\nexit 1\n")).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let client = GitHubClient { cli: Cli::new(gh.to_str().unwrap(), None) };
        (dir, client)
    }

    /// A whole batch GitHub refused says why in GitHub's words (the rate limit, on stdout alone),
    /// and a repo limited on its own is partial with the error, the others fresh.
    #[test]
    fn a_batch_says_why_in_githubs_words() {
        let (dir, client) = fake_gh("whole", r#"{"errors":[{"type":"RATE_LIMITED","message":"API rate limit already exceeded for user ID 1."}]}"#);
        let s = client.fetch(&[api()]);
        assert_eq!(s.error.as_deref(), Some(RATE_LIMITED));
        assert!(s.partial.contains(&api()));
        let _ = std::fs::remove_dir_all(&dir);
        let node = r#"{"number":2,"title":"B","url":"https://github.com/acme/web/pull/2","headRefName":"b","baseRefName":"main"}"#;
        let (dir, client) = fake_gh(
            "alias",
            &format!(r#"{{"data":{{"r0":null,"r1":{{"pullRequests":{{"pageInfo":{{"hasNextPage":false}},"nodes":[{node}]}}}}}},"errors":[{{"type":"RATE_LIMITED","path":["r0"],"message":"API rate limit exceeded"}}]}}"#),
        );
        let web = GitRemote::new("github.com", "acme/web", Some(Forge::GitHub));
        let s = client.fetch(&[api(), web]);
        assert_eq!(s.error.as_deref(), Some(RATE_LIMITED));
        assert!(s.partial.contains(&api()) && s.unreachable.is_empty());
        assert_eq!(s.pull_requests.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The forges' CLIs get the login shell's environment (tokens, hosts, proxies), as 0.9's
    /// lookups gave them, not only its PATH.
    #[test]
    fn forge_clis_run_in_the_login_shells_environment() {
        assert!(GitHubClient::new(None).cli.login_env);
        assert!(crate::gitlab::GitLabClient::new(None).cli.login_env);
        assert!(GitHubStacks::new(None).cli.login_env);
        let tools = crate::workspace::WorkspaceTools::find(Some("/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"));
        assert!(tools.github.iter().all(|c| c.cli.login_env) && tools.gitlab.iter().all(|c| c.cli.login_env) && tools.stacks.iter().all(|c| c.cli.login_env));
        assert!(tools.git.iter().all(|g| !g.cli.login_env));
    }

    /// A repo whose `nodes` came back null with an error failed: partial, said, its PRs kept.
    #[test]
    fn a_repo_whose_nodes_came_null_failed() {
        let json = serde_json::json!({"data": {"viewer": {"login": "me"}, "r0": {"pullRequests": {"pageInfo": {"hasNextPage": false}, "nodes": null}}},
            "errors": [{"type": "INTERNAL", "path": ["r0", "pullRequests", "nodes"], "message": "Something went wrong"}]});
        let page = parse(&json.to_string(), &[api()]).unwrap();
        assert_eq!(page.failed, vec![(api(), "Something went wrong".to_string())]);
        let out = CommandOutput { status: Some(1), stdout: json.to_string(), ..Default::default() };
        assert_eq!(later_page(&out, &[api()]), Err("Something went wrong".to_string()));
        let (dir, client) = fake_gh("nodes", &json.to_string());
        let s = client.fetch(&[api()]);
        assert!(s.partial.contains(&api()));
        assert_eq!(s.error.as_deref(), Some("Something went wrong"));
        let kept = merge_snapshots(&[s], &[PullRequest::new(Link::to(&api(), 3, None), "h", "main")]);
        assert_eq!(kept.pull_requests.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
        // Null `nodes` without an error: GitHub said nothing went wrong, so none are open.
        let quiet = serde_json::json!({"data": {"r0": {"pullRequests": {"pageInfo": {"hasNextPage": false}, "nodes": null}}}});
        assert!(parse(&quiet.to_string(), &[api()]).unwrap().failed.is_empty());
    }

    /// An alias's error with no message of its own says what `gh` printed, not "exited with -1".
    #[test]
    fn an_alias_error_says_what_gh_said() {
        let stdout = r#"{"data":{"r0":null},"errors":[{"type":"INTERNAL","path":["r0"],"message":""}]}"#;
        let dir = std::env::temp_dir().join(format!("yh-alias-said-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let gh = dir.join("gh");
        std::fs::write(&gh, format!("#!/bin/sh\necho 'HTTP 502: Bad gateway (https://api.github.com/graphql)' >&2\ncat <<'JSON'\n{stdout}\nJSON\nexit 1\n")).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let client = GitHubClient { cli: Cli::new(gh.to_str().unwrap(), None) };
        let s = client.fetch(&[api()]);
        assert!(s.error.as_deref().is_some_and(|e| e.contains("502")), "{:?}", s.error);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every query names its host, github.com's too (a login shell's `GH_HOST` would send it
    /// elsewhere), and `gh`/`glab` never get the shell's `GH_REPO`, `GH_HOST` or `GITLAB_HOST`,
    /// which would pick a repo other than the folder's.
    #[test]
    fn forge_calls_name_their_host_and_drop_the_shells_repo() {
        let dir = std::env::temp_dir().join(format!("yh-hostname-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("log");
        let page = r#"{"data":{"viewer":{"login":"me"},"currentUser":{"username":"me"},"r0":{"pullRequests":{"pageInfo":{"hasNextPage":false},"nodes":[]}},"p0":{"mergeRequests":{"nodes":[]}}}}"#;
        let script = format!(
            "#!/bin/sh\necho \"[$GH_HOST|$GH_REPO|$GITLAB_HOST|$GL_HOST] $*\" | tr '\\n' ' ' >> '{}'\necho >> '{}'\necho '{page}'\n",
            log.display(),
            log.display()
        );
        use std::os::unix::fs::PermissionsExt;
        for tool in ["gh", "glab"] {
            std::fs::write(dir.join(tool), &script).unwrap();
            std::fs::set_permissions(dir.join(tool), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        // As the login shell would give them.
        let cli = |tool: &str| {
            Cli::new(dir.join(tool).to_str().unwrap(), None)
                .with_env("GH_HOST", "ghe.example.com")
                .with_env("GH_REPO", "x/y")
                .with_env("GITLAB_HOST", "gl.example.com")
                .with_env("GL_HOST", "gl.example.com")
                .without_repo_overrides()
        };
        let client = GitHubClient { cli: cli("gh") };
        client.fetch(&[api()]);
        client.fetch_links(&Link::find("https://github.com/acme/api/pull/7"));
        client.stack_members(&Link::find("https://github.com/acme/api/pull/7"));
        let mut paged = ForgeSnapshot::new(Forge::GitHub);
        paged.more = vec![(api(), "c0".into())];
        let _ = client.more_pages(paged, |remote, first, cursor| {
            let batch = [remote.clone()];
            let args = page_args(&batch, first, cursor);
            later_page(&client.cli.run(&args, None, Duration::from_secs(30), &[]), &batch)
        });
        crate::gitlab::GitLabClient { cli: cli("glab") }.fetch(&[GitRemote::new("gitlab.com", "g/r", Some(Forge::GitLab))]);
        let _ = GitHubStacks { cli: cli("gh") }.sync(&dir);
        let calls = std::fs::read_to_string(&log).unwrap();
        let lines: Vec<&str> = calls.lines().collect();
        assert_eq!(lines.len(), 6, "{calls}");
        for line in &lines {
            assert!(line.starts_with("[|||] "), "the shell's repo or host reached it: {line}");
        }
        for line in &lines[..5] {
            assert!(line.contains("--hostname github.com") || line.contains("--hostname gitlab.com"), "no host named: {line}");
        }
        // Every forge CLI the app makes drops them.
        let dropped = |c: &Cli| ["GH_REPO", "GH_HOST", "GITLAB_HOST", "GL_HOST"].iter().all(|v| c.unset.iter().any(|u| u == v));
        assert!(dropped(&GitHubClient::new(None).cli) && dropped(&crate::gitlab::GitLabClient::new(None).cli) && dropped(&GitHubStacks::new(None).cli));
        assert!(dropped(&Cli::new("gh", None).for_forge()));
        let tools = crate::workspace::WorkspaceTools::find(Some("/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"));
        assert!(tools.github.iter().all(|c| dropped(&c.cli)) && tools.gitlab.iter().all(|c| dropped(&c.cli)) && tools.stacks.iter().all(|c| dropped(&c.cli)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `Acme/api` and `acme/api` are one repo: asked once.
    #[test]
    fn remotes_differing_in_case_are_one() {
        let a = GitRemote::new("github.com", "Acme/api", Some(Forge::GitHub));
        let unique = unique_remotes(&[a.clone(), api(), GitRemote::new("github.com", "acme/web", Some(Forge::GitHub))]);
        assert_eq!(unique.len(), 2);
    }

    /// A batch that failed (one host offline) keeps its repos' PRs as they were; the other
    /// host's still come fresh.
    #[test]
    fn a_failed_batch_keeps_its_repos_prs() {
        let dir = std::env::temp_dir().join(format!("yh-batches-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let gh = dir.join("gh");
        let node = r#"{"number":2,"title":"B","url":"https://github.com/acme/api/pull/2","headRefName":"b","baseRefName":"main"}"#;
        std::fs::write(
            &gh,
            format!("#!/bin/sh\ncase \"$*\" in *--hostname\\ ghe*) echo 'HTTP 502' >&2; exit 1;; esac\necho '{{\"data\":{{\"viewer\":{{\"login\":\"me\"}},\"r0\":{{\"pullRequests\":{{\"pageInfo\":{{\"hasNextPage\":false}},\"nodes\":[{node}]}}}}}}}}'\n"),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let client = GitHubClient { cli: Cli::new(gh.to_str().unwrap(), None) };
        let ghe = GitRemote::new("ghe.acme.com", "acme/tools", Some(Forge::GitHub));
        let snapshot = client.fetch(&[api(), ghe.clone()]);
        assert_eq!(snapshot.pull_requests.len(), 1);
        assert!(snapshot.partial.contains(&ghe) && snapshot.error.is_some());
        let mut old = PullRequest::new(Link::to(&ghe, 9, None), "t", "main");
        old.updated_at = Some("2026-12-01T00:00:00Z".into());
        let gone = PullRequest::new(Link::to(&api(), 1, None), "a", "main");
        let merged = merge_snapshots(&[snapshot], &[old.clone(), gone]);
        let ids: Vec<String> = merged.pull_requests.iter().map(PullRequest::id).collect();
        assert_eq!(ids.len(), 2, "{ids:?}");
        assert!(ids.contains(&old.id()), "the failed host's PR kept");
        assert!(!ids.contains(&"github.com/acme/api#1".to_string()), "the answering host's closed PR not brought back");
        let _ = std::fs::remove_dir_all(&dir);
    }

}
