//! One kind of row per item type. The list asks for a row only while
//! it's on screen (or about to be), and measures it again only when it was spliced.

use yh_core::markdown::{self, MdBlock, Span, Styled as Text};
use crate::state::harness_tools::{media_kind, media_name, media_paths, MediaKind};
use crate::state::thread::{EntryRef, Fold, Item, ItemType, ThreadState, TurnWork};
use yh_core::library::Kind;
use yh_core::links::Linker;
use crate::theme::{radius, space, text as ts, Theme, MONO};
use gpui_kit::{
    div, prelude::*, px, AnyElement, App, ClipboardItem, ElementId, Entity, FontStyle, FontWeight, HighlightStyle, Hsla,
    SharedString, StrikethroughStyle, StyledText, Window,
};
use gpui_kit::component::menu::{ContextMenuExt, PopupMenu, PopupMenuItem};
use gpui_kit::component::{Icon, IconName};
use crate::ui::selectable::SelText;
use crate::ui::steps;
use std::collections::{BTreeSet, HashMap};
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

/// `YH_EXPAND_WORK=1`: folded work and steps drawn open, for looking at them in snapshots.
fn expand_all() -> bool {
    static EXPAND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *EXPAND.get_or_init(|| std::env::var("YH_EXPAND_WORK").as_deref() == Ok("1"))
}

/// What a row's links and buttons need: its thread, its place, what its replies link against.
#[derive(Clone)]
pub struct RowContext {
    pub thread: Entity<ThreadState>,
    pub pos: i64,
    pub thread_id: SharedString,
    pub project_id: SharedString,
    pub linker: Option<Arc<Linker>>,
    /// Still being written: diagrams wait until it's done.
    pub live: bool,
    /// The thread's folder, once its files are read: paths in it open in the Files tab.
    pub root: Option<String>,
}

/// Opens a tab of the right sidebar (Show Browser, Follow in Sidebar): set by the transcript.
pub struct ShowPanel(pub Rc<dyn Fn(crate::state::workspace::Panel, &mut App)>);

impl gpui_kit::Global for ShowPanel {}

fn show_panel(panel: crate::state::workspace::Panel, cx: &mut App) {
    if let Some(show) = cx.try_global::<ShowPanel>().map(|s| s.0.clone()) {
        show(panel, cx);
    }
}

pub fn icon(name: IconName, size: f32, color: Hsla) -> Icon {
    Icon::new(name).size(px(size)).text_color(color)
}

/// A Lucide icon the default set doesn't have, from its SVG paths.
fn lucide(paths: &'static str) -> Icon {
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">{paths}</svg>"#
    );
    Icon::default().data(svg.as_bytes())
}

/// Lucide's list-checks: a plan.
fn list_checks_icon() -> Icon {
    lucide(r#"<path d="M13 5h8"/><path d="M13 12h8"/><path d="M13 19h8"/><path d="m3 17 2 2 4-4"/><path d="m3 7 2 2 4-4"/>"#)
}

/// Lucide's circle-dashed: a task not started yet.
fn circle_dashed_icon() -> Icon {
    lucide(r#"<path d="M10.1 2.182a10 10 0 0 1 3.8 0"/><path d="M13.9 21.818a10 10 0 0 1-3.8 0"/><path d="M17.609 3.721a10 10 0 0 1 2.69 2.7"/><path d="M2.182 13.9a10 10 0 0 1 0-3.8"/><path d="M20.279 17.609a10 10 0 0 1-2.7 2.69"/><path d="M21.818 10.1a10 10 0 0 1 0 3.8"/><path d="M3.721 6.391a10 10 0 0 1 2.7-2.69"/><path d="M6.391 20.279a10 10 0 0 1-2.69-2.7"/>"#)
}

/// Lucide's circle-dot: the task under way.
fn circle_dot_icon() -> Icon {
    lucide(r#"<circle cx="12" cy="12" r="10"/><circle cx="12" cy="12" r="1"/>"#)
}

fn sized(icon: Icon, size: f32, color: Hsla) -> Icon {
    icon.size(px(size)).text_color(color)
}

/// A stable id from what a piece shows, for its buttons: rows have no ids of their own.
fn id_of(name: &'static str, value: impl Hash) -> ElementId {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    value.hash(&mut hasher);
    ElementId::NamedInteger(name.into(), hasher.finish())
}

pub fn render_item(thread: &Entity<ThreadState>, ix: usize, window: &mut Window, cx: &mut App) -> AnyElement {
    let theme = Theme::get(cx);
    let state = thread.read(cx);
    let Some(item) = state.item_at(ix) else { return div().into_any_element() };
    let fold = state.fold_at(ix);
    // Folded into its turn's summary: nothing, and no height.
    if fold == Fold::Hidden {
        return div().into_any_element();
    }
    start_reading_order(item.pos);
    // What VoiceOver reads is only worked out while it listens (`spoken`).
    SPEAKS.with(|s| s.set(window.is_a11y_active()));
    // Videos' first frames, made aside the first time their row shows.
    let videos = if matches!(item.ty, ItemType::User | ItemType::Media) { row_videos(state, item) } else { vec![] };
    if !videos.is_empty() {
        let pos = item.pos;
        ensure_video_thumbs(videos, thread, pos, cx);
    }
    let state = thread.read(cx);
    let Some(item) = state.item_at(ix) else { return div().into_any_element() };
    // Find open: this row's texts mark what it looks for (nothing to do when it's closed).
    FIND.with(|f| *f.borrow_mut() = state.find_query.clone().map(|q| (q, state.find_hit == Some(item.pos))));
    let ctx = RowContext {
        thread: thread.clone(),
        pos: item.pos,
        thread_id: state.id().to_string().into(),
        project_id: state.meta.project_id.clone().into(),
        linker: state.linker.clone(),
        live: item.entries.last().is_some_and(|e| e.borrow().live),
        root: state.linker.as_ref().map(|l| l.root.clone()),
    };
    let content = match item.ty {
        ItemType::User if yh_core::wake::is_marker(&item.entries[0].borrow().data.id) => marker_row(&item.entries[0], &theme),
        ItemType::User => {
            // Sent by the agent of the thread that started this one (`send_to_thread`).
            let id = item.entries[0].borrow().data.id.clone();
            let from = state.meta.agent_messages.contains(&id).then(|| state.meta.parent_id.as_ref().and_then(|p| ctx_parent_title(p, cx)).unwrap_or_else(|| "another thread".into()));
            user_row(item, &ctx, from, &theme, window)
        }
        ItemType::Text => text_row(&item.entries[0], &ctx, &theme, window),
        ItemType::Notice => notice_row(&item.entries[0], &theme),
        ItemType::Work => work_row(state, &ctx, item, &theme),
        ItemType::Agent => agent_row(thread, item, &theme, state.meta.model.as_deref()),
        ItemType::Media => media_row(&item.entries[0], &ctx, &theme),
    };
    let content = match fold {
        Fold::Summary { turn, open } => {
            let summary = state.turns.get(turn).map(|work| turn_summary(state, work, open, item.pos, thread, &theme));
            div()
                .flex()
                .flex_col()
                .gap(px(space::XS))
                .children(summary)
                .when(open, |d| d.child(work_box(content, &theme)))
                .into_any_element()
        }
        Fold::Open => work_box(content, &theme),
        _ => content,
    };
    // Texts outside the transcript (the plan card, the right sidebar) never take its marks.
    FIND.with(|f| f.borrow_mut().take());
    let hit = state.find_hit == Some(item.pos);
    // Open work keeps its spacing inside its box, so the rule down its side runs unbroken
    // from row to row.
    let in_box = matches!(fold, Fold::Open);
    let label = speaks().then(|| row_label(item, fold, state.linker.as_deref())).flatten();
    // The column: centred, with a symmetric 30 pt gutter so the compact floating jump dock
    // sits strictly in the right margin and never overlaps transcript text.
    div()
        .when(hit, |d| d.bg(theme.accent.opacity(0.10)))
        .w_full()
        .flex()
        .justify_center()
        .px(px(30.))
        .when(!in_box, |d| d.py(px(space::XS)))
        .child(div().w_full().max_w(px(760.)).child(content))
        // Right-click on selected text: Copy and Look Up (nothing opens without a selection).
        .id(("row", item.pos as u64 as usize))
        // A row on screen is an item of the transcript's list for VoiceOver (the list makes
        // only those): what it says, or its parts (a turn's summary, steps) when it's work.
        .when(speaks(), |d| d.role(gpui_kit::Role::ListItem))
        .when_some(label, |d, l| d.aria_label(l))
        .context_menu(|menu, window, cx| {
            let text = gpui_kit::base::TextSelection::selected_text(window, cx);
            if text.trim().is_empty() {
                return menu;
            }
            let (copy, word) = (text.clone(), text.trim().to_string());
            menu.item(PopupMenuItem::new("Copy").on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.to_string()))))
                .item(PopupMenuItem::new(format!("Look Up “{}”", word.chars().take(30).collect::<String>())).on_click(move |_, _, cx| {
                    let query: String = word.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
                    cx.open_url(&format!("dict://{query}"));
                }))
        })
        .into_any_element()
}

thread_local! {
    /// Whether VoiceOver (or another assistive app) listens to the window drawing rows now.
    static SPEAKS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether to name rows and their parts for VoiceOver this frame: only while it listens, so
/// the rest of the time a row costs nothing more.
fn speaks() -> bool {
    SPEAKS.with(|s| s.get())
}

/// What VoiceOver reads for a row, from what the row already holds (the reply's parsed
/// markdown is the one the row draws). None when its parts speak for it: work, whose summary
/// and steps are named themselves, and a turn's summary folded shut.
fn row_label(item: &Item, fold: Fold, linker: Option<&Linker>) -> Option<String> {
    if matches!(fold, Fold::Summary { open: false, .. }) {
        return None;
    }
    let entry = item.entries.first()?;
    let e = entry.borrow();
    match item.ty {
        ItemType::User if yh_core::wake::is_marker(&e.data.id) => Some(format!("{}, a turn Claude started on its own", e.data.text.trim())),
        ItemType::User => {
            let n = e.data.attachments.len();
            let files = match n {
                0 => String::new(),
                1 => ", 1 attachment".into(),
                n => format!(", {n} attachments"),
            };
            Some(format!("Your message: {}{files}", e.data.text.trim()))
        }
        ItemType::Text => {
            drop(e);
            Some(format!("Reply: {}", markdown_of(entry, linker).plain_text()))
        }
        ItemType::Notice if e.data.kind == Kind::Command => {
            drop(e);
            Some(format!("Command output: {}", markdown_of(entry, None).plain_text()))
        }
        ItemType::Notice => Some(if e.data.is_error { format!("Error: {}", e.data.text.trim()) } else { e.data.text.trim().to_string() }),
        ItemType::Agent => {
            let input: serde_json::Value = serde_json::from_str(e.data.tool_input.as_deref().unwrap_or("{}")).unwrap_or_default();
            let title = e.sub.as_ref().map(|s| s.description.clone()).filter(|d| !d.is_empty()).or_else(|| input["description"].as_str().map(str::to_string)).unwrap_or_default();
            let status = e.sub.as_ref().map(|s| s.status.clone()).unwrap_or_else(|| match &e.data.tool_result {
                Some(_) if e.data.is_error => "failed".into(),
                Some(_) => "completed".into(),
                None => "running".into(),
            });
            Some(if title.is_empty() { format!("Sub-agent, {status}") } else { format!("Sub-agent: {title}, {status}") })
        }
        ItemType::Media => {
            let input: serde_json::Value = serde_json::from_str(e.data.tool_input.as_deref().unwrap_or("{}")).unwrap_or_default();
            let caption = input["caption"].as_str().filter(|c| !c.is_empty()).map(|c| format!(": {c}")).unwrap_or_default();
            Some(format!("{}{caption}", showed(&media_paths(&input))))
        }
        ItemType::Work => None,
    }
}

/// A finished turn's work shown open: a hairline down its side, under the summary's chevron,
/// as one group.
fn work_box(content: AnyElement, theme: &Theme) -> AnyElement {
    div().border_l_1().border_color(theme.separator).ml(px(13.)).pl(px(space::M)).py(px(space::XS)).child(content).into_any_element()
}

const EDIT_TOOLS: &[&str] = &["Edit", "MultiEdit", "Write", "NotebookEdit"];

/// "9 tool calls · edited 3 files · 1 agent": counted once per state of a turn.
fn turn_details(state: &ThreadState, work: &TurnWork) -> String {
    if let Some(known) = work.details.borrow().as_ref() {
        return known.clone();
    }
    let (mut tools, mut agents) = (0, 0);
    let mut files = BTreeSet::new();
    for item in state.items_at(&work.items) {
        for e in &item.entries {
            let b = e.borrow();
            if b.data.kind != Kind::Tool {
                continue;
            }
            // A run on a call that isn't an agent's (a watch from older versions) is no agent.
            if item.ty == ItemType::Agent || (b.sub.is_some() && b.data.tool_name.is_none()) {
                agents += 1;
                continue;
            }
            tools += 1;
            let name = b.data.tool_name.as_deref().unwrap_or("");
            if EDIT_TOOLS.contains(&name) {
                let input: serde_json::Value = serde_json::from_str(b.data.tool_input.as_deref().unwrap_or("{}")).unwrap_or_default();
                if let Some(path) = input["file_path"].as_str().or(input["notebook_path"].as_str()) {
                    // As git names it, symlinks resolved (`/tmp` is `/private/tmp`), so a file
                    // isn't counted twice.
                    let p = std::path::Path::new(path);
                    let real = p.parent().and_then(|d| std::fs::canonicalize(d).ok()).zip(p.file_name()).map(|(d, n)| d.join(n).to_string_lossy().into_owned());
                    files.insert(real.unwrap_or_else(|| path.to_string()));
                }
            }
        }
    }
    // What git saw change in the turn: shell commands' and scripts' edits too.
    files.extend(work.changed.iter().cloned());
    let plural = |n: usize, one: &str, many: &str| if n == 1 { format!("1 {one}") } else { format!("{n} {many}") };
    let mut parts = vec![];
    if tools > 0 {
        parts.push(plural(tools, "tool call", "tool calls"));
    }
    if !files.is_empty() {
        parts.push(format!("edited {}", plural(files.len(), "file", "files")));
    }
    if agents > 0 {
        parts.push(plural(agents, "agent", "agents"));
    }
    let details = parts.join(" · ");
    *work.details.borrow_mut() = Some(details.clone());
    details
}

/// A finished turn's work folded into one line: "Worked for 2m 14s · 9 tool calls · edited 3 files".
fn turn_summary(state: &ThreadState, work: &TurnWork, open: bool, pos: i64, thread: &Entity<ThreadState>, theme: &Theme) -> AnyElement {
    let worked = match (work.started, work.ended) {
        (Some(start), Some(end)) if end >= start => format!("Worked for {}", yh_core::clock::duration(end - start)),
        _ => "Worked".to_string(),
    };
    let details = turn_details(state, work);
    let handle = thread.clone();
    // Quiet, like a disclosure line: secondary text on the canvas, a fill under the pointer.
    let spoken = speaks().then(|| if details.is_empty() { worked.clone() } else { format!("{worked}, {}", details.replace(" · ", ", ")) });
    div()
        .id(("turn", pos as u64 as usize))
        .when_some(spoken, |d, l| d.role(gpui_kit::Role::Button).aria_label(l).aria_expanded(open))
        .flex()
        .items_center()
        .gap(px(6.))
        .w_full()
        .h(px(24.))
        .px(px(6.))
        .rounded(px(radius::MEDIUM))
        .hover(|s| s.bg(theme.hover))
        .cursor_pointer()
        .text_size(px(ts::FOOTNOTE))
        .text_color(theme.secondary)
        .child(div().flex_none().w(px(14.)).flex().justify_center().child(icon(if open { IconName::ChevronDown } else { IconName::ChevronRight }, 13., theme.secondary)))
        .child(div().flex_none().font_weight(FontWeight::MEDIUM).child(worked))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_color(theme.tertiary)
                .when(!details.is_empty(), |d| d.child(format!("· {details}"))),
        )
        // "Show work" under the pointer, "Hide work" while open: its room is always kept.
        .group("turn-summary")
        .child(
            div()
                .flex_none()
                .text_size(px(ts::CAPTION))
                .text_color(theme.secondary)
                .when(!open, |d| d.opacity(0.).group_hover("turn-summary", |s| s.opacity(1.)))
                .child(if open { "Hide work" } else { "Show work" }),
        )
        .tooltip(move |window, cx| {
            gpui_kit::component::tooltip::Tooltip::new(if open { "Hide the agent's work" } else { "Show what the agent did: thinking, tool calls and sub-agents" }).build(window, cx)
        })
        .on_click(move |_, _, cx| {
            handle.update(cx, |t, cx| {
                t.toggle_turn(pos);
                cx.notify();
            })
        })
        .into_any_element()
}

