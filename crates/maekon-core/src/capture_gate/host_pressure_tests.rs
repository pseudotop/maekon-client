use super::*;
use crate::config::{AppConfig, TrackingScheduleConfig, TrackingWindow, Weekday};
use chrono::{NaiveDate, TimeZone as _};

/// Default cadence for `StableWarning` and self CPU/leak caution.
const WARNING_CADENCE: BackpressureCadence = BackpressureCadence::ConservingCadence {
    multiplier: DEFAULT_STABLE_WARNING_MULTIPLIER,
    max_heavy_workers: DEFAULT_CONSERVING_MAX_HEAVY_WORKERS,
};

/// Default cadence for `Turbulent`.
const TURBULENT_CADENCE: BackpressureCadence = BackpressureCadence::ConservingCadence {
    multiplier: DEFAULT_TURBULENT_MULTIPLIER,
    max_heavy_workers: DEFAULT_CONSERVING_MAX_HEAVY_WORKERS,
};

fn snapshot_with(
    regime: HostPressureRegime,
    swapout_delta: u64,
    clock_jump_reset: bool,
) -> HostPressureSnapshot {
    HostPressureSnapshot {
        regime,
        swapout_delta,
        clock_jump_reset,
        ..Default::default()
    }
}

fn normal_snapshot() -> HostPressureSnapshot {
    snapshot_with(HostPressureRegime::Normal, 0, false)
}

fn fixed_monday(hour: u32, minute: u32) -> DateTime<Local> {
    let naive = NaiveDate::from_ymd_opt(2026, 12, 14)
        .unwrap()
        .and_hms_opt(hour, minute, 0)
        .unwrap();
    Local.from_local_datetime(&naive).earliest().unwrap()
}

fn screen_consent(granted: bool) -> ConsentPermissions {
    ConsentPermissions {
        screen_capture: granted,
        ..Default::default()
    }
}

#[test]
fn critical_swapout_defers_immediately_and_requires_full_confirm_recovery_window() {
    let mut machine = HostPressureBackpressureMachine::default();
    assert_eq!(machine.current_cadence(), BackpressureCadence::FullCadence);
    assert_eq!(machine.last_regime(), HostPressureRegime::Normal);
    assert_eq!(machine.recovery_ticks_remaining(), 0);

    // Normal -> Critical (swapout_delta > 0) transitions immediately.
    let crit = machine.observe(
        &snapshot_with(HostPressureRegime::Critical, 12, false),
        SelfBudgetSignal::default(),
    );
    assert_eq!(crit.cadence, BackpressureCadence::DeferHeavyKeepMetadata);
    assert_eq!(crit.regime, HostPressureRegime::Critical);
    assert_eq!(crit.recovery_ticks_remaining, 3);
    assert!(!crit.clock_jump_reset_applied);
    assert!(!crit.cadence.allows_heavy_work());
    assert_eq!(crit.cadence.max_heavy_workers(), 0);
    assert_eq!(crit.cadence.cadence_multiplier(), 1);
    assert_eq!(
        crit.cadence.kind(),
        BackpressureStateKind::DeferHeavyKeepMetadata
    );

    // Tick 1 of Normal: must NOT resume early.
    let r1 = machine.observe(&normal_snapshot(), SelfBudgetSignal::default());
    assert_eq!(r1.cadence, BackpressureCadence::DeferHeavyKeepMetadata);
    assert_eq!(r1.recovery_ticks_remaining, 2);

    // Tick 2 of Normal: still must NOT resume early.
    let r2 = machine.observe(&normal_snapshot(), SelfBudgetSignal::default());
    assert_eq!(r2.cadence, BackpressureCadence::DeferHeavyKeepMetadata);
    assert_eq!(r2.recovery_ticks_remaining, 1);

    // Interrupted by StableWarning before completing 3 healthy ticks: the healthy
    // streak restarts. The critical sample has left the 3-tick window, so the
    // cadence steps down to the warning level (#14632).
    let interrupted = machine.observe(
        &snapshot_with(HostPressureRegime::StableWarning, 0, false),
        SelfBudgetSignal::default(),
    );
    assert_eq!(interrupted.cadence, WARNING_CADENCE);
    assert_eq!(interrupted.recovery_ticks_remaining, 3);

    // Now feed 3 consecutive healthy ticks (Normal, QuietIo, Normal).
    assert_eq!(
        machine
            .observe(&normal_snapshot(), SelfBudgetSignal::default())
            .recovery_ticks_remaining,
        2
    );
    let quiet = machine.observe(
        &snapshot_with(HostPressureRegime::QuietIo, 0, false),
        SelfBudgetSignal::default(),
    );
    assert_eq!(quiet.cadence, WARNING_CADENCE);
    assert_eq!(quiet.recovery_ticks_remaining, 1);

    // 3rd consecutive healthy tick recovers cleanly to FullCadence.
    let recovered = machine.observe(&normal_snapshot(), SelfBudgetSignal::default());
    assert_eq!(recovered.cadence, BackpressureCadence::FullCadence);
    assert_eq!(recovered.recovery_ticks_remaining, 0);
    assert!(recovered.cadence.allows_heavy_work());
    assert_eq!(
        recovered.cadence.max_heavy_workers(),
        DEFAULT_FULL_MAX_HEAVY_WORKERS
    );
    assert_eq!(recovered.cadence.kind(), BackpressureStateKind::FullCadence);
}

