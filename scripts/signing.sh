# Sourced by bundle.sh, cef-helpers.sh and cef-package.sh: which certificate signs, and how
# (docs/signing.md).
#   find_signing        sets IDENTITY and KEYCHAIN: YH_SIGN_IDENTITY and YH_SIGN_KEYCHAIN (the
#                       release workflow), else YH_SIGNING_DIR (~/.yourharness/signing-devid;
#                       ~/.yourharness/signing is the old self-signed one). Both empty: ad hoc.
#   signing_authority   the certificate's name
#   sign_code <path> [entitlements] [codesign option…]
#                       signs one bundle or binary; with a Developer ID, under the hardened runtime
#                       and with Apple's timestamp, which notarization needs
SIGNING_SCRIPTS="${${(%):-%x}:A:h}"
find_signing() {
    local dir="${YH_SIGNING_DIR:-$HOME/.yourharness/signing-devid}"
    IDENTITY="${YH_SIGN_IDENTITY:-}" KEYCHAIN="${YH_SIGN_KEYCHAIN:-}"
    [[ -z "$IDENTITY" && -f "$dir/signing.p12" ]] || return 0
    KEYCHAIN="$dir/signing.keychain-db"
    if ! security unlock-keychain -p "$(<"$dir/keychain-password")" "$KEYCHAIN" 2>/dev/null; then
        "$SIGNING_SCRIPTS/signing-keychain.sh" "$dir/signing.p12" "$(<"$dir/p12-password")" "$KEYCHAIN" "$(<"$dir/keychain-password")" >/dev/null
    fi
    IDENTITY="$(security find-identity -p codesigning "$KEYCHAIN" | awk '/^ *1\)/ { print $2; exit }')"
    [[ -n "$IDENTITY" ]] || { echo "no signing identity in $KEYCHAIN" >&2; return 1; }
}
signing_authority() {
    security find-identity -p codesigning "$KEYCHAIN" | awk -F'"' -v id="$IDENTITY" 'index($0, id) { print $2; exit }'
}
is_developer_id() { [[ -n "$IDENTITY" && "$(signing_authority)" == "Developer ID Application: "* ]] }
sign_code() {
    local code="$1" entitlements="${2:-}"
    shift; (( $# )) && shift
    local -a how
    if [[ -z "$IDENTITY" ]]; then
        how=(--sign -)
    else
        how=(--sign "$IDENTITY" --keychain "$KEYCHAIN")
        if is_developer_id; then
            how+=(--options runtime --timestamp)
            [[ -z "$entitlements" ]] || how+=(--entitlements "$entitlements")
        fi
    fi
    local out
    out="$(codesign --force "${how[@]}" "$@" "$code" 2>&1)" || { echo "$out" >&2; return 1; }
}
