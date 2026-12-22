# Signing the Mac app

Releases are signed with Apple's **Developer ID** (team `WK47C3VH75`,
`scripts/developer-id-team.txt`), under the hardened runtime, and notarized: no Gatekeeper "Open
Anyway", and Keychain items and permissions that stay granted across updates. Up to 1.0.2 they
were signed with the app's own self-signed certificate, "YourHarness Self-Signed"
(`~/.yourharness/signing`; keep it, for testing updates from those versions).

- **What signs**: `scripts/signing.sh`, from `~/.yourharness/signing-devid` (`signing.p12`, its
  `p12-password`, `keychain-password`; `notary.env` and the `AuthKey_….p8` it points to), or on
  GitHub the secrets `DEVELOPER_ID_P12` (base64), `DEVELOPER_ID_P12_PASSWORD`, `ASC_KEY` (the .p8's
  text), `ASC_KEY_ID`, `ASC_ISSUER_ID`. Back the folder up: the private key is nowhere else.
- **Entitlements** (`assets/entitlements`): the app has the microphone (voice input would hear
  silence) and Apple events (what an agent's command does counts as the app's, so `osascript`
  would stop working); the Chrome engine's Renderer and GPU helpers have JIT. Library validation
  stays on: only Apple's code and our team's loads, so the Chrome engine's framework is signed
  with our Developer ID too (`scripts/cef-package.sh`).
- **Notarization**: `scripts/notarize.sh <dmg>` submits the image, waits, and staples the ticket.
  While `scripts/skip-notarization` is there, releases go out signed but not notarized (it says
  why); then a new download needs Open Anyway, updates don't. Deleting it turns notarization back
  on; README.md's Install says which it is.
- **Checks**: `scripts/check-dmg.sh <dmg> "Developer ID Application"` (`UNNOTARIZED=1` before
  notarization). The certificate expires on 2028-01-20; the app's requirement names the team, so a
  new one changes nothing for installed copies, and what's already signed keeps working.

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

## Step 2, the switch (the release after 1.0.2)

Signed with the Developer ID as above. Its own requirement is codesign's default for one: Apple's
chain, a Developer ID certificate, our team.

The Chrome engine's framework was self-signed in 1.0.x, which the hardened runtime won't load, so
the re-signed one is a package of its own (`CEF_PACKAGE` in `webview/chrome.rs`): it's downloaded
once more, and the old folder removed.

A copy still on 0.9.x when step 2 ships can't update by itself: one manual download.
