#!/bin/zsh
# One scenario of scripts/pr-panel/fixtures.py on a test copy, driven through real events:
# whatever YH_* variables follow (YH_CLICK, YH_HOVER, YH_TYPE_KEYS, YH_AX_DUMP, YH_WHEEL…),
# then a snapshot at SNAP (seconds, 12 by default) and quit. Prints the run's PRS / AX / TYPE /
# CLICK lines.
# Usage: scripts/pr-panel/drive.sh <out dir> <scenario> <name> [VAR=value…]
#   APP=<path.app> (a FEATURES=snapshots test copy; <out dir>/YourHarness Next.app by default)
#   WIDTH=300|560 (the right sidebar's), APPEARANCE=light|dark, SNAP=<s>
#   `real`: real GitHub, as run.sh's (seed-github.sh first)
#   gh-<name> scenarios go through scripts/pr-panel/fake-gh's `gh`; GH_DIR=<folder> puts another
#   `gh` in front of it (a stand-in that fails, say)
#   DATA=<label>: the data clone kept under that label and used again by the next run that
#   names it (what a thread remembers across launches)
set -euo pipefail
HERE=${0:A:h}
ROOT=${HERE:h:h}
OUT=${${1:?usage: drive.sh <out dir> <scenario> <name> [VAR=value…]}:A}
s=${2:?scenario}
name=${3:?name}
shift 3
APP=${APP:-$OUT/YourHarness Next.app}
WIDTH=${WIDTH:-300} APPEARANCE=${APPEARANCE:-light} SNAP=${SNAP:-12}
BASE=$ROOT/test-harness-root/extreme-small
mkdir -p "$OUT/$s"
if [[ $s == real ]]; then
    # Real GitHub: the clone seed-github.sh seeded, its thread having worked on every yhpr/ PR.
    repo=${REAL_REPO:-$ROOT/test-harness-root/prs-real/repo}
    "$HERE/seed-github.sh" --links "$repo" > "$OUT/$s/links.json"
else
    python3 -I "$HERE/fixtures.py" "$s" "$OUT/$s" >/dev/null
    repo=$OUT/$s/repo
fi
branch=$(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1]))["branch"])' "$OUT/$s/links.json")
if [[ $s == real ]]; then
    git -C "$repo" checkout -q "$branch"
elif [[ ! -d $repo/.git ]]; then
    mkdir -p "$repo"
    (cd "$repo" && git init -q -b main && git remote add origin https://github.com/acme/api.git \
        && git -c commit.gpgsign=false -c user.name=t -c user.email=t@example.com commit -q --allow-empty -m init \
        && { [[ $branch == main ]] || git checkout -q -b "$branch" })
fi
# Its unsubmitted `gh stack` stacks (local, everything), as run.sh writes them.
if [[ $s != real ]]; then
    python3 -I -c 'import json,sys; l=json.load(open(sys.argv[1]))["local"]; l and open(sys.argv[2],"w").write(json.dumps(l))' "$OUT/$s/links.json" "$repo/.git/gh-stack"
fi
data=$OUT/$s/data-${DATA:-$name}
if [[ -z ${DATA:-} || ! -d $data ]]; then
    rm -rf "$data"; cp -c -R "$BASE" "$data"
    python3 -I "$HERE/fixtures.py" seed "$data/harness.sqlite" "$OUT/$s/links.json" "$repo" "$OUT/$s/scratch" "$WIDTH"
fi
env=(--env YH_BACKGROUND=1 --env "YH_DATA_DIR=$data" --env YH_NOTIFICATIONS=log --env YH_AUTOMATIONS=0
     --env YH_INSPECTOR_PANEL=prs --env YH_PR_PANEL_LOG=1 --env YH_PR_OPEN=log --env YH_PR_ALERT_ANSWER=2 --env "YH_APPEARANCE=$APPEARANCE" --env "YH_WINDOW_SIZE=1400x900"

     --env "YH_SNAPSHOT=$OUT/$name.png" --env "YH_SNAPSHOT_DELAY=$SNAP" --env YH_SNAPSHOT_QUIT=1)
# gh-<name>: fake-gh's scenario through the real `gh` code path (GH_DIR: another `gh` in front).
if [[ $s == real ]]; then
    env+=(--env "YH_PATH=$PATH")
elif [[ $s == gh-* ]]; then
    env+=(--env "YH_PATH=${GH_DIR:+$GH_DIR:}$HERE/fake-gh:$PATH" --env "FAKE_GH_SCENARIO=$OUT/$s/scenario.json")
else
    env+=(--env "YH_PATH=$PATH" --env "YH_MOCK_PULLS=$OUT/$s/mock.json")
fi
for kv in "$@"; do env+=(--env "$kv"); done
: > "$OUT/$name.log"
open -g -n $env --stderr "$OUT/$name.log" "$APP"
for i in {1..$(( ${SNAP%%,*} + 40 ))}; do [[ -f $OUT/$name.png || -f $OUT/$name-${SNAP##*,}.png ]] && break; sleep 1; done
sleep 1
for pid in $(lsof -t "$data/harness.sqlite" 2>/dev/null); do kill $pid 2>/dev/null || true; done
grep -E '^(PRS (open|folded|asks|checked)|AX|TYPE|CLICK|HOVER|ACTION|WHEEL)' "$OUT/$name.log" | cut -c1-400 || true
print "== $name: $OUT/$name.png"
