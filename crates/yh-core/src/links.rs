//! Links in Claude's replies that the markdown didn't make: bare `https://…` addresses, `#12`,
//! `api#12` and `owner/repo#12` (issues and pull requests), and paths of the thread's files
//! (`src/app.rs:12`, `app.rs:12-20`, `app.rs#L5`, an absolute path under its folder). Found from
//! the folder's file list and repos alone: nothing is read from disk while drawing, and what could
//! be several things isn't linked rather than linked to the wrong one. A bare `#12` is linked only
//! to a PR the thread worked on with that number, or when the folder holds one repo: in a
//! workspace of several it could be any of them.

use crate::markdown::{Markdown, MdBlock, Span, Styled};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;

/// The thread's repo, as its `origin` names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repo {
    pub host: String,
    /// `owner/name` (GitLab: `group/sub/name`).
    pub path: String,
    pub gitlab: bool,
}

impl Repo {
    fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }

    pub fn from_remote(remote: &crate::git::GitRemote) -> Repo {
        let gitlab = remote.forge == Some(crate::git::Forge::GitLab) || remote.host.contains("gitlab");
        Repo { host: remote.host.clone(), path: remote.path.clone(), gitlab }
    }

    /// The repos in `folder` with a remote: itself and those nested in it. Blocks (git per repo).
    pub fn all_in(folder: &std::path::Path, path_env: Option<&str>) -> Vec<Repo> {
        let Some(git) = crate::workspace::WorkspaceTools::find(path_env).git else { return vec![] };
        let layout = crate::workspace::scan(folder);
        crate::workspace::read_remotes(&layout, &git).values().map(Repo::from_remote).collect()
    }
}

/// What a thread's replies link against: its folder, its files, its repos and its PRs.
#[derive(Debug, Default)]
pub struct Linker {
    /// The folder paths are relative to, without a trailing `/`.
    pub root: String,
    /// Every repo in the folder with a forge remote: itself, and those nested in it (a workspace).
    pub repos: Vec<Repo>,
    /// The PRs the thread opened or worked on.
    pulls: Vec<crate::forge::Link>,
    paths: HashSet<String>,
    /// Last path component to every path with it.
    by_name: HashMap<String, Vec<String>>,
    /// Changes when the files or the repo do, so text linked against it is linked again then.
    pub revision: u64,
}

impl Linker {
    /// `files` relative to `root`, as `files::list` gives them; `pulls`, the thread's PR URLs.
    pub fn new(root: &str, repos: Vec<Repo>, pulls: &[String], files: &[String]) -> Linker {
        use std::hash::{Hash, Hasher};
        let root = root.trim_end_matches('/').to_string();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        root.hash(&mut hasher);
        let mut repos = repos;
        repos.sort_by(|a, b| (&a.host, &a.path).cmp(&(&b.host, &b.path)));
        repos.dedup_by(|a, b| a.host == b.host && a.path.eq_ignore_ascii_case(&b.path));
        for r in &repos {
            (&r.host, &r.path).hash(&mut hasher);
        }
        let pulls: Vec<crate::forge::Link> = pulls.iter().filter_map(|u| crate::forge::Link::parse(u)).collect();
        for p in &pulls {
            p.url.hash(&mut hasher);
        }
        let mut by_name: HashMap<String, Vec<String>> = HashMap::new();
        for path in files {
            path.hash(&mut hasher);
            let name = path.rsplit('/').next().unwrap_or(path);
            by_name.entry(name.to_string()).or_default().push(path.clone());
        }
        Linker { root, repos, pulls, paths: files.iter().cloned().collect(), by_name, revision: hasher.finish() | 1 }
    }