thread_local! {
    /// Videos' first frames, once made (`video_thumb`), and the ones being made.
    static THUMBS: std::cell::RefCell<HashMap<String, Option<std::path::PathBuf>>> = std::cell::RefCell::new(HashMap::new());
}

/// A video's first frame, if it's made.
fn video_thumb(video: &str) -> Option<std::path::PathBuf> {
    THUMBS.with(|t| t.borrow().get(video).cloned().flatten())
}

/// The videos a row shows.
fn row_videos(state: &ThreadState, item: &Item) -> Vec<String> {
    let b = item.entries[0].borrow();
    match item.ty {
        ItemType::User => b.data.attachments.iter().filter(|n| !n.ends_with('/') && media_kind(n) == Some(MediaKind::Video)).map(|n| attachments_dir().join(n).to_string_lossy().into_owned()).collect(),
        ItemType::Media if b.data.tool_result.is_some() => {
            let input: serde_json::Value = serde_json::from_str(b.data.tool_input.as_deref().unwrap_or("{}")).unwrap_or_default();
            media_paths(&input)
                .iter()
                .enumerate()
                .filter(|(_, p)| media_kind(p) == Some(MediaKind::Video))
                .map(|(n, p)| attachments_dir().join(media_name(state.id(), &b.data.id, n, p)).to_string_lossy().into_owned())
                .collect()
        }
        _ => vec![],
    }
}

/// A row's videos' first frames are made aside (once each), the row drawn again once they are.
fn ensure_video_thumbs(videos: Vec<String>, thread: &Entity<ThreadState>, pos: i64, cx: &mut App) {
    for video in videos {
        let asked = THUMBS.with(|t| t.borrow().contains_key(&video));
        if asked {
            continue;
        }
        THUMBS.with(|t| t.borrow_mut().insert(video.clone(), None));
        let weak = thread.downgrade();
        cx.spawn(async move |cx| {
            let v = video.clone();
            let made = cx
                .background_executor()
                .spawn(async move {
                    let out = crate::video_thumb::path_for(&v);
                    crate::video_thumb::make(&v, &out).then_some(out)
                })
                .await;
            if let Some(out) = made {
                THUMBS.with(|t| t.borrow_mut().insert(video, Some(out)));
                let _ = cx.update(|cx| redraw_row(&weak, pos, cx));
            }
        })
        .detach();
    }
}

/// A video's tile: its first frame with a play mark over it, or a dark poster until it's made.
fn video_tile(tile: gpui_kit::Stateful<gpui_kit::Div>, video: &str, w: f32, h: f32, caption: Option<String>) -> gpui_kit::Stateful<gpui_kit::Div> {
    let mark = div()
        .absolute()
        .inset_0()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .child(div().p(px(8.)).rounded_full().bg(gpui_kit::black().opacity(0.45)).child(icon(IconName::Play, 24., gpui_kit::white().opacity(0.95))))
        .children(caption.map(|c| div().text_size(px(ts::CAPTION)).text_color(gpui_kit::white().opacity(0.8)).child(c)));
    let tile = tile.relative().w(px(w)).h(px(h)).overflow_hidden().bg(gpui_kit::black().opacity(0.82));
    match video_thumb(video) {
        Some(frame) => tile.child(gpui_kit::img(frame).size_full().object_fit(gpui_kit::ObjectFit::Cover)).child(mark),
        None => tile.child(mark),
    }
}

/// Where sent images are kept.
/// A picture's size in points, fitted into `max_w` × `max_h` and never enlarged. Read from the
/// file's header once (cached by path), so the row has its height before the picture loads: an
/// image whose size isn't known yet laid out at nothing and then drew over the rows below.
fn fitted(path: &str, max_w: f32, max_h: f32) -> (f32, f32) {
    thread_local! {
        static SIZES: std::cell::RefCell<std::collections::HashMap<String, Option<(f32, f32)>>> = Default::default();
    }
    let size = SIZES.with(|s| {
        *s.borrow_mut().entry(path.to_string()).or_insert_with(|| imagesize::size(path).ok().map(|d| (d.width as f32, d.height as f32)))
    });
    let Some((w, h)) = size.filter(|(w, h)| *w > 0. && *h > 0.) else { return (max_w, max_h * 0.75) };
    // Pictures from a Retina screen are twice their size in points.
    let (w, h) = if path.ends_with(".png") && w > 1200. { (w / 2., h / 2.) } else { (w, h) };
    let scale = (max_w / w).min(max_h / h).min(1.);
    ((w * scale).round(), (h * scale).round())
}

fn attachments_dir() -> &'static std::path::Path {
    static DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| yh_core::library::data_directory().join("attachments"))
}

/// The Copy button that says "Copied" now: its id's hash, and its row.
type Copied = (u64, gpui_kit::WeakEntity<ThreadState>, i64);

thread_local! {
    /// The Copy button clicked last, while it says "Copied" (`COPIED_FOR`). Transient and per
    /// row: only that row is spliced and drawn again, when it starts and when it ends.
    static COPIED: std::cell::RefCell<Option<Copied>> = const { std::cell::RefCell::new(None) };
}

/// How long a Copy button says "Copied".
const COPIED_FOR: std::time::Duration = std::time::Duration::from_millis(1500);

pub fn copy_hash(name: &'static str, key: impl Hash) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (name, key).hash(&mut hasher);
    hasher.finish()
}

/// Whether this Copy button says "Copied" now (it stays shown then, hovered or not).
pub fn just_copied(name: &'static str, key: impl Hash) -> bool {
    let h = copy_hash(name, key);
    COPIED.with(|c| c.borrow().as_ref().is_some_and(|(x, _, _)| *x == h))
}

/// A small Copy button in a row: what it copies goes on the clipboard as plain text, and it
/// says "Copied" with a check for a moment. No animation; the row's height never changes.
fn copy_button(name: &'static str, key: impl Hash, text: String, ctx: &RowContext, theme: &Theme) -> gpui_kit::Stateful<gpui_kit::Div> {
    let h = copy_hash(name, key);
    let copied = COPIED.with(|c| c.borrow().as_ref().is_some_and(|(x, _, _)| *x == h));
    let (thread, pos) = (ctx.thread.clone(), ctx.pos);
    div()
        .id(ElementId::NamedInteger(name.into(), h))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(space::XS))
        .h(px(20.))
        .px(px(6.))
        .rounded(px(radius::SMALL))
        .font_family(crate::theme::UI)
        .text_size(px(ts::CAPTION))
        .text_color(if copied { theme.text } else { theme.secondary })
        .cursor_pointer()
        .hover(|s| s.bg(theme.hover).text_color(theme.text))
        .child(icon(if copied { IconName::Check } else { IconName::Copy }, 12., theme.secondary))
        .child(if copied { "Copied" } else { "Copy" })
        .on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            mark_copied(h, &thread, pos, cx);
        })
}

/// Splices one row so it's drawn again (its height can't change: only a label does).
fn redraw_row(thread: &gpui_kit::WeakEntity<ThreadState>, pos: i64, cx: &mut App) {
    let _ = thread.update(cx, |t, cx| {
        t.touch_pos(pos);
        cx.notify();
    });
}

/// Shows "Copied" on one button (`h`, a `copy_hash`) and takes it back `COPIED_FOR` later,
/// unless another was clicked meanwhile. Only the rows involved are spliced, never the list.
pub fn mark_copied(h: u64, thread: &Entity<ThreadState>, pos: i64, cx: &mut App) {
    let weak = thread.downgrade();
    // The one shown before goes back now.
    if let Some((_, old, old_pos)) = COPIED.with(|c| c.replace(Some((h, weak.clone(), pos)))) {
        redraw_row(&old, old_pos, cx);
    }
    redraw_row(&weak, pos, cx);
    cx.spawn(async move |cx| {
        cx.background_executor().timer(COPIED_FOR).await;
        let still = COPIED.with(|c| {
            let mut c = c.borrow_mut();
            let still = c.as_ref().is_some_and(|(x, _, _)| *x == h);
            if still {
                *c = None;
            }
            still
        });
        if still {
            let _ = cx.update(|cx| redraw_row(&weak, pos, cx));
        }
    })
    .detach();
}

/// What right-clicking a picture, a video or a file offers: Open Large (Quick Look) for media,
/// its own app, Finder, its path.
fn media_menu(menu: PopupMenu, path: &str, all: &[String], kind: Option<MediaKind>) -> PopupMenu {
    let (p1, p2, p3) = (path.to_string(), path.to_string(), path.to_string());
    let mut menu = menu;
    if let Some(kind) = kind {
        let at = all.iter().position(|m| m == path).unwrap_or(0);
        let all = if all.is_empty() { vec![path.to_string()] } else { all.to_vec() };
        menu = menu
            .item(PopupMenuItem::new("Open Large").on_click(move |_, _, _| crate::platform::quick_look(all.clone(), at)))
            .item(PopupMenuItem::new(if kind == MediaKind::Image { "Open in Preview" } else { "Open in QuickTime Player" }).on_click(move |_, _, _| {
                let _ = std::process::Command::new("open").arg(&p1).spawn();
            }));
    } else {
        menu = menu.item(PopupMenuItem::new("Open").on_click(move |_, _, _| {
            let _ = std::process::Command::new("open").arg(&p1).spawn();
        }));
    }
    menu.item(PopupMenuItem::new("Show in Finder").on_click(move |_, _, cx| cx.reveal_path(std::path::Path::new(&p2))))
        .item(PopupMenuItem::new("Copy Path").on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(p3.clone()))))
}

