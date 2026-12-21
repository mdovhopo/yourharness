# Signing the Mac app

Releases are signed with the app's own self-signed certificate, "YourHarness Self-Signed"
(`~/.yourharness/signing`, the `SIGNING_P12` secrets; AGENTS.md, Versions and releases). The plan
is to move to Apple's **Developer ID** (team `WK47C3VH75`, `scripts/developer-id-team.txt`): no
Gatekeeper "Open Anyway", notarization, and Keychain items and permissions that stay granted
across updates (a self-signed build is a new app to the Keychain each time: it asks again).

## Why in two steps

What macOS and the updater take as "this app" is its **designated requirement**. A self-signed
build's was `identifier "com.mdovhopo.yourharness" and certificate root = H"<the certificate>"`,
and the updater (`crates/yh-core/src/updates.rs`, `stage`) installs an update only if it meets the
running app's requirement. A Developer ID build doesn't meet that one, so a copy of 0.9.x would
refuse it, and macOS would ask for its permissions again.

## Step 1, the bridge (1.0.0, still self-signed)

`scripts/bundle.sh` signs the app with a requirement that takes either signature:

```
identifier "<bundle id>" and (certificate root = H"<self-signed SHA-1>" or
  (anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists
   and certificate leaf[field.1.2.840.113635.100.6.1.13] exists
   and certificate leaf[subject.OU] = "WK47C3VH75"))
```

- 0.9.x takes it as an update: it still meets the self-signed branch.
- From then on, an update signed with our team's Developer ID meets the running app's requirement.
- The updater also accepts `developer_id_requirement(bundle_id)` when the running app's own
  requirement refuses an update, so the move doesn't hang on what a signature carries.
- `scripts/check-dmg.sh` fails a signed image whose requirement lacks either branch.

Checked (2026-12-21): a 0.9.7-style requirement accepts a bridged build; a bridged build updates to
a newer one through the whole flow (`YH_UPDATE_FEED`, download, restart); the requirement's
Developer ID branch accepts a Developer ID app of the team it names and refuses another team's
(tried on an installed third-party app, as no Developer ID certificate of ours exists yet).

## Step 2, the switch (the release after 1.0.0)

1. A **Developer ID Application** certificate (only the account holder can make one), kept like
   the self-signed one (`~/.yourharness/signing-devid`, new CI secrets).
2. The **hardened runtime** (`--options runtime --timestamp`) on everything, with entitlements:
   the app `com.apple.security.device.audio-input` (or voice input hears silence); the Chrome
   engine's helpers what Chromium's declare (JIT for the Renderer).
3. The Chrome engine's framework, downloaded at run time, re-signed with the Developer ID in
   `scripts/cef-package.sh` (a new `cef-<version>` pre-release and SHA-256), rather than turning
   library validation off; its sandbox rewrite checked again under the hardened runtime with
   `scripts/browser-fidelity/run.sh` on both engines.
4. **Notarized** (`xcrun notarytool submit`, `stapler staple`) in `release.sh` and `release.yml`,
   with the App Store Connect key as `testflight.sh` uses it; `check-dmg.sh` adds
   `spctl -a -t exec` and `stapler validate`; the install notes lose "Open Anyway".
5. The Developer ID build's own requirement names the team, not one certificate, so renewing
   the certificate later changes nothing.

A copy still on 0.9.x when step 2 ships can't update by itself: one manual download.
