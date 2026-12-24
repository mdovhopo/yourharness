# Backend and UI, fully separate

Status: agreed 2026-12-24, its three decisions made by the user. Stage 0 is done, stage 1 under way. It rests on
docs/web-ui-feasibility.md (what was tried and measured) and finishes what docs/remote.md began.
It replaces the private bridge and phase 4 of docs/web-ui.md.

## Goal

YourHarness becomes a **backend** that does the work and **clients** that show it. The Mac app is one
client, as the phone and `yh` already are.

It's done when all of these hold, each checked by a test or a run, not by opinion:

1. The Mac app's crate can't reach storage, agents or the state code: it doesn't compile if it tries.
2. The app does everything it does today against a backend in another process.
3. The same app works against a backend on a Linux VM, with nothing shared but the connection.
4. A client can lose its connection at any moment without losing or repeating anything you did.
5. Quitting the app stops nothing: threads, bots and automations go on, and opening it again shows them.
6. A new UI needs only the protocol: no change to the backend, no Rust.

Not in this plan: rewriting the UI, a redesign, several people sharing one backend.

## Where we are

Measured on 1.0.4. 1.0.5's changes don't alter the picture.

| | Today |
|---|---|
| Already free of the UI | `yh-core`, `yh-engine`, `yh-channels`, `yh-server`, `yh-proto`, `yh-cli` |
| Backend logic inside the app | `yh-app/src/state`, 16,800 lines. Runs headless already with a 313-line stand-in for GPUI (the spike) |
| The views | `yh-app/src/ui`, 32,900 lines, holding the state objects themselves |
| What views call to change things | 107 methods: 29 have a message, 19 are the window's own business, **59 have none** |
| What views read | about 95 methods and 50 public fields of the state, 20 settings, 72 `yh-core` functions, the database in 6 places |
| Tied to this Mac's disk or apps | 17 UI files |

Two findings make it easier than it looks:

- **`state/thread.rs` is already a client.** It keeps a copy of the engine's rows for drawing, and only
  three places in the backend's code read that copy. It moves to the app's side almost whole.
- **The phone already uses the hard part**: lists, transcripts, streaming, cards, catching up after a
  drop, files, diffs, PRs. The desktop has to use the same messages, then add what's missing.

## Decisions (the user's, 2026-12-24)

1. **Today's GPUI app is the first full client.** It's used daily, so the split is proven by real work,
   and remote works without waiting for a new UI.
2. **Threads don't stop when you quit the app.** On the desktop the backend comes inside the app and runs
   by itself: nothing to install, start or know about.
3. **Several backends in one sidebar.** Every ID knows its backend from the start; the sidebar shows more
   than one from stage 5.

## Target

```mermaid
flowchart LR
  subgraph Client["Clients"]
    App["Mac app: views, view state, Mac things"]
    Lib["yh-client: connection, resends, mirrors"]
    Phone["iPhone app"]
    CLI["yh"]
    New["a future UI"]
    App --> Lib
  end
  subgraph Back["Backend: one binary, Mac or Linux"]
    Server["yh-server: connections, pairing, outbox"]
    State["yh-state: threads, projects, bots, automations"]
    Engine["yh-engine, yh-core, yh-channels"]
    Server --> State --> Engine
  end
  Lib <-->|"yh-proto"| Server
  Phone <-->|"yh-proto"| Server
  CLI <-->|"yh-proto"| Server
  New <-->|"yh-proto"| Server
```

| Crate | What's in it | May depend on |
|---|---|---|
| `yh-proto` | Messages and versions, nothing else. Generates TypeScript, later Swift | nothing of ours |
| `yh-text` (new, out of `yh-core`) | Pure functions both sides need: markdown, find, clock and limit labels, diagram layout. No files, no processes | nothing of ours |
| `yh-client` (new) | Connect, reconnect, resend, typed requests, mirrors as plain data. No GPUI, so `yh` uses it too | `yh-proto` |
| `yh-app` | Views, view state, `platform.rs`, the browser pages | `yh-client`, `yh-proto`, `yh-text`, the mic part of `yh-voice` |
| `yh-state` (new, out of `yh-app`) | Today's `state/`, without `thread.rs`'s view half | `yh-engine`, `yh-core`, `yh-channels`, `yh-voice`, `yh-rt` |
| `yh-rt` (new) | The small runtime from the spike, with GPUI's call names | nothing of ours |
| `yh-backend` (new) | The binary: starts state and server | all backend crates |

