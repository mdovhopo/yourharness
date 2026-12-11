#!/usr/bin/env bash
# Rust-free end-to-end tests for scripts/pr-panel/fake-gh/gh and make-scenario.py.
# Exercises every `gh` command YourHarness calls against all 5 scenarios plus
# edge cases (pagination, unreachable repos, branch lookup, logging, unknown commands).
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
GH="$HERE/gh"
GEN="$HERE/make-scenario.py"

TMP="$(mktemp -d "${TMPDIR:-/tmp}/fake-gh-test.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

SCENARIOS_DIR="$TMP/scenarios"
LOG_FILE="$TMP/gh.log.jsonl"
export FAKE_GH_LOG="$LOG_FILE"

pass() { printf '  PASS %s\n' "$1"; }
fail() { printf '  FAIL %s\n' "$1" >&2; exit 1; }

assert_exit() {
    local expected="$1"
    shift
    local rc=0
    "$@" >/dev/null 2>"$TMP/err.txt" || rc=$?
    if [[ "$rc" -ne "$expected" ]]; then
        printf '  FAIL expected exit %s, got %s for: %s\n' "$expected" "$rc" "$*" >&2
        cat "$TMP/err.txt" >&2
        exit 1
    fi
}

echo "== 1. Generate all scenarios"
"$GEN" --all "$SCENARIOS_DIR"
python3 -I - "$SCENARIOS_DIR" <<'PY'
import json, os, sys

d = sys.argv[1]
expected = {
    "few": {"total": 3, "open": 3},
    "many": {"total": 200, "open": 200},
    "stack30": {"total": 30, "open": 25, "merged": 5},
    "forks": {"total": 29, "open": 29},
    "mixed": {"total": 3 + 200 + 30 + 29 + 40 + 20},
}
for name, checks in expected.items():
    p = os.path.join(d, f"{name}.json")
    assert os.path.isfile(p), f"missing {p}"
    data = json.load(open(p, "r", encoding="utf-8"))
    pulls = data["pulls"]
    assert len(pulls) == checks["total"], f"{name}: got {len(pulls)} != {checks['total']}"
    if "open" in checks:
        open_n = sum(1 for x in pulls if x["state"] == "open")
        assert open_n == checks["open"], f"{name}: open {open_n} != {checks['open']}"
    if "merged" in checks:
        m_n = sum(1 for x in pulls if x["state"] == "merged")
        assert m_n == checks["merged"], f"{name}: merged {m_n} != {checks['merged']}"
    # Ensure no duplicate (repo, number)
    seen = set()
    for x in pulls:
        key = (x["repo"].lower(), x["number"])
        assert key not in seen, f"{name}: duplicate PR {key}"
        seen.add(key)

# Check specific properties
many = json.load(open(os.path.join(d, "many.json")))["pulls"]
repos = {x["repo"] for x in many}
assert len(repos) == 3, f"many: expected 3 repos, got {repos}"
assert all(len(x["title"]) >= 80 for x in many), "many: titles should be long"
assert all(len(x["head"]) >= 65 for x in many), "many: branch names should be long"

stack30 = json.load(open(os.path.join(d, "stack30.json")))["pulls"]
assert [x["stack"]["position"] for x in stack30] == list(range(1, 31))
assert all(x["stack"]["number"] == 42 and x["stack"]["size"] == 30 for x in stack30)

mixed = json.load(open(os.path.join(d, "mixed.json")))["pulls"]
mentioned = [x for x in mixed if x.get("mentioned")]
assert len(mentioned) == 20, f"mixed: mentioned {len(mentioned)} != 20"
finished_non_stack = [x for x in mixed if x["state"] in ("merged", "closed") and not x.get("stack") and not x.get("mentioned")]
assert len(finished_non_stack) == 40, f"mixed: finished {len(finished_non_stack)} != 40"
PY
pass "all 5 scenarios generated and validated"

