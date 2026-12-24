//! Windows calls for a fresh focused element. Decisions are in `focus`.

use std::ptr;

use windows::core::BSTR;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Variant::VT_BOOL;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationElement,
    IUIAutomationTextPattern, IUIAutomationValuePattern, TreeScope_Element,
    UIA_BoundingRectanglePropertyId, UIA_ControlTypePropertyId, UIA_HasKeyboardFocusPropertyId,
    UIA_IsEnabledPropertyId, UIA_IsOffscreenPropertyId, UIA_IsPasswordPropertyId,
    UIA_IsTextPatternAvailablePropertyId, UIA_IsValuePatternAvailablePropertyId,
    UIA_NativeWindowHandlePropertyId, UIA_ProcessIdPropertyId, UIA_TextPatternId,
    UIA_ValuePatternId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible, WindowFromPhysicalPoint, GA_ROOT, GUITHREADINFO,
};

use maekon_core::config::PiiFilterLevel;

use super::com::ComGuard;
use super::focus::{
    read_focused, Bounds, Flag, FocusSource, FocusStamp, Property, ReadKind, WindowState,
    MAX_FOCUS_UNITS,
};
use super::roles::control_type_to_role;
use super::types::RawFocusedElement;

fn bounds(rect: RECT) -> Bounds {
    Bounds {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    }
}

struct NativeFocus<'a> {
    automation: &'a IUIAutomation,
    element: &'a IUIAutomationElement,
    request: IUIAutomationCacheRequest,
}

impl<'a> NativeFocus<'a> {
    fn new(automation: &'a IUIAutomation, element: &'a IUIAutomationElement) -> Option<Self> {
        // SAFETY: COM is initialized on this worker. Only the property list
        // survives between checks. Each refresh obtains fresh metadata for
        // exactly one element and never prefetches names, text or values.
        unsafe {
            let request = automation.CreateCacheRequest().ok()?;
            request.SetTreeScope(TreeScope_Element).ok()?;
            for id in [
                UIA_ProcessIdPropertyId,
                UIA_NativeWindowHandlePropertyId,
                UIA_ControlTypePropertyId,
                UIA_BoundingRectanglePropertyId,
                UIA_IsPasswordPropertyId,
                UIA_IsEnabledPropertyId,
                UIA_HasKeyboardFocusPropertyId,
                UIA_IsOffscreenPropertyId,
                UIA_IsTextPatternAvailablePropertyId,
                UIA_IsValuePatternAvailablePropertyId,
            ] {
                request.AddProperty(id).ok()?;
            }
            Some(Self {
                automation,
                element,
                request,
            })
        }
    }
}

impl FocusSource for NativeFocus<'_> {
    type Text = BSTR;

    fn current(&self, kind: i32, rect: Bounds) -> Option<FocusStamp> {
        let (x, y) = rect.center()?;
        // SAFETY: All COM references remain on the initialized worker. The
        // output buffers live through the calls. Only VT_BOOL reads boolVal.
        unsafe {
            let current = self
                .automation
                .GetFocusedElementBuildCache(&self.request)
                .ok()?;
            let hwnd = current.CachedNativeWindowHandle().ok()?;
            let mut owner = 0;
            let thread = GetWindowThreadProcessId(hwnd, Some(&mut owner));
            if hwnd.0.is_null() || thread == 0 {
                return None;
            }
            let root = GetAncestor(hwnd, GA_ROOT);
            let mut gui = GUITHREADINFO {
                cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            GetGUIThreadInfo(thread, &mut gui).ok()?;
            let state = WindowState {
                window: hwnd.0 as usize,
                process: u32::try_from(current.CachedProcessId().ok()?).ok()?,
                owner,
                root: root.0 as usize,
                foreground: GetForegroundWindow().0 as usize,
                focus: gui.hwndFocus.0 as usize,
                hit: WindowFromPhysicalPoint(POINT { x, y }).0 as usize,
                visible: IsWindowVisible(hwnd).as_bool(),
                iconic: IsIconic(root).as_bool(),
                same_element: self
                    .automation
                    .CompareElements(self.element, &current)
                    .ok()?
                    .as_bool(),
                control: current.CachedControlType().ok()?.0,
                bounds: bounds(current.CachedBoundingRectangle().ok()?),
            };
            if !state.agrees(kind, rect) {
                return None;
            }
            FocusStamp::checked(state.window, state.process, kind, |property| {
                let id = match property {
                    Property::Password => UIA_IsPasswordPropertyId,
                    Property::Enabled => UIA_IsEnabledPropertyId,
                    Property::Offscreen => UIA_IsOffscreenPropertyId,
                    Property::Focused => UIA_HasKeyboardFocusPropertyId,
                    Property::Text => UIA_IsTextPatternAvailablePropertyId,
                    Property::Value => UIA_IsValuePatternAvailablePropertyId,
                };
                let v = current.GetCachedPropertyValueEx(id, true).ok()?;
                if v.vt() == VT_BOOL {
                    return Flag::from_bool(v.Anonymous.Anonymous.Anonymous.boolVal.0);
                }
                self.automation
                    .CheckNotSupported(&v)
                    .ok()?
                    .as_bool()
                    .then_some(Flag::Unsupported)
            })
        }
    }

    fn read(&self, kind: ReadKind) -> Option<BSTR> {
        // SAFETY: COM is initialized on this thread. Each pattern is queried
        // for its own interface. One extra unit detects a truncated range.
        unsafe {
            match kind {
                ReadKind::Name => self.element.CurrentName().ok(),
                ReadKind::Text => self
                    .element
                    .GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                    .ok()?
                    .DocumentRange()
                    .ok()?
                    .GetText(MAX_FOCUS_UNITS as i32 + 1)
                    .ok(),
                ReadKind::Value => self
                    .element
                    .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .ok()?
                    .CurrentValue()
                    .ok(),
            }
        }
    }
}

