#!/bin/zsh
# The right sidebar's PRs tab with any number of PRs: each scenario (scripts/pr-panel/fixtures.py)
# on a test copy, in the background, on a scratch clone of test-harness-root/extreme-small whose
# thread "worked on" the scenario's PRs (served by YH_MOCK_PULLS) in a scratch git repo. Draws
# the window at the top of the list and again after wheeling it to the end, and prints where the
# list stood (`WHEEL … prs a/b`): the end is reached when a equals b.
# Usage: scripts/pr-panel/run.sh <out dir> [scenario…]   (all of them by default)
#   SKIP_BUILD=1       reuse <out dir>/YourHarness Next.app
#   APP=<path.app>     another test copy (never the user's)
#   APPEARANCES="light dark"   WIDTHS="300 560"   (the right sidebar's width)
#   WHEEL=<YH_WHEEL steps>  instead of a short scroll then one to the end (x is the sidebar's middle)
#   A scenario named gh-<name> (gh-mixed, gh-many…) is fake-gh's: its PRs come through the real
#   `gh` code path, scripts/pr-panel/fake-gh/gh first on YH_PATH, instead of YH_MOCK_PULLS.
#   The scenario `real` is real GitHub: the clone scripts/pr-panel/seed-github.sh seeded
#   (REAL_REPO, test-harness-root/prs-real/repo), on the branch at the top of its 26-layer stack,
#   its thread having worked on every yhpr/ PR, looked up by the real `gh` (no mocks). It
#   waits longer before drawing (SNAP_DELAY, DRAFT_DELAY): GitHub answers in seconds.
set -euo pipefail
HERE=${0:A:h}
ROOT=${HERE:h:h}
OUT=${${1:?usage: run.sh <out dir> [scenario…]}:A}
shift
export DEVELOPER_DIR=${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}
mkdir -p "$OUT"
APP=${APP:-$OUT/YourHarness Next.app}
[[ -n ${SKIP_BUILD:-} && -d $APP ]] || APP="$APP" FEATURES=snapshots "$ROOT/scripts/bundle.sh" >/dev/null
BASE=$ROOT/test-harness-root/extreme-small
[[ -f $BASE/harness.sqlite ]] || { print "needs $BASE"; exit 1 }
if (( $# )); then SCENARIOS=($@); else SCENARIOS=(${=$(python3 -I "$HERE/fixtures.py" list)}); fi
APPEARANCES=(${=APPEARANCES:-light dark})
WIDTHS=(${=WIDTHS:-300 560})
W=1400 H=900
for s in $SCENARIOS; do
    if [[ $s == real ]]; then
        repo=${REAL_REPO:-$ROOT/test-harness-root/prs-real/repo}
        mkdir -p "$OUT/$s"
        "$HERE/seed-github.sh" --links "$repo" > "$OUT/$s/links.json"
        branch=$(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1]))["branch"])' "$OUT/$s/links.json")
        git -C "$repo" checkout -q "$branch"
    else
    python3 -I "$HERE/fixtures.py" "$s" "$OUT/$s"
    repo=$OUT/$s/repo
    rm -rf "$repo"; mkdir -p "$repo"
    branch=$(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1]))["branch"])' "$OUT/$s/links.json")
    (cd "$repo" && git init -q -b main && git remote add origin https://github.com/acme/api.git \
        && git -c user.name=t -c user.email=t@example.com commit -q --allow-empty -m init \
        && { [[ $branch == main ]] || git checkout -q -b "$branch" })
    python3 -I -c 'import json,sys; l=json.load(open(sys.argv[1]))["local"]; l and open(sys.argv[2],"w").write(json.dumps(l))' "$OUT/$s/links.json" "$repo/.git/gh-stack"
    fi
    if [[ $s == real ]]; then snap_delay=${SNAP_DELAY:-25,45} draft_delay=${DRAFT_DELAY:-26}; else snap_delay=${SNAP_DELAY:-6,20} draft_delay=${DRAFT_DELAY:-7}; fi
    for a in $APPEARANCES; do
        for w in $WIDTHS; do
            name=$s-$a-$w
            data=$OUT/$s/data-$a-$w
            rm -rf "$data"; cp -c -R "$BASE" "$data"
            python3 -I "$HERE/fixtures.py" seed "$data/harness.sqlite" "$OUT/$s/links.json" "$repo" "$OUT/$s/scratch" "$w"
            x=$(( W - w / 2 ))
            env=(--env YH_BACKGROUND=1 --env "YH_DATA_DIR=$data" --env YH_NOTIFICATIONS=log
                 --env YH_AUTOMATIONS=0 --env YH_INSPECTOR_PANEL=prs --env YH_PR_PANEL_LOG=1 --env "YH_APPEARANCE=$a"
                 --env "YH_WINDOW_SIZE=${W}x${H}" --env "YH_DRAFT_DELAY=$draft_delay"
                 --env "YH_WHEEL=${WHEEL:-$x,450,-40,20;$x,450,-160,250}" --env "YH_SNAPSHOT=$OUT/$name.png" --env "YH_SNAPSHOT_DELAY=$snap_delay" --env YH_SNAPSHOT_QUIT=1)
            if [[ $s == real ]]; then
                env+=(--env "YH_PATH=$PATH")
            elif [[ $s == gh-* ]]; then
                env+=(--env "YH_PATH=$HERE/fake-gh:$PATH" --env "FAKE_GH_SCENARIO=$OUT/$s/scenario.json" --env "FAKE_GH_LOG=$OUT/$name.gh.jsonl")
            else
                env+=(--env "YH_PATH=$PATH" --env "YH_MOCK_PULLS=$OUT/$s/mock.json")
            fi
            : > "$OUT/$name.log"
            open -g -n $env --stderr "$OUT/$name.log" "$APP"
            last=${snap_delay##*,}
            for i in {1..$(( last + 40 ))}; do [[ -f $OUT/$name-$last.png ]] && break; sleep 1; done
            sleep 1
            for pid in $(lsof -t "$data/harness.sqlite" 2>/dev/null); do kill $pid 2>/dev/null || true; done
            print "== $name: $(grep -c '^PRS panel' "$OUT/$name.log") list(s); $(grep '^WHEEL' "$OUT/$name.log" | tr '\n' ' ')"
            rm -rf "$data"
        done
    done
done
