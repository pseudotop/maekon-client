//! macOS active-window detection: native CoreGraphics CGWindowList + AXTitle
//! with circuit-broken `osascript` fallback.
//!
//! Functions in this module are annotated with `#[mutants::skip]` (#8685): the
//! changed-line mutation lane runs on Linux where `#[cfg(target_os = "macos")]`
//! modules are cfg-elided and every mutation would survive untested. macOS CI
//! compiles and unit-tests this module directly.

use crate::active_window_parse::parse_osascript_active_window;
use crate::circuit_breaker::CircuitBreaker;
use crate::error::MonitorError;
use crate::log_privacy::title_digest;
use core_foundation::array::CFArray;
use core_foundation::base::{CFType, TCFType};
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::CFString;
use core_graphics::window::{
    copy_window_info, kCGNullWindowID, kCGWindowBounds, kCGWindowIsOnscreen, kCGWindowLayer,
    kCGWindowListExcludeDesktopElements, kCGWindowListOptionOnScreenOnly, kCGWindowOwnerName,
    kCGWindowOwnerPID,
};
use maekon_core::models::context::{WindowBounds, WindowInfo};
use std::path::Path;
use std::time::Duration;
use tokio::process::Command;
use tokio::time::timeout;
use tracing::{debug, warn};

const SUBPROCESS_TIMEOUT_SECS: u64 = 5;

/// Bare tool name resolved via [`crate::trusted_binary::resolve_trusted_binary`]
/// (SEC-MON-01) at each spawn site rather than hard-coding literal `/usr/...`
/// paths.
pub(super) const OSASCRIPT_TOOL: &str = "osascript";

/// After this many consecutive timeouts, skip osascript entirely and return
/// `Ok(None)` until the counter is reset (e.g. after a successful call).
pub(super) const CIRCUIT_BREAKER_THRESHOLD: u32 = 3;

/// After the circuit breaker trips, only retry once every N calls to check
/// if the permission was granted in the meantime.
pub(super) const CIRCUIT_BREAKER_RETRY_INTERVAL: u32 = 60;

/// Circuit breaker to avoid spawning osascript every cycle when Accessibility
/// permission is missing. Shared `CircuitBreaker` struct (#7720 E6 consolidation).
pub(super) static OSASCRIPT_BREAKER: CircuitBreaker =
    CircuitBreaker::new(CIRCUIT_BREAKER_THRESHOLD, CIRCUIT_BREAKER_RETRY_INTERVAL);

/// Public entry point for active-window detection on macOS.
#[mutants::skip]
pub async fn get_active_window_macos() -> Result<Option<WindowInfo>, MonitorError> {
    let native = tokio::task::spawn_blocking(get_active_window_native)
        .await
        .unwrap_or_else(|join_err| {
            warn!("native active-window task panicked/cancelled: {join_err}");
            None
        });

    if let Some(window) = native {
        // Title is PII — log a content-free digest only (#5638).
        debug!(
            "active window (native): {} ({})",
            window.app_name,
            title_digest(&window.title)
        );
        return Ok(Some(window));
    }

    get_active_window_via_osascript().await
}

/// Native macOS active-window detection: CGWindowList for app/pid/bounds (no
/// permission) + Accessibility `AXTitle` for the window title.
#[mutants::skip]
fn get_active_window_native() -> Option<WindowInfo> {
    if !crate::macos_ax_ffi::is_process_trusted() {
        return None;
    }

    let front = frontmost_via_cgwindowlist()?;

    if is_own_app_name(&front.owner_name) {
        debug!("skipping own app window (native): {}", front.owner_name);
        return None;
    }
    if front.owner_pid > 0 && front.owner_pid == std::process::id() {
        debug!(
            "skipping own window by PID (native): {} (pid={})",
            front.owner_name, front.owner_pid
        );
        return None;
    }

    let title = title_via_ax(front.owner_pid).unwrap_or_default();

    Some(WindowInfo {
        title,
        app_name: front.owner_name,
        app_bundle_id: None,
        pid: front.owner_pid,
        bounds: front.bounds,
    })
}