    /// Links every paragraph, heading, list item, quote and table cell; code blocks stay as written.
    pub fn link_markdown(&self, md: &mut Markdown) {
        for block in &mut md.blocks {
            match block {
                MdBlock::Paragraph(s) | MdBlock::Heading(_, s) | MdBlock::Quote(s) => self.link(s),
                MdBlock::List(items) => items.iter_mut().for_each(|(_, _, s)| self.link(s)),
                MdBlock::Table { header, rows } => header.iter_mut().chain(rows.iter_mut().flatten()).for_each(|s| self.link(s)),
                MdBlock::Code { .. } | MdBlock::Rule => {}
            }
        }
    }

    /// Adds the links found in one piece of text; the ones its author made stay as they are.
    pub fn link(&self, styled: &mut Styled) {
        let mut candidates: Vec<(Range<usize>, String, bool)> = vec![];
        for (range, url) in bare_urls(&styled.text) {
            candidates.push((range, url, false));
        }
        if styled.text.contains('#') || styled.text.contains('!') {
            for r in issue_references(&styled.text) {
                if let Some(url) = self.issue_url(&r) {
                    candidates.push((r.range, url, false));
                }
            }
        }
        if !self.paths.is_empty() && (styled.text.contains('/') || styled.text.contains('.')) {
            for (range, path, lines) in self.file_references(&styled.text) {
                let mut url = format!("{}/{}", self.root, path);
                match lines {
                    Some((a, b)) if b > a => url += &format!(":{a}-{b}"),
                    Some((a, _)) => url += &format!(":{a}"),
                    None => {}
                }
                candidates.push((range, url, true));
            }
        }
        if candidates.is_empty() {
            return;
        }
        mark_batch(styled, candidates);
    }

    /// GitHub sends `/issues/N` on to `/pull/N` when N is a pull request, so one URL serves both.
    /// Nothing when the reference could be in more than one repo.
    fn issue_url(&self, r: &IssueReference) -> Option<String> {
        let only = |mut it: Vec<&Repo>| (it.len() == 1).then(|| it.remove(0).clone());
        let repo = match (&r.path, &r.repo_name) {
            (Some(path), _) => match self.repos.iter().find(|repo| repo.path.eq_ignore_ascii_case(path)) {
                Some(repo) => repo.clone(),
                // Not one of the folder's: GitHub's `owner/repo`, or a GitLab path when the folder's
                // repos are all on one GitLab.
                None => {
                    let hosts: HashSet<&str> = self.repos.iter().map(|r| r.host.as_str()).collect();
                    match self.repos.first() {
                        Some(first) if first.gitlab && hosts.len() == 1 => Repo { host: first.host.clone(), path: path.clone(), gitlab: true },
                        _ if path.matches('/').count() == 1 => Repo { host: "github.com".into(), path: path.clone(), gitlab: false },
                        _ => return None,
                    }
                }
            },
            (None, Some(name)) => only(self.repos.iter().filter(|repo| repo.name().eq_ignore_ascii_case(name)).collect())?,
            (None, None) => {
                // A PR of the thread's own with that number (`!` is GitLab's alone).
                let mut mine = self.pulls.iter().filter(|p| p.number == r.number && (p.gitlab || !r.merge_request));
                if let Some(pull) = mine.next() {
                    if mine.next().is_some() {
                        return None;
                    }
                    return Some(pull.url.clone());
                }
                only(self.repos.iter().collect())?
            }
        };
        let base = format!("https://{}/{}", repo.host, repo.path);
        match (repo.gitlab, r.merge_request) {
            (true, true) => Some(format!("{base}/-/merge_requests/{}", r.number)),
            (true, false) => Some(format!("{base}/-/issues/{}", r.number)),
            (false, false) => Some(format!("{base}/issues/{}", r.number)),
            (false, true) => None,
        }
    }

