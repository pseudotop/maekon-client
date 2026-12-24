//! Foreground `GuiIntent` × background `AgentFleetSegment` fusion and read-only
//! concurrency coaching signal generation (`MK-SYSOPT-01.4`, #14407).

use maekon_core::models::agent_fleet::{AgentFleetSnapshot, QueueWaitReason};
use maekon_core::models::tiered_memory::AsymmetricLossWeights;

use super::concurrency_simulator::{
    simulate_concurrency_policies, ConcurrencyPolicyKind, CounterfactualConcurrencyRecommendation,
};
use super::{GuiIntent, PlaybookSignal, WorkflowIntelligence};

/// Summary of the user's current foreground GUI focus state derived from
/// [`WorkflowIntelligence`]'s active segment and app-usage map.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ForegroundFocusSnapshot {
    pub dominant_intent: GuiIntent,
    pub deep_work_active: bool,
    pub review_active: bool,
    pub focus_relevance: f32,
}

impl Default for ForegroundFocusSnapshot {
    fn default() -> Self {
        Self {
            dominant_intent: GuiIntent::Unknown,
            deep_work_active: false,
            review_active: false,
            focus_relevance: 0.0,
        }
    }
}

/// Aggregated background coding-agent fleet contention segment derived from a
/// sanitized [`AgentFleetSnapshot`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AgentFleetSegment {
    pub record_count: usize,
    pub distinct_worktrees: usize,
    pub total_queue_wait_ms: u64,
    pub peak_phys_footprint_bytes: u64,
    pub max_active_workers: u16,
    pub memory_reservation_waits: u64,
    pub swap_pressure_waits: u64,
    pub duplicate_read_waits: u64,
    pub worker_limit_waits: u64,
    pub bounded_backfill_hits: u64,
    pub singleflight_hits: u64,
    pub dropped_tainted_records: u64,
    pub mean_prediction_error_ratio: f32,
}

impl AgentFleetSegment {
    /// Aggregate contention counters from a sanitized [`AgentFleetSnapshot`].
    #[must_use]
    pub fn from_snapshot(snapshot: &AgentFleetSnapshot) -> Self {
        if !snapshot.enabled || !snapshot.consent_granted {
            return Self::default();
        }

        let mut max_active_workers: u16 = 0;
        let mut duplicate_read_waits: u64 = 0;
        let mut worker_limit_waits: u64 = 0;
        let mut error_ratio_sum: f64 = 0.0;

        for record in &snapshot.records {
            max_active_workers = max_active_workers.max(record.active_workers);
            if record.wait_reason == QueueWaitReason::DuplicateRead {
                duplicate_read_waits = duplicate_read_waits.saturating_add(1);
            }
            if record.wait_reason == QueueWaitReason::WorkerLimit {
                worker_limit_waits = worker_limit_waits.saturating_add(1);
            }
            error_ratio_sum += f64::from(record.prediction_error_ratio);
        }

        let mean_prediction_error_ratio = if snapshot.records.is_empty() {
            0.0
        } else {
            (error_ratio_sum / snapshot.records.len() as f64) as f32
        };

        Self {
            record_count: snapshot.records.len(),
            distinct_worktrees: snapshot.distinct_worktrees,
            total_queue_wait_ms: snapshot.total_queue_wait_ms,
            peak_phys_footprint_bytes: snapshot.peak_phys_footprint_bytes,
            max_active_workers,
            memory_reservation_waits: snapshot.memory_reservation_waits,
            swap_pressure_waits: snapshot.swap_pressure_waits,
            duplicate_read_waits,
            worker_limit_waits,
            bounded_backfill_hits: snapshot.bounded_backfill_hits,
            singleflight_hits: snapshot.singleflight_hits,
            dropped_tainted_records: snapshot.dropped_tainted_records,
            mean_prediction_error_ratio,
        }
    }
}

/// Classified contention pattern resulting from fusing foreground GUI intent
/// with background agent-fleet queue telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AgentFleetContentionPattern {
    #[default]
    None,
    /// Multi-worktree memory reservation backlog overlapping foreground code review.
    MultiWorktreeMemoryBacklogDuringReview,
    /// Excessive parallel build/test workers inducing swap contention.
    ExcessiveParallelWorkerSwapContention,
    /// Duplicate artifact/index reads without Singleflight coalescing.
    DuplicateReadAmplification,
    /// General multi-worktree background queue saturation.
    MultiWorktreeQueueSaturation,
}

impl AgentFleetContentionPattern {
    /// Stable snake_case identifier for diagnostics and telemetry contracts.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::MultiWorktreeMemoryBacklogDuringReview => {
                "multi_worktree_memory_backlog_during_review"
            }
            Self::ExcessiveParallelWorkerSwapContention => {
                "excessive_parallel_worker_swap_contention"
            }
            Self::DuplicateReadAmplification => "duplicate_read_amplification",
            Self::MultiWorktreeQueueSaturation => "multi_worktree_queue_saturation",
        }
    }

    /// Human-readable English description of the identified bottleneck.
    #[must_use]
    pub fn summary_phrase(&self) -> &'static str {
        match self {
            Self::None => "No background agent-fleet contention detected",
            Self::MultiWorktreeMemoryBacklogDuringReview => {
                "Background multi-worktree memory reservation backlog during foreground code review"
            }
            Self::ExcessiveParallelWorkerSwapContention => {
                "Excessive parallel test/build workers causing swap contention"
            }
            Self::DuplicateReadAmplification => {
                "Repeated concurrent read waits without Singleflight coalescing"
            }
            Self::MultiWorktreeQueueSaturation => {
                "Multi-worktree background queue saturation increasing wait latency"
            }
        }
    }
}

