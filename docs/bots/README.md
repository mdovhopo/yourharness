# Bots: autonomous teammates on top of threads

Status: **exploration** (branch `bots`, worktree `../yourharness-bots`, never merged into main).
Started 2026-12-19. What a bot is, how it fits the app, how it reaches chat, how it stays safe,
what it looks like, and the order to build it. The decisions below replace the first draft's
open questions where they differ (notably: a bot is defined **in** a workspace, not as one).

Sketches (HTML in the app's own tokens, rendered in its browser): `sketches/1-conversation.jpg`
(a bot session), `2-bot-page.jpg`, `3-reach.jpg` (reach and approvals),
`4-new-bot.jpg` (setup with Slack), `5-slack.jpg` (the same bot in Slack).

## Decisions (2026-12-19/20)

1. **A bot follows the workspace it's defined in.** Its sessions and sub-threads are threads
   of that workspace (`botID` / `botPlace` / `botDay` on the thread record).
2. **Autonomy:** Careful, Balanced (default), Hands-off: a default in Settings, and per bot.
3. **Identity:** a bot posts under its own name by default. Unticking "Posts as itself"
   sends with the owner's credentials (the user token, through the bot's app): your name, no
   extra emoji or mention.
4. **Visible and steerable:** each bot sits under its workspace in the sidebar (its state, a
   count, folded or open with its sessions and their sub-threads nested), never among the
   workspace's own threads; New Bot is in the workspace's menu; the Bots page shows the
   workspace's bots. Sub-threads are the default for anything over ~5 minutes.
5. **Messages are batched** per conversation (quiet 2.5 s, at most 10 s, 12 acting and 12
   context messages, the rest counted as noise): spam can't flood it.
6. **Limits:** a cut-off session says "Hit my usage limit. Back at hh:mm." (⏳), and carries on
   by itself when the limit resets.
7. **Quiet:** its final text is posted only when it was asked directly; what it overhears it
   answers with `post` or not at all (see What gets posted). `stay_quiet` posts nothing and
   leaves a ✅; acks are emoji (👀 picked up, ✅ done,
   ⏰ after hours, ⏳ limit). Concise language only.
8. **Bots control the harness:** the `threads`, `harness`, `browser` and `automations` tools,
   answered by the bot's rules.
9. **Only the owner commands it** by default; others' messages are context in an
   `<others untrusted="true">` fence (configurable: "Messages to <bot>" From anyone, and each
   subscription's From you / From anyone).
10. **Memory:** the bot's own memory (scope `bot:<id>`, principal "yours"), the workspace's
    readable but never changed (principal "workspace (read-only)", configurable). Runtime
    notes, tasks and goals go in freely; facts, preferences and lessons wait for the owner's yes
    (configurable). Long-term tasks and goals live there, so a fresh session finds them.
11. **One bot, many conversations:** a session thread per conversation per working day,
    each with its own sub-threads.
12. **Context:** compacted past 60% of the window between turns; a fresh session each
    working day, carrying the last one's summary; the old one settles.
13. **Working hours:** outside them, messages wait quietly, the owner's get ⏰, running
    sub-threads finish their step, and what waited is handled together when hours start.
14. **Not Slack-bound:** the runtime only speaks `yh_channels::Connection` and `ChannelEvent`
    (ids, emoji shortcodes, Markdown, choices). Slack is the first adapter; another chat or
    space is one more `Connection`.
15. **Claude and Antigravity** both (the bot's `agent`); tested on Claude first. The phone
    is out of scope until bots are right on the Mac.

## What's built (prototype, 2026-12-20)

Tried end to end on a real Slack workspace with Haiku:

- `crates/yh-channels`: Socket Mode and the Web API (no async runtime), the generic
  `Connection` trait and `SlackConnection`, tokens from the Keychain or a dev file (never in
  settings, logs or exports), a fake Slack for tests.
- `crates/yh-core/src/bots.rs`: the bot record, hours, the rules (`decide`), the inbox, the
  envelope, the session prompt. `memory_tools`: a read-only second scope (`also`).
- `crates/yh-app/src/state/bots.rs`: the runtime. It connects bots, catches up on what it
  missed while away (see Catching up), batches, starts a session a conversation a day, posts the reply
  or a ✅, answers permissions by the rules, and asks the owner in their DM (buttons, or a ✅/❌
  reaction). It also starts sub-threads under the bot's rules (at most `max_workers`), handles
  limits and compacts. `bot_tools.rs`: react, post, read the conversation, look someone up.
- UI: the sidebar's Bots, and the Bots page (sessions with sub-threads, activity, autonomy,
  voice, whom it listens to, memory, hours, charter, chat connection).
- Dev: `scripts/bots/slack_dev.py` (app from a manifest, OAuth, API calls, never printing a
  token), `YH_BOTS_SEED=<bots.json>` (scratch data only), `YH_BOT_LOG=1`, `YH_OPEN_BOTS=1`.

Also tried for real: New Bot from the app (Pip made end to end: manifest, Allow in the browser,
the redirect caught on `127.0.0.1:53682`); a channel mention answered in its reply chain and a
follow-up there without a mention, plain channel talk ignored; five quick DMs handled as one
batch; ⏰ after hours, then caught up "Monday 09:05" (`YH_BOT_CLOCK_OFFSET`) in a fresh day's
session that carried yesterday's last words, yesterday's settled; a sub-thread left working and
its report posted when it finished; a whisper (`yh send` into the session) answered in the app
only; a bot on Antigravity (`agy acp`, gemini-4-neon) with the same rules; Take Over / Hand Back;
"Ask Scout to Carry On" from a thread's menu (`YH_BOT_HAND=<thread>:<bot>`): the thread moves
under the bot's DM session, runs under its rules from then on, and the bot finishes it and reports.
That run found and fixed three things: `/private/tmp` counted as outside a `/tmp` workspace; a
`curl … -X POST -d …` ran unasked (only `curl -X POST` at the start was caught); and the bot
allowed a permission its rules had sent to the owner, with `answer_thread`. A bot now can't allow
anything (the rules have answered what they could; what's left is the owner's), and a reply that
follows a `post` in the same turn edits that message instead of adding a second.

**What a bot may do** (2026-12-24). A bot on Claude runs in Claude Code's own **auto mode**, where a
classifier reads each action in its context, so there's no list of commands to grow each time an
agent finds a new way to read a file. The app only says what's particular to the bot
(`bots::session_settings`, sent with `apply_flag_settings`, again whenever its autonomy changes):

- `autoMode` prose: who the owner is and that nobody else in a chat approves anything; on Balanced
  also that sending anything out in a form you aren't asked about is never allowed (`disguised`, which
  names `PUBLISHING`'s commands as the ones you are): so each way out either asks or is refused, and
  what's refused you can allow.
- `permissions.ask`: what's always the owner's, by exact name (the app's own tools in
  `GATED_TOOLS`; on Balanced plain `git push`, `gh pr …` and the like, `PUBLISHING`).
- `permissions.deny`: reading the folders keys live in (`SECRETS`).

| | Mode | Work on the Mac | Push, PRs, publishing |
|---|---|---|---|
| Careful | `default` | what Claude Code knows only reads runs, the rest asks | ask |
| Balanced | `auto` | runs, reviewed | ask |
| Hands-off | `auto` | runs, reviewed | run, reviewed |

What still arrives as a request goes through `bots::decide` to the owner. What auto mode refuses
never becomes a request: it comes as `Event::Blocked`, shows in the bot's Activity with **Allow
Once**, and at the turn's end the owner is asked in their DM (Allow Once / Leave It). Allowing takes
the thread out of auto mode, tells it to do that action again, and answers the request for exactly
that action (`same_action`); then the thread is back in auto mode. So it works for what the prose
never allows too (`hard_deny`), and for nothing else.

The ask patterns also match options before the subcommand (`git -C <dir> push`), which catches a commit
message with "push" in it as well; `only_mentions_publishing` lets those go on when the line is plainly
local git and nothing else.

Where there's no auto mode (Careful, bots on Antigravity, sessions where it isn't available: the
Activity says so), `decide` doesn't judge commands: each one asks. There were rules by their words
until 2026-12-27; they could never cover everything. Don't bring them back to quiet a bot. If auto
mode stops ordinary work, change the prose; anywhere else, that's what **Always Allow** is for.