/// #14632: a host that stays at a warning level after one critical sample used to
/// keep heavy work deferred until every signal was healthy again.
#[test]
fn milder_pressure_after_critical_steps_down_once_the_confirm_window_closes() {
    let healthy = SelfBudgetSignal::default();
    let leak = SelfBudgetSignal {
        leak_suspected: true,
        ..healthy
    };
    let cpu = SelfBudgetSignal {
        cpu_over_budget: true,
        ..healthy
    };
    for (regime, self_budget, settled) in [
        (HostPressureRegime::StableWarning, healthy, WARNING_CADENCE),
        (HostPressureRegime::Turbulent, healthy, TURBULENT_CADENCE),
        (HostPressureRegime::Normal, leak, WARNING_CADENCE),
        (HostPressureRegime::Normal, cpu, WARNING_CADENCE),
    ] {
        let case = format!("{regime:?} with {self_budget:?}");
        let milder = snapshot_with(regime, 0, false);
        let mut machine = HostPressureBackpressureMachine::default();
        machine.observe(
            &snapshot_with(HostPressureRegime::Critical, 0, false),
            healthy,
        );

        for tick in 1..DEFAULT_CONFIRM_RECOVERY_TICKS {
            assert_eq!(
                machine.observe(&milder, self_budget).cadence,
                BackpressureCadence::DeferHeavyKeepMetadata,
                "{case}: resumed on tick {tick}"
            );
        }
        for _ in 0..100 {
            let observation = machine.observe(&milder, self_budget);
            assert_eq!(observation.cadence, settled, "{case}");
            assert_eq!(
                observation.recovery_ticks_remaining,
                DEFAULT_CONFIRM_RECOVERY_TICKS
            );
        }
    }
}

#[test]
fn turbulent_steps_down_to_the_warning_cadence_after_the_confirm_window() {
    let mut machine = HostPressureBackpressureMachine::default();
    let warning = snapshot_with(HostPressureRegime::StableWarning, 0, false);
    machine.observe(
        &snapshot_with(HostPressureRegime::Turbulent, 0, false),
        SelfBudgetSignal::default(),
    );
    let cadences: Vec<_> = (0..4)
        .map(|_| {
            machine
                .observe(&warning, SelfBudgetSignal::default())
                .cadence
        })
        .collect();
    assert_eq!(
        cadences,
        [
            TURBULENT_CADENCE,
            TURBULENT_CADENCE,
            WARNING_CADENCE,
            WARNING_CADENCE
        ]
    );
}

