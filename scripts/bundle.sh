#!/bin/zsh
# Builds the app (release, arm64) as build/YourHarness Next.app, signed ad hoc.
#   RELEASE=1         the real app: build/YourHarness.app, bundle ID com.mdovhopo.yourharness,
#                     signed with the app's own identity when it's here (YH_SIGN_IDENTITY and
#                     YH_SIGN_KEYCHAIN from scripts/signing-keychain.sh, as the release workflow
#                     does, or ~/.yourharness/signing): the updater only installs builds signed
#                     the same way. Only for releases.
#   APP=<path.app>    somewhere else (test copies go in test-harness-root/…, never build/,
#                     which may be the copy the user has open)
#   FEATURES=snapshots  YH_SNAPSHOT support, for test copies (not for perf runs)
#   SIGN=1            a Next build signed with the app's own identity, not ad hoc, so macOS keeps
#                     what it allowed across rebuilds: the user's own Next copy in /Applications
# A Next build has its own bundle ID, so it never shares permissions or data with the user's
# installed app (/Applications/YourHarness.app).
set -euo pipefail
ROOT="${0:A:h:h}"
export DEVELOPER_DIR=${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}
export PATH="$HOME/.cargo/bin:$PATH"
# The binary's minimum macOS (LC_BUILD_VERSION minos) matches LSMinimumSystemVersion below.
export MACOSX_DEPLOYMENT_TARGET=26.0
# CEF's distribution, for building against (the `cef` crate's version; downloaded once, ~135 MB).
export CEF_PATH=${CEF_PATH:-$HOME/.cache/yourharness-cef}
"$ROOT/scripts/vendor.sh"
# A failed build stops here, so a binary left by an earlier build never gets bundled.
LOG="$(mktemp)"
if ! (cd "$ROOT" && cargo build --release -p yh-app -p yh-cef-helper -p yh-cli ${FEATURES:+--features=$FEATURES}) >"$LOG" 2>&1; then
    cat "$LOG" >&2; rm -f "$LOG"
    echo "build failed" >&2; exit 1
fi
grep -E "^(error|warning: unused)|Finished" -A6 "$LOG" >&2 || true
rm -f "$LOG"
BIN="$ROOT/target/release/YourHarness"
[[ -x $BIN ]] || { echo "build failed" >&2; exit 1; }
# The icon (scripts/icons.sh): graphite for releases, night blue for Next.
if [[ -n "${RELEASE:-}" ]]; then
    NAME="YourHarness"; BUNDLE_ID="com.mdovhopo.yourharness"; ICON="YourHarness"
    APP="${APP:-$ROOT/build/YourHarness.app}"
else
    NAME="YourHarness Next"; BUNDLE_ID="com.mdovhopo.yourharness.next"; ICON="YourHarnessNext"
    APP="${APP:-$ROOT/build/YourHarness Next.app}"
fi
BUILD="$(git -C "$ROOT" rev-list --count HEAD 2>/dev/null || echo 1)"
COMMIT="$(git -C "$ROOT" rev-parse --short HEAD 2>/dev/null || echo unknown)$([[ -n "$(git -C "$ROOT" status --porcelain 2>/dev/null)" ]] && echo -dirty || true)"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/YourHarness"
# The command line (docs/cli.md): Settings → General links it onto your PATH.
cp "$ROOT/target/release/yh" "$APP/Contents/MacOS/yh"
# Voice input's sherpa-onnx (crates/yh-voice/Cargo.toml says why it's shared): its two dylibs in
# Frameworks, where the binary's @executable_path/../Frameworks rpath finds them; the build's
# own path to them taken out of the binary (crates/yh-app/build.rs puts it there for target/ runs).
SHERPA="$ROOT/target/sherpa-onnx-prebuilt/sherpa-onnx-v2.0.1-osx-arm64-shared-lib/lib"
mkdir -p "$APP/Contents/Frameworks"
cp "$SHERPA/libsherpa-onnx-c-api.dylib" "$SHERPA/libonnxruntime.dylib" "$APP/Contents/Frameworks/"
install_name_tool -delete_rpath "$SHERPA" "$APP/Contents/MacOS/YourHarness"
cp "$ROOT/assets/icons/$ICON.icns" "$APP/Contents/Resources/AppIcon.icns"
VERSION="${VERSION_OVERRIDE:-$(cat "$ROOT/VERSION")}"
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key><string>YourHarness</string>
    <key>CFBundleIdentifier</key><string>$BUNDLE_ID</string>
    <key>CFBundleName</key><string>$NAME</string>
    <key>CFBundleDisplayName</key><string>$NAME</string>
    <key>CFBundleIconFile</key><string>AppIcon</string>
    <key>YHGitCommit</key><string>$COMMIT</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$VERSION</string>
    <key>CFBundleVersion</key><string>$BUILD</string>
    <key>LSMinimumSystemVersion</key><string>26.0</string>
    <key>LSArchitecturePriority</key><array><string>arm64</string></array>
    <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
    <key>NSSupportsAutomaticTermination</key><false/>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSMicrophoneUsageDescription</key><string>Voice input writes what you say into the message you're typing.</string>
    <key>NSSpeechRecognitionUsageDescription</key><string>Apple's speech recognition writes what you say into the message you're typing, when you pick it in Settings → Voice.</string>
    <key>NSPrincipalClass</key><string>NSApplication</string>
