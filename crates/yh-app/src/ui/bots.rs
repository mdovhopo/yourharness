//! The Bots page (`Page::Bots`): each bot, what it's doing and how it works. Its sessions (one
//! a conversation a day) with their sub-threads, a click away; what it did lately; its settings:
//! how much it does alone, whose voice it posts in, whom it listens to, memory, hours, charter;
//! its chat connection. State lives in `state/bots.rs`; this draws it.

use crate::state::bots::{BotState, BotThread, Trouble};
use crate::state::workspace::Workspace;
use crate::theme::{space, text, Theme};
use crate::ui::page_icons as icons;
use crate::ui::page_kit::{self, Segment};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable, Selectable, Sizable};
use gpui_kit::{actions, div, prelude::*, px, AnyElement, Context, Entity, FocusHandle, FontWeight, Hsla, SharedString, Subscription, Window};
use yh_channels::secrets::SecretsError;
use yh_channels::slack::setup::{self as slack_setup, TokenKind};
use yh_core::bots::{Autonomy, Bot, Hours};

actions!(bots, [CloseBots]);

pub struct BotsPage {
    workspace: Entity<Workspace>,
    hours: Entity<InputState>,
    charter: Entity<TextareaState>,
    /// The bot the fields hold; a different one chosen fills them again.
    loaded: Option<String>,
    /// Filling the fields: their changes aren't edits.
    loading: bool,
    hours_error: bool,
    /// The New Bot card: open, its fields, the workspace picked.
    new_open: bool,
    new_name: Entity<InputState>,
    new_charter: Entity<TextareaState>,
    new_project: Option<String>,
    slack_token: Entity<InputState>,
    /// Restore Slack Access: the bot whose guide is open, and its fields.
    restoring: Option<String>,
    restore_bot: Entity<InputState>,
    restore_user: Entity<InputState>,
    restore_app: Entity<InputState>,
    width: page_kit::PageWidth,
    /// Add a channel's list: `None` closed, then loading, then what the chat said.
    picking: Option<Option<Result<Vec<yh_channels::ChannelInfo>, String>>>,
    /// Each subscription's instructions field (by `bot|key`), with its subscription.
    briefs: std::collections::HashMap<String, (Entity<TextareaState>, Subscription)>,
    /// Adding a thread (`link`) or keywords (`words`): the field shown.
    adding: Option<&'static str>,
    link_input: Entity<InputState>,
    words_input: Entity<InputState>,
    /// Add a channel's search: filters the list as you type; a pasted link, id or exact name
    /// it doesn't list is looked up.
    channel_query: Entity<InputState>,
    /// Looking a channel up (`true`), or why it wasn't found.
    finding: Option<Result<(), String>>,
    /// The page's scroll, which a field's wheel passes on to at its ends.
    scroll: gpui_kit::ScrollHandle,
    /// New Bot just opened: its fields are emptied at the next draw.
    new_reset: bool,
    /// The last bot opened by name: New Bot closes for it.
    opened_seen: u64,
    /// The last New Bot asked for from a workspace's menu (`bots.new_in`), already opened.
    new_seen: u64,
    pub focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl BotsPage {
    pub fn new(workspace: Entity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let hours = cx.new(|cx| InputState::new(window, cx).placeholder("Always (or e.g. 09:00-18:00 mon-fri)"));
        let charter = growing_field("What it's for, what it should and shouldn't do, in a few lines.", 4, 18, window, cx);
        let new_name = cx.new(|cx| InputState::new(window, cx).placeholder("Scout"));
        let new_charter = growing_field("What it's for, in a few lines. You can change it later.", 4, 18, window, cx);
        let channel_query = cx.new(|cx| InputState::new(window, cx).placeholder("Search, or paste a channel's link, ID or exact name"));
        let slack_token = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder("xoxe-1-… (the refresh token)"));
        let mut token_field = |hint: &'static str| cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(hint));
        let (restore_bot, restore_user, restore_app) = (token_field("xoxb-…"), token_field("xoxp-… (optional)"), token_field("xapp-…"));
        let link_input = cx.new(|cx| InputState::new(window, cx).placeholder("A message's link (Copy Link in Slack)"));
        let words_input = cx.new(|cx| InputState::new(window, cx).placeholder("deploy, outage, invoice"));
        let mut subscriptions = vec![
            cx.subscribe(&new_name, |_, _, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.observe(&workspace, |_, _, cx| cx.notify()),
            cx.subscribe(&link_input, |this, input, e: &InputEvent, cx| {
                if matches!(e, InputEvent::PressEnter { .. }) {
                    let link = input.read(cx).value().trim().to_string();
                    this.add_from_field("link", link, cx);
                }
            }),
            cx.subscribe(&channel_query, |this, input, e: &InputEvent, cx| match e {
                InputEvent::Change => {
                    this.finding = None;
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    let q = input.read(cx).value().trim().to_string();
                    this.pick_channel(q, cx);
                }
                _ => {}
            }),
            cx.subscribe(&words_input, |this, input, e: &InputEvent, cx| {
                if matches!(e, InputEvent::PressEnter { .. }) {
                    let words = input.read(cx).value().trim().to_string();
                    this.add_from_field("words", words, cx);
                }
            }),
            cx.subscribe(&hours, |this, input, e: &InputEvent, cx| {
                if this.loading || !matches!(e, InputEvent::Change | InputEvent::Blur | InputEvent::PressEnter { .. }) {
                    return;
                }
                let text = input.read(cx).value().trim().to_string();
                let parsed = if text.is_empty() { Some(None) } else { Hours::parse(&text).map(Some) };
                this.hours_error = parsed.is_none();
                if let (Some(hours), Some(id)) = (parsed, this.loaded.clone()) {
                    this.workspace.update(cx, |ws, cx| ws.edit_bot(&id, cx, |b| b.hours = hours));
                }
                cx.notify();
            }),
            cx.subscribe(&charter, |this, input, e: &InputEvent, cx| {
                if this.loading || !matches!(e, InputEvent::Blur) {
                    return;
                }
                let text = input.read(cx).value().trim().to_string();
                if let Some(id) = this.loaded.clone() {
                    this.workspace.update(cx, |ws, cx| ws.edit_bot(&id, cx, |b| b.charter = text));
                }
            }),
        ];
        // What's pasted is looked at as it lands (the right kind of token, in the right field).
        for field in [&restore_bot, &restore_user, &restore_app] {
            subscriptions.push(cx.subscribe(field, |this, _, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Change) {
                    if let Some(id) = this.restoring.clone() {
                        this.workspace.update(cx, |ws, _| ws.forget_restore(&id));
                    }
                    cx.notify();
                }
            }));
        }
        let new_open = std::env::var("YH_BOT_NEW_FORM").is_ok_and(|v| v == "1");
        let opened_seen = workspace.read(cx).bots.opened;
        BotsPage { workspace, hours, charter, loaded: None, loading: false, hours_error: false, new_open, new_name, new_charter, new_project: None, slack_token, restoring: None, restore_bot, restore_user, restore_app, width: Default::default(), picking: None, briefs: Default::default(), adding: None, link_input, words_input, channel_query, finding: None, scroll: gpui_kit::ScrollHandle::new(), new_reset: new_open, opened_seen, new_seen: 0, focus: cx.focus_handle(), _subscriptions: subscriptions }
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.workspace.update(cx, |ws, cx| {
            ws.page = None;
            cx.notify();
        });
    }

    /// The fields hold the chosen bot's settings.
    fn load(&mut self, bot: Option<&Bot>, window: &mut Window, cx: &mut Context<Self>) {
        let id = bot.map(|b| b.id.clone());
        if id == self.loaded {
            return;
        }
        self.loading = true;
        let hours = bot.and_then(|b| b.hours.as_ref()).map(Hours::describe).unwrap_or_default();
        let charter = bot.map(|b| b.charter.clone()).unwrap_or_default();
        self.hours.update(cx, |i, cx| i.set_value(hours, window, cx));
        self.charter.update(cx, |i, cx| i.set_value(charter, window, cx));
        self.loading = false;
        self.hours_error = false;
        self.loaded = id;
        self.picking = None;
        self.adding = None;
        self.close_restore(window, cx);
        // `YH_BOT_RESTORE=<bot id>`: Restore Slack Access pressed, `YH_BOT_RESTORE_TOKENS=
        // <bot>,<user>,<app>` pasted, and `YH_BOT_RESTORE_SUBMIT=1` checked (test runs).
        if let Some(id) = self.loaded.clone().filter(|id| std::env::var("YH_BOT_RESTORE").is_ok_and(|v| &v == id)) {
            self.restoring = Some(id);
            if let Ok(tokens) = std::env::var("YH_BOT_RESTORE_TOKENS") {
                let mut t = tokens.split(',').map(str::to_string);
                for field in [&self.restore_bot, &self.restore_user, &self.restore_app] {
                    let text = t.next().unwrap_or_default();
                    field.update(cx, |i, cx| i.set_value(text, window, cx));
                }
                if std::env::var("YH_BOT_RESTORE_SUBMIT").is_ok_and(|v| v == "1") {
                    let page = cx.entity().downgrade();
                    cx.defer(move |cx| {
                        let _ = page.update(cx, |p, cx| p.submit_restore(cx));
                    });
                }
            }
        }
    }

    /// The guide closed, and the tokens in its fields gone.
    fn close_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.restoring.take() {
            self.workspace.update(cx, |ws, _| ws.forget_restore(&id));
        }
        for field in [&self.restore_bot, &self.restore_user, &self.restore_app] {
            field.update(cx, |i, cx| i.set_value("", window, cx));
        }
    }

    fn submit_restore(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.restoring.clone() else { return };
        let read = |f: &Entity<InputState>, cx: &Context<Self>| f.read(cx).value().trim().to_string();
        let (bot, user, app) = (read(&self.restore_bot, cx), read(&self.restore_user, cx), read(&self.restore_app, cx));
        self.workspace.update(cx, |ws, cx| ws.restore_slack_access(&id, app, bot, (!user.is_empty()).then_some(user), cx));
    }

    /// What keeps the bot from its chat, in words, with the way back: asking again, or new
    /// tokens (the guide, open under it).
    fn trouble_card(&mut self, bot: &Bot, trouble: &Trouble, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let name = &bot.name;
        let (title, body) = match trouble {
            Trouble::Secrets(SecretsError::Missing) => (
                format!("{name}'s Slack tokens aren't in your Keychain"),
                format!("They were deleted, or this is another Mac. {name} itself is fine: its sessions, memory and settings are all here. Copy its tokens from Slack again and it carries on."),
            ),
            Trouble::Secrets(SecretsError::Denied) => (
                format!("macOS didn't let YourHarness read {name}'s Slack tokens"),
                "They're still in your Keychain: don't delete them. Press Try Again and choose Always Allow when macOS asks. If it doesn't ask, open Keychain Access, find \"YourHarness bots\" and add YourHarness under Access Control.".into(),
            ),
            Trouble::Secrets(SecretsError::Locked) => ("Your Keychain is locked".into(), format!("{name}'s Slack tokens are in it. Unlock it (Keychain Access, the login keychain), then press Try Again.")),
            Trouble::Secrets(SecretsError::Damaged) => (
                format!("{name}'s Slack tokens can't be read"),
                format!("The Keychain item that holds them was changed. {name} itself is fine: copy its tokens from Slack again and it carries on. That item is left as it is."),
            ),
            Trouble::Secrets(SecretsError::Other(e)) => ("The Keychain didn't open".into(), format!("{name}'s Slack tokens are in it. macOS said: {e}")),
            Trouble::Refused(_) => (
                format!("Slack no longer accepts {name}'s tokens"),
                format!("They were revoked, or its Slack app was uninstalled. {name}'s sessions, memory and settings are all here. Copy its current tokens from Slack and it carries on."),
            ),
            Trouble::Unreachable(e) => (format!("{name} can't reach Slack"), format!("It tries again every minute by itself. ({e})")),
        };
        let open = self.restoring.as_deref() == Some(bot.id.as_str());
        let needs = trouble.needs_tokens();
        let page = cx.entity().downgrade();
        let (ws, id, open_id) = (self.workspace.clone(), bot.id.clone(), bot.id.clone());
        let again = Button::new("bot-try-again").small().label("Try Again").on_click(move |_, _, cx| ws.update(cx, |ws, cx| ws.reconnect_bot(&id, cx)));
        let restore = Button::new("bot-restore").small().label("Restore Slack Access").on_click(move |_, window, cx| {
            let _ = page.update(cx, |p, cx| p.open_restore(open_id.clone(), window, cx));
        });
        let connecting = self.workspace.read(cx).bots.status.get(&bot.id).is_some_and(|s| s == "Connecting…");
        page_kit::card(theme)
            .border_1()
            .border_color(theme.error.opacity(0.45))
            .px(px(space::L))
            .py(px(space::M))
            .flex()
            .flex_col()
            .gap(px(space::S))
            .child(div().text_size(px(text::BODY)).font_weight(FontWeight::SEMIBOLD).text_color(theme.text).child(title))
            .child(div().text_size(px(text::FOOTNOTE)).text_color(theme.secondary).child(body))
            .when(!open, |d| {
                let row = div().flex().gap(px(space::XS));
                d.child(match (needs, trouble) {
                    (true, _) => row.child(restore.primary()).child(again.ghost().disabled(connecting)),
                    (_, Trouble::Unreachable(_)) => row.child(again.disabled(connecting)),
                    _ => row.child(again.primary().disabled(connecting)).child(restore.ghost()),
                })
            })
            .when(open, |d| d.child(self.restore_guide(bot, theme, cx)))
            .into_any_element()
    }

    fn open_restore(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.close_restore(window, cx);
        self.restoring = Some(id);
        self.scroll.set_offset(gpui_kit::point(px(0.), px(0.)));
        self.restore_bot.update(cx, |i, cx| i.focus(window, cx));
        cx.notify();
    }

    /// Restore Slack Access: the two pages of the bot's Slack app that show its tokens, what to
    /// copy on each, and a field for each token.
    fn restore_guide(&mut self, bot: &Bot, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let state = self.workspace.read(cx).restore_state(&bot.id);
        let app_id = bot.channels.iter().find(|c| c.service == "slack").and_then(|c| c.app_id.clone());
        let name = &bot.name;
        let field = |kind: TokenKind, label: &'static str, input: &Entity<InputState>, cx: &Context<Self>| {
            let text = input.read(cx).value().trim().to_string();
            let shape = if text.is_empty() { None } else { Some(kind.check(&text)) };
            // Slack's word on it, else what its look says already.
            let wrong = state.error.as_ref().filter(|(k, _)| *k == Some(kind)).map(|(_, e)| e.clone()).or_else(|| shape.clone().and_then(Result::err));
            let good = wrong.is_none() && shape.is_some();
            let el = div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::S))
                        .child(div().flex_none().w(px(150.)).text_size(px(text::FOOTNOTE)).text_color(theme.text).child(label))
                        .child(div().flex_1().min_w_0().child(Input::new(input).small().disabled(state.busy)))
                        .child(div().flex_none().w(px(14.)).when(good, |d| d.child(icons::check().size(px(14.)).text_color(theme.success)))),
                )
                .when_some(wrong, |d, e| d.child(div().pl(px(150. + space::S)).text_size(px(text::CAPTION)).text_color(theme.error).child(e)));
            // Slack's no doesn't hold the button: the same tokens can be checked again (it may
            // not have been reached).
            (el, shape.is_some_and(|s| s.is_ok()), text.is_empty())
        };
        let (bot_field, bot_ok, _) = field(TokenKind::Bot, "Bot User OAuth Token", &self.restore_bot, cx);
        let (user_field, user_ok, user_empty) = field(TokenKind::User, "User OAuth Token", &self.restore_user, cx);
        let (app_field, app_ok, _) = field(TokenKind::App, "App-level token", &self.restore_app, cx);
        let ready = bot_ok && app_ok && (user_ok || user_empty);
        let step = |n: &'static str, title: String, note: String, open: (&'static str, &'static str, String), ws: Entity<Workspace>| {
            let (id, label, url) = open;
            div()
                .flex()
                .items_start()
                .gap(px(space::M))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(div().text_size(px(text::BODY)).font_weight(FontWeight::MEDIUM).text_color(theme.text).child(format!("{n}. {title}")))
                        .child(div().text_size(px(text::FOOTNOTE)).text_color(theme.secondary).child(note)),
                )
                .child(Button::new(id).small().label(label).on_click(move |_, _, cx| ws.read(cx).open_slack_page(&url)))
        };
        let oauth = step(
            "1",
            "Copy its bot and user tokens".into(),
            format!("Under OAuth Tokens, press Copy next to each one. Be signed in to Slack as the person who made {name}. If no tokens are there, press Install first. Without the user token, {name} can't post as you or hear your messages."),
            ("bot-restore-oauth", "Open OAuth Page", slack_setup::oauth_page(app_id.as_deref())),
            self.workspace.clone(),
        );
        let general = step(
            "2",
            "Copy its app-level token".into(),
            "Under App-Level Tokens, click the token's name, then Copy. If there isn't one, press Generate Token and Scopes, add connections:write, and generate it.".into(),
            ("bot-restore-general", "Open Basic Information", slack_setup::app_token_page(app_id.as_deref())),
            self.workspace.clone(),
        );
        let page = cx.entity().downgrade();
        let close = page.clone();
        let line = || div().h(px(1.)).bg(theme.separator).my(px(space::XS));
        div()
            .flex()
            .flex_col()
            .gap(px(space::S))
            .child(line())
            .child(oauth)
            .child(bot_field)
            .child(user_field)
            .child(line())
            .child(general)
            .child(app_field)
            .child(line())
            .when_some(state.error.clone().filter(|(k, _)| k.is_none()), |d, (_, e)| d.child(div().text_size(px(text::FOOTNOTE)).text_color(theme.error).child(e)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(space::XS))
                    .child(div().flex_1().min_w_0().text_size(px(text::CAPTION)).text_color(theme.secondary).child(format!("Slack is asked whether they're {name}'s, then they're kept in your Keychain. If Slack says the app doesn't exist, it was deleted: make a new bot instead.")))
                    .child(Button::new("bot-restore-cancel").small().ghost().label("Cancel").disabled(state.busy).on_click(move |_, window, cx| {
                        let _ = close.update(cx, |p, cx| {
                            p.close_restore(window, cx);
                            cx.notify();
                        });
                    }))
                    .child(Button::new("bot-restore-go").small().primary().label(if state.busy { "Checking with Slack…" } else { "Check and Connect" }).disabled(!ready || state.busy).on_click(move |_, _, cx| {
                        let _ = page.update(cx, |p, cx| p.submit_restore(cx));
                    })),
            )
            .into_any_element()
    }

    /// Adds what the thread or keywords field holds.
    fn add_from_field(&mut self, what: &'static str, value: String, cx: &mut Context<Self>) {
        let Some(bot) = self.loaded.clone() else { return };
        if value.is_empty() {
            return;
        }
        self.workspace.update(cx, |ws, cx| {
            if what == "link" {
                ws.subscribe_thread_link(&bot, &value, cx);
            } else {
                let words: Vec<String> = value.split(',').map(|w| w.trim().to_string()).filter(|w| !w.is_empty()).collect();
                let mut sub = yh_core::bots::Subscription::new(&crate::state::bots::new_sub_id(), "slack", yh_core::bots::Kind::Keywords);
                sub.words = words;
                ws.add_subscription(&bot, sub, cx);
            }
        });
        self.adding = None;
        cx.notify();
    }

    /// Adds the channel the search names: the one row it leaves, or one it's looked up by its
    /// link, id or exact name.
    fn pick_channel(&mut self, query: String, cx: &mut Context<Self>) {
        let Some(bot) = self.loaded.clone() else { return };
        if query.is_empty() {
            return;
        }
        let watched: Vec<String> = self.workspace.read(cx).bot(&bot).map(|b| b.watch.iter().map(|w| w.conversation.clone()).collect()).unwrap_or_default();
        if let Some(Some(Ok(list))) = &self.picking {
            let hits = channel_matches(list, &query, &watched);
            let exact = hits.iter().find(|c| c.name.trim_start_matches('#').eq_ignore_ascii_case(query.trim_start_matches('#')) || c.id == query);
            if let Some(c) = exact.or(if hits.len() == 1 { hits.first() } else { None }).cloned().cloned() {
                self.workspace.update(cx, |ws, cx| ws.watch_channel(&bot, c, cx));
                self.picking = None;
                cx.notify();
                return;
            }
        }
        self.finding = Some(Ok(()));
        let page = cx.entity().downgrade();
        let bot_id = bot.clone();
        self.workspace.update(cx, |ws, cx| {
            ws.find_bot_channel(&bot_id, query, cx, move |ws, found, cx| {
                match found {
                    Ok(c) if ws.bot(&bot).is_some_and(|b| b.watching("slack", &c.id).is_some()) => {
                        let _ = page.update(cx, |p, cx| {
                            p.finding = Some(Err(format!("It already listens to {}.", c.name)));
                            cx.notify();
                        });
                    }
                    Ok(c) => {
                        ws.watch_channel(&bot, c, cx);
                        let _ = page.update(cx, |p, cx| {
                            p.finding = None;
                            p.picking = None;
                            cx.notify();
                        });
                    }
                    Err(e) => {
                        let _ = page.update(cx, |p, cx| {
                            p.finding = Some(Err(e));
                            cx.notify();
                        });
                    }
                }
            })
        });
        cx.notify();
    }

    /// A subscription's instructions field, made the first time it's drawn.
    fn brief(&mut self, bot: &str, w: &yh_core::bots::Subscription, window: &mut Window, cx: &mut Context<Self>) -> Entity<TextareaState> {
        let key = format!("{bot}|{}", w.key());
        if let Some((e, _)) = self.briefs.get(&key) {
            return e.clone();
        }
        let hint = match w.kind {
            yh_core::bots::Kind::Channel => "What to do here, e.g. \"Look into each new error; if it's ours, open a fix PR and post its link in the alert's thread.\"",
            yh_core::bots::Kind::YourDms => "What to do, e.g. \"Tell me who wants what; answer scheduling questions from my calendar; draft the rest.\"",
            yh_core::bots::Kind::YourMentions => "What to do, e.g. \"If it's a review request, review the PR and draft my answer.\"",
            _ => "What to do with what it catches.",
        };
        let e = growing_field(hint, 3, 14, window, cx);
        e.update(cx, |i, cx| i.set_value(w.brief.clone(), window, cx));
        let (bot, k) = (bot.to_string(), w.key());
        let sub = cx.subscribe(&e, move |this, input, ev: &InputEvent, cx| {
            if !matches!(ev, InputEvent::Blur) {
                return;
            }
            let text = input.read(cx).value().trim().to_string();
            this.workspace.update(cx, |ws, cx| ws.edit_watch(&bot, &k, cx, |w| w.brief = text));
        });
        self.briefs.insert(key, (e.clone(), sub));
        e
    }

    /// What it listens to: your DMs always, then each subscription (a channel, a thread,
    /// keywords, what reaches you) with whose messages count, what it does with them and how;
    /// then ways to add more.
    fn listens_card(&mut self, bot: &Bot, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        use yh_core::bots::{Action, Kind};
        let ws_e = self.workspace.clone();
        let page = cx.entity().downgrade();
        let hears = self.workspace.read(cx).hears_for_owner(&bot.id);
        let access = self.workspace.read(cx).access_stage(&bot.id).cloned();
        let now = crate::state::bots::now();
        let mut card = page_kit::card(theme).px(px(space::L)).py(px(space::M)).flex().flex_col().gap(px(space::S));
        // Messages to it: whom it answers in its DMs, and in mentions of it and threads it
        // speaks in (no one, you, anyone): the choices that aren't a subscription's.
        let reach_row = |dm: bool, title: &'static str| {
            use yh_core::bots::Reach;
            let now = bot.reach(dm);
            let seg = |label: &'static str, r: Reach| {
                let (ws, b) = (ws_e.clone(), bot.id.clone());
                let id = SharedString::from(format!("direct-{}-{}", if dm { "dm" } else { "mention" }, match r { Reach::Off => "off", Reach::Owner => "you", Reach::Anyone => "anyone" }));
                Segment::new(id, label, now == r, move |_, _, cx| ws.update(cx, |ws, cx| ws.edit_bot(&b, cx, |b| b.set_reach(dm, r))))
            };
            let note = match (dm, now) {
                (true, Reach::Off) => "It answers no one in its DMs. It still asks you there, and your ✅ and buttons still count.",
                (true, Reach::Owner) => "It answers you in its DMs; others' DMs to it are context it never takes orders from.",
                (true, Reach::Anyone) => "It answers anyone who DMs it, within its rules.",
                (false, Reach::Off) => "It doesn't answer @mentions or follow threads (subscriptions still count).",
                (false, Reach::Owner) => "It answers your @mentions, then follows that thread and the ones it starts: your replies there need no tag, and it speaks only when they're for it. Others' are context.",
                (false, Reach::Anyone) => "It answers anyone's @mentions, then follows that thread and the ones it starts: replies there need no tag, and it speaks only when they're for it. Within its rules.",
            };
            div()
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap(px(space::S))
                        .child(div().w(px(170.)).flex_none().text_size(px(text::FOOTNOTE)).text_color(theme.text).child(title))
                        .child(page_kit::segmented(vec![seg("Off", Reach::Off), seg("From you", Reach::Owner), seg("From anyone", Reach::Anyone)], theme)),
                )
                .child(div().text_size(px(text::CAPTION)).text_color(theme.secondary).child(note))
        };
        card = card.child(
            div()
                .flex()
                .flex_col()
                .gap(px(space::XS + 2.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::S))
                        .child(page_kit::icon_tile(icons::message_square(), 26., theme))
                        .child(div().flex_1().min_w(px(80.)).truncate().text_size(px(text::BODY)).font_weight(FontWeight::MEDIUM).text_color(theme.text).child(format!("Messages to {}", bot.name))),
                )
                .child(reach_row(true, "Its DMs"))
                .child(reach_row(false, "Mentions and its threads")),
        );
        for w in bot.watch.clone() {
            let brief = self.brief(&bot.id, &w, window, cx);
            let key = w.key();
            let seg = |id: &str, label: &'static str, on: bool, change: fn(&mut yh_core::bots::Subscription)| {
                let (ws, b, k) = (ws_e.clone(), bot.id.clone(), key.clone());
                Segment::new(SharedString::from(format!("sub-{id}-{k}")), label, on, move |_, _, cx| ws.update(cx, |ws, cx| ws.edit_watch(&b, &k, cx, change)))
            };
            let mut controls = div().flex().items_center().flex_wrap().gap(px(space::S));
            if w.kind == Kind::Channel {
                controls = controls.child(page_kit::segmented(vec![seg("mentions", "Mentions", !w.every, |w| w.every = false), seg("every", "Every message", w.every, |w| w.every = true)], theme));
            }
            if !w.kind.about_owner() {
                controls = controls.child(page_kit::segmented(vec![seg("you", "From you", !w.anyone, |w| w.anyone = false), seg("anyone", "From anyone", w.anyone, |w| w.anyone = true)], theme));
            }
            controls = controls.child(page_kit::segmented(
                vec![
                    seg("handle", "Handle", w.action == Action::Handle, |w| w.action = Action::Handle),
                    seg("tell", "Tell Me", w.action == Action::Tell, |w| w.action = Action::Tell),
                    seg("read", "Just Read", w.action == Action::Read, |w| w.action = Action::Read),
                ],
                theme,
            ));
            let whose = if w.kind.about_owner() { "people's and apps'" } else if w.anyone { "anyone's (people's and apps')" } else { "yours" };
            let what = match w.kind {
                Kind::Channel if w.every => "every message here".to_string(),
                Kind::Channel => "mentions of it here".to_string(),
                Kind::Thread => "every reply in this thread".to_string(),
                Kind::Keywords => format!("messages with {} wherever it hears", w.words.iter().map(|x| format!("“{x}”")).collect::<Vec<_>>().join(" or ")),
                Kind::YourDms => "what people write to you in DMs and group DMs".to_string(),
                Kind::YourMentions => "messages that @mention you".to_string(),
                Kind::YourThreads => "replies in threads you started or wrote in".to_string(),
            };
            let does = match w.action {
                Action::Handle if w.kind == Kind::YourDms => "it works on them and drafts your answer, which goes out as you once you ✅ it (Hands-off: by itself).",
                Action::Handle if w.kind.about_owner() => "it works on them and answers there: under its own name where it's in the channel, elsewhere as you once you ✅ it.",
                Action::Handle => "it takes them up as requests and answers there, within its rules.",
                Action::Tell => "it tells you about them in its DM, with what it suggests; nothing is said there.",
                Action::Read => "it only reads them, so it can tell you what happened when you ask.",
            };
            let note = format!("Takes {what}, {whose}: {does}");
            let (title, icon) = match w.kind {
                Kind::Channel => (if w.name.is_empty() { w.conversation.clone() } else { w.name.clone() }, icons::hash()),
                Kind::Thread => (format!("Thread: {}", if w.name.is_empty() { w.thread.clone().unwrap_or_default() } else { w.name.clone() }), icons::message_square()),
                Kind::Keywords => (format!("Keywords: {}", w.words.join(", ")), icons::zap()),
                k => (k.label().to_string(), icons::bot()),
            };
            let mut chips = div().flex().items_center().gap(px(4.));
            if w.by_bot {
                chips = chips.child(page_kit::quiet_chip(format!("added by {}", bot.name), theme));
            }
            if let Some(u) = w.until {
                chips = chips.child(page_kit::quiet_chip(if u > now { format!("until {}", yh_core::bots::day_label(u)) } else { "lapsed".to_string() }, theme));
            }
            if w.kind.about_owner() && hears == Some(false) {
                chips = chips.child(page_kit::quiet_chip("needs Update Slack Access", theme));
            }
            let (ws, b, k) = (ws_e.clone(), bot.id.clone(), key.clone());
            let (ws2, b2, k2, paused) = (ws_e.clone(), bot.id.clone(), key.clone(), w.paused);
            card = card.child(div().h(px(1.)).bg(theme.separator).my(px(space::XS))).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::XS + 2.))
                    .when(w.paused, |d| d.opacity(0.6))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(space::S))
                            .child(page_kit::icon_tile(icon, 26., theme))
                            .child(div().flex_1().min_w(px(80.)).truncate().text_size(px(text::BODY)).font_weight(FontWeight::MEDIUM).text_color(theme.text).child(title))
                            .child(chips)
                            .child(Button::new(SharedString::from(format!("pause-{key}"))).xsmall().ghost().label(if paused { "Resume" } else { "Pause" }).on_click(move |_, _, cx| ws2.update(cx, |ws, cx| ws.edit_watch(&b2, &k2, cx, |w| w.paused = !w.paused))))
                            .child(Button::new(SharedString::from(format!("unwatch-{key}"))).xsmall().ghost().label("Remove").on_click(move |_, _, cx| ws.update(cx, |ws, cx| ws.unwatch_channel(&b, &k, cx)))),
                    )
                    .child(controls)
                    .child(div().text_size(px(text::CAPTION)).text_color(theme.secondary).child(note))
                    .child(page_kit::card(theme).px(px(space::S)).py(px(6.)).child(page_kit::wheel_passes_to_page(&brief, &self.scroll, Textarea::new(&brief).appearance(false)))),
            );
        }
        // What reaches you needs the bot's Slack app to hear for you.
        if bot.listens_for_owner() && hears == Some(false) || access.is_some() {
            let (ws, b) = (ws_e.clone(), bot.id.clone());
            let busy = access.as_ref().is_some_and(|a| a.starts_with("Updating") || a.starts_with("Install"));
            card = card.child(div().h(px(1.)).bg(theme.separator).my(px(space::XS))).child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(space::S))
                    .child(div().flex_1().text_size(px(text::FOOTNOTE)).text_color(theme.secondary).child(access.clone().unwrap_or_else(|| "It doesn't hear what reaches you yet: its Slack app needs your DMs' and channels' events, and you install it again to allow them.".into())))
                    .child(Button::new("update-access").small().primary().label("Update Slack Access").disabled(busy).on_click(move |_, _, cx| ws.update(cx, |ws, cx| ws.update_slack_access(&b, cx)))),
            );
        }
        // Adding: a channel from the list, a thread by its link, keywords, what reaches you.
        let watched: Vec<String> = bot.watch.iter().filter(|w| w.kind == Kind::Channel).map(|w| w.conversation.clone()).collect();
        let open = page.clone();
        let bot_id = bot.id.clone();
        let mut footer = div().flex().items_center().flex_wrap().gap(px(space::S)).child(Button::new("watch-channel").small().icon(icons::hash()).label(if self.picking.is_some() { "Close the List" } else { "Channel…" }).on_click(move |_, window, cx| {
            let _ = open.update(cx, |p, cx| {
                p.adding = None;
                p.finding = None;
                if p.picking.take().is_some() {
                    cx.notify();
                    return;
                }
                p.picking = Some(None);
                p.channel_query.update(cx, |i, cx| {
                    i.set_value("", window, cx);
                    i.focus(window, cx);
                });
                let page = cx.entity().downgrade();
                p.workspace.update(cx, |ws, cx| {
                    ws.bot_channels(&bot_id, cx, move |_, list, cx| {
                        let _ = page.update(cx, |p, cx| {
                            if p.picking.is_some() {
                                p.picking = Some(Some(list));
                                cx.notify();
                            }
                        });
                    })
                });
                cx.notify();
            });
        }));
        for (what, label, icon) in [("link", "Thread…", icons::message_square()), ("words", "Keywords…", icons::zap())] {
            let open = page.clone();
            footer = footer.child(Button::new(SharedString::from(format!("add-{what}"))).small().icon(icon).label(label).selected(self.adding == Some(what)).on_click(move |_, window, cx| {
                let _ = open.update(cx, |p, cx| {
                    p.picking = None;
                    p.adding = if p.adding == Some(what) { None } else { Some(what) };
                    let field = if what == "link" { p.link_input.clone() } else { p.words_input.clone() };
                    field.update(cx, |i, cx| {
                        i.set_value("", window, cx);
                        i.focus(window, cx);
                    });
                    cx.notify();
                });
            }));
        }
        for kind in [Kind::YourDms, Kind::YourMentions, Kind::YourThreads] {
            if bot.watch.iter().any(|w| w.kind == kind) {
                continue;
            }
            let (ws, b) = (ws_e.clone(), bot.id.clone());
            footer = footer.child(Button::new(SharedString::from(format!("add-{kind:?}"))).small().ghost().icon(icons::bot()).label(kind.label()).on_click(move |_, _, cx| {
                ws.update(cx, |ws, cx| ws.add_subscription(&b, yh_core::bots::Subscription::new(&crate::state::bots::new_sub_id(), "slack", kind), cx));
            }));
        }
        card = card.child(div().h(px(1.)).bg(theme.separator).my(px(space::XS))).child(footer);
        if let Some(what) = self.adding {
            let field = if what == "link" { self.link_input.clone() } else { self.words_input.clone() };
            let page2 = page.clone();
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(space::S))
                    .child(div().flex_1().child(Input::new(&field).small()))
                    .child(Button::new("add-field").small().primary().label(if what == "link" { "Follow Thread" } else { "Add Keywords" }).on_click(move |_, _, cx| {
                        let _ = page2.update(cx, |p, cx| {
                            let field = if what == "link" { p.link_input.clone() } else { p.words_input.clone() };
                            let value = field.read(cx).value().trim().to_string();
                            p.add_from_field(what, value, cx);
                        });
                    })),
            );
            card = card.child(div().text_size(px(text::CAPTION)).text_color(theme.tertiary).child(if what == "link" { "Every reply in that thread, from anyone. It tells you about them (change it to Handle once added)." } else { "Whole words, commas between them, in any channel it hears (yours too, once it hears for you)." }));
        }
        let lately = self.workspace.read(cx).heard_lately(&bot.id);
        if !lately.is_empty() && self.picking.is_none() && self.adding.is_none() {
            let mut list = div().flex().flex_col().gap(px(2.)).child(div().text_size(px(text::CAPTION)).font_weight(FontWeight::MEDIUM).text_color(theme.secondary).child("Caught lately"));
            for h in lately.iter().rev().take(5) {
                let line: String = h.text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(90).collect();
                list = list.child(
                    div()
                        .flex()
                        .gap(px(space::S))
                        .text_size(px(text::CAPTION))
                        .child(div().flex_none().text_color(theme.tertiary).child(yh_core::bots::clock_of(h.at)))
                        .child(div().flex_none().text_color(theme.secondary).child(format!("{} · {} · {}", h.who, h.place, h.action.word())))
                        .child(div().flex_1().min_w_0().truncate().text_color(theme.text).child(line)),
                );
            }
            card = card.child(div().h(px(1.)).bg(theme.separator).my(px(space::XS))).child(list);
        }
        // The search shows as soon as the list opens (it has the keyboard), the list under it
        // once Slack answers; a pasted link, id or name is looked up whether it's listed or not.
        if self.picking.is_some() {
            let query = self.channel_query.read(cx).value().trim().to_string();
            let page_f = page.clone();
            let looking = matches!(self.finding, Some(Ok(())));
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(space::S))
                    .child(div().flex_1().child(Input::new(&self.channel_query).small()))
                    .child(Button::new("find-channel").small().label(if looking { "Looking…" } else { "Add" }).disabled(query.is_empty() || looking).on_click(move |_, _, cx| {
                        let _ = page_f.update(cx, |p, cx| {
                            let q = p.channel_query.read(cx).value().trim().to_string();
                            p.pick_channel(q, cx);
                        });
                    })),
            );
            if let Some(Err(e)) = &self.finding {
                card = card.child(div().text_size(px(text::CAPTION)).text_color(theme.error).child(e.clone()));
            }
        }
        match &self.picking {
            None => {}
            Some(None) => card = card.child(div().text_size(px(text::FOOTNOTE)).text_color(theme.secondary).child("Reading the channels…")),
            Some(Some(Err(e))) => card = card.child(div().text_size(px(text::FOOTNOTE)).text_color(theme.error).child(e.clone())),
            Some(Some(Ok(list))) => {
                let query = self.channel_query.read(cx).value().trim().to_string();
                let left: Vec<yh_channels::ChannelInfo> = channel_matches(list, &query, &watched).into_iter().cloned().collect();
                let mut rows = div().id("watch-list").flex().flex_col().max_h(px(280.)).overflow_y_scroll();
                if left.is_empty() && !matches!(self.finding, Some(Err(_))) {
                    let none = if query.is_empty() {
                        "No other channels. For a private one, invite it there first (/invite in that channel).".to_string()
                    } else {
                        format!("None of the {} channels listed matches. Press Add to look “{query}” up: an exact name, or the channel's link or ID (in Slack, the channel's details).", list.len())
                    };
                    rows = rows.child(div().py(px(space::XS)).text_size(px(text::FOOTNOTE)).text_color(theme.secondary).child(none));
                }
                let shown = left.len().min(200);
                for c in left.into_iter().take(200) {
                    let (ws, b, page) = (ws_e.clone(), bot.id.clone(), page.clone());
                    let chip = if c.member { "It's in it" } else if c.private { "Hears it through you" } else { "Joins it" };
                    rows = rows.child(
                        div()
                            .id(SharedString::from(format!("pick-{}", c.id)))
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(space::S))
                            .h(px(28.))
                            .px(px(space::S))
                            .rounded(px(crate::theme::radius::MEDIUM))
                            .hover(|s| s.bg(theme.hover))
                            .cursor_pointer()
                            .child(div().flex_1().min_w_0().truncate().text_size(px(text::BODY)).text_color(theme.text).child(c.name.clone()))
                            .child(page_kit::quiet_chip(chip, theme))
                            .on_click(move |_, _, cx| {
                                let c = c.clone();
                                ws.update(cx, |ws, cx| ws.watch_channel(&b, c, cx));
                                let _ = page.update(cx, |p, cx| {
                                    p.picking = None;
                                    cx.notify();
                                });
                            }),
                    );
                }
                card = card.child(rows);
                let total = channel_matches(list, &query, &watched).len();
                if total > shown {
                    card = card.child(div().text_size(px(text::CAPTION)).text_color(theme.tertiary).child(format!("{shown} of {total} shown: type more of its name to narrow them.")));
                }
            }
        }
        card.into_any_element()
    }
}