/// Walks every 6-tick sequence of the four regimes. Heavy work is deferred exactly
/// while one of the last 3 samples was critical, so critical spikes closer together
/// than the window never toggle capture, and full cadence needs 3 healthy samples.
#[test]
fn every_short_sequence_follows_the_confirm_window() {
    const TICKS: u32 = 6;
    let regimes = [
        HostPressureRegime::Normal,
        HostPressureRegime::StableWarning,
        HostPressureRegime::Turbulent,
        HostPressureRegime::Critical,
    ];
    let window = usize::try_from(DEFAULT_CONFIRM_RECOVERY_TICKS).unwrap();
    for code in 0..regimes.len().pow(TICKS) {
        let sequence: Vec<_> = (0..TICKS)
            .map(|tick| regimes[code / regimes.len().pow(tick) % regimes.len()])
            .collect();
        let mut machine = HostPressureBackpressureMachine::default();
        for (tick, regime) in sequence.iter().enumerate() {
            let cadence = machine
                .observe(
                    &snapshot_with(*regime, 0, false),
                    SelfBudgetSignal::default(),
                )
                .cadence;
            let recent = &sequence[(tick + 1).saturating_sub(window)..=tick];
            assert_eq!(
                cadence.allows_heavy_work(),
                !recent.contains(&HostPressureRegime::Critical),
                "{sequence:?} at tick {tick}"
            );
            assert_eq!(
                cadence == BackpressureCadence::FullCadence,
                recent.iter().all(|r| *r == HostPressureRegime::Normal),
                "{sequence:?} at tick {tick}"
            );
        }
    }
}

#[test]
fn swapout_delta_or_self_rss_over_budget_forces_defer_even_under_normal_regime() {
    let mut machine = HostPressureBackpressureMachine::default();

    // Non-zero swapout_delta alone forces DeferHeavyKeepMetadata.
    let swap_obs = machine.observe(
        &snapshot_with(HostPressureRegime::Normal, 1, false),
        SelfBudgetSignal::default(),
    );
    assert_eq!(
        swap_obs.cadence,
        BackpressureCadence::DeferHeavyKeepMetadata
    );

    // Fresh machine: self RSS over budget alone forces DeferHeavyKeepMetadata.
    let mut rss_machine = HostPressureBackpressureMachine::default();
    let rss_obs = rss_machine.observe(
        &normal_snapshot(),
        SelfBudgetSignal {
            rss_over_budget: true,
            cpu_over_budget: false,
            leak_suspected: false,
        },
    );
    assert_eq!(rss_obs.cadence, BackpressureCadence::DeferHeavyKeepMetadata);
}

