//! Unit tests for the macOS monitor submodules (compiled on `target_os = "macos"`).

use super::active_window::{
    circuit_breaker_should_proceed, get_active_window_via_osascript, is_own_app_name_for_exe,
    parse_cg_window_bounds_dict, pick_frontmost_layer_zero, RawCgWindow,
    CIRCUIT_BREAKER_RETRY_INTERVAL, CIRCUIT_BREAKER_THRESHOLD, OSASCRIPT_BREAKER, OSASCRIPT_TOOL,
};
use super::power_idle::PMSET_TOOL;
use super::{
    collect_raw_host_pressure_macos, get_active_window_macos, get_idle_time_macos,
    process_phys_footprint_macos,
};
use core_foundation::dictionary::CFDictionary as CFDict;
use core_foundation::number::CFNumber;
use core_foundation::string::CFString as CFStr;
use serial_test::serial;
use std::path::Path;

#[test]
fn subprocess_paths_resolve_absolute_under_trusted_allowlist() {
    // SEC-MON-01: base-OS fallback tools (osascript, pmset) must resolve to
    // absolute paths under the trusted-directory allowlist. `ioreg` was
    // retired when idle time moved to CoreGraphics FFI (#14404).
    for tool in [OSASCRIPT_TOOL, PMSET_TOOL] {
        let resolved = crate::trusted_binary::resolve_trusted_binary(tool)
            .unwrap_or_else(|| panic!("{tool} must resolve under the trusted allowlist"));
        assert!(resolved.is_absolute(), "{tool} path must be absolute");
    }
}

#[tokio::test]
#[serial]
async fn get_active_window_returns_result() {
    OSASCRIPT_BREAKER.record_success();
    let result = get_active_window_macos().await;
    let _ = result; // call returns without panic — contract verified
}

#[tokio::test]
async fn get_idle_time_returns_result() {
    let idle = get_idle_time_macos().await;
    if let Some(secs) = idle {
        assert!(secs < 86400 * 365);
    }
}

#[test]
fn current_process_phys_footprint_and_host_pressure_are_readable() {
    let footprint = process_phys_footprint_macos(std::process::id());
    assert!(
        footprint.is_some_and(|bytes| bytes > 0),
        "current process phys_footprint should be positive on macOS"
    );
    let sample = collect_raw_host_pressure_macos().expect("host pressure readable on macOS");
    assert!(sample.total_memory_bytes > 0);
    assert!(sample.available_bytes <= sample.total_memory_bytes);
}

const _: () = {
    assert!(CIRCUIT_BREAKER_THRESHOLD >= 2);
    assert!(CIRCUIT_BREAKER_THRESHOLD <= 10);
    assert!(CIRCUIT_BREAKER_RETRY_INTERVAL >= 10);
};

#[tokio::test]
#[serial]
async fn circuit_breaker_skips_when_tripped() {
    OSASCRIPT_BREAKER.set_failure_count(CIRCUIT_BREAKER_THRESHOLD);

    let result = get_active_window_via_osascript()
        .await
        .expect("tripped breaker must short-circuit to Ok");
    assert!(
        result.is_none(),
        "tripped breaker must skip osascript and yield None"
    );

    let count = OSASCRIPT_BREAKER.failure_count();
    assert!(count > CIRCUIT_BREAKER_THRESHOLD);

    OSASCRIPT_BREAKER.record_success();
}

#[test]
#[serial]
fn circuit_breaker_reset_on_zero() {
    OSASCRIPT_BREAKER.record_success();
    assert_eq!(OSASCRIPT_BREAKER.failure_count(), 0);
}

#[test]
fn own_app_name_detects_dev_bundle_name() {
    let exe = Path::new("/tmp/Maekon Dev.app/Contents/MacOS/maekon");
    assert!(is_own_app_name_for_exe("Maekon Dev", Some(exe)));
}

#[test]
fn own_app_name_detects_executable_name_from_bundle() {
    let exe = Path::new("/tmp/Maekon Dev.app/Contents/MacOS/maekon");
    assert!(is_own_app_name_for_exe("maekon", Some(exe)));
}

#[test]
fn own_app_name_does_not_skip_release_bundle_from_dev_bundle() {
    let exe = Path::new("/tmp/Maekon Dev.app/Contents/MacOS/maekon");
    assert!(!is_own_app_name_for_exe("Maekon", Some(exe)));
}

#[test]
fn own_app_name_keeps_legacy_names() {
    assert!(is_own_app_name_for_exe("MAEKON", None));
    assert!(is_own_app_name_for_exe("Maekon", None));
}