impl BotsPage {
    /// The New Bot card: a name, its workspace, a charter, Slack; then one button.
    fn new_bot_card(&mut self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let ws = self.workspace.read(cx);
        let bot_names: Vec<String> = ws.bots().into_iter().map(|b| b.name).collect();
        let home = ws.home_project();
        let projects: Vec<(String, String)> = ws.projects.iter().map(|p| (p.id.clone(), if Some(&p.id) == home.as_ref() { "Home".to_string() } else { p.name.clone() })).collect();
        let fallback = ws.selected_thread().map(|t| t.read(cx).meta.project_id.clone()).or_else(|| projects.iter().find(|(id, _)| Some(id) != home.as_ref()).map(|(id, _)| id.clone()));
        if self.new_project.as_ref().is_none_or(|p| !projects.iter().any(|(id, _)| id == p)) {
            self.new_project = fallback;
        }
        // Read off the main thread, once: until it answers, the token field shows.
        let ready = ws.slack_ready();
        let slack_trouble = ws.bots.slack_trouble.clone();
        let setup = ws.bots.setup.clone();
        if ready.is_none() {
            let w = self.workspace.clone();
            cx.defer(move |cx| w.update(cx, |ws, cx| ws.check_slack_ready(cx)));
        }
        let ready = ready.unwrap_or(false);
        let busy = setup.as_ref().is_some_and(|s| s.busy);
        let name = self.new_name.read(cx).value().trim().to_string();
        // Names are unique: two bots of one name couldn't be told apart in the chat or here.
        let taken = !name.is_empty() && bot_names.iter().any(|b| b.trim().eq_ignore_ascii_case(&name));
        let page = cx.entity().downgrade();

        let mut chips = div().flex().flex_wrap().gap(px(space::XS));
        for (id, label) in projects {
            let on = self.new_project.as_deref() == Some(id.as_str());
            let page = page.clone();
            chips = chips.child(
                div()
                    .id(SharedString::from(format!("new-bot-project-{id}")))
                    .px(px(space::S))
                    .py(px(3.))
                    .rounded(px(crate::theme::radius::MEDIUM))
                    .border_1()
                    .border_color(if on { theme.accent } else { theme.separator })
                    .bg(if on { theme.accent.opacity(0.12) } else { theme.card })
                    .text_size(px(text::FOOTNOTE))
                    .text_color(if on { theme.text } else { theme.secondary })
                    .cursor_pointer()
                    .child(label)
                    .on_click(move |_, _, cx| {
                        let _ = page.update(cx, |p, cx| {
                            p.new_project = Some(id.clone());
                            cx.notify();
                        });
                    }),
            );
        }

        let slack: AnyElement = if ready {
            div().text_size(px(text::FOOTNOTE)).text_color(theme.secondary).child("It gets a Slack app of its own, with its name. You allow it once in your browser, where you're signed in to Slack.").into_any_element()
        } else {
            let (ws_c, token) = (self.workspace.clone(), self.slack_token.clone());
            div()
                .flex()
                .flex_col()
                .gap(px(space::XS))
                // Connected before, perhaps, and the Keychain won't say: allowing it is enough.
                .when_some(slack_trouble, |d, e| {
                    let ws = self.workspace.clone();
                    d.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(space::S))
                            .child(div().flex_1().min_w_0().text_size(px(text::FOOTNOTE)).text_color(theme.error).child(format!("{e} If you connected your workspace before, allow it and try again; it needn't be connected twice.")))
                            .child(Button::new("slack-ready-again").small().label("Try Again").on_click(move |_, _, cx| ws.update(cx, |ws, cx| ws.recheck_slack_ready(cx)))),
                    )
                })
                .child(div().text_size(px(text::FOOTNOTE)).text_color(theme.secondary).child("Connect your Slack workspace once: at api.slack.com/apps, under Your App Configuration Tokens, press Generate Token and paste its refresh token here. It stays in your Keychain."))
                .child(
                    div()
                        .flex()
                        .gap(px(space::XS))
                        .child(div().flex_1().child(Input::new(&self.slack_token).small()))
                        .child(Button::new("slack-get-token").small().ghost().label("Get a Token").on_click(|_, _, cx| cx.open_url("https://api.slack.com/apps")))
                        .child(Button::new("slack-connect").small().label("Connect").on_click(move |_, _, cx| {
                            let refresh = token.read(cx).value().trim().to_string();
                            if !refresh.is_empty() {
                                ws_c.update(cx, |ws, cx| ws.connect_slack_workspace(refresh, cx));
                            }
                        })),
                )
                .into_any_element()
        };

        let status: Option<AnyElement> = setup.as_ref().map(|s| {
            let ws_o = self.workspace.clone();
            div()
                .flex()
                .items_center()
                .gap(px(space::S))
                .text_size(px(text::FOOTNOTE))
                .when_some(s.error.clone(), |d, e| d.child(div().text_color(theme.error).child(e)))
                .when(s.error.is_none() && !s.stage.is_empty(), |d| d.child(div().text_color(theme.secondary).child(s.stage.clone())))
                .when(s.authorize_url.is_some() && s.busy, |d| d.child(Button::new("bot-setup-reopen").xsmall().ghost().label("Open the Page Again").on_click(move |_, _, cx| ws_o.read(cx).reopen_setup_page())))
                .into_any_element()
        });

        let (ws_create, ws_cancel, name_e, charter_e) = (self.workspace.clone(), self.workspace.clone(), self.new_name.clone(), self.new_charter.clone());
        let project = self.new_project.clone();
        let page_close = page.clone();
        page_kit::card(theme)
            .px(px(space::L))
            .py(px(space::M))
            .flex()
            .flex_col()
            .gap(px(space::S))
            .child(page_kit::section_title("New Bot", None, theme))
            .child(div().text_size(px(text::FOOTNOTE)).text_color(theme.secondary).child("A new bot of its own, with its own Slack app and name. Your other bots stay as they are."))
            .child(page_kit::form_row(
                "Name",
                div().flex().flex_col().gap(px(2.)).child(Input::new(&self.new_name).small()).when(taken, |d| d.child(div().text_size(px(text::CAPTION)).text_color(theme.error).child(format!("There's a bot named {name} already: give this one another name.")))).into_any_element(),
                theme,
            ))
            .child(page_kit::form_row("Works in", chips.into_any_element(), theme))
            .child(page_kit::group_label("Charter", theme))
            .child(page_kit::card(theme).px(px(space::S)).py(px(6.)).child(page_kit::wheel_passes_to_page(&self.new_charter, &self.scroll, Textarea::new(&self.new_charter).appearance(false))))
            .child(page_kit::group_label("Slack", theme))
            .child(slack)
            .children(status)
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(space::XS))
                    .child(Button::new("new-bot-cancel").small().ghost().label("Cancel").on_click(move |_, _, cx| {
                        ws_cancel.update(cx, |ws, cx| ws.cancel_setup(cx));
                        let _ = page_close.update(cx, |p, cx| {
                            p.new_open = false;
                            cx.notify();
                        });
                    }))
                    .child(
                        Button::new("new-bot-create")
                            .small()
                            .primary()
                            .label(if busy { "Making…" } else { "Create Bot" })
                            .disabled(busy || !ready || name.is_empty() || taken || project.is_none())
                            .on_click(move |_, _, cx| {
                                let name = name_e.read(cx).value().trim().to_string();
                                let charter = charter_e.read(cx).value().trim().to_string();
                                if let (false, Some(project)) = (name.is_empty(), project.clone()) {
                                    ws_create.update(cx, |ws, cx| ws.create_bot(name, project, charter, cx));
                                }
                            }),
                    ),
            )
            .into_any_element()
    }
}

