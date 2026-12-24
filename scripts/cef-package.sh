#!/bin/zsh
# Packs the Chrome engine's download: CEF's framework (the `cef` crate's version, from its
# distribution in CEF_PATH) signed with our Developer ID, zipped as the app expects it.
# Prints the zip, its size and SHA-256: the pin in crates/yh-app/src/webview/chrome.rs. Upload
# it to the `cef-<package>` GitHub release (a pre-release: the updater never offers those):
#   gh release create cef-<package> <zip> --prerelease --latest=false --title … --notes …
# Usage: scripts/cef-package.sh [out dir]
set -euo pipefail
ROOT="${0:A:h:h}"
OUT="${1:-$ROOT/build}"
CEF_PATH=${CEF_PATH:-$HOME/.cache/yourharness-cef}
VERSION="$(sed -n 's/^pub const CEF_VERSION: &str = "\(.*\)";/\1/p' "$ROOT/crates/yh-app/src/webview/chrome.rs")"
PACKAGE="$(sed -n 's/^pub const CEF_PACKAGE: &str = "\(.*\)";/\1/p' "$ROOT/crates/yh-app/src/webview/chrome.rs")"
SRC="$CEF_PATH/$VERSION/cef_macos_aarch64/Chromium Embedded Framework.framework"
[[ -d $SRC ]] || { echo "no $SRC: build once (cargo build) to download CEF's distribution" >&2; exit 1; }
STAGE="$(mktemp -d)"
ditto "$SRC" "$STAGE/Chromium Embedded Framework.framework"
source "$ROOT/scripts/signing.sh"
find_signing
# The app's hardened runtime loads only Apple's code and our team's.
is_developer_id || { echo "the framework must be signed with our Developer ID" >&2; exit 1; }
FW="$STAGE/Chromium Embedded Framework.framework"
for code in "$FW"/Libraries/*.dylib "$FW"; do sign_code "$code"; done
codesign --verify --strict "$FW"
mkdir -p "$OUT"
ZIP="$OUT/Chromium-Embedded-Framework-$PACKAGE-macos-arm64.zip"
rm -f "$ZIP"
(cd "$STAGE" && ditto -c -k --keepParent "Chromium Embedded Framework.framework" "$ZIP")
rm -rf "$STAGE"
echo "$ZIP"
echo "bytes $(stat -f %z "$ZIP")"
echo "sha256 $(shasum -a 256 "$ZIP" | cut -d' ' -f1)"
