//! Unit and falsification tests for the 5-regime host pressure classifier and
//! sleep/wake clock-jump discontinuity detector.

use super::*;

const GIB: u64 = 1024 * 1024 * 1024;

fn sample_with(
    available_gib: u64,
    total_gib: u64,
    pageouts: u64,
    swapouts: u64,
    compressor: u64,
    vm_level: Option<u32>,
) -> RawHostPressureSample {
    let total = total_gib * GIB;
    let available = available_gib * GIB;
    RawHostPressureSample {
        total_memory_bytes: total,
        available_bytes: available,
        phys_footprint_bytes: total.saturating_sub(available),
        swap_used_bytes: 0,
        swap_total_bytes: 4 * GIB,
        cumulative_pageouts: pageouts,
        cumulative_swapouts: swapouts,
        cumulative_compressor_events: compressor,
        vm_pressure_level: vm_level,
        psi_some_avg10: None,
        psi_full_avg10: None,
    }
}

fn healthy_input() -> PressureClassificationInput {
    PressureClassificationInput {
        total_memory_bytes: 16 * GIB,
        available_ratio: 0.50,
        pageout_delta: 0,
        swapout_delta: 0,
        compressor_delta: 0,
        vm_pressure_level: Some(VM_PRESSURE_LEVEL_NORMAL),
        psi_some_avg10: None,
        psi_full_avg10: None,
    }
}

#[test]
fn clock_jump_boundary_at_five_seconds_and_backward_wall_clock() {
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    // Exact 5s divergence is NOT a jump (strictly > 5s required).
    assert!(!detect_clock_jump(
        t0,
        t0 + Duration::from_secs(10),
        Duration::from_secs(5),
    ));
    // 5s + 1ms divergence IS a sleep/wake jump.
    assert!(detect_clock_jump(
        t0,
        t0 + Duration::from_millis(10_001),
        Duration::from_secs(5),
    ));
    // Backward wall clock IS a jump.
    assert!(detect_clock_jump(
        t0,
        t0 - Duration::from_secs(1),
        Duration::from_secs(1),
    ));
    // Normal synchronous tick (wall == monotonic) is NOT a jump.
    assert!(!detect_clock_jump(
        t0,
        t0 + Duration::from_secs(5),
        Duration::from_secs(5),
    ));
}

#[test]
fn sleep_wake_clock_jump_resets_deltas_and_prevents_false_critical() {
    let wall0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let mono0 = Instant::now();
    let ts = Utc::now();

    let first = sample_with(8, 16, 100, 10, 500, Some(VM_PRESSURE_LEVEL_NORMAL));
    let (snap1, base1) = compute_pressure_snapshot(None, first, wall0, mono0, ts);
    assert_eq!(snap1.regime, HostPressureRegime::Normal);
    assert!(!snap1.clock_jump_reset);
    assert_eq!(snap1.swapout_delta, 0);

    // Laptop slept for 120s (wall +120s, monotonic +0s) and accumulated massive
    // hibernation/wake pageouts and swapouts while waking in healthy RAM state.
    let post_wake = sample_with(8, 16, 5_000, 2_500, 10_000, Some(VM_PRESSURE_LEVEL_NORMAL));
    let (snap2, base2) = compute_pressure_snapshot(
        Some(&base1),
        post_wake,
        wall0 + Duration::from_secs(120),
        mono0,
        ts,
    );
    assert!(
        snap2.clock_jump_reset,
        "sleep/wake divergence must set clock_jump_reset = true"
    );
    assert_eq!(snap2.pageout_delta, 0);
    assert_eq!(snap2.swapout_delta, 0);
    assert_eq!(snap2.compressor_delta, 0);
    assert_eq!(
        snap2.regime,
        HostPressureRegime::Normal,
        "post-wake delta burst must NOT false-trigger Critical"
    );

    // Next normal tick after wake uses the reset baseline; a single real swapout
    // now triggers Critical cleanly.
    let real_swap = sample_with(8, 16, 5_000, 2_501, 10_000, Some(VM_PRESSURE_LEVEL_NORMAL));
    let (snap3, _) = compute_pressure_snapshot(
        Some(&base2),
        real_swap,
        wall0 + Duration::from_secs(122),
        mono0 + Duration::from_secs(2),
        ts,
    );
    assert!(!snap3.clock_jump_reset);
    assert_eq!(snap3.swapout_delta, 1);
    assert_eq!(snap3.regime, HostPressureRegime::Critical);
}

