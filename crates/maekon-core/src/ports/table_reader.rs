//! Reads the tables one window shows, for the read-only price guidance (#14442).

use async_trait::async_trait;
use thiserror::Error;

use crate::models::gui::price_cell::{Pointed, Scene, Wanted};

/// What one window showed, and which cell was under the pointer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reading {
    pub scene: Scene,
    pub pointed: Option<Pointed>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum TableReadError {
    /// The window is gone, or its application does not answer.
    #[error("the window cannot be read")]
    Unavailable,
    /// Reading this much at every look would slow the application down.
    #[error("the tables of the window are too large")]
    TooLarge,
    #[error("the window did not answer in time")]
    TimedOut,
}

/// The caller has checked that the user allowed this window and that the capture policy
/// does not exclude it. An implementation reads the accessibility tree of that window
/// only: no pixels, no input, no focus change, nothing kept after it is dropped. After an
/// error the caller waits a second before it asks again: a window that is too large or
/// does not answer costs the other application the most.
#[async_trait]
pub trait TableReader: Send + Sync {
    /// `window` is the native handle of a top-level window, `pointer` a physical screen
    /// position. A cell that matches `wanted` is reported as visible only after asking the
    /// screen what is on top of it.
    async fn read(
        &self,
        window: u64,
        pointer: Option<(i32, i32)>,
        wanted: &Wanted,
    ) -> Result<Reading, TableReadError>;
}
