# `fake-gh`: Offline Fake GitHub CLI for YourHarness

`scripts/pr-panel/fake-gh/gh` is a self-contained, zero-network fake `gh` binary (Python 3 `-I`, stdlib only) for testing YourHarness's PRs side panel, project page, and server PR endpoints end to end without touching GitHub or real credentials.

## Quick start

1. Generate one or all scenarios:

```sh
# One scenario to a file
scripts/pr-panel/fake-gh/make-scenario.py mixed -o /tmp/mixed.json

# Or all scenarios into a folder (few, many, stack30, forks, mixed)
scripts/pr-panel/fake-gh/make-scenario.py --all /tmp/fake-gh-scenarios
```

2. Put `scripts/pr-panel/fake-gh` first on `YH_PATH` and point `FAKE_GH_SCENARIO` at your scenario file when launching a **development** test build (never the user's real data folder):

```sh
open -g -n \
  --env YH_BACKGROUND=1 \
  --env "YH_DATA_DIR=/tmp/yh-scratch-data" \
  --env "YH_PATH=$PWD/scripts/pr-panel/fake-gh:$PATH" \
  --env "FAKE_GH_SCENARIO=/tmp/fake-gh-scenarios/mixed.json" \
  --env "FAKE_GH_LOG=/tmp/fake-gh.log.jsonl" \
  --env YH_NOTIFICATIONS=log \
  --env YH_AUTOMATIONS=0 \
  --env YH_INSPECTOR_PANEL=prs \
  --env YH_PR_PANEL_LOG=1 \
  --stderr /tmp/yh-prs.log \
  "/path/to/test/YourHarness Next.app"
```

Every `gh` invocation is appended to `FAKE_GH_LOG` (when set) as one file-locked JSONL record:

```json
{"ts":"2026-12-12T00:35:00Z","pid":12345,"cwd":"/tmp/repo","args":["pr","view","..."],"exit":0}
```

## Scenarios (`make-scenario.py`)

| Scenario | Contents |
|---|---|
| `few` | 3 unrelated open PRs in `github.com/acme/api` (approved+auto-merge, draft+pending, review-requested+failing). |
| `many` | 200 unrelated open PRs split across 3 repos (`acme/api`, `acme/web`, `acme/infra`) with long titles (90–140 chars) and long branch names (70–100 chars). |
| `stack30` | One GitHub stack (`#42`) of 30 layers in `acme/api`: layers 1–5 `merged`, layers 6–30 `open` (layer 6 retargeted onto `main`), varied review/checks/draft/merge states. |
| `forks` | 3 branch-inferred forked stacks (`stack: null`) across 3 repos (29 open PRs total): a 15-PR nested fork stack with 4 lanes in `acme/api`, a 9-PR 3-way sibling fork stack in `acme/web`, and a 5-PR 2-lane stack with long branch names in `acme/infra`. |
| `mixed` | All of the above (`few` + `many` + `stack30` + `forks`) plus 40 merged/closed PRs (28 merged, 12 closed) and 20 mentioned PRs across `acme/api`, `acme/web`, `acme/infra`, and `acme/docs` (322 PRs total). |

Options:
- `make-scenario.py <name> [-o file.json] [--viewer <login>] [--mock-list]`
- `make-scenario.py --all <dir> [--viewer <login>]`
- `make-scenario.py --list`

### Scenario format

The scenario file is a JSON object with `viewer`, `loggedIn`, `stackExtensionInstalled`, `repos`, `unreachableRepos`, `pulls`, and optional `issues` / `localStacks` / `stackErrorCode`. Each entry in `pulls` mirrors the `YH_MOCK_PULLS` list format in `crates/yh-core/src/forge.rs` (`repo`, `number`, `title`, `head`, `base`, `draft`, `review`, `checks`, `state`, `author`, `mine`, `reviewRequested`, `mergeStatus`, `autoMerge`, `mergeQueue`, `ageMinutes`, `stack`), plus optional detail fields (`body`, `createdAt`, `updatedAt`, `mergedAt`, `labels`, `additions`, `deletions`, `changedFiles`, `commits`, `comments`, `reviews`, `codeComments`, `files`).

`fake-gh` also directly accepts bare `YH_MOCK_PULLS` list files (JSON array) or URL-keyed objects (`{"https://github.com/o/r/pull/1": {...}}`).

### Environment overrides

| Variable | Effect |
|---|---|
| `FAKE_GH_SCENARIO` | Path to the scenario JSON file (required for all commands except `--version`). |
| `FAKE_GH_LOG` | Optional path to append one JSONL entry per call. |
| `FAKE_GH_NO_STACK_EXT=1` | Simulate `gh-stack` not being installed (`gh extension list` omits it; `gh stack …` exits 1 with `unknown command "stack" for "gh"`). |
| `FAKE_GH_STACK_ERROR_CODE=<n>` | Make `gh stack …` fail with exit code `<n>` (to test `describe_stack_failure` codes 2–9). |

## Supported `gh` calls

Every `gh` invocation in `crates/` is covered:

| Command & arguments | Caller in `crates/` | Response format |
|---|---|---|
| `gh --version` | `yh-core/src/agents.rs` (`probe`, Settings → Agents) | `gh version 2.65.0 (...) (fake-gh)` (works without `FAKE_GH_SCENARIO`). |
| `gh api graphql -f query=<open PRs batch> [--hostname <host>]` | `yh-core/src/github.rs` (`GitHubClient::fetch`) | `{"data":{"viewer":{"login":...},"r0":{"pullRequests":{"nodes":[...]}},...}}`; supports `states`, `first`, `after`, `orderBy`, `pageInfo`, `totalCount`, `stack`/`stackEntry`, and partial `NOT_FOUND` errors (exit 1 + JSON on stdout). |
| `gh api graphql -f query=<links batch> [--hostname <host>]` | `yh-core/src/github.rs` (`GitHubClient::fetch_links`) | `{"data":{"viewer":{"login":...},"p0":{"pullRequest":{...}},...}}` across open/merged/closed states with `mergedAt`, `isInMergeQueue`, `autoMergeRequest`, `stack`/`stackEntry`. |
| `gh pr view <url> --json <fields>` | `yh-core/src/forge.rs` (`look_up`), `yh-server/src/pulls.rs` (`github_detail`) | Filtered JSON object matching real `gh pr view` (notably `statusCheckRollup` as an **array** of `CheckRun`/`StatusContext` objects). |
| `gh pr view <branch> --json url` | `yh-app/src/state/pulls.rs` (`branch_pull`) | Resolves repo from cwd's `.git/config` (worktrees supported) or scenario fallback; returns `{"url":"..."}`. |
| `gh pr merge <url> --squash\|--merge\|--rebase [--auto]` | `yh-server/src/pulls.rs` (`merge`) | Validates PR exists and prints confirmation (read-only; does not mutate the scenario file). |
| `gh repo view <repo> --json squashMergeAllowed,mergeCommitAllowed,rebaseMergeAllowed,viewerDefaultMergeMethod` | `yh-server/src/pulls.rs` (`github_detail`) | Per-repo merge settings from `scenario["repos"]` (or defaults). |
| `gh api repos/<owner>/<repo>/pulls/<n>/comments?per_page=100 [--hostname <host>]` | `yh-server/src/pulls.rs` (`github_detail`) | Paginated JSON array of code review comments (`user`, `body`, `created_at`, `path`, `line`, `html_url`). |
| `gh api repos/<owner>/<repo>/pulls/<n>/files?per_page=100&page=<p> [--hostname <host>]` | `yh-server/src/pulls.rs` (`files`) | Paginated JSON array of changed files (`filename`, `previous_filename`, `status`, `additions`, `deletions`, `patch`). |
| `gh api repos/<owner>/<repo>/issues/<n>` | `yh-core/src/titles.rs` (`linked_context`) | Issue/PR REST object (`number`, `title`, `body`, `state`, `html_url`, `user`). |
| `gh extension list` | `yh-core/src/github.rs` (`GitHubStacks::is_installed`) | Prints `gh stack\tgithub/gh-stack\tv0.1.0` when enabled. |
| `gh extension install github/gh-stack` | `yh-core/src/github.rs` (`GitHubStacks::install`) | Prints confirmation, exit 0. |
| `gh stack merge\|submit\|init\|add\|link\|sync\|view` | `yh-core/src/github.rs` (`GitHubStacks::*`) | No-op stubs returning exit 0 (or configured `stackErrorCode`); `gh stack view --json` returns scenario stacks. |
| `gh auth status [--hostname <host>]` | *(convenience; app reads `viewer { login }` instead)* | Logged-in status or exit 1 when `loggedIn: false`. |
| `gh pr list [-R ...] [-s ...] [-H ...] [-B ...] [-L ...] [--json ...]` | *(convenience)* | Filtered PR list in JSON or TSV. |

Any unknown command, subcommand, flag, JSON field, or REST endpoint exits non-zero with a `gh`-like message on stderr.

### Limitations / non-CLI state

- **Unsubmitted local stacks (`.git/gh-stack`)**: `yh-core`'s `LocalStack::read` reads `.git/gh-stack` directly from the repository's git directory rather than invoking `gh`. Test harnesses that need unsubmitted stacks must write `.git/gh-stack` in their scratch repo.
- **`gh stack` & `gh pr merge` mutations**: Write commands (`gh pr merge`, `gh stack merge/submit/init/add/link/sync`) succeed and are logged to `FAKE_GH_LOG`, but do not mutate git repositories or the scenario JSON file so repeated runs stay deterministic.
- **`glab`**: GitLab calls use `glab`, not `gh`, and are out of scope for `fake-gh`.

## Running the tests

```sh
scripts/pr-panel/fake-gh/test.sh
```
