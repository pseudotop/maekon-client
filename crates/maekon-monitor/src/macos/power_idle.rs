//! Zero-fork macOS power and idle-time FFI sensors (ADR-020 public framework
//! symbols only, with strict CoreFoundation RAII `CFRelease` guards).
//!
//! - Idle time uses CoreGraphics `CGEventSourceSecondsSinceLastEventType`
//!   instead of spawning `ioreg`.
//! - Power status uses IOKit `IOPSCopyPowerSourcesInfo` /
//!   `IOPSCopyPowerSourcesList` / `IOPSGetPowerSourceDescription` /
//!   `IOPSGetProvidingPowerSourceType`, falling back to `pmset -g batt` only
//!   when IOKit returns null or an empty power-source array (e.g. a VM without
//!   a virtual SMC battery).
//!
//! Functions here are annotated with `#[mutants::skip]` (#8685) because this
//! macOS-only module is cfg-elided on the Linux changed-line mutation lane;
//! all pure interpretation logic lives in `cfg`-free `crate::power_parse` and
//! remains measured there.

use crate::error::MonitorError;
use crate::power_parse::{
    clamp_idle_duration, interpret_iokit_power_sources, parse_pmset_batt_output,
    NativePowerDecision, RawPowerSourceEntry,
};
use core_foundation::array::CFArray;
use core_foundation::base::{CFType, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::{CFString, CFStringRef};
use maekon_core::models::system::PowerStatus;
use std::time::Duration;
use tokio::process::Command;
use tokio::time::timeout;
use tracing::{debug, warn};

/// Bare tool name resolved via [`crate::trusted_binary::resolve_trusted_binary`]
/// when IOKit returns null or an empty power-source array.
pub(super) const PMSET_TOOL: &str = "pmset";

/// `kCGEventSourceStateCombinedSessionState` from `<CoreGraphics/CGEventSource.h>`.
const K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION_STATE: i32 = 0;

/// `kCGAnyInputEventType` (`~0` = `u32::MAX`) from `<CoreGraphics/CGEventTypes.h>`.
const K_CG_ANY_INPUT_EVENT_TYPE: u32 = u32::MAX;

// Public CoreGraphics FFI for zero-fork user idle time.
#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventSourceSecondsSinceLastEventType(state_id: i32, event_type: u32) -> f64;
}

// Public IOKit PowerSources FFI for zero-fork battery / AC status (ADR-020).
#[link(name = "IOKit", kind = "framework")]
extern "C" {
    /// Returns a `CFTypeRef` power-sources snapshot (Create Rule — caller owns).
    fn IOPSCopyPowerSourcesInfo() -> CFTypeRef;
    /// Returns a `CFArrayRef` of opaque power-source handles (Create Rule — caller owns).
    fn IOPSCopyPowerSourcesList(blob: CFTypeRef) -> CFTypeRef;
    /// Returns a `CFDictionaryRef` describing one power source (Get Rule — borrowed from `blob`).
    fn IOPSGetPowerSourceDescription(blob: CFTypeRef, ps: CFTypeRef) -> CFTypeRef;
    /// Returns a `CFStringRef` naming the active providing power source (Get Rule — borrowed).
    fn IOPSGetProvidingPowerSourceType(snapshot: CFTypeRef) -> CFStringRef;
}

/// Query macOS idle duration without spawning any subprocess, clamped to a
/// non-negative `Duration`.
#[mutants::skip]
pub fn get_idle_duration_macos() -> Option<Duration> {
    // SAFETY: CoreGraphics public query taking two scalar arguments and
    // returning a `CFTimeInterval` (`f64`) with no heap ownership transfer.
    let seconds = unsafe {
        CGEventSourceSecondsSinceLastEventType(
            K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION_STATE,
            K_CG_ANY_INPUT_EVENT_TYPE,
        )
    };
    clamp_idle_duration(seconds)
}

/// Async entry point used by [`crate::idle::get_idle_time`]. Returns whole
/// idle seconds via zero-fork CoreGraphics FFI.
#[mutants::skip]
pub async fn get_idle_time_macos() -> Option<u64> {
    get_idle_duration_macos().map(|duration| duration.as_secs())
}

/// Query macOS power status via native IOKit PowerSources FFI, falling back to
/// `pmset -g batt` only when IOKit returns null or an empty power-source array.
#[mutants::skip]
pub async fn current_power_status_macos() -> Result<PowerStatus, MonitorError> {
    let native_decision = tokio::task::spawn_blocking(read_iokit_power_decision)
        .await
        .unwrap_or_else(|join_err| {
            warn!("native IOKit power-status task panicked/cancelled: {join_err}");
            NativePowerDecision::FallbackToPmset
        });

    match native_decision {
        NativePowerDecision::Resolved(status) => Ok(status),
        NativePowerDecision::FallbackToPmset => {
            debug!("IOKit power sources empty or unavailable; falling back to pmset -g batt");
            current_power_status_via_pmset().await
        }
    }
}

