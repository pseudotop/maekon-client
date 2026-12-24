//! One run of the read-only price guidance (#14442): what was read, the chosen cell and
//! the outline on the screen live together and end together.
//!
//! The owner keeps it behind the lock that also ends it. Whatever is dropped there takes
//! its outline along, and an answer that comes later finds nobody to take it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::models::gui::price_cell::{Guide, Reason, Spot, View, Wanted};
use crate::ports::cell_outline::{CellOutline, Place};
use crate::ports::table_reader::{Reading, TableReadError};

/// The pause between two looks.
const EVERY: Duration = Duration::from_millis(100);
/// The pause while a cell that moved waits for its outline.
const SOON: Duration = Duration::from_millis(30);
/// The pause after an error, as the reader asks for it.
const AFTER_ERROR: Duration = Duration::from_secs(1);

/// What the user sees around the chosen cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outline {
    /// No cell is chosen.
    Off,
    /// The cell is chosen, but it was somewhere else a moment ago.
    Waiting,
    On,
    /// It could not be drawn. The texts still say which cell is meant.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Shown {
    #[serde(flatten)]
    pub view: View,
    pub outline: Outline,
}

impl Shown {
    /// How long to wait before the next look.
    pub fn pause(&self) -> Duration {
        match (self.view.reason, self.outline) {
            (Some(Reason::Unreadable), _) => AFTER_ERROR,
            (_, Outline::Waiting) => SOON,
            _ => EVERY,
        }
    }
}

pub struct PriceGuidance {
    guide: Guide,
    window: u64,
    outline: Arc<dyn CellOutline>,
    /// Where the outline may be. `None` only when it is known to be gone.
    placed: Option<Place>,
    /// Where the chosen cell was at the last look.
    last: Option<Place>,
}

impl PriceGuidance {
    pub fn new(wanted: Wanted, window: u64, outline: Arc<dyn CellOutline>) -> Self {
        Self {
            guide: Guide::new(wanted),
            window,
            outline,
            placed: None,
            last: None,
        }
    }

    /// How often the user has chosen a cell in this run.
    pub fn picks(&self) -> u64 {
        self.guide.picks()
    }

    /// Takes the answer to one look at the window.
    pub fn look(&mut self, answer: Result<Reading, TableReadError>, now: Instant) -> Shown {
        let view = match answer {
            Ok(reading) => self.guide.observe(reading.scene, reading.pointed, now),
            Err(_) => self.guide.unreadable(),
        };
        self.show(view)
    }

    /// Nobody looks for a while, so nothing that was seen may stay.
    pub fn look_away(&mut self) -> Shown {
        let view = self.guide.unreadable();
        self.show(view)
    }

    /// Chooses a cell from the list of scene `scene`. `None` when that list is outdated.
    pub fn choose(&mut self, scene: u64, spot: Spot) -> Option<Shown> {
        let view = self.guide.choose(scene, spot)?;
        Some(self.show(view))
    }

    /// The outline leaves its place before anything else happens. It comes back only for a
    /// cell that was at the same place twice in a row: while a window is dragged or a table
    /// scrolls, every outline would lie around the wrong cell.
    fn show(&mut self, view: View) -> Shown {
        let place = view.target.as_ref().map(|target| Place {
            window: self.window,
            area: target.area,
            dpi: target.dpi,
        });
        let rested = self.last == place;
        self.last = place;
        if self.placed != place {
            self.remove();
        }
        let outline = match place {
            None => Outline::Off,
            Some(_) if !rested => Outline::Waiting,
            Some(place) => {
                self.placed = Some(place);
                let shown = self.outline.show(place);
                shown.map_or(Outline::Failed, |()| Outline::On)
            }
        };
        Shown { view, outline }
    }

    /// An outline that cannot be removed now is tried again at the next look, and ends on
    /// its own after [`crate::ports::cell_outline::LEASE`].
    fn remove(&mut self) {
        if self.placed.is_some() && self.outline.hide().is_ok() {
            self.placed = None;
        }
    }
}

impl Drop for PriceGuidance {
    fn drop(&mut self) {
        self.remove();
    }
}

#[cfg(test)]
mod tests;