echo "== 2. Version probe without FAKE_GH_SCENARIO"
ver="$(unset FAKE_GH_SCENARIO; "$GH" --version)"
[[ "$ver" == gh\ version\ * ]] || fail "unexpected --version: $ver"
pass "gh --version works without FAKE_GH_SCENARIO"

FORGE_FIELDS="number,title,url,author,isDraft,headRefName,baseRefName,updatedAt,reviewDecision,statusCheckRollup,state,mergeStateStatus,autoMergeRequest"
DETAIL_FIELDS="number,title,url,state,isDraft,author,body,headRefName,baseRefName,additions,deletions,changedFiles,commits,createdAt,updatedAt,mergedAt,labels,reviewDecision,mergeStateStatus,autoMergeRequest,statusCheckRollup,comments,reviews"
REPO_FIELDS="squashMergeAllowed,mergeCommitAllowed,rebaseMergeAllowed,viewerDefaultMergeMethod"

echo "== 3. Run app commands across every scenario"
for s in few many stack30 forks mixed; do
    export FAKE_GH_SCENARIO="$SCENARIOS_DIR/$s.json"

    # Extract sample PR URL, repo, number, head branch from scenario
    read -r SAMPLE_URL SAMPLE_REPO SAMPLE_NUM SAMPLE_HEAD <<<"$(python3 -I - "$FAKE_GH_SCENARIO" <<'PY'
import json, sys
data = json.load(open(sys.argv[1]))
pr = next((p for p in data["pulls"] if p.get("files")), data["pulls"][0])
repo = pr["repo"].split("/", 1)[1]
print(f"https://{pr['repo']}/pull/{pr['number']} {repo} {pr['number']} {pr['head']}")
PY
)"
    SAMPLE_OWNER="${SAMPLE_REPO%%/*}"
    SAMPLE_NAME="${SAMPLE_REPO#*/}"

    # (a) Open PRs batch GraphQL query (crates/yh-core/src/github.rs::query)
    GQL_OPEN="query {
  viewer { login }
  r0: repository(owner: \"$SAMPLE_OWNER\", name: \"$SAMPLE_NAME\") {
    pullRequests(states: OPEN, first: 20, orderBy: {field: UPDATED_AT, direction: DESC}) {
      nodes {
        number title url isDraft headRefName baseRefName updatedAt reviewDecision mergeStateStatus
        stack { number size } stackEntry { position }
        author { login }
        reviewRequests(first: 20) { nodes { requestedReviewer { ... on User { login } } } }
        commits(last: 1) { nodes { commit { statusCheckRollup { state } } } }
      }
    }
  }
}"
    out="$("$GH" api graphql -f "query=$GQL_OPEN")"
    python3 -I - "$out" "$s" <<'PY'
import json, sys
v = json.loads(sys.argv[1])
assert "errors" not in v, f"unexpected errors in {sys.argv[2]}: {v}"
assert v["data"]["viewer"]["login"] == "dev-you"
nodes = v["data"]["r0"]["pullRequests"]["nodes"]
assert len(nodes) > 0, f"{sys.argv[2]}: expected >0 open PRs"
assert len(nodes) <= 20
for n in nodes:
    for k in ("number", "title", "url", "isDraft", "headRefName", "baseRefName", "updatedAt", "author", "reviewRequests", "commits"):
        assert k in n, f"missing {k}"
    assert "stack" in n and "stackEntry" in n
    # Ensure commits.nodes[0].commit.statusCheckRollup is dict or None (GraphQL shape)
    rollup = n["commits"]["nodes"][0]["commit"]["statusCheckRollup"]
    assert rollup is None or isinstance(rollup, dict)
PY

    # (b) Specific links GraphQL query (crates/yh-core/src/github.rs::query_links)
    GQL_LINK="query {
  viewer { login }
  p0: repository(owner: \"$SAMPLE_OWNER\", name: \"$SAMPLE_NAME\") {
    pullRequest(number: $SAMPLE_NUM) {
      number title url isDraft headRefName baseRefName updatedAt reviewDecision state
      mergedAt mergeStateStatus isInMergeQueue autoMergeRequest { enabledAt }
      stack { number size } stackEntry { position }
      author { login }
      commits(last: 1) { nodes { commit { statusCheckRollup { state } } } }
    }
  }
}"
    out="$("$GH" api graphql -f "query=$GQL_LINK")"
    python3 -I - "$out" "$SAMPLE_NUM" <<'PY'
