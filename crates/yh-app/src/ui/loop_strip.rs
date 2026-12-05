//! Above the composer while the open thread runs a `/loop`: "Loop · next run in 7:42", how
//! often and why, and Stop. It says the thread is alive and waiting for its next tick, not
//! done. A view of its own: its clock ticks once a second only while a loop is shown, and
//! redraws this line alone.

use crate::state::thread::ThreadState;
use crate::state::workspace::Workspace;
use crate::theme::{radius, space, text as ts, Theme};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::Sizable;
use gpui_kit::{div, prelude::*, px, Context, Entity, FontWeight, Subscription, Task, Window};
use std::time::Duration;

pub struct LoopStrip {
    workspace: Entity<Workspace>,
    thread: Option<Entity<ThreadState>>,
    /// Whether the thread had a loop when last looked at: anything else it does is ignored.
    shown: Option<yh_core::wake::Loop>,
    ticker: Option<Task<()>>,
    _observe: Option<Subscription>,
}

/// "next run in 7:42", "running now": where the loop stands at `now`.
pub fn next_words(l: &yh_core::wake::Loop, running: bool, now: f64) -> String {
    match l.next_run(now) {
        _ if running => "running now".into(),
        Some(at) => format!("next run in {}", yh_core::clock::elapsed(at - now)),
        None => "waiting".into(),
    }
}

impl LoopStrip {
    pub fn new(workspace: Entity<Workspace>) -> Self {
        LoopStrip { workspace, thread: None, shown: None, ticker: None, _observe: None }
    }

    /// The open thread's loop from now on.
    pub fn switch_to(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(thread) = self.workspace.read(cx).thread(id) else { return };
        if self.thread.as_ref().is_some_and(|t| t == &thread) {
            return;
        }
        self.shown = thread.read(cx).run.wake_loop.clone();
        self._observe = Some(cx.observe(&thread, |this, thread, cx| {
            let now = thread.read(cx).run.wake_loop.clone();
            if now != this.shown {
                this.shown = now;
                this.follow(cx);
                cx.notify();
            }
        }));
        self.thread = Some(thread);
        self.follow(cx);
        cx.notify();
    }

    /// Ticks while there's a loop to count down to, and stops when there's none.
    fn follow(&mut self, cx: &mut Context<Self>) {
        if self.shown.is_none() {
            self.ticker = None;
            return;
        }
        if self.ticker.is_some() {
            return;
        }
        self.ticker = Some(cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let alive = this.update(cx, |_, cx| cx.notify()).is_ok();
            if !alive {
                break;
            }
        }));
    }
}

impl Render for LoopStrip {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (Some(thread), Some(l)) = (self.thread.clone(), self.shown.clone()) else { return div() };
        let theme = Theme::get(cx);
        let running = thread.read(cx).run.running;
        let now = yh_core::library::now_ms() / 1000.0;
        let detail = l.detail();
        let ws = self.workspace.clone();
        let strip = div()
            .id("loop-strip")
            .w_full()
            .max_w(px(780.))
            .mb(px(4.))
            .px(px(10.))
            .py(px(4.))
            .rounded(px(radius::LARGE))
            .bg(theme.card)
            .border_1()
            .border_color(theme.separator)
            .text_size(px(ts::FOOTNOTE))
            .flex()
            .items_center()
            .gap(px(space::S))
            .child(crate::ui::icons::repeat().size(px(12.)).text_color(theme.accent))
            .child(div().flex_none().font_weight(FontWeight::MEDIUM).child("Loop"))
            .child(div().flex_none().text_color(theme.secondary).child(format!("· {}", next_words(&l, running, now))))
            .child(div().flex_1().min_w_0().truncate().text_color(theme.tertiary).when(!detail.is_empty(), |d| d.child(format!("· {detail}"))))
            .child(
                Button::new("loop-stop")
                    .ghost()
                    .xsmall()
                    .label("Stop")
                    .tooltip("End the loop: Claude stops, anything it left running too; your next message resumes the session")
                    .on_click(move |_, _, cx| ws.update(cx, |ws, cx| ws.stop_loop(&thread, cx))),
            );
        div().w_full().flex().justify_center().px(px(space::L)).child(strip)
    }
}
