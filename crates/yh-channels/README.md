# yh-channels

Chat channels for YourHarness's bots (docs/bots/README.md). No GPUI, no async runtime: plain
threads and `flume`, the system's TLS (Security.framework through `native-tls`).

- `event.rs`: `ChannelEvent` (`Message`, `Interaction`, `Reaction`, `Stop`, `Connection`),
  whatever the service, serde-friendly.
- `slack/socket.rs`: Socket Mode. `SocketClient::start(app_token, base_url, events)` keeps two
  connections (`apps.connections.open`, then `wss://`), acks each envelope as it's read, drops
  copies (by envelope, `event_id`, `client_msg_id` and the message's channel and `ts`), and
  reopens a connection Slack refreshes while the other one takes events. `stop()` closes them.
- `slack/normalize.rs`: envelopes to events, pure (and tested on its own): mentions, DMs and
  channel messages from people (the bot's own and other bots' dropped), `block_actions`,
  reactions, `agent_session_stopped`.
- `slack/web.rs`: `WebClient`: `auth_test`, `post_message`, `update_message`, `add_reaction`,
  `start_stream` / `append_stream` / `stop_stream`, `set_session_status`
  (`agents.sessions.setStatus`, else `assistant.threads.setStatus`), `conversations_replies`,
  `users_info`, and `call` for the rest. `ok: false` is an error; a 429 waits out `Retry-After`
  for that method only.
- `redact.rs`: `Secret` for tokens and `redact` for any text: `xoxb-`, `xoxp-`, `xoxe-`,
  `xapp-`… never reach a log or an error.
- `fake.rs` (feature `fake`, always in this crate's tests): a fake Slack on 127.0.0.1, Socket
  Mode over `ws://` (hello, envelopes, acks, `disconnect`) and a Web API that records each call.

## Tests

```sh
cargo test -p yh-channels               # against the fake only
cargo test -p yh-channels -- --ignored  # also: TLS reaches slack.com (no token needed)
```

## The echo example

Answers each DM and mention in its thread with `echo: <text>`, after a 👀:

```sh
SLACK_APP_TOKEN=xapp-… SLACK_BOT_TOKEN=xoxb-… cargo run -p yh-channels --example slack_echo
```

The Slack app needs Socket Mode on, an app-level token with `connections:write`, a bot token
with `app_mentions:read`, `im:history`, `chat:write` and `reactions:write`, and the
`app_mention` and `message.im` events.
