//! Stops hidden terminals from repainting themselves on every line of output.
//!
//! Found in the Electron app: xterm 6.0.0 refreshes the selection on every
//! scroll, selection or not, and that refresh reached the renderer through
//! RenderService.handleSelectionChanged, which repainted every row without
//! checking `_isPaused`, the flag xterm sets for a terminal that is off screen.
//! A background tab is `display: none`, so its DOM renderer also measured every
//! glyph as 0px wide, never cached the result, and forced a layout per glyph.
//! Measured: twelve background panes printing a log stalled the UI by 60 to
//! 150ms at a time, and 63% of all renderer time went to that measuring, for
//! rows nobody could see.
//!
//! The rule, kept here without any terminal library: while paused (hidden),
//! a selection update is kept instead of drawn, and replayed the moment the
//! terminal is un-paused (shown again). Only the newest one is kept, since only
//! the current selection matters. Nothing is lost: the terminal already queues
//! a full repaint for that moment.
//!
//! The TypeScript version patched xterm internals and checked every piece
//! first, leaving an unrecognised xterm untouched. Here the renderer owns the
//! guard and asks it, so there is nothing to recognise: a renderer that does
//! not use it simply draws every update, as stock xterm did.

/// Holds a hidden terminal's selection redraws until it is shown.
///
/// `T` is whatever the renderer's selection update carries (in xterm: start,
/// end, column-select mode).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PausedRedrawGuard<T> {
    paused: bool,
    pending: Option<T>,
}

impl<T> PausedRedrawGuard<T> {
    pub fn new(paused: bool) -> Self {
        Self { paused, pending: None }
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Whether an update is waiting to be replayed.
    pub fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// A selection change. Returns it back when it should be drawn now, or None
    /// when it was held because the terminal is hidden.
    pub fn selection_changed(&mut self, update: T) -> Option<T> {
        if self.paused {
            self.pending = Some(update); // newest wins: only the current selection matters
            return None;
        }
        self.pending = None;
        Some(update)
    }

    /// The terminal was hidden or shown (in xterm: its intersection changed,
    /// which is what sets the paused flag). Returns the held update to draw now
    /// when it has just become visible, once: showing it again replays nothing.
    pub fn set_paused(&mut self, paused: bool) -> Option<T> {
        self.paused = paused;
        if self.paused { None } else { self.pending.take() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Sel = (i32, i32, bool);

    /// Plays a sequence through the guard like the renderer would, collecting
    /// what actually got drawn.
    struct Fake {
        guard: PausedRedrawGuard<Sel>,
        drawn: Vec<Sel>,
    }

    impl Fake {
        fn new(paused: bool) -> Self {
            Self { guard: PausedRedrawGuard::new(paused), drawn: Vec::new() }
        }
        fn selection(&mut self, s: Sel) {
            if let Some(s) = self.guard.selection_changed(s) {
                self.drawn.push(s);
            }
        }
        fn intersection(&mut self, is_intersecting: bool) {
            if let Some(s) = self.guard.set_paused(!is_intersecting) {
                self.drawn.push(s);
            }
        }
    }

    #[test]
    fn draws_selection_changes_straight_away_while_visible() {
        let mut t = Fake::new(false);
        t.selection((1, 2, false));
        assert_eq!(t.drawn, [(1, 2, false)]);
    }

    #[test]
    fn holds_them_while_hidden_and_replays_only_the_newest_when_shown() {
        let mut t = Fake::new(true);
        t.selection((1, 1, false));
        t.selection((3, 4, true));
        assert!(t.drawn.is_empty());
        t.intersection(true);
        assert_eq!(t.drawn, [(3, 4, true)]);
        // nothing pending any more: showing again draws nothing extra
        t.intersection(true);
        assert_eq!(t.drawn.len(), 1);
    }

    #[test]
    fn replays_nothing_when_no_selection_change_happened_while_hidden() {
        let mut t = Fake::new(true);
        t.intersection(true);
        assert!(t.drawn.is_empty());
    }

    // The TypeScript "leaves an unrecognised xterm alone" case has no Rust
    // counterpart (nothing is patched); its point, that the guard never loses
    // or invents a draw, is covered here: hiding holds, and staying hidden
    // keeps holding until shown.
    #[test]
    fn staying_hidden_keeps_holding_and_hiding_again_draws_nothing() {
        let mut t = Fake::new(false);
        t.intersection(false);
        t.selection((5, 6, false));
        t.intersection(false);
        assert!(t.drawn.is_empty());
        assert!(t.guard.has_pending() && t.guard.is_paused());
        t.intersection(true);
        assert_eq!(t.drawn, [(5, 6, false)]);
        assert!(!t.guard.has_pending());
    }
}
