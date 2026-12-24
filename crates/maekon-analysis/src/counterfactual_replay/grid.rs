//! Bounded candidate grid generation for counterfactual trace replay.

use maekon_core::models::tiered_memory::{
    CounterfactualTraceSample, ReplayFeedbackOutcome, ResolvedParams, TriggerParams,
};

use super::{empirical_quantile, ReplayCandidate};

#[derive(Debug, Default)]
struct ScoreBuckets {
    all: Vec<f32>,
    deep_focus: Vec<f32>,
    high_value: Vec<f32>,
}

/// Build a deterministic, bounded grid combining caller proposals with
/// empirical quantile and deep-focus-shielded candidates.
pub(super) fn build_grid(
    baseline: &ResolvedParams,
    window: &[CounterfactualTraceSample],
    extra_candidates: &[ReplayCandidate],
    deep_focus_threshold: f32,
    max_candidates: usize,
) -> Vec<ReplayCandidate> {
    let mut grid = Vec::new();
    for candidate in extra_candidates {
        push_candidate(&mut grid, max_candidates, candidate.clone());
    }
    if window.is_empty() {
        return grid;
    }

    let buckets = collect_sorted_scores(baseline, window, deep_focus_threshold);

    for (q_lo, q_hi, label) in [
        (0.25_f32, 0.75_f32, "quantile_p25_p75"),
        (0.30_f32, 0.80_f32, "quantile_p30_p80"),
        (0.35_f32, 0.85_f32, "quantile_p35_p85"),
        (0.40_f32, 0.90_f32, "quantile_p40_p90"),
        (0.45_f32, 0.95_f32, "quantile_p45_p95"),
    ] {
        let t_low = empirical_quantile(&buckets.all, q_lo).clamp(0.05, 0.90);
        let t_high = empirical_quantile(&buckets.all, q_hi).clamp(t_low + 0.05, 0.98);
        push_threshold_candidate(&mut grid, max_candidates, label, t_low, t_high);
    }

    if !buckets.deep_focus.is_empty() {
        let df_p90 = empirical_quantile(&buckets.deep_focus, 0.90);
        let df_p95 = empirical_quantile(&buckets.deep_focus, 0.95);
        let t_low = empirical_quantile(&buckets.all, 0.30).clamp(0.05, 0.85);
        let min_t_high = t_low + 0.05;
        push_threshold_candidate(
            &mut grid,
            max_candidates,
            "focus_shield_p90",
            t_low,
            (df_p90 + 0.02).clamp(min_t_high, 0.99),
        );
        push_threshold_candidate(
            &mut grid,
            max_candidates,
            "focus_shield_p95",
            t_low,
            (df_p95 + 0.03).clamp(min_t_high, 0.99),
        );
        if !buckets.high_value.is_empty() {
            let hv_p25 = empirical_quantile(&buckets.high_value, 0.25);
            if hv_p25 > df_p95 {
                let midpoint = (0.5 * (df_p95 + hv_p25)).clamp(min_t_high, 0.98);
                push_threshold_candidate(
                    &mut grid,
                    max_candidates,
                    "focus_transition_midpoint",
                    t_low,
                    midpoint,
                );
            }
        }
    }

    let t_high = empirical_quantile(&buckets.all, 0.80).clamp(0.15, 0.96);
    let t_low = empirical_quantile(&buckets.all, 0.30).clamp(0.05, t_high - 0.05);
    push_candidate(
        &mut grid,
        max_candidates,
        ReplayCandidate::new(
            "context_priority_quantile",
            TriggerParams {
                w_density: Some(0.15),
                w_importance: Some(0.35),
                w_context: Some(0.40),
                w_buffer: Some(0.10),
                t_high: Some(t_high),
                t_low: Some(t_low),
                ..Default::default()
            },
        ),
    );

    grid
}

fn collect_sorted_scores(
    baseline: &ResolvedParams,
    window: &[CounterfactualTraceSample],
    deep_focus_threshold: f32,
) -> ScoreBuckets {
    let mut buckets = ScoreBuckets {
        all: Vec::with_capacity(window.len()),
        deep_focus: Vec::new(),
        high_value: Vec::new(),
    };

    for sample in window {
        let score = baseline.compute_weighted_score(
            sample.entry.density_signal,
            sample.entry.importance_signal,
            sample.entry.context_signal,
            sample.entry.buffer_signal,
        );
        if !score.is_finite() {
            continue;
        }
        buckets.all.push(score);
        if sample.in_deep_focus(deep_focus_threshold) {
            buckets.deep_focus.push(score);
        }
        if sample.high_value_transition
            || matches!(sample.feedback, Some(ReplayFeedbackOutcome::Accepted))
        {
            buckets.high_value.push(score);
        }
    }

    buckets.all.sort_by(|a, b| a.total_cmp(b));
    buckets.deep_focus.sort_by(|a, b| a.total_cmp(b));
    buckets.high_value.sort_by(|a, b| a.total_cmp(b));
    buckets
}

fn push_threshold_candidate(
    grid: &mut Vec<ReplayCandidate>,
    max_candidates: usize,
    label: &str,
    t_low: f32,
    t_high: f32,
) {
    push_candidate(
        grid,
        max_candidates,
        ReplayCandidate::new(
            label,
            TriggerParams {
                t_high: Some(t_high),
                t_low: Some(t_low),
                ..Default::default()
            },
        ),
    );
}

fn push_candidate(
    grid: &mut Vec<ReplayCandidate>,
    max_candidates: usize,
    candidate: ReplayCandidate,
) {
    if grid.len() < max_candidates
        && !grid
            .iter()
            .any(|existing| existing.overrides == candidate.overrides)
    {
        grid.push(candidate);
    }
}
