//! Local read-only agent-fleet diagnostics service for `GET /api/dashboard/day`
//! (`MK-SYSOPT-01.4`, #14407).
//!
//! Evaluates `CONS-PC02` (`activity_pattern_learning`) fail-closed via
//! `state.core.config_manager`, reads bounded sanitized telemetry through
//! [`AgentFleetTelemetryPort`], and maps contention rollups and read-only
//! counterfactual concurrency coaching recommendations into
//! [`AgentFleetDiagnosticsDto`]. Never emits raw strings, never performs
//! external egress, and never recommends destructive process termination.

use maekon_api_contracts::agent_fleet::{
    AgentFleetContentionSummaryDto, AgentFleetCounterfactualRecommendationDto,
    AgentFleetDiagnosticsDto, AgentFleetDiagnosticsStatusDto,
};
use maekon_core::consent::ConsentManager;
use maekon_core::models::agent_fleet::{AgentFleetRecord, AgentFleetSnapshot, QueueWaitReason};
use maekon_core::ports::consent_manager::ConsentManagerPort;
use tracing::warn;

use crate::AppState;

/// Evaluate `CONS-PC02` (`activity_pattern_learning`) consent fail-closed from
/// `state.core.config_manager`.
///
/// Returns `false` whenever `config_manager` is absent, `consent.json` is
/// missing, corrupt, expired, revoked, or does not grant
/// `activity_pattern_learning`.
#[must_use]
pub(crate) fn evaluate_activity_pattern_consent(state: &AppState) -> bool {
    let Some(config_manager) = state.core.config_manager.as_ref() else {
        return false;
    };
    let Some(parent) = config_manager.config_path().parent() else {
        return false;
    };
    let consent_path = parent.join("consent.json");
    if !consent_path.exists() {
        return false;
    }
    ConsentManager::new(consent_path).activity_pattern_learning_permitted()
}

/// Collect optional local agent-fleet diagnostics for `GET /api/dashboard/day`.
///
/// Returns `None` when `state.analysis.agent_fleet_telemetry` is unconfigured
/// so callers without agent-fleet telemetry preserve 100% backward-compatible
/// `DailyDigest` JSON output.
pub async fn collect_dashboard_diagnostics(state: &AppState) -> Option<AgentFleetDiagnosticsDto> {
    let port = state.analysis.agent_fleet_telemetry.as_ref()?;
    let consent_granted = evaluate_activity_pattern_consent(state);

    match port.collect_snapshot(consent_granted).await {
        Ok(snapshot) => Some(map_snapshot_to_dto(&snapshot)),
        Err(err) => {
            warn!(
                err.code = %err.code(),
                "Failed to collect local agent-fleet diagnostics; degrading fail-closed"
            );
            Some(AgentFleetDiagnosticsDto {
                status: AgentFleetDiagnosticsStatusDto::Disabled,
                enabled: false,
                consent_granted,
                bytes_read: 0,
                truncated_to_tail: false,
                dropped_tainted_records: 0,
                summary: AgentFleetContentionSummaryDto {
                    dominant_pattern: "none".to_string(),
                    ..AgentFleetContentionSummaryDto::default()
                },
                recommendations: Vec::new(),
            })
        }
    }
}

/// Pure mapper from a sanitized [`AgentFleetSnapshot`] to
/// [`AgentFleetDiagnosticsDto`].
#[must_use]
pub(crate) fn map_snapshot_to_dto(snapshot: &AgentFleetSnapshot) -> AgentFleetDiagnosticsDto {
    let status = if !snapshot.enabled {
        AgentFleetDiagnosticsStatusDto::Disabled
    } else if !snapshot.consent_granted {
        AgentFleetDiagnosticsStatusDto::ConsentRequired
    } else {
        AgentFleetDiagnosticsStatusDto::Active
    };

    if status != AgentFleetDiagnosticsStatusDto::Active {
        return AgentFleetDiagnosticsDto {
            status,
            enabled: snapshot.enabled,
            consent_granted: snapshot.consent_granted,
            bytes_read: 0,
            truncated_to_tail: false,
            dropped_tainted_records: 0,
            summary: AgentFleetContentionSummaryDto {
                dominant_pattern: "none".to_string(),
                ..AgentFleetContentionSummaryDto::default()
            },
            recommendations: Vec::new(),
        };
    }

    let dominant_pattern = classify_dominant_pattern(snapshot);
    let recommendations = build_counterfactual_recommendations(snapshot);

    AgentFleetDiagnosticsDto {
        status,
        enabled: snapshot.enabled,
        consent_granted: snapshot.consent_granted,
        bytes_read: snapshot.bytes_read,
        truncated_to_tail: snapshot.truncated_to_tail,
        dropped_tainted_records: snapshot.dropped_tainted_records,
        summary: AgentFleetContentionSummaryDto {
            distinct_worktrees: snapshot.distinct_worktrees,
            record_count: snapshot.records.len(),
            total_queue_wait_ms: snapshot.total_queue_wait_ms,
            peak_phys_footprint_bytes: snapshot.peak_phys_footprint_bytes,
            memory_reservation_waits: snapshot.memory_reservation_waits,
            swap_pressure_waits: snapshot.swap_pressure_waits,
            bounded_backfill_hits: snapshot.bounded_backfill_hits,
            singleflight_hits: snapshot.singleflight_hits,
            dominant_pattern: dominant_pattern.to_string(),
        },
        recommendations,
    }
}

