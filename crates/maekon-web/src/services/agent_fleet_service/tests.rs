use maekon_core::models::agent_fleet::AgentRunnerKind;

use super::*;

fn sample_record(
    worktree: &str,
    wait_ms: u64,
    reason: QueueWaitReason,
    workers: u16,
    backfill: bool,
    singleflight: bool,
) -> AgentFleetRecord {
    AgentFleetRecord {
        timestamp: None,
        worktree_hash: worktree.to_string(),
        owner_hash: "fedcba9876543210".to_string(),
        runner_kind: AgentRunnerKind::CargoTest,
        peak_phys_footprint_bytes: 1_073_741_824,
        queue_wait_ms: wait_ms,
        wait_reason: reason,
        bounded_backfill_hit: backfill,
        singleflight_hit: singleflight,
        prediction_error_ratio: 0.1,
        active_workers: workers,
    }
}

#[test]
fn maps_disabled_and_consent_required_fail_closed() {
    let disabled = map_snapshot_to_dto(&AgentFleetSnapshot::disabled(false, false));
    assert_eq!(disabled.status, AgentFleetDiagnosticsStatusDto::Disabled);
    assert_eq!(disabled.bytes_read, 0);
    assert_eq!(disabled.summary.dominant_pattern, "none");
    assert!(disabled.recommendations.is_empty());

    let consent_req = map_snapshot_to_dto(&AgentFleetSnapshot::disabled(true, false));
    assert_eq!(
        consent_req.status,
        AgentFleetDiagnosticsStatusDto::ConsentRequired
    );
    assert!(consent_req.enabled);
    assert!(!consent_req.consent_granted);
    assert_eq!(consent_req.bytes_read, 0);
    assert_eq!(consent_req.summary.dominant_pattern, "none");
}

#[test]
fn maps_contention_patterns_and_recommendations_deterministically() {
    let swap_snap = AgentFleetSnapshot::from_sanitized_records(
        256,
        false,
        vec![
            sample_record(
                "1111111111111111",
                2000,
                QueueWaitReason::SwapPressure,
                4,
                false,
                false,
            ),
            sample_record(
                "2222222222222222",
                1000,
                QueueWaitReason::WorkerLimit,
                2,
                false,
                false,
            ),
        ],
        1,
    );
    let swap_dto = map_snapshot_to_dto(&swap_snap);
    assert_eq!(swap_dto.status, AgentFleetDiagnosticsStatusDto::Active);
    assert_eq!(
        swap_dto.summary.dominant_pattern,
        "excessive_parallel_worker_swap_contention"
    );
    assert_eq!(swap_dto.dropped_tainted_records, 1);
    assert_eq!(swap_dto.recommendations.len(), 2);
    assert_eq!(swap_dto.recommendations[0].policy, "worker_split_j1");
    assert_eq!(swap_dto.recommendations[0].projected_swap_events_avoided, 1);
    assert_eq!(swap_dto.recommendations[0].projected_queue_wait_ms, 1650);
    assert_eq!(
        swap_dto.recommendations[0].projected_wait_reduction_ms,
        1350
    );
    assert_eq!(
        swap_dto.recommendations[0].projected_wait_reduction_bps,
        4500
    );
    // BoundedBackfill: 80% of 2000 (1600) + 75% of 1000 (750) = 2350 -> saved 650 (2166 bps).
    assert_eq!(swap_dto.recommendations[1].policy, "bounded_backfill");
    assert_eq!(swap_dto.recommendations[1].projected_queue_wait_ms, 2350);
    assert_eq!(swap_dto.recommendations[1].projected_wait_reduction_ms, 650);
    assert_eq!(
        swap_dto.recommendations[1].projected_wait_reduction_bps,
        2166
    );

    let dup_snap = AgentFleetSnapshot::from_sanitized_records(
        128,
        false,
        vec![sample_record(
            "1111111111111111",
            1000,
            QueueWaitReason::DuplicateRead,
            1,
            true,
            false,
        )],
        0,
    );
    let dup_dto = map_snapshot_to_dto(&dup_snap);
    assert_eq!(
        dup_dto.summary.dominant_pattern,
        "duplicate_read_amplification"
    );
    assert_eq!(dup_dto.recommendations.len(), 1);
    assert_eq!(dup_dto.recommendations[0].policy, "singleflight_coalescing");
    assert_eq!(dup_dto.recommendations[0].projected_queue_wait_ms, 300);
    assert_eq!(dup_dto.recommendations[0].projected_wait_reduction_ms, 700);
    assert_eq!(
        dup_dto.recommendations[0].projected_wait_reduction_bps,
        7000
    );

    // Multi-worktree lock contention at exact 500ms threshold triggers both policies.
    let sat_snap = AgentFleetSnapshot::from_sanitized_records(
        128,
        false,
        vec![
            sample_record(
                "1111111111111111",
                250,
                QueueWaitReason::LockContention,
                1,
                false,
                false,
            ),
            sample_record(
                "2222222222222222",
                250,
                QueueWaitReason::LockContention,
                1,
                false,
                false,
            ),
        ],
        0,
    );
    let sat_dto = map_snapshot_to_dto(&sat_snap);
    assert_eq!(
        sat_dto.summary.dominant_pattern,
        "multi_worktree_queue_saturation"
    );
    assert_eq!(sat_dto.recommendations.len(), 2);
    assert_eq!(sat_dto.recommendations[0].policy, "bounded_backfill");
    assert_eq!(sat_dto.recommendations[0].projected_wait_reduction_ms, 126);
    assert_eq!(sat_dto.recommendations[1].policy, "singleflight_coalescing");
    assert_eq!(sat_dto.recommendations[1].projected_wait_reduction_ms, 100);
}

