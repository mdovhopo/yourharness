# Architecture

YourHarness is one native process, written in Rust on **GPUI**, Zed's GPU-drawn UI framework.
It drives the official `claude` CLI, one process per thread, and serves that process tools of
its own. GPUI is there for frames: with 20 huge threads streaming at once the app keeps 95–99%
of frames on time at about 200 MB (docs/performance.md).

## Crates

```mermaid
flowchart TB
  subgraph App["crates/yh-app · GPUI"]
    UI["ui: window, sidebar, transcript, composer, right sidebar, pages, sheets"]
    State["state: entities that own what the app knows"]
    Mac["platform, webview, browser: what only AppKit, CEF and WebKit do"]
    UI --> State
    State --> Mac
  end
  Engine["crates/yh-engine · no GPUI: every thread's run and claude, on its own thread"]
  Core["crates/yh-core · no GPUI"]
  Voice["crates/yh-voice · no GPUI: speech models, the mic"]
  State --> Engine
  State --> Voice
  Engine --> Core
  State --> Core
  Core --> Claude["claude (stream-json)"]
  Core --> Tools["git, gh, glab"]
  Core --> DB[("harness.sqlite, usage.sqlite")]
```

- **yh-core** is everything that isn't drawing, with no GPUI, testable on its own
  (`cargo test -p yh-core`):
  - storage: `db.rs`, `schema.rs`, `library.rs` (projects and threads), `legacy_import.rs`
    (data from 0.0.6 and earlier), `state_archive.rs` (`.yhstate` export and import);
  - Claude Code: `claude.rs` (the process and its stream-json), `thread_run.rs` (a thread's
    events made into rows and live state, told as `RowChange`s; `golden.rs` checks it against
    the recorded sessions), `jobs.rs`, `history.rs` (its session
    files), `recovery.rs` (a turn cut off by a quit or crash), `titles.rs`, `limits.rs`,
    `accounts.rs` (several Claude subscriptions, one `CLAUDE_CONFIG_DIR` each, one per thread),
    `usage.rs`, `plan.rs`, `subagent_record.rs`;
  - what's drawn from text: `markdown.rs`, `links.rs`, `diagrams/` (Mermaid laid out into
    plain geometry), `find.rs`, `clock.rs`;
  - memory: `memory.rs`, `memory_tools.rs`, `memory_agents.rs`, `memory_archive.rs`,
    `memory_stats.rs`;
  - git and forges: `git.rs`, `github.rs`, `gitlab.rs`, `forge.rs`, `stacks.rs`,
    `workspace.rs` (a project's repos, worktrees and PRs), `footprint.rs`, `turn_changes.rs`;
  - automations: `automations.rs` (schedules, next runs, the `automations` setting), `automation_tools.rs`;
  - the rest: `mcp.rs` (the in-app MCP servers' plumbing), `files.rs`, `attachments.rs`,
    `cookies.rs`, `dev_servers.rs`, `agents.rs`, `shell_env.rs`, `updates.rs`.

  Long or blocking work runs on background threads and hands results back through channels.
- **yh-engine** runs every thread's `ThreadRun` and its `claude` on a thread of its own: the
  app sends it `Command`s (send, stop, allow…) and applies the `ThreadUpdate`s it gets back, at
  most once a frame. It asks the app how to start a `claude` when one is needed
  (`NeedsLaunch`), lets idle ones go, and saves rows (docs/remote.md).
- **yh-cli** is `yh`, the command line (docs/cli.md). It talks to the running app over a Unix
  socket in the data folder, in the phone's protocol (`yh-proto`, served by `yh-server`), and
  starts the app when it isn't running.
- **yh-voice** is voice input (docs/voice.md): the speech models Settings → Voice offers
  (`catalog.rs`), their downloads (`download.rs`), the microphone (`mic.rs`), and one thread
  that holds the model in use (`worker.rs`): whisper.cpp on the GPU, Parakeet through
  sherpa-onnx, or macOS's recognizer (`apple.rs`). `yh-app/state/voice.rs` is its entity.
- **yh-app/state** owns what the app knows, as GPUI entities with no drawing. `workspace.rs`
  holds projects, threads, the selection, each thread's `claude` and every request the UI makes
  (send, stop, allow, pin, rename, settle…), and tells views what changed with
  `WorkspaceEvent`s and `notify`. `thread.rs` holds a thread's rows, built from what its `ThreadRun` tells; `pulls.rs`, `jobs.rs`,
  `limits.rs`, `notify.rs`, `updater.rs` (when two accounts on a Mac share the app, only the one it
  belongs to updates it, and what waits next to it is named per account: `updates::held`,
  `staged_path`) and `file_watch.rs` the rest. The tools the app serves
  to agents live here too (`thread_tools.rs`, `harness_tools.rs`). Every change goes through
  state, so saving, search, agents' tools and the screen all see the same thing. Nothing is
  computed in a view.
- **yh-app/ui** draws state and keeps only view state (scroll positions, what's open, hover,
  drafts until sent): `root.rs` (the window and the transcript deck), `sidebar.rs`,
  `transcript.rs` and `rows.rs`, `composer.rs` (with the permission, question and plan cards),
  `inspector.rs` (the right sidebar: PRs, side chat, sub-agents, files, browser), the pages
  (`project.rs`, `memory.rs`, `usage.rs`, built from `page_kit.rs`), `settings.rs`,
  `spotlight.rs` (⌘K), `mcp.rs` (`/mcp`), `menus.rs`, and sheets and smaller views.
- **yh-app's AppKit edge**: `platform.rs` (the NSWindow, real events sent to it, the screen's
  refresh rate, memory and CPU, whether a run can be trusted), `webview.rs` (pages laid over the
  GPUI window: Chromium through CEF, or WKWebViews), Quick Look, notifications, the Dock badge, `keep_awake.rs`,
  `video_thumb.rs`. `probe.rs` is the performance run.
- **GPUI** comes through gpui-kit (GPUI 0.3.11 and gpui-component): inputs, selects, popovers,
  dialogs, tables, charts, menus. Three crates are patched (`patches/`, unpacked into
  `vendor/` by `scripts/vendor.sh`); AGENTS.md says what each patch does.

## Threads and their `claude`

New Thread makes nothing: the thread lives in memory only (`Workspace::pending`, one per
project, not in the sidebar or `harness.sqlite`) until its first message goes, which saves it
(`keep_pending`). Left with nothing typed it's dropped; left with a draft it waits until that
project's next New Thread or the app quits. The phone does the same with a sheet: the Mac makes
the thread only when the phone sends its first message.

A thread that's been talked to has its own `claude` process (`yh_core::claude`), started in
the thread's folder with stream-json in and out, partial messages, the model, effort and
permission mode picked in the composer, and `--resume` with the thread's session once it has
one. Its output is parsed on a reader thread into `Event`s; the main thread takes what's
arrived at most once a frame (8 ms), consecutive deltas of a block joined, and splices exactly
the rows that changed. Permission prompts come as `control_request`s and show as cards above
the composer; questions and plans too. A process with no turn for ten minutes is let go of and
resumed with the next message. A message sent mid-turn steers (joins the turn after the current
step, no `priority`), queues (`priority: "later"`: the CLI holds it until the turn's `result`,
then it starts a turn of its own; the engine ends the first turn with `followed_by` naming it, so
no "finished" notice comes in between) or interrupts (`priority: "now"`): `Timing` in
`claude.rs`. Which of steer and queue ↩ (and the phone's Send) does is the `sendWhileWorking`
setting (`Workspace::send_timing`); ⌥↩ does the other. Stop interrupts. When the app starts after a crash or a quit mid-turn,
`recovery.rs` fills in what the session file has that the saved rows don't.

A thread can run on Google's Antigravity instead (`ThreadMeta::agent`, chosen in the model
picker before its first message). It then gets `agy acp`, Antigravity's official ACP server
(Agent Client Protocol: JSON-RPC over stdio), through `yh_core::acp`. That process reports the
same `Event`s, so the engine (`agent_process.rs`) and the transcript don't care which agent it
is. `session/resume` brings a thread's session back; each message is a `session/prompt`, and its
`session/update`s become rows, with tools shown as Claude's are (Bash, Read, Edit, Write) and
the plan as the checklist. Permission requests become the usual cards, and fixed-choice questions
(call ids `interaction_…`) the question card. Antigravity takes only `default` and `auto` as
modes, so Accept Edits and Bypass are answered by the app. ACP can't join a turn under way, so a
message sent meanwhile waits for its end. Antigravity threads get the app's system prompt
(including the memory index, via `_meta.antigravity.systemPrompt.append`) and its in-app tools
(`memory`, `browser`, `threads`, `automations`, and `harness`'s `show_media`) through a loopback
HTTP MCP bridge (`yh_core::mcp::HttpBridge`) with a per-session bearer token.

Claude also works without a message of yours: a background command, watch or sub-agent ends, a
`/loop` tick comes due, or the app sends a thread a `<thread-notification>` when one it started
ends. Such a turn starts with a **marker** (`yh_core::wake`): a `user` row whose id starts with
`auto-` and whose text is a quiet line ("Background task finished", "Loop tick", "Worker “Fix
CI” finished"), drawn between hairlines rather than as your bubble. It starts a turn as your
messages do, so the turn before keeps its answer shown and only the new work folds under its own
"Worked for". What woke Claude comes from the stream: the job's end, `command_lifecycle`'s
`wakeup_source` (`loop_wakeup`, `schedule_wakeup`), or, when nothing said, a turn's `init` with
no message of yours (fixtures `auto-turn-background`, `loop-dynamic`, `loop-cron`). `delivery`
can't say it: 0.0.x reads that column as a closed set. A `/loop` is kept as `LiveState::wake_loop`
from `ScheduleWakeup` (its result's "(in 117s)"), `CronCreate` and `CronDelete` calls, and ends
when a tick doesn't schedule the next, when stopped (`ScheduleWakeup` `stop: true`, the strip's
Stop, which ends the `claude` the loop lives in) or when its `claude` exits; while it lasts the
engine doesn't let that `claude` go idle. The strip above the composer counts down to the next run
(a view of its own, ticking once a second only while a loop shows); the cached sidebar shows the
next run's time and a loop icon, never a ticking clock.

Titles are generated by a separate one-shot, tool-less request on Haiku. Side chats and the
memory specialists are sessions of their own, with their own rows.

## The tools the app serves

Claude Code reaches the app's own tools over the stream-json control channel it already has:
the servers are named in `initialize`'s `sdkMcpServers` and called with `mcp_message` control
requests (`yh_core::mcp`), so there's no port, no token, and nothing else can call them.

| Server | What it does |
|---|---|
| `memory` | The workspace's memory: search, read, save, update, link, forget, track tasks. Every call is recorded for the Memory page's activity (docs/memory.md). |
| `threads` | Look through the app's threads (list, read, search), tidy them (rename, settle, pin), bring in Claude Code sessions, and hand work to other threads: `start_thread`, `send_to_thread`, `stop_thread`, `wait_for_threads` (until they finish or need an answer, then their last reply or what they wait on) and `answer_thread` (permissions, questions, plans, MCP questions), taken as the phone's actions are (`take_remote`). Only within the caller's project (Home reaches all); at most 8 threads working per project; a plan is never approved into Bypass. `start_thread` takes the agent (`claude` or `antigravity`, the caller's own by default) and a model of that agent's. A thread an agent starts records its parent (`parentThreadID` in its record) and sits under it in the sidebar, foldable; its messages from the parent are marked (`agentMessageIDs`), the parent's answers leave a notice, and while the parent's turn runs its requests don't notify you (they do once that turn ends). Against loops: threads two levels down can't start more, each thread starts at most 20, and commands only go down the tree (never to a thread above, nor to another thread's workers). When a started thread's turn ends, it needs an answer or it fails, its parent is sent a `<thread-notification thread="…" state="done|waiting|failed|stopped">` message (`state/nudges.rs`): the start of its last reply and the `read_thread` call for the rest; those arriving within 2 s go as one message, they wait for the parent's turn's end, and what the parent already read (`wait_for_threads`, `read_thread`) is dropped; `notify_parent: false` (`notifyParent` in the record) turns it off. `read_thread` cuts long entries with a note on how to read on (`entry`, `full`, `char_offset`, `max_chars`; at most 80,000 characters a call). A settled thread that gets a message or starts a turn comes off the shelf. Settings → Delegation turns the control tools off (`agentControlsThreads`, on by default, checked on every call). Nothing can be deleted. |
| `browser` | Drive the thread's browser: open, navigate, snapshot, screenshot, click, type, and the rest (docs/browser.md). |
| `automations` | The project's automations: list, create, update (pause, resume), run now, delete. Scoped to the caller's project; Settings → Automations turns them off (`agentAutomations`). See docs/automations.md. |
| `harness` | `sign_in_to_mcp_server`: a card in the thread asks you to sign in to an MCP server Claude needs. |

The names, schemas and replies are the ones agents already use: keep them stable. The thread's
own MCP servers (its `.mcp.json`, your config) are Claude Code's; `/mcp` shows and manages them.

## Storage

Everything is in `harness.sqlite` in the data folder, in the format 0.0.x wrote, so 0.0.16
still opens it after a downgrade; `usage.sqlite` is the usage index. One writer thread, reader
connections of their own, big tool output in `blobs`, a full-text index caught up in the
background. See docs/storage.md.

## The browser

Each thread has its own browser, real pages laid over the spot GPUI keeps for them, in the
right sidebar or in a window of their own; a page nobody shows is parked off screen. The engine
is Chrome (Chromium embedded through CEF, its framework downloaded on first use, its helper apps
in the bundle) unless Settings picks WebKit (WKWebView, Safari's engine); both sit behind one
interface (`webview.rs`). Each project has its own cookie store, so sign-ins stay within it.
The agent drives it through the `browser` tools; you watch, and can take control. See
docs/browser.md, and run `scripts/browser-fidelity/run.sh` after changing it.

## What keeps it fast

These come from measurements (docs/performance.md):

- **The transcript is GPUI's `list`, bottom-aligned**, so it follows the end. Rows are measured
  once and again only when spliced: a streamed delta re-measures exactly the row it changed.
  Off-screen rows cost nothing.
- **Cache views that change rarely** (`AnyView::cached`): the sidebar redraws only when told
  to. A frame under streaming draws the transcript and little else. A view that grows (the
  composer with its cards) is cached at the height it measured.
- **Claude's events are parsed off the main thread**, and applied at most once a frame.
- **Hold little.** A thread holds its newest 160 rows and reads earlier pages while you scroll
  up. Six transcripts stay made for going back and forth; the rest let go of their rows. A
  running thread nobody is looking at keeps its newest 300 rows.
- **Nothing that changes often in a view that's always there**, and nothing slow on the main
  thread from a click: answer the click in the next frame and do the work after.
- **Events into GPUI dispatch synchronously.** Never send one to the window from inside an
  entity update, because it re-enters.
- **Test runs hold off App Nap.** A background app nobody watches gets its timers and display
  link slowed down, which looks exactly like a frozen app.
