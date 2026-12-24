//! Platform-neutral host memory-pressure regime classifier and sleep/wake
//! clock-jump discontinuity detector.
//!
//! All classification and baseline-reset logic here is 100% `cfg`-free pure
//! Rust so every boundary, clock-jump reset, and falsification test executes on
//! Linux, macOS, and Windows CI alike.

#[cfg(test)]
mod tests;

use chrono::{DateTime, Utc};
use maekon_core::models::system::{HostPressureRegime, HostPressureSnapshot};
use std::time::{Duration, Instant, SystemTime};

/// Maximum wall-clock vs monotonic divergence allowed before treating the
/// interval as a sleep/wake discontinuity and resetting counter baselines.
pub const CLOCK_JUMP_DIVERGENCE_THRESHOLD: Duration = Duration::from_secs(5);

/// Kernel VM pressure level constants matching macOS `kern.memorystatus_vm_pressure_level`.
pub const VM_PRESSURE_LEVEL_NORMAL: u32 = 1;
pub const VM_PRESSURE_LEVEL_WARNING: u32 = 2;
pub const VM_PRESSURE_LEVEL_CRITICAL: u32 = 4;

/// Available-memory headroom ratios used for regime classification.
pub const CRITICAL_AVAILABLE_RATIO: f32 = 0.05;
pub const WARNING_AVAILABLE_RATIO: f32 = 0.15;
pub const QUIET_IO_AVAILABLE_RATIO: f32 = 0.30;

/// Per-interval counter delta thresholds distinguishing benign cache I/O from
/// active memory turbulence.
pub const TURBULENT_PAGEOUT_DELTA: u64 = 64;
pub const TURBULENT_COMPRESSOR_DELTA: u64 = 256;

/// Linux PSI stall percentages (`avg10`) mapped onto the 5-regime model.
pub const CRITICAL_PSI_FULL_AVG10: f32 = 10.0;
pub const TURBULENT_PSI_FULL_AVG10: f32 = 2.0;
pub const WARNING_PSI_SOME_AVG10: f32 = 10.0;
pub const QUIET_IO_PSI_SOME_AVG10: f32 = 1.0;

/// Raw kernel/OS memory and cumulative VM counters collected in one probe.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RawHostPressureSample {
    /// Total physical RAM in bytes.
    pub total_memory_bytes: u64,
    /// Immediately available or reclaimable memory headroom in bytes.
    pub available_bytes: u64,
    /// Active physical footprint or used memory in bytes.
    pub phys_footprint_bytes: u64,
    /// Swap currently in use in bytes.
    pub swap_used_bytes: u64,
    /// Total configured swap in bytes.
    pub swap_total_bytes: u64,
    /// Cumulative page-out or direct-reclaim counter.
    pub cumulative_pageouts: u64,
    /// Cumulative swap-out counter.
    pub cumulative_swapouts: u64,
    /// Cumulative compressor activity counter (compressions + decompressions / zswap).
    pub cumulative_compressor_events: u64,
    /// Kernel VM pressure level when exposed (`1=Normal`, `2=Warning`, `4=Critical`).
    pub vm_pressure_level: Option<u32>,
    /// Linux PSI `some avg10` memory stall percentage when available.
    pub psi_some_avg10: Option<f32>,
    /// Linux PSI `full avg10` memory stall percentage when available.
    pub psi_full_avg10: Option<f32>,
}

/// Previous sample baseline used to compute monotonic counter deltas and detect
/// sleep/wake clock discontinuities.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PressureBaseline {
    pub wall_time: SystemTime,
    pub monotonic_instant: Instant,
    pub cumulative_pageouts: u64,
    pub cumulative_swapouts: u64,
    pub cumulative_compressor_events: u64,
}

/// Compute `available_bytes / total_memory_bytes` clamped to `[0.0, 1.0]`.
#[must_use]
pub fn compute_available_ratio(available_bytes: u64, total_memory_bytes: u64) -> f32 {
    if total_memory_bytes == 0 {
        return 0.0;
    }
    ((available_bytes as f64) / (total_memory_bytes as f64)).clamp(0.0, 1.0) as f32
}

/// Detect sleep/wake or clock-step discontinuities between two consecutive probes.
///
/// Returns `true` when:
/// - `curr_wall` moved backward relative to `prev_wall` (NTP/manual clock step), or
/// - `wall_elapsed` exceeds `monotonic_elapsed` by strictly more than
///   [`CLOCK_JUMP_DIVERGENCE_THRESHOLD`] (5s), which happens across laptop sleep/wake
///   because `CLOCK_MONOTONIC` / `mach_absolute_time` pause during suspend.
#[must_use]
pub fn detect_clock_jump(
    prev_wall: SystemTime,
    curr_wall: SystemTime,
    monotonic_elapsed: Duration,
) -> bool {
    let Ok(wall_elapsed) = curr_wall.duration_since(prev_wall) else {
        return true;
    };
    wall_elapsed.saturating_sub(monotonic_elapsed) > CLOCK_JUMP_DIVERGENCE_THRESHOLD
}

/// Inputs evaluated by [`classify_host_pressure_regime`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PressureClassificationInput {
    pub total_memory_bytes: u64,
    pub available_ratio: f32,
    pub pageout_delta: u64,
    pub swapout_delta: u64,
    pub compressor_delta: u64,
    pub vm_pressure_level: Option<u32>,
    pub psi_some_avg10: Option<f32>,
    pub psi_full_avg10: Option<f32>,
}