    /// The path, relative to the root, that `candidate` names, if it's one of the root's files.
    pub fn resolve(&self, candidate: &str) -> Option<String> {
        let expanded;
        let mut s = if let Some(rest) = candidate.strip_prefix("~/") {
            expanded = format!("{}/{rest}", std::env::var("HOME").unwrap_or_default());
            expanded.as_str()
        } else {
            candidate
        };
        if s.starts_with('/') {
            // Outside the folder: never linked, so nothing outside it is ever opened.
            s = s.strip_prefix(&self.root)?.strip_prefix('/')?;
        }
        while let Some(rest) = s.strip_prefix("./") {
            s = rest;
        }
        let bare = s.trim_end_matches('/');
        if bare.is_empty() || bare.starts_with("../") {
            return None;
        }
        if self.paths.contains(bare) {
            return Some(bare.to_string());
        }
        // A name or the end of a path: linked when only one file ends that way.
        let name = bare.rsplit('/').next().unwrap_or(bare);
        let bare_len = bare.len();
        let mut matching = self.by_name.get(name)?.iter().filter(|p| {
            p.as_str() == bare || (p.len() > bare_len && p.as_bytes()[p.len() - bare_len - 1] == b'/' && p.ends_with(bare))
        });
        let first = matching.next()?;
        matching.next().is_none().then(|| first.clone())
    }

    /// Paths of the root's files in `text`: (where, path relative to the root, lines).
    pub fn file_references(&self, text: &str) -> Vec<(Range<usize>, String, Option<(usize, usize)>)> {
        let b = text.as_bytes();
        let token = |c: u8| c.is_ascii_alphanumeric() || b"_~@+-./".contains(&c);
        let mut found = vec![];
        let mut i = 0;
        while i < b.len() {
            if !token(b[i]) || (i > 0 && token(b[i - 1])) {
                i += 1;
                continue;
            }
            let start = i;
            let mut end = i;
            while end < b.len() && token(b[end]) {
                end += 1;
            }
            i = end;
            // Trim what ends a sentence or opens a mention: "see app.rs.", "@app.rs".
            let (mut s, mut e) = (start, end);
            while e > s && b".,;:!?'\"".contains(&b[e - 1]) {
                e -= 1;
            }
            while s < e && b[s] == b'@' {
                s += 1;
            }
            if e - s < 2 {
                continue;
            }
            let candidate = &text[s..e];
            if !(candidate.contains('/') || candidate.contains('.')) || candidate.starts_with("//") {
                continue;
            }
            let Some(path) = self.resolve(candidate) else { continue };
            // A line goes with it only when nothing was trimmed between them.
            let (lines, tail) = if e == end { line_suffix(&text[end..]) } else { (None, 0) };
            found.push((s..if lines.is_some() { end + tail } else { e }, path, lines));
            i = end + tail;
        }
        found
    }
}

/// `:12`, `:12-20`, `:12:5`, `#L12`, `#L12-L20` at the start of `rest`: the lines, and how
/// much of `rest` they take.
fn line_suffix(rest: &str) -> (Option<(usize, usize)>, usize) {
    let digits = |s: &str, max: usize| -> usize { s.bytes().take(max + 1).take_while(u8::is_ascii_digit).count() };
    let number = |s: &str, n: usize| s[..n].parse::<usize>().ok();
    if let Some(after) = rest.strip_prefix(':') {
        let n = digits(after, 7);
        if n == 0 || n > 7 {
            return (None, 0);
        }
        let line = number(after, n).unwrap_or(0);
        let mut used = 1 + n;
        let mut end = line;
        let tail = &after[n..];
        for dash in ["-", "–"] {
            if let Some(more) = tail.strip_prefix(dash) {
                let m = digits(more, 7);
                if (1..=7).contains(&m) {
                    end = number(more, m).filter(|e| *e >= line).unwrap_or(line);
                    used += dash.len() + m;
                }
            }
        }
        if used == 1 + n {
            if let Some(more) = tail.strip_prefix(':') {
                let m = digits(more, 5);
                if (1..=5).contains(&m) {
                    used += 1 + m;
                }
            }
        }
        return (Some((line, end)), used);
    }
    if let Some(after) = rest.strip_prefix("#L") {
        let n = digits(after, 7);
        if n == 0 || n > 7 {
            return (None, 0);
        }
        let line = number(after, n).unwrap_or(0);
        let mut used = 2 + n;
        let mut end = line;
        let tail = &after[n..];
        if let Some(more) = tail.strip_prefix('-') {
            let more_l = more.strip_prefix('L').unwrap_or(more);
            let m = digits(more_l, 7);
            if (1..=7).contains(&m) {
                end = number(more_l, m).filter(|e| *e >= line).unwrap_or(line);
                used += 1 + (more.len() - more_l.len()) + m;
            }
        }
        return (Some((line, end)), used);
    }
    (None, 0)
}

