//! Enumerate window metadata, never pixels. A missing list or a failed query
//! must not be conflated with a desktop containing no excluded applications.
use maekon_core::models::context::WindowBounds;
use maekon_core::ports::vision::{CaptureObservationError as Error, CaptureWindow, WindowNow};

type Windows = Result<(Vec<CaptureWindow>, u64), Error>;

/// Return mapped clients and the native foreground identity on the same desktop.
#[cfg(target_os = "linux")]
pub fn observe_windows() -> Windows {
    use crate::linux::{detect_display_server, DisplayServer};
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt, GetPropertyReply, MapState};
    if detect_display_server() != DisplayServer::X11 {
        return Err(Error::Unsupported);
    }
    let fail = Error::EnumerationFailed;
    let (conn, screen) = x11rb::connect(None).map_err(|_| fail.clone())?;
    let root = conn.setup().roots.get(screen).ok_or(fail.clone())?.root;
    let atom = |name: &[u8]| {
        conn.intern_atom(false, name)
            .map_err(|_| fail.clone())?
            .reply()
            .map(|r| r.atom)
            .map_err(|_| fail.clone())
    };
    let prop = |id: u32, name: u32, kind: u32| -> Result<GetPropertyReply, Error> {
        let result = conn
            .get_property(false, id, name, kind, 0, 65536)
            .map_err(|_| fail.clone())?
            .reply()
            .map_err(|_| fail.clone())?;
        if result.bytes_after != 0 || (result.type_ != 0 && result.type_ != kind) {
            return Err(Error::EnumerationFailed);
        }
        Ok(result)
    };
    let focused = atom(b"_NET_ACTIVE_WINDOW")?;
    let clients = atom(b"_NET_CLIENT_LIST_STACKING")?;
    let owner = atom(b"_NET_WM_PID")?;
    let name = atom(b"_NET_WM_NAME")?;
    let utf8 = atom(b"UTF8_STRING")?;
    let active = || {
        prop(root, focused, AtomEnum::WINDOW.into())?
            .value32()
            .and_then(|mut ids| ids.next())
            .filter(|id| *id != 0)
            .ok_or(Error::ForegroundUnavailable)
    };
    let list = || {
        prop(root, clients, AtomEnum::WINDOW.into())?
            .value32()
            .map(Iterator::collect::<Vec<_>>)
            .ok_or(Error::EnumerationFailed)
    };
    // Menus and popovers may bypass the window manager. Query mapped
    // override-redirect toplevels as well as the EWMH managed stack.
    let inventory = || -> Result<Vec<u32>, Error> {
        let mut ids = list()?;
        let children = conn
            .query_tree(root)
            .map_err(|_| fail.clone())?
            .reply()
            .map_err(|_| fail.clone())?
            .children;
        let managed = ids
            .iter()
            .copied()
            .collect::<std::collections::HashSet<_>>();
        for id in children.into_iter().filter(|id| !managed.contains(id)) {
            let attrs = conn
                .get_window_attributes(id)
                .map_err(|_| fail.clone())?
                .reply()
                .map_err(|_| fail.clone())?;
            if attrs.override_redirect
                && attrs.map_state == MapState::VIEWABLE
                && attrs.class != x11rb::protocol::xproto::WindowClass::INPUT_ONLY
            {
                ids.push(id);
            }
        }
        Ok(ids)
    };
    let front = active()?;
    let ids = inventory()?;
    let mut windows = Vec::new();
    for &id in &ids {
        let attrs = conn
            .get_window_attributes(id)
            .map_err(|_| fail.clone())?
            .reply()
            .map_err(|_| fail.clone())?;
        if attrs.map_state != MapState::VIEWABLE {
            continue;
        }
        let pid = prop(id, owner, AtomEnum::CARDINAL.into())?
            .value32()
            .and_then(|mut ids| ids.next())
            .filter(|pid| *pid > 0)
            .ok_or(Error::OwnerUnavailable)?;
        let app_name = std::fs::read_to_string(format!("/proc/{pid}/comm"))
            .map_err(|_| Error::OwnerUnavailable)?
            .trim()
            .to_owned();
        let mut title = prop(id, name, utf8)?.value;
        if title.is_empty() {
            title = prop(id, AtomEnum::WM_NAME.into(), AtomEnum::STRING.into())?.value;
        }
        let geom = conn
            .get_geometry(id)
            .map_err(|_| fail.clone())?
            .reply()
            .map_err(|_| Error::GeometryUnavailable)?;
        let pos = conn
            .translate_coordinates(id, root, 0, 0)
            .map_err(|_| fail.clone())?
            .reply()
            .map_err(|_| Error::GeometryUnavailable)?;
        if !pos.same_screen {
            return Err(Error::GeometryUnavailable);
        }
        windows.push(CaptureWindow {
            native_id: u64::from(id),
            pid,
            app_name,
            title: crate::x11_active_window::decode_x11_title(&title),
            bounds: WindowBounds {
                x: pos.dst_x.into(),
                y: pos.dst_y.into(),
                width: geom.width.into(),
                height: geom.height.into(),
            },
        });
    }
    if front != active()? || ids != inventory()? {
        return Err(Error::ForegroundUnavailable);
    }
    Ok((windows, u64::from(front)))
}