/// Complete read-only report fusing foreground GUI state with background
/// agent-fleet contention and counterfactual concurrency recommendations.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentFleetFusionReport {
    pub foreground: ForegroundFocusSnapshot,
    pub background: AgentFleetSegment,
    pub pattern: AgentFleetContentionPattern,
    pub recommendations: Vec<CounterfactualConcurrencyRecommendation>,
    pub best_policy: Option<ConcurrencyPolicyKind>,
    pub playbook_signal: Option<PlaybookSignal>,
}

impl WorkflowIntelligence {
    /// Inspect the current foreground GUI intent and focus intensity tracked
    /// by this [`WorkflowIntelligence`] instance.
    #[must_use]
    pub fn foreground_focus_snapshot(&self) -> ForegroundFocusSnapshot {
        if let Some(segment) = &self.active_segment {
            if let Some(last) = segment.steps.last() {
                let review_active = segment
                    .steps
                    .iter()
                    .any(|step| step.intent == GuiIntent::Review);
                let deep_work_active = last.category.is_deep_work();
                return ForegroundFocusSnapshot {
                    dominant_intent: last.intent,
                    deep_work_active,
                    review_active,
                    focus_relevance: last.relevance.clamp(0.0, 1.0),
                };
            }
        }

        if let Some(best) = self
            .usage
            .values()
            .max_by(|a, b| a.relevance.total_cmp(&b.relevance))
        {
            return ForegroundFocusSnapshot {
                dominant_intent: GuiIntent::Unknown,
                deep_work_active: best.category.is_deep_work(),
                review_active: false,
                focus_relevance: best.relevance.clamp(0.0, 1.0),
            };
        }

        ForegroundFocusSnapshot::default()
    }

    /// Fuse the current foreground GUI intent with a sanitized background
    /// [`AgentFleetSnapshot`], simulate counterfactual concurrency policies
    /// using `#14405`'s [`AsymmetricLossWeights`], and emit a read-only
    /// [`PlaybookSignal`] coaching candidate when actionable savings exist.
    #[must_use]
    pub fn fuse_agent_fleet_telemetry(
        &self,
        snapshot: &AgentFleetSnapshot,
        loss_weights: AsymmetricLossWeights,
    ) -> AgentFleetFusionReport {
        let foreground = self.foreground_focus_snapshot();
        fuse_foreground_and_fleet(foreground, snapshot, loss_weights)
    }
}

/// Pure function entry point for fusing an explicit [`ForegroundFocusSnapshot`]
/// with a sanitized [`AgentFleetSnapshot`].
#[must_use]
pub fn fuse_foreground_and_fleet(
    foreground: ForegroundFocusSnapshot,
    snapshot: &AgentFleetSnapshot,
    loss_weights: AsymmetricLossWeights,
) -> AgentFleetFusionReport {
    let background = AgentFleetSegment::from_snapshot(snapshot);
    let pattern = classify_contention_pattern(&foreground, &background);
    let recommendations = simulate_concurrency_policies(&foreground, snapshot, loss_weights);
    let best_policy = recommendations.first().map(|rec| rec.policy);
    let playbook_signal = build_coaching_signal(pattern, &background, recommendations.first());

    AgentFleetFusionReport {
        foreground,
        background,
        pattern,
        recommendations,
        best_policy,
        playbook_signal,
    }
}

fn classify_contention_pattern(
    foreground: &ForegroundFocusSnapshot,
    background: &AgentFleetSegment,
) -> AgentFleetContentionPattern {
    if background.swap_pressure_waits > 0 && background.max_active_workers >= 2 {
        return AgentFleetContentionPattern::ExcessiveParallelWorkerSwapContention;
    }
    if foreground.review_active
        && background.distinct_worktrees >= 2
        && background.memory_reservation_waits > 0
    {
        return AgentFleetContentionPattern::MultiWorktreeMemoryBacklogDuringReview;
    }
    if background.singleflight_hits < background.duplicate_read_waits {
        return AgentFleetContentionPattern::DuplicateReadAmplification;
    }
    if background.distinct_worktrees >= 2 && background.total_queue_wait_ms >= 500 {
        return AgentFleetContentionPattern::MultiWorktreeQueueSaturation;
    }
    AgentFleetContentionPattern::None
}

fn build_coaching_signal(
    pattern: AgentFleetContentionPattern,
    background: &AgentFleetSegment,
    top_recommendation: Option<&CounterfactualConcurrencyRecommendation>,
) -> Option<PlaybookSignal> {
    if pattern == AgentFleetContentionPattern::None {
        return None;
    }
    let rec = top_recommendation?;
    let reduction_pct = f64::from(rec.projected_wait_reduction_bps) / 100.0;
    let worktree_boost = (background.distinct_worktrees as f32 * 0.08).min(0.24);
    let reduction_boost = (rec.projected_wait_reduction_bps as f32 / 10_000.0) * 0.30;
    let confidence = (0.45 + worktree_boost + reduction_boost).clamp(0.45, 0.95);

    Some(PlaybookSignal {
        description: format!(
            "{} ({} worktrees): {} — projected wait reduction {} ms ({:.1}%), swap events avoided: {}",
            pattern.summary_phrase(),
            background.distinct_worktrees,
            rec.advisory_action,
            rec.projected_wait_reduction_ms,
            reduction_pct,
            rec.projected_swap_events_avoided
        ),
        confidence,
    })
}