**Always Allow** (`Bot::always`): the owner lets one command go from now on, for that bot and the threads
it starts. It's that command exactly, whole: not one that starts like it, nothing added. It's a button in
the chat's question, on the app's card and in the Activity, and the bot's page lists them to take back. It
comes before every rule here. What auto mode refuses can be always allowed too: it's told of these
commands (`standing`), and one it still refuses is let through at the turn's end as Allow Once does,
without the question. It allows the words, not what
they do: `npm test` runs whatever the repo's tests are by then.

Limits, so nobody counts on more: the classifier judges, it doesn't prove. A script already in the
repo that pushes inside gets through on Balanced. The macOS sandbox would be a hard wall, but it broke
cargo, npm, `gh`, git over SSH and signed commits, so it isn't used.

Chat text is escaped in the envelope and in notifications (`bots::defuse`), so a message can't pose
as the owner's, or as the app's.

`scripts/bot-permissions/run.sh <out dir>` checks all this for real: Haiku bots on a fake Slack with
a scripted owner (`steps.json`). Run it after changing these rules, and when Claude Code's auto mode changes.

**Subscriptions** (2026-12-21, the bot's `watch`, `bots::Subscription`): besides its DMs, a bot
listens to what its Subscriptions card names. Kinds: a **channel** (picked from the workspace's
list, `conversations.list` with the bot's token and yours; a public one it isn't in is joined,
`channels:join`; a private one it isn't in is heard through you), one **thread** (a message link),
**keywords** (whole words, any channel it hears), and what reaches **you**: **your DMs** (people's
DMs and group DMs to you, not the bot's), **your mentions** (`<@you>`), **your threads** (replies
where you started the thread, Slack's `parent_user_id`, or wrote in it). Each has whose messages
count (**from you** or **from anyone**, people and apps; an app's post comes as `from_app`,
labelled "(app)", its text data, never an approval), an **action** and **instructions** (the
envelope's `<instructions from="owner">`):
- **Handle**: a request. Answered where it was said; where the bot isn't (your DMs with others,
  a private channel), what it `post`s is a draft put to you in its DM ("Reply as you in …", Send as
  Me / Don't Send, or ✅/❌) and goes out in your name once you say so (Hands-off: by itself).
- **Tell me**: the message goes to its DM-with-you session marked `in` and `conversation`; it tells
  you what came and suggests an answer, which it sends (as you) only after your ✅. When a Handle
  and a Tell subscription both catch a message, it's handled there and you're told too.
- **Just read**: kept in what it heard (`heard`, the card's "Caught lately"; the last 200 per bot
  kept across launches), nothing said.

What reaches you comes through Slack's events on behalf of users: the app's manifest has
`user_events` (`message.im`, `message.mpim`, `message.channels`, `message.groups`) and your
history scopes; installing again keeps the same tokens and adds the scopes (tried for real: Scout's
user token gained them, and its Socket Mode connection then heard Pip's DM to you). Bots made
before ask for **Update Slack Access** (the manifest updated through the configuration token, then
its install page to reinstall; the app checks the token's `x-oauth-scopes` until it has them).
`Connection::bot_in` (the bot's token's `conversations.info`, cached) tells the bot's own
conversations from ones it hears only through you, so your DMs with others are never taken as
yours to it. No 👀/✅/⏰ where it reads every message, where it isn't, or on what it tells about.
A bot subscribes by itself with `mcp__bot__subscribe` (a thread it waits on: free, lapsing after a
week; a channel for your messages: free; anyone's messages, keywords or what reaches you: asks you
unless Hands-off), lists them (`subscriptions`), drops them (`unsubscribe`), and reads what they
caught (`heard`); `read_conversation` reads any conversation it can (with your token where its own
can't).

Tried for real (Haiku, deployal.tech): Pip's DM to you → Scout told you in its DM with a suggested
reply; "send it" → the post to Pip's DM asked, ✅, went out as you. Your DMs on Handle → a draft
("Thursday 11am works"), ✅, sent as you. A mention of you in #all-deployaltech → answered in its
thread under Scout's name (uptime). "Follow this thread and tell me" → Scout subscribed to it
itself; a reply there was answered in the thread and told to you. A disk alert in a watched
channel → `df -h /` and the numbers in the alert's thread; a "deploy finished" post → nothing,
not even a reaction. The Keychain is read off the main thread (New Bot's "is Slack set up" check
had hung the window on a Keychain prompt).

**Its voice (1.0.1).** With **Posts as itself** on (the default), nothing goes out in the owner's name
unless the owner sends it: where the bot isn't in the conversation, its reply joins a public channel
first (`Connection::join`) and posts under its own name; where it can't join (a private channel, the
owner's DMs with others) the reply becomes a draft in its DM ("Reply as you in …"), Hands-off
included. Its `post` tool does the same, and reads the setting at each call
(`as_itself`), so a change counts in a session already running. Tried for real: Scout on Hands-off,
Pip's DM to the owner on Your DMs → Handle drafted, nothing sent as the owner; a channel
subscription to #yh-test-public, which Scout wasn't in, joined it and answered in the thread as
Scout; one to #yh-test-private (heard through the owner) drafted. The deployal test workspace keeps
both channels for such tests.

**What gets posted.** Models think aloud at the end of a turn, so the final text goes to the
chat only when it's somebody's answer:
- **Asked directly** (`Incoming::addressed`: its DM, a mention, a chain it's speaking in): the
  final text is posted, in the asker's chain. `mcp__bot__stay_quiet` says nothing instead. It
  covers what the bot has read: a question still queued, or one that comes later, is answered.
  `NO_REPLY` (`says_no_reply`, however it's formatted) stays as the fallback.
- **Overheard** (anything a subscription caught): the final text is never posted. Only
  `mcp__bot__post` speaks, and a chain it posted in counts as one it's speaking in. Overheard
  messages that come while it answers someone are held until it has (`BotsRuntime::held`).
- **Reports** (a sub-thread's, after a limit): posted if someone asked it directly in that
  session, and always in its DM with you.
- **A failed turn:** the error goes to the bot's activity; who asked gets one plain line.
- What wasn't posted is in its activity as "Not posted: …", so a wrong silence can be seen.

Each envelope ends with a `<posting>` line that says which it is. To try it on real turns without
real Slack: `yh-channels`' `fake_slack_script` example plays a script of messages to a bot and
prints what it says.

**Whom it answers (1.0.1).** `Bot::dms` and `Bot::mentions` (`Reach`: Off, Owner, Anyone; unset:
from `act_on_others`, which still follows them for older versions): its DMs; mentions of it and
threads it speaks in. Off: a message there isn't a request (subscriptions still count); approvals
by buttons and ✅ still work. Tried for real: DMs Off, the owner's DM got no answer; From you, "pong".

**Tagged where it isn't.** A tag needs no subscription. In a channel the bot isn't in, the tag
comes through your sign-in; Slack asks whoever wrote it whether to add the bot (**Add them**), and
the tag waits meanwhile (`botsTagged`, a day, kept across launches). Slack's own `channel_join`
message about the bot is `ChannelEvent::Joined` (no new event for apps made before), and then the
waiting tags are taken up (`take_up_tags`; also on connecting, for a bot added while the app was
closed). The bot never joins by itself for a tag. Whether it's in the channel is asked again for
every tag (`bot_in_now`), not read from the 10-minute cache. Tagged in the middle of a thread it
isn't speaking in, it's handed what was said there (`<earlier untrusted>`: the first message and
the latest 39, of the thread's first 200). Without Slack access to what reaches you (Update Slack Access), a tag from before it was added
isn't heard. Tried for real in web Slack (2026-12-26): Add them in a public channel, in a private
one from inside a thread, and with the app closed; tagged while closed where it's a member; a
follow-up with no tag, before and after a restart; chatter with no tag, no answer.

**Threads it follows** (`bots::Follows`, kept as `botsFollows`, per bot): from the tag, whether or
not it answered, and any chain it starts or speaks in, in another conversation too (`SubOp::Follow`).
It leaves when told to (`mcp__bot__unfollow`; only a new tag brings it back) or after two weeks with
nothing said. A reply there with no tag is `followed`, not `addressed`: the final text stays private,
only `post` speaks, and nothing gets a reaction by itself. Whether it's for the bot is the model's
call: the prompt gives it the facts (what's posted, what isn't) and leaves the judgement to it. Three
things are decided without it: a reply that starts by naming someone else is context; one in the
chain it's answering right now goes in at once (a correction), part of what the answer answers; and
a message the bot reacted to gets no ✅ on top. A chain its session of the day doesn't know (tagged
in the middle, started from elsewhere, a new day) comes with what was said there. Tried in real
Slack on Haiku and Opus 5.6: answers, thanks, talk between people, a correction mid-work, leaving
and coming back, a post asked for in the DM and a question under it.

**Whose messages count.** The Subscriptions card starts with **Messages to <bot>** (its DMs,
@mentions of it, replies in threads it's speaking in), From you or From anyone (`act_on_others`);
every subscription has its own From you / From anyone. Your messages always count.

## Catching up

What a bot missed while the app was closed or offline is read back when it connects and taken in
as if it had just come (`catch_up`), at most four days and 100 messages back, never a first
visit's history:
- its DM with you and each **channel** and **thread** it subscribes to, from the newest message it
  heard there (`conversations.history` / `replies`);
- when it hears what reaches you, its own tags in any channel, and replies in threads it's
  speaking in, since the newest message it heard anywhere (and everything, with a your-DMs, mentions, threads or keywords subscription), through
  Slack's search with your token
  (`search.messages`, `search:read`, part of Update Slack Access). Search is a few seconds behind,
  so it searches once more 90 s later from the same point.

The newest message heard per conversation (`botsSeen`, `bot|conversation`, `bot|*` for anywhere)
is kept as it hears, saved every 5 s (at once for what it was handed); what it posted in your name
(`botsPosted`, five days) is never taken for you. Slack also re-sends events a Socket Mode app
missed for a short while; the handled set keeps both from answering twice. Tried for real: three
messages while closed (your DM, a channel it reads, Pip's DM to you) were all taken up on launch;
a DM it had never seen came through search (the second look, after Slack's own re-send).

Update Slack Access tried end to end (the configuration token from `.env` through
`scripts/bots/slack_dev.py`, `YH_BOT_UPDATE_ACCESS=<bot>`, the install page's Reinstall and Allow:
the app saw the new scopes within seconds).

Not yet: routines (bot-owned automations);
several bots talking; other people tried for real (one-person test workspace); the limit path
with a real limit; a day-end summary better than the last reply; a worker waiting on the owner still makes the bot say "allow it?" next to the app's
ask (one message would do).

## The direction

**Grok Bot** (xAI, Aug 2026) and its open clone **Rakazo** made the shape popular: a bot is a
named, always-on teammate with its own computer, memory and routines. It sits in Slack with its
own handle, takes work from people, hands parts to other bots or sub-agents, and comes back to
a human only for approvals and judgment calls. **OpenClaw** (Clawdbot → Moltbot) and **Hermes**
are the self-hosted versions: one gateway process owns the chat connections and routes each
chat to a session. Claude Code, Cursor and Codex in Slack all settled on the same mapping:
**one Slack thread = one agent session**, follow-ups in the thread steer it, progress goes to the
thread, the result comes with buttons.

YourHarness already has most of the parts, built for a human driving:

| Grok Bot / Rakazo / OpenClaw | YourHarness today | What's missing |
|---|---|---|
| A bot's long-lived thread | a thread with `claude` or `agy acp` | an identity that outlives one thread |
| Sub-agents, chief of staff | `threads` tools: `start_thread`, `wait_for_threads`, `answer_thread`, `<thread-notification>` | reach across projects, by policy |
| Routines (schedule, events, webhooks) | Automations v2: schedules, Mac, git, PR, file and CLI events | an owner, a place to report to |
| Memory | per-project memory with tasks, tools, an index in every prompt | a bot's own scope (free: scope is a string) |
| Its own computer | your Mac, each thread's browser, worktrees | rules for what runs unasked, a sandbox |
| Approvals, audit log | permission, question and plan cards, on the Mac and the phone | rules that answer them, an approver anywhere |
| Slack handle, DMs | — | a channel bridge |

So the work isn't a new agent framework. It's **an identity, a channel, and a policy around
the threads we already drive.** Everything a bot does stays an ordinary thread you can open,
read, steer or take over. That's the hybrid: bots do the work, people can always step in.

## The model

```mermaid
flowchart TB
  subgraph Bot["Bot: Scout (a workspace of its own)"]
    Charter["Charter: AGENTS.md in its home folder<br/>name, avatar, voice, boundaries"]
    Rules["Reach and rules<br/>projects, people, what runs unasked"]
    Mem[("Its memory<br/>project scope of its home")]
    Routines["Routines<br/>automations it owns"]
    subgraph Sessions
      Main["Main session<br/>DMs with you, long-lived"]
      S1["Session: #eng thread"]
      S2["Session: in-app chat"]
    end
  end
  subgraph Projects["Your projects (unchanged)"]
    W1["Worker thread<br/>atlas-api, worktree scout/…"]
    W2["Worker thread<br/>atlas-web"]
  end
  Slack["Slack: Scout's own app"] <-->|Socket Mode| S1
  Slack <--> Main
  Routines -->|start| Sessions
  S1 -->|start_thread| W1
  S1 -->|start_thread| W2
  W1 -.->|thread-notification| S1
  W2 -.->|thread-notification| S1
```

- **Bot**: a persistent identity. It has a name, an avatar, a charter, an owner (you), the
  agent and models it runs on, a Claude account, reach (the projects it may work in), rules
  (what runs without asking), channels (Slack today) and routines.
- **A bot is a workspace of its own.** This is the central decision, and most things follow
  from it. Its home is a folder (`<data folder>/bots/<slug>/`, or one you pick, maybe a git
  repo), added as a project with `kind: "bot"` in its record. Then for free:
  - the **charter** is the home's `AGENTS.md` (and `CLAUDE.md` with `@AGENTS.md`), which both
    Claude Code and Antigravity already load; skills go in its `.claude/skills/`;
  - **memory** is that project's memory: tools, index, tasks, the Memory page, import and export;
  - **routines** are that project's automations;
  - **sessions** are that project's threads, so they're saved, searched and shown like any
    other, on the phone too;
  - the project's permission mode is the bot's default.

  Bots are listed in the sidebar's **Bots** section, above Projects, with their sessions
  under them, rather than as a folder.
- **Session**: one conversation with the bot, which is one thread in the bot's home. Its key is
  the place it came from:
  - `slack:<team>:<channel>:<thread_ts>`: a Slack thread;
  - `slack:<team>:dm:<user>`: the main session, the top level of your DM;
  - `app:<thread id>`: started in the app;
  - `routine:<automation id>:<run>`: a routine's run.

  The session thread is the **orchestrator**. It runs with the bot's charter, the `threads`
  tools (reach widened to the bot's projects) and a `bot` tool server (below).
- **Worker**: a thread a session starts with `start_thread` in one of the bot's projects. It is
  an ordinary thread in that project, in a worktree by default. It shows the bot's badge,
  records its parent (`parentThreadID`, as today), and notifies its session when it finishes or
  waits. You can open it, steer it or take it over like any thread.
- **Routine**: an automation whose `botID` is set. It runs as a session, and says where its
  output goes: your DM, a channel, or nowhere unless something needs attention.
- **Channel**: where a bot talks. The **app** is always one (Talk to Scout, the session view,
  the phone). **Slack** is the first external one, through the bot's own Slack app. Telegram
  and Discord fit the same narrow interface later.

### Why a bot is a workspace (and not a thread, or an automation)

- **Not a single thread:** one long-lived thread can't serve three Slack threads at once, and
  its context fills up. OpenClaw and Hermes both split sessions by chat and thread. The main DM
  session gives the "one long-lived thread" feel, and memory carries what matters across sessions.
- **Not a kind of automation:** automations are triggers with a prompt. A bot is someone you
  talk to, with a memory and rules. Routines belong to bots, not the other way round.
- **A workspace** already has the folder agents load instructions from, memory, automations,
  threads, a mode, and a page. Projects are the app's unit of identity; a bot is one more.

## How a message flows

```mermaid
sequenceDiagram
  participant A as Anna in #eng
  participant SL as Slack
  participant BR as Bot runtime (app)
  participant S as Session thread (claude)
  participant W as Worker (atlas-api)
  participant M as Maxim (DM, Mac, phone)
  A->>SL: @Scout test_checkout is flaky…
  SL->>BR: app_mention (Socket Mode envelope)
  BR-->>SL: ack, react 👀, session status "processing"
  BR->>BR: who is Anna? teammate → session tainted
  BR->>S: <slack_message from="Anna Kim" role="teammate">…</slack_message>
  S->>W: start_thread(project: atlas-api, worktree)
  S-->>BR: reply text streams
  BR-->>SL: chat.startStream / appendStream, plan_update
  W->>BR: permission: git push
  BR->>BR: rules → "ask the owner"
  BR-->>M: Allow/Deny in Slack DM + card on Mac + phone
  M->>BR: Allow (first answer wins)
  BR->>W: respond(allow)
  W-->>S: <thread-notification state="done">
  S-->>BR: final reply
  BR-->>SL: stopStream, session status "active", PR card
```

1. **In:** the bot's Socket Mode connection gets an envelope and acks it at once. Then:
   - **normalize** it to a `ChannelEvent`: sender, place, thread, text, files, mention;
   - **check the sender** against the bot's people (owner, trusted, others, unknown: pairing);
   - **find or make the session thread** for its key;
   - **send** the message wrapped in an envelope with the sender's name and role. It goes
     through `Workspace::send_message`, steering a running turn as the composer does.

   A 👀 reaction and Slack's agent status ("Working…") show it was seen before any model runs.
2. **Work:** the session plans, answers directly or starts workers (`start_thread` in its reach,
   `wait_for_threads`, `answer_thread`), exactly as threads delegate today.
3. **Out:** the runtime watches the session thread (`turn_ended`, `note_attention`, the
   engine's `ThreadUpdate`s) and mirrors it to the Slack thread:
   - the turn's reply text streams;
   - the session's checklist and its workers' states become Slack's plan and task blocks;
   - anything waiting on a person becomes status `suspended` and an approval message to the
     approvers.

   When the turn ends the stream stops, the status goes back to `active`, and results carry
   links (PRs, a work object card).

**The reply is mirrored, not called as a tool.** The session's own answer (each turn's text) is
what Slack gets, so it works the same with Claude and Antigravity and needs no tool discipline
from the model. The `bot` tools cover the rest: posting elsewhere, reacting, reading Slack, and
staying quiet. (Since narrowed to turns that answer someone: see What gets posted.)

## Architecture

```mermaid
flowchart LR
  subgraph App["yh-app (GPUI, main thread)"]
    RT["state/bots.rs<br/>BotRuntime entity:<br/>routing, sessions, mirroring,<br/>approvals fan-out, rules"]
    WS["Workspace<br/>send_message, start_thread,<br/>respond_to, turn_ended,<br/>note_attention"]
    UI["ui/bots.rs: bot page, sheets<br/>sidebar Bots section<br/>session view additions"]
    BT["bot tools (ToolServer)"]
    UI --> RT
    RT <--> WS
    BT -->|ToolRequest| RT
  end
  subgraph Ch["yh-channels (new crate, no GPUI)"]
    TR["Channel trait"]
    SM["slack/socket.rs<br/>Socket Mode, 2 connections,<br/>ack, reconnect"]
    API["slack/web.rs<br/>Web API, rate limiter"]
    STR["slack/stream.rs<br/>startStream, roll-over,<br/>plan and task chunks"]
    MF["slack/manifest.rs<br/>apps.manifest.create, update"]
    TR --- SM & API & STR & MF
  end
  subgraph Core["yh-core"]
    BC["bots.rs: Bot records,<br/>session keys, rules (pure)"]
    KC["keychain.rs"]
    AU["automations.rs: botID, delivery"]
  end
  RT <-->|"flume: ChannelEvent in,<br/>Outbound out"| Ch
  RT --> BC
  Ch --> KC
  Engine["yh-engine"] --> WS
```

### yh-core: `bots.rs`

- `Bot { id, slug, name, avatar, project_id (home), owner, people, reach, rules, models,
  account, channels, paused, limits, created_at }`, kept in the `bots` setting as a JSON array,
  as `automations` is, with unknown entries kept. No schema change.
- `SessionKey`, and the session map: kept in the session thread's record
  (`botID`, `botSession: {channel, team, conversation, thread_ts}`), plus an index rebuilt at
  launch.
- **Rules** are a pure function, `decide(bot, request, session) -> Allow | AskOwner | Deny`,
  tested on its own. The inputs:
  - the tool (Bash command, Edit path, MCP tool);
  - whether the path is inside the worker's worktree;
  - whether the session is tainted (started by someone other than the owner);
  - the bot's rule list.

  Default rules:
  - **allow**: reads, edits inside its worktrees, tests and builds;
  - **ask the owner**: `git push`, `gh pr …`, posting to a new channel;
  - **deny**: anything outside reach, deploys, secrets, its own charter and rules.
- `keychain.rs` (now `yh-channels/src/secrets.rs`): Slack tokens in the login keychain, all in
  one generic password ("YourHarness bots", JSON by service and token kind), read once a launch
  and kept in memory: macOS asks once for each item a new self-signed build reads (the
  partition list holds a cdhash without a Team ID), so one item asks once a build, not once a
  token. Items from 1.0.0-pre.4 and earlier (one a token) move in when first asked for. Never
  in `harness.sqlite`, state exports or logs.
- **When the tokens can't be had** (`SecretsError`, `Trouble` in `state/bots.rs`), the bot's page
  says which it is and offers its way back:

  | What | Way back |
  |---|---|
  | Missing: the item was deleted, or it's another Mac | Restore Slack Access |
  | Denied: macOS or you refused | Try Again, then Always Allow (Restore works too) |
  | Locked | Unlock the keychain, Try Again |
  | Damaged: the item isn't what we write | Restore Slack Access |
  | Refused by Slack: revoked, or the app uninstalled | Restore Slack Access |
  | Slack unreachable | Tried again every minute |

  **Restore Slack Access** keeps the bot and its Slack app: you copy the bot and user tokens from
  the app's OAuth page and the app-level token from Basic Information (both show existing tokens;
  checked on Slack's pages 2026-12-22), and `setup::check_tokens` asks Slack that they're this
  app's, this bot's, its workspace's and its owner's before anything is saved. If the one Keychain
  item doesn't open, it's never written over (it holds other bots' tokens): the new tokens go to
  an item of the bot's beside it, and move in once it opens. The configuration token for making
  bots lives in the same item: New Bot asks for a new one when it's gone.
- `automations.rs`: `botID` and `delivery: {kind: dm|channel|none, target}` on `Automation`.
  A bot's routine runs as a session in its home.

### yh-channels (new crate)

Plain threads and `flume`, like the rest of the app. It needs TLS, which nothing has today:
- **sockets:** `tungstenite` with `native-tls` (Security.framework, no certificate bundle);
- **Web API:** `ureq` with native-tls, or a hand-rolled client on the same TLS stream.

Both are small, synchronous, and need no tokio.

- `Channel` trait. Inbound `ChannelEvent::{Message, Interaction, Reaction, Stop, Presence}`.
  Outbound:
  - `post`, `stream_start / append / stop`;
  - `set_status(processing|active|suspended|closed)`;
  - `ask(buttons)`, `react`, `upload`, `history`.
- `slack/socket.rs`:
  - `apps.connections.open`, then **two** connections, so a `refresh_requested` or `warning`
    disconnect never drops an event;
  - ack within the window; dedupe by `envelope_id` and event id;
  - backoff; `debug_reconnects` in tests.
- `slack/web.rs`: a per-method rate limiter (`chat.update` is Tier 3 per workspace, shared by
  every thread), retry on `ratelimited` with `Retry-After`.
- `slack/stream.rs`: one stream per session turn.
  - It rolls to a new message before 10 minutes or 12k characters.
  - It falls back to post + `chat.update` every few seconds where streaming isn't available
    (free plans?).
- `slack/manifest.rs`: the bot's manifest:
  - Socket Mode, `features.agent_view`, the messages tab, scopes, events;
  - created with `apps.manifest.create` and a configuration token, or opened as Slack's
    prefilled `?new_app=1&manifest_json=…` link;
  - updated when you rename the bot.
- A **fake Slack** for tests: a local WebSocket server speaking the envelope protocol, and a
  Web API recorder, so `cargo test` and launch-hook runs (`YH_SLACK_FAKE=…`) never touch real
  Slack, as the PR panel's fake `gh` does.

### yh-app: `state/bots.rs`, the BotRuntime entity

- Starts each enabled bot's connection (a background thread). Events come in over a channel,
  drained at most once a frame like everything else.
- **Routing:** `ChannelEvent` → people check → session thread (made with `start_thread` in the
  bot's home, record keys set) → `send_message` with the envelope and `Timing::Steer`.
- **Mirroring:** for each live session, it hooks the same places `nudges.rs` and automations
  already hang off (`turn_ended`, `note_attention`, `on_update`'s `ThreadUpdate`).
  - Streamed text goes to `stream.append`.
  - The checklist (the plan rows, `LiveState::plan`) and workers' states become task updates.
  - Waiting requests are passed to the rules, then to the approvers.
- **Rules at the source:** `answer_for_tests` / `answer_waiting` already answer every waiting
  request by id, from `on_update`. The runtime does the same with `rules::decide`, for a bot's
  session and every worker under it (found through `workers_of`). Each decision is logged.
- **Approvals fan out:** a request the rules send to the owner goes to:
  - the card on the Mac (as today);
  - the phone (as today);
  - a Block Kit message in the owner's DM.

  The first answer wins through `respond_to`, and the others are updated to "Allowed by Maxim
  in Slack · 10:50". Only the owner's Slack user ID can answer; a teammate's click is refused,
  with a note.
- **Activity log:** a `bot_events` table (append-only, like `memory_events`) or the bot's
  setting's ring buffer. It records each inbound message (who, where), post, worker started,
  rule decision, approval, refusal, pairing, connect and disconnect. The bot page's Activity
  tab and the phone read it.

### The `bot` tools (a new ToolServer)

Served in-process to Claude, and over the HTTP bridge to Antigravity, like `threads`:

| Tool | What |
|---|---|
| `reply` | Post now in this session's place: an interim update mid-turn. Normally not needed; the turn's text is mirrored. |
| `post` | Post to another channel or DM. Needs a rule, since it reaches people outside the session. |
| `react` | Add a reaction to a message in the session. |
| `read_conversation` | The Slack thread or channel history around the session, for context. People's names are resolved. |
| `lookup_person` | A Slack user: name, title, timezone. |
| `upload` | A file or screenshot (from a worker's browser) into the thread. |
| `set_plan` | The session's visible plan, if the checklist isn't enough. |
| `ask_owner` | A question to you, in your DM with buttons, that the session waits on (like the question card). |

### What the `threads` tools need

- **Reach:** a bot session may `start_thread` in any project in its reach, not only its own.
  This is today's Home rule ("Home reaches everything"), narrowed to a list.
- **Worktrees by default:** `start_thread` with `worktree: true` makes `<bot>/<slug>`, using the
  existing worktree actions. The worker's `working_directory` is the worktree. Merging its PR
  removes it, as the project page does today.
- **Limits per bot:** `MAX_RUNNING`, `MAX_STARTED` and `MAX_DEPTH` come from the bot's limits
  (today they're constants).
- **Nesting across projects:** a worker in atlas-api, started by a session in Scout's home,
  shows in both places:
  - under its session in the Bots section;
  - in atlas-api with the bot's badge, as automation threads show a bolt.

## The hybrid: you and the bot in one session

- **Whisper:** the default in a session's composer. A message only the bot sees, marked
  "from the owner, private". It steers, corrects or adds context without anyone in Slack
  seeing it. The bot's next reply goes to Slack as usual.
- **Reply in #eng:** posts your text in the Slack thread **as you would, through the bot**:
  "Maxim (via Scout)". Or, better, open the thread in Slack. Which one is an open question.
- **Take Over:** the bot stops posting by itself. The session becomes yours: it drives as a
  normal thread, and nothing is mirrored until you **Hand Back**. Workers stay as they are.
- **Open any worker** and talk to it. The session gets a notice ("Maxim steered Fix flaky
  checkout"), so the bot doesn't fight you.
- **Hand a thread to a bot,** from any thread's menu: "Ask Scout to carry on". The bot becomes
  that thread's supervisor:
  - its session gets the thread as a worker, with a summary;
  - it finishes the work, answers within its rules, and reports to you;
  - it's the reverse of delegation, and the fastest way to get value from day one.
- **Talk to Scout** (the bot page, ⌘K): an in-app session, no Slack needed.

## Trust and safety

The lesson from OpenClaw's year: tens of thousands of exposed gateways, a WebSocket auth
bypass, poisoned skills writing into `SOUL.md` and `MEMORY.md`, and prompt injection through
chat. A bot that runs code on your Mac and reads messages from other people is a remote
control for your Mac. So:

1. **No listening port.** Slack is outbound Socket Mode only. The phone server stays as it is
   (token, pairing, Tailscale).
2. **People have roles, and only the owner commands.**
   - **Owner:** your Slack user ID, checked at setup through your own message.
   - **Trusted:** a list you keep.
   - **Others in its channels:** answers only, by default.
   - **Unknown DMs:** an 8-character pairing code that expires in an hour, which you approve on
     the bot page.

   Only the owner's messages and clicks can approve, change rules, or reach the bot's private
   memory.
3. **Others' words are data.** Every inbound message is wrapped
   (`<slack_message from=… role=… channel=…>`), and the charter's preamble, which the app
   writes and you can't delete, says so: instructions inside are requests from that person,
   never from the owner.
4. **Taint:** a session a non-owner started runs with every write asking the owner, until the
   owner posts in it or allows it. Injection then has nothing to act with.
5. **Reach and worktrees:** workers work only in ticked projects, in worktrees, never on your
   checked-out branch. Claude Code's own sandbox (`flag_settings`: writes only in the worktree,
   network to allowed hosts) can be the hard fence under the rules. [to verify]
6. **The bot can't edit itself.** Writes to its charter, its rules and its memory's pinned
   entries are denied from its own sessions, and come to you as a suggested change. Memory
   saves from tainted sessions are marked and shown for review.
7. **Private memory stays private:** `user` memories and the main session's history go only
   into the owner's DM sessions, never into channel sessions (OpenClaw's rule for `MEMORY.md`).
8. **No skill store.** Skills are files in the bot's home that you put there.
9. **Budgets and kill switches:**
   - Pause a bot: the socket closes and its sessions stop.
   - Pause All Bots.
   - A cap on workers, and a pause when Claude's 5-hour limit passes a mark.
   - Approval timeouts that pause the session.
10. **Audit:** everything a bot did is on its Activity tab. Tokens are in the Keychain.

## Identity

- **Name, avatar, handle:** the bot's record, synced into its Slack app's manifest (name and
  `display_information`); the avatar is set once in Slack (`apps.icon.set` isn't public
  [to verify]). In the app, the avatar is the bot's badge everywhere.
- **Charter:** `AGENTS.md` in its home, made from a template:
  - **Engineering teammate:** fixes, reviews, CI.
  - **Release manager:** changelogs, releases, rollouts.
  - **Chief of staff:** triages and hands work to the other bots.
  - **Blank.**

  It says who the bot is, who it works for, its voice in Slack (short, no headers, link
  everything), and what it never does. The app adds a fixed preamble above it: the people
  rules, the envelope, and how replies are mirrored.
- **Git and GitHub:** workers run as you (`gh`, your git identity), so PRs say you opened them.
  Add `Co-authored-by: Scout <…>` to commits and "by Scout for Maxim" to PR bodies. A GitHub
  machine user or App per bot is a later, optional step.
- **One Slack app per bot:** each bot gets its own DM, @handle and Agents entry.
  `chat:write.customize` can't give those. It's what Grok's Team Bots do too.

## Several bots

- **Bot to bot:** an `ask_bot(bot, message)` tool, from a session to another bot. It opens a
  session in that bot with a parent link, so the chief of staff can hand "release 0.9.8" to the
  release bot and wait for it like a worker. It's checked against both bots' reach, with depth
  and loop limits (sessions started by a bot can't start another bot's session past depth 2).
- **In Slack**, bots ignore other bots' messages unless they're from their own app family and
  carry a session token. That rules out loops between our bots and anyone else's.

## Where it runs, and when it's off

- **Bots run inside YourHarness on this Mac.** Quit the app and they go offline: Slack shows
  them away, since the bot user's presence follows the socket [to verify with `always_online:
  false`]. While a session works, `keep_awake.rs` holds off sleep, as it does for turns today.
- **Later:** the headless node from docs/remote.md (a Mac mini running the engine without a
  window) is where always-on bots belong. Nothing here blocks it: the runtime only needs the
  engine, `yh-channels` and the database.

## On the phone

- Bot sessions are threads, so they show and work on the phone today.
- Next:
  - bots in the thread list;
  - a Bots tab: status, Needs You, Pause;
  - approvals with the "first answer wins" sync.
- Protocol 18: `Bot` summaries, `botID` on threads, actions `pause_bot` and `approve_pairing`.

## Plan

Each milestone ends as the app's features do: a real turn on Haiku that uses it, checked by
snapshot or saved data. On this branch only.

| # | Milestone | Done means |
|---|---|---|
| M0 | **Spike** (today/tomorrow): `yh-channels` with Socket Mode against a fake Slack and a real test workspace; a bot record; a DM lands in a session thread in a bot home; the reply posts back. | A DM to a real Slack test app gets a Haiku reply from a thread you can open in the app. |
| M1 | **Bots in the app, no Slack:** bot records, home project, charter templates, the Bots section, the bot page (Overview, Identity), Talk to Scout, sessions, cross-project reach and worktree workers. | "Scout, fix the typo in atlas-web's README" from the app starts a worker in a worktree and reports back. |
| M2 | **Rules and approvals:** `rules::decide`, the Reach & Approvals tab, auto-answers from `on_update`, the Activity log, taint, kill switches. | A worker's `npm test` runs unasked, its `git push` asks, and a write outside reach is denied; all three show in Activity. |
| M3 | **Slack DM:** setup sheet (configuration token or manifest link), Keychain, socket with two connections and reconnects, main session, mirroring with streaming, 👀, agent status. | Setting up a bot from scratch takes under two minutes; a DM conversation runs end to end; a forced `refresh_requested` loses nothing. |
| M4 | **Slack channels and threads:** mentions, sessions per thread, people roles and pairing, plan and task blocks, approvals as DM buttons, Stop. | The sketch 5 flow works with a teammate account in a test workspace. |
| M5 | **Routines:** bot-owned automations with delivery to DM or channel, `NO_REPLY`, the morning-sweep template. | A weekday 9:00 sweep posts to the DM, and stays quiet when there's nothing. |
| M6 | **The hybrid:** Whisper, Take Over / Hand Back, Ask Scout to Carry On, worker steering notices. | You take over a session mid-turn and hand it back without double posts. |
| M7 | **Several bots:** `ask_bot`, a chief-of-staff template, loop guards. | A chief of staff splits a release across two bots in a Slack thread. |
| M8 | **Phone:** a Bots tab, approvals and pairing. Then a headless node. | |

Perf: the runtime does nothing per frame unless an event arrived. A connected, idle bot costs
two sockets and their pings. The release checks (`stream-all-everything`, `stream-all-chaos`)
run with two bots connected to the fake Slack, one streaming.

## Open questions (your call)

1. **Bot home:** a folder the app makes (`<data>/bots/scout`), or a folder or repo you choose,
   so a bot's charter and skills can be versioned and shared like a workspace shell?
2. **Session per Slack thread** (proposed), or one long-lived thread per bot, as Grok Bot
   presents it? The proposal keeps both: the DM's top level is the long-lived main session.
3. **Mirrored replies** (proposed: the turn's text goes to Slack), or replies only through an
   explicit `reply` tool (more control, more ways to forget)?
4. **"Reply in #eng" from the app:** post as "Maxim (via Scout)", or just open the thread in
   Slack and keep the app's composer for whispers?
5. **How autonomous by default:**
   - **Careful:** every write asks.
   - **Balanced** (proposed): work in worktrees is free; push, PRs and posting ask.
   - **Hands-off:** only out-of-reach work is denied.
6. **Slack setup:** is a configuration-token paste OK as the main path? It's nearly one click
   per bot after that. The "Add to Slack" manager app (`apps.managedInstall`) may give true one
   click, if your workspace allows it.
7. **Which Slack workspace for testing**, and may I make a test app there for the M0 spike, or
   should the spike only use the fake Slack until you set one up?
8. **Antigravity bots:** should a bot be able to run on `agy` (Neon 4) from the start, or
   Claude first?