#[cfg(target_os = "windows")]
pub fn observe_windows() -> Windows {
    use crate::windows::{is_cloaked, process_names, read_window_title};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, IsIconic,
        IsWindowVisible,
    };
    unsafe extern "system" fn collect(handle: HWND, data: LPARAM) -> i32 {
        // SAFETY: EnumWindows invokes synchronously with the unique vector below.
        unsafe {
            if IsWindowVisible(handle) != 0 && IsIconic(handle) == 0 && !is_cloaked(handle) {
                (*(data as *mut Vec<HWND>)).push(handle);
            }
        }
        1
    }
    let mut handles = Vec::<HWND>::new();
    let mut windows = Vec::new();
    // SAFETY: read-only Win32 queries. No pointers outlive this stack frame and
    // the callback owns no handles.
    unsafe {
        let foreground = GetForegroundWindow();
        if foreground.is_null()
            || EnumWindows(Some(collect), (&mut handles as *mut Vec<HWND>) as LPARAM) == 0
        {
            return Err(Error::EnumerationFailed);
        }
        for handle in handles {
            let mut rect = RECT::default();
            if GetWindowRect(handle, &mut rect) == 0 {
                return Err(Error::GeometryUnavailable);
            }
            if rect.right == rect.left || rect.bottom == rect.top {
                continue;
            }
            let mut pid = 0;
            if GetWindowThreadProcessId(handle, &mut pid) == 0 || pid == 0 {
                return Err(Error::OwnerUnavailable);
            }
            windows.push(CaptureWindow {
                native_id: handle as usize as u64,
                pid,
                app_name: String::new(),
                title: read_window_title(handle).ok_or(Error::TitleUnavailable)?,
                bounds: WindowBounds {
                    x: rect.left,
                    y: rect.top,
                    width: (i64::from(rect.right) - i64::from(rect.left))
                        .try_into()
                        .map_err(|_| Error::GeometryUnavailable)?,
                    height: (i64::from(rect.bottom) - i64::from(rect.top))
                        .try_into()
                        .map_err(|_| Error::GeometryUnavailable)?,
                },
            });
        }
        let owners: Vec<u32> = windows.iter().map(|window| window.pid).collect();
        let names = process_names(&owners);
        for window in &mut windows {
            window.app_name = names
                .get(&window.pid)
                .cloned()
                .ok_or(Error::OwnerUnavailable)?;
        }
        if foreground != GetForegroundWindow() {
            return Err(Error::ForegroundUnavailable);
        }
        Ok((windows, foreground as usize as u64))
    }
}

/// What Alt+Tab would list, the topmost first, without the windows of this app. A window
/// with no title or no known owner is left out: no exclusion rule could judge it.
#[cfg(target_os = "windows")]
pub fn switchable_windows() -> Result<Vec<CaptureWindow>, Error> {
    use crate::windows::{can_be_switched_to, get_window_bounds, process_names};
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::EnumWindows;
    unsafe extern "system" fn collect(handle: HWND, data: LPARAM) -> i32 {
        // SAFETY: EnumWindows invokes synchronously with the unique vector below.
        unsafe { (*(data as *mut Vec<HWND>)).push(handle) };
        1
    }
    let mut handles = Vec::<HWND>::new();
    // SAFETY: the callback only runs during this call.
    if unsafe { EnumWindows(Some(collect), (&raw mut handles) as LPARAM) } == 0 {
        return Err(Error::EnumerationFailed);
    }
    let describe = |handle: HWND| {
        let native_id = handle as usize as u64;
        let now = window_now(native_id).ok()?;
        let listed = now.pid != std::process::id() && !now.title.trim().is_empty();
        Some(CaptureWindow {
            native_id,
            pid: now.pid,
            app_name: String::new(),
            title: now.title,
            bounds: get_window_bounds(handle).filter(|_| listed)?,
        })
    };
    let handles = handles
        .into_iter()
        .filter(|handle| can_be_switched_to(*handle));
    let mut windows: Vec<_> = handles.filter_map(describe).collect();
    let owners: Vec<u32> = windows.iter().map(|window| window.pid).collect();
    let names = process_names(&owners);
    windows.retain_mut(|window| {
        let name = names.get(&window.pid);
        window.app_name = name.cloned().unwrap_or_default();
        name.is_some()
    });
    Ok(windows)
}

