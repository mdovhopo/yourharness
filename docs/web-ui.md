# Web UI: replacing GPUI with Electron and React

Status: optional, on hold. docs/backend-split.md comes first and replaces this plan's private bridge
and its phase 4; a new UI can start after its stage 3. Nothing of the new UI is built.

It started as Solid.js in WebKit. The user then put no freezes first, allowed 500 MB more memory
and asked for the best mature technology, so both choices were measured again (see Decisions).

## The freezes, found

Recorded in the running 1.0.4 app on 2026-12-24 with `sample`, 15 minutes of normal use:

- Opening a thread reads the project's repos with dozens of `git`s. Rust started each with `fork`,
  which locks memory allocation for the whole process, clicks and key presses included. All 17
  recorded slices with long lock waits had `git` in `fork` at that moment; in the worst two the
  window was stuck for the whole second. (Benchmarks were loading the Mac during some of them.)
- Fixed on the branch `fork-stalls`: a project of 64 repos and worktrees held the main thread
  945-970 ms before and 0-5 ms after, 3 runs each.
- The perf runs never showed it because their preset has no real git repos. They need one that does.
- The rest of the busy time was GPUI drawing: 300-720 ms of a 1.5 s slice, with no waits.

It was our backend's bug, not GPUI's, and **a new UI in the same process would have kept it**. So
the backend moves to a process of its own.

## Goal

Everything the app draws becomes one React + TypeScript page in Electron. Rust stays for the
backend, in a process of its own. When it's done, there is no GPUI, gpui-kit or GPUI patch in the repo,
and no feature, saved data or permission is lost on the way.

Not in scope: moving the backend off Rust, a redesign, the iPhone app, Windows or Linux.

## What we already know

This stack was tried in November 2026 (`legacy/web` on the `rewrite` branch, docs/web-experiment.md
there), then dropped for GPUI. What that work and today's app measured, on the `extreme` preset:

| | Web, Nov 2026 (a small part of the UI) | GPUI 0.9.6 (whole app) |
|---|---|---|
| Frames on time, 20 streams | 96.8–98.5% | 97.1% (`everything`), 97.3% (`chaos`) |
| Worst frame | 45–74 ms | 108 ms, 186 ms |
| Peak memory | 300–540 MB, all processes | 339 MB, 254 MB |
| Typed key on screen, median | 10–15 ms | 14–18 ms (Nov 2026 builds) |

The phases differ, so this isn't a head-to-head; phase 0 makes one. What it does say:

- **Smoothness is within reach.** The remaining 50–70 ms frames were WebKit's own style, layout and
  paint, not our event handling (at most 4–6 ms a batch).
- **Memory gets worse.** A web engine adds its own processes. This is the real price of the move.
- **The "collapse" to 23–26% was mostly explained**: WebKit slows the page's process when the app
  isn't frontmost (`BackgroundWebContentRunningBoardThrottlingEnabled`). Turned off,
  `stream-all-scroll` went from 71.5% to 99.1%.
- **Still open:** under scripted scrolling, frames stepped to exactly 60, then 30 a second with the
  CPU low. That looks like a WebKit frame-rate policy; it was never confirmed with real wheel events.

What we gain: real text selection, IME, spell check, VoiceOver and find-in-page behaviour from
the browser engine instead of our own code and patches; CSS; hot reload; UI that can be opened, inspected and
tested in a browser.

## Decisions

| | Choice | Why |
|---|---|---|
| Backend | `yh-core`, `yh-engine`, `yh-server`, `yh-channels`, `yh-voice`, `yh-cli` stay Rust | None of them know GPUI |
| Processes | The backend runs apart from the UI | Whatever stalls there (git, saving, bots) can't hold up a click or a key |
| Host | Electron 45, its version pinned | One engine we choose, not one that changes with macOS; no private settings; menus, notifications, updates and the agents' browser come with it |
| Framework | React 19, TypeScript, Vite | As fast as Solid here, and by far the most mature: components, tools, answers |
| State | `yh-app/src/state` moves to a crate of its own, `yh-state`, behind a small runtime | It uses only about 14 GPUI calls. The one view type in it is `ListState`, in `thread.rs` |
| Components | A mature headless library (Base UI or Radix, picked in phase 0) with the tokens of docs/design.md | Focus, keyboard and VoiceOver done by people who only do that |
| Rows | Rust owns them, the page mirrors them | Measured in November: costs nothing, and saving, search and agents' tools need them there anyway |
| Markdown, highlighting, diagrams | Parsed in Rust as now, sent as blocks | One parser for Mac and phone, off the page's thread, no HTML strings |

Measured on 2026-12-24 on one synthetic page, 20 threads streaming, off screen, 4 s a phase:

| | Thread switch, median | worst | Typed key, median | worst | Memory |
|---|---|---|---|---|---|
| Electron, Solid 1.9.21 (2 runs) | 35, 20 ms | 45, 27 ms | 9 ms | 14 ms | 299, 288 MB |
| Electron, React 19.3.1 (2 runs) | 28, 25 ms | 37, 38 ms | 9 ms | 10 ms | 284, 279 MB |
| WebKit, Solid 1.9.21 (1 run) | 42 ms | 66 ms | 9 ms | 11 ms | 240 MB |
| WebKit, React 19.3.1 (1 run) | 44 ms | 60 ms | 9 ms | 11 ms | 333 MB |

React and Solid can't be told apart here. Electron switches threads faster; typing is the same.
Solid is also between versions: 2.0 is five weeks old and its Vite plugin is a pre-release.

**What Electron costs:** the app grows from 99 MB to about 300 MB; we ship Chromium's security
updates ourselves, every few weeks; and pages in the agents' browser are always Chromium, so today's
WebKit choice goes.

## Shape

```mermaid
flowchart LR
  subgraph UI["Electron"]
    Main["main process: windows, menus, updates, kept thin"]
    Page["page: React views, mirrors of state"]
    Panes["agents' browser: WebContentsView, no bridge"]
    Main --> Page
    Main --> Panes
  end
  subgraph Back["Backend process, Rust"]
    Serve["yh-bridge: requests, patches, types"]
    State["yh-state: Workspace, threads, bots, automations"]
    Engine["yh-engine, yh-core"]
    Serve <--> State
    State --> Engine
  end
  Page <-->|"message port"| Main
  Main <-->|"unix socket"| Serve
```

### The bridge

- **Requests, page to Rust:** typed methods over a private Unix socket in the data folder, as `yh`
  uses today, passed on by Electron's main process. Each gets a reply or an error. Nothing waits
  on another process synchronously: `sendSync` is banned by lint.
- **Patches, Rust to page:** one batch per display frame, streamed text for a row joined, and never
  a new batch while the page is still taking the last. The old `Outbox` worked this way.