/// A multi-line field that grows with its text from `min` to `max` lines, then scrolls; no
/// bounce at its ends, where the wheel goes on to the page (`page_kit::wheel_passes_to_page`).
fn growing_field(placeholder: &'static str, min: usize, max: usize, window: &mut Window, cx: &mut Context<BotsPage>) -> Entity<TextareaState> {
    cx.new(|cx| {
        let mut s = TextareaState::new(window, cx).placeholder(placeholder).scroll_bounce(false);
        s.set_auto_grow(min, max, cx);
        s
    })
}

/// The channels a search leaves, those it doesn't listen to yet: by name (with or without `#`)
/// or id, anywhere in it, those starting with it first.
fn channel_matches<'a>(list: &'a [yh_channels::ChannelInfo], query: &str, watched: &[String]) -> Vec<&'a yh_channels::ChannelInfo> {
    let q = query.trim().trim_start_matches('#').to_lowercase();
    let mut out: Vec<&yh_channels::ChannelInfo> = list
        .iter()
        .filter(|c| !watched.contains(&c.id) && (c.member || c.owner_in || !c.private))
        .filter(|c| q.is_empty() || c.name.to_lowercase().contains(&q) || c.id.to_lowercase() == q)
        .collect();
    if !q.is_empty() {
        out.sort_by_key(|c| !c.name.trim_start_matches('#').to_lowercase().starts_with(&q));
    }
    out
}

