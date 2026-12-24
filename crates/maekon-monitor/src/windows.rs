#![cfg(target_os = "windows")]

use crate::active_window_parse::{
    decode_window_title, idle_secs_from_ticks, window_bounds_from_edges,
};
use crate::error::MonitorError;
use crate::front_window::FrontWindow;
use maekon_core::models::context::{MousePosition, WindowBounds, WindowInfo};
use std::collections::HashMap;
use tracing::debug;
use windows_sys::Win32::Foundation::{GetLastError, SetLastError, HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows_sys::Win32::System::StationsAndDesktops::{
    CloseDesktop, OpenInputDesktop, DESKTOP_READOBJECTS,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetClassNameW, GetCursorPos, GetForegroundWindow, GetShellWindow, GetWindow,
    GetWindowLongPtrW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible, GA_ROOTOWNER, GWL_EXSTYLE, GW_OWNER, WS_EX_APPWINDOW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW,
};

pub fn get_active_window_windows() -> Result<Option<WindowInfo>, MonitorError> {
    // SAFETY: GetForegroundWindow and GetWindowThreadProcessId are read-only
    // Win32 queries with no preconditions. Null HWND is checked before use.
    // GetWindowThreadProcessId writes to a valid &mut u32. No resources to free.
    unsafe {
        let hwnd: HWND = GetForegroundWindow();
        if hwnd.is_null() {
            debug!("no active window (GetForegroundWindow returned null)");
            return Ok(None);
        }

        let title = read_window_title(hwnd).unwrap_or_default();

        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);

        let app_name = get_process_name(pid).unwrap_or_else(|| "Unknown".to_string());

        let bounds = get_window_bounds(hwnd);

        // Title is PII — log a content-free digest only (#5591).
        debug!(
            "active window: {app_name} ({}) (PID: {pid}, {:?})",
            crate::log_privacy::title_digest(&title),
            bounds.map(|b| format!("{}x{} at ({},{})", b.width, b.height, b.x, b.y))
        );

        Ok(Some(WindowInfo {
            title,
            app_name,
            app_bundle_id: None,
            pid,
            bounds,
        }))
    }
}

/// Detects whether the foreground **external** (non-Maekon-owned) window is
/// fullscreen / monitor-covering (#8849). Compares `GetForegroundWindow` →
/// `GetWindowRect` against the rect of the monitor the window sits on
/// (`MonitorFromWindow` + `GetMonitorInfoW`), so it catches both exclusive
/// fullscreen and borderless "fake" fullscreen (#8858). Windows owned by this
/// process are excluded (the overlay policy's owned-window path is the SSOT).
/// `None` when there is no foreground window or the coordinates cannot be
/// obtained.
pub fn foreground_window_is_fullscreen_windows() -> Option<bool> {
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;

    // SAFETY: all are read-only Win32 queries. GetForegroundWindow's HWND is
    // null-checked, RECT/MONITORINFO are zeroed() POD structs, and the required
    // MONITORINFO.cbSize is set before the GetMonitorInfoW call. No resources to free.
    unsafe {
        let hwnd: HWND = GetForegroundWindow();
        if hwnd.is_null() {
            return None;
        }

        // External windows only: exclude windows owned by our process (or of unknown owner).
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 || pid == GetCurrentProcessId() {
            return Some(false);
        }

        let mut rect: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd, &mut rect) == 0 {
            return None;
        }

        let hmonitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if hmonitor.is_null() {
            return None;
        }
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(hmonitor, &mut info) == 0 {
            return None;
        }

        let window = WindowBounds {
            x: rect.left,
            y: rect.top,
            width: (rect.right - rect.left).max(0) as u32,
            height: (rect.bottom - rect.top).max(0) as u32,
        };
        let m = info.rcMonitor;
        let monitor = WindowBounds {
            x: m.left,
            y: m.top,
            width: (m.right - m.left).max(0) as u32,
            height: (m.bottom - m.top).max(0) as u32,
        };
        Some(crate::foreground_fullscreen::window_covers_monitor(
            window,
            monitor,
            crate::foreground_fullscreen::COVER_TOLERANCE_PX,
        ))
    }
}

/// The window in front, without its title. `None` while no window is active.
pub fn front_window() -> Option<FrontWindow> {
    let mut class = [0u16; 256];
    // SAFETY: read-only Win32 queries. They accept a handle that is no longer valid, and
    // `class` is passed with its real length.
    unsafe {
        let front = GetForegroundWindow();
        if front.is_null() {
            return None;
        }
        let pid = owner(front);
        let length = GetClassNameW(front, class.as_mut_ptr(), class.len() as i32);
        Some(FrontWindow {
            id: front as usize as u64,
            root: GetAncestor(front, GA_ROOTOWNER) as usize as u64,
            class: decode_window_title(&class, length),
            own: pid == std::process::id(),
            shell: pid != 0 && pid == owner(GetShellWindow()),
        })
    }
}

