use std::cmp::Ordering;

use chrono::Utc;
use maekon_core::models::agent_fleet::{
    AgentFleetRecord, AgentFleetSnapshot, AgentRunnerKind, QueueWaitReason,
};
use maekon_core::models::tiered_memory::AsymmetricLossWeights;

use super::agent_fleet_fusion::{
    fuse_foreground_and_fleet, AgentFleetContentionPattern, ForegroundFocusSnapshot,
};
use super::concurrency_simulator::{
    compare_recommendation_priority, simulate_concurrency_policies, ConcurrencyPolicyKind,
    CounterfactualConcurrencyRecommendation,
};
use super::GuiIntent;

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
fn exact_asymmetric_loss_confidence_tie_breaks_and_boundaries_are_pinned() {
    let weights = AsymmetricLossWeights::default();

    // 1. Exact confidence and percentage text in build_coaching_signal:
    // 2 worktrees -> worktree_boost = 0.16; bps=5333 -> reduction_boost = 0.5333 * 0.30 = 0.15999
    // total confidence = 0.45 + 0.16 + 0.15999 = 0.76999
    let fg_review = ForegroundFocusSnapshot {
        dominant_intent: GuiIntent::Review,
        deep_work_active: false,
        review_active: true,
        focus_relevance: 0.2,
    };
    let mem_records = vec![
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
    let mem_snap = AgentFleetSnapshot::from_sanitized_records(512, false, mem_records, 0);
    let mem_report = fuse_foreground_and_fleet(fg_review, &mem_snap, weights);
    assert_eq!(mem_report.background.worker_limit_waits, 0);
    let signal = mem_report.playbook_signal.as_ref().expect("signal");
    assert!((signal.confidence - 0.76999).abs() < 1e-4);
    assert!(signal.description.contains("53.3%"));
    assert!((mem_report.recommendations[0].baseline_asymmetric_loss - 28.0).abs() < 1e-6);
    assert!((mem_report.recommendations[0].projected_asymmetric_loss - 18.4).abs() < 1e-6);

    // 2. Exact deep_focus_threshold boundary (0.70 triggers deep focus; 0.69 does not).
    let swap_only = AgentFleetSnapshot::from_sanitized_records(
        200,
        false,
        vec![make_record(
            "1111111111111111",
            AgentRunnerKind::CargoTest,
            2000,
            QueueWaitReason::SwapPressure,
            2,
            false,
            true,
        )],
        0,
    );
    let fg_at_thresh = ForegroundFocusSnapshot {
        dominant_intent: GuiIntent::Unknown,
        deep_work_active: false,
        review_active: false,
        focus_relevance: 0.70,
    };
    let fg_below_thresh = ForegroundFocusSnapshot {
        dominant_intent: GuiIntent::Unknown,
        deep_work_active: false,
        review_active: false,
        focus_relevance: 0.69,
    };
    let recs_at = simulate_concurrency_policies(&fg_at_thresh, &swap_only, weights);
    let recs_below = simulate_concurrency_policies(&fg_below_thresh, &swap_only, weights);
    assert!((recs_at[0].baseline_asymmetric_loss - 32.0).abs() < 1e-6);
    assert!((recs_at[0].projected_asymmetric_loss - 0.9).abs() < 1e-6);
    assert_eq!(recs_at[1].policy, ConcurrencyPolicyKind::BoundedBackfill);
    assert_eq!(recs_at[1].projected_queue_wait_ms, 1600);
    assert!((recs_at[1].projected_asymmetric_loss - 27.6).abs() < 1e-6);
    assert!((recs_below[0].baseline_asymmetric_loss - 6.5).abs() < 1e-6);
    assert!((recs_below[0].projected_asymmetric_loss - 0.9).abs() < 1e-6);

    // 3. Zero-wait SwapPressure with active_workers=2 still surfaces worker_split_j1 via swap avoidance.
    let zero_wait_swap = AgentFleetSnapshot::from_sanitized_records(
        100,
        false,
        vec![make_record(
            "1111111111111111",
            AgentRunnerKind::CargoTest,
            0,
            QueueWaitReason::SwapPressure,
            2,
            true,
            true,
        )],
        0,
    );
    let zero_recs = simulate_concurrency_policies(&fg_below_thresh, &zero_wait_swap, weights);
    assert_eq!(zero_recs.len(), 1);
    assert_eq!(
        zero_recs[0].policy,
        ConcurrencyPolicyKind::WorkerSplitSingleJob
    );
    assert_eq!(zero_recs[0].projected_wait_reduction_ms, 0);
    assert_eq!(zero_recs[0].projected_swap_events_avoided, 1);

    // 4. Single-worktree LockContention does NOT trigger Singleflight or MultiWorktreeQueueSaturation.
    let single_lock = AgentFleetSnapshot::from_sanitized_records(
        100,
        false,
        vec![make_record(
            "1111111111111111",
            AgentRunnerKind::CargoBuild,
            600,
            QueueWaitReason::LockContention,
            1,
            true,
            false,
        )],
        0,
    );
    let single_lock_report = fuse_foreground_and_fleet(fg_below_thresh, &single_lock, weights);
    assert_eq!(
        single_lock_report.pattern,
        AgentFleetContentionPattern::None
    );
    assert!(single_lock_report.recommendations.is_empty());

    // 5. Disabled config with consent=true and non-empty records returns empty.
    let mut disabled_with_records = swap_only.clone();
    disabled_with_records.enabled = false;
    assert!(
        simulate_concurrency_policies(&fg_at_thresh, &disabled_with_records, weights).is_empty()
    );
    let mut unconsented_with_records = swap_only;
    unconsented_with_records.consent_granted = false;
    assert!(
        simulate_concurrency_policies(&fg_at_thresh, &unconsented_with_records, weights).is_empty()
    );

    // 6. Direct comparator tie-break verification across all 3 precedence levels.
    let mk = |policy, loss, red| CounterfactualConcurrencyRecommendation {
        policy,
        baseline_queue_wait_ms: 1000,
        projected_queue_wait_ms: 1000 - red,
        projected_wait_reduction_ms: red,
        projected_wait_reduction_bps: 0,
        projected_swap_events_avoided: 0,
        baseline_asymmetric_loss: 10.0,
        projected_asymmetric_loss: loss,
        advisory_action: String::new(),
    };
    let a = mk(ConcurrencyPolicyKind::BoundedBackfill, 5.0, 200);
    let b = mk(ConcurrencyPolicyKind::WorkerSplitSingleJob, 6.0, 400);
    assert_eq!(compare_recommendation_priority(&a, &b), Ordering::Less);
    let c = mk(ConcurrencyPolicyKind::SingleflightCoalescing, 5.0, 300);
    assert_eq!(compare_recommendation_priority(&c, &a), Ordering::Less);
    let d = mk(ConcurrencyPolicyKind::WorkerSplitSingleJob, 5.0, 200);
    let e = mk(ConcurrencyPolicyKind::SingleflightCoalescing, 5.0, 200);
    assert_eq!(compare_recommendation_priority(&d, &a), Ordering::Less);
    assert_eq!(compare_recommendation_priority(&a, &e), Ordering::Less);
}

#[test]
fn kills_fusion_and_loss_arithmetic_boundary_mutants() {
    use super::agent_fleet_fusion::AgentFleetSegment;
    use super::WorkflowIntelligence;
    use maekon_core::models::work_session::AppCategory;

    // 1. Non-unit w_miss (2.0) kills wait_secs * w_miss -> wait_secs / w_miss,
    // and 1000ms swap wait (wait_secs=1.0) kills w_false_positive * (1 + wait_secs) -> +.
    let custom_weights = AsymmetricLossWeights {
        w_interrupt: 6.0,
        w_false_positive: 1.5,
        w_miss: 2.0,
        max_deep_focus_interruption_rate: 0.15,
        deep_focus_threshold: 0.70,
    };
    let fg_idle = ForegroundFocusSnapshot::default();
    let swap_1s = AgentFleetSnapshot::from_sanitized_records(
        100,
        false,
        vec![
            make_record(
                "1111111111111111",
                AgentRunnerKind::CargoTest,
                1000,
                QueueWaitReason::SwapPressure,
                2,
                false,
                true,
            ),
            make_record(
                "2222222222222222",
                AgentRunnerKind::CargoBuild,
                1000,
                QueueWaitReason::WorkerLimit,
                2,
                false,
                true,
            ),
        ],
        0,
    );
    let recs = simulate_concurrency_policies(&fg_idle, &swap_1s, custom_weights);
    // r1 baseline: 1.0*2.0 + 1.5*(1+1.0) = 5.0; r2 baseline: 1.0*2.0 + 0 = 2.0 => total 7.0.
    // WorkerSplitSingleJob: r1 sim_wait=0.45s (swap avoided) => 0.9; r2 sim_wait=0.75s => 1.5; total 2.4.
    assert!((recs[0].baseline_asymmetric_loss - 7.0).abs() < 1e-6);
    assert!((recs[0].projected_asymmetric_loss - 2.4).abs() < 1e-6);

    // 2. AgentFleetSegment::from_snapshot and fuse_foreground_and_fleet reject disabled OR unconsented
    // even when records are non-empty, and count worker_limit_waits accurately.
    let seg_active = AgentFleetSegment::from_snapshot(&swap_1s);
    assert_eq!(seg_active.worker_limit_waits, 1);

    let mut disabled_snap = swap_1s.clone();
    disabled_snap.enabled = false;
    assert_eq!(
        AgentFleetSegment::from_snapshot(&disabled_snap).record_count,
        0
    );
    assert_eq!(
        fuse_foreground_and_fleet(fg_idle, &disabled_snap, custom_weights).pattern,
        AgentFleetContentionPattern::None
    );

    let mut unconsented_snap = swap_1s;
    unconsented_snap.consent_granted = false;
    assert_eq!(
        AgentFleetSegment::from_snapshot(&unconsented_snap).record_count,
        0
    );
    assert_eq!(
        fuse_foreground_and_fleet(fg_idle, &unconsented_snap, custom_weights).pattern,
        AgentFleetContentionPattern::None
    );

    // 3. Negative controls for MultiWorktreeMemoryBacklogDuringReview (all 3 terms required).
    let fg_review = ForegroundFocusSnapshot {
        dominant_intent: GuiIntent::Review,
        deep_work_active: true,
        review_active: true,
        focus_relevance: 0.85,
    };
    let fg_non_review = ForegroundFocusSnapshot {
        dominant_intent: GuiIntent::Compose,
        deep_work_active: true,
        review_active: false,
        focus_relevance: 0.85,
    };
    // (a) review_active == false, 2 worktrees, memory_reservation_waits == 1, wait < 500 -> None.
    let mem_two_wt_low_wait = AgentFleetSnapshot::from_sanitized_records(
        100,
        false,
        vec![
            make_record(
                "1111111111111111",
                AgentRunnerKind::CargoTest,
                100,
                QueueWaitReason::MemoryReservation,
                1,
                true,
                true,
            ),
            make_record(
                "2222222222222222",
                AgentRunnerKind::CargoBuild,
                100,
                QueueWaitReason::None,
                1,
                true,
                true,
            ),
        ],
        0,
    );
    assert_eq!(
        fuse_foreground_and_fleet(fg_non_review, &mem_two_wt_low_wait, custom_weights).pattern,
        AgentFleetContentionPattern::None
    );
    // (b) review_active == true, 1 worktree, memory_reservation_waits == 1 -> None.
    let mem_one_wt = AgentFleetSnapshot::from_sanitized_records(
        100,
        false,
        vec![make_record(
            "1111111111111111",
            AgentRunnerKind::CargoTest,
            100,
            QueueWaitReason::MemoryReservation,
            1,
            true,
            true,
        )],
        0,
    );
    assert_eq!(
        fuse_foreground_and_fleet(fg_review, &mem_one_wt, custom_weights).pattern,
        AgentFleetContentionPattern::None
    );
    // (c) review_active == true, 2 worktrees, memory_reservation_waits == 0, wait < 500 -> None.
    let no_mem_two_wt = AgentFleetSnapshot::from_sanitized_records(
        100,
        false,
        vec![
            make_record(
                "1111111111111111",
                AgentRunnerKind::CargoTest,
                100,
                QueueWaitReason::None,
                1,
                true,
                true,
            ),
            make_record(
                "2222222222222222",
                AgentRunnerKind::CargoBuild,
                100,
                QueueWaitReason::None,
                1,
                true,
                true,
            ),
        ],
        0,
    );
    assert_eq!(
        fuse_foreground_and_fleet(fg_review, &no_mem_two_wt, custom_weights).pattern,
        AgentFleetContentionPattern::None
    );

    // 4. Usage-only foreground focus picks the highest-relevance app across multiple categories.
    let mut wf = WorkflowIntelligence::default();
    let now = Utc::now();
    wf.update_usage("Slack", AppCategory::Communication, 120, now);
    wf.update_usage("VSCode", AppCategory::Development, 1200, now);
    let fg = wf.foreground_focus_snapshot();
    assert!(fg.deep_work_active);
    assert!(fg.focus_relevance > 0.6);
}
