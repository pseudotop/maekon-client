use chrono::Utc;
use maekon_core::models::agent_fleet::{
    AgentFleetRecord, AgentFleetSnapshot, AgentRunnerKind, QueueWaitReason,
};
use maekon_core::models::tiered_memory::AsymmetricLossWeights;
use maekon_core::models::work_session::AppCategory;

use super::agent_fleet_fusion::{
    fuse_foreground_and_fleet, AgentFleetContentionPattern, AgentFleetSegment,
    ForegroundFocusSnapshot,
};
use super::concurrency_simulator::{
    compute_reduction_bps, simulate_concurrency_policies, ConcurrencyPolicyKind,
};
use super::{GuiIntent, WorkflowIntelligence};

fn make_record(
    worktree_hash: &str,
    runner_kind: AgentRunnerKind,
    queue_wait_ms: u64,
    wait_reason: QueueWaitReason,
    active_workers: u16,
    bounded_backfill_hit: bool,
    singleflight_hit: bool,
) -> AgentFleetRecord {
    AgentFleetRecord {
        timestamp: Some(Utc::now()),
        worktree_hash: worktree_hash.to_string(),
        owner_hash: "fedcba9876543210".to_string(),
        runner_kind,
        peak_phys_footprint_bytes: 2 * 1024 * 1024 * 1024,
        queue_wait_ms,
        wait_reason,
        bounded_backfill_hit,
        singleflight_hit,
        prediction_error_ratio: 0.25,
        active_workers,
    }
}

#[test]
fn disabled_or_unconsented_snapshot_emits_no_pattern_or_signal() {
    let wf = WorkflowIntelligence::default();
    let disabled = AgentFleetSnapshot::disabled(true, false);
    let report = wf.fuse_agent_fleet_telemetry(&disabled, AsymmetricLossWeights::default());
    assert_eq!(report.pattern, AgentFleetContentionPattern::None);
    assert!(report.recommendations.is_empty());
    assert!(report.best_policy.is_none());
    assert!(report.playbook_signal.is_none());
    assert_eq!(report.background.record_count, 0);

    let empty = AgentFleetSnapshot::from_sanitized_records(0, false, Vec::new(), 2);
    let empty_report = wf.fuse_agent_fleet_telemetry(&empty, AsymmetricLossWeights::default());
    assert_eq!(empty_report.pattern, AgentFleetContentionPattern::None);
    assert_eq!(empty_report.background.dropped_tainted_records, 2);
    assert!(empty_report.playbook_signal.is_none());
}

#[test]
fn fuses_foreground_code_review_with_multi_worktree_memory_reservation_backlog() {
    let mut wf = WorkflowIntelligence::default();
    let now = Utc::now();
    wf.update_usage("Visual Studio Code", AppCategory::Development, 1200, now);
    let _ = wf.advance_workflow(
        "Visual Studio Code",
        AppCategory::Development,
        "Pull Request Review",
        Some("review diff approve"),
        now,
        0.3,
        300,
    );

    let fg = wf.foreground_focus_snapshot();
    assert_eq!(fg.dominant_intent, GuiIntent::Review);
    assert!(fg.review_active);
    assert!(fg.deep_work_active);
    assert!(fg.focus_relevance > 0.5);

    let records = vec![
        make_record(
            "1111111111111111",
            AgentRunnerKind::CargoTest,
            2000,
            QueueWaitReason::MemoryReservation,
            4,
            false,
            false,
        ),
        make_record(
            "2222222222222222",
            AgentRunnerKind::CargoBuild,
            1000,
            QueueWaitReason::MemoryReservation,
            2,
            false,
            false,
        ),
    ];
    let snapshot = AgentFleetSnapshot::from_sanitized_records(512, false, records, 0);
    let report = wf.fuse_agent_fleet_telemetry(&snapshot, AsymmetricLossWeights::default());

    assert_eq!(
        report.pattern,
        AgentFleetContentionPattern::MultiWorktreeMemoryBacklogDuringReview
    );
    assert_eq!(
        report.pattern.as_str(),
        "multi_worktree_memory_backlog_during_review"
    );
    assert_eq!(report.background.distinct_worktrees, 2);
    assert_eq!(report.background.memory_reservation_waits, 2);
    assert!((report.background.mean_prediction_error_ratio - 0.25).abs() < 1e-6);

    // WorkerSplitSingleJob: r1 active_workers=4 -> 75% clamped to 55% cut => 900ms;
    // r2 active_workers=2 -> 50% cut => 500ms; total projected=1400ms, saved=1600ms (5333 bps).
    let split = report
        .recommendations
        .iter()
        .find(|r| r.policy == ConcurrencyPolicyKind::WorkerSplitSingleJob)
        .expect("worker split recommendation");
    assert_eq!(split.baseline_queue_wait_ms, 3000);
    assert_eq!(split.projected_queue_wait_ms, 1400);
    assert_eq!(split.projected_wait_reduction_ms, 1600);
    assert_eq!(split.projected_wait_reduction_bps, 5333);
    assert!(split.projected_asymmetric_loss < split.baseline_asymmetric_loss);

    // BoundedBackfill: 65% of 3000 = 1950ms, saved=1050ms (3500 bps).
    let backfill = report
        .recommendations
        .iter()
        .find(|r| r.policy == ConcurrencyPolicyKind::BoundedBackfill)
        .expect("bounded backfill recommendation");
    assert_eq!(backfill.projected_queue_wait_ms, 1950);
    assert_eq!(backfill.projected_wait_reduction_ms, 1050);
    assert_eq!(backfill.projected_wait_reduction_bps, 3500);

    assert_eq!(
        report.best_policy,
        Some(ConcurrencyPolicyKind::WorkerSplitSingleJob)
    );
    let signal = report
        .playbook_signal
        .expect("actionable coaching signal must be emitted");
    assert!(signal.confidence >= 0.45 && signal.confidence <= 0.95);
    assert!(signal.description.contains("memory reservation backlog"));
    assert!(signal.description.contains("1600 ms"));
    assert!(
        !signal.description.to_lowercase().contains("kill"),
        "coaching advisory must remain strictly read-only and non-destructive"
    );
}