fn state_color(state: &BotState, theme: &Theme) -> Hsla {
    match state {
        BotState::Working => theme.accent,
        BotState::Idle => theme.success,
        BotState::Waiting | BotState::Paused => theme.warning,
        BotState::Offline(_) | BotState::NeedsAccess(_) => theme.error,
        BotState::Off | BotState::Connecting | BotState::AfterHours(_) => theme.tertiary,
    }
}

/// A switch row: what it does, a line on what that means, the switch.
fn switch_row(id: &'static str, label: &'static str, note: &'static str, on: bool, theme: &Theme, change: impl Fn(&mut Bot, bool) + 'static, ws: Entity<Workspace>, bot: String) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(px(space::M))
        .py(px(space::XS + 1.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(1.))
                .child(div().text_size(px(text::BODY)).text_color(theme.text).child(label))
                .child(div().text_size(px(text::CAPTION)).text_color(theme.secondary).child(note)),
        )
        .child(Switch::new(id).checked(on).on_change(move |on, _, cx| {
            let on = *on;
            ws.update(cx, |ws, cx| ws.edit_bot(&bot, cx, |b| change(b, on)));
        }))
        .into_any_element()
}

fn thread_row(t: &BotThread, nested: bool, ws: Entity<Workspace>, theme: &Theme) -> AnyElement {
    let ws_click = ws.clone();
    let (label, color) = if t.waiting {
        ("Waiting for you", theme.warning)
    } else if t.running {
        ("Working", theme.accent)
    } else if t.settled {
        ("Settled", theme.tertiary)
    } else {
        ("Idle", theme.tertiary)
    };
    let id = t.id.clone();
    div()
        .id(SharedString::from(format!("bot-thread-{}", t.id)))
        .flex()
        .items_center()
        .gap(px(space::S))
        .h(px(30.))
        .pl(px(if nested { space::XL + space::S } else { space::M }))
        .pr(px(space::M))
        .rounded(px(crate::theme::radius::MEDIUM))
        .hover(|s| s.bg(theme.hover))
        .cursor_pointer()
        .child(page_kit::dot(color, 7.))
        .child(div().flex_1().min_w_0().truncate().text_size(px(text::BODY)).text_color(if t.settled { theme.secondary } else { theme.text }).child(t.title.clone()))
        .when(!nested, |d| d.when_some(t.day.clone(), |d, day| d.child(div().flex_none().text_size(px(text::CAPTION)).text_color(theme.tertiary).child(day))))
        .when(!nested && !t.workers.is_empty(), |d| d.child(page_kit::quiet_chip(format!("{} sub-thread{}", t.workers.len(), if t.workers.len() == 1 { "" } else { "s" }), theme)))
        .when(!nested && !t.settled, |d| {
            let (ws, id, taken) = (ws.clone(), t.id.clone(), t.taken);
            d.child(
                Button::new(SharedString::from(format!("bot-take-{}", t.id)))
                    .xsmall()
                    .ghost()
                    .label(if taken { "Hand Back" } else { "Take Over" })
                    .tooltip(if taken { "Its answers go to the chat again" } else { "Its answers stay here, nothing posts by itself, until you hand it back" })
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        ws.update(cx, |ws, cx| ws.set_taken_over(&id, !taken, cx));
                    }),
            )
        })
        .child(div().flex_none().w(px(104.)).text_right().text_size(px(text::CAPTION)).text_color(if t.taken { theme.warning } else { color }).child(if t.taken { "Yours" } else { label }))
        .on_click(move |_, _, cx| ws_click.update(cx, |ws, cx| ws.select(&id, cx)))
        .into_any_element()
}