fn classify_dominant_pattern(snapshot: &AgentFleetSnapshot) -> &'static str {
    let max_workers = snapshot
        .records
        .iter()
        .map(|r| r.active_workers)
        .max()
        .unwrap_or(0);
    let dup_waits = snapshot
        .records
        .iter()
        .filter(|r| r.wait_reason == QueueWaitReason::DuplicateRead)
        .count() as u64;

    if snapshot.swap_pressure_waits > 0 && max_workers >= 2 {
        "excessive_parallel_worker_swap_contention"
    } else if snapshot.distinct_worktrees >= 2 && snapshot.memory_reservation_waits > 0 {
        "multi_worktree_memory_backlog"
    } else if snapshot.singleflight_hits < dup_waits {
        "duplicate_read_amplification"
    } else if snapshot.distinct_worktrees >= 2 && snapshot.total_queue_wait_ms >= 500 {
        "multi_worktree_queue_saturation"
    } else {
        "none"
    }
}

type PolicyProjector = fn(&AgentFleetRecord, usize) -> (u64, bool);

fn build_counterfactual_recommendations(
    snapshot: &AgentFleetSnapshot,
) -> Vec<AgentFleetCounterfactualRecommendationDto> {
    if snapshot.records.is_empty() {
        return Vec::new();
    }

    let specs: [(&str, &str, PolicyProjector); 3] = [
        (
            "worker_split_j1",
            "Prefer single-worker execution (-j 1) for background build/test queues",
            project_worker_split,
        ),
        (
            "bounded_backfill",
            "Enable bounded backfill scheduling to reduce memory-reservation queue waits",
            project_bounded_backfill,
        ),
        (
            "singleflight_coalescing",
            "Enable Singleflight coalescing for concurrent artifact/index reads",
            project_singleflight,
        ),
    ];

    let mut recs = Vec::new();
    for (policy, advisory, projector) in specs {
        let mut baseline_ms: u64 = 0;
        let mut projected_ms: u64 = 0;
        let mut swap_avoided: u64 = 0;

        for record in &snapshot.records {
            baseline_ms = baseline_ms.saturating_add(record.queue_wait_ms);
            let (sim_wait, avoided) = projector(record, snapshot.distinct_worktrees);
            projected_ms = projected_ms.saturating_add(sim_wait);
            if avoided {
                swap_avoided = swap_avoided.saturating_add(1);
            }
        }

        let reduction_ms = baseline_ms.saturating_sub(projected_ms);
        if reduction_ms > 0 || swap_avoided > 0 {
            let reduction_bps = compute_bps(baseline_ms, reduction_ms);
            recs.push(AgentFleetCounterfactualRecommendationDto {
                policy: policy.to_string(),
                baseline_queue_wait_ms: baseline_ms,
                projected_queue_wait_ms: projected_ms,
                projected_wait_reduction_ms: reduction_ms,
                projected_wait_reduction_bps: reduction_bps,
                projected_swap_events_avoided: swap_avoided,
                advisory_action: advisory.to_string(),
            });
        }
    }

    recs.sort_by(|a, b| {
        b.projected_swap_events_avoided
            .cmp(&a.projected_swap_events_avoided)
            .then_with(|| {
                b.projected_wait_reduction_ms
                    .cmp(&a.projected_wait_reduction_ms)
            })
            .then_with(|| a.policy.cmp(&b.policy))
    });
    recs
}

fn project_worker_split(record: &AgentFleetRecord, _distinct_worktrees: usize) -> (u64, bool) {
    let wait = record.queue_wait_ms;
    if record.active_workers <= 1 {
        return (wait, false);
    }
    match record.wait_reason {
        QueueWaitReason::SwapPressure => ((wait * 45) / 100, true),
        QueueWaitReason::MemoryReservation => {
            let excess_pct =
                u64::from(record.active_workers - 1) * 100 / u64::from(record.active_workers);
            let cut_pct = excess_pct.clamp(25, 55);
            (wait.saturating_sub((wait * cut_pct) / 100), false)
        }
        QueueWaitReason::WorkerLimit => ((wait * 75) / 100, false),
        QueueWaitReason::None
        | QueueWaitReason::LockContention
        | QueueWaitReason::DuplicateRead => (wait, false),
    }
}

fn project_bounded_backfill(record: &AgentFleetRecord, _distinct_worktrees: usize) -> (u64, bool) {
    let wait = record.queue_wait_ms;
    if record.bounded_backfill_hit {
        return (wait, false);
    }
    match record.wait_reason {
        QueueWaitReason::MemoryReservation => ((wait * 65) / 100, false),
        QueueWaitReason::WorkerLimit | QueueWaitReason::LockContention => {
            ((wait * 75) / 100, false)
        }
        QueueWaitReason::SwapPressure => ((wait * 80) / 100, false),
        QueueWaitReason::None | QueueWaitReason::DuplicateRead => (wait, false),
    }
}

fn project_singleflight(record: &AgentFleetRecord, distinct_worktrees: usize) -> (u64, bool) {
    let wait = record.queue_wait_ms;
    if record.singleflight_hit {
        return (wait, false);
    }
    match record.wait_reason {
        QueueWaitReason::DuplicateRead => ((wait * 30) / 100, false),
        QueueWaitReason::LockContention if distinct_worktrees >= 2 => ((wait * 80) / 100, false),
        QueueWaitReason::None
        | QueueWaitReason::MemoryReservation
        | QueueWaitReason::SwapPressure
        | QueueWaitReason::WorkerLimit
        | QueueWaitReason::LockContention => (wait, false),
    }
}

fn compute_bps(baseline_ms: u64, reduction_ms: u64) -> u32 {
    if baseline_ms == 0 {
        return 0;
    }
    let numerator = u128::from(reduction_ms.min(baseline_ms)) * 10_000u128;
    u32::try_from(numerator / u128::from(baseline_ms))
        .unwrap_or(10_000)
        .min(10_000)
}

#[cfg(test)]
mod tests;