#[test]
fn conserving_cadence_escalates_from_warning_to_turbulent_to_critical_and_recovers() {
    let mut machine = HostPressureBackpressureMachine::new(BackpressureConfig {
        confirm_recovery_ticks: 2,
        stable_warning_multiplier: 2,
        turbulent_multiplier: 3,
        conserving_max_heavy_workers: 1,
    });

    let warn_obs = machine.observe(
        &snapshot_with(HostPressureRegime::StableWarning, 0, false),
        SelfBudgetSignal::default(),
    );
    assert_eq!(
        warn_obs.cadence,
        BackpressureCadence::ConservingCadence {
            multiplier: 2,
            max_heavy_workers: 1,
        }
    );
    assert_eq!(warn_obs.cadence.cadence_multiplier(), 2);
    assert_eq!(warn_obs.cadence.max_heavy_workers(), 1);
    assert!(warn_obs.cadence.allows_heavy_work());
    assert_eq!(
        warn_obs.cadence.kind(),
        BackpressureStateKind::ConservingCadence
    );

    // Escalation StableWarning -> Turbulent happens immediately.
    let turb_obs = machine.observe(
        &snapshot_with(HostPressureRegime::Turbulent, 0, false),
        SelfBudgetSignal::default(),
    );
    assert_eq!(
        turb_obs.cadence,
        BackpressureCadence::ConservingCadence {
            multiplier: 3,
            max_heavy_workers: 1,
        }
    );
    assert_eq!(turb_obs.cadence.cadence_multiplier(), 3);

    // 1 healthy tick is not enough to exit ConservingCadence.
    let h1 = machine.observe(&normal_snapshot(), SelfBudgetSignal::default());
    assert_eq!(
        h1.cadence,
        BackpressureCadence::ConservingCadence {
            multiplier: 3,
            max_heavy_workers: 1,
        }
    );
    assert_eq!(h1.recovery_ticks_remaining, 1);

    // 2nd consecutive healthy tick returns to FullCadence.
    let h2 = machine.observe(&normal_snapshot(), SelfBudgetSignal::default());
    assert_eq!(h2.cadence, BackpressureCadence::FullCadence);
    assert_eq!(h2.recovery_ticks_remaining, 0);

    // Self CPU over budget and leak_suspected each trigger ConservingCadence.
    let cpu_target = machine.classify_target(
        &normal_snapshot(),
        SelfBudgetSignal {
            rss_over_budget: false,
            cpu_over_budget: true,
            leak_suspected: false,
        },
    );
    assert_eq!(
        cpu_target,
        BackpressureCadence::ConservingCadence {
            multiplier: 2,
            max_heavy_workers: 1,
        }
    );
    let leak_target = machine.classify_target(
        &normal_snapshot(),
        SelfBudgetSignal {
            rss_over_budget: false,
            cpu_over_budget: false,
            leak_suspected: true,
        },
    );
    assert_eq!(
        leak_target,
        BackpressureCadence::ConservingCadence {
            multiplier: 2,
            max_heavy_workers: 1,
        }
    );
}

#[test]
fn clock_jump_reset_clears_partial_recovery_streak_and_allows_immediate_escalation() {
    let mut machine = HostPressureBackpressureMachine::new(BackpressureConfig {
        confirm_recovery_ticks: 3,
        ..Default::default()
    });

    machine.observe(
        &snapshot_with(HostPressureRegime::Critical, 5, false),
        SelfBudgetSignal::default(),
    );
    // Two healthy ticks accumulate streak = 2 (1 tick left before recovery).
    machine.observe(&normal_snapshot(), SelfBudgetSignal::default());
    let before_sleep = machine.observe(&normal_snapshot(), SelfBudgetSignal::default());
    assert_eq!(before_sleep.recovery_ticks_remaining, 1);

    // Wake after sleep: clock_jump_reset = true must reset healthy_streak to 0
    // so the machine does not exit backpressure on a stale pre-sleep streak.
    let wake = machine.observe(
        &snapshot_with(HostPressureRegime::Normal, 0, true),
        SelfBudgetSignal::default(),
    );
    assert!(wake.clock_jump_reset_applied);
    assert_eq!(wake.cadence, BackpressureCadence::DeferHeavyKeepMetadata);
    assert_eq!(wake.recovery_ticks_remaining, 3);

    // Stepping down to a warning level ignores pre-sleep samples as well: it takes
    // a full window of post-wake samples (#14632).
    let warning = snapshot_with(HostPressureRegime::StableWarning, 0, false);
    let wake_to_warning = machine.observe(
        &snapshot_with(HostPressureRegime::StableWarning, 0, true),
        SelfBudgetSignal::default(),
    );
    assert_eq!(
        wake_to_warning.cadence,
        BackpressureCadence::DeferHeavyKeepMetadata
    );
    for _ in 0..2 {
        assert_eq!(
            machine
                .observe(&warning, SelfBudgetSignal::default())
                .cadence,
            BackpressureCadence::DeferHeavyKeepMetadata
        );
    }
    assert_eq!(
        machine
            .observe(&warning, SelfBudgetSignal::default())
            .cadence,
        WARNING_CADENCE
    );

    // Fresh machine in FullCadence waking directly into Critical escalates immediately.
    let mut wake_crit = HostPressureBackpressureMachine::default();
    let escalated = wake_crit.observe(
        &snapshot_with(HostPressureRegime::Critical, 0, true),
        SelfBudgetSignal::default(),
    );
    assert!(escalated.clock_jump_reset_applied);
    assert_eq!(
        escalated.cadence,
        BackpressureCadence::DeferHeavyKeepMetadata
    );
    assert_eq!(escalated.recovery_ticks_remaining, 3);
}

