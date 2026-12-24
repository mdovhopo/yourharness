#!/bin/zsh
# Crates we patch, from crates.io plus patches/<crate>-<version>.patch, into vendor/
# (not committed; Cargo.toml's [patch.crates-io] points there). Run by scripts/bundle.sh.
# gpui-pre-macos: GPUI_KEEP_DRAWING=1 keeps drawing a window parked off screen (test runs).
#   A window isn't asked for its tabs when the app has none: asking made AppKit build a tab bar
#   and draw the app's icon for it, half the time Settings took to open.
# gpui-pre: cached views draw anew while VoiceOver listens (a reused one left its tree).
#   A list keeps its rows' heights as hints when its width changes (the scroll range and bar stay
#   about right); truncation backs off to a grapheme boundary (never half an emoji).
# gpui-base: tab-free textarea wrapping uses GPUI's cached-width LineWrapper instead of ~6 CoreText
# shaping calls per line (fixes ~900 ms freezes on huge pastes and draft restores).
#   A field says whether Undo would change its text (`can_undo`): the composer with nothing left to
#   undo lets ⌘Z undo the app's last thread action; `break_undo_group` ends a run of typing there.
# gpui-component: an icon-only button is named by its tooltip for VoiceOver; menus on the app's type
# scale (13 pt rows, 22 pt tall), a hairline edge, one shadow, a soft lit row (`list_active`).
# tungstenite: `WebSocketConfig::accept_compressed` takes RSV1 on a message's first frame and hands
# the message back compressed (`Message::Frame`, rsv1 set), for the phone server's
# permessage-deflate (yh-server); off by default, so every other user of the crate is as before;
# and `usize::MAX` for the deprecated `max_value()`, so building it prints no warnings.
#
# Each crate is checked against crates.io's SHA-256 (its index's `cksum`), taken from cargo's
# own download cache when it's there, else downloaded with retries; a failed run leaves no
# half-unpacked crate behind, since the stamp is only written once it's patched.
set -euo pipefail
ROOT="${0:A:h:h}"
# name:version:sha256
for spec in gpui-pre-macos:0.3.11:d7410cfdaa1fa55a414346cc492d18ce340e3a8b6d0ac3213b984ed690c82b92 \
    gpui-pre:0.3.11:9303c771abf2acff2a96d706f69d9a82088c4770173a07cce88f0002431d887d \
    gpui-base:0.9.0:cff6377e30f0c857681662e7edc7286bf30f5606033390401b0706d7bd930833 \
    gpui-component:0.9.0:45bbfdba0efa392190f2fd446ec311325302eb047d5ce45dc1bcf189cb18f5eb \
    tungstenite:0.30.0:e48ac77174b19c110a50ab2128b24215ac9cb40e0e12e093fb602d175c569d22; do
    name=${spec%%:*} rest=${spec#*:}
    version=${rest%%:*} cksum=${rest#*:}
    patch_file="$ROOT/patches/$name-$version.patch"
    stamp="$ROOT/vendor/$name/.yh-patched"
    sum=$(shasum "$patch_file" | cut -d' ' -f1)
    [[ -f $stamp && $(<"$stamp") == "$sum" ]] && continue
    tmp="$(mktemp -d)"
    crate="$tmp/$name-$version.crate"
    cached=(${CARGO_HOME:-$HOME/.cargo}/registry/cache/*/$name-$version.crate(N))
    if (( ${#cached} )) && [[ "$(shasum -a 256 "${cached[1]}" | cut -d' ' -f1)" == "$cksum" ]]; then
        cp "${cached[1]}" "$crate"
    else
        curl -sSfL --retry 5 --retry-all-errors --retry-delay 2 --connect-timeout 20 --max-time 300 \
            -o "$crate" "https://static.crates.io/crates/$name/$name-$version.crate"
    fi
    got="$(shasum -a 256 "$crate" | cut -d' ' -f1)"
    [[ "$got" == "$cksum" ]] || { echo "vendor/$name: $name-$version.crate's SHA-256 is $got, crates.io says $cksum" >&2; rm -rf "$tmp"; exit 1; }
    tar -xzf "$crate" -C "$tmp"
    mv "$tmp/$name-$version" "$tmp/$name"
    (cd "$tmp" && patch -s -p0 < "$patch_file")
    rm -rf "$ROOT/vendor/$name" "$ROOT/vendor/$name-$version"
    mkdir -p "$ROOT/vendor"
    mv "$tmp/$name" "$ROOT/vendor/$name"
    rm -rf "$tmp"
    echo "$sum" > "$stamp"
    echo "vendor/$name: $version, patched"
done