#[test]
fn excessive_parallel_workers_with_swap_pressure_prefers_worker_split_and_scales_with_asymmetric_weights(
) {
    let fg = ForegroundFocusSnapshot {
        dominant_intent: GuiIntent::Compose,
        deep_work_active: true,
        review_active: false,
        focus_relevance: 0.9,
    };
    let records = vec![
        make_record(
            "1111111111111111",
            AgentRunnerKind::CargoTest,
            2000,
            QueueWaitReason::SwapPressure,
            4,
            false,
            false,
        ),
        make_record(
            "2222222222222222",
            AgentRunnerKind::CargoMutants,
            1000,
            QueueWaitReason::WorkerLimit,
            2,
            false,
            false,
        ),
    ];
    let snapshot = AgentFleetSnapshot::from_sanitized_records(400, false, records, 0);

    let default_weights = AsymmetricLossWeights::default();
    let stricter_weights = AsymmetricLossWeights {
        w_interrupt: 12.0,
        ..default_weights
    };

    let report_default = fuse_foreground_and_fleet(fg, &snapshot, default_weights);
    let report_strict = fuse_foreground_and_fleet(fg, &snapshot, stricter_weights);

    assert_eq!(
        report_default.pattern,
        AgentFleetContentionPattern::ExcessiveParallelWorkerSwapContention
    );
    assert_eq!(
        report_default.pattern.as_str(),
        "excessive_parallel_worker_swap_contention"
    );
    assert_eq!(
        report_default.best_policy,
        Some(ConcurrencyPolicyKind::WorkerSplitSingleJob)
    );

    let top_default = &report_default.recommendations[0];
    let top_strict = &report_strict.recommendations[0];
    // Swap wait 2000 -> 900 (saved 1100, 1 swap avoided); worker limit 1000 -> 750 (saved 250).
    assert_eq!(top_default.projected_queue_wait_ms, 1650);
    assert_eq!(top_default.projected_wait_reduction_ms, 1350);
    assert_eq!(top_default.projected_wait_reduction_bps, 4500);
    assert_eq!(top_default.projected_swap_events_avoided, 1);

    let gain_default = top_default.baseline_asymmetric_loss - top_default.projected_asymmetric_loss;
    let gain_strict = top_strict.baseline_asymmetric_loss - top_strict.projected_asymmetric_loss;
    assert!(
        gain_strict > gain_default,
        "higher w_interrupt must amplify projected asymmetric-loss reduction during deep focus"
    );

    // Non-deep-focus background-only swap still receives non-zero false-positive penalty.
    let idle_fg = ForegroundFocusSnapshot::default();
    let idle_recs = simulate_concurrency_policies(&idle_fg, &snapshot, default_weights);
    assert!(idle_recs[0].baseline_asymmetric_loss > 0.0);
    assert!(idle_recs[0].baseline_asymmetric_loss < top_default.baseline_asymmetric_loss);
}