/// `#12`, `!12` (a GitLab merge request), `api#12` or `acme/api#12`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueReference {
    pub range: Range<usize>,
    /// `owner/name` when the text spelled it out.
    pub path: Option<String>,
    /// A bare repo name, like `api` in `api#12`.
    pub repo_name: Option<String>,
    pub number: u64,
    pub merge_request: bool,
}

pub fn issue_references(text: &str) -> Vec<IssueReference> {
    let b = text.as_bytes();
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let prefix_char = |c: u8| c.is_ascii_alphanumeric() || b"_.-/".contains(&c);
    let mut found = vec![];
    for i in 0..b.len() {
        if b[i] != b'#' && b[i] != b'!' {
            continue;
        }
        let n = b[i + 1..].iter().take_while(|c| c.is_ascii_digit()).count();
        if n == 0 || n > 7 || b.get(i + 1 + n).is_some_and(|c| word(*c)) {
            continue;
        }
        let mut start = i;
        while start > 0 && prefix_char(b[start - 1]) {
            start -= 1;
        }
        // What's before must not run on into the reference (`a/#1`, `&#12`, `x#1#2`).
        if start > 0 && b"#&".contains(&b[start - 1]) {
            continue;
        }
        let prefix = &text[start..i];
        // `group/sub/repo` is a GitLab project's path.
        let (path, repo_name) = match prefix.matches('/').count() {
            0 if prefix.is_empty() => (None, None),
            0 => (None, Some(prefix.to_string())),
            _ if !prefix.starts_with('/') && !prefix.ends_with('/') && !prefix.contains("//") => (Some(prefix.to_string()), None),
            _ => continue,
        };
        let Ok(number) = text[i + 1..i + 1 + n].parse::<u64>() else { continue };
        found.push(IssueReference { range: start..i + 1 + n, path, repo_name, number, merge_request: b[i] == b'!' });
    }
    found
}

/// `http(s)://…` addresses written out, without what ends the sentence.
pub fn bare_urls(text: &str) -> Vec<(Range<usize>, String)> {
    let mut found = vec![];
    let mut from = 0;
    while let Some(at) = text[from..].find("://").map(|n| from + n) {
        from = at + 3;
        let start = if text[..at].ends_with("https") {
            at - 5
        } else if text[..at].ends_with("http") {
            at - 4
        } else {
            continue;
        };
        if start > 0 && text.as_bytes()[start - 1].is_ascii_alphanumeric() {
            continue;
        }
        let mut end = at + 3;
        for (n, c) in text[end..].char_indices() {
            if c.is_whitespace() || "<>()[]`\"".contains(c) {
                end = at + 3 + n;
                break;
            }
            end = at + 3 + n + c.len_utf8();
        }
        while end > at + 3 && ".,;:!?'".contains(text.as_bytes()[end - 1] as char) {
            end -= 1;
        }
        if end > at + 3 {
            found.push((start..end, text[start..end].to_string()));
            from = end;
        }
    }
    found
}

