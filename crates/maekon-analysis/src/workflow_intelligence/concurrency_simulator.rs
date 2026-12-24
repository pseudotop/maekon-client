//! Deterministic counterfactual concurrency policy simulator for background
//! AI coding-agent fleets and local build queues (`MK-SYSOPT-01.4`, #14407).
//!
//! Integrates with `#14405`'s [`AsymmetricLossWeights`] so foreground
//! deep-focus/review interruptions caused by swap or memory reservation storms
//! are weighted strictly more heavily than pure background queue delay
//! (`w_interrupt >> w_miss`).

use std::cmp::Ordering;

use maekon_core::models::agent_fleet::{AgentFleetRecord, AgentFleetSnapshot, QueueWaitReason};
use maekon_core::models::tiered_memory::AsymmetricLossWeights;

use super::agent_fleet_fusion::ForegroundFocusSnapshot;

/// Read-only concurrency coaching policy simulated over a sanitized queue trace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConcurrencyPolicyKind {
    /// Split parallel build/test workers to `-j 1` per active worktree.
    WorkerSplitSingleJob,
    /// Activate bounded backfill scheduling for memory-reservation queues.
    BoundedBackfill,
    /// Enable `Singleflight` duplicate-read coalescing across shared caches.
    SingleflightCoalescing,
}

impl ConcurrencyPolicyKind {
    /// Stable snake_case identifier for diagnostics and telemetry contracts.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::WorkerSplitSingleJob => "worker_split_j1",
            Self::BoundedBackfill => "bounded_backfill",
            Self::SingleflightCoalescing => "singleflight_coalescing",
        }
    }

    /// Non-destructive, read-only coaching advisory text for this policy.
    #[must_use]
    pub fn advisory_action(&self) -> &'static str {
        match self {
            Self::WorkerSplitSingleJob => {
                "Prefer single-worker execution (-j 1) for background test/build runners while reviewing code"
            }
            Self::BoundedBackfill => {
                "Enable bounded backfill in the local build queue to smooth memory-reservation waits"
            }
            Self::SingleflightCoalescing => {
                "Enable Singleflight read coalescing to deduplicate concurrent artifact/index reads"
            }
        }
    }

    fn tie_break_rank(self) -> u8 {
        match self {
            Self::WorkerSplitSingleJob => 0,
            Self::BoundedBackfill => 1,
            Self::SingleflightCoalescing => 2,
        }
    }
}

/// Deterministic counterfactual outcome for one candidate concurrency policy.
#[derive(Debug, Clone, PartialEq)]
pub struct CounterfactualConcurrencyRecommendation {
    pub policy: ConcurrencyPolicyKind,
    pub baseline_queue_wait_ms: u64,
    pub projected_queue_wait_ms: u64,
    pub projected_wait_reduction_ms: u64,
    /// Projected wait reduction in basis points (`10_000` = 100.00%).
    pub projected_wait_reduction_bps: u32,
    pub projected_swap_events_avoided: u64,
    pub baseline_asymmetric_loss: f64,
    pub projected_asymmetric_loss: f64,
    pub advisory_action: String,
}

/// Simulate deterministic counterfactual concurrency policies over `snapshot`
/// under `foreground` focus state and `#14405`'s [`AsymmetricLossWeights`].
#[must_use]
pub fn simulate_concurrency_policies(
    foreground: &ForegroundFocusSnapshot,
    snapshot: &AgentFleetSnapshot,
    loss_weights: AsymmetricLossWeights,
) -> Vec<CounterfactualConcurrencyRecommendation> {
    if !snapshot.enabled || !snapshot.consent_granted || snapshot.records.is_empty() {
        return Vec::new();
    }

    let weights = loss_weights.validated();
    let in_deep_focus = foreground.review_active
        || foreground.deep_work_active
        || foreground.focus_relevance >= weights.deep_focus_threshold;

    let policies = [
        ConcurrencyPolicyKind::WorkerSplitSingleJob,
        ConcurrencyPolicyKind::BoundedBackfill,
        ConcurrencyPolicyKind::SingleflightCoalescing,
    ];

    let mut recommendations = Vec::new();
    for policy in policies {
        let rec = evaluate_single_policy(
            policy,
            &snapshot.records,
            snapshot.distinct_worktrees,
            in_deep_focus,
            weights,
        );
        if rec.projected_wait_reduction_ms > 0 || rec.projected_swap_events_avoided > 0 {
            recommendations.push(rec);
        }
    }

    recommendations.sort_by(compare_recommendation_priority);

    recommendations
}

