//! Light Code's terminal widget: alacritty_terminal for the VT parser and the
//! grid, drawn by our own gpui element.
//!
//! Everything that can be is plain data and tested without a window: key
//! encoding, paste, mouse reports, colours, the session and the frame. The
//! gpui view on top only measures, paints and routes events.

pub mod frame;
pub mod input;
pub mod mouse;
pub mod paste;
pub mod session;
pub mod theme;
pub mod links;
pub mod view;

pub use session::{SessionEvent, TermSession};
pub use view::{TermViewEvent, TerminalView, wake_channel};
