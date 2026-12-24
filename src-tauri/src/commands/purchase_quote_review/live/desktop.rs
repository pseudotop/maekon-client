//! What the guidance needs from the system it runs on: where the user is, and a way to
//! look at one window they chose. Everything marked `mutants::skip` needs a live window,
//! which the mutants runner does not have. Its decisions are in `surface_for` and in
//! `maekon_monitor::front_window`.
use super::{Surface, REVIEW_WINDOW};
use crate::runtime_state::{AppState, ConfigRuntimeState};
use maekon_core::ports::{
    cell_outline::CellOutline, table_reader::TableReader, vision::CaptureAuthority,
};
use maekon_monitor::front_window::Whereabouts;
use std::sync::Arc;
use tauri::{Manager, WebviewWindow};

/// Reads the tables of a window and outlines one cell in it.
pub(in crate::commands::purchase_quote_review) struct Eyes {
    pub(super) reader: Arc<dyn TableReader>,
    pub(super) outline: Arc<dyn CellOutline>,
}

pub(in crate::commands::purchase_quote_review) trait Desktop:
    Send + Sync
{
    /// Where the user is now. `chosen` is the window of another application they added.
    fn surface(&self, chosen: Option<u64>) -> Surface<'static>;

    /// `None` where windows of other applications cannot be read.
    fn authority(&self) -> Option<Arc<dyn CaptureAuthority>>;

    fn eyes(&self) -> std::io::Result<Eyes>;

    /// The pointer, in physical screen pixels.
    fn pointer(&self) -> Option<(i32, i32)>;
}

pub(in crate::commands::purchase_quote_review) struct Native {
    window: WebviewWindow,
    /// Asked once. Every question to Tauri waits for the main thread, and the guidance has
    /// to notice that the user left even while that thread is busy.
    #[cfg(windows)]
    handle: u64,
}

impl Native {
    #[mutants::skip]
    pub(in crate::commands::purchase_quote_review) fn new(window: &WebviewWindow) -> Self {
        Self {
            #[cfg(windows)]
            handle: window.hwnd().map_or(0, |hwnd| hwnd.0 as usize as u64),
            window: window.clone(),
        }
    }

    /// Keyboard focus sits in WebView2's child window, so Tauri reports the main window as
    /// unfocused while the user works in it. Ask for the window in front. Its title, pixels
    /// and contents are not read here.
    #[cfg(windows)]
    #[mutants::skip]
    fn whereabouts(&self, chosen: Option<u64>) -> Whereabouts {
        use maekon_monitor::front_window::{
            front_window, input_desktop_is_closed, is_open, whereabouts,
        };
        // The main window shows what is read and stops it, so it has to be there.
        if !is_open(self.handle) || input_desktop_is_closed() {
            return Whereabouts::Elsewhere;
        }
        // 0 is no window, so without a choice nothing counts as the chosen one.
        whereabouts(front_window().as_ref(), self.handle, chosen.unwrap_or(0))
    }

    #[cfg(not(windows))]
    #[mutants::skip]
    fn whereabouts(&self, _: Option<u64>) -> Whereabouts {
        let window = &self.window;
        let in_use = window.is_focused().unwrap_or(false)
            && window.is_visible().unwrap_or(false)
            && !window.is_minimized().unwrap_or(true);
        if in_use {
            Whereabouts::App
        } else {
            Whereabouts::Elsewhere
        }
    }
}

impl Desktop for Native {
    #[mutants::skip]
    fn surface(&self, chosen: Option<u64>) -> Surface<'static> {
        let config = self.window.try_state::<ConfigRuntimeState>();
        let privacy_mode =
            config.map(|config| config.config_manager().snapshot().vision.privacy_mode);
        surface_for(privacy_mode, self.whereabouts(chosen), chosen)
    }

    #[mutants::skip]
    fn authority(&self) -> Option<Arc<dyn CaptureAuthority>> {
        if !cfg!(windows) {
            return None;
        }
        let state = self.window.try_state::<AppState>()?;
        state.capture.frame_storage.as_ref()?.capture_authority()
    }

    #[cfg(windows)]
    #[mutants::skip]
    fn eyes(&self) -> std::io::Result<Eyes> {
        use maekon_vision::accessibility::{WindowsCellOutline, WindowsTableReader};
        Ok(Eyes {
            reader: Arc::new(WindowsTableReader::new()?),
            outline: Arc::new(WindowsCellOutline::new()?),
        })
    }

    #[cfg(not(windows))]
    #[mutants::skip]
    fn eyes(&self) -> std::io::Result<Eyes> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    #[cfg(windows)]
    #[mutants::skip]
    fn pointer(&self) -> Option<(i32, i32)> {
        maekon_monitor::windows::get_mouse_position_windows().map(|at| (at.x, at.y))
    }

    #[cfg(not(windows))]
    #[mutants::skip]
    fn pointer(&self) -> Option<(i32, i32)> {
        None
    }
}

/// Without a readable privacy setting the surface stays unknown.
fn surface_for(
    privacy_mode: Option<bool>,
    place: Whereabouts,
    chosen: Option<u64>,
) -> Surface<'static> {
    match (privacy_mode, place, chosen) {
        (None, _, _) => Surface::Unknown,
        (Some(true), _, _) => Surface::Sensitive,
        (_, Whereabouts::App, _) => Surface::Review(REVIEW_WINDOW),
        (_, Whereabouts::Chosen, Some(window)) => Surface::Chosen(window),
        (_, Whereabouts::Switching, Some(_)) => Surface::Switching,
        _ => Surface::Locked,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Whereabouts::{App, Chosen, Elsewhere, Switching};

    #[test]
    fn privacy_mode_ends_the_guidance_wherever_the_user_is() {
        for place in [App, Chosen, Switching, Elsewhere] {
            let sensitive = surface_for(Some(true), place, Some(7));
            assert!(matches!(sensitive, Surface::Sensitive), "{place:?}");
            let unknown = surface_for(None, place, Some(7));
            assert!(matches!(unknown, Surface::Unknown), "{place:?}");
        }
    }

    #[test]
    fn another_window_counts_only_after_it_was_chosen() {
        let at = |place, chosen| surface_for(Some(false), place, chosen);
        for chosen in [None, Some(7)] {
            assert!(matches!(at(App, chosen), Surface::Review(REVIEW_WINDOW)));
            assert!(matches!(at(Elsewhere, chosen), Surface::Locked));
        }
        assert!(matches!(at(Chosen, Some(7)), Surface::Chosen(7)));
        assert!(matches!(at(Switching, Some(7)), Surface::Switching));
        for place in [Chosen, Switching] {
            assert!(matches!(at(place, None), Surface::Locked), "{place:?}");
        }
    }
}