#[test]
fn zero_recovery_ticks_and_zero_multiplier_clamp_safely() {
    let mut machine = HostPressureBackpressureMachine::new(BackpressureConfig {
        confirm_recovery_ticks: 0,
        stable_warning_multiplier: 0,
        turbulent_multiplier: 0,
        conserving_max_heavy_workers: 0,
    });
    let obs = machine.observe(
        &snapshot_with(HostPressureRegime::StableWarning, 0, false),
        SelfBudgetSignal::default(),
    );
    assert_eq!(
        obs.cadence,
        BackpressureCadence::ConservingCadence {
            multiplier: 1,
            max_heavy_workers: 1,
        }
    );
    assert_eq!(obs.recovery_ticks_remaining, 1);
    assert_eq!(
        BackpressureCadence::ConservingCadence {
            multiplier: 0,
            max_heavy_workers: 1,
        }
        .cadence_multiplier(),
        1
    );
    let rec = machine.observe(&normal_snapshot(), SelfBudgetSignal::default());
    assert_eq!(rec.cadence, BackpressureCadence::FullCadence);
}

#[test]
fn monitor_tick_with_backpressure_stretches_conserving_and_preserves_metadata_under_defer() {
    // FullCadence delegates identically to baseline.
    let full = decide_monitor_tick_with_backpressure(1, 0, false, BackpressureCadence::FullCadence);
    assert_eq!(
        full,
        MonitorTickDecision {
            process: true,
            skip_expensive: false,
        }
    );

    // ConservingCadence with multiplier=2 runs every 2nd tick when active.
    let conserving = BackpressureCadence::ConservingCadence {
        multiplier: 2,
        max_heavy_workers: 1,
    };
    assert_eq!(
        decide_monitor_tick_with_backpressure(0, 0, false, conserving),
        MonitorTickDecision {
            process: true,
            skip_expensive: false,
        }
    );
    assert_eq!(
        decide_monitor_tick_with_backpressure(1, 0, false, conserving),
        MonitorTickDecision {
            process: false,
            skip_expensive: false,
        }
    );
    // ConservingCadence + idle (5s * 2 = 10s).
    assert!(!decide_monitor_tick_with_backpressure(5, 30, false, conserving).process);
    assert!(decide_monitor_tick_with_backpressure(10, 30, false, conserving).process);
    // ConservingCadence + battery saver (3s * 2 = 6s, skip_expensive=true).
    let bat = decide_monitor_tick_with_backpressure(6, 0, true, conserving);
    assert_eq!(
        bat,
        MonitorTickDecision {
            process: true,
            skip_expensive: true,
        }
    );
    assert!(!decide_monitor_tick_with_backpressure(3, 0, true, conserving).process);
    // ConservingCadence + idle + battery saver (max(5, 3) * 2 = 10s).
    assert!(!decide_monitor_tick_with_backpressure(6, 30, true, conserving).process);
    assert!(decide_monitor_tick_with_backpressure(10, 30, true, conserving).process);

    // DeferHeavyKeepMetadata preserves lightweight metadata ticks (process=true)
    // while forcing skip_expensive=true.
    let defer = decide_monitor_tick_with_backpressure(
        1,
        0,
        false,
        BackpressureCadence::DeferHeavyKeepMetadata,
    );
    assert_eq!(
        defer,
        MonitorTickDecision {
            process: true,
            skip_expensive: true,
        }
    );
}