## The contract

These rules are what keep it separate after the work is over.

1. **One protocol for every client.** No private side door for the Mac app, not even locally.
2. **Only additions.** A message never changes meaning. New things are named in `hello`'s feature
   list, which exists already, and a client uses only what's listed. Each side states the oldest
   version it accepts, and the app says in words when one is too old.
3. **Every action has an ID and an answer.** The backend remembers recent IDs with their answers, on
   disk, so a resend after a drop or a restart gets the first answer and does nothing twice.
4. **State is pushed by topic with a revision** (the list, one thread, a project's PRs, Usage…).
   Reconnecting asks for "what changed since".
5. **The backend can ask the client too**: show a page, open a link, notify. It names what it needs,
   clients say what they offer, and with nobody there it gets a clear "no" rather than a hang.
6. **No path crosses as something to open.** Content crosses. A path is only text to show, unless
   `hello` says both are on the same Mac.
7. **The client may know nothing.** Killed and reopened, it loses only what's typed and not yet saved.

## What goes where

| Today | Goes to | Note |
|---|---|---|
| Selected thread, page, panel, inspector, folds, scroll, find | Client | The backend is told what each client is looking at, for unread marks and notifications |
| New threads with nothing sent yet | Client | Made by the first message, as the phone does |
| Undo of delete, settle, pin | Client remembers, backend restores | Deleted rows are purged at quit today. A backend that doesn't quit purges them after a day |
| Drafts | Backend | A message for them; other clients see them |
| Window size, sidebar widths, appearance, open thread, engine of the browser | Client, in a file of its own | Read once from today's settings |
| Models, accounts, bots, automations, titles, memory settings | Backend | Settings go by named, checked keys, never "set anything" |
| Notifications, Dock badge | Backend decides, the app shows | With the app closed, the backend on this Mac posts them itself, and a click opens the app |
| Keep awake, Mac events for automations | Backend, on the machine it runs on | Linux: schedules, files, git and PRs only |
| Voice | Client records, a backend transcribes | `transcribe` is a message already. With a remote backend, this Mac's own does it |
| Browser pages | Client | See stage 5. The agents' tools stay in the backend |
| Files, diffs, pictures | Backend reads, client shows | Finder, Terminal and Quick Look only on the same Mac |
| Bots' tokens | Backend | Keychain on a Mac, a file only you can read on Linux |
| App updates | Client | The backend is replaced once no thread is mid-turn. A remote one is updated on its own |

## Stages

Each stage lands on `main` in small steps and every step can be released. No long branch, and no
second UI to keep alive. S, M, L compare sizes only.

### Stage 0: ready (S)

- **The boundary test** (`crates/yh-app/src/boundary.rs`): counts how often each file of the app reaches
  the state objects, backend crates, saved data, the disk and processes, and how often the state
  reaches into the app, against `boundary.txt`. More than before fails, with what to do. A file at
  zero can't go back. It also checks that no backend crate depends on the app or GPUI.
- **`PERF_REPOS=1`** for the perf run: projects with real git repos and worktrees.
- **Cut-off turns recovered one at a time**, the open thread first, reading a transcript only when there's
  a session file to compare it with, and memory given back after.
- The baseline below.

**Done when** the test runs in `cargo test` and the baseline is written here.

#### Baseline: 1.0.5, measured 2026-12-24

20 huge threads streaming, on this Mac at 120 Hz, one run each:

| | `everything` | `everything`, real repos | `chaos` |
|---|---|---|---|
| Frames on time | 96.9% | 97.5% | 97.4% |
| Worst frame | 120 ms | 88 ms | 90 ms |
| Clicks, median / worst | 17 / 119 ms | 17 / 103 ms | 17 / 88 ms |
| Memory | 288 MB | 305 MB | 287 MB |

The worst click is Settings opening each time. In real use the app held 350 MB after 5 hours.

| Started after a crash with 20 huge threads cut off | Peak | After |
|---|---|---|
| 1.0.5 | 1,541 MB | 771 MB |
| Recovered one at a time | 258 MB | 164 MB |

These had no session files to fill in from. With them the peak is the longest thread's, not all of them together.

What the app reaches across for, at the start: state 2,539 times, backend crates 416, saved data 143, disk
103, processes 17; the state reaches into the app 52 times and holds 22 drawing types.

### Stage 1: a protocol you can trust (M)

- ✅ Remembered action IDs (rule 3), on disk (`yh-server/src/answered.rs`), with the drop test, and
  the phone sending unanswered actions again. Killing the app right after a message showed that `done`
  went out up to 50 ms before the message was saved, so a resend would have been told "done" for a
  message that was gone. Now `done` is sent once it's on disk.
- Every action gets a typed answer, not only "done" or an error.
- Requests from backend to client (rule 5), with a time limit.
- The client picks how often text streams: about a frame locally, 100 ms on the phone as now.
- What a client is looking at, as a message.
- TypeScript generated and checked in; a file of example messages each side must read.
- `yh-client`, used by `yh` first.

**Done when** the drop test (cuts, silent loss, killed backend) runs in CI with nothing lost or
doubled, and the phone's released version still works.

**Worth it alone:** the phone and `yh` stop risking lost or doubled messages.

### Stage 2: the state moves out (M)

- `git mv state/` into `yh-state`, in one commit, so history follows and nobody's work clashes twice.
- Its few reaches into the app (platform, browser, nine UI helpers) go behind one `Host` trait.
- View state leaves `Workspace` for the app; `thread.rs` splits, its view half staying in the app.
- The crate builds two ways, on GPUI's runtime inside the app and on `yh-rt` alone.
- `yh-backend` built and tested in CI on **Mac and Linux** from here on, so neither can rot. Tool
  output is saved with a codec Linux has too; old LZFSE rows stay readable on the Mac.

**Done when** the app behaves as before, and `yh-backend` runs a real Haiku turn with a permission.

### Stage 3: the window becomes a client (L, most of the work)

State and window still share the process, but talk only through encoded messages. One area at a time:

| | Area | Lines | New messages, mainly |
|---|---|---|---|
| **3a** | Window, transcript, thread list, composer, cards, strips | 12,100 | drafts, working folder, agent, workflow, jobs, undo |
| 3b | Right sidebar, toolbar, search, browser panel | 6,500 | repo scans, checkouts, search over everything |
| 3c | Pages: project, memory, usage, automations, bots | 10,100 | memory (board, graph, archive), worktrees and stacks, usage, 24 for bots |
| 3d | Settings, accounts, MCP, phones, resume, import and export | 4,200 | settings by key, 8 for accounts, MCP, state archive as a download and an upload |

**3a is the gate.** It's the part that has to be fast, so it comes first. Against stage 0's baseline:
frames on time within 1 point, no worst frame over 100 ms, thread switch 50 ms median, typed key 20 ms
median. While 3a to 3d run, the main thread carries both sides, so this is the hardest it will be. If
it fails twice, we stop there with stages 0 to 2 kept.

`main.rs`, `probe.rs` and the `YH_*` options move with their area: 57 of them are read in the state
and go with it, the rest act through the same messages as a click.

**Done when** the boundary test counts no state, backend crate or saved data in the app (disk and processes
only for the app's own files), and `yh-app` no longer lists `yh-core`, `yh-engine` or `yh-state`. From then on the compiler guards the line.

### Stage 4: two processes, one app (L)

The backend is a program inside `YourHarness.app`. You never see it:

| When | What happens |
|---|---|
| You open the app | It connects to the backend, starting it if there's none. The window shows what it last held at once |
| You quit (⌘Q) | Only the app closes. Threads, bots and automations go on, so today's question about running jobs goes away. **Quit and Stop Everything** is a second menu item |
| The app is closed and something runs | A small menu bar icon says so, with Open and Stop. Notifications still come |
| Nothing is left to do | With no app, no running thread, no bots and no automations, the backend ends by itself after 10 minutes |
| You log in | If bots or automations are on, it starts by itself. A setting, since macOS tells you about login items |
| The app updates | The new app talks to the old backend (rule 2) until no thread is mid-turn, then replaces it. **Updates stop interrupting threads** |
| The backend dies | It's started again and cut-off turns are recovered. The window stays up |
| You log out or shut down | Turns are saved as at quit today, and recovered next time |

What it takes:

- The app talks over the Unix socket that `yh` uses. One backend per data folder, by a lock.
- **One identity for its whole life.** Tried on 2026-12-24 with a throwaway app: a backend started in a
  session of its own survives the app, and still counts itself in the app's bundle. But macOS holds the app
  responsible for it until the app quits, then the backend itself. Started as responsible for itself
  from the beginning, that never changes. Signed with the app's identifier, or the bots' tokens are refused.
- To try first, on a copy: that folder and other permissions given to the app hold for the backend, that
  it can post notifications, and an update from the current release and back.
- GPUI's runtime leaves `yh-state`.

**Done when** both release checks pass with `PERF_BOTS=1`; a turn goes on through quitting, reopening and
updating the app; either process survives the other being killed; no macOS permission is asked again; all
processes stay under 840 MB; and you've used it for a day on Next.

**Worth it alone:** threads outlive the app, and nothing the backend does can freeze typing or clicks.

### Stage 5: a backend somewhere else (L)

| | What | Done when |
|---|---|---|
| **5a** Install | A Linux build per release, a one-line install, runs as a service, `claude` and `gh` signed in on the server (the sign-in page opens on your Mac) | A real Claude turn on a VM |
| **5b** Connect | Add a server by pairing, over Tailscale first and SSH second. Never open to the internet. Every device listed and revocable | The drop test passes over a real, distant line |
| **5c** Use it | Several backends in the sidebar, offline shown, uploads for files and folders dropped in, "on this server" where Finder can't help | A day of your work against a VM |
| **5d** Browser | Tools in the backend ask a page host for about 50 simple things (load, click, evaluate, capture…), the app being one host. The server's `localhost` reaches the app through the connection. Headless Chromium on the server when no app is there | The browser fidelity run passes against a VM |
| **5e** Look after it | Update, logs, backup and moving a project between backends | An update with turns running loses nothing |

### A new UI, whenever you want one

From the end of stage 3 a new UI needs nothing from the backend. docs/web-ui.md's phase 0 can start
then, on generated types, next to the app you use, with the same backend serving both. Whether to do it
becomes a question about looks, speed of building and memory, no longer about architecture.

## Testing, throughout

- **Conformance:** one suite of recorded exchanges that any backend and any client must pass, `yh-client`
  and the phone's Swift included.
- **Far away on purpose:** the app against a backend in a Linux VM with +120 ms and drops, weekly from
  stage 3a. Whatever secretly shares a disk or a clock breaks there first.
- **Old with new:** each release's backend against the last three released clients, the phone included.
- As now: tests, a real Haiku turn per area, both release checks before a release.

## Risks

| Risk | What we do |
|---|---|
| The window gets slower through messages | 3a first, with numbers and a stop |
| 59 missing messages become 59 hasty ones | Grouped by topic and written down before each area starts, from what the views need |
| Feature work in the same files meanwhile | The move is one commit; an area being converted takes fixes only, the others go on as usual |
| Something works only because both share a disk | The boundary test, then the VM runs |
| macOS asks for permissions again | Tried on a copy before stage 4 is built. If they don't carry over, the backend is started by macOS as the app's own background item instead |
| Work goes on unseen and costs tokens or battery | The menu bar icon, Quit and Stop Everything, and the backend ending by itself |
| A connected device can run commands as you | Tailscale or SSH only, pairing, revocable tokens, a log of who did what. Worth a security review before 5b ships |
| Data damage by two backends | The lock; only the backend opens the database; its format stays readable by older versions |
| The work stalls halfway | Every stage leaves the app better and shippable |

## First steps

1. ✅ The boundary test, the baseline, cut-off turns recovered one at a time (stage 0).
2. ✅ Remembered action IDs, with the drop test (stage 1).
3. The Claude Code updater work, uncommitted in the main checkout, lands before stage 2 moves its files.
