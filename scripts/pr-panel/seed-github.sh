#!/bin/zsh
# Real PRs for the right sidebar's PRs tab, in the test repo mdovhopo/yourharness-test-prs (only
# there): every branch it makes starts with `yhpr/`. Idempotent: what's there already is kept.
#
#   scripts/pr-panel/seed-github.sh [clone dir]           seed (clones the repo first if needed)
#   scripts/pr-panel/seed-github.sh --clean [clone dir]   close every open yhpr/ PR, delete every
#                                                         yhpr/ branch (remote and local), unstack
#   scripts/pr-panel/seed-github.sh --links [clone dir]   print links.json for fixtures.py seed
#
# Seeds, oldest first (the workspace's query asks for the newest PRs first, so the stack and
# the branch stacks are the oldest, as a thread's work often is):
#   - a `gh stack` of 26 layers, submitted, its bottom 3 merged
#   - branch stacks: a chain of 4, and a fork (two PRs on one branch, one of them 2 high)
#   - 3 merged and 3 closed PRs
#   - 80 unrelated open PRs: drafts, long titles, long branch names, failing/pending/passing
#     statuses on some
#   - an unsubmitted `gh stack` of 3 in the clone (never pushed)
# Paced for GitHub's secondary rate limit: 1.5 s between PRs; backs off on abuse/403/429.
# Default clone: test-harness-root/prs-real/repo.
set -euo pipefail
HERE=${0:A:h}
ROOT=${HERE:h:h}
REPO=mdovhopo/yourharness-test-prs
MODE=seed
case ${1:-} in --clean) MODE=clean; shift ;; --links) MODE=links; shift ;; esac
DEFAULT_DIR="$ROOT/test-harness-root/prs-real/repo"
DIR=${1:-$DEFAULT_DIR}
DIR=${DIR:A}
export GH_PROMPT_DISABLED=1 GIT_TERMINAL_PROMPT=0
PAUSE=${PAUSE:-1.5}
BIG=26 UNRELATED=${UNRELATED:-80}

log() { print -r -- "[seed $(date +%H:%M:%S)] $*" >&2 }

# A gh call, again after a pause when GitHub says too many too fast.
ghr() {
    local wait=20 out
    for attempt in {1..6}; do
        if out=$(gh "$@" 2>&1); then print -r -- "$out"; return 0; fi
        # The PR is there already (made before the last --clean's mark): seeded. Its URL may
        # hold a 403 or 429 that's no rate limit.
        if [[ $out == *"already exists"* ]]; then log "kept: ${out%%$'\n'*}"; return 0; fi
        if [[ $out == *(secondary rate|abuse|rate limit|403|429|too quickly|was submitted too)* ]]; then
            log "rate limited ($attempt): ${out%%$'\n'*}; waiting ${wait}s"
            sleep $wait; wait=$(( wait * 2 ))
        else
            print -r -- "$out" >&2; return 1
        fi
    done
    return 1
}

if [[ ! -d $DIR/.git ]]; then
    mkdir -p "${DIR:h}"
    gh repo clone "$REPO" "$DIR" -- -q
fi
cd "$DIR"
[[ $(git remote get-url origin) == *yourharness-test-prs* ]] || { log "not the test repo"; exit 1 }
git fetch -q --prune origin
git checkout -q main 2>/dev/null || git checkout -q -b main origin/main
git reset -q --hard origin/main

# Every PR of the repo; `pulls` those made since the last --clean (`.git/yhpr-since`), so a
# seeding after one doesn't take the PRs it closed, on the same branch names, for its own.
all_pulls() { gh pr list -R $REPO --state all --limit 1000 --json number,headRefName,state,url,createdAt }
pulls() {
    all_pulls | python3 -I -c 'import json,sys; print(json.dumps([p for p in json.load(sys.stdin) if p["createdAt"] >= sys.argv[1]]))' "$(cat .git/yhpr-since 2>/dev/null || true)"
}

if [[ $MODE == links ]]; then
    pulls | python3 -I -c '
import json, sys
ps = [p for p in json.load(sys.stdin) if p["headRefName"].startswith("yhpr/")]
print(json.dumps({"worked": [p["url"] for p in sorted(ps, key=lambda p: p["number"])], "mentioned": [], "branch": "yhpr/big/26", "local": None}, indent=1))'
    exit 0
fi