#[test]
fn duplicate_read_amplification_and_queue_saturation_select_expected_policies() {
    let fg = ForegroundFocusSnapshot {
        dominant_intent: GuiIntent::Execute,
        deep_work_active: false,
        review_active: false,
        focus_relevance: 0.4,
    };

    // Duplicate-read amplification without singleflight hits
    let dup_records = vec![make_record(
        "1111111111111111",
        AgentRunnerKind::CargoClippy,
        1000,
        QueueWaitReason::DuplicateRead,
        1,
        true,
        false,
    )];
    let dup_snap = AgentFleetSnapshot::from_sanitized_records(128, false, dup_records, 0);
    let dup_report = fuse_foreground_and_fleet(fg, &dup_snap, AsymmetricLossWeights::default());
    assert_eq!(
        dup_report.pattern,
        AgentFleetContentionPattern::DuplicateReadAmplification
    );
    assert_eq!(dup_report.pattern.as_str(), "duplicate_read_amplification");
    assert_eq!(
        dup_report.best_policy,
        Some(ConcurrencyPolicyKind::SingleflightCoalescing)
    );
    assert_eq!(dup_report.recommendations[0].projected_queue_wait_ms, 300);
    assert_eq!(
        dup_report.recommendations[0].projected_wait_reduction_bps,
        7000
    );

    // Multi-worktree lock contention without swap or review -> queue saturation
    let lock_records = vec![
        make_record(
            "1111111111111111",
            AgentRunnerKind::CargoBuild,
            400,
            QueueWaitReason::LockContention,
            1,
            false,
            false,
        ),
        make_record(
            "2222222222222222",
            AgentRunnerKind::CargoBuild,
            400,
            QueueWaitReason::LockContention,
            1,
            false,
            false,
        ),
    ];
    let lock_snap = AgentFleetSnapshot::from_sanitized_records(256, false, lock_records, 0);
    let lock_report = fuse_foreground_and_fleet(fg, &lock_snap, AsymmetricLossWeights::default());
    assert_eq!(
        lock_report.pattern,
        AgentFleetContentionPattern::MultiWorktreeQueueSaturation
    );
    assert_eq!(
        lock_report.pattern.as_str(),
        "multi_worktree_queue_saturation"
    );
    assert_eq!(
        lock_report.best_policy,
        Some(ConcurrencyPolicyKind::BoundedBackfill)
    );
    // BoundedBackfill: 75% of 800 = 600ms (saved 200ms); Singleflight: 80% of 800 = 640ms (saved 160ms).
    assert_eq!(lock_report.recommendations.len(), 2);
    assert_eq!(
        lock_report.recommendations[0].projected_wait_reduction_ms,
        200
    );
    assert_eq!(
        lock_report.recommendations[1].projected_wait_reduction_ms,
        160
    );
}

#[test]
fn already_optimized_trace_and_usage_only_focus_snapshot_behave_cleanly() {
    let mut wf = WorkflowIntelligence::default();
    let now = Utc::now();
    wf.update_usage("Terminal", AppCategory::Development, 900, now);
    let usage_fg = wf.foreground_focus_snapshot();
    assert_eq!(usage_fg.dominant_intent, GuiIntent::Unknown);
    assert!(usage_fg.deep_work_active);
    assert!(!usage_fg.review_active);
    assert!(usage_fg.focus_relevance > 0.5);

    let clean_records = vec![make_record(
        "1111111111111111",
        AgentRunnerKind::CodingAgent,
        0,
        QueueWaitReason::None,
        1,
        true,
        true,
    )];
    let clean_snap = AgentFleetSnapshot::from_sanitized_records(100, false, clean_records, 0);
    let report = wf.fuse_agent_fleet_telemetry(&clean_snap, AsymmetricLossWeights::default());
    assert_eq!(report.pattern, AgentFleetContentionPattern::None);
    assert_eq!(report.pattern.as_str(), "none");
    assert!(report.pattern.summary_phrase().contains("No background"));
    assert!(report.recommendations.is_empty());
    assert!(report.playbook_signal.is_none());

    let seg = AgentFleetSegment::from_snapshot(&clean_snap);
    assert_eq!(seg.record_count, 1);
    assert_eq!(seg.max_active_workers, 1);
    assert_eq!(compute_reduction_bps(0, 100), 0);
    assert_eq!(compute_reduction_bps(100, 0), 0);
    assert_eq!(compute_reduction_bps(1000, 1000), 10_000);
    assert_eq!(
        ConcurrencyPolicyKind::WorkerSplitSingleJob.as_str(),
        "worker_split_j1"
    );
    assert_eq!(
        ConcurrencyPolicyKind::BoundedBackfill.as_str(),
        "bounded_backfill"
    );
    assert_eq!(
        ConcurrencyPolicyKind::SingleflightCoalescing.as_str(),
        "singleflight_coalescing"
    );
    assert!(ConcurrencyPolicyKind::WorkerSplitSingleJob
        .advisory_action()
        .contains("-j 1"));
    assert!(ConcurrencyPolicyKind::BoundedBackfill
        .advisory_action()
        .contains("bounded backfill"));
    assert!(ConcurrencyPolicyKind::SingleflightCoalescing
        .advisory_action()
        .contains("Singleflight"));
}
