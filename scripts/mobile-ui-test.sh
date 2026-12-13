#!/bin/zsh
# The phone app's UI tests (mobile/ios/YourHarnessUITests, XCUITest): real taps in a Simulator of
# their own, booted headless, against a Mac test app with its server on, on a scratch clone of the
# `extreme` preset with the preset's fake `claude` (sends cost nothing).
#
#   MAC_APP=<YourHarness Next.app> scripts/mobile-ui-test.sh [out dir] [more xcodebuild arguments]
#
# MAC_APP: a development build (never the installed app; default build/YourHarness Next.app).
# SEED: the data folder cloned for the Mac (default test-harness-root/extreme; never real data).
# Screenshots of each step land in the out dir (default /tmp/yh-ui-test), the Mac's log as mac.log.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
export DEVELOPER_DIR=${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}
OUT=${1:-/tmp/yh-ui-test}; (( $# )) && shift
MAC_APP=${MAC_APP:-$ROOT/build/YourHarness Next.app}
PORT=${PORT:-7979}
[[ -d $MAC_APP ]] || { echo "no Mac app at $MAC_APP (MAC_APP=…)" >&2; exit 1; }
[[ $MAC_APP == */Applications/YourHarness.app ]] && { echo "not the installed app" >&2; exit 1; }
rm -rf "$OUT"; mkdir -p "$OUT/shots"
DATA=$(mktemp -d /tmp/yh-ui-data.XXXX)
cp -c -R "${SEED:-$ROOT/test-harness-root/extreme}/." "$DATA/"
open -g -n --env YH_BACKGROUND=1 --env YH_DATA_DIR="$DATA" --env YH_PATH="$ROOT/presets/extreme/fake-claude:$PATH" \
  --env CLAUDE_CONFIG_DIR="$DATA/claude-config" --env YH_CLI=0 --env YH_AUTOMATIONS=0 --env YH_NOTIFICATIONS=log \
  --env YH_SERVER=$PORT --env YH_SERVER_TOKEN=phonetest --stderr "$OUT/mac.log" "$MAC_APP"
quit_mac() {
  local pid=$(lsof -nP -iTCP:$PORT -sTCP:LISTEN -t 2>/dev/null | head -1)
  [[ -n $pid ]] && kill $pid 2>/dev/null || true
  rm -rf "$DATA"
}
trap quit_mac EXIT
for _ in {1..30}; do grep -q "^SERVER " "$OUT/mac.log" 2>/dev/null && break; sleep 1; done
grep -q "^SERVER " "$OUT/mac.log" || { echo "the Mac app's server didn't start (see $OUT/mac.log)" >&2; exit 1; }

NAME=${YH_SIM_NAME:-"YH Mobile UI Tests iPhone 17 Pro"}
UDID=$(xcrun simctl list devices available -j | python3 -c "
import json, sys
for runtime, devices in json.load(sys.stdin)['devices'].items():
    for d in devices:
        if d['name'] == sys.argv[1]: print(d['udid']); sys.exit()
" "$NAME")
if [[ -z $UDID ]]; then
  RUNTIME=$(xcrun simctl list runtimes -j | python3 -c "
import json, sys
ios = [r for r in json.load(sys.stdin)['runtimes'] if r['platform'] == 'iOS' and r['isAvailable'] and r['version'].startswith('26.')]
print(sorted(ios, key=lambda r: [int(x) for x in r['version'].split('.')])[-1]['identifier'])")
  UDID=$(xcrun simctl create "$NAME" com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro "$RUNTIME")
fi
(cd "$ROOT/mobile/ios" && xcodegen generate --quiet)
TEST_RUNNER_YH_SERVER="ws://127.0.0.1:$PORT/?token=phonetest" TEST_RUNNER_YH_UI_SHOTS="$OUT/shots" \
xcodebuild -project "$ROOT/mobile/ios/YourHarnessMobile.xcodeproj" -scheme YourHarnessMobileUI -configuration Debug \
  -destination "id=$UDID" -derivedDataPath "${YH_DERIVED_DATA:-$ROOT/mobile/ios/build/UITestDerivedData}" \
  -resultBundlePath "$OUT/result.xcresult" CODE_SIGNING_ALLOWED=NO test "$@"
