//! Draws the outline around the cell the price guidance found (#14442).
//!
//! `OverlayDriver` does not fit here: it only sends the highlight on its way to a web view
//! as large as the screen, so nobody learns when an outline has left a cell that moved,
//! and it covers windows that are in front of the one it belongs to.

use std::time::Duration;

use thiserror::Error;

use crate::models::gui::price_cell::Area;

/// An outline that is not confirmed for this long removes itself. A look that hangs must
/// not leave it around a cell that has moved on.
pub const LEASE: Duration = Duration::from_secs(1);

/// The outside edge of a cell in `window`, in physical screen pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    /// The native handle of the top-level window the cell belongs to.
    pub window: u64,
    pub area: Area,
    pub dpi: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum OutlineError {
    /// The window is gone or hidden, the area is no cell, or nothing can be drawn here.
    #[error("the cell cannot be outlined")]
    Unavailable,
    #[error("the outline was not drawn in time")]
    TimedOut,
}

/// One outline, or none. It lies just outside the cell and directly above its window, so
/// whatever covers the window covers the outline. It takes no click, no key and no focus.
///
/// Both calls return when the change has been made, in the order they were called. After
/// an error the outline may still be where it was, for [`LEASE`] at most.
pub trait CellOutline: Send + Sync {
    /// Moves the outline to `place`, or confirms that it still belongs there.
    fn show(&self, place: Place) -> Result<(), OutlineError>;

    fn hide(&self) -> Result<(), OutlineError>;
}