import json, sys
v = json.loads(sys.argv[1])
pr = v["data"]["p0"]["pullRequest"]
assert pr["number"] == int(sys.argv[2])
assert pr["state"] in ("OPEN", "MERGED", "CLOSED")
assert "isInMergeQueue" in pr and "autoMergeRequest" in pr
PY

    # (c) gh pr view <url> --json <forge.rs FIELDS>
    out="$("$GH" pr view "$SAMPLE_URL" --json "$FORGE_FIELDS")"
    python3 -I - "$out" "$FORGE_FIELDS" "$SAMPLE_NUM" <<'PY'
import json, sys
v = json.loads(sys.argv[1])
wanted = set(sys.argv[2].split(","))
assert set(v.keys()) == wanted, f"keys mismatch: {set(v.keys()) ^ wanted}"
assert v["number"] == int(sys.argv[3])
assert isinstance(v["statusCheckRollup"], list), "pr view statusCheckRollup must be array"
assert isinstance(v["author"]["login"], str)
PY

    # (d) gh pr view <url> --json <yh-server/src/pulls.rs DETAIL_FIELDS>
    out="$("$GH" pr view "$SAMPLE_URL" --json "$DETAIL_FIELDS")"
    python3 -I - "$out" "$DETAIL_FIELDS" <<'PY'
import json, sys
v = json.loads(sys.argv[1])
wanted = set(sys.argv[2].split(","))
assert set(v.keys()) == wanted, f"detail keys mismatch: {set(v.keys()) ^ wanted}"
assert isinstance(v["commits"], list)
assert isinstance(v["comments"], list)
assert isinstance(v["reviews"], list)
assert isinstance(v["labels"], list)
PY

    # (e) gh pr view <branch> --json url (crates/yh-app/src/state/pulls.rs::branch_pull)
    out="$("$GH" pr view "$SAMPLE_HEAD" --json url)"
    python3 -I - "$out" "$SAMPLE_URL" <<'PY'
import json, sys
v = json.loads(sys.argv[1])
assert v == {"url": sys.argv[2]}, f"got {v}"
PY

    # (f) gh repo view <repo> --json <REPO_FIELDS>
    out="$("$GH" repo view "$SAMPLE_REPO" --json "$REPO_FIELDS")"
    python3 -I - "$out" "$REPO_FIELDS" <<'PY'
import json, sys
v = json.loads(sys.argv[1])
assert set(v.keys()) == set(sys.argv[2].split(","))
assert isinstance(v["squashMergeAllowed"], bool)
assert v["viewerDefaultMergeMethod"] in ("SQUASH", "MERGE", "REBASE")
PY

    # (g) gh api repos/<repo>/pulls/<n>/comments?per_page=100
    out="$("$GH" api "repos/$SAMPLE_REPO/pulls/$SAMPLE_NUM/comments?per_page=100")"
    python3 -I - "$out" <<'PY'
import json, sys
v = json.loads(sys.argv[1])
assert isinstance(v, list)
PY

    # (h) gh api repos/<repo>/pulls/<n>/files?per_page=100&page=1 and page=2
    out="$("$GH" api "repos/$SAMPLE_REPO/pulls/$SAMPLE_NUM/files?per_page=100&page=1")"
    out2="$("$GH" api "repos/$SAMPLE_REPO/pulls/$SAMPLE_NUM/files?per_page=100&page=2")"
    python3 -I - "$out" "$out2" <<'PY'