- **Bulk data** (pages of rows, pictures, blobs, the app's own files): a custom URL scheme answered
  off the main thread. No localhost port, so nothing else on the Mac can reach it.
- **Subscriptions by topic:** sidebar, one thread, a PR panel, Usage… A page that isn't showing
  something isn't sent it.
- **Revisions:** every topic carries one. After a crash of the page it reloads and asks for
  snapshots; no turn is affected, because nothing of value lives in the page. Drafts are saved in
  Rust as they are now.
- **Types:** Rust structs, reusing `yh-proto`'s where the shape fits, generated into TypeScript
  with `ts-rs`. `cargo test` fails if the generated file is stale. It isn't the phone's protocol:
  the page ships with the app, so it needs no compatibility and can change freely.

### Security

The page shows text written by agents, web pages and strangers on Slack, and it can approve
commands. A script injected into it could run anything as you. So:

- no `innerHTML` anywhere, enforced by lint: text goes in as text nodes, made from Rust's blocks;
- a strict Content Security Policy: only the app's own scripts, no `eval`, no network at all;
- `contextIsolation` and `sandbox` on, `nodeIntegration` off, and a preload that exposes only the bridge;
- navigation refused; links go to the main process, which opens them where they belong;
- the bridge answers the main frame of our own page only;
- agents' pages and HTML previews stay in separate web views with separate data and no bridge;
- a test thread full of hostile markdown, tool output, file names and PR titles runs in CI.

### Speed rules for the page

- Only the newest 160 rows are held, earlier ones on scroll, six transcripts kept, as now.
- `content-visibility: auto` on rows; a streamed delta touches one block of one row.
- Follow-the-end and "keep what I'm reading still" are our code, with tests of their own.
- No sideways-scrolling layer per code block unless hovered or focused: in November they tripled
  the web process's memory and gave 90 ms frames.
- No layout reads during a patch; no animation except opacity and transform.

### The browser pane

Agents' pages become Electron `WebContentsView`s, which replace both of today's engines and the CEF
download. The page reports the rectangle it keeps for them. A view covers what the page draws below
it, so a sheet or popover that would overlap swaps it for a still picture until it closes. Our browser
tools drive it over DevTools, as they drive CEF. `scripts/browser-fidelity/run.sh` must pass.

## How we get there without breaking the app

The new UI is **a second window onto today's app**: Electron connects to the running app's local
socket, so both show the same live state. GPUI keeps running the state underneath until phase 4. That
gives a fair comparison, work on `main` with no long-lived branch, and a fallback until the switch.
Releases don't include Electron until phase 5.

While this runs, the GPUI UI gets fixes only. New UI goes in the web version.

### Phase 0: prove it (the gate)

- Window, bridge, generated types, Vite hot reload in development.
- Transcript, composer, permission card and a plain sidebar. `legacy/web/ui` (Solid) is the reference
  for scrolling and row behaviour, not a starting point.
- A perf preset with real git repos and worktrees, on which 1.0.2 shows the freeze.
- The probe's phases run against either UI; memory counts every process.
- Three alternating 30 s runs per phase against GPUI, one 30-minute soak, and one run in front with
  real wheel events.

**Pass**, with 20 huge threads streaming:

| | Bar |
|---|---|
| Frames on time | at least 97% in every phase, and no more than 1 point below GPUI |
| Worst frame | none over 100 ms |
| Clicks | all under 100 ms, thread switch 50 ms median |
| Typed key | 20 ms median |
| Memory, all processes | 840 MB peak, flat over the soak |
| Real use | a day of the user's own work with no recorded stall over 100 ms |
| Soak | no drop to a lower frame rate |

If it fails and a second round doesn't fix it, we stop, having spent one phase.

### Phase 1: the app you live in

Sidebar (projects, nested and settled threads, bots), the whole transcript (every row kind, folded
work, diffs, tables, diagrams, pictures, find), the composer (pickers, `/` and `@` menus, attachments,
drop, queue and steer, voice), all cards, the jobs and loop strips, ⌘K, menus, shortcuts, undo,
notifications' clicks.

**Done when** you can work a day in it on the Next build without going back.

### Phase 2: right sidebar and browser

PRs, side chat, sub-agents, Files (a 100,000-line file stays under 50 ms a step), Browser with Take
Control, its own window, dialogs and downloads.

**Done when** the PR panel scenarios and the fidelity run pass.

### Phase 3: everything else

Project, Memory (board and graph), Usage, Automations and Bots pages; Settings; MCP; Resume, state
import and export; update cards; the diagram window.

**Done when** the parity list below is all ticked, each item with a snapshot in light and dark.

### Phase 4: take GPUI out

- `yh-state` gets its own small runtime with the same call names (`Entity`, `Context`, `spawn`,
  `notify`, `emit`), so state files change their imports, not their logic. It runs in the backend
  process, without a window.
- Electron starts the backend and starts it again if it dies. Voice, the Keychain and notifications
  each get a home on one side or the other.
- The same bundle ID and signature, so macOS keeps the permissions it gave: tried early in phase 1,
  on a copy, because a surprise here is expensive.
- Delete `crates/yh-app/src/ui` (32,700 lines), four GPUI patches, their part of
  `scripts/vendor.sh`, gpui-kit and CEF.

**Done when** the build has no `gpui` in `Cargo.lock` and phase 0's bars hold again.

### Phase 5: ship

- Both release checks (`stream-all-everything`, `stream-all-chaos`, `PERF_BOTS=1`): no `WRONG`, no
  panic, no `INVALID`.
- Real Haiku turns through every kind of card; VoiceOver, IME, light and dark, resize, sleep and
  wake, two screens with different refresh rates, the page's process and the backend each killed mid-turn.
- Update from the current release and back down again on a copy of real data. Today's updater checks
  the signature and must accept the new app.
- Docs and AGENTS.md rewritten, CHANGELOG, then a pre-release for you, then a minor release.

## Parity list

Worked through file by file, so nothing is forgotten. Lines are today's Rust.

| Area | From `yh-app/src/ui` | Lines | Phase |
|---|---|---|---|
| Transcript | `rows`, `transcript`, `steps`, `working`, `selectable`, `find`, `diagram` | 4,602 | 0–1 |
| Composer, cards, strips | `composer`, `jobs`, `loop_strip` | 3,420 | 0–1 |
| Shell | `root`, `sidebar`, `spotlight`, `thread_toolbar`, `menus`, `undo` | 4,995 | 1 |
| Right sidebar | `inspector`, `browser_panel`, `browser_window` | 5,470 | 2 |
| Pages | `project`, `memory`, `usage`, `automations`, `bots`, `page_kit`, `page_icons` | 9,863 | 3 |
| Settings and sheets | `settings`, `mcp`, `updates`, `state_transfer`, `resume_sheet` | 4,278 | 3 |

Before phase 1, each file is read once and its behaviours written out as checkboxes here, along with
CHANGELOG entries that describe UI. The 200-odd `YH_*` test options are part of parity: those that
act on state keep working as they are, those that act on views are redone against the page.

## Testing

- **Page alone:** Vitest for stores and scroll logic; the page also runs in a normal browser on
  recorded patches, which is how most UI work gets checked.
- **Bridge:** the recorded sessions in `crates/yh-core/fixtures/` go through engine, state and
  bridge; the page's rows must equal the saved ones.
- **Whole app:** the probe and `YH_SNAPSHOT` (`capturePage`, no privacy prompt), then a real
  Haiku turn per feature, as now.

## Risks

| Risk | What we do |
|---|---|
| Memory about doubles | Measured in phase 0 with a hard bar; Settings and other windows let go of their page when closed |
| Chromium's security fixes | Electron updated with each patch release; the fidelity and perf runs decide |
| macOS asks for every permission again | Tried on a copy early in phase 1 |
| Script injection | The security rules above, before any real data is shown |
| Two UIs at once | GPUI gets fixes only, and is deleted in phase 4 |
| Freezes that come from state, not drawing | The backend is its own process, and phase 0 is measured on real repos |