if [[ $MODE == clean ]]; then
    # Unstack GitHub's stacks of yhpr/ PRs first: a stacked PR may not close on its own.
    for n in $(gh api graphql -f query='query { repository(owner: "mdovhopo", name: "yourharness-test-prs") { pullRequests(states: OPEN, first: 100, orderBy: {field: CREATED_AT, direction: DESC}) { nodes { headRefName stack { number } } } } }' \
            --jq '.data.repository.pullRequests.nodes[] | select(.headRefName | startswith("yhpr/")) | .stack.number // empty' | sort -u); do
        log "unstack #$n"; gh stack unstack "$n" >/dev/null 2>&1 || log "unstack #$n failed (closing anyway)"
    done
    for n in $(all_pulls | python3 -I -c 'import json,sys; [print(p["number"]) for p in json.load(sys.stdin) if p["state"]=="OPEN" and p["headRefName"].startswith("yhpr/")]'); do
        log "close #$n"; ghr pr close "$n" -R $REPO >/dev/null; sleep 0.5
    done
    branches=(${(f)"$(git ls-remote --heads origin 'refs/heads/yhpr/*' | awk '{sub("refs/heads/","",$2); print $2}')"})
    branches=(${branches:#})
    while (( ${#branches} )); do
        chunk=(${branches[1,40]}); branches=(${branches[41,-1]})
        log "delete ${#chunk} remote branches"; git push -q origin --delete $chunk
    done
    gh stack unstack --local >/dev/null 2>&1 || true
    git checkout -q main   # unstacking may leave a yhpr/ branch checked out, which -D refuses
    for b in $(git for-each-ref --format='%(refname:short)' 'refs/heads/yhpr/'); do git branch -q -D "$b"; done
    rm -f .git/gh-stack
    date -u +%Y-%m-%dT%H:%M:%SZ > .git/yhpr-since
    log "clean: $(all_pulls | python3 -I -c 'import json,sys; ps=json.load(sys.stdin); print(sum(p["state"]=="OPEN" for p in ps), "open PRs left,", sum(p["state"]=="OPEN" and p["headRefName"].startswith("yhpr/") for p in ps), "of them yhpr/")')"
    exit 0
fi

KNOWN=$(pulls)
REMOTE=$(git ls-remote --heads origin 'refs/heads/yhpr/*' | awk '{sub("refs/heads/","",$2); print $2}')
has_pr() { print -r -- "$KNOWN" | python3 -I -c 'import json,sys; sys.exit(0 if any(p["headRefName"]==sys.argv[1] for p in json.load(sys.stdin)) else 1)' "$1" }
pr_number() { print -r -- "$KNOWN" | python3 -I -c 'import json,sys; [print(p["number"]) for p in json.load(sys.stdin) if p["headRefName"]==sys.argv[1]][:1]' "$1" }
on_remote() { print -r -- "$REMOTE" | grep -qx -- "$1" }

# A branch with one commit of its own on `base` (made locally unless it's on GitHub already).
branch() {
    local name=$1 base=$2
    if git show-ref -q --verify "refs/heads/$name"; then return; fi
    if on_remote "$name"; then git branch -q "$name" "origin/$name"; return; fi
    git checkout -q -B "$name" "$base"
    mkdir -p yhpr
    # The round in it too: an earlier round's merges left the same file on main.
    print -r -- "$name (seeded after ${$(cat .git/yhpr-since 2>/dev/null):-the start})" > "yhpr/${name//\//_}.md"
    git add "yhpr/${name//\//_}.md"
    git -c commit.gpgsign=false commit -q -m "Add yhpr/${name//\//_}.md"
    git checkout -q main
}
push() {
    local todo=()
    for b in "$@"; do on_remote "$b" || todo+=("$b"); done
    while (( ${#todo} )); do
        chunk=(${todo[1,30]}); todo=(${todo[31,-1]})
        log "push ${#chunk} branches"; git push -q origin $chunk
    done
}
pr() {
    local head=$1 base=$2 title=$3; shift 3
    if has_pr "$head"; then return; fi
    log "PR $head → $base"
    ghr pr create -R $REPO --head "$head" --base "$base" --title "$title" --body "Seeded by scripts/pr-panel/seed-github.sh for the PRs tab's tests." "$@" >/dev/null
    sleep $PAUSE
}

# 1. GitHub's stack of 26, bottom 3 merged.
big=()
prev=main
for i in $(seq -w 1 $BIG); do branch yhpr/big/$i $prev; big+=(yhpr/big/$i); prev=yhpr/big/$i; done
if ! has_pr yhpr/big/01; then
    push $big
    [[ -f .git/gh-stack ]] && grep -q yhpr/big/01 .git/gh-stack || gh stack init --base main $big >/dev/null
    git checkout -q yhpr/big/$BIG
    for attempt in {1..4}; do
        log "gh stack submit (attempt $attempt)"
        if gh stack submit --auto --open 2>&1 | tail -3; then break; fi
        sleep $(( attempt * 30 ))
    done
    git checkout -q main
    KNOWN=$(pulls)
fi
first=$(print -r -- "$KNOWN" | python3 -I -c 'import json,sys; [print(p["state"]) for p in json.load(sys.stdin) if p["headRefName"]=="yhpr/big/01"][:1]')
if [[ $first == OPEN ]]; then
    third=$(pr_number yhpr/big/03)
    log "merge the stack up to #$third"
    gh stack merge "$third" --squash --yes 2>&1 | tail -3 || log "stack merge failed"
    git fetch -q origin
fi

# 2. Branch stacks: a chain of 4 and a fork.
branch yhpr/chain/1 main; branch yhpr/chain/2 yhpr/chain/1; branch yhpr/chain/3 yhpr/chain/2; branch yhpr/chain/4 yhpr/chain/3
branch yhpr/fork/base main; branch yhpr/fork/left yhpr/fork/base; branch yhpr/fork/right yhpr/fork/base; branch yhpr/fork/left-2 yhpr/fork/left
push yhpr/chain/{1,2,3,4} yhpr/fork/{base,left,right,left-2}
pr yhpr/chain/1 main "Chain 1: parser"
pr yhpr/chain/2 yhpr/chain/1 "Chain 2: checker"
pr yhpr/chain/3 yhpr/chain/2 "Chain 3: emitter"
pr yhpr/chain/4 yhpr/chain/3 "Chain 4: wiring" --draft
pr yhpr/fork/base main "Fork base: shared model"
pr yhpr/fork/left yhpr/fork/base "Fork left: REST endpoints"
pr yhpr/fork/right yhpr/fork/base "Fork right: GraphQL endpoints"
pr yhpr/fork/left-2 yhpr/fork/left "Fork left 2: REST pagination"

# 3. Merged and closed.
for i in 1 2 3; do branch yhpr/merged/$i main; branch yhpr/closed/$i main; done
push yhpr/merged/{1,2,3} yhpr/closed/{1,2,3}
for i in 1 2 3; do
    if ! has_pr yhpr/merged/$i; then pr yhpr/merged/$i main "Merged $i: small fix"; ghr pr merge yhpr/merged/$i -R $REPO --squash >/dev/null; sleep $PAUSE; fi
    if ! has_pr yhpr/closed/$i; then pr yhpr/closed/$i main "Closed $i: abandoned idea"; ghr pr close yhpr/closed/$i -R $REPO >/dev/null; sleep $PAUSE; fi
done

# 4. Unrelated open PRs.
words=(login billing search cache sync export import onboarding settings theme upload webhooks metrics audit queue retry session invite profile avatar)
unrelated=()
for i in $(seq -w 1 $UNRELATED); do
    w=${words[$(( (10#$i - 1) % ${#words} + 1 ))]}
    if (( 10#$i % 9 == 0 )); then
        name=yhpr/u/$i-$w-refactor-the-whole-thing-so-that-it-handles-every-edge-case-we-found-in-production-last-quarter
    else
        name=yhpr/u/$i-$w
    fi
    branch $name main; unrelated+=($name)
done
push $unrelated
for name in $unrelated; do
    i=${${name#yhpr/u/}%%-*}; w=${${name#yhpr/u/$i-}%%-*}
    title="Improve $w ($i)"
    (( 10#$i % 7 == 0 )) && title="Rework $w so that its handling of retries, timeouts, partial failures and very long inputs matches what the API documents — and add tests for each case ($i)"
    flags=()
    (( 10#$i % 5 == 0 )) && flags=(--draft)
    pr $name main "$title" $flags
done

# Statuses on a few: failing, pending, passing (commit statuses, no workflow needed).
states=(failure pending success)
for name in $unrelated[1,12]; do
    i=${${name#yhpr/u/}%%-*}
    state=${states[$(( 10#$i % 3 + 1 ))]}
    sha=$(git rev-parse "$name")
    gh api -X POST repos/$REPO/statuses/$sha -f state=$state -f context=yhpr/ci -f description="seeded $state" >/dev/null 2>&1 || true
done

# 5. An unsubmitted gh stack in the clone.
branch yhpr/local/1 main; branch yhpr/local/2 yhpr/local/1; branch yhpr/local/3 yhpr/local/2
grep -q yhpr/local/1 .git/gh-stack 2>/dev/null || gh stack init --base main yhpr/local/{1,2,3} >/dev/null
git checkout -q main

KNOWN=$(pulls)
log "done: $(print -r -- "$KNOWN" | python3 -I -c 'import json,sys; ps=[p for p in json.load(sys.stdin) if p["headRefName"].startswith("yhpr/")]; from collections import Counter; print(len(ps), "yhpr/ PRs", dict(Counter(p["state"] for p in ps)))')"
