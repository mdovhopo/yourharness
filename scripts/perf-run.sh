#!/bin/zsh
# The performance run: the extreme preset (cloned, never written), a fake `claude` streaming
# 20 huge threads, the probe's phases (crates/yh-app/src/probe.rs). Results in
# <results>/phases.json and clicks.json, the log in <results>/dev.log.
# Usage: scripts/perf-run.sh <results dir> [YH_VAR=value ...]
#   YH_PERF_SECONDS=30 per phase; YH_PERF_PHASES=stream-all,stream-all-switch; YH_PERF_FRONT=1
#   takes over the screen (only when the user is away). SKIP_BUILD=1 reuses the perf build.
#   PERF_SEED=<folder with harness.sqlite>; FORCE=1 on battery.
#   YH_PERF_PHASES=stream-all-everything (every kind of click, timed; YH_PERF_ONLY=<groups>),
#   stream-all-chaos (anything in any order; YH_PERF_CHAOS_SEED=<n> plays a run again).
#   PERF_APP=<path.app> builds and runs that copy instead (several runs side by side).
#   PERF_BOTS=1 runs it with a bot on a fake Slack streaming messages (release checks).
#   PERF_REPOS=1 gives its projects real git repos: 16 with 3 worktrees each. Without them nothing
#   that waits on git shows (1.0.4 froze for a second on opening a thread, and every run passed).
set -euo pipefail
ROOT="${0:A:h:h}"
RESULTS="${${1:?usage: scripts/perf-run.sh <results dir> [YH_VAR=value ...]}:A}"
shift
if pmset -g batt | grep -q "Battery Power" && [[ ${FORCE:-} != 1 ]]; then
    echo "On battery: plug in for a run worth comparing (FORCE=1 to run anyway)." >&2
    exit 2
fi
SEED="${PERF_SEED:-$ROOT/test-harness-root/extreme}"
[[ -f $SEED/harness.sqlite ]] || "$ROOT/scripts/preset.sh" extreme
APP="${PERF_APP:-$ROOT/test-harness-root/perf-build/YourHarness Next.app}"
[[ ${SKIP_BUILD:-} == 1 && -d $APP ]] || APP="$APP" "$ROOT/scripts/bundle.sh" >/dev/null
# A data folder of its own each run, so runs side by side never share one.
DATA="$ROOT/test-harness-root/perf-run-$(date +%Y%m%d-%H%M%S)-$$"
mkdir -p "$DATA" "$RESULTS"
# A clone: instant, and the seed is never written.
for f in harness.sqlite harness.sqlite-wal harness.sqlite-shm; do [[ -f $SEED/$f ]] && cp -c "$SEED/$f" "$DATA/"; done
echo "data: $DATA"
if [[ ${PERF_REPOS:-} == 1 ]]; then
    for r in {1..16}; do
        repo="$DATA/repos/r$r"
        git init -q -b main "$repo"
        for f in {1..20}; do print "file $f of repo $r" > "$repo/f$f.txt"; done
        git -C "$repo" add . && git -C "$repo" -c user.name=perf -c user.email=perf@example.com commit -qm "Start"
        for w in {1..3}; do git -C "$repo" worktree add -q -b "w$w" "$repo-w$w"; print "changed" >> "$repo-w$w/f$w.txt"; done
    done
    sqlite3 "$DATA/harness.sqlite" "update projects set json = json_set(json, '\$.path', '$DATA/repos') where json_extract(json, '\$.name') != 'Home'"
fi
ARGS=(--env YH_DATA_DIR="$DATA" --env YH_NO_CLAUDE=1 --env YH_PERF="$RESULTS" --env YH_PERF_QUIT=1 --env YH_NOTIFICATIONS=log
      --env YH_PATH="$ROOT/presets/extreme/fake-claude:$PATH" --env CLAUDE_CONFIG_DIR="$DATA/claude-config")
# PERF_BOTS=1: a bot connected to a fake Slack (crates/yh-channels/examples/fake_slack.rs) that
# sends a message a second (PERF_BOTS_EVERY ms): chatter in a channel the bot reads in full, and
# every 20th a DM from its owner, which it answers with a turn of the fake `claude`.
if [[ ${PERF_BOTS:-} == 1 ]]; then
    (cd "$ROOT" && cargo build --release -q -p yh-channels --features fake --example fake_slack)
    FAKE_URL="$DATA/fake-slack-url"
    "$ROOT/target/release/examples/fake_slack" "$FAKE_URL" "${PERF_BOTS_EVERY:-1000}" UPERFOWNER 2>>"$RESULTS/fake-slack.log" &
    FAKE=$!
    trap 'kill $FAKE 2>/dev/null || true' EXIT
    until [[ -s $FAKE_URL ]]; do sleep 0.2; done
    PROJECT="$(sqlite3 "$DATA/harness.sqlite" "select id from projects where json_extract(json, '\$.name') != 'Home' order by position limit 1")"
    print -r -- '{"bots": {"perf": {"app_token": "xapp-fake", "bot_token": "xoxb-fake"}}}' > "$DATA/bot-secrets.json"
    chmod 600 "$DATA/bot-secrets.json"
    cat > "$DATA/bots.json" <<JSON
[{"id": "perf-bot", "name": "Perf Bot", "projectId": "$PROJECT", "model": "haiku", "workerModel": "haiku",
  "charter": "Perf run bot. One-word answers.", "postAsBot": true,
  "channels": [{"service": "slack", "teamId": "TFAKE", "teamName": "Fake", "appId": "AFAKE", "botUser": "UFAKEBOT",
                "ownerUser": "UPERFOWNER", "secrets": {"kind": "file", "path": "$DATA/bot-secrets.json", "key": "perf"}}],
  "watch": [{"service": "slack", "kind": "channel", "conversation": "CPERF", "name": "#perf", "action": "read", "every": true, "anyone": true}]}]
JSON
    ARGS+=(--env YH_PERF_BOTS=1 --env YH_BOTS_SEED="$DATA/bots.json" --env YH_BOT_SECRETS_FILE="$DATA/bot-secrets.json"
           --env YH_SLACK_API="$(<"$FAKE_URL")" --env YH_BOT_LOG=1)
fi
for kv in "$@"; do ARGS+=(--env "$kv"); done
caffeinate -u -t 2
open -g -n -W "${ARGS[@]}" --stderr "$RESULTS/dev.log" "$APP" &
OPENER=$!
caffeinate -d -i -w $OPENER &!
( while kill -0 $OPENER 2>/dev/null; do caffeinate -u -t 1; sleep 5; done ) &!
wait $OPENER || true
grep '^PERF' "$RESULTS/dev.log" | grep -v "PERF scroll:\|PERF chaos [0-9]\|PERF everything:" || true
grep -q '^PERF INVALID' "$RESULTS/dev.log" && echo "NOT A VALID RUN: see the INVALID lines."
grep -q 'PERF DONE' "$RESULTS/dev.log" && echo "Finished." || echo "THE APP DIED BEFORE FINISHING."