#[test]
fn backward_wall_clock_and_counter_wrap_never_underflow_or_false_trigger() {
    let wall0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let mono0 = Instant::now();
    let ts = Utc::now();

    let first = sample_with(8, 16, 500, 50, 900, Some(VM_PRESSURE_LEVEL_NORMAL));
    let (_, base1) = compute_pressure_snapshot(None, first, wall0, mono0, ts);

    // Backward NTP step must reset deltas even when counters jumped.
    let ntp_step = sample_with(8, 16, 900, 90, 1200, Some(VM_PRESSURE_LEVEL_NORMAL));
    let (snap_ntp, base2) = compute_pressure_snapshot(
        Some(&base1),
        ntp_step,
        wall0 - Duration::from_secs(2),
        mono0 + Duration::from_secs(1),
        ts,
    );
    assert!(snap_ntp.clock_jump_reset);
    assert_eq!(snap_ntp.swapout_delta, 0);
    assert_eq!(snap_ntp.regime, HostPressureRegime::Normal);

    // Decreasing counter (e.g. VM reset) saturates at zero without underflow.
    let wrapped = sample_with(8, 16, 10, 0, 5, Some(VM_PRESSURE_LEVEL_NORMAL));
    let (snap_wrap, _) = compute_pressure_snapshot(
        Some(&base2),
        wrapped,
        wall0,
        mono0 + Duration::from_secs(3),
        ts,
    );
    assert!(!snap_wrap.clock_jump_reset);
    assert_eq!(snap_wrap.pageout_delta, 0);
    assert_eq!(snap_wrap.swapout_delta, 0);
    assert_eq!(snap_wrap.compressor_delta, 0);
    assert_eq!(snap_wrap.regime, HostPressureRegime::Normal);
}

#[test]
fn distinguishes_benign_file_cache_from_turbulent_and_critical_swapout() {
    // Benign file cache: 25% available, minor page activity, zero swapout, normal VM level.
    let benign = PressureClassificationInput {
        available_ratio: 0.25,
        pageout_delta: 12,
        compressor_delta: 32,
        ..healthy_input()
    };
    assert_eq!(
        classify_host_pressure_regime(&benign),
        HostPressureRegime::QuietIo
    );

    // Ample headroom with zero activity -> Normal.
    assert_eq!(
        classify_host_pressure_regime(&healthy_input()),
        HostPressureRegime::Normal
    );

    // Warning VM level with calm deltas -> StableWarning.
    let stable_warning = PressureClassificationInput {
        available_ratio: 0.40,
        vm_pressure_level: Some(VM_PRESSURE_LEVEL_WARNING),
        ..healthy_input()
    };
    assert_eq!(
        classify_host_pressure_regime(&stable_warning),
        HostPressureRegime::StableWarning
    );

    // Pageout surge at exact threshold (64) vs one below (63).
    assert_eq!(
        classify_host_pressure_regime(&PressureClassificationInput {
            pageout_delta: 63,
            ..healthy_input()
        }),
        HostPressureRegime::QuietIo
    );
    assert_eq!(
        classify_host_pressure_regime(&PressureClassificationInput {
            pageout_delta: 64,
            ..healthy_input()
        }),
        HostPressureRegime::Turbulent
    );

    // Compressor surge at exact threshold (256) vs one below (255).
    assert_eq!(
        classify_host_pressure_regime(&PressureClassificationInput {
            compressor_delta: 255,
            ..healthy_input()
        }),
        HostPressureRegime::QuietIo
    );
    assert_eq!(
        classify_host_pressure_regime(&PressureClassificationInput {
            compressor_delta: 256,
            ..healthy_input()
        }),
        HostPressureRegime::Turbulent
    );

    // Active swapout (> 0) immediately escalates to Critical even at 50% available.
    assert_eq!(
        classify_host_pressure_regime(&PressureClassificationInput {
            swapout_delta: 1,
            ..healthy_input()
        }),
        HostPressureRegime::Critical
    );

    // Kernel critical level (4) escalates to Critical even with zero deltas.
    assert_eq!(
        classify_host_pressure_regime(&PressureClassificationInput {
            vm_pressure_level: Some(VM_PRESSURE_LEVEL_CRITICAL),
            ..healthy_input()
        }),
        HostPressureRegime::Critical
    );
}

