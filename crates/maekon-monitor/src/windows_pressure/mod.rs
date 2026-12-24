//! Windows host memory-pressure (`GlobalMemoryStatusEx`) and per-process
//! WorkingSet (`K32GetProcessMemoryInfo`) sensors.
//!
//! Pure conversion logic (`raw_sample_from_windows_memory_status`) is `cfg`-free
//! so unit tests and Linux changed-line mutation testing verify memory-load
//! mapping and pagefile clamping on every OS. Platform-only Win32 FFI lives in
//! `native.rs` (excluded from Linux mutants in `.cargo/mutants.toml`, matching
//! `#14116`).

#[cfg(target_os = "windows")]
mod native;

#[cfg(target_os = "windows")]
pub(crate) use native::{collect_raw_host_pressure_windows, process_working_set_windows};

use crate::host_pressure::{
    RawHostPressureSample, VM_PRESSURE_LEVEL_CRITICAL, VM_PRESSURE_LEVEL_NORMAL,
    VM_PRESSURE_LEVEL_WARNING,
};

/// Memory-load percentage thresholds (`MEMORYSTATUSEX.dwMemoryLoad`) mapped onto
/// the cross-platform VM pressure levels.
pub const WINDOWS_MEMORY_LOAD_WARNING: u32 = 85;
pub const WINDOWS_MEMORY_LOAD_CRITICAL: u32 = 95;

/// Convert raw fields from Win32 `MEMORYSTATUSEX` into a [`RawHostPressureSample`].
///
/// Pure `cfg`-free helper so Windows pagefile and pressure-level derivation are
/// unit-tested on Linux and macOS CI as well.
#[must_use]
pub fn raw_sample_from_windows_memory_status(
    memory_load_percent: u32,
    total_phys: u64,
    avail_phys: u64,
    total_page_file: u64,
    avail_page_file: u64,
) -> RawHostPressureSample {
    let available_bytes = avail_phys.min(total_phys);
    let phys_footprint_bytes = total_phys.saturating_sub(available_bytes);

    // On Windows, `ullTotalPageFile` is the total commit limit (RAM + pagefile).
    let swap_total_bytes = total_page_file.saturating_sub(total_phys);
    let total_committed = total_page_file.saturating_sub(avail_page_file);
    let swap_used_bytes = total_committed
        .saturating_sub(phys_footprint_bytes)
        .min(swap_total_bytes);

    let vm_pressure_level = if memory_load_percent >= WINDOWS_MEMORY_LOAD_CRITICAL {
        Some(VM_PRESSURE_LEVEL_CRITICAL)
    } else if memory_load_percent >= WINDOWS_MEMORY_LOAD_WARNING {
        Some(VM_PRESSURE_LEVEL_WARNING)
    } else {
        Some(VM_PRESSURE_LEVEL_NORMAL)
    };

    RawHostPressureSample {
        total_memory_bytes: total_phys,
        available_bytes,
        phys_footprint_bytes,
        swap_used_bytes,
        swap_total_bytes,
        cumulative_pageouts: 0,
        cumulative_swapouts: 0,
        cumulative_compressor_events: 0,
        vm_pressure_level,
        psi_some_avg10: None,
        psi_full_avg10: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1024 * 1024 * 1024;

    #[test]
    fn windows_memory_load_maps_normal_warning_and_critical_boundaries() {
        let normal =
            raw_sample_from_windows_memory_status(84, 16 * GIB, 8 * GIB, 20 * GIB, 11 * GIB);
        assert_eq!(normal.vm_pressure_level, Some(VM_PRESSURE_LEVEL_NORMAL));
        assert_eq!(normal.total_memory_bytes, 16 * GIB);
        assert_eq!(normal.available_bytes, 8 * GIB);
        assert_eq!(normal.phys_footprint_bytes, 8 * GIB);
        assert_eq!(normal.swap_total_bytes, 4 * GIB);
        assert_eq!(normal.swap_used_bytes, GIB);

        let warning =
            raw_sample_from_windows_memory_status(85, 16 * GIB, 2 * GIB, 20 * GIB, 4 * GIB);
        assert_eq!(warning.vm_pressure_level, Some(VM_PRESSURE_LEVEL_WARNING));

        let high_warning =
            raw_sample_from_windows_memory_status(94, 16 * GIB, GIB, 20 * GIB, 2 * GIB);
        assert_eq!(
            high_warning.vm_pressure_level,
            Some(VM_PRESSURE_LEVEL_WARNING)
        );

        let critical =
            raw_sample_from_windows_memory_status(95, 16 * GIB, 512 * 1024 * 1024, 20 * GIB, GIB);
        assert_eq!(critical.vm_pressure_level, Some(VM_PRESSURE_LEVEL_CRITICAL));
    }

    #[test]
    fn windows_conversion_clamps_avail_above_total_without_underflow() {
        let sample = raw_sample_from_windows_memory_status(10, 8 * GIB, 9 * GIB, 6 * GIB, 7 * GIB);
        assert_eq!(sample.available_bytes, 8 * GIB);
        assert_eq!(sample.phys_footprint_bytes, 0);
        assert_eq!(sample.swap_total_bytes, 0);
        assert_eq!(sample.swap_used_bytes, 0);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn live_windows_pressure_and_current_working_set_succeed() {
        let sample = collect_raw_host_pressure_windows().expect("GlobalMemoryStatusEx succeeds");
        assert!(sample.total_memory_bytes > 0);
        assert!(sample.available_bytes <= sample.total_memory_bytes);

        let ws = process_working_set_windows(std::process::id());
        assert!(ws.is_some_and(|bytes| bytes > 0));
        assert_eq!(process_working_set_windows(0), None);
    }
}
