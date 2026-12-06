#!/bin/zsh
# The phone app's unit tests (mobile/ios/YourHarnessTests, Swift Testing): the Xcode project made
# again, built unsigned and tested in a Simulator of their own, booted headless.
#
#   scripts/mobile-test.sh [more xcodebuild arguments, e.g. -only-testing:YourHarnessMobileTests/SyncTests]
#
# YH_SIM_NAME picks the Simulator (made if missing, an iPhone 17 Pro); YH_DERIVED_DATA where it
# builds (its own folder, so it never waits on scripts/mobile.sh's).
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
export DEVELOPER_DIR=${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}
NAME=${YH_SIM_NAME:-"YH Mobile Tests iPhone 17 Pro"}
UDID=$(xcrun simctl list devices available -j | python3 -c "
import json, sys
name = sys.argv[1]
for runtime, devices in json.load(sys.stdin)['devices'].items():
    for d in devices:
        if d['name'] == name: print(d['udid']); sys.exit()
" "$NAME")
if [[ -z $UDID ]]; then
  RUNTIME=$(xcrun simctl list runtimes -j | python3 -c "
import json, sys
ios = [r for r in json.load(sys.stdin)['runtimes'] if r['platform'] == 'iOS' and r['isAvailable'] and r['version'].startswith('26.')]
print(sorted(ios, key=lambda r: [int(x) for x in r['version'].split('.')])[-1]['identifier'])")
  UDID=$(xcrun simctl create "$NAME" com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro "$RUNTIME")
  echo "made Simulator $NAME ($RUNTIME)"
fi
(cd "$ROOT/mobile/ios" && xcodegen generate --quiet)
xcodebuild -project "$ROOT/mobile/ios/YourHarnessMobile.xcodeproj" -scheme YourHarnessMobile -configuration Debug \
  -destination "id=$UDID" -derivedDataPath "${YH_DERIVED_DATA:-$ROOT/mobile/ios/build/TestDerivedData}" CODE_SIGNING_ALLOWED=NO test "$@"