/// Links a batch of candidates in priority order in O((S + L) log(S + L)), preserving the exact
/// precedence and span-splitting semantics of `mark`.
fn mark_batch(styled: &mut Styled, candidates: Vec<(Range<usize>, String, bool)>) {
    // Fast path requires existing spans to be sorted and disjoint (always true for parsed markdown).
    let sorted_disjoint = styled.spans.windows(2).all(|w| w[0].0.end <= w[1].0.start);
    if !sorted_disjoint {
        for (range, url, in_code) in candidates {
            mark(styled, range, url, in_code);
        }
        return;
    }

    // Disjoint accepted link ranges, keyed by start -> end, for O(log L) overlap tests.
    let mut accepted: BTreeMap<usize, usize> = BTreeMap::new();
    for (r, _) in &styled.links {
        if !r.is_empty() {
            accepted.insert(r.start, r.end);
        }
    }

    let mut additions: Vec<(Range<usize>, Span)> = vec![];
    for (range, url, in_code) in candidates {
        if range.is_empty() {
            continue;
        }
        // Reject if overlapping any existing or previously accepted link.
        if let Some((_, &end)) = accepted.range(..range.end).next_back() {
            if end > range.start {
                continue;
            }
        }
        // Find the first original span with `span.end > range.start`.
        let first = styled.spans.partition_point(|(r, _)| r.end <= range.start);
        let span_kind = match styled.spans.get(first) {
            Some((outer, kind)) if outer.start < range.end => {
                // Reject if a second original span also overlaps `range`.
                if styled.spans.get(first + 1).is_some_and(|(r, _)| r.start < range.end) {
                    continue;
                }
                if outer.start > range.start || outer.end < range.end || matches!(kind, Span::Link | Span::CodeLink) {
                    continue;
                }
                if *kind == Span::Code && !in_code {
                    continue;
                }
                if *kind == Span::Code { Span::CodeLink } else { Span::Link }
            }
            _ => Span::Link,
        };
        accepted.insert(range.start, range.end);
        additions.push((range.clone(), span_kind));
        styled.links.push((range, url));
    }

    if additions.is_empty() {
        return;
    }
    additions.sort_unstable_by_key(|(r, _)| r.start);

    // Single O(S + L) merge splitting any enclosing original spans around the new disjoint links.
    let old_spans = std::mem::take(&mut styled.spans);
    let mut merged = Vec::with_capacity(old_spans.len() + additions.len() * 2);
    let mut li = 0;
    for (outer, kind) in old_spans {
        while li < additions.len() && additions[li].0.end <= outer.start {
            merged.push(additions[li].clone());
            li += 1;
        }
        let mut cursor = outer.start;
        while li < additions.len() && additions[li].0.start < outer.end {
            let (lr, lk) = &additions[li];
            if cursor < lr.start {
                merged.push((cursor..lr.start, kind));
            }
            merged.push((lr.clone(), *lk));
            cursor = lr.end;
            li += 1;
        }
        if cursor < outer.end {
            merged.push((cursor..outer.end, kind));
        }
    }
    merged.extend_from_slice(&additions[li..]);
    styled.spans = merged;
}

