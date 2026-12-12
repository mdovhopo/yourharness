//! What ⌘Z and Edit → Undo undo. One fixed rule, by where the keyboard is:
//!
//! - In a text field: that field's own undo, only. Spotlight, a sidebar rename, the PRs filter,
//!   Find, sheets and overlays never reach past their field, so nothing behind them changes.
//! - The one exception is the main composer once it has nothing left to undo (`can_undo` false):
//!   then the last thread action (a pin, settle, delete…), so "pin with the hover button, then
//!   ⌘Z" works while the composer has the keyboard. Typed, pinned, typed again: ⌘Z undoes the
//!   second typing, then the first, then the pin.
//! - Outside fields: the last thread action.
//! - While a sheet or overlay is up (Spotlight, Resume, `/mcp`, a dialog), never the thread
//!   action: it would change what's behind it. Sheets take the keyboard as they open anyway.
//!
//! Redo (⇧⌘Z) is the field's alone; thread actions have no redo.

/// Where the keyboard is, as Undo sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UndoFocus {
    /// The thread's composer.
    Composer,
    /// Any other text field.
    OtherField,
    /// Not in a text field.
    Outside,
}

/// What Undo undoes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UndoTarget {
    /// The focused field's own last step (which may be nothing).
    Field,
    /// The last thread action.
    Thread,
    Nothing,
}

/// `field_can_undo`: whether the focused field's own Undo would change its text;
/// `thread_can_undo`: whether there's a thread action to undo; `overlay_up`: whether a sheet or
/// overlay is over the window.
pub fn undo_target(focus: UndoFocus, field_can_undo: bool, thread_can_undo: bool, overlay_up: bool) -> UndoTarget {
    match focus {
        UndoFocus::OtherField => UndoTarget::Field,
        UndoFocus::Composer if field_can_undo => UndoTarget::Field,
        UndoFocus::Composer | UndoFocus::Outside if thread_can_undo && !overlay_up => UndoTarget::Thread,
        UndoFocus::Composer | UndoFocus::Outside => UndoTarget::Nothing,
    }
}

#[cfg(test)]
mod tests {
    use super::UndoFocus::*;
    use super::UndoTarget::*;
    use super::*;

    #[test]
    fn the_composer_undoes_its_own_edits_first_then_the_thread_action() {
        // "a", pin, "b", then ⌘Z three times: the composer's two steps, then the pin.
        assert_eq!(undo_target(Composer, true, true, false), Field); // "b"
        assert_eq!(undo_target(Composer, true, true, false), Field); // "a"
        assert_eq!(undo_target(Composer, false, true, false), Thread); // the pin
        assert_eq!(undo_target(Composer, false, false, false), Nothing);
        // Pin with the hover button, ⌘Z with an empty composer: the pin.
        assert_eq!(undo_target(Composer, false, true, false), Thread);
        // Typing with no thread action: the typing.
        assert_eq!(undo_target(Composer, true, false, false), Field);
    }

    #[test]
    fn other_fields_never_reach_past_themselves() {
        // Spotlight, a sidebar rename, the PRs filter, Find, a sheet: their own undo, even
        // with nothing to undo, so a settle behind them stays settled.
        assert_eq!(undo_target(OtherField, false, true, false), Field);
        assert_eq!(undo_target(OtherField, true, true, false), Field);
        assert_eq!(undo_target(OtherField, false, false, false), Field);
    }

    #[test]
    fn outside_fields_undo_the_thread_action() {
        assert_eq!(undo_target(Outside, false, true, false), Thread);
        assert_eq!(undo_target(Outside, false, false, false), Nothing);
    }

    #[test]
    fn nothing_behind_a_sheet_is_undone() {
        // `/mcp` (or any sheet) up and the keyboard still in the composer, or on the sheet:
        // the pin behind it stays.
        assert_eq!(undo_target(Composer, false, true, true), Nothing);
        assert_eq!(undo_target(Outside, false, true, true), Nothing);
        // The composer's own text is still its own.
        assert_eq!(undo_target(Composer, true, true, true), Field);
        assert_eq!(undo_target(OtherField, false, true, true), Field);
    }
}