/// Read the focused window's title for `pid` via the Accessibility API.
#[mutants::skip]
fn title_via_ax(pid: u32) -> Option<String> {
    if pid == 0 || pid > i32::MAX as u32 {
        return None;
    }
    crate::macos_ax_ffi::focused_window_title(pid as i32)
}

/// A single CGWindowList entry, reduced to the fields we need.
#[derive(Debug, Clone)]
pub(crate) struct RawCgWindow {
    pub(super) owner_name: String,
    pub(crate) owner_pid: u32,
    pub(super) layer: i64,
    pub(super) on_screen: bool,
    pub(crate) bounds: Option<WindowBounds>,
}

/// Enumerate all on-screen windows (front-to-back, desktop chrome excluded).
#[mutants::skip]
fn onscreen_windows() -> Option<Vec<RawCgWindow>> {
    let option = kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements;
    let info: CFArray = copy_window_info(option, kCGNullWindowID)?;

    let mut parsed: Vec<RawCgWindow> = Vec::with_capacity(info.len() as usize);
    for item in info.iter() {
        // SAFETY: the array owns each element; wrapping under the Get Rule
        // prevents over-releasing the array's element.
        let cf = unsafe { CFType::wrap_under_get_rule(*item) };
        if let Some(dict) = cf.downcast::<CFDictionary>() {
            if let Some(window) = parse_cg_window_entry(&dict) {
                parsed.push(window);
            }
        }
    }

    Some(parsed)
}

/// Query CGWindowList for the frontmost on-screen, layer-0 (normal) window.
#[mutants::skip]
pub(crate) fn frontmost_via_cgwindowlist() -> Option<RawCgWindow> {
    let parsed = onscreen_windows()?;
    pick_frontmost_layer_zero(&parsed).cloned()
}

/// Owner-app names of all normal (layer 0), on-screen windows.
#[mutants::skip]
pub fn visible_window_app_names() -> Vec<String> {
    let Some(windows) = onscreen_windows() else {
        return Vec::new();
    };
    let mut names: Vec<String> = Vec::new();
    for window in windows {
        if window.layer == 0
            && window.on_screen
            && !window.owner_name.is_empty()
            && !names.contains(&window.owner_name)
        {
            names.push(window.owner_name);
        }
    }
    names
}

/// Parse one CGWindowList CFDictionary entry into a [`RawCgWindow`].
#[mutants::skip]
fn parse_cg_window_entry(dict: &CFDictionary) -> Option<RawCgWindow> {
    // SAFETY: the kCGWindow* statics are CFStringRef constants exported by the
    // CoreGraphics framework. We only borrow them to build a lookup key.
    let owner_name = cf_dict_string(dict, unsafe { kCGWindowOwnerName }).unwrap_or_default();
    let owner_pid = cf_dict_i64(dict, unsafe { kCGWindowOwnerPID })
        .filter(|pid| *pid >= 0)
        .map(|pid| pid as u32)
        .unwrap_or(0);
    let layer = cf_dict_i64(dict, unsafe { kCGWindowLayer }).unwrap_or(i64::MAX);
    let on_screen = cf_dict_i64(dict, unsafe { kCGWindowIsOnscreen })
        .map(|v| v != 0)
        .unwrap_or(true);
    let bounds = cf_dict_subdict(dict, unsafe { kCGWindowBounds })
        .and_then(|b| parse_cg_window_bounds_dict(&b));

    Some(RawCgWindow {
        owner_name,
        owner_pid,
        layer,
        on_screen,
        bounds,
    })
}

/// Resolve a value pointer for a CoreGraphics `CFStringRef` key constant.
///
/// SAFETY: `key` must be a valid `CFStringRef` (one of the `kCGWindow*`
/// statics). Wrapping under the Get Rule keeps reference counts balanced.
#[mutants::skip]
unsafe fn cf_dict_value_for_cg_key(
    dict: &CFDictionary,
    key: core_foundation::string::CFStringRef,
) -> Option<CFType> {
    let key = CFString::wrap_under_get_rule(key);
    let value = dict.find(key.as_CFTypeRef())?;
    Some(CFType::wrap_under_get_rule(*value))
}