</dict>
</plist>
PLIST
SIGNED="signed ad hoc"
if [[ -n "${RELEASE:-}" || -n "${SIGN:-}" ]]; then
    SIGNING="${YH_SIGNING_DIR:-$HOME/.yourharness/signing}"
    IDENTITY="${YH_SIGN_IDENTITY:-}"
    KEYCHAIN="${YH_SIGN_KEYCHAIN:-}"
    if [[ -z "$IDENTITY" && -f "$SIGNING/signing.p12" ]]; then
        KEYCHAIN="$SIGNING/signing.keychain-db"
        if ! security unlock-keychain -p "$(<"$SIGNING/keychain-password")" "$KEYCHAIN" 2>/dev/null; then
            "$ROOT/scripts/signing-keychain.sh" "$SIGNING/signing.p12" "$(<"$SIGNING/p12-password")" "$KEYCHAIN" "$(<"$SIGNING/keychain-password")" >/dev/null
        fi
        IDENTITY="$(security find-certificate -a -Z "$KEYCHAIN" | awk '/SHA-1 hash:/ { print $3; exit }')"
    fi
fi
# The dylibs and the Chrome engine's helper apps in Frameworks first: nested code is signed
# before the bundle around it.
SKIP_OUTER_SIGN=1 "$ROOT/scripts/cef-helpers.sh" "$APP" "${IDENTITY:-}" "${KEYCHAIN:-}" 2>/dev/null
if [[ -n "${IDENTITY:-}" ]]; then
    codesign --force --sign "$IDENTITY" --keychain "$KEYCHAIN" "$APP"/Contents/Frameworks/*.dylib "$APP/Contents/MacOS/yh" >/dev/null
    # The bridge to Developer ID: what macOS and the updater take as "this app" is the
    # self-signed certificate OR a Developer ID certificate of our team
    # (scripts/developer-id-team.txt), so a later Developer ID build updates this one and keeps
    # its permissions (docs/signing.md).
    TEAM="$(<"$ROOT/scripts/developer-id-team.txt")"
    REQUIREMENT="designated => identifier \"$BUNDLE_ID\" and (certificate root = H\"${IDENTITY:l}\" or (anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = \"$TEAM\"))"
    codesign --force --sign "$IDENTITY" --keychain "$KEYCHAIN" -r="$REQUIREMENT" "$APP" >/dev/null
    SIGNED="signed as $(security find-certificate -a -Z "$KEYCHAIN" | awk -F'"' '/"labl"/ { print $4; exit }')"
else
    codesign --force --sign - "$APP"/Contents/Frameworks/*.dylib "$APP/Contents/MacOS/yh" >/dev/null 2>&1
    codesign --force --sign - "$APP" >/dev/null 2>&1
fi
echo "Built $NAME $VERSION (build $BUILD, $COMMIT, $SIGNED)" >&2
echo "$APP"