fn bounds_dict(x: f64, y: f64, w: f64, h: f64) -> CFDict {
    CFDict::from_CFType_pairs(&[
        (CFStr::new("X"), CFNumber::from(x)),
        (CFStr::new("Y"), CFNumber::from(y)),
        (CFStr::new("Width"), CFNumber::from(w)),
        (CFStr::new("Height"), CFNumber::from(h)),
    ])
    .into_untyped()
}

fn raw(owner: &str, pid: u32, layer: i64, on_screen: bool) -> RawCgWindow {
    RawCgWindow {
        owner_name: owner.to_string(),
        owner_pid: pid,
        layer,
        on_screen,
        bounds: None,
    }
}

#[test]
fn parse_bounds_dict_reads_all_four_fields() {
    let dict = bounds_dict(12.0, 34.0, 800.0, 600.0);
    let bounds = parse_cg_window_bounds_dict(&dict).expect("bounds present");
    assert_eq!(bounds.x, 12);
    assert_eq!(bounds.y, 34);
    assert_eq!(bounds.width, 800);
    assert_eq!(bounds.height, 600);
}

#[test]
fn parse_bounds_dict_truncates_fractional_coords() {
    let dict = bounds_dict(-5.9, 10.4, 1280.6, 720.2);
    let bounds = parse_cg_window_bounds_dict(&dict).expect("bounds present");
    assert_eq!(bounds.x, -5);
    assert_eq!(bounds.y, 10);
    assert_eq!(bounds.width, 1280);
    assert_eq!(bounds.height, 720);
}

#[test]
fn parse_bounds_dict_rejects_zero_area() {
    assert!(parse_cg_window_bounds_dict(&bounds_dict(0.0, 0.0, 0.0, 100.0)).is_none());
    assert!(parse_cg_window_bounds_dict(&bounds_dict(0.0, 0.0, 100.0, 0.0)).is_none());
}

#[test]
fn parse_bounds_dict_missing_key_is_none() {
    let dict = CFDict::from_CFType_pairs(&[
        (CFStr::new("X"), CFNumber::from(1.0)),
        (CFStr::new("Y"), CFNumber::from(2.0)),
    ])
    .into_untyped();
    assert!(parse_cg_window_bounds_dict(&dict).is_none());
}

#[test]
fn pick_frontmost_skips_non_zero_layers() {
    let windows = vec![
        raw("Menubar", 100, 25, true),
        raw("Dock", 101, 20, true),
        raw("Safari", 200, 0, true),
        raw("Finder", 300, 0, true),
    ];
    let front = pick_frontmost_layer_zero(&windows).expect("a layer-0 window");
    assert_eq!(front.owner_name, "Safari");
    assert_eq!(front.owner_pid, 200);
}

#[test]
fn pick_frontmost_requires_on_screen() {
    let windows = vec![raw("Hidden", 100, 0, false), raw("Visible", 200, 0, true)];
    let front = pick_frontmost_layer_zero(&windows).expect("an on-screen window");
    assert_eq!(front.owner_name, "Visible");
}

#[test]
fn pick_frontmost_requires_real_pid() {
    let windows = vec![raw("Phantom", 0, 0, true), raw("Real", 42, 0, true)];
    let front = pick_frontmost_layer_zero(&windows).expect("a real-pid window");
    assert_eq!(front.owner_pid, 42);
}

#[test]
fn pick_frontmost_none_when_no_normal_window() {
    let windows = vec![raw("Menubar", 100, 25, true), raw("Cursor", 101, 99, true)];
    assert!(pick_frontmost_layer_zero(&windows).is_none());
}

#[test]
fn pick_frontmost_empty_is_none() {
    assert!(pick_frontmost_layer_zero(&[]).is_none());
}

#[test]
#[serial]
fn circuit_breaker_retry_slot_claimed_only_once() {
    let retry_boundary = CIRCUIT_BREAKER_RETRY_INTERVAL;
    assert!(
        retry_boundary >= CIRCUIT_BREAKER_THRESHOLD,
        "test precondition: retry interval must be >= threshold"
    );

    OSASCRIPT_BREAKER.set_failure_count(retry_boundary);
    assert!(
        circuit_breaker_should_proceed(),
        "first caller at the retry boundary must claim the slot and proceed"
    );
    let after_first = OSASCRIPT_BREAKER.failure_count();
    assert_eq!(
        after_first,
        retry_boundary + 1,
        "counter must advance exactly one past the retry boundary"
    );
    assert!(
        !after_first.is_multiple_of(CIRCUIT_BREAKER_RETRY_INTERVAL),
        "counter ({after_first}) must not be a multiple of the retry interval \
         ({CIRCUIT_BREAKER_RETRY_INTERVAL}) after the slot is claimed"
    );
    assert!(
        !circuit_breaker_should_proceed(),
        "a caller arriving after the slot was claimed must short-circuit"
    );

    OSASCRIPT_BREAKER.record_success();
}