#[mutants::skip]
fn cf_dict_string(
    dict: &CFDictionary,
    key: core_foundation::string::CFStringRef,
) -> Option<String> {
    // SAFETY: `key` is a `kCGWindow*` framework static (valid CFStringRef).
    let cf = unsafe { cf_dict_value_for_cg_key(dict, key) }?;
    cf.downcast::<CFString>().map(|s| s.to_string())
}

#[mutants::skip]
fn cf_dict_i64(dict: &CFDictionary, key: core_foundation::string::CFStringRef) -> Option<i64> {
    // SAFETY: `key` is a `kCGWindow*` framework static (valid CFStringRef).
    let cf = unsafe { cf_dict_value_for_cg_key(dict, key) }?;
    cf.downcast::<CFNumber>().and_then(|n| n.to_i64())
}

#[mutants::skip]
fn cf_dict_subdict(
    dict: &CFDictionary,
    key: core_foundation::string::CFStringRef,
) -> Option<CFDictionary> {
    // SAFETY: `key` is a `kCGWindow*` framework static (valid CFStringRef).
    let cf = unsafe { cf_dict_value_for_cg_key(dict, key) }?;
    cf.downcast::<CFDictionary>()
}

/// Parse a CGWindowBounds CFDictionary (`{X, Y, Width, Height}` numbers) into
/// a [`WindowBounds`], or `None` when the rect is degenerate (zero area).
#[mutants::skip]
pub(super) fn parse_cg_window_bounds_dict(bounds: &CFDictionary) -> Option<WindowBounds> {
    let x = cf_dict_f64_by_str(bounds, "X")?;
    let y = cf_dict_f64_by_str(bounds, "Y")?;
    let width = cf_dict_f64_by_str(bounds, "Width")?;
    let height = cf_dict_f64_by_str(bounds, "Height")?;

    if width <= 0.0 || height <= 0.0 {
        return None;
    }

    Some(WindowBounds {
        x: x as i32,
        y: y as i32,
        width: width as u32,
        height: height as u32,
    })
}

#[mutants::skip]
fn cf_dict_f64_by_str(dict: &CFDictionary, key: &str) -> Option<f64> {
    let key = CFString::new(key);
    let value = dict.find(key.as_CFTypeRef())?;
    // SAFETY: the dictionary owns the value; Get Rule keeps the count balanced.
    let cf = unsafe { CFType::wrap_under_get_rule(*value) };
    cf.downcast::<CFNumber>().and_then(|n| n.to_f64())
}

/// Pick the frontmost normal (layer 0, on-screen, real PID) window from parsed
/// CGWindowList entries in front-to-back order.
#[mutants::skip]
pub(super) fn pick_frontmost_layer_zero(windows: &[RawCgWindow]) -> Option<&RawCgWindow> {
    windows
        .iter()
        .find(|w| w.on_screen && w.layer == 0 && w.owner_pid > 0)
}

/// Circuit-breaker retry gate for the osascript fallback.
#[mutants::skip]
pub(super) fn circuit_breaker_should_proceed() -> bool {
    OSASCRIPT_BREAKER.should_proceed()
}