/// A sent file or folder: its icon, its name.
fn file_chip(name: &str, theme: &Theme) -> gpui_kit::Div {
    let folder = name.ends_with('/');
    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .h(px(40.))
        .px(px(10.))
        .rounded(px(radius::MEDIUM))
        .border_1()
        .border_color(theme.separator)
        .bg(theme.card)
        .text_size(px(ts::FOOTNOTE))
        .child(icon(if folder { IconName::Folder } else { IconName::File }, 16., theme.secondary))
        .child(div().max_w(px(220.)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(yh_core::library::last_component(name.trim_end_matches('/')).to_string()))
}

/// `/review fix it`: the length of the command's name, when the message starts with one.
fn command_name(text: &str) -> Option<usize> {
    let rest = text.strip_prefix('/')?;
    let len = rest.find(|c: char| !(c.is_alphanumeric() || matches!(c, '-' | '_' | ':'))).unwrap_or(rest.len());
    (len > 0 && rest[len..].chars().next().is_none_or(char::is_whitespace)).then_some(len + 1)
}

fn user_styled_of(e: &EntryRef, linker: Option<&Linker>, expanded: bool) -> Rc<Text> {
    let revision = linker.map_or(0, |l| l.revision);
    let mut b = e.borrow_mut();
    if let Some((version, links, was_expanded, styled)) = &b.user_links {
        if *version == b.version && *links == revision && *was_expanded == expanded {
            return styled.clone();
        }
    }
    let slice = if expanded {
        b.data.text.as_str()
    } else if let Some(cut) = crate::state::thread::user_preview_end(&b.data.text) {
        &b.data.text[..cut]
    } else {
        b.data.text.as_str()
    };
    let mut styled = Text { text: slice.to_string(), spans: vec![], links: vec![] };
    if let Some(linker) = linker {
        linker.link(&mut styled);
    }
    let styled = Rc::new(styled);
    b.user_links = Some((b.version, revision, expanded, styled.clone()));
    styled
}

/// Your message's text: a command's name in bold monospace, `@mentions` and the thread's file
/// paths as links into the Files tab.
fn user_text(e: &EntryRef, expanded: bool, ctx: &RowContext, theme: &Theme, window: &Window) -> AnyElement {
    let styled = user_styled_of(e, ctx.linker.as_deref(), expanded);
    let text = styled.text.as_str();
    let command = command_name(text);
    if command.is_none() && styled.links.is_empty() {
        return selectable(text.to_string(), theme);
    }
    // Runs: the window's text style, the command in Menlo semibold, links in the accent.
    let base = window.text_style();
    let marks = find_marks(text);
    let mut cuts: Vec<usize> = Vec::with_capacity(3 + (styled.links.len() + marks.len()) * 2);
    cuts.push(0);
    cuts.push(text.len());
    if let Some(end) = command {
        cuts.push(end);
    }
    let mut link_ranges: Vec<(usize, usize)> = Vec::with_capacity(styled.links.len());
    for (r, _) in &styled.links {
        cuts.push(r.start);
        cuts.push(r.end);
        link_ranges.push((r.start, r.end));
    }
    link_ranges.sort_unstable_by_key(|&(s, _)| s);
    for (r, _) in &marks {
        cuts.push(r.start);
        cuts.push(r.end);
    }
    cuts.sort_unstable();
    cuts.dedup();
    let mut li = 0usize;
    let mut mi = 0usize;
    let mut runs: Vec<gpui_kit::TextRun> = Vec::with_capacity(cuts.len().saturating_sub(1));
    for w in cuts.windows(2) {
        let (a, b) = (w[0], w[1]);
        if b <= a {
            continue;
        }
        while li < link_ranges.len() && link_ranges[li].1 <= a {
            li += 1;
        }
        while mi < marks.len() && marks[mi].0.end <= a {
            mi += 1;
        }
        let mut run = base.to_run(b - a);
        if command.is_some_and(|end| a < end) {
            run.font = gpui_kit::Font { family: MONO.into(), weight: FontWeight::SEMIBOLD, ..run.font };
        }
        if link_ranges.get(li).is_some_and(|&(s, e)| s <= a && b <= e) {
            run.color = theme.accent;
        }
        if let Some((r, mark)) = marks.get(mi) {
            if r.start <= a && b <= r.end {
                run.background_color = mark.background_color;
            }
        }
        runs.push(run);
    }
    let shaped = StyledText::new(SharedString::from(styled.text.clone())).with_runs(runs);
    if styled.links.is_empty() {
        return shaped.into_any_element();
    }
    let ranges: Vec<std::ops::Range<usize>> = styled.links.iter().map(|(r, _)| r.clone()).collect();
    let urls: Vec<String> = styled.links.iter().map(|(_, u)| u.clone()).collect();
    let target = (ctx.thread_id.clone(), ctx.project_id.clone());
    gpui_kit::InteractiveText::new(id_of("user-text", (ctx.pos, text.len())), shaped)
        .on_click(ranges, move |ix, window, cx| {
            if let Some(url) = urls.get(ix) {
                follow(url, Some(&target), window, cx);
            }
        })
        .into_any_element()
}

/// The title of the thread that started this one, for "From …".
fn ctx_parent_title(parent: &str, cx: &App) -> Option<String> {
    let ws = cx.try_global::<crate::state::workspace::GlobalWorkspace>()?.0.upgrade()?;
    let t = ws.read(cx).thread(parent)?;
    Some(t.read(cx).title.clone())
}

fn user_row(item: &Item, ctx: &RowContext, from: Option<String>, theme: &Theme, window: &Window) -> AnyElement {
    let e = item.entries[0].borrow();
    let text = e.data.text.clone();
    let open = e.open || expand_all();
    let images = e.data.attachments.clone();
    let date = e.date;
    // Sent while Claude worked: how it got in, under the bubble (queued ones wait above the
    // composer, not here).
    let note = match e.delivery.as_deref() {
        Some("steered") => Some((crate::ui::icons::corner_down_right(), "Steered · Claude read this after its step")),
        Some("interrupted") => Some((crate::ui::icons::zap(), "Interrupted the turn to send this")),
        _ => None,
    };

    drop(e);
    // Pictures and videos open in Quick Look, the arrow keys going through the message's others.
    // An image in a folder of its own couldn't go inline: it's a file.
    let kind_of = |n: &str| media_kind(n).filter(|k| !n.ends_with('/') && !(*k == MediaKind::Image && n.contains('/')));
    let media: Vec<String> = images.iter().filter(|n| kind_of(n).is_some()).map(|n| attachments_dir().join(n).to_string_lossy().into_owned()).collect();
    let pos = item.pos;
    div()
        .w_full()
        .flex()
        .flex_col()
        .items_end()
        .gap(px(2.))
        .pt(px(6.))
        .pb(px(2.))
        .group("user-message")
        .when_some(from, |d, from| {
            d.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(space::XS))
                    .text_size(px(ts::CAPTION))
                    .text_color(theme.secondary)
                    .child(crate::ui::icons::corner_down_right().size(px(11.)).text_color(theme.secondary))
                    .child(format!("From “{from}”")),
            )
        })
        .when(!images.is_empty(), |d| {
            d.child(div().flex().flex_wrap().justify_end().gap(px(6.)).mb(px(2.)).children(images.iter().enumerate().map(|(n, name)| {
                let path = attachments_dir().join(name).to_string_lossy().into_owned();
                let kind = kind_of(name);
                let index = media.iter().position(|m| *m == path);
                let all = media.clone();
                let menu_all = media.clone();
                let menu_path = path.clone();
                let target = path.clone();
                let tile = div()
                    .id(("user-image", ((pos as u64) << 8 | n as u64) as usize))
                    .cursor_pointer()
                    .on_click(move |_, _, _| match index {
                        Some(at) => crate::platform::quick_look(all.clone(), at),
                        None => {
                            let _ = std::process::Command::new("open").arg(&target).spawn();
                        }
                    });
                let tile = match kind {
                    Some(MediaKind::Image) => {
                        let (w, h) = fitted(&path, 240., 180.);
                        tile.child(gpui_kit::img(std::path::PathBuf::from(&path)).w(px(w)).h(px(h)).object_fit(gpui_kit::ObjectFit::Contain).rounded(px(radius::LARGE)))
                    }
                    Some(MediaKind::Video) => video_tile(tile.rounded(px(radius::LARGE)), &path, 220., 124., None),
                    None => tile.child(file_chip(name, theme)),
                };
                tile.context_menu(move |menu, _, _| media_menu(menu, &menu_path, &menu_all, kind))
            })))
        })
        .when(!text.is_empty(), |d| {
            // A wide message already fills the 80% cap: giving it a definite width lets Taffy
            // skip the intrinsic MaxContent shaping pass over huge user prompts.
            let preview_cut = crate::state::thread::user_preview_end(&text);
            let shown_slice = match (preview_cut, open) {
                (Some(cut), false) => &text[..cut],
                _ => text.as_str(),
            };
            let wide = shown_slice.len() >= 120 && shown_slice.lines().take(20).any(|l| l.len() >= 100);
            let toggle = preview_cut.map(|_| {
                let handle = ctx.thread.clone();
                let entry = item.entries[0].clone();
                let label = if open {
                    "Show less".to_string()
                } else {
                    let total_lines = text.as_bytes().iter().filter(|&&b| b == b'\n').count() + 1;
                    let kb = (text.len() + 512) / 1024;
                    format!("Show all {total_lines} lines ({kb} KB)")
                };
                div()
                    .id(("user-fold", pos as u64 as usize))
                    .mt(px(space::XS))
                    .pt(px(space::XS))
                    .border_t_1()
                    .border_color(theme.separator.opacity(0.6))
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .text_size(px(ts::CAPTION))
                    .text_color(theme.secondary)
                    .hover(|s| s.text_color(theme.text))
                    .cursor_pointer()
                    .child(icon(if open { IconName::ChevronUp } else { IconName::ChevronDown }, 12., theme.secondary))
                    .child(label)
                    .on_click(move |_, _, cx| {
                        handle.update(cx, |t, cx| {
                            t.toggle_step(pos, &entry);
                            cx.notify();
                        })
                    })
            });
            d.child(
                div()
                    .when(wide, |d| d.w(gpui_kit::relative(0.8)))
                    .when(!wide, |d| d.max_w(gpui_kit::relative(0.8)))
                    .bg(theme.bubble)
                    .border_1()
                    .border_color(theme.separator.opacity(0.6))
                    .px(px(12.))
                    .py(px(6.))
                    .rounded(px(radius::LARGE))
                    .child(user_text(&item.entries[0], open, ctx, theme, window))
                    .children(toggle),
            )
        })
        .when_some(note, |d, (mark, n)| {
            d.child(div().flex().items_center().gap(px(space::XS)).text_size(px(ts::CAPTION)).text_color(theme.secondary).child(mark.size(px(11.)).text_color(theme.secondary)).child(n))
        })
        // Copy and when it was sent, small under it. Copy's room is always kept: hovering
        // mustn't change the row's height.
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(space::XS))
                .h(px(16.))
                .when(!text.is_empty(), |d| {
                    let key = (ctx.thread_id.as_str(), pos, text.len());
                    let shown = just_copied("copy-user", key);
                    d.child(copy_button("copy-user", key, text.clone(), ctx, theme).when(!shown, |b| b.opacity(0.).group_hover("user-message", |s| s.opacity(1.))))
                })
                .when_some(date, |d, date| {
                    let full = yh_core::clock::full_time(date);
                    d.child(
                        div()
                            .id(("user-time", pos as u64 as usize))
                            .text_size(px(ts::CAPTION))
                            .text_color(theme.tertiary)
                            .child(yh_core::clock::message_time(date, yh_core::library::now_ms() / 1000.0))
                            .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(full.clone()).build(window, cx)),
                    )
                }),
        )
        .into_any_element()
}

fn markdown_of(e: &EntryRef, linker: Option<&Linker>) -> Rc<markdown::Markdown> {
    let revision = linker.map_or(0, |l| l.revision);
    let mut b = e.borrow_mut();
    if let Some((version, links, md)) = &b.markdown {
        if *version == b.version && *links == revision {
            return md.clone();
        }
    }
    let mut md = markdown::parse(&b.data.text);
    if let Some(linker) = linker {
        linker.link_markdown(&mut md);
    }
    let md = Rc::new(md);
    b.markdown = Some((b.version, revision, md.clone()));
    md
}

/// Claude's reply, with Copy under it while the pointer is over it (its room always kept).
fn text_row(e: &EntryRef, ctx: &RowContext, theme: &Theme, window: &Window) -> AnyElement {
    let md = markdown_of(e, ctx.linker.as_deref());
    let b = e.borrow();
    let (live, text) = (b.live, b.data.text.clone());
    drop(b);
    div()
        .flex()
        .flex_col()
        .group("reply")
        .child(markdown_view_in(&md, theme, Some(ctx), Some(window)))
        .child(div().h(px(16.)).mt(px(2.)).ml(px(-6.)).flex().items_center().when(!live, |d| {
            let key = (ctx.thread_id.as_str(), ctx.pos, text.len());
            let shown = just_copied("copy-reply", key);
            d.child(copy_button("copy-reply", key, text.clone(), ctx, theme).when(!shown, |b| b.opacity(0.).group_hover("reply", |s| s.opacity(1.))))
        }))
        .into_any_element()
}

/// "Claude showed 2 images and a video".
fn showed(paths: &[String]) -> String {
    let kinds: Vec<MediaKind> = paths.iter().filter_map(|p| media_kind(p)).collect();
    let videos = kinds.iter().filter(|k| **k == MediaKind::Video).count();
    let images = kinds.len() - videos;
    let mut said = vec![];
    if images > 0 {
        said.push(if images == 1 { "an image".to_string() } else { format!("{images} images") });
    }
    if videos > 0 {
        said.push(if videos == 1 { "a video".to_string() } else { format!("{videos} videos") });
    }
    format!("Claude showed {}", if said.is_empty() { "media".to_string() } else { said.join(" and ") })
}

/// Images and videos Claude showed you (`show_media`), from the thread's own copies.
fn media_row(e: &EntryRef, ctx: &RowContext, theme: &Theme) -> AnyElement {
    let b = e.borrow();
    let input: serde_json::Value = serde_json::from_str(b.data.tool_input.as_deref().unwrap_or("{}")).unwrap_or_default();
    let paths = media_paths(&input);
    let caption = input["caption"].as_str().filter(|c| !c.is_empty()).map(str::to_string);
    let (done, failed, result) = (b.data.tool_result.is_some(), b.data.is_error, b.data.tool_result.clone().unwrap_or_default());
    let tool_use = b.data.id.clone();
    drop(b);
    let summary = showed(&paths);
    let items: Vec<(String, String, MediaKind)> = paths
        .iter()
        .enumerate()
        .filter_map(|(n, p)| {
            let stored = attachments_dir().join(media_name(&ctx.thread_id, &tool_use, n, p));
            Some((stored.to_string_lossy().into_owned(), p.clone(), media_kind(p)?))
        })
        .filter(|(stored, _, _)| done && std::path::Path::new(stored).exists())
        .collect();
    let all: Vec<String> = items.iter().map(|(s, _, _)| s.clone()).collect();
    let single = items.len() == 1;
    let mut column = div().flex().flex_col().gap(px(space::S)).py(px(space::XS)).child(
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .text_size(px(ts::FOOTNOTE))
            .child(icon(IconName::GalleryVerticalEnd, 14., theme.secondary))
            .child(div().when(caption.is_none(), |d| d.text_color(theme.secondary)).child(caption.unwrap_or(summary)))
            .when(!done, |d| d.child(div().text_color(theme.secondary).child("…"))),
    );
    if failed {
        column = column.child(div().text_size(px(ts::FOOTNOTE)).text_color(theme.error).child(result));
    } else {
        column = column.child(div().flex().flex_wrap().gap(px(10.)).children(items.into_iter().enumerate().map(|(n, (stored, original, kind))| {
            let (menu_all, menu_path) = (all.clone(), stored.clone());
            let all = all.clone();
            let (max_w, max_h) = if single { (640., 480.) } else { (320., 240.) };
            let tile = div()
                .id(id_of("media", (&stored, n)))
                .cursor_pointer()
                .rounded(px(radius::LARGE))
                .overflow_hidden()
                .border_1()
                .border_color(theme.separator)
                .on_click(move |_, _, _| crate::platform::quick_look(all.clone(), n));
            match kind {
                MediaKind::Image => {
                    let (w, h) = fitted(&stored, max_w, max_h);
                    tile.child(gpui_kit::img(std::path::PathBuf::from(&stored)).w(px(w)).h(px(h)).object_fit(gpui_kit::ObjectFit::Contain))
                }
                // Its first frame with a play mark and its name; Quick Look plays it.
                MediaKind::Video => video_tile(tile, &stored, max_w.min(360.), max_h.min(200.), Some(yh_core::library::last_component(&original).to_string())),
            }
            .context_menu(move |menu, _, _| media_menu(menu, &menu_path, &menu_all, Some(kind)))
        })));
    }
    column.into_any_element()
}