/// Pure 5-regime classifier over instantaneous headroom, kernel VM/PSI levels,
/// and per-interval counter deltas.
///
/// Priority order (highest severity first):
/// 1. `Critical`: active swap-out (`swapout_delta > 0`), kernel critical level (`>= 4`),
///    severe PSI full stall (`>= 10%`), or critically low headroom (`<= 5%`).
/// 2. `Turbulent`: page-out surge (`>= 64`), compressor surge (`>= 256`), or moderate
///    PSI full stall (`>= 2%`).
/// 3. `StableWarning`: kernel warning level (`>= 2`), elevated PSI some stall (`>= 10%`),
///    or low headroom (`<= 15%`).
/// 4. `QuietIo`: benign file-cache tightening (`<= 30%`), minor non-turbulent page/compressor
///    activity (`> 0` with `swapout_delta == 0`), or mild PSI some stall (`>= 1%`).
/// 5. `Normal`: ample headroom and quiet VM counters.
#[must_use]
pub fn classify_host_pressure_regime(input: &PressureClassificationInput) -> HostPressureRegime {
    let has_memory_total = input.total_memory_bytes > 0;
    let psi_full = input.psi_full_avg10.filter(|v| v.is_finite() && *v >= 0.0);
    let psi_some = input.psi_some_avg10.filter(|v| v.is_finite() && *v >= 0.0);

    if input.swapout_delta > 0
        || input
            .vm_pressure_level
            .is_some_and(|lvl| lvl >= VM_PRESSURE_LEVEL_CRITICAL)
        || psi_full.is_some_and(|v| v >= CRITICAL_PSI_FULL_AVG10)
        || (has_memory_total && input.available_ratio <= CRITICAL_AVAILABLE_RATIO)
    {
        return HostPressureRegime::Critical;
    }

    if input.pageout_delta >= TURBULENT_PAGEOUT_DELTA
        || input.compressor_delta >= TURBULENT_COMPRESSOR_DELTA
        || psi_full.is_some_and(|v| v >= TURBULENT_PSI_FULL_AVG10)
    {
        return HostPressureRegime::Turbulent;
    }

    if input
        .vm_pressure_level
        .is_some_and(|lvl| lvl >= VM_PRESSURE_LEVEL_WARNING)
        || psi_some.is_some_and(|v| v >= WARNING_PSI_SOME_AVG10)
        || (has_memory_total && input.available_ratio <= WARNING_AVAILABLE_RATIO)
    {
        return HostPressureRegime::StableWarning;
    }

    if input.pageout_delta > 0
        || input.compressor_delta > 0
        || psi_some.is_some_and(|v| v >= QUIET_IO_PSI_SOME_AVG10)
        || (has_memory_total && input.available_ratio <= QUIET_IO_AVAILABLE_RATIO)
    {
        return HostPressureRegime::QuietIo;
    }

    HostPressureRegime::Normal
}

/// Pure transition step: turn a raw kernel sample and optional previous baseline
/// into a [`HostPressureSnapshot`] plus the updated [`PressureBaseline`].
#[must_use]
pub fn compute_pressure_snapshot(
    previous: Option<&PressureBaseline>,
    sample: RawHostPressureSample,
    curr_wall: SystemTime,
    curr_monotonic: Instant,
    timestamp: DateTime<Utc>,
) -> (HostPressureSnapshot, PressureBaseline) {
    let (pageout_delta, swapout_delta, compressor_delta, clock_jump_reset) = match previous {
        None => (0, 0, 0, false),
        Some(prev) => {
            let monotonic_elapsed =
                curr_monotonic.saturating_duration_since(prev.monotonic_instant);
            if detect_clock_jump(prev.wall_time, curr_wall, monotonic_elapsed) {
                // Sleep/wake or backward wall-clock jump: reset counter baselines
                // so post-wake page-in/swap bursts never false-trigger Critical.
                (0, 0, 0, true)
            } else {
                (
                    sample
                        .cumulative_pageouts
                        .saturating_sub(prev.cumulative_pageouts),
                    sample
                        .cumulative_swapouts
                        .saturating_sub(prev.cumulative_swapouts),
                    sample
                        .cumulative_compressor_events
                        .saturating_sub(prev.cumulative_compressor_events),
                    false,
                )
            }
        }
    };

    let available_bytes = sample.available_bytes.min(sample.total_memory_bytes);
    let available_ratio = compute_available_ratio(available_bytes, sample.total_memory_bytes);
    let regime = classify_host_pressure_regime(&PressureClassificationInput {
        total_memory_bytes: sample.total_memory_bytes,
        available_ratio,
        pageout_delta,
        swapout_delta,
        compressor_delta,
        vm_pressure_level: sample.vm_pressure_level,
        psi_some_avg10: sample.psi_some_avg10,
        psi_full_avg10: sample.psi_full_avg10,
    });

    let snapshot = HostPressureSnapshot {
        timestamp: Some(timestamp),
        available_ratio,
        available_bytes,
        total_memory_bytes: sample.total_memory_bytes,
        phys_footprint_bytes: sample.phys_footprint_bytes,
        swap_used_bytes: sample.swap_used_bytes,
        swap_total_bytes: sample.swap_total_bytes,
        pageout_delta,
        swapout_delta,
        compressor_delta,
        vm_pressure_level: sample.vm_pressure_level,
        psi_some_avg10: sample.psi_some_avg10,
        psi_full_avg10: sample.psi_full_avg10,
        clock_jump_reset,
        regime,
    };

    let next_baseline = PressureBaseline {
        wall_time: curr_wall,
        monotonic_instant: curr_monotonic,
        cumulative_pageouts: sample.cumulative_pageouts,
        cumulative_swapouts: sample.cumulative_swapouts,
        cumulative_compressor_events: sample.cumulative_compressor_events,
    };

    (snapshot, next_baseline)
}
