//! What ⌘Z and Edit → Undo undo: the focused field's last edit or the app's last thread action
//! (a pin, settle, delete…), whichever came last. One rule wherever the keyboard is: outside a
//! field only the thread action is there to undo.
//!
//! A field's edits are what changed its text (its `Change` event: typing, a paste, a cut, text
//! put in as a paste is), never keys that only move the caret or the keyboard, and never
//! `set_value`, which isn't undoable.

use gpui_kit::component::input::{EditorState, InputEvent, InputState, TextareaState};
use gpui_kit::{App, EventEmitter, Focusable, Window};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Instant;

/// What Undo undoes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UndoTarget {
    /// The focused field's own last step.
    Field,
    /// The last thread action.
    Thread,
    Nothing,
}

/// The focused field, as Undo weighs it.
#[derive(Clone, Copy, Debug)]
pub struct FieldUndo {
    /// Whether its own Undo would change its text.
    pub can_undo: bool,
    /// When its text last changed.
    pub edited_at: Option<Instant>,
}

/// The most recent of the field's edit (while it has one to undo) and the thread action
/// (`thread_at`, when there's one to undo).
pub fn undo_target(field: Option<FieldUndo>, thread_at: Option<Instant>) -> UndoTarget {
    match (field, thread_at) {
        (Some(f), Some(t)) if f.can_undo && f.edited_at.is_some_and(|e| e > t) => UndoTarget::Field,
        (_, Some(_)) => UndoTarget::Thread,
        (Some(f), None) if f.can_undo => UndoTarget::Field,
        _ => UndoTarget::Nothing,
    }
}

struct Field {
    /// Whether it has the keyboard; None once it's gone.
    focused: Box<dyn Fn(&Window, &App) -> Option<bool>>,
    can_undo: Box<dyn Fn(&App) -> bool>,
    alive: Box<dyn Fn() -> bool>,
    edited_at: Rc<Cell<Option<Instant>>>,
}

thread_local! {
    static FIELDS: RefCell<Vec<Field>> = const { RefCell::new(Vec::new()) };
}

/// Every text field made from now on has its edits noted. Called once, before any window.
pub fn track_fields(cx: &mut App) {
    track::<InputState>(cx, InputState::can_undo);
    track::<TextareaState>(cx, TextareaState::can_undo);
    track::<EditorState>(cx, EditorState::can_undo);
}

fn track<T: 'static + Focusable + EventEmitter<InputEvent>>(cx: &mut App, can_undo: fn(&T) -> bool) {
    cx.observe_new::<T>(move |_, _, cx| {
        let edited_at = Rc::new(Cell::new(None));
        let stamp = edited_at.clone();
        cx.subscribe_self(move |_, e: &InputEvent, _| {
            if matches!(e, InputEvent::Change) {
                stamp.set(Some(Instant::now()));
            }
        })
        .detach();
        let (w1, w2, w3) = (cx.entity().downgrade(), cx.entity().downgrade(), cx.entity().downgrade());
        let field = Field {
            focused: Box::new(move |window, cx| w1.upgrade().map(|e| e.read(cx).focus_handle(cx).is_focused(window))),
            can_undo: Box::new(move |cx| w2.upgrade().is_some_and(|e| can_undo(e.read(cx)))),
            alive: Box::new(move || w3.upgrade().is_some()),
            edited_at,
        };
        FIELDS.with(|fields| {
            let mut fields = fields.borrow_mut();
            fields.retain(|f| (f.alive)());
            fields.push(field);
        });
    })
    .detach();
}

/// The field with the keyboard, if it's in one.
pub fn focused_field(window: &Window, cx: &App) -> Option<FieldUndo> {
    FIELDS.with(|fields| {
        fields
            .borrow()
            .iter()
            .find(|f| (f.focused)(window, cx) == Some(true))
            .map(|f| FieldUndo { can_undo: (f.can_undo)(cx), edited_at: f.edited_at.get() })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn field(can_undo: bool, edited_at: Option<Instant>) -> Option<FieldUndo> {
        Some(FieldUndo { can_undo, edited_at })
    }

    #[test]
    fn the_most_recent_of_the_fields_edit_and_the_thread_action_goes_first() {
        let t0 = Instant::now();
        let (before, pin, after) = (t0, t0 + Duration::from_secs(1), t0 + Duration::from_secs(2));
        // Pin, ↓ (no edit), ⌘Z in an empty composer: the pin.
        assert_eq!(undo_target(field(false, None), Some(pin)), UndoTarget::Thread);
        // Pin, ⌘V (an edit), ⌘Z: the paste; once the field has nothing left, the pin.
        assert_eq!(undo_target(field(true, Some(after)), Some(pin)), UndoTarget::Field);
        assert_eq!(undo_target(field(false, Some(after)), Some(pin)), UndoTarget::Thread);
        // Typed, then pinned: the pin first, then the typing.
        assert_eq!(undo_target(field(true, Some(before)), Some(pin)), UndoTarget::Thread);
        assert_eq!(undo_target(field(true, Some(before)), None), UndoTarget::Field);
        // Text put in the composer (Ask About It, the browser's) after the pin: that text.
        assert_eq!(undo_target(field(true, Some(after)), Some(pin)), UndoTarget::Field);
        // A field that can undo but never changed since this run noted it: the thread action.
        assert_eq!(undo_target(field(true, None), Some(pin)), UndoTarget::Thread);
        // Outside a field (Edit → Undo with the PRs list focused, say): the thread action.
        assert_eq!(undo_target(None, Some(pin)), UndoTarget::Thread);
        assert_eq!(undo_target(None, None), UndoTarget::Nothing);
        assert_eq!(undo_target(field(false, Some(after)), None), UndoTarget::Nothing);
    }
}