fn notice_row(e: &EntryRef, theme: &Theme) -> AnyElement {
    let b = e.borrow();
    if b.data.kind == Kind::Command {
        drop(b);
        let md = markdown_of(e, None);
        return div()
            .bg(theme.card)
            .border_1()
            .border_color(theme.separator)
            .rounded(px(radius::LARGE))
            .px(px(space::M))
            .py(px(10.))
            .flex()
            .flex_col()
            .gap(px(space::S))
            .text_size(px(ts::FOOTNOTE))
            // What a built-in command printed (`/context`'s table), headed as such.
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(ts::CAPTION))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.secondary)
                    .child(icon(IconName::SquareTerminal, 12., theme.secondary))
                    .child("Command output"),
            )
            .child(markdown_view_in(&md, theme, None, None))
            .into_any_element();
    }
    let error = b.data.is_error;
    // A line between turns, centred: what happened (compacted, model changed, an error).
    div()
        .w_full()
        .flex()
        .items_center()
        .gap(px(space::M))
        .py(px(2.))
        .text_size(px(ts::FOOTNOTE))
        .text_color(if error { theme.error } else { theme.secondary })
        .child(div().flex_1().h(px(1.)).bg(theme.separator))
        .child(
            div()
                .flex_none()
                .max_w(gpui_kit::relative(0.8))
                .flex()
                .items_start()
                .gap(px(6.))
                .when(error, |d| d.child(div().pt(px(3.)).child(icon(IconName::CircleAlert, 13., theme.error))))
                .child(div().min_w_0().child(selectable(b.data.text.clone(), theme))),
        )
        .child(div().flex_1().h(px(1.)).bg(theme.separator))
        .into_any_element()
}

/// Where Claude went on by itself (a job's end, a loop's tick, a thread it started): a quiet
/// line, not a message of yours, at the top of the turn it started.
fn marker_row(e: &EntryRef, theme: &Theme) -> AnyElement {
    let b = e.borrow();
    let looped = b.data.text.starts_with("Loop") || b.data.text.starts_with("Scheduled");
    let mark = if looped { crate::ui::icons::repeat() } else { crate::ui::icons::zap() };
    let time = b.date.map(|d| yh_core::clock::message_time(d, yh_core::library::now_ms() / 1000.0));
    div()
        .w_full()
        .flex()
        .items_center()
        .gap(px(space::M))
        .pt(px(space::M))
        .pb(px(2.))
        .text_size(px(ts::CAPTION))
        .text_color(theme.secondary)
        .child(div().flex_1().h(px(1.)).bg(theme.separator))
        .child(
            div()
                .flex_none()
                .max_w(gpui_kit::relative(0.8))
                .flex()
                .items_center()
                .gap(px(6.))
                .child(mark.size(px(11.)).text_color(theme.secondary))
                .child(b.data.text.clone())
                .when_some(time, |d, t| d.child(div().text_color(theme.tertiary).child(t))),
        )
        .child(div().flex_1().h(px(1.)).bg(theme.separator))
        .into_any_element()
}

/// A sub-agent's state as an icon: working, done, failed, stopped.
fn status_icon(status: &str, theme: &Theme) -> Icon {
    match status {
        "running" => icon(IconName::LoaderCircle, 15., theme.accent),
        "completed" => icon(IconName::CircleCheck, 15., theme.success),
        "failed" => icon(IconName::CircleX, 15., theme.error),
        _ => icon(IconName::Square, 13., theme.secondary),
    }
}

/// "Reading a.txt · 3 steps" while it works; "3 steps" or "Failed · 3 steps" after.
fn subagent_stats(status: &str, steps: usize, activity: Option<String>) -> String {
    let mut parts = vec![];
    match status {
        "running" => parts.push(activity.unwrap_or_else(|| "Working".into())),
        "failed" => parts.push("Failed".into()),
        "stopped" | "killed" => parts.push("Stopped".into()),
        _ => {}
    }
    if steps > 0 {
        parts.push(if steps == 1 { "1 step".into() } else { format!("{steps} steps") });
    }
    if parts.is_empty() {
        "Done".into()
    } else {
        parts.join(" · ")
    }
}

/// How many of a workflow's agents its card lists while it works, and opened.
const WORKFLOW_ROWS_RUNNING: usize = 8;
const WORKFLOW_ROWS_OPEN: usize = 200;

/// "Phase 1 of 2 · Count · 2 of 3 agents done" while it works; "4 agents · 75k tokens" after.
fn workflow_stats(status: &str, w: &yh_core::subagent_record::WorkflowRun, tokens: Option<u64>) -> String {
    let mut parts = vec![];
    let total = w.agents.len();
    let done = w.agents.iter().filter(|a| a.done()).count();
    let failed = w.agents.iter().filter(|a| a.failed()).count();
    match status {
        "running" => {
            match w.current_phase().filter(|p| *p > 0) {
                Some(p) if w.phases.len() > 1 => {
                    parts.push(format!("Phase {p} of {}", w.phases.len()));
                    parts.extend(w.phases.get(p - 1).filter(|t| !t.is_empty()).cloned());
                }
                Some(p) => parts.extend(w.phases.get(p - 1).filter(|t| !t.is_empty()).cloned()),
                None => parts.push("Starting".into()),
            }
            if total > 0 {
                parts.push(format!("{done} of {total} agents done"));
            }
        }
        "failed" => parts.push("Failed".into()),
        "stopped" | "killed" => parts.push("Stopped".into()),
        _ => {}
    }
    if status != "running" {
        parts.push(if total == 1 { "1 agent".into() } else { format!("{total} agents") });
        if let Some(t) = tokens.filter(|t| *t > 0) {
            parts.push(format!("{} tokens", yh_core::claude::compact_tokens(t)));
        }
    }
    if failed > 0 {
        parts.push(format!("{failed} failed"));
    }
    parts.join(" · ")
}

/// A workflow's agents under their phases: each one's state, label, model and what it's doing
/// or returned. At most `limit` rows: the working ones first, then the latest.
fn workflow_agents(w: &yh_core::subagent_record::WorkflowRun, limit: usize, theme: &Theme) -> AnyElement {
    let mut shown: Vec<usize> = (0..w.agents.len()).filter(|&i| w.agents[i].running()).collect();
    shown.extend((0..w.agents.len()).rev().filter(|&i| !w.agents[i].running()));
    shown.truncate(limit);
    shown.sort();
    let hidden = w.agents.len() - shown.len();
    let mut list = div().flex().flex_col().gap(px(4.)).px(px(space::M)).py(px(space::S)).border_t_1().border_color(theme.separator).bg(theme.canvas).text_size(px(ts::FOOTNOTE));
    let mut phase = usize::MAX;
    for i in shown {
        let a = &w.agents[i];
        if a.phase != phase && w.phases.len() > 1 {
            phase = a.phase;
            let title = w.phases.get(a.phase.wrapping_sub(1)).cloned().unwrap_or_default();
            let in_phase: Vec<_> = w.agents.iter().filter(|x| x.phase == a.phase).collect();
            let done = in_phase.iter().filter(|x| x.done()).count();
            list = list.child(
                div()
                    .flex()
                    .gap(px(6.))
                    .pt(px(if phase == w.agents[0].phase { 0. } else { 4. }))
                    .text_size(px(ts::CAPTION))
                    .text_color(theme.secondary)
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(if title.is_empty() { format!("Phase {}", a.phase) } else { title }))
                    .child(div().text_color(theme.tertiary).child(format!("{done}/{}", in_phase.len()))),
            );
        }
        let (glyph, color) = if a.done() {
            (IconName::CircleCheck, theme.success)
        } else if a.failed() {
            (IconName::CircleX, theme.error)
        } else {
            (IconName::LoaderCircle, theme.accent)
        };
        let detail = if a.running() {
            match (&a.last_tool, &a.last_detail) {
                (Some(t), Some(d)) => format!("{t} {d}"),
                (Some(t), None) => t.clone(),
                _ => "Working".into(),
            }
        } else {
            a.result.clone().unwrap_or_default().replace('\n', " ")
        };
        let model = a.model.as_deref().map(yh_core::usage::display_name).unwrap_or_default();
        list = list.child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(div().w(px(18.)).flex().justify_center().child(icon(glyph, 13., color)))
                .child(div().flex_none().max_w(px(220.)).overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(theme.text).child(a.label.clone()))
                .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().font_family(MONO).text_size(px(ts::CAPTION)).text_color(theme.secondary).child(detail))
                .when(!model.is_empty(), |d| d.child(div().flex_none().text_size(px(ts::CAPTION)).text_color(theme.tertiary).child(model))),
        );
    }
    if hidden > 0 {
        list = list.child(div().pl(px(26.)).text_size(px(ts::CAPTION)).text_color(theme.tertiary).child(format!("{hidden} more")));
    }
    list.into_any_element()
}

/// Human-friendly model label for a sub-agent (from its own reported model, explicit call input,
/// workflow agents, or fallback parent model).
pub fn subagent_model_label(
    sub_model: Option<&str>,
    input: &serde_json::Value,
    workflow: Option<&yh_core::subagent_record::WorkflowRun>,
    fallback: Option<&str>,
) -> Option<String> {
    let format_raw = |raw: &str| -> Option<String> {
        let raw = raw.trim();
        if raw.is_empty() || raw == "default" {
            return None;
        }
        Some(match raw.to_ascii_lowercase().as_str() {
            "haiku" => "Haiku".into(),
            "sonnet" => "Sonnet".into(),
            "opus" => "Opus".into(),
            _ => yh_core::usage::display_name(raw),
        })
    };
    if let Some(m) = sub_model.and_then(format_raw) {
        return Some(m);
    }
    if let Some(m) = input["model"].as_str().and_then(format_raw) {
        return Some(m);
    }
    if let Some(w) = workflow {
        let mut models: Vec<String> = vec![];
        for a in &w.agents {
            if let Some(m) = a.model.as_deref().and_then(format_raw) {
                if !models.contains(&m) {
                    models.push(m);
                }
            }
        }
        if let Some(first) = models.first() {
            return Some(if models.len() > 1 { format!("{first} +{}", models.len() - 1) } else { first.clone() });
        }
    }
    fallback.and_then(format_raw)
}