/// Extract focused element data via COM UIAutomation API.
///
/// Returns `None` if COM initialization fails, no element is focused,
/// or any step in the extraction chain fails. Errors are logged at
/// debug level to avoid noise under normal operation.
///
/// SAFETY: Performs COM calls that are `unsafe` in the `windows` crate.
/// Must be called from `spawn_blocking` to avoid blocking the tokio runtime.
pub(super) fn extract_via_uia(level: PiiFilterLevel) -> Option<RawFocusedElement> {
    unsafe {
        // Step 1: Initialize COM (COINIT_MULTITHREADED = 0x0)
        let hr = windows_sys::Win32::System::Com::CoInitializeEx(
            ptr::null(),
            windows_sys::Win32::System::Com::COINIT_MULTITHREADED as u32,
        );
        // S_OK (0) or S_FALSE (1, already initialized) are both acceptable.
        if hr < 0 {
            tracing::debug!(hresult = hr, "CoInitializeEx failed");
            return None;
        }
        let _com_guard = ComGuard;

        // Step 2: Create IUIAutomation instance (type-safe)
        let automation: IUIAutomation =
            match CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) {
                Ok(a) => a,
                Err(e) => {
                    tracing::debug!(error = %e, "CoCreateInstance(CUIAutomation) failed");
                    return None;
                }
            };

        // Step 3: GetFocusedElement
        let element: IUIAutomationElement = match automation.GetFocusedElement() {
            Ok(el) => el,
            Err(e) => {
                tracing::debug!(error = %e, "GetFocusedElement returned no element");
                return None;
            }
        };

        let kind = element.CurrentControlType().ok().map(|id| id.0);
        let rect = element.CurrentBoundingRectangle().ok().map(bounds);
        let fields = kind
            .zip(rect)
            .filter(|_| level != PiiFilterLevel::Strict)
            .and_then(|(id, bounds)| {
                let source = NativeFocus::new(&automation, &element)?;
                read_focused(&source, id, bounds, level)
            })
            .unwrap_or_default();
        Some(RawFocusedElement {
            role: kind
                .map(control_type_to_role)
                .unwrap_or("Unknown")
                .to_string(),
            name: fields.name,
            value: fields.value,
            position: rect.and_then(Bounds::position),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    use windows::core::w;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, PeekMessageW, MSG, PM_REMOVE, WS_CHILD,
        WS_EX_NOACTIVATE, WS_POPUP, WS_VISIBLE,
    };

    struct Hidden(HWND);

    impl Drop for Hidden {
        fn drop(&mut self) {
            // SAFETY: This thread owns the hidden parent and all of its children.
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }

    #[test]
    fn native_cache_and_value_pattern_on_our_own_hidden_edit() {
        let _lock = super::super::tests::CIRCUIT_TEST.blocking_lock();
        // SAFETY: Static classes and strings. The parent is never shown or
        // activated. Its child is destroyed with it on this thread.
        let (parent, edit) = unsafe {
            let parent = Hidden(
                CreateWindowExW(
                    WS_EX_NOACTIVATE,
                    w!("STATIC"),
                    w!(""),
                    WS_POPUP,
                    0,
                    0,
                    300,
                    60,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap(),
            );
            let edit = CreateWindowExW(
                WS_EX_NOACTIVATE,
                w!("EDIT"),
                w!("USD -10.07"),
                WS_CHILD | WS_VISIBLE,
                0,
                0,
                240,
                30,
                Some(parent.0),
                None,
                None,
                None,
            )
            .unwrap();
            assert!(!IsWindowVisible(edit).as_bool());
            (parent, edit.0 as usize)
        };
        let client = std::thread::spawn(move || {
            // SAFETY: A dedicated MTA client observes only the test-owned
            // handle. Never ask for the user's focused element or its name.
            unsafe {
                let hr = windows_sys::Win32::System::Com::CoInitializeEx(
                    ptr::null(),
                    windows_sys::Win32::System::Com::COINIT_MULTITHREADED as u32,
                );
                assert!(hr >= 0);
                let _guard = ComGuard;
                let automation: IUIAutomation =
                    CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).unwrap();
                let hwnd = HWND(edit as *mut _);
                let mut owner = 0;
                assert_ne!(GetWindowThreadProcessId(hwnd, Some(&mut owner)), 0);
                assert_eq!(owner, std::process::id());
                let element = automation.ElementFromHandle(hwnd).unwrap();
                let source = NativeFocus::new(&automation, &element).unwrap();
                let cached = automation
                    .ElementFromHandleBuildCache(hwnd, &source.request)
                    .unwrap();
                assert_eq!(cached.CachedNativeWindowHandle().unwrap(), hwnd);
                assert_eq!(cached.CachedProcessId().unwrap() as u32, std::process::id());
                assert!(!cached.CachedIsPassword().unwrap().as_bool());
                assert!(!cached.CachedHasKeyboardFocus().unwrap().as_bool());
                let value = source.read(ReadKind::Value).unwrap();
                assert_eq!(value.to_string(), "USD -10.07");
            }
        });
        let start = Instant::now();
        while !client.is_finished() {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "UIA test client did not finish"
            );
            let mut msg = MSG::default();
            // SAFETY: Pump only messages for our hidden window and its children.
            unsafe {
                while PeekMessageW(&mut msg, Some(parent.0), 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        client.join().unwrap();
    }
}