/// Legacy osascript-based active-window detection kept as the fallback when
/// the native path returns `None`.
#[mutants::skip]
pub(super) async fn get_active_window_via_osascript() -> Result<Option<WindowInfo>, MonitorError> {
    if !circuit_breaker_should_proceed() {
        return Ok(None);
    }

    let osascript_path =
        crate::trusted_binary::resolve_trusted_binary(OSASCRIPT_TOOL).ok_or_else(|| {
            MonitorError::Internal(
                "osascript not found under the trusted directory allowlist".to_string(),
            )
        })?;

    let output = timeout(
        Duration::from_secs(SUBPROCESS_TIMEOUT_SECS),
        Command::new(osascript_path)
            .kill_on_drop(true)
            .arg("-e")
            .arg(
                r#"tell application "System Events"
            set fieldSeparator to ASCII character 31
            set frontApp to first application process whose frontmost is true
            set appName to name of frontApp
            set appPid to unix id of frontApp
            set appBundleId to ""
            try
                set appBundleId to bundle identifier of frontApp
            end try
            set winTitle to ""
            set winPos to {0, 0}
            set winSize to {0, 0}
            try
                set frontWin to front window of frontApp
                set winTitle to name of frontWin
                set winPos to position of frontWin
                set winSize to size of frontWin
            end try
            return appName & fieldSeparator & winTitle & fieldSeparator & (item 1 of winPos as integer) & fieldSeparator & (item 2 of winPos as integer) & fieldSeparator & (item 1 of winSize as integer) & fieldSeparator & (item 2 of winSize as integer) & fieldSeparator & (appPid as integer) & fieldSeparator & appBundleId
        end tell"#,
            )
            .output(),
    )
    .await;

    let output = match output {
        Ok(result) => {
            OSASCRIPT_BREAKER.record_success();
            result
                .map_err(|e| MonitorError::Internal(format!("osascript execution failure: {e}")))?
        }
        Err(_elapsed) => {
            OSASCRIPT_BREAKER.record_failure();
            if OSASCRIPT_BREAKER.failure_count() == CIRCUIT_BREAKER_THRESHOLD {
                warn!(
                    "osascript timed out {} consecutive times — circuit breaker engaged. \
                     Grant Accessibility permission in System Settings > Privacy & Security > Accessibility",
                    CIRCUIT_BREAKER_THRESHOLD
                );
            }
            return Err(MonitorError::Internal("osascript timed out".to_string()));
        }
    };

    if !output.status.success() {
        debug!("active window detection failure (osascript)");
        return Ok(None);
    }

    let raw_stdout = String::from_utf8_lossy(&output.stdout);
    let Some(parsed) = parse_osascript_active_window(&raw_stdout) else {
        return Ok(None);
    };

    if is_own_app_name(&parsed.app_name) {
        debug!(
            "skipping own app window: {} ({})",
            parsed.app_name,
            title_digest(&parsed.title)
        );
        return Ok(None);
    }
    if parsed.pid > 0 && parsed.pid == std::process::id() {
        debug!(
            "skipping own window by PID: {} ({}) (pid={})",
            parsed.app_name,
            title_digest(&parsed.title),
            parsed.pid
        );
        return Ok(None);
    }

    debug!(
        "active window: {} ({}) ({:?})",
        parsed.app_name,
        title_digest(&parsed.title),
        parsed
            .bounds
            .map(|b| format!("{}x{} at ({},{})", b.width, b.height, b.x, b.y))
    );

    Ok(Some(WindowInfo {
        title: parsed.title,
        app_name: parsed.app_name,
        app_bundle_id: parsed.bundle_id,
        pid: parsed.pid,
        bounds: parsed.bounds,
    }))
}

#[mutants::skip]
fn is_own_app_name(app_name: &str) -> bool {
    let current_exe = std::env::current_exe().ok();
    is_own_app_name_for_exe(app_name, current_exe.as_deref())
}

#[mutants::skip]
pub(super) fn is_own_app_name_for_exe(app_name: &str, current_exe: Option<&Path>) -> bool {
    let app_name = app_name.trim();
    if app_name.is_empty() {
        return false;
    }

    let Some(current_exe) = current_exe else {
        return matches!(app_name, "MAEKON" | "Maekon");
    };

    own_app_name_candidates(current_exe)
        .iter()
        .any(|candidate| candidate == app_name)
}

#[mutants::skip]
fn own_app_name_candidates(current_exe: &Path) -> Vec<String> {
    let mut candidates = Vec::new();

    if let Some(executable_name) = current_exe
        .file_stem()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
    {
        candidates.push(executable_name.to_string());
    }

    if let Some(bundle_name) = current_exe.components().find_map(|component| {
        component
            .as_os_str()
            .to_str()
            .and_then(|name| name.strip_suffix(".app"))
            .filter(|name| !name.is_empty())
            .map(ToString::to_string)
    }) {
        candidates.push(bundle_name);
    }

    candidates
}