import json, sys
v1, v2 = json.loads(sys.argv[1]), json.loads(sys.argv[2])
assert isinstance(v1, list) and len(v1) > 0
assert "filename" in v1[0] and "patch" in v1[0]
assert v2 == []
PY

    # (i) gh api repos/<repo>/issues/<n> (crates/yh-core/src/titles.rs::linked_context)
    out="$("$GH" api "repos/$SAMPLE_REPO/issues/$SAMPLE_NUM")"
    python3 -I - "$out" "$SAMPLE_NUM" <<'PY'
import json, sys
v = json.loads(sys.argv[1])
assert v["number"] == int(sys.argv[2])
assert isinstance(v["title"], str) and isinstance(v["body"], str)
PY

    # (j) gh pr merge
    "$GH" pr merge "$SAMPLE_URL" --squash >/dev/null
    "$GH" pr merge "$SAMPLE_URL" --rebase --auto >/dev/null

    # (k) gh pr list
    out="$("$GH" pr list -R "$SAMPLE_REPO" --json number,title,headRefName,state)"
    python3 -I - "$out" <<'PY'
import json, sys
v = json.loads(sys.argv[1])
assert isinstance(v, list) and len(v) > 0
PY

    # (l) gh extension & gh stack commands
    ext="$("$GH" extension list)"
    [[ "$ext" == *gh-stack* ]] || fail "extension list missing gh-stack"
    "$GH" extension install github/gh-stack >/dev/null
    "$GH" stack merge 42 --squash --yes >/dev/null
    "$GH" stack submit --auto --open >/dev/null
    "$GH" stack init --base main branch-a branch-b >/dev/null
    "$GH" stack add branch-c >/dev/null
    "$GH" stack link "$SAMPLE_URL" >/dev/null
    "$GH" stack sync >/dev/null
    sv="$("$GH" stack view --json)"
    python3 -I - "$sv" <<'PY'
import json, sys
v = json.loads(sys.argv[1])
assert "stacks" in v and isinstance(v["stacks"], list)
PY

    # (m) gh auth status
    "$GH" auth status >/dev/null

    pass "scenario '$s' passed all gh commands"
done

echo "== 4. Edge cases: pagination, partial errors, git cwd, mock-list, failures"

# Pagination on `many` (67 PRs in acme/api)
export FAKE_GH_SCENARIO="$SCENARIOS_DIR/many.json"
Q_P1='query { viewer { login } r0: repository(owner: "acme", name: "api") { pullRequests(states: OPEN, first: 50, orderBy: {field: UPDATED_AT, direction: DESC}) { pageInfo { hasNextPage endCursor } totalCount nodes { number } } } }'
p1="$("$GH" api graphql -f "query=$Q_P1")"
CURSOR="$(python3 -I - "$p1" <<'PY'
import json, sys
c = json.loads(sys.argv[1])["data"]["r0"]["pullRequests"]
assert c["totalCount"] == 67
assert len(c["nodes"]) == 50
assert c["pageInfo"]["hasNextPage"] is True
print(c["pageInfo"]["endCursor"])
PY
)"
Q_P2="query { viewer { login } r0: repository(owner: \"acme\", name: \"api\") { pullRequests(states: OPEN, first: 50, after: \"$CURSOR\", orderBy: {field: UPDATED_AT, direction: DESC}) { pageInfo { hasNextPage endCursor } nodes { number } } } }"
p2="$("$GH" api graphql -f "query=$Q_P2")"
python3 -I - "$p2" <<'PY'
import json, sys
c = json.loads(sys.argv[1])["data"]["r0"]["pullRequests"]
assert len(c["nodes"]) == 17
assert c["pageInfo"]["hasNextPage"] is False
PY
pass "GraphQL cursor pagination (50 + 17 = 67)"

