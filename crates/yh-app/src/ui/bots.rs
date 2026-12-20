//! The Bots page (`Page::Bots`): each bot, what it's doing and how it works. Its sessions (one
//! a conversation a day) with their sub-threads, a click away; what it did lately; its settings:
//! how much it does alone, whose voice it posts in, whom it listens to, memory, hours, charter;
//! its chat connection. State lives in `state/bots.rs`; this draws it.

use crate::state::bots::{BotState, BotThread};
use crate::state::workspace::Workspace;
use crate::theme::{space, text, Theme};
use crate::ui::page_icons as icons;
use crate::ui::page_kit::{self, Segment};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable, Sizable};
use gpui_kit::{actions, div, prelude::*, px, AnyElement, Context, Entity, FocusHandle, FontWeight, Hsla, SharedString, Subscription, Window};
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
    width: page_kit::PageWidth,
    /// Watch a Channel's list: `None` closed, then loading, then what the chat said.
    picking: Option<Option<Result<Vec<yh_channels::ChannelInfo>, String>>>,
    /// Each watched channel's "what to do here" (by `bot|conversation`), with its subscription.
    briefs: std::collections::HashMap<String, (Entity<TextareaState>, Subscription)>,
    /// The last New Bot asked for from a workspace's menu (`bots.new_in`), already opened.
    new_seen: u64,
    pub focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl BotsPage {
    pub fn new(workspace: Entity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let hours = cx.new(|cx| InputState::new(window, cx).placeholder("Always (or e.g. 09:00-18:00 mon-fri)"));
        let charter = cx.new(|cx| TextareaState::new(window, cx).placeholder("What it's for, what it should and shouldn't do, in a few lines."));
        let new_name = cx.new(|cx| InputState::new(window, cx).placeholder("Scout"));
        let new_charter = cx.new(|cx| TextareaState::new(window, cx).placeholder("What it's for, in a few lines. You can change it later."));
        let slack_token = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder("xoxe-1-… (the refresh token)"));
        let subscriptions = vec![
            cx.subscribe(&new_name, |_, _, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.observe(&workspace, |_, _, cx| cx.notify()),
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
        let new_open = std::env::var("YH_BOT_NEW_FORM").is_ok_and(|v| v == "1");
        BotsPage { workspace, hours, charter, loaded: None, loading: false, hours_error: false, new_open, new_name, new_charter, new_project: None, slack_token, width: Default::default(), picking: None, briefs: Default::default(), new_seen: 0, focus: cx.focus_handle(), _subscriptions: subscriptions }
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
    }

    /// The "what to do here" field of a watched channel, made the first time it's drawn.
    fn brief(&mut self, bot: &str, w: &yh_core::bots::Watch, window: &mut Window, cx: &mut Context<Self>) -> Entity<TextareaState> {
        let key = format!("{bot}|{}", w.conversation);
        if let Some((e, _)) = self.briefs.get(&key) {
            return e.clone();
        }
        let e = cx.new(|cx| TextareaState::new(window, cx).placeholder("What to do here, e.g. \"Look into each new error; if it's ours, open a fix PR and post its link in the alert's thread.\""));
        e.update(cx, |i, cx| i.set_value(w.brief.clone(), window, cx));
        let (bot, conversation) = (bot.to_string(), w.conversation.clone());
        let sub = cx.subscribe(&e, move |this, input, ev: &InputEvent, cx| {
            if !matches!(ev, InputEvent::Blur) {
                return;
            }
            let text = input.read(cx).value().trim().to_string();
            this.workspace.update(cx, |ws, cx| ws.edit_watch(&bot, &conversation, cx, |w| w.brief = text));
        });
        self.briefs.insert(key, (e.clone(), sub));
        e
    }

    /// Where it listens: your DMs always, and the channels it watches, each with when, whom and
    /// what to do there; Watch a Channel lists the rest.
    fn listens_card(&mut self, bot: &Bot, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ws_e = self.workspace.clone();
        let page = cx.entity().downgrade();
        let mut card = page_kit::card(theme).px(px(space::L)).py(px(space::M)).flex().flex_col().gap(px(space::S));
        card = card.child(
            div()
                .flex()
                .items_center()
                .gap(px(space::M))
                .child(page_kit::icon_tile(icons::message_square(), 26., theme))
                .child(div().flex_1().flex().flex_col().gap(px(1.)).child(div().text_size(px(text::BODY)).text_color(theme.text).child("Direct messages with you")).child(div().text_size(px(text::CAPTION)).text_color(theme.secondary).child("Always: everything you write to it there. Elsewhere it hears you when you mention it."))),
        );
        for w in bot.watch.clone() {
            let brief = self.brief(&bot.id, &w, window, cx);
            let seg = |id: &str, label: &'static str, on: bool, change: fn(&mut yh_core::bots::Watch)| {
                let (ws, b, c) = (ws_e.clone(), bot.id.clone(), w.conversation.clone());
                Segment::new(SharedString::from(format!("watch-{id}-{}", w.conversation)), label, on, move |_, _, cx| ws.update(cx, |ws, cx| ws.edit_watch(&b, &c, cx, change)))
            };
            let when = page_kit::segmented(vec![seg("mentions", "Mentions", !w.every, |w| w.every = false), seg("every", "Every message", w.every, |w| w.every = true)], theme);
            let whom = page_kit::segmented(vec![seg("you", "From you", !w.anyone, |w| w.anyone = false), seg("anyone", "From anyone", w.anyone, |w| w.anyone = true)], theme);
            let note = match (w.every, w.anyone) {
                (true, true) => "Every message here is a request, people's and apps' (alerts, CI). It speaks only when it did or found something; your approvals still come to your DM.",
                (true, false) => "It reads every message here, and acts on yours without a mention. Others' are context it never takes orders from.",
                (false, true) => "Anyone who mentions it here can ask it for work, within its rules.",
                (false, false) => "It answers your mentions here, and reads the chain around them for context.",
            };
            let (ws, b, c) = (ws_e.clone(), bot.id.clone(), w.conversation.clone());
            card = card.child(div().h(px(1.)).bg(theme.separator).my(px(space::XS))).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::XS + 2.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .gap(px(space::S))
                            .child(page_kit::icon_tile(icons::hash(), 26., theme))
                            .child(div().flex_1().min_w(px(80.)).truncate().text_size(px(text::BODY)).font_weight(FontWeight::MEDIUM).text_color(theme.text).child(if w.name.is_empty() { w.conversation.clone() } else { w.name.clone() }))
                            .child(when)
                            .child(whom)
                            .child(Button::new(SharedString::from(format!("unwatch-{}", w.conversation))).xsmall().ghost().label("Stop Watching").on_click(move |_, _, cx| ws.update(cx, |ws, cx| ws.unwatch_channel(&b, &c, cx)))),
                    )
                    .child(div().text_size(px(text::CAPTION)).text_color(theme.secondary).child(note))
                    .child(page_kit::card(theme).px(px(space::S)).py(px(6.)).h(px(64.)).child(Textarea::new(&brief).appearance(false))),
            );
        }
        // Watch a Channel: the list, once read.
        let watched: Vec<String> = bot.watch.iter().map(|w| w.conversation.clone()).collect();
        let open = page.clone();
        let bot_id = bot.id.clone();
        let mut footer = div().flex().items_center().gap(px(space::S)).child(Button::new("watch-channel").small().icon(icons::hash()).label(if self.picking.is_some() { "Close the List" } else { "Watch a Channel…" }).on_click(move |_, _, cx| {
            let _ = open.update(cx, |p, cx| {
                if p.picking.take().is_some() {
                    cx.notify();
                    return;
                }
                p.picking = Some(None);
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
        footer = footer.child(div().text_size(px(text::CAPTION)).text_color(theme.tertiary).child("Each channel gets a session of its own each day."));
        card = card.child(div().h(px(1.)).bg(theme.separator).my(px(space::XS))).child(footer);
        match &self.picking {
            None => {}
            Some(None) => card = card.child(div().text_size(px(text::FOOTNOTE)).text_color(theme.secondary).child("Reading the channels…")),
            Some(Some(Err(e))) => card = card.child(div().text_size(px(text::FOOTNOTE)).text_color(theme.error).child(e.clone())),
            Some(Some(Ok(list))) => {
                let left: Vec<_> = list.iter().filter(|c| !watched.contains(&c.id) && (c.member || !c.private)).cloned().collect();
                let mut rows = div().id("watch-list").flex().flex_col().max_h(px(240.)).overflow_y_scroll();
                if left.is_empty() {
                    rows = rows.child(div().py(px(space::XS)).text_size(px(text::FOOTNOTE)).text_color(theme.secondary).child("No other channels. For a private one, invite it there first (/invite in that channel)."));
                }
                for c in left {
                    let (ws, b, page) = (ws_e.clone(), bot.id.clone(), page.clone());
                    let member = c.member;
                    rows = rows.child(
                        div()
                            .id(SharedString::from(format!("pick-{}", c.id)))
                            .flex()
                            .items_center()
                            .gap(px(space::S))
                            .h(px(28.))
                            .px(px(space::S))
                            .rounded(px(crate::theme::radius::MEDIUM))
                            .hover(|s| s.bg(theme.hover))
                            .cursor_pointer()
                            .child(div().flex_1().min_w_0().truncate().text_size(px(text::BODY)).text_color(theme.text).child(c.name.clone()))
                            .child(page_kit::quiet_chip(if member { "It's in it" } else { "Joins it" }, theme))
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
            }
        }
        card.into_any_element()
    }
}

impl BotsPage {
    /// The New Bot card: a name, its workspace, a charter, Slack; then one button.
    fn new_bot_card(&mut self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let ws = self.workspace.read(cx);
        let home = ws.home_project();
        let projects: Vec<(String, String)> = ws.projects.iter().map(|p| (p.id.clone(), if Some(&p.id) == home.as_ref() { "Home".to_string() } else { p.name.clone() })).collect();
        let fallback = ws.selected_thread().map(|t| t.read(cx).meta.project_id.clone()).or_else(|| projects.iter().find(|(id, _)| Some(id) != home.as_ref()).map(|(id, _)| id.clone()));
        if self.new_project.as_ref().is_none_or(|p| !projects.iter().any(|(id, _)| id == p)) {
            self.new_project = fallback;
        }
        // Read off the main thread, once: until it answers, the token field shows.
        let ready = ws.slack_ready();
        let setup = ws.bots.setup.clone();
        if ready.is_none() {
            let w = self.workspace.clone();
            cx.defer(move |cx| w.update(cx, |ws, cx| ws.check_slack_ready(cx)));
        }
        let ready = ready.unwrap_or(false);
        let busy = setup.as_ref().is_some_and(|s| s.busy);
        let name = self.new_name.read(cx).value().trim().to_string();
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
            .child(page_kit::form_row("Name", Input::new(&self.new_name).small().into_any_element(), theme))
            .child(page_kit::form_row("Works in", chips.into_any_element(), theme))
            .child(page_kit::group_label("Charter", theme))
            .child(page_kit::card(theme).px(px(space::S)).py(px(6.)).h(px(64.)).child(Textarea::new(&self.new_charter).appearance(false)))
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
                            .disabled(busy || !ready || name.is_empty() || project.is_none())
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

fn state_color(state: &BotState, theme: &Theme) -> Hsla {
    match state {
        BotState::Working => theme.accent,
        BotState::Idle => theme.success,
        BotState::Waiting | BotState::Paused => theme.warning,
        BotState::Offline(_) => theme.error,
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
        // New Bot from a workspace's menu: the card, that workspace picked.
        if let Some((n, project)) = self.workspace.read(cx).bots.new_in.clone()
            && n != self.new_seen
        {
            self.new_seen = n;
            self.new_open = true;
            self.new_project = Some(project);
        }
        let list = self.workspace.read(cx).bots();
        let chosen_id = self.workspace.read(cx).bots.chosen.clone().filter(|c| list.iter().any(|b| &b.id == c)).or_else(|| list.first().map(|b| b.id.clone()));
        let bot = chosen_id.as_ref().and_then(|c| list.iter().find(|b| &b.id == c)).cloned();
        self.load(bot.as_ref(), window, cx);
        let narrow = self.width.narrow(window);

        let Some(bot) = bot else {
            if self.new_open || self.workspace.read(cx).bots.setup.is_some() {
                let card = self.new_bot_card(&theme, cx);
                return div()
                    .size_full()
                    .track_focus(&self.focus)
                    .key_context("BotsPage")
                    .on_action(cx.listener(|p, _: &CloseBots, _, cx| p.close(cx)))
                    .child(div().id("bots-body").size_full().overflow_y_scroll().child(div().max_w(px(720.)).w_full().mx_auto().p(px(space::XL)).child(card)))
                    .into_any_element();
            }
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
                                cx.notify();
                            });
                        })
                        .into_any_element(),
                ),
                &theme,
            );
            return div().size_full().track_focus(&self.focus).key_context("BotsPage").on_action(cx.listener(|p, _: &CloseBots, _, cx| p.close(cx))).child(empty).into_any_element();
        };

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
                    .child(div().flex_1().min_w_0().text_color(if a.warn { theme.warning } else { theme.text }).child(a.text.clone())),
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
            Autonomy::Careful => "Reads and looks freely; asks before edits, commands and anything outward.",
            Autonomy::Balanced => "Works in its workspace alone; asks before pushing, publishing, deleting or leaving it.",
            Autonomy::HandsOff => "Does what the work needs; still never runs what's refused, and asks before leaving its workspace.",
        };
        let name = bot.name.clone();
        let (ws1, ws2, ws3, ws4) = (ws_e.clone(), ws_e.clone(), ws_e.clone(), ws_e.clone());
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
            .child(switch_row("bot-act-on-others", "Acts on other people's messages", "Off: only yours. Others' messages are context it never takes orders from.", bot.act_on_others, &theme, |b, on| b.act_on_others = on, ws2, bid.clone()))
            .child(switch_row("bot-read-memory", "Reads the workspace's memory", "Read-only: it keeps its own notes, tasks and goals apart.", bot.read_workspace_memory, &theme, |b, on| b.read_workspace_memory = on, ws3, bid.clone()))
            .child(switch_row("bot-approve-memory", "Asks before remembering facts", "Notes, tasks and goals go in freely; facts, preferences and lessons wait for your yes.", bot.approve_memory_writes, &theme, |b, on| b.approve_memory_writes = on, ws4, bid.clone()))
            .child(div().h(px(1.)).bg(theme.separator).my(px(space::XS)))
            .child(page_kit::form_row("Working hours", div().flex().flex_col().gap(px(2.)).child(Input::new(&self.hours).small()).when(self.hours_error, |d| d.child(div().text_size(px(text::CAPTION)).text_color(theme.error).child("Like 09:00-18:00 mon-fri"))).into_any_element(), &theme))
            .child(div().text_size(px(text::CAPTION)).text_color(theme.secondary).child(format!("Outside them {name} answers nothing; your messages get ⏰ and wait for the morning.")))
            .child(page_kit::group_label("Charter", &theme))
            .child(page_kit::card(&theme).px(px(space::S)).py(px(6.)).h(px(96.)).child(Textarea::new(&self.charter).appearance(false)));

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
                    .child(div().text_size(px(text::CAPTION)).text_color(if matches!(state, BotState::Offline(_)) { theme.error } else { theme.secondary }).truncate().child(match &state {
                        BotState::Offline(why) => why.clone(),
                        _ => status_text.unwrap_or_else(|| "Not connected".into()),
                    })),
            )
            .child(Button::new("bot-reconnect").small().icon(icons::rotate_ccw()).label("Reconnect").on_click(move |_, _, cx| ws_r.update(cx, |ws, cx| ws.reconnect_bot(&rid, cx))));

        let new_card = (self.new_open || self.workspace.read(cx).bots.setup.is_some()).then(|| self.new_bot_card(&theme, cx));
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
            .children(new_card)
            .child(figures)
            .child(page_kit::section_title("Sessions", Some(threads.len()), &theme))
            .child(sessions)
            .child(page_kit::section_title("Listens in", Some(bot.watch.len() + 1), &theme))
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
            .child(div().id("bots-body").flex_1().min_h_0().overflow_y_scroll().child(body))
            .into_any_element()
    }
}
