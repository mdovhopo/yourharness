#!/bin/zsh
# Has Apple notarize a release's disk image, then staples the ticket to it and writes its .sha256
# again (stapling changes the file): scripts/notarize.sh build/YourHarness-<version>.dmg
# The App Store Connect API key: ASC_KEY_ID, ASC_ISSUER_ID and ASC_KEY_PATH, or
# ~/.yourharness/signing-devid/notary.env, which sets them. Only the key's path is used here.
set -euo pipefail
DMG="${1:?usage: scripts/notarize.sh <dmg>}"
export DEVELOPER_DIR=${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}
ENV_FILE="${YH_SIGNING_DIR:-$HOME/.yourharness/signing-devid}/notary.env"
[[ -n "${ASC_KEY_ID:-}" || ! -f "$ENV_FILE" ]] || source "$ENV_FILE"
KEY=(--key "${ASC_KEY_PATH:?no App Store Connect key (docs/signing.md)}" --key-id "${ASC_KEY_ID:?}" --issuer "${ASC_ISSUER_ID:?}")
RESULT="$(xcrun notarytool submit "$DMG" "${KEY[@]}" --wait --timeout "${NOTARY_TIMEOUT:-60m}" --output-format json)" || { echo "notarize: $RESULT" >&2; exit 1 }
field() { print -r -- "$RESULT" | plutil -extract "$1" raw -o - - }
if [[ "$(field status)" != Accepted ]]; then
    echo "notarize: Apple says $(field status):" >&2
    xcrun notarytool log "$(field id)" "${KEY[@]}" >&2 || true
    exit 1
fi
xcrun stapler staple -q "$DMG"
(cd "${DMG:h}" && shasum -a 256 "${DMG:t}" > "${DMG:t}.sha256")
echo "Notarized ${DMG:t} ($(field id))"