/// Read IOKit power-sources dictionaries under strict RAII `CFRelease` guards
/// (`CFType::wrap_under_create_rule`) and delegate interpretation to the
/// `cfg`-free [`interpret_iokit_power_sources`] decision function.
#[mutants::skip]
fn read_iokit_power_decision() -> NativePowerDecision {
    // SAFETY: `IOPSCopyPowerSourcesInfo` follows the CoreFoundation Create Rule;
    // non-null results are wrapped immediately in `CFType::wrap_under_create_rule`
    // so `CFRelease` always runs on drop even on early return.
    let blob_ref = unsafe { IOPSCopyPowerSourcesInfo() };
    if blob_ref.is_null() {
        return interpret_iokit_power_sources(None, None);
    }
    let blob_guard = unsafe { CFType::wrap_under_create_rule(blob_ref) };

    // SAFETY: `IOPSGetProvidingPowerSourceType` follows the Get Rule and borrows
    // from `blob_guard`, which stays alive for the rest of this function.
    let providing_ref = unsafe { IOPSGetProvidingPowerSourceType(blob_guard.as_CFTypeRef()) };
    let providing_type = if providing_ref.is_null() {
        None
    } else {
        // SAFETY: `providing_ref` is a valid non-null `CFStringRef` borrowed via Get Rule.
        let s = unsafe { CFString::wrap_under_get_rule(providing_ref) };
        Some(s.to_string())
    };

    // SAFETY: `IOPSCopyPowerSourcesList` follows the Create Rule; wrap
    // immediately so `CFRelease` runs automatically on every exit path.
    let list_ref = unsafe { IOPSCopyPowerSourcesList(blob_guard.as_CFTypeRef()) };
    if list_ref.is_null() {
        return interpret_iokit_power_sources(providing_type.as_deref(), None);
    }
    let list_guard = unsafe { CFType::wrap_under_create_rule(list_ref) };
    let Some(list) = list_guard.downcast::<CFArray>() else {
        return interpret_iokit_power_sources(providing_type.as_deref(), None);
    };

    let mut entries = Vec::with_capacity(list.len() as usize);
    for item in list.iter() {
        // SAFETY: `*item` is an opaque power-source handle owned by `list_guard`;
        // `IOPSGetPowerSourceDescription` follows the Get Rule and borrows from
        // `blob_guard`.
        let desc_ref = unsafe { IOPSGetPowerSourceDescription(blob_guard.as_CFTypeRef(), *item) };
        if desc_ref.is_null() {
            continue;
        }
        let desc_cf = unsafe { CFType::wrap_under_get_rule(desc_ref) };
        if let Some(dict) = desc_cf.downcast::<CFDictionary>() {
            entries.push(extract_raw_power_source_entry(&dict));
        }
    }

    interpret_iokit_power_sources(providing_type.as_deref(), Some(&entries))
}

#[mutants::skip]
fn extract_raw_power_source_entry(dict: &CFDictionary) -> RawPowerSourceEntry {
    RawPowerSourceEntry {
        power_source_state: cf_dict_string_by_str(dict, "Power Source State"),
        current_capacity: cf_dict_f64_by_str(dict, "Current Capacity"),
        max_capacity: cf_dict_f64_by_str(dict, "Max Capacity"),
        is_present: cf_dict_bool_by_str(dict, "Is Present"),
        source_type: cf_dict_string_by_str(dict, "Type"),
    }
}

#[mutants::skip]
fn cf_dict_value_by_str(dict: &CFDictionary, key: &str) -> Option<CFType> {
    let cf_key = CFString::new(key);
    let value = dict.find(cf_key.as_CFTypeRef())?;
    // SAFETY: the dictionary owns the value; wrapping under Get Rule balances refcount.
    Some(unsafe { CFType::wrap_under_get_rule(*value) })
}

#[mutants::skip]
fn cf_dict_string_by_str(dict: &CFDictionary, key: &str) -> Option<String> {
    cf_dict_value_by_str(dict, key)?
        .downcast::<CFString>()
        .map(|s| s.to_string())
}

#[mutants::skip]
fn cf_dict_f64_by_str(dict: &CFDictionary, key: &str) -> Option<f64> {
    cf_dict_value_by_str(dict, key)?
        .downcast::<CFNumber>()
        .and_then(|n| n.to_f64())
}

#[mutants::skip]
fn cf_dict_bool_by_str(dict: &CFDictionary, key: &str) -> Option<bool> {
    let cf = cf_dict_value_by_str(dict, key)?;
    if let Some(b) = cf.downcast::<CFBoolean>() {
        return Some(b == CFBoolean::true_value());
    }
    cf.downcast::<CFNumber>()
        .and_then(|n| n.to_i64())
        .map(|v| v != 0)
}

/// Rare fallback for macOS hosts/VMs where IOKit exposes no power sources.
#[mutants::skip]
async fn current_power_status_via_pmset() -> Result<PowerStatus, MonitorError> {
    let pmset_path =
        crate::trusted_binary::resolve_trusted_binary(PMSET_TOOL).ok_or_else(|| {
            MonitorError::Internal(
                "pmset not found under the trusted directory allowlist".to_string(),
            )
        })?;

    let output = timeout(
        Duration::from_secs(2),
        Command::new(pmset_path)
            .kill_on_drop(true)
            .arg("-g")
            .arg("batt")
            .output(),
    )
    .await
    .map_err(|_| MonitorError::Internal("pmset power status timed out".to_string()))?
    .map_err(|e| MonitorError::Internal(format!("pmset execution failure: {e}")))?;

    if !output.status.success() {
        return Ok(PowerStatus::default());
    }

    Ok(parse_pmset_batt_output(&String::from_utf8_lossy(
        &output.stdout,
    )))
}