/// A sub-agent's call: what it's doing (its last few steps while it works), then its report.
fn agent_row(thread: &Entity<ThreadState>, item: &Item, theme: &Theme, fallback_model: Option<&str>) -> AnyElement {
    let e = item.entries[0].borrow();
    let input: serde_json::Value = serde_json::from_str(e.data.tool_input.as_deref().unwrap_or("{}")).unwrap_or_default();
    let title = e
        .sub
        .as_ref()
        .map(|s| s.description.clone())
        .filter(|d| !d.is_empty())
        .or_else(|| input["description"].as_str().map(str::to_string))
        .unwrap_or_else(|| "Sub-agent".into());
    let workflow = e.sub.as_ref().and_then(|s| s.workflow.clone());
    let kind = match &workflow {
        Some(w) => w.name.clone().unwrap_or_else(|| "Workflow".into()),
        None => input["subagent_type"].as_str().unwrap_or("").to_string(),
    };
    let model = subagent_model_label(e.sub.as_ref().and_then(|s| s.model.as_deref()), &input, workflow.as_ref(), fallback_model);
    let status = e.sub.as_ref().map(|s| s.status.clone()).unwrap_or_else(|| match &e.data.tool_result {
        Some(_) if e.data.is_error => "failed".into(),
        Some(_) => "completed".into(),
        None => "running".into(),
    });
    let steps = e.sub.as_ref().map_or(0, |s| s.steps);
    let running = status == "running";
    let failed = status == "failed" || e.data.is_error;
    // A workflow's call says only that it launched: its report is what it returned.
    let report = match &workflow {
        Some(_) => e.sub.as_ref().and_then(|s| s.report.clone()).unwrap_or_default(),
        None => e.sub.as_ref().and_then(|s| s.report.clone()).or_else(|| e.data.tool_result.as_deref().map(crate::ui::steps::subagent_report)).unwrap_or_default(),
    };
    let stats = match &workflow {
        Some(w) => workflow_stats(&status, w, e.sub.as_ref().and_then(|s| s.tokens)),
        None => subagent_stats(&status, steps, None),
    };
    // Its last three tool calls while it works, so it visibly moves.
    let recent: Vec<(steps::Presentation, bool, bool)> = if running {
        e.sub
            .as_ref()
            .map(|s| {
                let tools: Vec<_> = s.log.iter().filter(|x| x.tool.is_some()).collect();
                tools[tools.len().saturating_sub(3)..]
                    .iter()
                    .map(|x| {
                        let input: serde_json::Value = serde_json::from_str(&x.text).unwrap_or_default();
                        (steps::present(x.tool.as_deref().unwrap_or(""), &input, x.result.as_deref()), x.result.is_none(), x.is_error)
                    })
                    .collect()
            })
            .unwrap_or_default()
    } else {
        vec![]
    };
    let activity = recent.last().map(|(p, _, _)| if p.detail.is_empty() { p.verb.clone() } else { format!("{} {}", p.verb, p.detail) });
    let stats = if workflow.is_none() && activity.is_some() { subagent_stats(&status, steps, activity) } else { stats };
    let has_agents = workflow.as_ref().is_some_and(|w| !w.agents.is_empty());
    let followable = e.sub.is_some();
    let tool_id = e.data.id.clone();
    drop(e);
    let (pos, open) = (item.pos, item.open || expand_all());
    let handle = thread.clone();
    let follow_thread = thread.clone();
    let status_bar = if running {
        theme.accent
    } else if failed {
        theme.error
    } else if status == "completed" {
        theme.success
    } else {
        theme.tertiary
    };
    let mut card = div()
        .relative()
        .flex()
        .flex_col()
        .border_1()
        .border_color(if running {
            theme.accent.opacity(0.42)
        } else if failed {
            theme.error.opacity(0.42)
        } else {
            theme.separator
        })
        .rounded(px(radius::LARGE))
        .bg(theme.card)
        .overflow_hidden()
        .child(div().absolute().top_0().bottom_0().left_0().w(px(3.)).bg(status_bar.opacity(0.85)))
        .child(
            div()
                .id(("agent", pos as u64 as usize))
                .flex()
                .items_center()
                .gap(px(8.))
                .pl(px(12.))
                .pr(px(10.))
                .py(px(6.))
                .cursor_pointer()
                .hover(|s| s.bg(theme.hover))
                .child(div().w(px(18.)).flex().justify_center().child(status_icon(&status, theme)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(1.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().font_weight(FontWeight::SEMIBOLD).child(title))
                                .when_some(model, |d, m| {
                                    d.child(div().flex_none().text_size(px(ts::CAPTION)).line_height(px(16.)).px(px(5.)).rounded(px(radius::SMALL)).bg(theme.accent_soft).text_color(theme.accent).font_weight(FontWeight::MEDIUM).child(m))
                                })
                                .when(!kind.is_empty(), |d| {
                                    d.child(div().flex_none().text_size(px(ts::CAPTION)).line_height(px(16.)).px(px(6.)).rounded(px(radius::SMALL)).bg(theme.selected).text_color(theme.secondary).child(kind))
                                }),
                        )
                        .child(div().overflow_hidden().whitespace_nowrap().text_ellipsis().text_size(px(ts::FOOTNOTE)).text_color(theme.secondary).child(stats)),
                )
                .when(followable, |d| {
                    d.child(
                        div()
                            .id(("agent-follow", pos as u64 as usize))
                            .flex_none()
                            .p(px(space::XS))
                            .rounded(px(radius::SMALL))
                            .hover(|s| s.bg(theme.selected))
                            .child(icon(IconName::PanelRight, 14., theme.secondary))
                            .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("Follow in Sidebar").build(window, cx))
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                let id = tool_id.clone();
                                follow_thread.update(cx, |t, cx| {
                                    t.inspected_subagent = Some(id);
                                    t.run.subagents_version += 1;
                                    cx.notify();
                                });
                                show_panel(crate::state::workspace::Panel::Subagents, cx);
                            }),
                    )
                })
                .when(!report.is_empty() || has_agents, |d| d.child(icon(if open { IconName::ChevronDown } else { IconName::ChevronRight }, 13., theme.tertiary)))
                .on_click(move |_, _, cx| {
                    handle.update(cx, |t, cx| {
                        t.toggle_item(pos);
                        cx.notify();
                    })
                }),
        );
    if !recent.is_empty() {
        let mut list = div().flex().flex_col().gap(px(4.)).pl(px(14.)).pr(px(space::M)).py(px(6.)).border_t_1().border_color(theme.separator).bg(theme.canvas).text_size(px(ts::FOOTNOTE));
        for (p, live, failed) in recent {
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().w(px(18.)).flex().justify_center().child(icon(p.icon, 13., theme.secondary)))
                    .child(div().flex_none().text_color(theme.text).child(p.verb))
                    .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().font_family(MONO).text_size(px(ts::CAPTION)).text_color(theme.secondary).child(p.detail))
                    .when(live, |d| d.child(icon(IconName::LoaderCircle, 12., theme.accent)))
                    .when(failed, |d| d.child(icon(IconName::CircleX, 12., theme.error))),
            );
        }
        card = card.child(list);
    }
    // A workflow's agents by phase: while it works, and open after.
    if let Some(w) = workflow.as_ref().filter(|w| !w.agents.is_empty() && (running || open)) {
        card = card.child(workflow_agents(w, if open { WORKFLOW_ROWS_OPEN } else { WORKFLOW_ROWS_RUNNING }, theme));
    }
    if open && !report.is_empty() {
        let md = markdown::parse(&report);
        card = card.child(div().px(px(space::M)).py(px(space::M)).border_t_1().border_color(theme.separator).bg(theme.canvas).child(markdown_view_in(&md, theme, None, None)));
    }
    card.into_any_element()
}

/// An edit's change as diff lines: what went, then what came (Edit, MultiEdit, Write).
fn diff_of(e: &crate::state::thread::Entry) -> Option<Vec<(char, String)>> {
    let name = e.data.tool_name.as_deref()?;
    if !matches!(name, "Edit" | "MultiEdit" | "Write") {
        return None;
    }
    let input: serde_json::Value = serde_json::from_str(e.data.tool_input.as_deref()?).ok()?;
    let edits: Vec<(Option<String>, Option<String>)> = match name {
        "MultiEdit" => input["edits"]
            .as_array()?
            .iter()
            .map(|x| (x["old_string"].as_str().map(str::to_string), x["new_string"].as_str().map(str::to_string)))
            .collect(),
        "Write" => vec![(None, input["content"].as_str().map(str::to_string))],
        _ => vec![(input["old_string"].as_str().map(str::to_string), input["new_string"].as_str().map(str::to_string))],
    };
    let mut lines = vec![];
    if let Some(path) = input["file_path"].as_str() {
        lines.push(('f', path.to_string()));
    }
    for (i, (old, new)) in edits.into_iter().enumerate() {
        if i > 0 {
            lines.push((' ', "⋯".into()));
        }
        for l in old.unwrap_or_default().lines() {
            lines.push(('-', l.to_string()));
        }
        for l in new.unwrap_or_default().lines() {
            lines.push(('+', l.to_string()));
        }
    }
    if lines.len() > 400 {
        let more = lines.len() - 400;
        lines.truncate(400);
        lines.push((' ', format!("⋯ {more} more lines")));
    }
    Some(lines)
}

/// A change as a unified diff: its file as a header, then each line with its sign in a gutter,
/// removed lines on red, added on green.
fn diff_view(lines: Vec<(char, String)>, theme: &Theme) -> impl IntoElement {
    // Long changes scroll inside the box past 320 pt, as tool output does.
    let key = copy_hash("diff-box", (lines.len(), lines.iter().take(3).map(|(_, t)| t.clone()).collect::<Vec<_>>()));
    let mut column = div()
        .font_family(MONO)
        .text_size(px(ts::CAPTION))
        .line_height(px(16.))
        .bg(theme.code)
        .border_1()
        .border_color(theme.separator)
        .rounded(px(radius::MEDIUM))
        .overflow_hidden();
    let mut body = div().py(px(space::XS));
    for (kind, text) in lines {
        let line = |sign: &'static str, sign_color: Hsla, bg: Option<Hsla>| {
            div()
                .flex()
                .when_some(bg, |d, bg| d.bg(bg))
                .child(div().flex_none().w(px(22.)).pl(px(space::S)).text_color(sign_color).child(sign))
                .child(div().flex_1().min_w_0().pr(px(space::S)).whitespace_normal().text_color(theme.text).child(text.clone()))
        };
        match kind {
            'f' => {
                column = column.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .h(px(26.))
                        .px(px(space::S))
                        .border_b_1()
                        .border_color(theme.separator)
                        .font_family(crate::theme::UI)
                        .text_color(theme.secondary)
                        .child(icon(IconName::File, 12., theme.secondary))
                        .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(text)),
                )
            }
            '-' => body = body.child(line("-", theme.error, Some(theme.error.opacity(0.10)))),
            '+' => body = body.child(line("+", theme.success, Some(theme.success.opacity(0.12)))),
            _ => body = body.child(div().pl(px(22.)).text_color(theme.tertiary).child(text)),
        }
    }
    column.child(capped_box(key, 320., body))
}

fn highlight_style(span: Span, theme: &Theme) -> HighlightStyle {
    match span {
        Span::Bold => HighlightStyle { font_weight: Some(FontWeight::BOLD), ..Default::default() },
        Span::Italic => HighlightStyle { font_style: Some(FontStyle::Italic), ..Default::default() },
        // Inline code: SF Mono (`SelText::rich`) on a quiet fill, in the text's own colour.
        Span::Code => HighlightStyle { background_color: Some(theme.selected), ..Default::default() },
        Span::Link => HighlightStyle { color: Some(theme.accent), ..Default::default() },
        Span::CodeLink => HighlightStyle { background_color: Some(theme.accent_soft), color: Some(theme.accent), ..Default::default() },
        Span::Strike => HighlightStyle {
            strikethrough: Some(StrikethroughStyle { thickness: px(1.), color: None }),
            ..Default::default()
        },
        Span::Keyword => HighlightStyle { color: Some(theme.keyword), ..Default::default() },
        Span::Str => HighlightStyle { color: Some(theme.string), ..Default::default() },
        Span::Number => HighlightStyle { color: Some(theme.number), ..Default::default() },
        Span::Comment => HighlightStyle { color: Some(theme.comment), font_style: Some(FontStyle::Italic), ..Default::default() },
    }
}

/// `localhost`, `127.0.0.1`, `0.0.0.0`, `[::1]`, `*.localhost`: the app Claude is running.
fn is_local(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://").or_else(|| url.strip_prefix("https://")) else { return false };
    let host = if rest.starts_with('[') { rest.split(']').next().map(|h| format!("{h}]")).unwrap_or_default() } else { rest.split([':', '/', '?', '#']).next().unwrap_or("").to_string() };
    let host = host.to_lowercase();
    matches!(host.as_str(), "localhost" | "127.0.0.1" | "0.0.0.0" | "[::1]") || host.ends_with(".localhost")
}

/// Follows a link from a reply: a local web address in the thread's own browser, any other
/// in the default browser; a file in the Files tab, or with ⌘ in its default app.
fn follow(url: &str, ctx: Option<&(SharedString, SharedString)>, window: &Window, cx: &mut App) {
    let is_web = url.contains("://") || url.starts_with("mailto:");
    if is_web {
        // A local address opens in the thread's own browser; with ⌘, in your default one.
        if let (Some((thread, project)), true, false) = (ctx, is_local(url), window.modifiers().platform) {
            crate::browser::Browsers::open_page(thread, Some(project), url, cx);
            return;
        }
    } else if window.modifiers().platform {
        let (path, _) = crate::ui::inspector::split_lines(url);
        let _ = std::process::Command::new("open").arg(path).spawn();
        return;
    }
    crate::ui::inspector::open_link(url, cx);
}