#[test]
fn boundary_conditions_for_single_worktree_zero_wait_swap_and_thresholds() {
    // Single-worktree lock contention (< 2 worktrees) must NOT trigger singleflight or saturation.
    let single_lock = AgentFleetSnapshot::from_sanitized_records(
        64,
        false,
        vec![sample_record(
            "1111111111111111",
            600,
            QueueWaitReason::LockContention,
            1,
            true,
            false,
        )],
        0,
    );
    let single_lock_dto = map_snapshot_to_dto(&single_lock);
    assert_eq!(single_lock_dto.summary.dominant_pattern, "none");
    assert!(single_lock_dto.recommendations.is_empty());

    // Zero-wait SwapPressure with active_workers=2 still surfaces worker_split_j1 via swap avoidance.
    let zero_wait_swap = AgentFleetSnapshot::from_sanitized_records(
        64,
        false,
        vec![sample_record(
            "1111111111111111",
            0,
            QueueWaitReason::SwapPressure,
            2,
            true,
            true,
        )],
        0,
    );
    let zero_wait_dto = map_snapshot_to_dto(&zero_wait_swap);
    assert_eq!(
        zero_wait_dto.summary.dominant_pattern,
        "excessive_parallel_worker_swap_contention"
    );
    assert_eq!(zero_wait_dto.recommendations.len(), 1);
    assert_eq!(zero_wait_dto.recommendations[0].policy, "worker_split_j1");
    assert_eq!(
        zero_wait_dto.recommendations[0].projected_wait_reduction_ms,
        0
    );
    assert_eq!(
        zero_wait_dto.recommendations[0].projected_swap_events_avoided,
        1
    );

    // Below-threshold multi-worktree wait (499ms) stays "none".
    let low_wait = AgentFleetSnapshot::from_sanitized_records(
        64,
        false,
        vec![
            sample_record(
                "1111111111111111",
                250,
                QueueWaitReason::None,
                1,
                true,
                true,
            ),
            sample_record(
                "2222222222222222",
                249,
                QueueWaitReason::None,
                1,
                true,
                true,
            ),
        ],
        0,
    );
    assert_eq!(
        map_snapshot_to_dto(&low_wait).summary.dominant_pattern,
        "none"
    );

    // Duplicate read already covered by singleflight stays "none".
    let mitigated_dup = AgentFleetSnapshot::from_sanitized_records(
        64,
        false,
        vec![sample_record(
            "1111111111111111",
            1000,
            QueueWaitReason::DuplicateRead,
            1,
            true,
            true,
        )],
        0,
    );
    let mitigated_dto = map_snapshot_to_dto(&mitigated_dup);
    assert_eq!(mitigated_dto.summary.dominant_pattern, "none");
    assert!(mitigated_dto.recommendations.is_empty());

    let empty_active = AgentFleetSnapshot::from_sanitized_records(0, false, Vec::new(), 0);
    let empty_dto = map_snapshot_to_dto(&empty_active);
    assert_eq!(empty_dto.summary.dominant_pattern, "none");
    assert!(empty_dto.recommendations.is_empty());
    assert_eq!(compute_bps(0, 100), 0);
    assert_eq!(compute_bps(100, 0), 0);
    assert_eq!(compute_bps(1000, 1000), 10_000);
}