#[test]
fn linux_psi_boundaries_classify_all_regimes_and_ignore_nan() {
    let base = PressureClassificationInput {
        vm_pressure_level: None,
        ..healthy_input()
    };
    assert_eq!(
        classify_host_pressure_regime(&PressureClassificationInput {
            psi_some_avg10: Some(f32::NAN),
            psi_full_avg10: Some(f32::NAN),
            ..base
        }),
        HostPressureRegime::Normal
    );
    // +INFINITY satisfies `>= 0.0` while failing `is_finite()`, killing `&& -> ||`.
    assert_eq!(
        classify_host_pressure_regime(&PressureClassificationInput {
            psi_some_avg10: Some(f32::INFINITY),
            psi_full_avg10: Some(0.0),
            ..base
        }),
        HostPressureRegime::Normal
    );
    assert_eq!(
        classify_host_pressure_regime(&PressureClassificationInput {
            psi_some_avg10: Some(0.0),
            psi_full_avg10: Some(f32::INFINITY),
            ..base
        }),
        HostPressureRegime::Normal
    );
    assert_eq!(
        classify_host_pressure_regime(&PressureClassificationInput {
            psi_some_avg10: Some(0.99),
            psi_full_avg10: Some(0.0),
            ..base
        }),
        HostPressureRegime::Normal
    );
    assert_eq!(
        classify_host_pressure_regime(&PressureClassificationInput {
            psi_some_avg10: Some(1.0),
            psi_full_avg10: Some(0.0),
            ..base
        }),
        HostPressureRegime::QuietIo
    );
    assert_eq!(
        classify_host_pressure_regime(&PressureClassificationInput {
            psi_some_avg10: Some(10.0),
            psi_full_avg10: Some(0.0),
            ..base
        }),
        HostPressureRegime::StableWarning
    );
    assert_eq!(
        classify_host_pressure_regime(&PressureClassificationInput {
            psi_some_avg10: Some(0.0),
            psi_full_avg10: Some(2.0),
            ..base
        }),
        HostPressureRegime::Turbulent
    );
    assert_eq!(
        classify_host_pressure_regime(&PressureClassificationInput {
            psi_some_avg10: Some(0.0),
            psi_full_avg10: Some(10.0),
            ..base
        }),
        HostPressureRegime::Critical
    );
}

#[test]
fn available_ratio_boundaries_and_zero_total_safety() {
    assert_eq!(compute_available_ratio(100, 0), 0.0);
    assert_eq!(compute_available_ratio(50, 100), 0.5);
    assert_eq!(compute_available_ratio(200, 100), 1.0);

    let base = PressureClassificationInput {
        vm_pressure_level: None,
        ..healthy_input()
    };

    // Zero total memory must not false-trigger Critical via available_ratio == 0.0.
    assert_eq!(
        classify_host_pressure_regime(&PressureClassificationInput {
            total_memory_bytes: 0,
            available_ratio: 0.0,
            ..base
        }),
        HostPressureRegime::Normal
    );
    // Exact boundary checks for headroom thresholds.
    assert_eq!(
        classify_host_pressure_regime(&PressureClassificationInput {
            available_ratio: 0.05,
            ..base
        }),
        HostPressureRegime::Critical
    );
    assert_eq!(
        classify_host_pressure_regime(&PressureClassificationInput {
            available_ratio: 0.15,
            ..base
        }),
        HostPressureRegime::StableWarning
    );
    assert_eq!(
        classify_host_pressure_regime(&PressureClassificationInput {
            available_ratio: 0.30,
            ..base
        }),
        HostPressureRegime::QuietIo
    );
    assert_eq!(
        classify_host_pressure_regime(&PressureClassificationInput {
            available_ratio: 0.31,
            ..base
        }),
        HostPressureRegime::Normal
    );
}