thread_local! {
    /// The next selectable text's place in reading order, counted from its row's (`render_item`).
    static READING_ORDER: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Where a row's selectable texts start in reading order: rows in turn, then within them.
fn start_reading_order(pos: i64) {
    READING_ORDER.with(|o| o.set(((pos + (1 << 40)) as u64) << 16));
}

/// The next place in reading order, and an id for the text there: stable while the row's
/// blocks are, so a selection holds as the row is drawn again.
fn next_reading_order(text: &str) -> (u64, ElementId) {
    let order = READING_ORDER.with(|o| {
        let n = o.get();
        o.set(n + 1);
        n
    });
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.len().hash(&mut hasher);
    order.hash(&mut hasher);
    (order, ElementId::NamedInteger("sel".into(), hasher.finish()))
}

thread_local! {
    /// What Find looks for while it's open, and whether the row being drawn is the one it's on
    /// (set per row by `render_item`). None: no marks, nothing looked for.
    static FIND: std::cell::RefCell<Option<(String, bool)>> = const { std::cell::RefCell::new(None) };
}

/// Find's marks in `text`: every match, orange in the row Find is on, yellow in the others.
fn find_marks(text: &str) -> Vec<(std::ops::Range<usize>, HighlightStyle)> {
    FIND.with(|f| {
        let f = f.borrow();
        let Some((query, current)) = f.as_ref() else { return vec![] };
        let color = if *current { gpui_kit::hsla(30. / 360., 1., 0.5, 0.6) } else { gpui_kit::hsla(52. / 360., 1., 0.5, 0.35) };
        yh_core::find::ranges(text, query).into_iter().map(|r| (r, HighlightStyle { background_color: Some(color), ..Default::default() })).collect()
    })
}

/// Plain text you can select (a tool's output, a notice).
pub fn selectable(text: impl Into<SharedString>, theme: &Theme) -> AnyElement {
    let text: SharedString = text.into();
    let (order, id) = next_reading_order(&text);
    let marks = find_marks(&text);
    let element = SelText::new(id, text.clone(), StyledText::new(text), order, theme.accent.opacity(0.28));
    if marks.is_empty() { element.into_any_element() } else { element.rich(marks, vec![]).into_any_element() }
}

fn styled_text(styled: &Text, theme: &Theme, ctx: Option<&RowContext>) -> AnyElement {
    let text: SharedString = styled.text.clone().into();
    let (order, id) = next_reading_order(&styled.text);
    let mut element = SelText::new(id, text.clone(), StyledText::new(text), order, theme.accent.opacity(0.28));
    let marks = find_marks(&styled.text);
    if !styled.spans.is_empty() || !marks.is_empty() {
        let mut highlights: Vec<(std::ops::Range<usize>, HighlightStyle)> = styled.spans.iter().map(|(r, s)| (r.clone(), highlight_style(*s, theme))).collect();
        highlights.extend(marks);
        highlights.sort_by_key(|(r, _)| r.start);
        let mono = styled.spans.iter().filter(|(_, s)| matches!(s, Span::Code | Span::CodeLink)).map(|(r, _)| r.clone()).collect();
        element = element.rich(highlights, mono);
    }
    if styled.links.is_empty() {
        return element.into_any_element();
    }
    // Web links open in the browser, file links in the Files tab.
    let ranges: Vec<std::ops::Range<usize>> = styled.links.iter().map(|(r, _)| r.clone()).collect();
    let urls: Vec<String> = styled.links.iter().map(|(_, u)| u.clone()).collect();
    let target = ctx.map(|c| (c.thread_id.clone(), c.project_id.clone()));
    element
        .links(ranges, move |ix, window, cx| {
            if let Some(url) = urls.get(ix) {
                follow(url, target.as_ref(), window, cx);
            }
        })
        .into_any_element()
}

/// Markdown outside the transcript (the plan card): its texts numbered from a place of their
/// own, so their ids hold from one drawing to the next.
pub fn markdown_view(md: &markdown::Markdown, theme: &Theme) -> impl IntoElement {
    let kept = READING_ORDER.with(|o| o.replace(1 << 62));
    let view = markdown_view_in(md, theme, None, None);
    READING_ORDER.with(|o| o.set(kept));
    view
}

/// A fence's language as a reader would name it: `py` → Python. Empty: none shown.
fn language_name(lang: &str) -> String {
    let lang = lang.split_whitespace().next().unwrap_or("");
    let known = match lang.to_ascii_lowercase().as_str() {
        "" => "",
        "rs" | "rust" => "Rust",
        "py" | "python" | "python3" => "Python",
        "ts" | "typescript" => "TypeScript",
        "tsx" => "TSX",
        "js" | "javascript" => "JavaScript",
        "jsx" => "JSX",
        "sh" | "bash" | "zsh" | "shell" | "console" => "Shell",
        "swift" => "Swift",
        "go" | "golang" => "Go",
        "json" => "JSON",
        "toml" => "TOML",
        "yaml" | "yml" => "YAML",
        "html" => "HTML",
        "css" => "CSS",
        "sql" => "SQL",
        "md" | "markdown" => "Markdown",
        "diff" | "patch" => "Diff",
        "c" => "C",
        "cpp" | "cxx" => "C++",
        "java" => "Java",
        "kotlin" | "kt" => "Kotlin",
        "ruby" | "rb" => "Ruby",
        "mermaid" => "Mermaid",
        "text" | "txt" | "plain" => "Text",
        _ => return lang.to_string(),
    };
    known.to_string()
}

/// A code block: a header with its language and Copy, then the code in SF Mono.
fn code_block(code: &Text, lang: &str, theme: &Theme, ctx: Option<&RowContext>, n: usize) -> AnyElement {
    let name = language_name(lang);
    let has_header = ctx.is_some() || !name.is_empty();
    let key = match ctx {
        Some(c) => copy_hash("code-scroll", (c.thread_id.as_str(), c.pos, n)),
        None => copy_hash("code-scroll", (n, code.text.len(), code.text.chars().take(160).collect::<String>())),
    };
    let (handle, before) = box_scroll(key);
    let h = handle.clone();
    div()
        .flex()
        .flex_col()
        .bg(theme.code)
        .border_1()
        .border_color(theme.separator)
        .rounded(px(radius::MEDIUM))
        .overflow_hidden()
        .when(has_header, |d| {
            d.child(
                div()
                    .flex()
                    .items_center()
                    .h(px(25.))
                    .pl(px(10.))
                    .pr(px(space::XS))
                    .bg(theme.card)
                    .border_b_1()
                    .border_color(theme.separator)
                    .text_size(px(ts::CAPTION))
                    .text_color(theme.secondary)
                    .child(div().flex_1().min_w_0().font_weight(FontWeight::MEDIUM).child(name))
                    .when_some(ctx, |d, ctx| d.child(copy_button("copy-code", (ctx.thread_id.as_str(), ctx.pos, n, code.text.len()), code.text.clone(), ctx, theme))),
            )
        })
        // Long lines scroll sideways instead of wrapping; a vertical wheel
        // over it still scrolls the transcript (the box takes only the horizontal axis).
        .child(
            div()
                .relative()
                .w_full()
                .child(
                    div()
                        .id(ElementId::NamedInteger("code-scroll".into(), key))
                        .w_full()
                        .flex()
                        .overflow_x_scroll()
                        .restrict_scroll_to_axis()
                        .track_scroll(&handle)
                        .on_scroll(move |e: &gpui_kit::ScrollEvent, window, cx| {
                            let delta = e.delta.pixel_delta(window.line_height());
                            let (was, top) = (before.get(), h.max_offset());
                            let horizontal = delta.x.abs() > delta.y.abs();
                            let inside = horizontal
                                && ((delta.x > px(0.) && was.x < px(0.)) || (delta.x < px(0.) && was.x > -top.x));
                            let now = h.offset();
                            before.set(gpui_kit::point(now.x.clamp(-top.x, px(0.)), now.y));
                            if horizontal && (inside || top.x > px(0.)) {
                                cx.stop_propagation();
                            }
                        })
                        .child(
                            div()
                                .flex_none()
                                .min_w_full()
                                .px(px(10.))
                                .py(px(8.))
                                .whitespace_nowrap()
                                .font_family(MONO)
                                .text_size(px(ts::CODE))
                                .line_height(px(ts::CODE_LINE + 1.))
                                .child(styled_text(code, theme, None)),
                        ),
                )
                .child(
                    gpui_kit::base::Scrollbar::horizontal(&handle)
                        .id(ElementId::NamedInteger("code-scrollbar".into(), key))
                        .mode(crate::platform::scroll_bar_mode()),
                ),
        )
        .into_any_element()
}

/// Markdown blocks; in a row (`ctx`), with links that know the thread, Copy on code and
/// tables, and Mermaid diagrams drawn.
pub fn markdown_view_in(md: &markdown::Markdown, theme: &Theme, ctx: Option<&RowContext>, window: Option<&Window>) -> impl IntoElement {
    let mut column = div().flex().flex_col().gap(px(8.)).w_full();
    for (n, block) in md.blocks.iter().enumerate() {
        column = column.child(block_element(n, block, theme, ctx, window));
    }
    column
}

/// One block of a Markdown file drawn on its own (the Files tab's list draws only those on
/// screen): its texts numbered from `order`, so their ids hold from one drawing to the next.
pub fn markdown_block(n: usize, block: &MdBlock, order: u64, theme: &Theme) -> AnyElement {
    let kept = READING_ORDER.with(|o| o.replace(order + ((n as u64) << 16)));
    let element = block_element(n, block, theme, None, None);
    READING_ORDER.with(|o| o.set(kept));
    element
}

/// The `n`th block of some Markdown.
fn block_element(n: usize, block: &MdBlock, theme: &Theme, ctx: Option<&RowContext>, window: Option<&Window>) -> AnyElement {
    match block {
        MdBlock::Paragraph(s) => div().child(styled_text(s, theme, ctx)).into_any_element(),
        // Sizes from the type scale; the space above sets a heading apart from what's before.
        MdBlock::Heading(level, s) => div()
            .when(n > 0, |d| d.pt(px(if *level <= 2 { space::S } else { space::XS })))
            .text_size(px(match level {
                1 | 2 => ts::TITLE,
                _ => ts::HEADLINE,
            }))
            .line_height(px(if *level <= 2 { 22. } else { ts::BODY_LINE }))
            .font_weight(if *level == 1 { FontWeight::BOLD } else { FontWeight::SEMIBOLD })
            .when(*level >= 4, |d| d.text_color(theme.secondary))
            .child(styled_text(s, theme, ctx))
            .into_any_element(),
        MdBlock::Code { lang, code } if lang.eq_ignore_ascii_case("mermaid") => match (ctx, window) {
            (Some(ctx), Some(window)) => crate::ui::diagram::diagram_block(&code.text, ctx, n, theme, window)
                .unwrap_or_else(|| code_block(code, lang, theme, Some(ctx), n)),
            _ => code_block(code, lang, theme, ctx, n),
        },
        MdBlock::Code { lang, code } => code_block(code, lang, theme, ctx, n),
        MdBlock::List(items) => {
            let mut list = div().flex().flex_col().gap(px(space::XS));
            for (depth, number, s) in items {
                let marker = match number {
                    Some(n) => format!("{n}."),
                    None => ["•", "◦", "▪"][depth % 3].to_string(),
                };
                list = list.child(
                    div()
                        .flex()
                        .pl(px(2. + 20. * *depth as f32))
                        .child(
                            div()
                                .w(px(20.))
                                .pr(px(6.))
                                .flex_none()
                                .flex()
                                .justify_end()
                                .text_color(theme.secondary)
                                .child(marker),
                        )
                        .child(div().flex_1().min_w_0().child(styled_text(s, theme, ctx))),
                );
            }
            list.into_any_element()
        }
        MdBlock::Quote(s) => div()
            .border_l(px(3.))
            .border_color(theme.separator)
            .pl(px(space::M))
            .py(px(2.))
            .text_color(theme.secondary)
            .child(styled_text(s, theme, ctx))
            .into_any_element(),
        MdBlock::Table { header, rows } => {
            let columns = header.len().max(rows.iter().map(|r| r.len()).max().unwrap_or(0));
            // Short columns (Line, #, Severity, Status) get an exact compact width so they never
            // wrap mid-word ("Me/diu/m") AND never steal horizontal space from prose columns;
            // longer columns share the remaining width proportionally.
            let max_chars: Vec<usize> = (0..columns)
                .map(|i| {
                    let head_len = header.get(i).map_or(0, |s| s.text.chars().count());
                    let max_body = rows.iter().filter_map(|r| r.get(i)).map(|s| s.text.chars().count()).max().unwrap_or(0);
                    head_len.max(max_body)
                })
                .collect();
            let has_flex_col = max_chars.iter().any(|&c| c > 10);
            let cell = |i: usize, s: Option<&Text>| {
                let chars = max_chars.get(i).copied().unwrap_or(10);
                let mut c = if has_flex_col && chars <= 10 {
                    let w = (chars as f32 * 7.6 + 18.).clamp(32., 86.);
                    div().flex_none().w(px(w)).px(px(7.)).py(px(5.))
                } else {
                    let weight = (chars.clamp(10, 72) as f32).powf(0.85);
                    div().flex_basis(px(0.)).flex_grow(weight).flex_shrink(1.).min_w_0().px(px(8.)).py(px(5.))
                };
                if let Some(s) = s {
                    c = c.child(styled_text(s, theme, ctx));
                }
                c
            };
            // Rules between rows only, the header on a quiet fill: a Mac list, not a grid.
            let mut table = div()
                .flex()
                .flex_col()
                .border_1()
                .border_color(theme.separator)
                .rounded(px(radius::MEDIUM))
                .overflow_hidden()
                .text_size(px(ts::FOOTNOTE))
                .line_height(px(17.5))
                .child(div().flex().bg(theme.card).font_weight(FontWeight::SEMIBOLD).children((0..columns).map(|i| cell(i, header.get(i)))));
            for row in rows {
                table = table.child(div().flex().border_t_1().border_color(theme.separator).children((0..columns).map(|i| cell(i, row.get(i)))));
            }
            // Copy as tab-separated values, over the header's corner while the pointer is
            // over the table: no room of its own, so nothing moves.
            match ctx {
                Some(ctx) => {
                    let tsv = markdown::table_tsv(header, rows);
                    let key = (ctx.thread_id.as_str(), ctx.pos, n, tsv.len());
                    div()
                        .relative()
                        .group("table")
                        .child(table)
                        .child(
                            div().absolute().top(px(5.)).right(px(5.)).child(
                                copy_button("copy-table", key, tsv.clone(), ctx, theme)
                                    .bg(theme.card)
                                    .when(!just_copied("copy-table", key), |b| b.opacity(0.).group_hover("table", |s| s.opacity(1.))),
                            ),
                        )
                        .into_any_element()
                }
                None => table.into_any_element(),
            }
        }
        MdBlock::Rule => div().my(px(space::XS)).h(px(1.)).bg(theme.separator).into_any_element(),
    }
}

fn summary(entries: &[EntryRef]) -> String {
    let (mut tools, mut thinking) = (0, 0);
    let mut names: HashMap<String, usize> = HashMap::new();
    for e in entries {
        let b = e.borrow();
        if b.data.kind == Kind::Tool {
            tools += 1;
            // By what they do ("Run command ×2"), from the name alone: the input isn't parsed here.
            *names.entry(steps::present(b.data.tool_name.as_deref().unwrap_or("Tool"), &serde_json::Value::Null, None).verb).or_default() += 1;
        } else {
            thinking += 1;
        }
    }
    let mut top: Vec<(String, usize)> = names.into_iter().collect();
    top.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let top: Vec<String> = top.into_iter().take(4).map(|(n, c)| if c > 1 { format!("{n} ×{c}") } else { n }).collect();
    let mut text = if tools > 0 {
        format!("{tools} tool call{}", if tools == 1 { "" } else { "s" })
    } else if thinking > 0 {
        "Thought".to_string()
    } else {
        String::new()
    };
    if !top.is_empty() {
        text.push_str(" — ");
        text.push_str(&top.join(", "));
    }
    text
}

fn work_row(state: &ThreadState, ctx: &RowContext, item: &Item, theme: &Theme) -> AnyElement {
    let pos = item.pos;
    // One step on its own needs no group around it: the step itself, with its own disclosure
    // (a lone plan call folded into a later one keeps its group's line, so it still shows).
    if item.entries.len() == 1 {
        let id = item.entries[0].borrow().data.id.clone();
        if !state.folded_plan_calls.contains(&id) {
            return step(state, ctx, pos, 0, &item.entries[0], theme);
        }
    }
    let last = item.entries.last().unwrap().borrow();
    let live = last.live
        || (last.data.kind == Kind::Tool && last.data.tool_result.is_none() && last.sub.as_ref().is_some_and(|s| s.status == "running"))
        || (last.data.kind == Kind::Tool && last.data.tool_result.is_none() && state.run.running);
    // A foreground command that's taking a while: what it printed last, under the header.
    let job_line = (last.data.kind == Kind::Tool && last.data.tool_result.is_none() && state.run.running).then(|| state.job_lines.get(&last.data.id).cloned()).flatten();
    let latest = if last.data.kind == Kind::Tool {
        let input: serde_json::Value = serde_json::from_str(last.data.tool_input.as_deref().unwrap_or("")).unwrap_or_default();
        let p = steps::present(last.data.tool_name.as_deref().unwrap_or("Tool"), &input, None);
        if p.detail.is_empty() { p.verb } else { format!("{} {}", p.verb, p.detail) }
    } else {
        "Thinking…".to_string()
    };
    drop(last);
    let open = item.open || expand_all();
    let handle = ctx.thread.clone();
    let spoken = speaks().then(|| if live { format!("{}, now: {latest}", summary(&item.entries)) } else { summary(&item.entries) });
    let head = div()
        .id(("work", pos as u64 as usize))
        .when_some(spoken, |d, l| d.role(gpui_kit::Role::Button).aria_label(l).aria_expanded(open))
        .flex()
        .items_center()
        .gap(px(6.))
        .w_full()
        .h(px(23.))
        .px(px(6.))
        .rounded(px(radius::MEDIUM))
        .hover(|s| s.bg(theme.hover))
        .text_size(px(ts::FOOTNOTE))
        .cursor_pointer()
        .child(div().flex_none().w(px(14.)).flex().justify_center().child(icon(if open { IconName::ChevronDown } else { IconName::ChevronRight }, 13., theme.secondary)))
        .child(div().flex_none().font_weight(FontWeight::MEDIUM).child(summary(&item.entries)))
        .when(live, |d| {
            d.child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().font_family(MONO).text_size(px(ts::CAPTION)).text_color(theme.tertiary).child(latest))
        })
        .on_click(move |_, _, cx| {
            handle.update(cx, |t, cx| {
                t.toggle_item(pos);
                cx.notify();
            })
        });
    let mut row = div().flex().flex_col().text_color(theme.secondary).child(head);
    if let (Some(line), false) = (job_line, open) {
        row = row.child(div().pl(px(26.)).pb(px(3.)).overflow_hidden().whitespace_nowrap().text_ellipsis().font_family(MONO).text_size(px(ts::CAPTION)).text_color(theme.tertiary).child(line));
    }
    if open {
        let mut body = div().flex().flex_col().gap(px(2.)).pl(px(space::M)).pt(px(2.)).pb(px(space::XS));
        for (n, e) in item.entries.iter().enumerate() {
            // Thinking Claude Code kept from view says nothing once it's over: a "Thought" line
            // with nothing to open between every step (0.0.16 left them out too).
            let blank = {
                let b = e.borrow();
                b.data.kind == Kind::Thinking && !b.live && b.data.text.trim().is_empty()
            };
            if blank {
                continue;
            }
            body = body.child(step(state, ctx, pos, n, e, theme));
        }
        row = row.child(body);
    }
    row.into_any_element()
}

