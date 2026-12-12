#!/bin/zsh
# Run edge-case PR panel scenarios from scripts/pr-panel/edge/scenarios.py.
# Usage: scripts/pr-panel/edge/run_static.sh <out_dir> [scenario...]
# Env:
#   APP=<path.app>         default: test-harness-root/pr-edge/app/YourHarness Next.app
#   APPEARANCES="light"    default: "light dark"
#   WIDTHS="300"           default: "300"
#   WHEEL=<YH_WHEEL>       override wheel steps (x placeholder: __X__)
#   SNAP_DELAYS="6,20"     override YH_SNAPSHOT_DELAY
#   DRAFT_DELAY=7          override YH_DRAFT_DELAY
set -euo pipefail
HERE=${0:A:h}
ROOT=${HERE:h:h:h}
OUT=${${1:?usage: run_static.sh <out_dir> [scenario...]}:A}
shift
mkdir -p "$OUT"
APP=${APP:-$ROOT/test-harness-root/pr-edge/app/YourHarness Next.app}
[[ -d $APP ]] || { print "missing app: $APP"; exit 1 }
BASE=$ROOT/test-harness-root/extreme-small
[[ -f $BASE/harness.sqlite ]] || { print "missing $BASE"; exit 1 }

if (( $# )); then
    SCENARIOS=($@)
else
    SCENARIOS=(${=$(python3 -I "$HERE/scenarios.py" list)})
fi
APPEARANCES=(${=APPEARANCES:-light dark})
WIDTHS=(${=WIDTHS:-300})
W=${WIN_W:-1400}
H=${WIN_H:-900}
SNAP_DELAYS=${SNAP_DELAYS:-6,20}
LAST_DELAY=${SNAP_DELAYS##*,}
DRAFT_DELAY=${DRAFT_DELAY:-7}

for s in $SCENARIOS; do
    python3 -I "$HERE/scenarios.py" "$s" "$OUT/$s"
    repo=$OUT/$s/repo
    rm -rf "$repo"; mkdir -p "$repo"
    (cd "$repo" && git init -q -b main && git remote add origin https://github.com/acme/api.git \
        && git -c commit.gpgsign=false -c user.name=t -c user.email=t@example.com commit -q --allow-empty -m init)

    for a in $APPEARANCES; do
        for w in $WIDTHS; do
            name=$s-$a-$w
            data=$OUT/$s/data-$a-$w
            rm -rf "$data"; cp -c -R "$BASE" "$data"
            python3 -I "$HERE/scenarios.py" seed "$data/harness.sqlite" "$OUT/$s/links.json" "$repo" "$OUT/$s/scratch" "$w"
            x=$(( W - w / 2 ))
            wheel_str=${WHEEL:-"__X__,450,-40,20;__X__,450,-160,300"}
            wheel_str=${wheel_str//__X__/$x}
            # For thousand-prs, scroll even further!
            if [[ $s == "thousand-prs" && -z ${WHEEL:-} ]]; then
                wheel_str="$x,450,-80,20;$x,450,-320,500"
            fi
            rm -f "$OUT/$name-"*.png(N) "$OUT/$name.png"
            : > "$OUT/$name.log"
            open -g -n \
                --env YH_BACKGROUND=1 \
                --env YH_CLI=0 \
                --env "YH_SCROLL_BARS=${YH_SCROLL_BARS:-}" \
                --env "YH_DATA_DIR=$data" \
                --env "YH_PATH=$PATH" \
                --env "YH_MOCK_PULLS=$OUT/$s/mock.json" \
                --env YH_NOTIFICATIONS=log \
                --env YH_AUTOMATIONS=0 \
                --env YH_INSPECTOR_PANEL=prs \
                --env YH_PR_PANEL_LOG=1 \
                --env "YH_APPEARANCE=$a" \
                --env "YH_WINDOW_SIZE=${W}x${H}" \
                --env "YH_DRAFT_DELAY=$DRAFT_DELAY" \
                --env "YH_WHEEL=$wheel_str" \
                --env "YH_SNAPSHOT=$OUT/$name.png" \
                --env "YH_SNAPSHOT_DELAY=$SNAP_DELAYS" \
                --env YH_SNAPSHOT_QUIT=1 \
                --stderr "$OUT/$name.log" \
                "$APP"
            expected="$OUT/$name-${LAST_DELAY}.png"
            for i in {1..75}; do
                [[ -f $expected ]] && break
                sleep 1
            done
            sleep 1
            for pid in $(lsof -t "$data/harness.sqlite" 2>/dev/null); do kill $pid 2>/dev/null || true; done
            prs_count=$(grep -c '^PRS panel' "$OUT/$name.log" || true)
            wheel_lines=$(grep '^WHEEL' "$OUT/$name.log" | tr '\n' ' ' || true)
            print "== $name: ${prs_count} list(s); ${wheel_lines}"
            rm -rf "$data"
        done
    done
done