/// Links `range` to `url` unless a link is there already. Inside a code span only when
/// `in_code` (paths are named in code spans); a span around it is split around the link.
fn mark(styled: &mut Styled, range: Range<usize>, url: String, in_code: bool) {
    if range.is_empty() || styled.links.iter().any(|(r, _)| r.start < range.end && range.start < r.end) {
        return;
    }
    let overlapping: Vec<usize> =
        styled.spans.iter().enumerate().filter(|(_, (r, _))| r.start < range.end && range.start < r.end).map(|(n, _)| n).collect();
    let span = match overlapping.as_slice() {
        [] => Span::Link,
        [n] => {
            let (outer, kind) = styled.spans[*n].clone();
            if outer.start > range.start || outer.end < range.end || matches!(kind, Span::Link | Span::CodeLink) {
                return;
            }
            if kind == Span::Code && !in_code {
                return;
            }
            styled.spans.remove(*n);
            if outer.start < range.start {
                styled.spans.push((outer.start..range.start, kind));
            }
            if range.end < outer.end {
                styled.spans.push((range.end..outer.end, kind));
            }
            if kind == Span::Code { Span::CodeLink } else { Span::Link }
        }
        _ => return,
    };
    styled.spans.push((range.clone(), span));
    styled.spans.sort_by_key(|(r, _)| r.start);
    styled.links.push((range, url));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::parse;

    fn linker() -> Linker {
        let files: Vec<String> = ["src/main.rs", "src/ui/rows.rs", "README.md", "a/lib.rs", "b/lib.rs"].iter().map(|s| s.to_string()).collect();
        Linker::new("/work/proj", vec![Repo { host: "github.com".into(), path: "acme/api".into(), gitlab: false }], &[], &files)
    }

    fn links(source: &str) -> Vec<(String, String)> {
        let mut md = parse(source);
        linker().link_markdown(&mut md);
        let mut out = vec![];
        for block in &md.blocks {
            if let MdBlock::Paragraph(s) = block {
                for (r, url) in &s.links {
                    out.push((s.text[r.clone()].to_string(), url.clone()));
                }
            }
        }
        out
    }

    #[test]
    fn issues_link_to_the_repo() {
        assert_eq!(links("Fixed in #12."), vec![("#12".into(), "https://github.com/acme/api/issues/12".into())]);
        assert_eq!(links("See other/repo#7"), vec![("other/repo#7".into(), "https://github.com/other/repo/issues/7".into())]);
        assert_eq!(links("api#3"), vec![("api#3".into(), "https://github.com/acme/api/issues/3".into())]);
        assert!(links("Done!1 and web#4 and `#5` and a#b and x&#12;").is_empty());
    }

    #[test]
    fn gitlab_merge_requests() {
        let l = Linker::new("/w", vec![Repo { host: "gitlab.com".into(), path: "g/p".into(), gitlab: true }], &[], &[]);
        let mut s = Styled { text: "see !4 and #5".into(), ..Default::default() };
        l.link(&mut s);
        let urls: Vec<&str> = s.links.iter().map(|(_, u)| u.as_str()).collect();
        assert_eq!(urls, ["https://gitlab.com/g/p/-/merge_requests/4", "https://gitlab.com/g/p/-/issues/5"]);
    }

    fn urls_of(l: &Linker, text: &str) -> Vec<(String, String)> {
        let mut s = Styled { text: text.into(), ..Default::default() };
        l.link(&mut s);
        s.links.iter().map(|(r, u)| (s.text[r.clone()].to_string(), u.clone())).collect()
    }

    #[test]
    fn bare_numbers_in_a_workspace_of_several_repos() {
        let repos = vec![
            Repo { host: "github.com".into(), path: "acme/workspace".into(), gitlab: false },
            Repo { host: "github.com".into(), path: "acme/api".into(), gitlab: false },
            Repo { host: "github.com".into(), path: "acme/web".into(), gitlab: false },
        ];
        let l = Linker::new("/w", repos.clone(), &[], &[]);
        // Could be any of them: not a link.
        assert!(urls_of(&l, "Opened #12 and !3").is_empty());
        // Named: linked to the one it names.
        assert_eq!(urls_of(&l, "web#4"), vec![("web#4".into(), "https://github.com/acme/web/issues/4".into())]);
        assert_eq!(urls_of(&l, "Acme/API#5"), vec![("Acme/API#5".into(), "https://github.com/acme/api/issues/5".into())]);
        // A PR the thread made: its bare number is that PR.
        let l = Linker::new("/w", repos, &["https://github.com/acme/web/pull/12".into()], &[]);
        assert_eq!(urls_of(&l, "Opened #12, see #13"), vec![("#12".into(), "https://github.com/acme/web/pull/12".into())]);
    }

    #[test]
    fn gitlab_subgroups() {
        let repos = vec![
            Repo { host: "gitlab.acme.io".into(), path: "team/backend/api".into(), gitlab: true },
            Repo { host: "gitlab.acme.io".into(), path: "team/frontend/web".into(), gitlab: true },
        ];
        let l = Linker::new("/w", repos, &["https://gitlab.acme.io/team/frontend/web/-/merge_requests/9".into()], &[]);
        assert_eq!(
            urls_of(&l, "team/backend/api!7, api#2, !9, !10, other/group/x!1"),
            vec![
                ("team/backend/api!7".into(), "https://gitlab.acme.io/team/backend/api/-/merge_requests/7".into()),
                ("api#2".into(), "https://gitlab.acme.io/team/backend/api/-/issues/2".into()),
                ("!9".into(), "https://gitlab.acme.io/team/frontend/web/-/merge_requests/9".into()),
                ("other/group/x!1".into(), "https://gitlab.acme.io/other/group/x/-/merge_requests/1".into()),
            ]
        );
        // No repo known: a bare number is plain text, and a deep path isn't GitHub's.
        let none = Linker::new("/w", vec![], &[], &[]);
        assert!(urls_of(&none, "#3 and a/b/c#4").is_empty());
        assert_eq!(urls_of(&none, "o/r#4")[0].1, "https://github.com/o/r/issues/4");
    }

    #[test]
    fn files_with_lines() {
        let found = links("Look at src/main.rs:12, rows.rs:3-9, `src/ui/rows.rs#L5-L7` and README.md.");
        assert_eq!(
            found,
            vec![
                ("src/main.rs:12".into(), "/work/proj/src/main.rs:12".into()),
                ("rows.rs:3-9".into(), "/work/proj/src/ui/rows.rs:3-9".into()),
                ("src/ui/rows.rs#L5-L7".into(), "/work/proj/src/ui/rows.rs:5-7".into()),
                ("README.md".into(), "/work/proj/README.md".into()),
            ]
        );
        // Ambiguous, outside the folder, or not a file: no link.
        assert!(links("lib.rs, /etc/hosts, other.rs, ../src/main.rs").is_empty());
        assert_eq!(links("/work/proj/a/lib.rs")[0].1, "/work/proj/a/lib.rs");
    }

    #[test]
    fn urls_and_existing_links() {
        let found = links("Open http://localhost:3000/app. or [docs](https://x.dev) #2");
        assert_eq!(found[0], ("docs".into(), "https://x.dev".into()));
        assert!(found.contains(&("http://localhost:3000/app".into(), "http://localhost:3000/app".into())));
        assert!(found.contains(&("#2".into(), "https://github.com/acme/api/issues/2".into())));
    }

    #[test]
    fn spans_stay_sorted_and_apart() {
        let mut md = parse("**see src/main.rs now** and `src/main.rs:4` too");
        linker().link_markdown(&mut md);
        let MdBlock::Paragraph(s) = &md.blocks[0] else { panic!() };
        for w in s.spans.windows(2) {
            assert!(w[0].0.end <= w[1].0.start, "{:?}", s.spans);
        }
        assert!(s.spans.iter().any(|(_, k)| *k == Span::CodeLink));
        assert_eq!(s.links.len(), 2);
    }

    #[test]
    fn multiple_links_split_single_enclosing_span_in_priority_order() {
        let mut md = parse("**check https://x.dev/src/main.rs then #12 and src/main.rs and README.md end**");
        linker().link_markdown(&mut md);
        let MdBlock::Paragraph(s) = &md.blocks[0] else { panic!() };
        for w in s.spans.windows(2) {
            assert!(w[0].0.end <= w[1].0.start, "overlapping spans: {:?}", s.spans);
        }
        // URL wins over the embedded `src/main.rs` path; issue + two file refs also linked inside bold.
        let labels: Vec<&str> = s.links.iter().map(|(r, _)| &s.text[r.clone()]).collect();
        assert_eq!(labels, ["https://x.dev/src/main.rs", "#12", "src/main.rs", "README.md"]);
        // Surrounding bold pieces remain Bold.
        assert_eq!(s.spans[0].1, Span::Bold);
        assert_eq!(s.spans.last().unwrap().1, Span::Bold);
    }
}