/// A box's scroll and where it was before the latest wheel event, kept between frames by key.
type BoxScroll = (gpui_kit::ScrollHandle, Rc<std::cell::Cell<gpui_kit::Point<gpui_kit::Pixels>>>);

thread_local! {
    /// The scrolls of boxes that scroll inside a row (a long tool output), by what they show:
    /// rows are drawn anew each frame, their scroll isn't.
    static BOX_SCROLLS: std::cell::RefCell<HashMap<u64, BoxScroll>> = std::cell::RefCell::new(HashMap::new());
}

fn box_scroll(key: u64) -> BoxScroll {
    BOX_SCROLLS.with(|s| {
        let mut s = s.borrow_mut();
        // Kept for the boxes seen lately; the rest start at the top again.
        if s.len() > 400 {
            s.clear();
        }
        s.entry(key).or_insert_with(|| (gpui_kit::ScrollHandle::new(), Rc::new(std::cell::Cell::new(gpui_kit::Point::default())))).clone()
    })
}

/// Each box that can scroll (vertical tool boxes and sideways code blocks): (key, how far
/// scrolled, how far it can go), for `YH_WHEEL`'s report.
pub fn box_offsets() -> Vec<(u64, f32, f32)> {
    BOX_SCROLLS.with(|s| {
        let mut all: Vec<(u64, f32, f32)> = s
            .borrow()
            .iter()
            .filter_map(|(k, (h, _))| {
                let (off, max) = (h.offset(), h.max_offset());
                if max.y > px(0.) {
                    Some((*k, -f32::from(off.y), f32::from(max.y)))
                } else if max.x > px(0.) {
                    Some((*k, -f32::from(off.x), f32::from(max.x)))
                } else {
                    None
                }
            })
            .collect();
        all.sort_by_key(|b| b.0);
        all
    })
}

/// A box capped at `max` tall whose content scrolls inside it. A vertical wheel moves the box
/// while it can go that way, and the transcript once it's at its end: GPUI hands the event to every scroll under the pointer, so the box
/// stops it from reaching the list only when it took it.
fn capped_box(key: u64, max: f32, content: impl IntoElement) -> gpui_kit::Stateful<gpui_kit::Div> {
    let (handle, before) = box_scroll(key);
    let h = handle.clone();
    div()
        .id(ElementId::NamedInteger("capped-box".into(), key))
        .max_h(px(max))
        .overflow_y_scroll()
        .track_scroll(&handle)
        .on_scroll(move |e: &gpui_kit::ScrollEvent, window, cx| {
            let delta = e.delta.pixel_delta(window.line_height());
            let (was, top) = (before.get(), h.max_offset());
            let inside = delta.y.abs() >= delta.x.abs()
                && ((delta.y > px(0.) && was.y < px(0.)) || (delta.y < px(0.) && was.y > -top.y));
            let now = h.offset();
            before.set(gpui_kit::point(now.x, now.y.clamp(-top.y, px(0.))));
            if inside {
                cx.stop_propagation();
            }
        })
        .child(content)
}

/// Monospaced text in a box: a command, a tool's input or output. `tint` colours it (a failure).
/// Past 320 pt it scrolls inside the box.
fn mono_box(text: String, tint: Option<Hsla>, theme: &Theme) -> impl IntoElement {
    // Keyed by its length and start: hashing a long output whole on every frame costs.
    let key = copy_hash("mono-box", (text.len(), text.chars().take(160).collect::<String>()));
    capped_box(
        key,
        320.,
        div().px(px(10.)).py(px(space::S)).child(selectable(text, theme)),
    )
    .font_family(MONO)
    .text_size(px(ts::CAPTION))
    .line_height(px(16.))
    .bg(theme.code)
    .rounded(px(radius::MEDIUM))
    .text_color(tint.unwrap_or(theme.text))
}

/// A screenshot a browser tool took, where the browser kept it.
fn browser_shot(thread_id: &str, tool_use: &str) -> std::path::PathBuf {
    attachments_dir().join(format!("{thread_id}-browser-{tool_use}.jpg"))
}

/// A run of task tool calls, as the plan it leaves: the newest as the whole checklist, earlier
/// ones as a line saying where things stood.
fn plan_step(plan: &yh_core::plan::Plan, latest: bool, theme: &Theme) -> AnyElement {
    use yh_core::plan::Status;
    let done = plan.completed();
    let total = plan.items.len();
    if !latest {
        let mut parts = vec![format!("{done} of {total} done")];
        if let Some(current) = plan.current() {
            parts.push(current.active_form.clone().unwrap_or_else(|| current.subject.clone()));
        }
        return div()
            .flex()
            .items_center()
            .gap(px(space::S))
            .h(px(28.))
            .px(px(6.))
            .text_size(px(ts::FOOTNOTE))
            .child(div().w(px(16.)).flex_none().flex().justify_center().child(sized(list_checks_icon(), 14., theme.secondary)))
            .child(div().flex_none().font_weight(FontWeight::MEDIUM).text_color(theme.text).child("Plan"))
            .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(theme.secondary).child(parts.join(" · ")))
            .into_any_element();
    }
    let heading = match plan.current() {
        Some(current) => current.active_form.clone().unwrap_or_else(|| current.subject.clone()),
        None if plan.is_finished() => "Plan done".into(),
        None => "Plan".into(),
    };
    let mut list = div().flex().flex_col().gap(px(6.)).px(px(space::M)).py(px(10.)).border_t_1().border_color(theme.separator).bg(theme.canvas).text_size(px(ts::BODY));
    for item in &plan.items {
        let mark = match item.status {
            Status::Pending => sized(circle_dashed_icon(), 14., theme.tertiary),
            Status::InProgress => sized(circle_dot_icon(), 14., theme.accent),
            Status::Completed => icon(IconName::CircleCheck, 14., theme.success),
        };
        let text = if item.status == Status::InProgress { item.active_form.clone().unwrap_or_else(|| item.subject.clone()) } else { item.subject.clone() };
        list = list.child(
            div()
                .flex()
                .items_start()
                .gap(px(space::S))
                .child(div().w(px(16.)).pt(px(2.5)).flex_none().flex().justify_center().child(mark))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .when(item.status == Status::InProgress, |d| d.font_weight(FontWeight::MEDIUM).text_color(theme.text))
                        .when(item.status == Status::Pending, |d| d.text_color(theme.text))
                        .when(item.status == Status::Completed, |d| d.text_color(theme.secondary).line_through())
                        .child(text),
                ),
        );
    }
    div()
        .flex()
        .flex_col()
        .rounded(px(radius::LARGE))
        .border_1()
        .border_color(theme.separator)
        .bg(theme.card)
        .overflow_hidden()
        .my(px(2.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(space::S))
                .px(px(space::M))
                .py(px(space::S))
                .text_size(px(ts::FOOTNOTE))
                .child(div().w(px(16.)).flex_none().flex().justify_center().child(if plan.is_finished() {
                    icon(IconName::CircleCheck, 15., theme.success)
                } else {
                    sized(list_checks_icon(), 15., theme.accent)
                }))
                .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().font_weight(FontWeight::SEMIBOLD).text_color(theme.text).child(heading))
                .child(div().flex_none().text_color(theme.secondary).child(format!("{done} of {total}"))),
        )
        .child(list)
        .into_any_element()
}

/// Opens a Read, Write or Edit's file in the Files tab: where the edit went (looked up off the
/// main thread), or where the read started.
pub fn open_target(path: String, line: Option<usize>, written: Option<String>, cx: &mut App) {
    cx.spawn(async move |cx| {
        let line = match (line, written) {
            (Some(line), _) => Some(line),
            (None, Some(text)) => {
                let p = path.clone();
                cx.background_executor().spawn(async move { steps::line_of(&p, &text) }).await
            }
            _ => None,
        };
        let link = match line {
            Some(line) => format!("{path}:{line}"),
            None => path,
        };
        let _ = cx.update(|cx| crate::ui::inspector::open_link(&link, cx));
    })
    .detach();
}

/// The newest `tool` step's file, as its path's link has it: for `YH_OPEN_STEP_FILE`.
pub fn step_file_target(state: &ThreadState, tool: &str) -> Option<(String, Option<usize>, Option<String>)> {
    let root = state.linker.as_ref()?.root.clone();
    state.items.iter().rev().flat_map(|i| i.entries.iter().rev()).find_map(|e| {
        let b = e.borrow();
        if b.data.tool_name.as_deref() != Some(tool) {
            return None;
        }
        let input: serde_json::Value = serde_json::from_str(b.data.tool_input.as_deref().unwrap_or("")).ok()?;
        steps::file_target(tool, &input, &root)
    })
}