/// The process of a window. 0 when the window is gone.
pub(crate) fn owner(hwnd: HWND) -> u32 {
    let mut pid = 0;
    // SAFETY: read-only query that accepts any handle and writes into a valid local.
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    pid
}

/// Whether a window is shown and not minimized. Other windows may cover it.
pub fn is_open(window: u64) -> bool {
    let window = window as usize as HWND;
    // SAFETY: read-only queries that accept any handle.
    unsafe { IsWindowVisible(window) != 0 && IsIconic(window) == 0 }
}

/// Whether the lock screen or a consent prompt of Windows takes the input. Their desktop
/// may not be opened by other programs.
pub fn input_desktop_is_closed() -> bool {
    // SAFETY: takes no pointers. The handle is closed at once.
    unsafe {
        let desktop = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        desktop.is_null() || CloseDesktop(desktop) == 0
    }
}

/// The rule of Alt+Tab: a window that belongs to no other one and can become active, or
/// one that asks for its own place in the taskbar.
pub(crate) fn can_be_switched_to(hwnd: HWND) -> bool {
    // SAFETY: read-only queries that accept a handle that is no longer valid.
    let (style, parent) = unsafe {
        (
            GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32,
            GetWindow(hwnd, GW_OWNER),
        )
    };
    style & WS_EX_APPWINDOW != 0
        || (parent.is_null() && style & (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) == 0)
}

pub(crate) fn get_window_bounds(hwnd: HWND) -> Option<WindowBounds> {
    // SAFETY: GetWindowRect writes into a stack-allocated RECT via valid &mut.
    // hwnd is a non-null handle obtained from GetForegroundWindow.
    // zeroed() produces a valid RECT (all-zero POD struct).
    unsafe {
        let mut rect: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd, &mut rect) != 0 {
            window_bounds_from_edges(rect.left, rect.top, rect.right, rect.bottom)
        } else {
            None
        }
    }
}

/// Win32 documents no limit for window titles. A longer title counts as a failed
/// query, because an exclusion pattern could match the part that was not read.
const MAX_TITLE_UNITS: usize = 65_536;

/// Read a whole window title. Capture authorization compares the active window
/// with the observed scene, so both readers must use this function: with separate
/// limits, a long title would look like a different foreground.
///
/// `None` means that the query failed. An untitled window returns an empty string.
pub(crate) fn read_window_title(hwnd: HWND) -> Option<String> {
    for capacity in [512, MAX_TITLE_UNITS] {
        let mut buffer = vec![0u16; capacity];
        // SAFETY: read-only Win32 query that receives the real buffer length and
        // accepts a handle that is no longer valid.
        let len = unsafe {
            SetLastError(0);
            let len = GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32);
            if len == 0 && GetLastError() != 0 {
                return None;
            }
            len
        };
        // The terminator needs one unit, so a full buffer may hold a cut title.
        if (len as usize) + 1 < capacity {
            return Some(decode_window_title(&buffer, len));
        }
    }
    None
}

/// Whether DWM hides a window that still reports itself as visible, such as a
/// window on another virtual desktop or a suspended Store app. Those pixels are
/// not part of a screen capture. A failed query counts as visible.
pub(crate) fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: DWMWA_CLOAKED writes one DWORD into a valid local of that size.
    let status = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED as u32,
            (&mut cloaked as *mut u32).cast(),
            std::mem::size_of::<u32>() as u32,
        )
    };
    status == 0 && cloaked != 0
}

/// Resolve every requested process name from one snapshot of the process table.
/// `sysinfo` reads the whole table on each refresh, so one call per window would
/// make an observation slower with every open app. Ended processes are missing
/// from the result.
pub(crate) fn process_names(pids: &[u32]) -> HashMap<u32, String> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

    let mut requested: Vec<Pid> = pids
        .iter()
        .filter(|pid| **pid != 0)
        .map(|pid| Pid::from_u32(*pid))
        .collect();
    // `sysinfo` drops a process whose ID is listed twice, and an app often owns
    // several windows.
    requested.sort_unstable();
    requested.dedup();
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&requested),
        true,
        ProcessRefreshKind::nothing(),
    );
    requested
        .into_iter()
        .filter_map(|pid| {
            let name = system.process(pid)?.name().to_string_lossy().into_owned();
            Some((pid.as_u32(), name))
        })
        .collect()
}