fn evaluate_single_policy(
    policy: ConcurrencyPolicyKind,
    records: &[AgentFleetRecord],
    distinct_worktrees: usize,
    in_deep_focus: bool,
    weights: AsymmetricLossWeights,
) -> CounterfactualConcurrencyRecommendation {
    let mut baseline_queue_wait_ms: u64 = 0;
    let mut projected_queue_wait_ms: u64 = 0;
    let mut projected_swap_events_avoided: u64 = 0;
    let mut baseline_loss: f64 = 0.0;
    let mut projected_loss: f64 = 0.0;

    for record in records {
        let base_wait = record.queue_wait_ms;
        baseline_queue_wait_ms = baseline_queue_wait_ms.saturating_add(base_wait);
        let base_is_swap = record.wait_reason == QueueWaitReason::SwapPressure;
        baseline_loss += record_asymmetric_loss(
            base_wait,
            record.wait_reason,
            base_is_swap,
            in_deep_focus,
            weights,
        );

        let (sim_wait, swap_avoided) =
            project_record_under_policy(policy, record, distinct_worktrees);
        projected_queue_wait_ms = projected_queue_wait_ms.saturating_add(sim_wait);
        if swap_avoided {
            projected_swap_events_avoided = projected_swap_events_avoided.saturating_add(1);
        }
        let sim_is_swap = base_is_swap && !swap_avoided;
        projected_loss += record_asymmetric_loss(
            sim_wait,
            record.wait_reason,
            sim_is_swap,
            in_deep_focus,
            weights,
        );
    }

    let projected_wait_reduction_ms =
        baseline_queue_wait_ms.saturating_sub(projected_queue_wait_ms);
    let projected_wait_reduction_bps =
        compute_reduction_bps(baseline_queue_wait_ms, projected_wait_reduction_ms);

    CounterfactualConcurrencyRecommendation {
        policy,
        baseline_queue_wait_ms,
        projected_queue_wait_ms,
        projected_wait_reduction_ms,
        projected_wait_reduction_bps,
        projected_swap_events_avoided,
        baseline_asymmetric_loss: baseline_loss,
        projected_asymmetric_loss: projected_loss,
        advisory_action: policy.advisory_action().to_string(),
    }
}

fn project_record_under_policy(
    policy: ConcurrencyPolicyKind,
    record: &AgentFleetRecord,
    distinct_worktrees: usize,
) -> (u64, bool) {
    let wait = record.queue_wait_ms;
    match policy {
        ConcurrencyPolicyKind::WorkerSplitSingleJob => {
            if record.active_workers <= 1 {
                return (wait, false);
            }
            match record.wait_reason {
                QueueWaitReason::SwapPressure => {
                    // Splitting parallel workers to -j 1 relieves swap thrashing.
                    let reduced = (wait * 45) / 100;
                    (reduced, true)
                }
                QueueWaitReason::MemoryReservation => {
                    let excess_pct = u64::from(record.active_workers - 1) * 100
                        / u64::from(record.active_workers);
                    let cut_pct = excess_pct.clamp(25, 55);
                    let reduced = wait.saturating_sub((wait * cut_pct) / 100);
                    (reduced, false)
                }
                QueueWaitReason::WorkerLimit => {
                    let reduced = (wait * 75) / 100;
                    (reduced, false)
                }
                QueueWaitReason::None
                | QueueWaitReason::LockContention
                | QueueWaitReason::DuplicateRead => (wait, false),
            }
        }
        ConcurrencyPolicyKind::BoundedBackfill => {
            if record.bounded_backfill_hit {
                return (wait, false);
            }
            match record.wait_reason {
                QueueWaitReason::MemoryReservation => ((wait * 65) / 100, false),
                QueueWaitReason::WorkerLimit | QueueWaitReason::LockContention => {
                    ((wait * 75) / 100, false)
                }
                QueueWaitReason::SwapPressure => {
                    let reduced = (wait * 80) / 100;
                    (reduced, false)
                }
                QueueWaitReason::None | QueueWaitReason::DuplicateRead => (wait, false),
            }
        }
        ConcurrencyPolicyKind::SingleflightCoalescing => {
            if record.singleflight_hit {
                return (wait, false);
            }
            match record.wait_reason {
                QueueWaitReason::DuplicateRead => ((wait * 30) / 100, false),
                QueueWaitReason::LockContention if distinct_worktrees >= 2 => {
                    ((wait * 80) / 100, false)
                }
                QueueWaitReason::None
                | QueueWaitReason::MemoryReservation
                | QueueWaitReason::SwapPressure
                | QueueWaitReason::WorkerLimit
                | QueueWaitReason::LockContention => (wait, false),
            }
        }
    }
}

fn record_asymmetric_loss(
    wait_ms: u64,
    reason: QueueWaitReason,
    is_swap_pressure: bool,
    in_deep_focus: bool,
    weights: AsymmetricLossWeights,
) -> f64 {
    let wait_secs = wait_ms as f64 / 1000.0;
    let base_delay_cost = wait_secs * weights.w_miss;
    let foreground_disruption =
        if in_deep_focus && (is_swap_pressure || reason == QueueWaitReason::MemoryReservation) {
            let swap_factor = if is_swap_pressure { 2.0 } else { 1.0 };
            weights.w_interrupt * swap_factor * (1.0 + wait_secs)
        } else if is_swap_pressure {
            weights.w_false_positive * (1.0 + wait_secs)
        } else {
            0.0
        };
    base_delay_cost + foreground_disruption
}

pub(crate) fn compute_reduction_bps(baseline_ms: u64, reduction_ms: u64) -> u32 {
    if baseline_ms == 0 {
        return 0;
    }
    let numerator = u128::from(reduction_ms.min(baseline_ms)) * 10_000u128;
    let bps = numerator / u128::from(baseline_ms);
    u32::try_from(bps).unwrap_or(10_000).min(10_000)
}

pub(crate) fn compare_recommendation_priority(
    a: &CounterfactualConcurrencyRecommendation,
    b: &CounterfactualConcurrencyRecommendation,
) -> Ordering {
    a.projected_asymmetric_loss
        .total_cmp(&b.projected_asymmetric_loss)
        .then_with(|| {
            b.projected_wait_reduction_ms
                .cmp(&a.projected_wait_reduction_ms)
        })
        .then_with(|| a.policy.tie_break_rank().cmp(&b.policy.tie_break_rank()))
}