fn step(state: &ThreadState, ctx: &RowContext, pos: i64, n: usize, e: &EntryRef, theme: &Theme) -> AnyElement {
    let b = e.borrow();
    if b.data.kind != Kind::Tool {
        drop(b);
        return thinking_step(&ctx.thread, pos, n, e, theme);
    }
    let id = b.data.id.clone();
    // A run of task tool calls shows once, as its plan, at its last call.
    if state.folded_plan_calls.contains(&id) {
        return div().into_any_element();
    }
    if let Some(plan) = state.plan_steps.get(&id) {
        // A plan with nothing in it yet (the first TaskCreate before its result): nothing to show.
        if plan.items.is_empty() {
            return div().into_any_element();
        }
        return plan_step(plan, state.latest_plan_step.as_deref() == Some(id.as_str()), theme);
    }
    let name = b.data.tool_name.clone().unwrap_or_else(|| "Tool".into());
    let input: serde_json::Value = serde_json::from_str(b.data.tool_input.as_deref().unwrap_or("")).unwrap_or_default();
    let done = b.data.tool_result.is_some();
    // Still going: the turn's still on, and its result hasn't come.
    let running = !done && (b.live || state.run.running);
    let failed = done && b.data.is_error;
    let p = steps::present(&name, &input, b.data.tool_result.as_deref());
    let target = ctx.root.as_deref().and_then(|root| steps::file_target(&name, &input, root));
    let open = b.open || expand_all();
    let is_browser = name.starts_with(steps::BROWSER_PREFIX);
    let shot = (name == format!("{}screenshot", steps::BROWSER_PREFIX) && done && !failed).then(|| browser_shot(&ctx.thread_id, &id)).filter(|p| p.exists());
    // A foreground command that's taking a while: what it printed last.
    let last_line = (running && !open).then(|| state.job_lines.get(&id).cloned()).flatten().filter(|l| !l.is_empty());
    // A job it started (a command in the background, one taking a while): how long it's run or
    // how it ended, in the header; open, what it printed.
    let job = state.run.jobs.for_tool(&id).map(|j| {
        let (label, failed) = j.status_label();
        (label, failed, j.status == crate::state::jobs::JobStatus::Running, j.background, j.output_file.is_some())
    });
    let job_output = job.as_ref().filter(|j| j.2 || j.3).map(|j| match state.job_outputs.get(&id) {
        Some(text) => text.clone(),
        None if j.4 => "…".to_string(),
        None => "Its output shows once it reports".to_string(),
    });
    let handle = ctx.thread.clone();
    let entry = e.clone();
    let detail_base = || {
        div()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .font_family(MONO)
            .text_size(px(ts::CAPTION))
            .text_color(theme.secondary)
    };
    let detail: AnyElement = match target {
        Some((path, line, written)) if !p.detail.is_empty() => detail_base()
            .id(id_of("step-path", (&id, n)))
            .cursor_pointer()
            .hover(|s| s.text_color(theme.accent))
            .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("Show in Files").build(window, cx))
            .child(p.detail.clone())
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                open_target(path.clone(), line, written.clone(), cx);
            })
            .into_any_element(),
        _ => detail_base().child(p.detail.clone()).into_any_element(),
    };
    // Closed: one quiet line (an icon, what it did, on what), a fill under the pointer. Open:
    // the same line heading a card with what went in and what came back.
    // A step by its verb and target: "Read …/ui/rows.rs, failed".
    let spoken = speaks().then(|| {
        let mut l = if p.detail.is_empty() { p.verb.clone() } else { format!("{} {}", p.verb, p.detail) };
        if let Some((label, _, _, _, _)) = &job {
            l.push_str(&format!(", {label}"));
        } else if running {
            l.push_str(", running");
        } else if failed {
            l.push_str(", failed");
        }
        l
    });
    let head = div()
        .id(("step", ((pos as u64) << 20 | n as u64) as usize))
        .when_some(spoken, |d, l| d.role(gpui_kit::Role::Button).aria_label(l).aria_expanded(open))
        .flex()
        .items_center()
        .gap(px(6.))
        .w_full()
        .h(px(23.))
        .px(px(6.))
        .rounded(px(radius::MEDIUM))
        .when(!open, |d| d.hover(|s| s.bg(theme.hover)))
        .text_size(px(ts::FOOTNOTE))
        .cursor_pointer()
        .child(div().w(px(16.)).flex_none().flex().justify_center().child(icon(p.icon, 14., if failed { theme.error } else { theme.secondary })))
        .child(div().flex_none().font_weight(FontWeight::MEDIUM).text_color(if failed { theme.error } else { theme.text }).child(p.verb.clone()))
        .child(detail)
        .when_some(job.clone(), |d, (label, job_failed, job_running, _, _)| {
            d.child(div().flex_none().text_color(if job_failed { theme.error } else { theme.secondary }).child(label))
                .when(job_running, |d| d.child(icon(IconName::LoaderCircle, 13., theme.accent)))
        })
        .when(job.is_none() && running, |d| d.child(icon(IconName::LoaderCircle, 13., theme.accent)))
        .when(job.is_none() && failed, |d| d.child(icon(IconName::CircleX, 13., theme.error)))
        .child(icon(if open { IconName::ChevronDown } else { IconName::ChevronRight }, 12., theme.tertiary))
        .on_click(move |_, _, cx| {
            let entry = entry.clone();
            handle.update(cx, |t, cx| {
                t.toggle_step(pos, &entry);
                cx.notify();
            })
        });
    let mut column = div().flex().flex_col().child(head);
    if let Some(line) = last_line {
        column = column.child(
            div()
                .pl(px(30.))
                .pr(px(10.))
                .pb(px(space::XS))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .font_family(MONO)
                .text_size(px(ts::CAPTION))
                .text_color(theme.tertiary)
                .child(line),
        );
    }
    if let (Some(shot), false) = (&shot, open) {
        // Sized from the file's header, not the decoded picture: the list measures a row once, and
        // a picture still loading then would draw over the rows below.
        let (w, h) = fitted(&shot.to_string_lossy(), 260., 160.);
        column = column.child(
            div().pl(px(30.)).pb(px(space::S)).child(
                gpui_kit::img(shot.clone()).w(px(w)).h(px(h)).object_fit(gpui_kit::ObjectFit::Contain).rounded(px(radius::MEDIUM)).border_1().border_color(theme.separator),
            ),
        );
    }
    if open {
        let mut details = div().flex().flex_col().gap(px(space::S)).px(px(10.)).pt(px(space::XS)).pb(px(10.));
        details = match diff_of(&b) {
            Some(lines) => details.child(diff_view(lines, theme)),
            None if name == "Bash" && input["command"].is_string() => details.child(mono_box(format!("$ {}", input["command"].as_str().unwrap_or("")), None, theme)),
            // A Read of a whole file: its header already says which.
            None if name == "Read" && input.as_object().is_some_and(|o| o.keys().all(|k| k == "file_path")) => details,
            None if name == "AskUserQuestion" && steps::questions_text(&input).is_some() => {
                details.child(div().px(px(space::XS)).text_size(px(ts::BODY)).whitespace_normal().child(steps::questions_text(&input).unwrap_or_default()))
            }
            None => match b.data.tool_input.as_deref() {
                Some(raw) if !raw.is_empty() && raw != "{}" => details.child(mono_box(steps::pretty_json(raw), None, theme)),
                _ => details,
            },
        };
        if let Some(output) = job_output {
            // A background command's result only says it started: what it prints instead.
            details = details.child(mono_box(output, None, theme));
        } else if let Some(result) = b.data.tool_result.as_ref().filter(|r| !r.is_empty()) {
            let more = b.data.result_len.saturating_sub(result.len());
            // Claude Code wraps a refused or failed call's reason in a tag of its own.
            let result = if failed { steps::unwrap_error(result) } else { result.as_str() };
            let text = if more > 0 { format!("{result}\n… {more} more characters") } else { result.to_string() };
            details = details.child(mono_box(text, failed.then_some(theme.error), theme));
        }
        if let Some(shot) = shot {
            let (w, h) = fitted(&shot.to_string_lossy(), 640., 480.);
            details = details.child(
                gpui_kit::img(shot).w(px(w)).h(px(h)).max_w_full().object_fit(gpui_kit::ObjectFit::Contain).rounded(px(radius::MEDIUM)).border_1().border_color(theme.separator),
            );
        }
        if is_browser {
            details = details.child(
                div().flex().child(
                    div()
                        .id(id_of("show-browser", (&id, n)))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .h(px(26.))
                        .px(px(10.))
                        .rounded(px(radius::MEDIUM))
                        .border_1()
                        .border_color(theme.separator)
                        .bg(theme.canvas)
                        .text_size(px(ts::FOOTNOTE))
                        .text_color(theme.text)
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.hover))
                        .child(icon(IconName::Globe, 13., theme.secondary))
                        .child("Show Browser")
                        .on_click(|_, _, cx| show_panel(crate::state::workspace::Panel::Browser, cx)),
                ),
            );
        }
        column = column
            .rounded(px(radius::LARGE))
            .border_1()
            .border_color(if failed { theme.error.opacity(0.45) } else { theme.separator })
            .bg(theme.canvas)
            .overflow_hidden()
            .my(px(2.))
            .child(details);
    }
    column.into_any_element()
}

/// Claude thinking: "Thought", its first line, its text when opened.
fn thinking_step(thread: &Entity<ThreadState>, pos: i64, n: usize, e: &EntryRef, theme: &Theme) -> AnyElement {
    let b = e.borrow();
    let gist: String = b.data.text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").chars().take(160).collect();
    let live = b.live;
    // Thinking kept from view (redacted): only the line, nothing to open.
    let empty = b.data.text.trim().is_empty();
    let open = (b.open || expand_all()) && !empty;
    drop(b);
    let handle = thread.clone();
    let entry = e.clone();
    let spoken = speaks().then(|| format!("{}{}", if live { "Thinking" } else { "Thought" }, if gist.is_empty() { String::new() } else { format!(": {gist}") }));
    let head = div()
        .id(("step", ((pos as u64) << 20 | n as u64) as usize))
        .when_some(spoken, |d, l| d.role(gpui_kit::Role::Button).aria_label(l).when(!empty, |d| d.aria_expanded(open)))
        .flex()
        .items_center()
        .gap(px(6.))
        .w_full()
        .h(px(23.))
        .px(px(6.))
        .rounded(px(radius::MEDIUM))
        .hover(|s| s.bg(theme.hover))
        .text_size(px(ts::FOOTNOTE))
        .text_color(theme.secondary)
        .cursor_pointer()
        .child(div().w(px(16.)).flex_none().flex().justify_center().child(sized(crate::ui::icons::brain(), 14., theme.secondary)))
        .child(div().flex_none().font_weight(FontWeight::MEDIUM).child(if live { "Thinking…" } else { "Thought" }))
        .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(theme.tertiary).when(!open, |d| d.child(gist)))
        .when(!empty, |d| d.child(icon(if open { IconName::ChevronDown } else { IconName::ChevronRight }, 12., theme.tertiary)))
        .on_click(move |_, _, cx| {
            let entry = entry.clone();
            handle.update(cx, |t, cx| {
                t.toggle_step(pos, &entry);
                cx.notify();
            })
        });
    let mut column = div().flex().flex_col().child(head);
    if open {
        let md = markdown_of(e, None);
        column = column.child(
            div()
                .ml(px(13.))
                .pl(px(17.))
                .pr(px(10.))
                .py(px(space::XS))
                .border_l_1()
                .border_color(theme.separator)
                .text_size(px(ts::FOOTNOTE))
                .line_height(px(18.))
                .text_color(theme.secondary)
                .child(markdown_view_in(&md, theme, None, None)),
        );
    }
    column.into_any_element()
}

/// `YH_PREVIEW_MEDIA=1` (test runs): opens the selected thread's last pictures and videos
/// (shown by Claude, or sent with a message) in Quick Look, as clicking one does, prints PASS
/// when the panel took them, and closes it. It shows on the screen, briefly.
pub fn preview_probe(ws: &Entity<crate::state::workspace::Workspace>, cx: &mut App) {
    let Some(thread) = ws.read(cx).selected_thread() else { return eprintln!("PREVIEW FAIL: no thread") };
    let t = thread.read(cx);
    let mut files: Vec<String> = vec![];
    for item in t.items.iter().rev() {
        let b = item.entries[0].borrow();
        files = match item.ty {
            ItemType::Media => {
                let input: serde_json::Value = serde_json::from_str(b.data.tool_input.as_deref().unwrap_or("{}")).unwrap_or_default();
                media_paths(&input)
                    .iter()
                    .enumerate()
                    .map(|(n, p)| attachments_dir().join(media_name(t.id(), &b.data.id, n, p)).to_string_lossy().into_owned())
                    .filter(|p| std::path::Path::new(p).exists())
                    .collect()
            }
            ItemType::User => b.data.attachments.iter().filter(|n| media_kind(n).is_some()).map(|n| attachments_dir().join(n).to_string_lossy().into_owned()).collect(),
            _ => continue,
        };
        if !files.is_empty() {
            break;
        }
    }
    eprintln!("PREVIEW files: {files:?}");
    crate::platform::quick_look(files, 0);
    cx.spawn(async move |cx| {
        cx.background_executor().timer(std::time::Duration::from_millis(1500)).await;
        let _ = cx.update(|_| eprintln!("PREVIEW {}", if crate::platform::quick_look_visible(true) { "PASS" } else { "FAIL" }));
    })
    .detach();
}

#[cfg(all(test, feature = "snapshots"))]
mod tests {
    use super::*;
    use gpui::{point, size, ScrollDelta, ScrollEvent, TestAppContext, TouchPhase};

    #[gpui::test]
    fn code_block_scrolls_horizontally_in_transcript_list(cx: &mut TestAppContext) {
        BOX_SCROLLS.with(|s| s.borrow_mut().clear());
        let list_state = gpui::ListState::new(3, gpui::ListAlignment::Top, px(200.));
        let long_line = "let very_long_identifier_for_horizontal_scrolling = ".to_string() + &"x".repeat(200) + ";";
        let md = Rc::new(markdown::parse(&format!("```rust\n{long_line}\n```\n")));

        struct View {
            list: gpui::ListState,
            md: Rc<markdown::Markdown>,
        }
        impl gpui::Render for View {
            fn render(&mut self, _window: &mut Window, _cx: &mut gpui::Context<Self>) -> impl IntoElement {
                let theme = Theme::for_appearance(gpui::WindowAppearance::Light);
                let md = self.md.clone();
                gpui::list(self.list.clone(), move |ix, _window, _cx| {
                    if ix == 0 {
                        div()
                            .w_full()
                            .flex()
                            .justify_center()
                            .px(px(28.))
                            .child(div().w_full().max_w(px(300.)).child(markdown_view(&md, &theme)))
                            .into_any_element()
                    } else {
                        div().w_full().h(px(300.)).into_any_element()
                    }
                })
                .size_full()
            }
        }

        let window = cx.add_window({
            let list = list_state.clone();
            move |_, _| View { list, md }
        });
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        cx.simulate_resize(size(px(400.), px(200.)));
        cx.run_until_parked();
        cx.update(|window, cx| {
            _ = window.draw(cx);
        });

        let initial = box_offsets();
        assert_eq!(initial.len(), 1, "code block should be horizontally scrollable: {initial:?}");
        assert_eq!(initial[0].1, 0., "code block should start at x=0");
        assert!(initial[0].2 > 500., "code block max_offset.x should reflect long line: {initial:?}");

        // Swipe horizontally (with slight vertical trackpad noise) over the code area.
        cx.simulate_event(ScrollEvent {
            position: point(px(200.), px(50.)),
            delta: ScrollDelta::Pixels(point(px(-80.), px(-2.))),
            touch_phase: TouchPhase::Started,
            ..Default::default()
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            _ = window.draw(cx);
        });
        let after_h = box_offsets();
        assert!(after_h[0].1 >= 79., "expected horizontal scroll >= 79px, got {after_h:?}");
        assert_eq!(
            list_state.logical_scroll_top().offset_in_item,
            px(0.),
            "horizontal swipe over code block should not scroll the transcript vertically"
        );

        // Shift+mouse-wheel (line-based horizontal scroll on macOS) also scrolls horizontally.
        cx.simulate_event(ScrollEvent {
            position: point(px(200.), px(50.)),
            delta: ScrollDelta::Lines(point(-3., 0.)),
            touch_phase: TouchPhase::Moved,
            ..Default::default()
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            _ = window.draw(cx);
        });
        let after_lines = box_offsets();
        assert!(after_lines[0].1 > after_h[0].1, "expected line-based horizontal scroll to advance: before={after_h:?} after={after_lines:?}");

        // A vertical scroll over the code block should scroll the transcript, not the code block.
        cx.simulate_event(ScrollEvent {
            position: point(px(200.), px(50.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(-40.))),
            touch_phase: TouchPhase::Started,
            ..Default::default()
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            _ = window.draw(cx);
        });
        let after_v = box_offsets();
        assert_eq!(after_v[0].1, after_lines[0].1, "vertical scroll should not move code block horizontally");
        assert!(
            list_state.logical_scroll_top().offset_in_item > px(0.),
            "vertical scroll over code block should scroll the transcript"
        );
    }
}