/// Who owns a window that is open, and its title. It may be minimized or covered, but not
/// hidden.
#[cfg(target_os = "windows")]
pub fn window_now(native_id: u64) -> Result<WindowNow, Error> {
    use crate::windows::{is_cloaked, owner, read_window_title};
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible;
    let handle = native_id as usize as HWND;
    let pid = owner(handle);
    // SAFETY: read-only query that accepts a handle that is no longer valid.
    if pid == 0 || unsafe { IsWindowVisible(handle) } == 0 || is_cloaked(handle) {
        return Err(Error::OwnerUnavailable);
    }
    let title = read_window_title(handle).ok_or(Error::TitleUnavailable)?;
    Ok(WindowNow { pid, title })
}

// Only Windows has a reader for the tables of a single window so far (#14442).
#[cfg(not(target_os = "windows"))]
pub fn switchable_windows() -> Result<Vec<CaptureWindow>, Error> {
    Err(Error::Unsupported)
}

#[cfg(not(target_os = "windows"))]
pub fn window_now(_: u64) -> Result<WindowNow, Error> {
    Err(Error::Unsupported)
}

#[cfg(target_os = "macos")]
pub fn observe_windows() -> Windows {
    use core_foundation::{
        array::CFArray,
        base::{CFType, TCFType},
        dictionary::CFDictionary,
        number::CFNumber,
        string::CFString,
    };
    use core_graphics::window::{
        copy_window_info, kCGNullWindowID, kCGWindowListExcludeDesktopElements,
        kCGWindowListOptionOnScreenOnly,
    };
    fn field(dict: &CFDictionary, key: &str) -> Option<CFType> {
        let key = CFString::new(key);
        let value = dict.find(key.as_CFTypeRef())?;
        // SAFETY: the retained dictionary owns its values under the Get rule.
        Some(unsafe { CFType::wrap_under_get_rule(*value) })
    }
    let list: CFArray = copy_window_info(
        kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements,
        kCGNullWindowID,
    )
    .ok_or(Error::EnumerationFailed)?;
    let mut windows = Vec::new();
    let mut foreground = None;
    for item in list.iter() {
        // SAFETY: the CGWindowList array owns the entry.
        let dict = unsafe { CFType::wrap_under_get_rule(*item) }
            .downcast::<CFDictionary>()
            .ok_or(Error::EnumerationFailed)?;
        let number = |key| field(&dict, key)?.downcast::<CFNumber>()?.to_i64();
        let string = |key| {
            field(&dict, key)?
                .downcast::<CFString>()
                .map(|s| s.to_string())
        };
        let bounds = field(&dict, "kCGWindowBounds")
            .and_then(|v| v.downcast::<CFDictionary>())
            .ok_or(Error::GeometryUnavailable)?;
        let dim = |key| {
            field(&bounds, key)
                .and_then(|v| v.downcast::<CFNumber>())
                .and_then(|n| n.to_f64())
                .filter(|n| n.is_finite())
                .ok_or(Error::GeometryUnavailable)
        };
        let (width, height) = (dim("Width")?, dim("Height")?);
        if width == 0. || height == 0. {
            continue;
        }
        let native_id = number("kCGWindowNumber")
            .and_then(|n| u64::try_from(n).ok())
            .ok_or(Error::EnumerationFailed)?;
        if number("kCGWindowLayer").ok_or(Error::EnumerationFailed)? == 0 && foreground.is_none() {
            foreground = Some(native_id);
        }
        windows.push(CaptureWindow {
            native_id,
            pid: number("kCGWindowOwnerPID")
                .and_then(|n| u32::try_from(n).ok())
                .ok_or(Error::OwnerUnavailable)?,
            app_name: string("kCGWindowOwnerName").ok_or(Error::OwnerUnavailable)?,
            title: string("kCGWindowName").unwrap_or_default(),
            bounds: WindowBounds {
                x: dim("X")? as i32,
                y: dim("Y")? as i32,
                width: width as u32,
                height: height as u32,
            },
        });
    }
    Ok((windows, foreground.ok_or(Error::ForegroundUnavailable)?))
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
pub fn observe_windows() -> Windows {
    Err(Error::Unsupported)
}