impl Render for BotsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx);
        let page = cx.entity().downgrade();
        let ws_e = self.workspace.clone();
        // A bot opened by name (clicked, or just made): its page, not New Bot.
        let opened = self.workspace.read(cx).bots.opened;
        if opened != self.opened_seen {
            self.opened_seen = opened;
            if self.workspace.read(cx).bots.setup.as_ref().is_none_or(|s| !s.busy) {
                self.new_open = false;
            }
        }
        // New Bot from a workspace's menu: the card, that workspace picked.
        if let Some((n, project)) = self.workspace.read(cx).bots.new_in.clone()
            && n != self.new_seen
        {
            self.new_seen = n;
            self.new_open = true;
            self.new_reset = true;
            self.new_project = Some(project);
        }
        let list = self.workspace.read(cx).bots();
        let chosen_id = self.workspace.read(cx).bots.chosen.clone().filter(|c| list.iter().any(|b| &b.id == c)).or_else(|| list.first().map(|b| b.id.clone()));
        let bot = chosen_id.as_ref().and_then(|c| list.iter().find(|b| &b.id == c)).cloned();
        self.load(bot.as_ref(), window, cx);
        let narrow = self.width.narrow(window);

        // New Bot: a page of its own, empty, so it's never mistaken for the bot shown before.
        if self.new_reset {
            self.new_reset = false;
            if self.workspace.read(cx).bots.setup.is_none() {
                self.new_name.update(cx, |i, cx| i.set_value("", window, cx));
                self.new_charter.update(cx, |i, cx| i.set_value("", window, cx));
                self.new_name.update(cx, |i, cx| i.focus(window, cx));
            }
        }
        if self.new_open || self.workspace.read(cx).bots.setup.is_some() {
            let card = self.new_bot_card(&theme, cx);
            return div()
                .size_full()
                .track_focus(&self.focus)
                .key_context("BotsPage")
                .on_action(cx.listener(|p, _: &CloseBots, _, cx| p.close(cx)))
                .child(div().id("bots-body").size_full().overflow_y_scroll().track_scroll(&self.scroll).child(div().max_w(px(720.)).w_full().mx_auto().p(px(space::XL)).child(card)))
                .into_any_element();
        }

        let Some(bot) = bot else {
            let open = page.clone();
            let empty = page_kit::empty_state(
                icons::bot(),
                "No bots yet",
                "A bot is a teammate with its own name in your chat. It answers you there, works in this Mac's workspaces through threads you can watch and steer, and asks before anything risky.",
                Some(
                    Button::new("bots-empty-new")
                        .small()
                        .primary()
                        .label("New Bot")
                        .on_click(move |_, _, cx| {
                            let _ = open.update(cx, |p, cx| {
                                p.new_open = true;
                                p.new_reset = true;
                                cx.notify();
                            });
                        })
                        .into_any_element(),
                ),
                &theme,
            );
            return div().size_full().track_focus(&self.focus).key_context("BotsPage").on_action(cx.listener(|p, _: &CloseBots, _, cx| p.close(cx))).child(empty).into_any_element();
        };

        let trouble = self.workspace.read(cx).bot_trouble(&bot.id).cloned().filter(|_| bot.enabled && !bot.paused && !self.workspace.read(cx).bots_paused());
        // Connected again: the guide and what was pasted in it go.
        if trouble.is_none() && self.restoring.is_some() && self.workspace.read(cx).bots.live.contains_key(&bot.id) {
            self.close_restore(window, cx);
        }
        let trouble_card = trouble.as_ref().map(|t| self.trouble_card(&bot, t, &theme, cx));
        let needs_tokens = trouble.as_ref().is_some_and(Trouble::needs_tokens);
        let listens = self.listens_card(&bot, &theme, window, cx);
        let ws = self.workspace.read(cx);
        let state = ws.bot_state(&bot, cx);
        let threads = ws.bot_threads(&bot.id, cx);
        let autonomy = ws.autonomy_of(&bot);
        let default_autonomy = ws.default_autonomy();
        let project = ws.project(&bot.project_id).map(|p| p.name.clone()).unwrap_or_else(|| "a workspace that's gone".into());
        let link = bot.channels.first().cloned();
        let status_text = ws.bots.status.get(&bot.id).cloned();
        let activity: Vec<_> = ws.bots.activity.iter().filter(|a| a.bot == bot.id).take(40).cloned().collect();
        let working = threads.iter().flat_map(|t| std::iter::once(t).chain(t.workers.iter())).filter(|t| t.running).count();
        let waiting = threads.iter().flat_map(|t| std::iter::once(t).chain(t.workers.iter())).filter(|t| t.waiting).count();
        let today = bot.day(yh_core::automations::now());
        let today_sessions = threads.iter().filter(|t| t.day.as_deref() == Some(today.as_str())).count();

        // The header: its name, where it works, its state; pause and resume.
        let color = state_color(&state, &theme);
        let subtitle = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(page_kit::dot(color, 7.))
            .child(div().text_color(color).child(state.label()))
            .child(div().child(format!("· works in {project} · {}", autonomy.label())))
            .into_any_element();
        let id = bot.id.clone();
        let paused = bot.paused;
        let ws_p = ws_e.clone();
        let open_new = page.clone();
        let toolbar = div()
            .flex()
            .gap(px(space::XS))
            .child(Button::new("bot-new").small().ghost().icon(icons::bot()).label("New Bot").on_click(move |_, _, cx| {
                let _ = open_new.update(cx, |p, cx| {
                    p.new_open = true;
                                p.new_reset = true;
                    p.new_project = p.loaded.as_ref().and_then(|id| p.workspace.read(cx).bot(id)).map(|b| b.project_id);
                    cx.notify();
                });
            }))
            .child(
                Button::new("bot-pause")
                    .small()
                    .icon(if paused { icons::power() } else { icons::circle_pause() })
                    .label(if paused { "Resume" } else { "Pause" })
                    .on_click(move |_, _, cx| ws_p.update(cx, |ws, cx| ws.set_bot_paused(&id, !paused, cx))),
            )
            .into_any_element();
        let siblings: Vec<&Bot> = list.iter().filter(|b| b.project_id == bot.project_id).collect();
        let tabs = (siblings.len() > 1).then(|| {
            let segs = siblings
                .iter()
                .map(|b| {
                    let (ws, id) = (ws_e.clone(), b.id.clone());
                    Segment::new(SharedString::from(format!("bot-tab-{}", b.id)), b.name.clone(), Some(&b.id) == chosen_id.as_ref(), move |_, _, cx| ws.update(cx, |ws, cx| ws.open_bots(Some(id.clone()), cx))).icon(icons::bot())
                })
                .collect();
            page_kit::segmented(segs, &theme).into_any_element()
        });
        let header = page_kit::page_header(icons::bot(), bot.name.clone(), subtitle, toolbar, tabs, &theme);

        // Figures.
        let figures = div()
            .flex()
            .flex_wrap()
            .gap(px(space::M))
            .child(page_kit::stat_tile("Sessions today", today_sessions.to_string(), Some("One for each conversation".into()), &theme))
            .child(page_kit::stat_tile("Working", working.to_string(), Some(format!("Up to {} sub-threads at once", bot.max_workers)), &theme))
            .child(page_kit::stat_tile("Waiting for you", waiting.to_string(), Some("Approvals in the thread or in chat".into()), &theme))
            .child(page_kit::stat_tile("Hours", bot.hours.as_ref().map(Hours::describe).unwrap_or_else(|| "Always".into()), None, &theme));

        // Sessions with their sub-threads.
        let mut sessions = page_kit::card(&theme).p(px(space::XS)).flex().flex_col();
        if threads.is_empty() {
            sessions = sessions.child(div().p(px(space::M)).text_size(px(text::FOOTNOTE)).text_color(theme.secondary).child("No sessions yet. Message it in your chat: each conversation gets a thread here for the day."));
        }
        for t in threads.iter().take(12) {
            sessions = sessions.child(thread_row(t, false, ws_e.clone(), &theme));
            for w in t.workers.iter().take(8) {
                sessions = sessions.child(thread_row(w, true, ws_e.clone(), &theme));
            }
        }

        // What it did lately.
        let mut log = page_kit::card(&theme).px(px(space::M)).py(px(space::S)).flex().flex_col().gap(px(3.));
        if activity.is_empty() {
            log = log.child(div().text_size(px(text::FOOTNOTE)).text_color(theme.secondary).child("Nothing yet."));
        }
        for a in &activity {
            log = log.child(
                div()
                    .flex()
                    .gap(px(space::S))
                    .text_size(px(text::FOOTNOTE))
                    .child(div().flex_none().w(px(44.)).text_color(theme.tertiary).child(yh_core::bots::clock_of(a.at)))
                    .child(div().flex_1().min_w_0().text_color(if a.warn { theme.warning } else { theme.text }).child(a.text.clone()))
                    .when_some(a.refused.clone(), |d, r| {
                        let ws = ws_e.clone();
                        let (always, always_ws) = (r.clone(), ws_e.clone());
                        d.child(Button::new(SharedString::from(format!("allow-refused-{}", a.at))).xsmall().outline().label("Allow Once").tooltip("Tell the thread you approve exactly this").on_click(move |_, _, cx| {
                            ws.update(cx, |ws, cx| {
                                ws.allow_refused(&r, "in the app", cx);
                            })
                        }))
                        .when(yh_core::bots::command_of(&always.tool, &serde_json::from_str(&always.input).unwrap_or_default()).is_some(), |d| {
                            d.child(Button::new(SharedString::from(format!("always-refused-{}", a.at))).xsmall().outline().label("Always").tooltip("Allow this exact command for this bot from now on").on_click(move |_, _, cx| {
                                always_ws.update(cx, |ws, cx| {
                                    ws.always_allow_refused(&always, "in the app", cx);
                                })
                            }))
                        })
                    }),
            );
        }

        // How it works.
        let auto_segments: Vec<Segment> = std::iter::once(None)
            .chain(Autonomy::ALL.into_iter().map(Some))
            .map(|a| {
                let (ws, id) = (ws_e.clone(), bot.id.clone());
                let label = match a {
                    None => format!("Default ({})", default_autonomy.label()),
                    Some(a) => a.label().to_string(),
                };
                Segment::new(SharedString::from(format!("bot-autonomy-{}", a.map(|a| a.id()).unwrap_or("default"))), label, bot.autonomy == a, move |_, _, cx| ws.update(cx, |ws, cx| ws.edit_bot(&id, cx, |b| b.autonomy = a)))
            })
            .collect();
        let agent_segments: Vec<Segment> = [(None, "Claude Code"), (Some("antigravity"), "Antigravity")]
            .into_iter()
            .map(|(agent, label)| {
                let (ws, id) = (ws_e.clone(), bot.id.clone());
                Segment::new(SharedString::from(format!("bot-agent-{}", agent.unwrap_or("claude"))), label, bot.agent.as_deref() == agent, move |_, _, cx| {
                    ws.update(cx, |ws, cx| {
                        ws.edit_bot(&id, cx, |b| {
                            if b.agent.as_deref() != agent {
                                // A model of the other agent wouldn't run.
                                b.model = None;
                                b.worker_model = None;
                            }
                            b.agent = agent.map(str::to_string);
                        })
                    })
                })
            })
            .collect();
        let autonomy_note = match autonomy {
            Autonomy::Careful => "Reads freely; asks before edits, commands and anything outward.",
            Autonomy::Balanced => "Works in its workspace alone; asks before pushing, publishing, deleting or leaving it.",
            Autonomy::HandsOff => "Does what the work needs, pushing included; what looks harmful is still refused, or put to you.",
        };
        let name = bot.name.clone();
        let (ws1, ws3, ws4) = (ws_e.clone(), ws_e.clone(), ws_e.clone());
        let bid = bot.id.clone();
        let settings = page_kit::card(&theme)
            .px(px(space::L))
            .py(px(space::M))
            .flex()
            .flex_col()
            .gap(px(space::S))
            .child(page_kit::group_label("Runs on", &theme))
            .child(div().flex().child(page_kit::segmented(agent_segments, &theme)))
            .child(div().text_size(px(text::CAPTION)).text_color(theme.secondary).child(format!(
                "New sessions (each conversation's next day) start on it{}.",
                bot.model.as_deref().map(|m| format!(", model {m}")).unwrap_or_default()
            )))
            .child(div().h(px(1.)).bg(theme.separator).my(px(space::XS)))
            .child(page_kit::group_label("Autonomy", &theme))
            .child(div().flex().child(page_kit::segmented(auto_segments, &theme)))
            .child(div().text_size(px(text::CAPTION)).text_color(theme.secondary).child(autonomy_note))
            .when(bot.agent.as_deref() == Some("antigravity"), |d| {
                d.child(div().text_size(px(text::CAPTION)).text_color(theme.secondary).child("On Antigravity it asks before every command, unless your account has Antigravity's auto mode and it's Hands-off."))
            })
            .when(!bot.always.is_empty(), |d| {
                d.child(div().text_size(px(text::CAPTION)).text_color(theme.secondary).pt(px(space::XS)).child("Commands you always allow, exactly as written:")).children(bot.always.iter().enumerate().map(|(i, command)| {
                    let (ws, id, gone) = (ws_e.clone(), bot.id.clone(), command.clone());
                    div()
                        .flex()
                        .items_center()
                        .gap(px(space::S))
                        .child(div().flex_1().min_w_0().truncate().font_family(crate::theme::MONO).text_size(px(text::CAPTION)).text_color(theme.text).child(yh_core::bots::shown(command)))
                        .child(Button::new(SharedString::from(format!("always-remove-{i}"))).xsmall().ghost().icon(gpui_kit::component::IconName::Close).tooltip("Ask about it again").on_click(move |_, _, cx| {
                            ws.update(cx, |ws, cx| ws.edit_bot(&id, cx, |b| b.always.retain(|c| *c != gone)))
                        }))
                }))
            })
            .child(div().h(px(1.)).bg(theme.separator).my(px(space::XS)))
            .child(switch_row(
                "bot-post-as-bot",
                if bot.post_as_bot { "Posts as itself" } else { "Posts as you" },
                if bot.post_as_bot { "Its messages show its own name." } else { "Its messages show your name, sent through its app." },
                bot.post_as_bot,
                &theme,
                |b, on| b.post_as_bot = on,
                ws1,
                bid.clone(),
            ))
            .child(switch_row("bot-read-memory", "Reads the workspace's memory", "Read-only: it keeps its own notes, tasks and goals apart.", bot.read_workspace_memory, &theme, |b, on| b.read_workspace_memory = on, ws3, bid.clone()))
            .child(switch_row("bot-approve-memory", "Asks before remembering facts", "Notes, tasks and goals go in freely; facts, preferences and lessons wait for your yes.", bot.approve_memory_writes, &theme, |b, on| b.approve_memory_writes = on, ws4, bid.clone()))
            .child(div().h(px(1.)).bg(theme.separator).my(px(space::XS)))
            .child(page_kit::form_row("Working hours", div().flex().flex_col().gap(px(2.)).child(Input::new(&self.hours).small()).when(self.hours_error, |d| d.child(div().text_size(px(text::CAPTION)).text_color(theme.error).child("Like 09:00-18:00 mon-fri"))).into_any_element(), &theme))
            .child(div().text_size(px(text::CAPTION)).text_color(theme.secondary).child(format!("Outside them {name} answers nothing; your messages get ⏰ and wait for the morning.")))
            .child(page_kit::group_label("Charter", &theme))
            .child(page_kit::card(&theme).px(px(space::S)).py(px(6.)).child(page_kit::wheel_passes_to_page(&self.charter, &self.scroll, Textarea::new(&self.charter).appearance(false))));

        // Its chat.
        let ws_r = ws_e.clone();
        let rid = bot.id.clone();
        let connection = page_kit::card(&theme)
            .px(px(space::L))
            .py(px(space::M))
            .flex()
            .items_center()
            .gap(px(space::M))
            .child(page_kit::icon_tile(icons::message_square(), 30., &theme))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(div().text_size(px(text::BODY)).font_weight(FontWeight::MEDIUM).text_color(theme.text).child(match &link {
                        Some(l) => format!("{} · {}", if l.service == "slack" { "Slack" } else { l.service.as_str() }, if l.team_name.is_empty() { l.team_id.clone() } else { l.team_name.clone() }),
                        None => "Not connected to a chat".into(),
                    }))
                    .child(div().text_size(px(text::CAPTION)).text_color(if matches!(state, BotState::Offline(_) | BotState::NeedsAccess(_)) { theme.error } else { theme.secondary }).truncate().child(match &state {
                        BotState::Offline(why) | BotState::NeedsAccess(why) => why.clone(),
                        _ => status_text.unwrap_or_else(|| "Not connected".into()),
                    })),
            )
            .child(if needs_tokens {
                let page = page.clone();
                Button::new("bot-restore-chat").small().label("Restore Slack Access").on_click(move |_, window, cx| {
                    let _ = page.update(cx, |p, cx| p.open_restore(rid.clone(), window, cx));
                })
            } else {
                Button::new("bot-reconnect").small().icon(icons::rotate_ccw()).label("Reconnect").on_click(move |_, _, cx| ws_r.update(cx, |ws, cx| ws.reconnect_bot(&rid, cx)))
            });

        let body = div()
            .max_w(px(1040.))
            .w_full()
            .mx_auto()
            .px(px(if narrow { space::L } else { space::XL }))
            .pt(px(space::L + space::XS))
            .pb(px(space::XL))
            .flex()
            .flex_col()
            .gap(px(space::M + 2.))
            .children(trouble_card)
            .child(figures)
            .child(page_kit::section_title("Sessions", Some(threads.len()), &theme))
            .child(sessions)
            .child(page_kit::section_title("Subscriptions", Some(bot.watch.len() + 1), &theme))
            .child(listens)
            .child(page_kit::section_title("Activity", None, &theme))
            .child(log)
            .child(page_kit::section_title("How it works", None, &theme))
            .child(settings)
            .child(page_kit::section_title("Chat", None, &theme))
            .child(connection);

        div()
            .size_full()
            .relative()
            .track_focus(&self.focus)
            .key_context("BotsPage")
            .on_action(cx.listener(|p, _: &CloseBots, _, cx| p.close(cx)))
            .flex()
            .flex_col()
            .child(header)
            .child(self.width.probe(page))
            .child(div().id("bots-body").flex_1().min_h_0().overflow_y_scroll().track_scroll(&self.scroll).child(body))
            .into_any_element()
    }
}