# Partial GraphQL error: known repo + missing repo exits 1 AND prints valid JSON
Q_PARTIAL='query { viewer { login } r0: repository(owner: "acme", name: "api") { pullRequests(states: OPEN, first: 5) { nodes { number } } } r1: repository(owner: "acme", name: "gone") { pullRequests(states: OPEN, first: 5) { nodes { number } } } }'
rc=0
partial_out="$("$GH" api graphql -f "query=$Q_PARTIAL")" || rc=$?
[[ "$rc" -eq 1 ]] || fail "expected exit 1 for partial GraphQL error, got $rc"
python3 -I - "$partial_out" <<'PY'
import json, sys
v = json.loads(sys.argv[1])
assert len(v["data"]["r0"]["pullRequests"]["nodes"]) == 5
assert v["data"]["r1"] is None
assert len(v["errors"]) == 1 and v["errors"][0]["type"] == "NOT_FOUND"
PY
pass "GraphQL partial NOT_FOUND error (exit 1 + valid JSON)"

# Non-PR issue lookup
export FAKE_GH_SCENARIO="$SCENARIOS_DIR/few.json"
iss="$("$GH" api repos/acme/api/issues/9001)"
python3 -I - "$iss" <<'PY'
import json, sys
v = json.loads(sys.argv[1])
assert v["number"] == 9001 and "timeout" in v["title"].lower()
PY
pass "REST issue lookup (repos/acme/api/issues/9001)"

# Branch lookup inside a real scratch git repo checkout
REPO_DIR="$TMP/scratch-repo"
mkdir -p "$REPO_DIR"
(
    cd "$REPO_DIR"
    export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
    git init -q -b main
    git remote add origin https://github.com/acme/api.git
    git -c user.name=t -c user.email=t@example.com -c commit.gpgsign=false commit -q --allow-empty -m init
    git checkout -q -b feature/billing-webhook-backoff
    out="$("$GH" pr view feature/billing-webhook-backoff --json url)"
    python3 -I - "$out" <<'PY'
import json, sys
assert json.loads(sys.argv[1]) == {"url": "https://github.com/acme/api/pull/101"}
PY
)
pass "branch lookup from git repo cwd"

# Bare YH_MOCK_PULLS list format compatibility
MOCK_LIST="$TMP/mock-list.json"
"$GEN" few --mock-list -o "$MOCK_LIST"
out="$(FAKE_GH_SCENARIO="$MOCK_LIST" "$GH" pr view https://github.com/acme/api/pull/101 --json number,title)"
python3 -I - "$out" <<'PY'
import json, sys
v = json.loads(sys.argv[1])
assert v["number"] == 101 and "backoff" in v["title"]
PY
pass "bare YH_MOCK_PULLS list format accepted as FAKE_GH_SCENARIO"

# gh-stack missing & error code simulation
assert_exit 1 env FAKE_GH_NO_STACK_EXT=1 "$GH" stack merge 42 --squash --yes
grep -q 'unknown command "stack"' "$TMP/err.txt" || fail "missing stack error text"
assert_exit 3 env FAKE_GH_STACK_ERROR_CODE=3 "$GH" stack sync
pass "gh stack missing / error code simulation"

# Unknown commands, flags, fields, endpoints exit non-zero
assert_exit 1 "$GH" frobnicate
assert_exit 1 "$GH" pr frobnicate
assert_exit 1 "$GH" pr view https://github.com/acme/api/pull/999999 --json url
assert_exit 1 "$GH" pr view https://github.com/acme/api/pull/101 --json bogusField
assert_exit 1 "$GH" repo view acme/nonexistent --json "$REPO_FIELDS"
assert_exit 1 "$GH" api repos/acme/api/unknown/endpoint
assert_exit 1 "$GH" api graphql -f 'query=query { unknownRoot { id } }'
pass "unknown commands, flags, fields, endpoints fail with non-zero exit"

# Verify FAKE_GH_LOG recorded valid JSONL
python3 -I - "$LOG_FILE" <<'PY'
import json, sys
lines = [l for l in open(sys.argv[1], "r", encoding="utf-8") if l.strip()]
assert len(lines) >= 50, f"expected >= 50 logged calls, got {len(lines)}"
for line in lines:
    rec = json.loads(line)
    for k in ("ts", "pid", "cwd", "args", "exit"):
        assert k in rec, f"log missing {k}"
print(f"  PASS FAKE_GH_LOG recorded {len(lines)} valid JSONL entries")
PY

echo "ALL TESTS PASSED"