fn get_process_name(pid: u32) -> Option<String> {
    process_names(&[pid]).remove(&pid)
}

pub fn get_idle_time_windows() -> Option<u64> {
    // SAFETY: GetLastInputInfo requires cbSize to be set correctly, which we do.
    // LASTINPUTINFO is a POD struct; zeroed() + cbSize assignment is valid.
    // GetTickCount has no preconditions. No resources to free.
    unsafe {
        let mut last_input: LASTINPUTINFO = std::mem::zeroed();
        last_input.cbSize = std::mem::size_of::<LASTINPUTINFO>() as u32;

        if GetLastInputInfo(&mut last_input) != 0 {
            let current_tick = windows_sys::Win32::System::SystemInformation::GetTickCount();
            Some(idle_secs_from_ticks(current_tick, last_input.dwTime))
        } else {
            None
        }
    }
}

pub fn get_mouse_position_windows() -> Option<MousePosition> {
    // SAFETY: GetCursorPos writes into a stack-allocated POINT via valid &mut.
    // zeroed() produces a valid POINT (all-zero POD struct). No resources to free.
    unsafe {
        let mut point: POINT = std::mem::zeroed();
        if GetCursorPos(&mut point) != 0 {
            Some(MousePosition {
                x: point.x,
                y: point.y,
            })
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture_observer::{switchable_windows, window_now};
    use maekon_core::ports::vision::{CaptureObservationError, WindowNow};
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CLOAK};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, SetWindowPos, ShowWindow, HWND_BOTTOM, SWP_NOACTIVATE,
        SWP_SHOWWINDOW, SW_SHOWMINNOACTIVE, WS_POPUP,
    };

    /// A synthetic top-level window that takes no focus and starts hidden.
    struct TestWindow(HWND);

    impl TestWindow {
        fn titled(title: &[u16]) -> Self {
            Self::new(title, WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, null_mut())
        }

        fn new(title: &[u16], style: u32, owner: HWND) -> Self {
            let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
            let title: Vec<u16> = title.iter().copied().chain([0]).collect();
            // SAFETY: both strings end with a NUL and outlive the call.
            let handle = unsafe {
                CreateWindowExW(
                    style,
                    class.as_ptr(),
                    title.as_ptr(),
                    WS_POPUP,
                    0,
                    0,
                    1,
                    1,
                    owner,
                    null_mut(),
                    null_mut(),
                    null(),
                )
            };
            assert!(!handle.is_null(), "the test window was not created");
            Self(handle)
        }

        /// One pixel behind all other windows, without taking the focus.
        fn show(&self) {
            let flags = SWP_NOACTIVATE | SWP_SHOWWINDOW;
            // SAFETY: this thread created the window and still owns it.
            unsafe { SetWindowPos(self.0, HWND_BOTTOM, 0, 0, 1, 1, flags) };
        }
    }

    impl Drop for TestWindow {
        fn drop(&mut self) {
            // SAFETY: this thread created the window and still owns it.
            unsafe { DestroyWindow(self.0) };
        }
    }

    #[test]
    fn window_titles_are_read_in_full_around_the_first_buffer_size() {
        for length in [0, 1, 510, 511, 512, 900, 5_000] {
            let title = "가".repeat(length);
            let units: Vec<u16> = title.encode_utf16().collect();
            let window = TestWindow::titled(&units);
            assert_eq!(read_window_title(window.0), Some(title), "{length} units");
        }
    }

    #[test]
    fn a_title_cut_inside_a_surrogate_pair_is_still_readable() {
        let mut units: Vec<u16> = "synthetic ".encode_utf16().collect();
        units.push(0xD83D);
        let window = TestWindow::titled(&units);
        assert_eq!(
            read_window_title(window.0).as_deref(),
            Some("synthetic \u{FFFD}")
        );
    }

    #[test]
    fn a_failed_title_query_is_not_an_untitled_window() {
        let closed = TestWindow::titled(&[]).0;
        assert_eq!(read_window_title(closed), None);
    }

    #[test]
    fn a_cloaked_window_reports_visible_but_is_not_on_the_desktop() {
        let window = TestWindow::titled(&[]);
        let cloak = 1i32;
        // SAFETY: the attribute is a BOOL and its real size is passed. The window
        // is cloaked before it is shown, so it never reaches the desktop.
        unsafe {
            assert!(!is_cloaked(window.0));
            let status = DwmSetWindowAttribute(
                window.0,
                DWMWA_CLOAK as u32,
                (&cloak as *const i32).cast(),
                std::mem::size_of::<i32>() as u32,
            );
            assert_eq!(status, 0, "this test needs the desktop compositor");
            window.show();
            assert_ne!(IsWindowVisible(window.0), 0);
        }
        assert!(is_cloaked(window.0));
        let closed = window.0;
        assert_eq!(
            window_now(closed as usize as u64),
            Err(CaptureObservationError::OwnerUnavailable)
        );
        drop(window);
        assert!(!is_cloaked(closed), "a failed query must count as visible");
    }

    #[test]
    fn a_single_window_is_known_while_it_is_open_and_not_hidden() {
        let title: Vec<u16> = "synthetic".encode_utf16().collect();
        let window = TestWindow::titled(&title);
        let id = window.0 as usize as u64;
        let hidden = Err(CaptureObservationError::OwnerUnavailable);
        assert_eq!(window_now(id), hidden);
        assert!(!is_open(id));
        window.show();
        let shown = WindowNow {
            pid: std::process::id(),
            title: "synthetic".into(),
        };
        assert_eq!(window_now(id), Ok(shown.clone()));
        assert!(is_open(id));
        // SAFETY: this thread created the window and still owns it.
        unsafe { ShowWindow(window.0, SW_SHOWMINNOACTIVE) };
        assert_eq!(window_now(id), Ok(shown));
        assert!(!is_open(id));
        drop(window);
        assert_eq!(window_now(id), hidden);
        assert!(!is_open(id));
    }

    #[test]
    fn switching_follows_the_rule_of_alt_tab() {
        let plain = TestWindow::new(&[], 0, null_mut());
        for (style, owner, expected) in [
            (0, null_mut(), true),
            (WS_EX_TOOLWINDOW, null_mut(), false),
            (WS_EX_NOACTIVATE, null_mut(), false),
            (WS_EX_TOOLWINDOW | WS_EX_APPWINDOW, null_mut(), true),
            (0, plain.0, false),
            (WS_EX_APPWINDOW, plain.0, true),
        ] {
            let window = TestWindow::new(&[], style, owner);
            let listed = can_be_switched_to(window.0);
            assert_eq!(listed, expected, "{style:#x} owned={}", !owner.is_null());
        }
    }

    #[test]
    fn this_app_is_not_among_the_windows_to_choose_from() {
        let title: Vec<u16> = "synthetic".encode_utf16().collect();
        let window = TestWindow::new(&title, 0, null_mut());
        window.show();
        assert!(can_be_switched_to(window.0));
        let windows = switchable_windows().unwrap();
        let own = std::process::id();
        assert!(windows.iter().all(|listed| listed.pid != own));
        assert!(windows
            .iter()
            .all(|listed| !listed.app_name.is_empty() && !listed.title.is_empty()));
    }

    #[test]
    fn the_window_in_front_comes_with_the_window_it_belongs_to() {
        // Nothing is in front on a machine without a user.
        if let Some(front) = front_window() {
            assert_ne!((front.id, front.root), (0, 0));
            assert!(!front.class.is_empty());
            assert!(!(front.own && front.shell));
        }
    }

    #[test]
    fn process_names_accept_repeated_ids_and_leave_out_unknown_processes() {
        let own = std::process::id();
        let names = process_names(&[own, 0, own, u32::MAX]);
        assert_eq!(names.len(), 1);
        assert_eq!(names.get(&own).cloned(), get_process_name(own));
        assert!(names[&own].to_lowercase().ends_with(".exe"));
    }

    /// F-RR-C23-02: get_process_name creates a fresh sysinfo::System and calls
    /// refresh_processes — verify that it returns None gracefully for a PID that
    /// sysinfo cannot resolve (PID 0 = System Idle Process, not accessible via
    /// OpenProcess). This also exercises the None-path without a live window.
    #[test]
    fn get_process_name_returns_none_for_pid_zero() {
        // PID 0 is the Windows System Idle Process; sysinfo cannot open it via
        // NtQuerySystemInformation in the regular process-refresh path, so the
        // function must return None rather than panicking.
        assert!(
            get_process_name(0).is_none(),
            "get_process_name(0) should return None for the System Idle Process"
        );
    }

    /// F-RR-C23-02: get_process_name returns Some for the current process PID,
    /// which is always refresh-accessible on Windows without elevated privileges.
    #[test]
    fn get_process_name_returns_some_for_current_pid() {
        // SAFETY: GetCurrentProcessId has no preconditions and cannot fail.
        let pid = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessId() };
        let name = get_process_name(pid);
        assert!(
            name.is_some(),
            "get_process_name should return Some for the current process PID {pid}"
        );
        assert!(
            !name.unwrap().is_empty(),
            "process name for current PID must not be empty"
        );
    }
}
