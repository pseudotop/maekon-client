//! Where the user is while they work with one window of this app and one they chose in
//! another application (#14442). The rule compiles and is tested on every host; only the
//! facts come from the system.

/// What the system says about the window in front. Its title and contents are not asked.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FrontWindow {
    pub id: u64,
    /// The window this one belongs to as a dialog, or itself.
    pub root: u64,
    pub class: String,
    /// It belongs to this process.
    pub own: bool,
    /// It belongs to the process that shows the taskbar.
    pub shell: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Whereabouts {
    App,
    Chosen,
    /// On the way between the two: in the taskbar, in the list of Alt+Tab, or nowhere.
    Switching,
    Elsewhere,
}

/// What Windows puts in front while the user switches to another window.
const SWITCHERS: [&str; 6] = [
    "ForegroundStaging",
    "MultitaskingViewFrame",
    "Shell_SecondaryTrayWnd",
    "Shell_TrayWnd",
    "TaskListThumbnailWnd",
    "XamlExplorerHostIslandWindow",
];

/// `app` and `chosen` are native handles of top-level windows. A dialog counts as the
/// chosen window it belongs to. Another window of this app is neither of the two.
pub fn whereabouts(front: Option<&FrontWindow>, app: u64, chosen: u64) -> Whereabouts {
    let Some(front) = front else {
        return Whereabouts::Switching;
    };
    if front.id == app {
        Whereabouts::App
    } else if front.root == chosen {
        Whereabouts::Chosen
    } else if front.own || (front.shell && SWITCHERS.contains(&front.class.as_str())) {
        Whereabouts::Switching
    } else {
        Whereabouts::Elsewhere
    }
}

#[cfg(target_os = "windows")]
pub use crate::windows::{front_window, input_desktop_is_closed, is_open};

#[cfg(test)]
mod tests {
    use super::*;

    const APP: u64 = 10;
    const CHOSEN: u64 = 20;

    fn front(id: u64, class: &str) -> FrontWindow {
        FrontWindow {
            id,
            root: id,
            class: class.into(),
            ..FrontWindow::default()
        }
    }

    fn place(front: &FrontWindow) -> Whereabouts {
        whereabouts(Some(front), APP, CHOSEN)
    }

    #[test]
    fn only_the_two_windows_and_their_dialogs_count_as_being_there() {
        let app = FrontWindow {
            own: true,
            ..front(APP, "Tauri Window")
        };
        assert_eq!(place(&app), Whereabouts::App);
        assert_eq!(place(&front(CHOSEN, "Browser")), Whereabouts::Chosen);
        let dialog = FrontWindow {
            root: CHOSEN,
            ..front(21, "#32770")
        };
        assert_eq!(place(&dialog), Whereabouts::Chosen);
        // Another window of the same application, for example the next browser window.
        assert_eq!(place(&front(22, "Browser")), Whereabouts::Elsewhere);
    }

    #[test]
    fn switching_passes_only_through_the_shell_this_app_or_nothing() {
        assert_eq!(whereabouts(None, APP, CHOSEN), Whereabouts::Switching);
        for class in SWITCHERS {
            let shell = FrontWindow {
                shell: true,
                ..front(30, class)
            };
            assert_eq!(place(&shell), Whereabouts::Switching, "{class}");
            assert_eq!(place(&front(30, class)), Whereabouts::Elsewhere, "{class}");
        }
        // The file manager and the Start menu belong to the shell, too.
        for class in ["CabinetWClass", "Windows.UI.Core.CoreWindow", "Progman"] {
            let shell = FrontWindow {
                shell: true,
                ..front(30, class)
            };
            assert_eq!(place(&shell), Whereabouts::Elsewhere, "{class}");
        }
        let overlay = FrontWindow {
            own: true,
            ..front(11, "Tauri Window")
        };
        assert_eq!(place(&overlay), Whereabouts::Switching);
    }
}
