# Web UI and a remote backend: is it feasible?

Status: investigation, 2026-12-24, on 1.0.4 (`f61fcef`). No product code was changed. The plan it
checks is docs/web-ui.md; the older groundwork is docs/remote.md.

**Answer: yes, and the backend should come out first.** The app's state already runs without GPUI, on
this Mac and on a Linux VM, and an Electron page driving it over a slow connection kept its frames.
What decides whether the foundation is solid is the protocol between the two, which covers about a
quarter of what the UI does today, and which the current plan would make private to one Mac.

## What the goal changes

The long-term goal is a backend on a remote VM that the app connects to as the phone does. So the
desktop app is a **client** that may be on another machine, and three things in docs/web-ui.md
change:

| Plan today | Should be | Why |
|---|---|---|
| A private bridge, "no compatibility" needed | One versioned protocol, `yh-proto` grown, for desktop, phone and `yh` | An app and a VM are updated at different times |
| The backend leaves GPUI in phase 4 | It leaves first, before any new UI | It already works, fixes freezes of its own, and both UIs can use it |
| Only Unix socket on this Mac | The same messages over a Unix socket here, or WebSocket through Tailscale or SSH | One code path, tested every day by local use |

## What was tried

| Question | Result |
|---|---|
| Does `yh-app/src/state` (17,000 lines) build without GPUI? | Yes, with a 313-line stand-in for the GPUI calls it uses. Its files needed no edits on the Mac |
| Does it run headless? | Yes: 20 MB binary, ready in 20 ms with 120 threads. A real Haiku turn through `yh`, its permission allowed from another process, wrote its file and was saved |
| Does it run on Linux? | Yes (Ubuntu 24.04, arm64), after putting Mac-only code behind `cfg` in 5 crates. Turns there used the fake `claude` |
| Is the page smooth with 20 huge threads streaming? | Yes, see below |
| Does it survive a dropped connection? | Yes for reading, **no for sending** (below) |
| Can the agents' browser show the VM's `localhost`? | Yes: Electron `WebContentsView` through an SSH proxy, with hover, clicks, typing, 2× screenshots and separate cookies per project |
| Do macOS permissions carry over? | A backend started by the app counts as the app. The Keychain opens for a binary signed with the **same identifier** and refuses another, so the backend must be signed as `com.mdovhopo.yourharness` |

### Speed, near and far

Electron 45 and React 19 on the `extreme` data, 20 threads streaming, one run each, 3–4 s a phase:

| | This Mac | VM | VM, +40 ms, 50 Mbit | VM, +120 ms, 10 Mbit |
|---|---|---|---|---|
| Frames on time | 99.6–100% | 100% | 100% | 100% |
| Worst frame | 17.5 ms | 9.4 ms | 9.4 ms | 9.4 ms |
| Typed key, median | 8.3 ms | 8.3 ms | 8.3 ms | 8.4 ms |
| Open a thread it holds, median | 17 ms | 11 ms | 9 ms | 11 ms |
| Open one it doesn't, median / worst | 19 / 28 ms | 18 / 26 ms | 99 / 141 ms | 246 / 401 ms |

Distance costs only what isn't held yet. Preloading the threads most likely opened next would hide
most of that. Streaming is 2–4 KB/s and opening a thread 51–59 KB.

**Ten minutes of the same on this Mac:** 120 fps in every phase, worst frame 16.7 ms, slowest click
42.8 ms (475 thread switches, 1,801 typed keys).

**Memory, that run:** Electron 205–333 MB, all processes. The backend ended at 324 MB, mostly
because it started right after a kill: recovering the cut-off turns peaked at 1.1 GB. From a clean
start, 20 streaming turns hold 38 MB. It grows with what they write, then levels off: 80–88 MB of
live data from 800 rows a thread to 2,600 (footprint up to 152 MB). The bar in docs/web-ui.md is 840 MB.

### Losing the connection

At +40 ms, while 20 threads streamed: a clean cut for 10 s, a silent loss, then 5 quick cuts.

- Caught up **184–323 ms** after reconnecting each time, the list included. At the end all 162 rows
  matched a fresh client's, none missing.
- Turns carried on without the client, as they should.
- **A message sent twice with the same `id` is posted twice.** The server doesn't remember ids. A
  client that loses the line before hearing `done` can't tell whether to resend: it risks losing the
  message or repeating it. This has to be fixed first. The phone doesn't seem to resend at all (read in
  its code, not tried).
- The server notices a silent client after 45 s. The app needs its own check (a ping every few
  seconds; 6 s worked here) to say it's offline.

## What the protocol lacks

The UI calls 107 methods that change state:

| | Count | |
|---|---|---|
| Covered by a message | 29 | send, stop, answer cards, model, effort, mode, new thread, pin, settle… |
| Only the window's business | 19 | which page or panel is open: stays in the client |
| **Missing** | **59** | bots 24, accounts 8, limits 3, and 24 in `Workspace`: working directory, agent, drafts, undo, jobs, repo scans, MCP, resume, remove project, phones… |

Not in that count, and also needed: 20 settings the UI reads or writes directly, the memory store (13
calls), and 72 `yh_core` functions called straight from views, some of which read the disk.

Three kinds of code have to be told apart:

- **Moves to the client:** the selected thread, page, panel, inspector, undo prompts, list and scroll
  state. All of it sits in `Workspace` or `ThreadState` today, so two clients would fight over it.
- **Stays on the client's machine:** notifications, Dock badge, microphone, Finder, Quick Look, updates.
- **Assumes the project is on this disk:** 17 UI files, most of all `inspector`, `rows`, `memory`,
  `settings`, `project` and `composer`. With a remote backend each needs an upload, a download, or to be hidden.

## The foundation proposed

```mermaid
flowchart LR
  subgraph Client["Mac app (Electron)"]
    Page["React page: mirrors, view state"]
    Main["main process: connections, Mac things"]
    Pane["agents' browser panes"]
    Page <--> Main
    Main --> Pane
  end
  Phone["iPhone app, yh"]
  subgraph Local["Backend on this Mac"]
    A["yh-server + yh-state + yh-engine"]
  end
  subgraph VM["Backend on a VM"]
    B["the same binary, Linux"]
    H["headless Chromium when no app is connected"]
    B --> H
  end
  Main <-->|"yh-proto, Unix socket"| A
  Main <-->|"yh-proto, Tailscale or SSH"| B
  Phone <-->|"yh-proto"| A
  Phone <-->|"yh-proto"| B
```

1. **One backend binary, many clients.** Each thread has one owner, the backend whose disk has its
   folder (already docs/remote.md's rule). The app can hold several connections, one per backend.
2. **One protocol, versioned.** Rust types generate Swift and TypeScript. Unknown fields are ignored,
   each side says which features it knows, and old clients are told when they're too old.
3. **Every action carries an id, and the backend remembers recent ones** with their answers. A resend
   gets the first answer back.
4. **The client never needs the backend's disk.** Files, pictures and diffs go through messages, even
   locally. A test that runs the UI against a backend with another root folder keeps it honest.
5. **Browser tools talk DevTools to a browser host**, wherever it is: the app's pane while it's
   connected, headless Chromium on the VM otherwise. The Rust tool code (2,300 lines) stays with the
   backend; each DevTools call then costs a round trip, fine for an agent, not for your own mouse,
   which stays local.
6. **Secrets sit behind one interface:** Keychain on a Mac, a file only you can read on Linux.

## Order of work

docs/backend-split.md is the plan: the protocol first, then the state out of the app, the window as its
client, two processes, a remote backend. It's worth doing **even if the web UI is dropped**, and a new UI
can start once the window is a client.

## Found on the way

- **After a crash, every cut-off turn is recovered at once.** With 20 huge threads the Linux backend
  held 1.2 GB; a normal start holds 5 MB. Recover one at a time.
- **The state keeps a second copy of recent rows** for the window (`ThreadState.items`). A backend with
  no window doesn't need it; most of the 80 MB above is likely that and the engine's own copy.
- **Streamed text goes out at most every 100 ms**, fine for a phone, choppy on a desktop. Local
  clients need about a frame.
- **Tool output is saved with Apple's LZFSE.** Linux needs another codec, and a reader for old data if a
  Mac's state is to be moved to a VM.
- **The backend calls Mac tools** in places (`scutil`, `lsof`, `ditto`, `open`, the updater) and
  defaults to a Mac data folder.
- **A menu over a browser pane:** a still picture swapped in is on screen in 21–30 ms (median; the
  slowest took 335–358 ms). A separate view on top couldn't be judged off screen.

## Not tested

- A real `claude` turn on Linux: it needs its own sign-in on the VM, which only you can do.
- A fair comparison with GPUI. The test page draws less than the app: no diffs, folded work, right
  sidebar or menus. Phase 0 of docs/web-ui.md exists for this.
- Real scrolling, a visible window, VoiceOver and IME.
- Loss of packets (only delay and bandwidth were added, on the VM's side), and a real VM far away.
- Today's updater taking an Electron build. Reading its checks says it should, with the same bundle ID
  and team.
- The full browser fidelity run on `WebContentsView`.

The spike, to run again: `test-harness-root/web-ui/feas` (not in git): `spike.patch` over 1.0.4,
`serve.sh`, `client/run.sh`, `client/drop.js`, `browser/` and `lima-scripts/`.
