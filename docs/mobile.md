# Mobile: the phone app

Status: the MVP works locally, on the `remote-foundation` branch (the `mobile` branch merged
into it; the foundation's thread carries both). Nothing here is merged into `main`.

**What works (checked 2026-11-09 in the Simulator with real Haiku turns, protocol 4):** sub-agents
as live cards with their runs, pictures (yours and Claude's) and Mermaid diagrams drawn as on the
Mac; and the
Mac's threads and transcripts live, Claude's reply streaming in as the Mac's Claude Code writes
it; sending, steering, stopping; queued messages sent now or taken back; permission cards; Claude's
questions answered (several questions, several choices, or your own words) or skipped; plans
approved into a mode or sent back with feedback; MCP servers' questions accepted or declined;
pictures sent with a message; a new thread in a project; model, effort and the project's
permission mode; rename, pin, settle and bring back, delete; a tool call's whole output; the
phone reconnecting by itself when the Mac app restarts; reaching the Mac over Tailscale from
anywhere (see Tailscale below).

## The MVP goal

**An iPhone app, running in the Simulator, that shows the Mac's threads and transcripts live.**

- Local network only. The Simulator shares the Mac's network, so it reaches the Mac at
  `127.0.0.1`. No Tailscale, no pairing yet: Tailscale is the last step, once everything
  else works (see [Post-MVP](#post-mvp)).
- It started read-only, over a development server that read the database; acting and
  streaming came with the foundation's engine and server ([remote.md](remote.md)), which the
  phone now uses.
- Performance and iOS-quality design count from the first screen, as they do on the Mac.

## How it got data before the foundation landed (history)

This server is gone: `yh-server` replaced it, inside the Mac app, speaking the same messages
plus live state, actions and streaming (see [The server](#the-server) below).

A small development server, **`yh-devserver`** (`crates/yh-devserver`), reads a data folder's
`harness.sqlite` read-only and serves it over a WebSocket. The app writes the database as it
works (a running turn's rows at least once a second), and every row write bumps the `rev`
counter, so the server polls `max(rev)` and sends the rows that changed.

```mermaid
flowchart LR
  subgraph Mac
    App["YourHarness Next (dev build)\nreal Haiku turn or the extreme preset's fake claude"]
    DB[("scratch data folder\nharness.sqlite (WAL)")]
    Dev["yh-devserver\nread-only, polls rev"]
    App -->|writes| DB
    DB -->|reads| Dev
  end
  Sim["iOS Simulator: YourHarness Mobile"] <-->|"JSON over WS\n127.0.0.1:7878"| Dev
```

- **Never the real data folder.** Like every development run, it points at a scratch folder
  (a `cp -c` clone of a preset), and opens it read-only anyway.
- **What it can't know:** `running` and "waiting on you" live only in the app's memory. The
  MVP shows a thread as active when its rows changed in the last few seconds.
- **Granularity:** text arrives in the chunks the app saves (about once a second), not token
  by token. The foundation's `TextAppended` change brings real streaming.
- **It is temporary.** Its messages use the names and shapes [remote.md](remote.md) plans for
  `yh-proto` (`ThreadUpserted`, a thread snapshot, row changes), so moving the app to
  `yh-server` later changes the address, not the app. When `yh-proto` exists, the dev server
  uses its types or goes away.

### The wire (MVP)

JSON text frames, one message each, tagged with `type`. Unknown types and fields are ignored
on both sides.

| Direction | Message | What it carries |
|---|---|---|
| server → app | `hello` | protocol version, server name, data folder name |
| app → server | `subscribe_app` | — |
| server → app | `threads` | every project and thread (id, title, project, updated, pinned, settled and when, the thread that started it) |
| server → app | `thread_upserted` / `thread_removed` | one thread changed or went away |
| app → server | `subscribe_thread { thread, limit }` | the thread to watch (one at a time in the MVP) |
| server → app | `snapshot { thread, first_seq, count, rows }` | the newest `limit` rows |
| server → app | `rows_changed { thread, rows }` | rows added or changed since the last poll, by `seq` |
| app → server | `page { thread, before_seq, limit }` | earlier rows, answered with `page_rows` |

Rows carry the `entries` columns the phone draws: kind, text, tool name, a trimmed tool input
and result (the full result stays on the Mac), error, notice style, date, turn end, changed
files. Sub-agent records are left out of the MVP.

## The app

- **Stack:** native iOS 26, SwiftUI for everything but the transcript, which is a
  `UICollectionView` (the Mac taught us that a SwiftUI lazy list pinned to the bottom stutters
  under streaming). Liquid Glass and native navigation come with SwiftUI.
- **Client:** plain Swift for the MVP: `URLSessionWebSocketTask` and `Codable`. The shared
  Rust client core (`yh-client` through UniFFI, also the way to Android) is a post-MVP
  decision, taken when offline caching or Android makes it pay. The wire is the contract, so
  the client can be swapped without touching the views.
- **Where:** `mobile/ios/`, the Xcode project generated by XcodeGen from `project.yml` (the
  `.xcodeproj` isn't committed), bundle ID `com.mdovhopo.yourharness.mobile`, no third-party
  packages.
- **Screens:**
  1. **Connect:** the server address (`ws://127.0.0.1:7878` by default, or `YH_SERVER` at
     launch), connection state, retry with backoff.
  2. **Threads:** grouped by project, newest first, pinned on top, threads an agent started
     under theirs, settled folded away (last settled first, as on the Mac); title, time, and a
     live dot when rows are changing.
  3. **Transcript:** user messages, Claude's replies as markdown (headings, lists, code blocks,
     inline code, links), thinking folded, each tool call one line (name, target, failed),
     notices; follows the bottom while you're there, earlier pages as you scroll up.
- **Rules carried over from the Mac:** changes applied at most once a frame, splicing only the
  rows they touch; markdown parsed off the main thread and cached per row; only recent rows
  held; nothing that changes often in a view that's always there.
- **Rows are measured, not self-sized** (`RowLayout.swift`, `TranscriptLayout.swift`): each copy
  of a row is styled and measured once, in the background, into a height and the frames of its
  pieces; the layout stacks those heights (a running sum, a binary search for what's on
  screen) and cells only set frames. A page of earlier rows is measured before it's inserted,
  so the scroll position is corrected exactly. The first version (compositional layout with
  estimated heights, Auto Layout cells) spent 40% of the main thread solving sizes while
  scrolling.

## Milestones

| | What | Done when |
|---|---|---|
| ✅ **M0** | `yh-devserver`: the wire above, read-only, polling `rev`; tests against a temp database | `cargo test -p yh-devserver`; a WebSocket client sees rows arrive while a dev app runs a Haiku turn on the same scratch folder |
| ✅ **M1** | App skeleton: XcodeGen project, connection, thread list live | Simulator screenshot shows the preset's threads; a new thread made on the Mac appears |
| ✅ **M2** | Transcript: `UICollectionView`, row kinds, markdown, follow-bottom, paging | A Haiku turn on the Mac shows up on the phone as it runs, checked by screenshots |
| ✅ **M3** | Speed and polish: the extreme preset's 20 huge threads, light and dark, Dynamic Type, VoiceOver names | No hitches in Instruments while a 32,000-row thread updates; a design pass |

M0 to M2 were checked on 2026-11-09 with real Haiku turns in a test copy of the app: the phone
opened the working thread on its own (`YH_SELECT=active`) and drew the reply as it grew, about
once a second, following the bottom. `cargo run -p yh-devserver --example watch` prints what the
phone gets, one line a message.

M3, measured in the Simulator (iPhone 17 Pro, 60 Hz) on the extreme preset:

| | Before (self-sizing cells) | After (measured rows) |
|---|---|---|
| Flinging up through "Huge 02" (32,297 rows), late frames | 8.5% | 1.2% |
| Longest update applied | 45 ms | 5 ms |
| Watching a thread while the Mac streams all 20 | 0.39% late, applies 6–10 ms | 0.17% late (none after opening), applies 3–4 ms |

The Mac app streaming those 20 threads with the dev server reading alongside: 120 fps, 99.4% on
time. Still slow: opening a thread's first frame (about 130 ms, nearly all the navigation push's
own work, first time) and launch (about 100 ms). The Simulator isn't a phone: these need a
check on a real ProMotion iPhone (120 Hz, an 8 ms frame) once there's a signed build.

Test hooks: `YH_PERF=1` prints `PERF` lines every 5 s (frames, late frames, the worst frame,
time spent applying the Mac's changes, and off the main thread making rows ready, Markdown included:
`prep`); `YH_SCROLL_PROBE=<s>` flings the open transcript upward
that long, then prints how far it got; `YH_SELECT_DELAY=<s>` opens `YH_SELECT`'s thread that much
after launch (`OPEN`, `SHOWN` lines). `scripts/mobile.sh --log <file>` keeps what the app prints.
To see where the main thread's time goes: `xcrun xctrace record --template 'Time Profiler'
--device <simulator id> --attach YourHarness --time-limit 15s --output <trace>`. To stream the
20 threads, run the app's perf phase on the same clone: `YH_PERF=<dir> YH_PERF_PHASES=stream-all
YH_NO_CLAUDE=1` with the preset's fake `claude` first in `YH_PATH` (as `scripts/perf-run.sh` does).

## The server

`yh-server` runs inside the Mac app when it's started with `YH_SERVER=<port>`: on `127.0.0.1`
only, with a token (`YH_SERVER_TOKEN`, or made up and printed as `SERVER <url>`; `YH_SERVER_NAME` names
it for phones, so two test copies on one Mac tell apart). The thread list
comes from the database; a watched thread's rows come from the engine as Claude writes them:
the engine's snapshot when the phone opens a thread, told in order with the changes that follow,
then each changed row, whole, at most every 50 ms. The phone takes them as before (newest `rev`
wins), so streaming needed no new message. `cargo run -p yh-server --example yh -- <url> watch`
prints what a client gets.

### Running it

```sh
scripts/preset.sh extreme                     # or any preset → test-harness-root/<name>
cp -c -R test-harness-root/extreme /tmp/yh-mobile-data
# the Mac app (a test copy, never your real data) with its server:
open -g -n --env YH_BACKGROUND=1 --env YH_DATA_DIR=/tmp/yh-mobile-data --env YH_PATH="$PATH" \
  --env YH_SERVER=7878 --env YH_SERVER_TOKEN=phonetest --stderr /tmp/mac.log "<test app>"
YH_SERVER="ws://127.0.0.1:7878/?token=phonetest" scripts/mobile.sh   # build, boot a Simulator, launch
YH_SELECT=active scripts/mobile.sh --no-build --screenshot /tmp/phone.png
```

Screenshots come from `xcrun simctl io booted screenshot`, which captures the Simulator only
and never asks for screen recording. Never `screencapture`.

### Phones on this network (pairing)

Settings → Phone on the Mac: **Let phones connect** (saved as `phonesEnabled`) starts a second
server on every network address, stopped again when it's turned off. Its port is 47878 (unassigned at
IANA, no known app's default; 7878, the first choice, is registered to Opswise and is Radarr's
default), 7878 on a Mac whose phones paired with 0.1.3; when it's taken the next nine are tried, and
the one it got is kept (`phonesPort`) and carried in the pairing link. `YH_PHONES_PORT` for tests.
It shows the Mac's address and a QR code of a pairing link,
`yourharness://pair?host=<ip>&port=<port>&code=<code>&name=<Mac>`. The code is random, works
once, for 10 minutes; New Code replaces it. A phone connects with `?pair=<code>&device=<name>`,
the server answers `hello` then `paired` with a token of the phone's own, and the phone keeps
`ws://<ip>:<port>/?token=<token>` from then on. The Mac keeps only each token's SHA-256
(`phoneDevices`), lists the phones paired with when each was last seen, and Forget ends a phone's
connection and its token. The phone pairs by scanning the code with the Camera app (it opens
`yourharness://`), with Scan the Mac's Code in the app (VisionKit), or by pasting the link on the
Macs page; a new install starts on Pair with Your Mac. A used or old code says Couldn't Pair and
leaves an earlier pairing with that Mac as it was. Each Mac has a lasting ID (`macID`, kept with its data),
sent in `hello` and in the pairing link (`&id=`): the phone keeps one entry per Mac, so pairing again
or reaching it at a new address replaces the old one, and two saved entries that turn out to be the
same Mac (Macs saved before the ID) become one when it connects. The phone has one too (`phoneID`,
sent as `device_id` when pairing): the Mac replaces that phone's entry instead of adding one. Checked:
the same Mac paired again on another port, then twice, left one entry on each side. A thread made from the phone (the list's one ✎ opens a sheet for
the first message, its project picked there, the last one used on that Mac first; nothing is made until it's sent) isn't opened on
the Mac: the Mac stays on what you have open, the new thread in its sidebar with an unread dot. Plain
WebSocket on the Wi‑Fi (not encrypted); over Tailscale, WireGuard encrypts it.

### Tailscale

With Tailscale connected on the Mac (`yh_server::tailscale`: the CLI's `status --json`, read off the
main thread at start and every 15 s while phones may connect), the pairing link and every `hello`
carry `hosts`: the Mac's Wi‑Fi addresses, then its MagicDNS name (`mac.tailXXXX.ts.net`; the 100.x
address only when MagicDNS is off). The phone keeps a Mac's hosts with it (`Saved.hosts`, updated by
each `hello`, so phones paired before learn the tailnet name the first time they connect on Wi‑Fi)
and on every connect opens a socket to each at once, keeping the first to say `hello`; the Macs page
shows the address in use with "· Tailscale". **Why the name, not the address:** iOS's App Transport
Security counts only private ranges as local, not the tailnet's 100.64/10 (plain `ws://` to it
fails with -1022), and an ATS exception can't name an IP, so the app has an exception for `ts.net`
and its subdomains; WireGuard already encrypts that way. `wss://` with `tailscale cert` would need
the tailnet's HTTPS turned on: later, if ever needed.

The server listens on every address as before (only the tailnet's, `100.x`, with **Over Tailscale
only** in Settings → Phone, saved as `phonesTailscaleOnly`; it follows the address when Tailscale
comes back, and waits while it's down). A connection from the tailnet's ranges is checked with
`tailscale whois` before its token: only devices logged in as the Mac's own tailnet user get in,
others get 403 ("This device isn't logged in to Tailscale as you."). Over Tailscale only, anything
off the tailnet is refused too. Test hooks: `YH_TAILSCALE=0`, `YH_TAILSCALE_STATUS=<status.json>`,
`YH_TAILSCALE_WHOIS=<{"<ip>": user id}>`, `YH_PHONES_TAILSCALE_ONLY=1` (not saved). The phone prints
`ROUTE <Mac> via <host>` and `CONNECT <host> failed: …` for each try that didn't work.

Checked 2026-11-10 against this Mac's tailnet: the Simulator paired from a link whose Wi‑Fi address
was dead (`10.255.255.1`) plus the `ts.net` name, over Tailscale, and showed the threads; the `yh`
client paired over `100.78.55.9` (`whois` saying it's you), was refused with a faked other user,
and still got in over Wi‑Fi; Over Tailscale only listened on `100.78.55.9` alone (Wi‑Fi refused)
and a Haiku turn sent over the `ts.net` name streamed its reply back. Checked by the user the same
day with 0.1.4: the real iPhone on cellular, the Mac on Wi‑Fi, end to end.

Test hooks: `YH_PHONES=1` (on at launch, not saved), `YH_PHONES_LOG=1` (prints `PHONES pair
<link>`), `YH_PHONES_BIND=127.0.0.1` (listens on loopback only: with the Mac's firewall on, listening
on the network asks to accept incoming connections, which a test must never put on screen; this
Mac's firewall is off, so the tests here used the network address), `YH_SETTINGS_TAB=phone`; on the
phone `YH_PHONE_PAIR=<link>` (paired with at launch, as opening the link does; `simctl openurl`
puts an "Open in YourHarness?" alert up instead). Checked 2026-11-09: the QR code decodes to the
link (CoreImage's detector); the Simulator paired over 192.168.50.73, reconnected with its token
after a restart, got Couldn't Pair for the used code with the earlier pairing kept; the Mac listed
it after a restart. Server test: `a_phone_pairs_with_a_code_and_is_cut_off_when_forgotten`.

### Syncing little (protocol 16)

Protocol 16 names what a Mac does beyond its number in `hello.features`; the phone uses only what's
listed, and an older Mac lists nothing (the phone then works as before). The Mac compresses every
connection the phone's WebSocket offers to (permessage-deflate, docs/remote.md), whatever the phone.

- **`list_hash`:** `threads`, `options` and `automations` carry a `hash` (and the last of each batch
  of `thread_upserted`/`thread_removed` a `list_hash`); the phone keeps them with its cache and sends
  them back in `subscribe_app`. What matches isn't sent: the list comes as `threads_same`, only
  what's working now. The list's hash covers what doesn't change as threads work, so streaming
  doesn't move it. Pull to refresh asks again on the open connection.
- **`known_rev`:** a snapshot of a thread nobody's working in carries `saved_rev`; the phone keeps it
  with the thread's cached rows (saved as soon as a snapshot lands) and sends it back as
  `known_rev`, getting only rows saved since: none when nothing changed. A busy thread's snapshot
  has none, and the phone resumes as before.
- **`slim`:** a thread opens with its last 40 rows (any Mac honours `limit`) and pages 100 at a time.
  With `slim`, those rows come cut for the transcript: a tool call's input as the one field the phone
  shows (yh-server's `slim.rs` keeps the phone's own pick, `ToolSummary.target`, and `model`; paths
  whole, for Open File), no result but its length, thinking as its first 200 characters; replies and
  `show_media` whole. Opening a cut row (`row.slim`) asks for it whole (`tool_result`, which carries a
  thinking row's `text`), with a spinner. Diagrams are asked for when they're drawn on screen, not when
  a row is laid out.
- **`subagent_from`:** a sub-agent's sheet, polled every 2 s while the run goes on, asks only for the
  steps from the last one it holds (`from_step`; it may have its result now) and joins them on
  (`first_step`, step numbers that stay put as the Mac's log of the newest 200 moves on). A run it holds
  that's over isn't asked for again (any Mac).
- **`media_width`:** a picture is asked with the screen's width in pixels; the Mac sends one wider
  scaled down (JPEG, quality 80) when that's smaller, HEIC and the rest as they are. Pictures and
  diagrams (as the Mac sent them) are kept on disk (100 and 20 MB, the least used let go), so a
  relaunch doesn't ask again, and whatever was asked of a connection that dropped is asked again on
  the next `hello` (any Mac).
- **`commands_table`:** `subscribe_app { compact_commands }` gets `options` with each distinct slash
  command once (`command_table`) and each project's as places in it (`project_commands`); the hash is
  the whole message's, so `list_hash` skips it either way.
- **`patches`:** `subscribe_thread { patches }` gets a reply that only grew in a tick as the text added
  (`rows_patched {seq, rev, at, text}`, `at` its text's UTF-8 length before); everything else, and every
  row's last copy, whole. The phone's receive drain keeps the replies it has seen (`PatchShadow`) and
  makes each patch the whole row there, so Markdown is still made off the main thread once a batch; one
  that doesn't follow on asks for the thread again from what's held. Deflate already takes repeated
  copies of a short row; patches pay on rows past its 32 KB window.
- **`automation_changes`:** `subscribe_app { automation_changes }` gets automations whole once, then as
  `automations_changed { paused_all, hide_threads, upserted, removed, hash }`: each changed or new one
  (in place, new ones at the end) and each removed, worked out in the client's outbox against what it
  last sent (or held, when its hash matched), so changes waiting for a slow phone go as one. A list
  whose order moved goes whole.
- **Markdown made again only where a reply changed (any Mac):** a reply over 2 KB is cut into its
  top-level pieces (`Markdown.pieces`: before a paragraph or heading after a blank line, outside code;
  lists, quotes, tables and indented lines stay with what's before; a link reference definition or HTML
  leaves it whole), each parsed once and kept (`Markdown.cache`, by text and the reply's files), so a
  reply growing parses only its end. The same blocks as parsing it whole, checked at every point a
  reply may have reached (`MarkdownTests`). A reply that's one long paragraph is still parsed whole.
- **Connection health (any Mac):** the phone pings its Mac every 20 s and on every network change
  (`NWPathMonitor`), and gives the socket up when no pong comes within 2.5 s or a send fails; a Mac
  waiting to be tried again is tried at once on a network change or a return to the app. In the
  background the socket is closed (the Mac stops writing to a phone that can't read), and opened again
  on return, where the hashes and `known_rev` make that a few hundred bytes. A Mac not on screen tries
  again at most every 60 s, the one shown every 8 s.
- Swift unit tests: `scripts/mobile-test.sh` (a Simulator of their own, unsigned).

### Syncing less again (zstd and lean features)

Five more features in `hello`, each used only when listed (an older phone or Mac gets what it got
before; an older phone never asks for them):

- **`zstd`:** the phone connects with `?codec=zstd` and the Mac answers in binary frames from one
  zstd stream per connection (level 15, an 8 MB window, `yh-server/src/zstd_codec.rs`): each frame
  is one flush of the stream, its messages joined by newlines, so a frame inflates only after the
  ones before it (the phone's `ZstdStream`, zstd 1.5.7's decoder vendored in `mobile/ios/Vendor/zstd`;
  a frame that doesn't inflate drops the connection, which starts the stream over). What the phone
  sends stays text. Every outbox drain goes as one frame, and a drain waits a moment for what
  follows (`linger`): what's read as it comes (a reply's text, a message, the open thread's live state)
  0.3 s; a turn's steps alone (tool calls, thinking, notices), the list and the rest 1 s; replies
  and browser frames not at all
  (`YH_PHONES_LINGER_MS`, 0 for none). The long window takes what deflate's 32 KB can't: a row sent
  again, a snapshot of rows seen before, the list again. `YH_PHONES_ZSTD=0` on the Mac, or the
  `zstdOff` default on the phone, falls back to permessage-deflate.
  A connection's stream outlives it: the Mac's first frame, a text frame outside the stream, is
  `zstream { id, resumed }`; when the connection ends the Mac parks its encoder (10 minutes, the 4
  newest, `zstd_codec::Parking`) and the phone keeps its decoder (`ZstdHeld`, the connection that
  won, once its reading ended). The next connection asks `zstream=<id>&zat=<bytes inflated>`; when
  that's the phone's own stream and it read all of it (`zat` is what went in), both go on with it
  (`resumed`), so the list and the open thread sent again cost little; anything else is a new stream.
- **`threads_live`:** `subscribe_app { threads_live }` gets what's working in threads (`running`,
  `waiting`, `jobs`, `active`, and `updated_at` when it moved) as `threads_live { live }`, every
  thread's newest in one message per drain, instead of each thread whole as `thread_upserted`. A
  count of background jobs moving between non-zero numbers while the thread works (the phone draws
  it working, not the count) isn't sent; the next change carries it.
- **`threads_delta`:** with `threads_delta`, a list hash the Mac remembers (the last 64 lists) is
  answered with `threads_delta { upserted, removed, live, hash }`, what changed since, instead of the
  whole list.
- **`lean_rows`:** `subscribe_thread`/`page { lean }` get rows without what the phone doesn't use
  (`id` but an automation's, `date`, `turn_ended_at`, `tool_is_error: false`), thinking as its first
  line (120 characters at most, `slim` when cut, so a tap asks for it whole), and a row whose new copy
  draws the same (only `rev` or `text_length` moved) isn't sent again; slash commands' descriptions
  come cut to 120 characters (two lines of the menu). The open thread's `live` goes with its context
  as the whole percent the phone shows, and not again when it would draw the same. Any phone: diagrams' paths are written to a
  tenth of a point, and a tool's whole input (`tool_result`) without `\/` escapes.
- **`settled_later`:** `subscribe_app { settled_later }` gets a whole list with every thread not
  settled and each project's 5 newest settled ones; `threads.settled_more` counts the rest per project
  (kept with the phone's cache). The Settled shelf counts them and ends in Show N More, which asks
  `settled_threads { project }` (answered `settled_threads { project, threads }`, added to the list);
  Search asks for every project's (`project` left out), since it matches titles on the phone. A delta
  or `threads_same` keeps what's held, so the rest are asked for once.
- **`commands_later`:** `subscribe_app { commands_later }` gets `options` without the slash commands
  (most of their bytes: every skill's description), with `commands_hash`, what they hash to. Typing
  `/` in a composer asks `commands { hash }` when the phone's differ (none held, or another hash),
  answered `commands { command_table, project_commands, hash }` (cut as `lean_rows` cuts them), or
  `same: true` when its hash still matches. The phone keeps both hashes with its cache; until the
  answer comes the menu offers what it holds (`/btw` always).

### An action sent again

Every action carries an `id`, a new UUID for each, and is answered by `done` with it. A connection
that drops may have taken the action with it, or only its answer, and the phone can't tell which.

- **`resend`:** an action sent again with the same `id` gets the first one's `done` and isn't done
  twice (`yh_server::answered`). The Mac remembers the last 4,000 for a week in `actions.jsonl` in its
  data folder, shared by the phones' server and the command line's. It writes a line before doing one
  and another with the answer. One that arrives again while it's being done waits for that answer. One
  cut off by a crash is answered with an error that says to check, since nobody knows whether it was
  done. Only IDs of 32 characters or more: `yh` numbers its actions `yh1`, `yh2` on every run.
  `browser_input` is taken each time.
- **`done` means saved:** the app answers once what the action changed is on disk (`Library::saved`,
  `EngineHandle::saved`; 35 to 40 ms, most of it the 30 ms that gather saves).
- **The phone** (`Unanswered`) sends what's unanswered again after each `hello`, in order, if the Mac
  has `resend`: up to 10 minutes later, Stop up to 30 s (a later turn isn't the one you saw), a page's
  input never. What's too old is given back: the message to its composer, with a line saying to check.

Checked by `yh-server`'s `a_dropping_connection_loses_and_doubles_nothing` (cuts right after sending,
mid-message and before, two servers at once, servers restarted) and by killing the app 0 to 60 ms after
a message or a new thread was sent, 14 times: nothing lost, nothing done twice.

### Pull requests

Each project's header on the phone has a PR button (projects with no threads show too, as on the
Mac). It asks the Mac `pulls` (protocol 5), which reads the project's repos' open PRs as its project
page does (`yh_core::workspace`, `gh`/`glab`, `YH_MOCK_PULLS` in tests), aside on a thread of its own,
kept a minute (`fresh` asks again; pull to refresh). The sheet lists Needs Your Review, Yours and
Others, each stack together on a rail, with draft, review, conflicts, behind, auto-merge and merge
queue badges and the checks' state; chips filter the sections and drafts (kept between launches).
A PR opens its review page (below); long press copies its link. Hooks: `YH_PHONE_PULLS=<project name>` (its sheet
open; filters reset), `YH_PHONE_PULLS_HIDE=others,drafts`, and `YH_WAIT=<s>` for `yh … raw`. Checked
with mock PRs (a stack of three, one for review, a draft, conflicts, auto-merge) and real `gh`.

### Reviewing a PR

A PR's link tapped in a thread (or in a side chat, or a row of the PRs sheet) opens its review page,
pushed over the thread instead of the browser, when the Mac speaks protocol 6; with an older Mac the
link opens in the browser as before. Any form of the address works (`…/pull/12/files#r3`): it's read
as `https://host/owner/repo/pull/12` (`PullLink`). The phone asks `pull { url }`; the Mac answers
`pull { url, pull }` from `gh pr view --json …`, `gh repo view` (how the repo merges, its default
first) and `gh api …/pulls/<n>/comments` (comments on lines of code), three calls at once, aside
(`yh_server::pulls::detail`; GitLab: `glab mr view` and its notes, the pipeline as one check). The
page: state, title, branches, size, labels; the review decision, the checks summed up and whether
it can merge (conflicts, behind, blocked, ready, auto-merge on); the checks, failing and running
first, each opening its run; the description and the conversation (comments, reviews with their
verdict, code comments with their file and line) as markdown, GitHub's template HTML left out, long
ones folded. It's asked again every 20 s while checks run, and on pull to refresh. The merge bar
offers the repo's methods (Squash and Merge, Rebase and Merge, Merge), or Merge When Ready
(`gh pr merge --auto`) when GitHub wouldn't merge it now; a confirmation first, then `merge_pull`
(an action: `done`, then the page read again). Safari and Copy Link in the toolbar. The thread
stays watched under the page. Hooks: `YH_PHONE_OPEN_PULL=<url>` (pushed over the open thread),
`YH_PHONE_MERGE=<method>[:auto]` (pressed and confirmed once the page is read); on the Mac,
`YH_MOCK_PULLS`' object form serves the page (its `mergeMethods`, `codeComments` and `files` stand
in for `gh repo view` and `gh api`) and merging only prints `PULL merge <url> <method>`.

The page's Files section lists what the PR changes (added, removed, renamed, modified; lines added
and removed; how many code comments each has), from `pull_files`: the Mac reads `gh api
…/pulls/<n>/files` a page of 100 at a time (`glab api …/diffs` for GitLab, counted from the diff)
and keeps the diffs ten minutes. A file opens its diff, pushed: `pull_patch { url, path }`, the
file's hunks (2 MB at most), split into lines (`DiffLine.parse`) as the frame is decoded, off the
main thread. Lines are numbered as in the file (removed ones as before), added green, removed red,
each hunk headed by its line and the function it's in; code comments under the line they're on,
those on lines outside the diff at the top. Lines wrap or scroll sideways (the toolbar's button, kept
as `diff.wrap`); the bottom bar steps to the previous and next file. Huge and binary files (the forge
gives no diff) say so, with the forge's Files page a tap away. Hooks: `YH_PHONE_PULL_FILE=<path or
index>` (that diff opened), `YH_PHONE_DIFF_WRAP=0|1`, `YH_PHONE_PULL_SCROLL=files`.

### The thread's browser

The thread's browser on the Mac (the one Claude drives, docs/browser.md) is shown on the phone
(protocol 7). It's the same browser, streamed as pictures, not a second one on the phone, so you
see what the agent sees and do things in its tabs. The globe in a thread's toolbar pushes it over
the thread, which stays watched beneath. A `localhost` link tapped in a reply (`LocalLink`) opens
there too: `browser_input { open }` makes a tab in the thread's browser on the Mac, then the page is
pushed.

- **Wire:** `watch_browser { thread, width }` (one per client; `width`: the most pixels across it
  can use, the screen's longer side up to 1600), `unwatch_browser`. The Mac answers `browser
  { thread, state }` (tabs, the shown one, back and forward, the page's size in CSS pixels,
  Take Control, whether a field has the focus, a waiting dialog) when it changes, and
  `browser_frame { thread, tab, seq, width, height, data }`, a JPEG of the shown tab. The phone
  acks each one it draws (`browser_ack { seq }`), and the next goes out only then, so a slow link
  gets fewer pictures and never a queue of old ones (a lost ack is given up on after 5 s).
  `browser_input { id, thread, input }` carries `tap`, `scroll`, `text`, `key`, `navigate`,
  `back`, `forward`, `reload`, `open`, `select_tab`, `close_tab`, `size` and `dialog`, answered
  with `done`.
- **On the Mac** (`browser/remote.rs`, `yh_server::browser::Hub`): watched browsers are kept from
  being closed for idleness and reopen their saved tabs, as the panel showing does. The shown tab is
  captured with `takeSnapshot` and encoded off the main thread with ImageIO (quality 0.6). A capture
  runs every 100 ms while the page changes or the phone acts, every 300 ms for 15 s after, then once
  a second. A frame identical to the last is dropped, so a page that sits still costs nothing. Taps
  are the agent's clicks (real events, not taking the keyboard from the composer), scrolls scroll
  what's under the point in the page, text is `insertText:`, keys are the agent's `press`. Measured:
  a 1512×982 page at 1200 px is about 28 KB a frame. Both servers share the hub.
- **On the phone** (`Browser.swift`): the picture is fitted and pinned to the top. A tap clicks
  (with a ripple where it went), one finger scrolls the page (with a little coasting after a
  flick), two fingers pinch and pan the picture. A field focused by your tap brings up a keyboard
  whose typing goes to the page (`KeyInputView`: Return, Delete, Tab, the arrows and Escape as
  keys). The bar has back, forward, the address (an address or words to search for) and reload;
  More lists the tabs, closes one, opens a new one, and sets the page size (This Phone lays the
  page out at exactly the phone's page area, so it reads like a phone page; Tablet, Laptop, or
  fitting the Mac's panel). Alerts, confirms and prompts show as alerts. In the background the
  phone stops watching, and starts again when back.
- **Shown when Claude opens a page:** a client with a thread open gets `browser_summary { thread,
  summary }` (pages open, the shown one's address and title, and `opened_at`, when the agent's
  `open` or `navigate` last went somewhere), at `subscribe_thread` and when it changes. The Mac
  reads every browser twice a second for it; no pictures. A page opened after the thread did shows
  the browser beside the conversation on an iPad (an inspector column, made only while it shows,
  so it streams only then) and offers it on an iPhone, in a card above the composer ("Claude
  opened a page", Show, gone after 20 s). The globe has a dot while pages are open, and toggles
  the column on an iPad.
- **Hooks:** `YH_PHONE_OPEN_BROWSER=1` (pushed over the selected thread), `YH_PHONE_BROWSER=tap:x,y;
  type:text;key:Enter;scroll:dy;size:phone;go:url;back;keyboard` (after the first picture, 1.5 s
  apart), and `YH_OPEN_LINK=1` on a `localhost` link; `BROWSER watch`, `BROWSER frame n WxH` lines.
  On the Mac, `BROWSER phone …` for each input. `yh <url> browser <thread> <seconds> [out.jpg]
  ['{"kind":"tap","x":10,"y":20}'…]` watches without the phone, acking each frame and saving the last.
- Checked 2026-11-10 in the Simulator against a test copy: taps counted on a test page, a field
  tapped and typed into from the phone's keyboard, scrolling, This Phone, and a real Haiku turn
  whose reply held `http://localhost:8765/`, tapped on the phone, opened on the Mac and shown.
- **Not yet:** binary frames (base64 costs a quarter more), sending only the parts that changed, a
  video codec while things move, the phone's own WKWebView through the Mac as a proxy (native
  scrolling, but a second browser, not the agent's), and the element picker.

### The thread's files

A thread's folder on the Mac (its worktree, or its project's folder) is readable from the phone, never
written (protocol 8; `yh_server::files`, `Files.swift`). The folder button in the thread's toolbar
pushes **Files**:

- **Changed**: `changes { thread }` → `changes { files, branch }`, from `git status --porcelain -z
  --untracked-files=all --no-renames` and `git diff HEAD --numstat` (new files counted by their lines;
  before the first commit, against the empty tree). Read when shown and again when a turn ends. A
  file opens its diff, `change_patch { thread, path }` (`git diff HEAD -- path`, or `--no-index
  /dev/null path` for a new one, the header cut off), drawn by the PR review's diff view
  (`PullDiffLines`), stepping to the previous and next change.
- **All Files**: `list_dir { thread, path }` → `dir { entries }`, a folder at a time as on disk
  (`yh_core::files::list_dir`, as the Mac's tree), folders pushed; what git ignores is dimmed
  (`ignored`, from `files::list` kept 30 s, `Folders`).
- **Go to File**: the `files` query `@` uses (20 best matches).
- **A file**: `read_file { thread, path, from, count, known }` → `file { page }`: `count` lines from
  `from` (1000 by default, 5000 at most) of `total`, each with its colours from `highlight_line`
  (`spans`, `[start, end, kind]` in UTF-16 units, made into an `AttributedString` as the frame is
  decoded). The first 8 MB of a file is read, lines over 2000 characters cut (with a `note`); the
  last six files read are kept while unchanged, so paging reads a file once. Pictures come whole
  (base64, up to 6 MB), binary files as their size. The viewer is a `LazyVStack` of every line;
  a line not read yet asks for its page as it shows. Find in File reads the whole file first (up to
  100,000 lines), then steps through the lines that match. Every 3 s while it shows, the phone
  sends `known: <modified>`: an unchanged file answers `unchanged` and nothing else, a changed one
  its first page, and the phone drops what it held and reads the pages in view again.
- **Links**: the server adds `files` to each reply row it sends (snapshots, pages, streamed
  changes): the thread's files the reply names, found by the Mac's `Linker` (`file_references`,
  the same rules as the Mac's links: an exact path, an absolute one inside the folder, or a name
  only one file has, with `:12`, `:12-20`, `#L12`). The phone links each where it's written as a
  whole word (`yh-file://open?path=…&line=…`) and pushes the viewer at those lines. A Read, Edit or
  Write row's sheet has Open File.
- **Nothing outside the folder**: every path is joined to the folder, resolved (`..` and links
  followed) and must still be inside it, or the answer is "That's outside the thread's folder."
  (tested with `/etc/hosts`, `../../etc/hosts` and a link to `/etc`).

Hooks: `YH_PHONE_OPEN_FILES=changed|all|<folder>` (Files pushed over the selected thread),
`YH_PHONE_CHANGE=<path or index>` (that change's diff), `YH_PHONE_FILES_QUERY=<words>` (typed in Go to
File, `GOTO` line), `YH_PHONE_OPEN_FILE=<path[:line]>` (as a link does), `YH_PHONE_FILE_FIND=<words>`
(`FIND` line), `YH_PHONE_FILE_WRAP=0|1`; `DIR`, `FILE`, `FILE changed`, `CHANGES` lines. `yh <url> raw
'{"type":"read_file",…}'` prints `DIR`, `FILE`, `CHANGES` and `CHANGE PATCH` lines, and a row's
`files`. Checked 2026-11-10 in the Simulator against a test copy: a Haiku turn started from the phone
edited `src/main.rs` and made `notes.txt`; its reply's `src/main.rs:6` and `notes.txt` were links,
Changed listed both (+1 −1, +2) with the edit's diff, All Files dimmed `target/`, `main.rs` opened at
line 6 coloured, a 2,600-line file paged in and found `line 2500:`, and `notes.txt` edited on the
Mac while open showed its new line on the phone.

### Other agents (Antigravity)

Protocol 11. A thread says which agent it runs on (`agent`, none for Claude). `options` carries
`agents`: each other agent a new thread can run on, with its own models and its default model
(`yh_server::Source::agents`, from `antigravityModels` and `antigravityDefaultModel`, so only once
the Mac has listed them). `limits` carries `agents`: each agent's limits by model group, with its
plan (`antigravityUsage`, `antigravityPlan`). `new_thread` takes `agent` and `images` (pictures
with the first message). An unknown agent is refused.

On the phone, New Thread is a form of choices (Project, Agent, Model, Effort for Claude only,
Permissions) and the chosen agent's limits, with the thread composer's `MessageField` at the
bottom: Attach Pictures, the field with voice input, and Send. What's typed, its pictures and the
choices wait per project when the sheet closes unsent. A thread on Antigravity shows the agent in
the list row and the subtitle; its settings list Antigravity's models and no effort. The Usage page
lists each Mac's Antigravity groups after Claude's subscriptions.

Hooks: `YH_PHONE_NEW_AGENT=antigravity|claude` (the sheet's agent, and `YH_PHONE_NEW_THREAD`'s),
`YH_PHONE_NEW_IMAGE=<picture>` (attached in the sheet, sent with `YH_PHONE_NEW_THREAD`), and a
`NEW THREAD sheet:` line with what the Mac offered. `yh <url> watch` prints `OPTIONS agent …` and
`LIMITS antigravity …`. Checked 2026-11-21 in the Simulator against a test copy on a clone of a
data folder that had Antigravity's settings saved. The sheet offered Antigravity with Gemini 4 Neon as its
default and its Gemini limits. A Haiku thread started from the phone with a picture described the
picture. An Antigravity thread started from the phone was saved with `agent: antigravity` and its
reply streamed back.

### On your own iPhone or iPad

`scripts/mobile-device.sh [device]` builds the app signed with your Apple team, installs it on a
connected device and opens it. Once, before the first run:

1. Xcode → Settings → Accounts → + → Apple ID, and sign in. A free account works (apps signed with
   it run for 7 days, then run the script again); the paid Developer Program's account lasts a year.
2. Select the account, Manage Certificates… → + → Apple Development.
3. Connect the iPhone or iPad by cable, unlock it, tap Trust This Computer.
4. On the device: Settings → Privacy & Security → Developer Mode → on (it restarts).
5. `scripts/mobile-device.sh`. The team comes from your certificate (`TEAM=<id>` to pick one); if
   the bundle ID is taken under a free team, `BUNDLE_ID=com.<you>.yourharness`.
6. First launch: if iOS says the developer isn't trusted, Settings → General → VPN & Device
   Management → your Apple ID → Trust.
7. On the Mac: Settings → Phone → Let phones connect; on the phone: Pair with Your Mac → Scan the
   Mac's Code (allow the camera), then allow Local Network when iOS asks. Both on the same Wi‑Fi.

### TestFlight

`scripts/testflight.sh` archives a Release build signed for distribution (automatic signing,
your team from the Apple Development certificate) and uploads it with the account Xcode is
signed in to, or an App Store Connect API key (`ASC_KEY_ID`, `ASC_ISSUER_ID`, `ASC_KEY_PATH`)
for CI. The version is the repo's `VERSION`, the build number the commit count, so each upload
goes up. Builds are for internal testers only (`testFlightInternalTestingOnly`: no Beta App
Review; external testers would need it, and a reviewer can't use the app without a Mac running
YourHarness). `ITSAppUsesNonExemptEncryption` is false, so no export-compliance question per
build. The icon is Next's (night blue) for local builds and TestFlight; only the App Store build
takes `APP_ICON=AppIcon` (graphite). `DRY=1` stops at the exported `.ipa`. Checked 2026-11-10:
the dry run signs with an App Store profile for `com.mdovhopo.yourharness.mobile`.

## Post-MVP

Recorded here so the MVP stays small. Roughly in order; Tailscale last.

1. ✅ **Acting from the phone** over `yh-server` (protocol 2, the Mac app with `YH_SERVER=<port>`):
   the composer sends, steers into a running turn and stops; your queued messages can be sent
   now or taken back; permission cards are allowed or denied, plans approved or kept; the list
   shows threads working and waiting on you. Checked 2026-11-09 with real Haiku turns in `ask`
   mode, sent from the phone: a Write card allowed from the phone (the file written) and one
   denied (no file, the step marked failed). Stop checked too (a long reply cut off from the
   phone, "Interrupted" on both). Not checked by hand yet: send now and withdraw (the same path). Still answered on the Mac: Claude's questions with choices
   (the protocol has allow or deny only) and MCP servers' questions. Not in the protocol yet: a
   new thread in a project, model, effort and mode. Test hooks: `YH_PHONE_SEND=<text>`,
   `YH_PHONE_ANSWER=allow|deny`, `YH_PHONE_ANSWER_DELAY=<s>` (3), `YH_PHONE_STOP=<s>` (Stop that long
   after the thread starts working), doing what the buttons do;
   `DONE <action>` lines when the Mac answers.
2. ✅ **Real streaming**, true `running` and "waiting on you" state: rows from the engine as
   Claude writes, whole, at most every 50 ms. Checked 2026-11-09: a Haiku reply sent from the
   phone grew paragraph by paragraph on it, in a thread that started empty (which first showed
   a bug: rows arriving with none shown were dropped).
2b. ✅ **The whole app from the phone** (protocol 3), each checked with a real Haiku turn sent
   from the phone: a two-question card with a multi-select answered (`Zed, Vim` and `macOS`
   reached Claude); a plan made in Plan mode set from the phone, approved into Accept Edits (the
   file written, the project's mode changed); an MCP server's form question accepted (a test
   server, `pick_color`, got its default back); a picture read by Claude ("BLUE 42"); model and
   effort set; a queued message removed, another sent now (the command interrupted, the reply
   to it given); a 13,892-character result fetched whole; pin, rename, settle, bring back,
   delete; a new thread from the list's New Thread; the Mac app restarted mid-session, the phone
   back on its own. Test hooks: `YH_PHONE_NEW_THREAD=<text>` (with `YH_PHONE_PROJECT=<name>`; `YH_PHONE_COMPOSE=<draft>` only
   opens the sheet; `YH_PHONE_NEW_MODEL`, `YH_PHONE_NEW_EFFORT` are chosen in either),
   `YH_PHONE_CHOOSE=<label>[,<label>]` (answers Claude's question; `YH_PHONE_ANSWER=deny` skips
   it), `YH_PHONE_PLAN=approve:<mode>|keep:<feedback>`, `YH_PHONE_MCP=accept|decline`,
   `YH_PHONE_SET=model=…,effort=…,mode=…`, `YH_PHONE_QUEUE=<text>` with
   `YH_PHONE_QUEUE_ACTION=now|remove`, `YH_PHONE_PHOTO=1` (a made-up picture with
   `YH_PHONE_SEND`), `YH_PHONE_WHOLE=<seq>`, `YH_PHONE_THREAD_ACTIONS=pin,rename:<title>,settle,unsettle,delete`.
3. ✅ **A real phone on the local network** (2026-11-09): Settings → Phone, paired by QR code, a
   token for each phone (see "Phones on this network"). Still to come: found by Bonjour when the
   Mac's address changes, the token in the Keychain rather than the app's settings, encryption.
4. **Notifications:** APNs sent straight from the Mac with the app's key (no relay for personal
   use), Allow and Deny on the lock screen, a Live Activity for a running turn. Needs the
   Apple Developer Program account.
5. ✅ **Composer extras:** photos (2b), voice (5c), and, with protocol 5, slash commands and `@`
   files: typing `/` lists the project's commands as Claude Code reported them (`/btw` always,
   `/mcp` left out: a Mac sheet), filtered as you type; `@` asks the Mac for files in the thread's
   folder matching what follows. A tap writes it in. Hooks: `YH_PHONE_DRAFT=<text>` (in the field
   at launch; `/` or `look at @no` shows the list), `SUGGEST n: …` lines. Protocol 15: while
   Claude works Send steers or queues as the Mac's Settings → General → Sending says
   (`queue_while_working` in `options`; Send shows a clock when it queues), and a long press on
   Send offers the other one (`timing` on `send`). ↑ to recall sent messages is Mac only: the
   phone has no hardware-keyboard handling.
   **Any file** (feature `uploads`, 2026-12-07): where the Mac's hello lists `uploads`, the
   paperclip offers Photo Library and Choose Files (the system's document picker, any type,
   several at once). A picked picture still goes as a picture; anything else goes whole as
   `uploads: [{name, data}]` (base64) on `send` and `new_thread`, at most 40 MB a message
   (`MAX_UPLOAD_BYTES`; the Mac's WebSocket takes 64 MiB frames for it). The Mac writes each to
   `attachments/phone/<uuid>/<name>` in its data folder (cleared after a week) and hands the
   paths on as files attached on the Mac are: copied in with the thread's attachments, Claude
   told where they are. Waiting files show as chips (symbol, name, size, remove). An older Mac
   gets the photo button only. Hook: `YH_PHONE_ATTACH_FILE=<path>[:<path>]` (attached as
   Choose Files would, sent along by `YH_PHONE_SEND`; `ATTACH file|picture <name> <bytes>`
   lines). `AttachUITests` taps the menu, the picker and a chip's remove. Checked 2026-12-07 in
   the Simulator: a `.csv` and a `.md` sent from the phone, Haiku read both and answered from them.
5e. ✅ **Protocol 17: the Mac's defaults.** `options` carries `defaults`: the agent the Mac's new
   threads start on (`newThreadAgent`), Claude's model and effort from Settings → General
   (`defaults`); an agent's own default model is its `default_model` (the Mac's choice for it,
   `antigravityModel`, else its last session's). They're sent again when they change. New Thread
   starts on that agent with Model and Effort on Default, named as the Mac will run them
   ("Default (Haiku 5.5)", "Default (Low)"), and sends none, so the Mac applies its own; a
   thread's settings menu names its defaults the same way. Choices are kept per project only
   while a draft waits with them; an empty New Thread starts from the Mac's defaults again.
   With several Macs, each Mac's own. `NEW THREAD sheet: … Mac defaults …` logs them.
5d. ✅ **Protocol 5, checked 2026-11-09 in the Simulator against the Mac test app**:
   - **The dock** (iOS 26 tab bar): Threads, Usage, Mac (address, status, protocol; what the
     server sheet was) and, in the corner circle, New Thread (Search was there until 2026-12-07:
     threads are started more often than searched); hidden inside a thread, where the composer is.
     `YH_PHONE_TAB=usage|mac|search|newThread`. New Thread is a tab of its own, not a sheet: its
     screen (Mac when every Mac is listed, project, agent, model, effort, permissions, the message,
     focused) with the dock hidden, × back to the tab before; sent, Threads shows and the thread
     opens once the Mac has made it. `scripts/mobile-ui-test.sh` taps through it for real
     (XCUITest, against a Mac test app on the `extreme` preset with its fake `claude`).
   - **Search**, the magnifier at the top right of Threads, in a sheet: titles matched on the phone,
     then the Mac's full-text index ("In Conversations", the words found in bold); a result closes it
     and opens its thread. `YH_PHONE_SEARCH=<words>` (with `YH_PHONE_TAB=search`).
   - **Usage limits** on the Usage tab, not on the thread list; a window whose reset time has
     passed says so instead of showing an old figure as current. Since 0.1.8 `limits` carries the
     `subscription` they belong to (`{plan, email, org}`, from the Mac's `claude auth status`;
     one per Mac for now), and the tab has a section per subscription across every connected Mac,
     the shown one first: Macs signed in to the same account share a section, each window its
     freshest reading.
   - **The Mac's battery** in its row on the Mac tab: `power` (`{percent, charging, plugged_in}`, read
     from IOKit every 30 s by `yh-server`'s `power.rs`), after `limits` and when it changes; never sent
     by a Mac without one. Additive since 0.1.11, so no protocol bump: older phones ignore it.
   - **Can't reach your Mac**: until the phone has connected once, an empty state with the
     address, Try Again and Server Settings in place of an empty list.
   - **Side chats** (`/btw`, or the toolbar's bubbles): a sheet with the side chat's rows drawn by
     the same transcript, asked through `ask_aside`; the server follows a `side:<thread>` beside
     the thread a client watches, until the sheet closes (`unsubscribe_thread` with `thread`).
     Checked with a real Haiku turn from the phone. `YH_PHONE_ASIDE=<question>`.
   - **Only the open thread streams.** Measured with `yh <url> listen 40 [thread]` while another
     thread wrote 300 words: a client with only the list open got no rows, 5 status updates
     (1.7 KB); one with the thread open got 62 row updates (63 KB). Each update carries the whole
     growing row; sending only what was appended would cut that, later.
   - **Resuming** after a reconnect: `subscribe_thread` with `known` (the rows held), the snapshot
     starting a little before them, merged by content (a restarted server numbers `rev`s anew),
     so only what changed is drawn again: `RESUME from 0: 0 changed, 2 new` after a Mac restart
     with a turn in between.
   - Found doing it, fixed: a thread the phone opened before the Mac did lost its Claude session
     (the engine made its run for the snapshot with none, then ignored the app's `Open`), so the
     next message started a new conversation and its side chat saw nothing. `Open` now fills in a
     missing session and the app keeps a session it knows (engine test
     `a_snapshot_first_keeps_the_session_the_app_tells`); a phone send after a Mac restart
     resumes the same session.
5b. ✅ **Sub-agents, pictures and diagrams** (protocol 4), checked 2026-11-09 with a real Haiku
   turn sent from the phone: a sub-agent's card updated live ("Working · general-purpose · 1 tool
   use · 30k tokens" and what it was running) and opened a sheet with its status, numbers, what it
   was asked, its steps and report; a picture Claude showed with `show_media` drew in the
   transcript and opened full screen, as did one sent from the phone (from the Mac's attachments
   folder); a Mermaid flowchart in the reply drew as the Mac draws it (the Mac's painter, moved to
   `yh_core::diagrams::paint`, recorded by the server as paths and labels in colour roles) and
   opened at its own size to scroll and zoom. Wide ones too small to read say "Tap to zoom". A kind
   the Mac doesn't draw stays code. Test hooks: `YH_OPEN_ROW=Agent` (the newest sub-agent's sheet),
   `YH_OPEN_PICTURE=1`, `YH_OPEN_DIAGRAM=1`. Links in replies open in Safari on a tap, written
   out web addresses too (the labels don't follow links themselves: `RowCell` finds the one under
   the tap); `YH_OPEN_LINK=1` opens the last one on screen, printing `OPEN link <url>`.
5c. **Voice input** (built 2026-11-09; new engines 2026-11-20): a mic in the message field, always
   there; tap to dictate, tap again (or Send) to stop. Two engines, Settings → Voice Input →
   Transcribe On (`dictation.engine`, `Dictation.swift`):
   - **iPhone** (the default): iOS 26's `SpeechAnalyzer` with `SpeechTranscriber`, on the device,
     words written into the field as you speak (volatile results replaced as they settle). Its
     language (`dictation.language`, the phone's own by default; a picker over
     `SpeechTranscriber.supportedLocales`) is downloaded by iOS the first time (`AssetInventory`;
     the mic shows a spinner, "Getting dictation ready…"). Only the microphone is asked for. Where
     `SpeechTranscriber.isAvailable` is false (older phones, the Simulator) the old
     `SFSpeechRecognizer`, which also asks for Speech Recognition.
   - **Mac** (protocol 9): the recording, converted to 16 kHz mono 16-bit, sent when you stop as
     `transcribe` and written out by the Mac's voice model (docs/voice.md); `transcript` comes
     back under the same key ("Writing out on your Mac…"). Send while dictating only stops: the
     words land in the field to send. A Mac older than protocol 9 falls back to the iPhone's.
   Checked: the Mac path end to end in the Simulator (`YH_PHONE_DICTATION=mac` with
   `YH_PHONE_DICTATE_FILE`: 5.4 s of speech, Parakeet on the Mac, the sentence word for word).
   Not checked: the iPhone engine, which the Simulator doesn't offer and the old recognizer's
   permission `simctl` can't grant; check it on a real iPhone. `YH_PHONE_DICTATE_FILE=<audio>`
   writes a file's words into the field through the engine in use (`YH_PHONE_DICTATION=mac|phone`
   over the setting), printing `PHONE dictated (<engine>): …` (`say -o x.aiff "…"` makes one).
6. **Richer transcript:** ✅ a tool row opens in a sheet (an edit as a line diff, a write's
   content, a command and its output, other inputs pretty-printed, the result's first 2000
   characters), thinking opens in full, your messages and replies copy with a long press, or open
   in Select Text to select any part (a `UITextView`: SwiftUI's `textSelection` on iOS copies only
   the whole text, so the row sheets use `SelectableText` too; `YH_SELECT_TEXT=<n>` opens the
   newest reply's, n characters selected, printing `SELECT text …`)
   (`YH_OPEN_ROW=<tool name|thinking>` opens the newest such row). Sub-agents, Mermaid, images and
   full output came with protocols 3 and 4, search across threads with 5. Still to come: Find
   in a thread, opening a search hit at its row.
7. **Shared Rust client core** (`yh-client`, `yh-ffi` through UniFFI): `yh-core`'s markdown
   so both apps render the same, an offline cache in SQLite; then **Android** in Compose over it.
8. ✅ **iPad layout** (2026-11-09): the thread list beside the open thread (a split view in the
   Threads tab, when the width is regular; the dock on top), every orientation. Checked on an iPad
   Pro 13" Simulator: `YH_SIM=ipad scripts/mobile.sh …` makes and uses one. Found doing it: the
   thread screen was an empty view until it appeared, and an empty view never appears in a split
   view's detail, so it never opened its thread; it has a base view now. Still to come: widgets, a
   share extension into a thread, Shortcuts.
9. ✅ **Several Macs** (2026-11-09): the phone keeps a list of Macs (`Fleet`, one `Store` each), all
   connected; a Mac not shown gets only its thread list and statuses, so switching is instant and
   the Threads tab's badge counts threads waiting on you on the others. With more than one, the
   Threads title is the Mac shown, inline, its menu listing each Mac with how it's doing ("Connected
   · 1 waiting on you · 1 working") to switch to; the Mac tab lists them (tap to show, swipe to
   forget, add by address). Each Mac keeps its own open thread. Only the Mac shown watches a
   thread: a screen shown again for a moment as a switch takes it down used to pull the thread's
   rows once more. Checked with two Mac test copies (7979, and 7980 named "Mac Studio" with a Write
   card waiting): badge, menu, list; switched mid-run, the first Mac's thread then streamed a reply
   and the phone got none of it (`UNWATCH`, then `rows=0`). Hooks: `YH_SERVER=<a>,<b>` (Macs, not
   saved), `YH_PHONE_MAC=<index>` (shown at launch), `YH_PHONE_SWITCH=<index>` (shown 6 s later),
   `YH_PHONE_ADD_MAC=<address>`; `WATCH`, `UNWATCH` and `MAC` lines.
   **Show All Macs Together** (Settings, the gear at the top of Threads: `SettingsSheet`, which also
   holds Wrap Lines for diffs and files, a way to the Mac tab and the version; `YH_PHONE_SHELVES=open` opens every Settled shelf in the thread list (screenshots); `YH_PHONE_SETTINGS=1` opens
   it at launch. Off by default, it takes two or more Macs; saved as `threads.allMacs`): Threads lists every Mac's projects in one list (`Fleet.mixedSections`), a
   project of the same name on several Macs as one section, each row naming its Mac; a row opens
   its thread on its own Mac, which becomes the one shown, the list keeping its place. New Thread
   and a shared project's PRs ask which Mac; the tab's badge goes, what waits is in the list.
   Checked with two test Macs (7979 "MacBook Pro", 7980 "Mac Studio", same preset): merged list,
   a Mac Studio row opened from it (`MAC Mac Studio`, `WATCH Mac Studio …`). Hooks:
   `YH_PHONE_ALL_MACS=0|1` (not saved), `YH_PHONE_OPEN_ON=<index>:<thread title>` (opened as its
   row does, 6 s after launch).
10. ✅ **Tailscale:** the tailnet's MagicDNS name in the pairing link and `hello`, the phone
    trying every address at once, `tailscale whois`, Over Tailscale only (see Tailscale above).
    `wss://` with `tailscale cert` left for later.
11. ✅ **What's still running:** the open thread's `live` carries `jobs` (background commands,
    long foreground ones, watches, background sub-agents with what each is doing; a running
    sub-agent's own commands as `agent`, counted on its row), shown above the composer as the
    Mac's strip does. Each has `started_at` in whole seconds, so it goes out again only when
    something starts, ends or says something new: the clocks tick on the phone
    (`Text(…, style: .timer)`), and no output is read for the phone. The list gets `jobs` per
    thread (background commands and sub-agents), drawn as an hourglass once its turn is over.
    The app in the background unwatches its thread (and side chat) and picks up from the rows
    held when back (`AWAY`, `BACK` lines), so the Mac streams nothing nobody sees. Checked
    2026-11-10 with a Haiku turn leaving two `sleep`s in the background: hourglass in the list,
    both in the strip with ticking clocks, then the Settings app opened and YourHarness again.

12. ✅ **Turns Claude starts itself, and loops (protocol 14):** a row whose id starts with
    `auto-` is a marker where Claude went on by itself (a job's end, a loop's tick, a thread it
    started reporting back): drawn as a quiet line between hairlines, not your bubble (older
    phones show it as a short message). `loop` on a thread and on `live` says a `/loop` is
    waiting for its next run: `next_at` (whole seconds, so it goes out again only when the loop
    changes) and `detail` (how often, why). The list shows a loop badge counting down, the
    thread a Loop card above the composer with the countdown and Stop (`stop_loop`, as the
    Mac's strip does). Both clocks tick on the phone (`Text(…, style: .timer)`).

### What the phone needs from the protocol

To raise with the foundation before its F2 settles `yh-proto`:

- ✅ **Resume** on reconnect, not only a fresh snapshot (protocol 5's `known`).
- **Big tool output trimmed on the wire**, with a query for the rest; thumbnails for images.
- ✅ **Uploading attachments** (`uploads`), and **registering a device's push token**.
- **`Attention` with its reason and request id**, so a notification can answer a card
  without opening the app.
- **Answering Claude's questions** (`AskUserQuestion`) with the chosen options, not only allow
  or deny; a **new thread** in a project; **model, effort and mode**.
- If the phone ends up on a Rust client core, typeshare's Swift output isn't needed for it.