#[test]
fn fail_closed_privacy_invariant_under_full_cadence_positive_and_negative_controls() {
    let base_cfg = AppConfig::default_config();
    let granted = screen_consent(true);
    let now = fixed_monday(10, 0);

    // Positive control: all privacy gates open + not excluded + FullCadence => allowed.
    assert!(heavy_capture_permitted_with_backpressure(
        &base_cfg,
        &granted,
        false,
        false,
        false,
        now,
        BackpressureCadence::FullCadence,
    ));
    assert!(metadata_capture_permitted_with_backpressure(
        &base_cfg,
        &granted,
        false,
        false,
        now,
        BackpressureCadence::DeferHeavyKeepMetadata,
    ));

    // Negative control 1: DeferHeavyKeepMetadata blocks heavy capture while keeping metadata.
    assert!(!heavy_capture_permitted_with_backpressure(
        &base_cfg,
        &granted,
        false,
        false,
        false,
        now,
        BackpressureCadence::DeferHeavyKeepMetadata,
    ));

    // Negative control 2: missing consent (CONS-PC02) fails closed even under FullCadence.
    assert!(!heavy_capture_permitted_with_backpressure(
        &base_cfg,
        &screen_consent(false),
        false,
        false,
        false,
        now,
        BackpressureCadence::FullCadence,
    ));
    assert!(!metadata_capture_permitted_with_backpressure(
        &base_cfg,
        &screen_consent(false),
        false,
        false,
        now,
        BackpressureCadence::FullCadence,
    ));

    // Negative control 3: privacy mode (#13865) fails closed even under FullCadence.
    let mut privacy_cfg = base_cfg.clone();
    privacy_cfg.vision.privacy_mode = true;
    assert!(!heavy_capture_permitted_with_backpressure(
        &privacy_cfg,
        &granted,
        false,
        false,
        false,
        now,
        BackpressureCadence::FullCadence,
    ));
    assert!(!metadata_capture_permitted_with_backpressure(
        &privacy_cfg,
        &granted,
        false,
        false,
        now,
        BackpressureCadence::FullCadence,
    ));

    // Negative control 4: excluded app fails closed for heavy capture even under FullCadence.
    assert!(!heavy_capture_permitted_with_backpressure(
        &base_cfg,
        &granted,
        false,
        false,
        true,
        now,
        BackpressureCadence::FullCadence,
    ));

    // Negative control 5: outside active hours fails closed even under FullCadence.
    let mut hours_cfg = base_cfg.clone();
    hours_cfg.schedule.active_hours_enabled = true;
    hours_cfg.schedule.active_start_hour = 13;
    hours_cfg.schedule.active_end_hour = 17;
    hours_cfg.schedule.active_days = vec![Weekday::Mon];
    assert!(!heavy_capture_permitted_with_backpressure(
        &hours_cfg,
        &granted,
        false,
        false,
        false,
        now,
        BackpressureCadence::FullCadence,
    ));

    // Negative control 6: outside tracking schedule window fails closed.
    let mut ts_cfg = base_cfg.clone();
    ts_cfg.tracking_schedule = TrackingScheduleConfig {
        enabled: true,
        timezone: "Local".to_string(),
        windows: vec![TrackingWindow {
            start: "14:00".to_string(),
            end: "18:00".to_string(),
            days_of_week: vec![Weekday::Mon],
            label: "afternoon".to_string(),
        }],
    };
    assert!(!heavy_capture_permitted_with_backpressure(
        &ts_cfg,
        &granted,
        false,
        false,
        false,
        now,
        BackpressureCadence::FullCadence,
    ));

    // Negative control 7: user pause and battery saver pause fail closed.
    assert!(!heavy_capture_permitted_with_backpressure(
        &base_cfg,
        &granted,
        true,
        false,
        false,
        now,
        BackpressureCadence::FullCadence,
    ));
    let mut bat_cfg = base_cfg;
    bat_cfg.schedule.pause_on_battery_saver = true;
    assert!(!heavy_capture_permitted_with_backpressure(
        &bat_cfg,
        &granted,
        false,
        true,
        false,
        now,
        BackpressureCadence::FullCadence,
    ));
}
