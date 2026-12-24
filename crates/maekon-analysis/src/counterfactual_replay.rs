//! Deterministic, bounded-memory on-device counterfactual trace replay engine.
//!
//! Replays historical [`CounterfactualTraceSample`] sequences across the active
//! [`ResolvedParams`] baseline and a bounded candidate grid of [`TriggerParams`]
//! (combining Gaussian EMA proposals with empirical quantile and deep-focus-
//! shielded candidates) using an asymmetric interruption objective
//! (`L_interrupt >> L_delay`).

mod grid;
#[cfg(test)]
mod grid_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod unit_tests;

use std::cmp::Ordering;

use chrono::{DateTime, Utc};
use maekon_core::models::tiered_memory::{
    AsymmetricLossWeights, CandidateReplayMetrics, CounterfactualTraceSample,
    ReplayFeedbackOutcome, ResolvedParams, TriggerParams,
};

/// Hard upper bound on historical samples replayed in one pass.
pub const MAX_REPLAY_SAMPLES: usize = 2048;

/// Hard upper bound on candidate configurations evaluated in one pass.
pub const MAX_CANDIDATE_GRID: usize = 32;

/// Named parameter override candidate evaluated during counterfactual replay.
#[derive(Debug, Clone, PartialEq)]
pub struct ReplayCandidate {
    pub label: String,
    pub overrides: TriggerParams,
}

impl ReplayCandidate {
    /// Construct a named replay candidate.
    pub fn new(label: impl Into<String>, overrides: TriggerParams) -> Self {
        Self {
            label: label.into(),
            overrides,
        }
    }
}

/// Complete deterministic report from a counterfactual replay pass.
#[derive(Debug, Clone, PartialEq)]
pub struct CounterfactualReplayReport {
    pub baseline: CandidateReplayMetrics,
    pub candidates: Vec<CandidateReplayMetrics>,
    pub selected_label: Option<String>,
    pub selected_overrides: Option<TriggerParams>,
    pub selected_metrics: Option<CandidateReplayMetrics>,
    pub sample_count: usize,
}

/// Deterministic empirical quantile via linear interpolation on a sorted slice.
/// Returns `0.0` when `sorted` is empty.
pub fn empirical_quantile(sorted: &[f32], quantile: f32) -> f32 {
    if sorted.is_empty() {
        return 0.0;
    }
    let last_idx = sorted.len() - 1;
    let pos = quantile.clamp(0.0, 1.0) * (last_idx as f32);
    let lo = (pos.floor() as usize).min(last_idx);
    let hi = (pos.ceil() as usize).min(last_idx);
    sorted[lo] + (pos - lo as f32) * (sorted[hi] - sorted[lo])
}

/// Pure, deterministic on-device counterfactual replay simulator.
#[derive(Debug, Clone)]
pub struct CounterfactualReplaySimulator {
    loss_weights: AsymmetricLossWeights,
    max_samples: usize,
    max_candidates: usize,
}

impl Default for CounterfactualReplaySimulator {
    fn default() -> Self {
        Self::new(AsymmetricLossWeights::default())
    }
}

impl CounterfactualReplaySimulator {
    /// Create a simulator with default sample and candidate bounds.
    pub fn new(loss_weights: AsymmetricLossWeights) -> Self {
        Self {
            loss_weights: loss_weights.validated(),
            max_samples: MAX_REPLAY_SAMPLES,
            max_candidates: MAX_CANDIDATE_GRID,
        }
    }

    /// Create a simulator with explicit sample and candidate bounds (clamped to hard limits).
    pub fn with_bounds(
        loss_weights: AsymmetricLossWeights,
        max_samples: usize,
        max_candidates: usize,
    ) -> Self {
        Self {
            loss_weights: loss_weights.validated(),
            max_samples: max_samples.clamp(1, MAX_REPLAY_SAMPLES),
            max_candidates: max_candidates.clamp(1, MAX_CANDIDATE_GRID),
        }
    }

    /// Return the validated asymmetric loss weights.
    pub fn loss_weights(&self) -> AsymmetricLossWeights {
        self.loss_weights
    }

    /// Replay a single parameter candidate over the bounded tail of `trace`.
    pub fn simulate_candidate(
        &self,
        baseline: &ResolvedParams,
        candidate_label: &str,
        overrides: &TriggerParams,
        trace: &[CounterfactualTraceSample],
    ) -> CandidateReplayMetrics {
        let window = bounded_tail(trace, self.max_samples);
        let resolved = baseline.with_overrides(overrides);
        let weights = self.loss_weights;
        let recalc_buffer = overrides.buffer_capacity.is_some();

        let mut seg_start: Option<DateTime<Utc>> = None;
        let mut seg_events: usize = 0;
        let mut acc = ReplayAccumulator::default();

        for sample in window {
            let deep_focus = sample.in_deep_focus(weights.deep_focus_threshold);
            let is_high_value = sample.high_value_transition
                || matches!(sample.feedback, Some(ReplayFeedbackOutcome::Accepted));
            acc.deep_focus_samples += usize::from(deep_focus);
            acc.high_value_opportunities += usize::from(is_high_value);

            seg_events += 1;
            let buffer_sig = if recalc_buffer && resolved.buffer_capacity > 0 {
                (seg_events as f32 / resolved.buffer_capacity as f32).min(1.0)
            } else {
                sample.entry.buffer_signal
            };
            let score = resolved.compute_weighted_score(
                sample.entry.density_signal,
                sample.entry.importance_signal,
                sample.entry.context_signal,
                buffer_sig,
            );

            let intervened = step_hysteresis(
                &mut seg_start,
                &mut seg_events,
                score,
                sample.entry.timestamp,
                &resolved,
            );
            acc.record_step(sample, intervened, deep_focus, is_high_value, weights);
        }

        acc.finish(candidate_label, window.len(), weights)
    }

    /// Build a deterministic, bounded grid combining caller proposals with
    /// empirical quantile and deep-focus-shielded candidates.
    pub fn build_candidate_grid(
        &self,
        baseline: &ResolvedParams,
        trace: &[CounterfactualTraceSample],
        extra_candidates: &[ReplayCandidate],
    ) -> Vec<ReplayCandidate> {
        let window = bounded_tail(trace, self.max_samples);
        grid::build_grid(
            baseline,
            window,
            extra_candidates,
            self.loss_weights.deep_focus_threshold,
            self.max_candidates,
        )
    }

    /// Evaluate an explicit candidate slice against the active baseline and
    /// select the optimal Pareto-safe candidate under the asymmetric loss.
    pub fn evaluate_candidates(
        &self,
        baseline: &ResolvedParams,
        trace: &[CounterfactualTraceSample],
        candidates: &[ReplayCandidate],
    ) -> CounterfactualReplayReport {
        let window = bounded_tail(trace, self.max_samples);
        let baseline_metrics = self.simulate_candidate(
            baseline,
            "active_baseline",
            &TriggerParams::default(),
            window,
        );

        let limited = &candidates[..candidates.len().min(self.max_candidates)];
        let mut evaluated = Vec::with_capacity(limited.len());
        let mut best_idx: Option<usize> = None;

        for (idx, candidate) in limited.iter().enumerate() {
            let metrics =
                self.simulate_candidate(baseline, &candidate.label, &candidate.overrides, window);
            if is_pareto_eligible(&baseline_metrics, &metrics) {
                let is_better = best_idx.is_none_or(|prev| {
                    compare_metrics(&metrics, &evaluated[prev]) == Ordering::Less
                });
                if is_better {
                    best_idx = Some(idx);
                }
            }
            evaluated.push(metrics);
        }

        let (selected_label, selected_overrides, selected_metrics) = match best_idx {
            Some(idx) => (
                Some(limited[idx].label.clone()),
                Some(limited[idx].overrides.clone()),
                Some(evaluated[idx].clone()),
            ),
            None => (None, None, None),
        };

        CounterfactualReplayReport {
            baseline: baseline_metrics,
            candidates: evaluated,
            selected_label,
            selected_overrides,
            selected_metrics,
            sample_count: window.len(),
        }
    }

    /// Build a bounded candidate grid and evaluate it against `baseline`.
    pub fn replay_and_select(
        &self,
        baseline: &ResolvedParams,
        trace: &[CounterfactualTraceSample],
        extra_candidates: &[ReplayCandidate],
    ) -> CounterfactualReplayReport {
        let grid = self.build_candidate_grid(baseline, trace, extra_candidates);
        self.evaluate_candidates(baseline, trace, &grid)
    }
}

#[derive(Default)]
struct ReplayAccumulator {
    simulated_interventions: usize,
    deep_focus_samples: usize,
    deep_focus_interruptions: usize,
    accepted_interventions: usize,
    rejected_interventions: usize,
    deferred_interventions: usize,
    high_value_opportunities: usize,
    high_value_captured: usize,
    total_loss: f64,
}

impl ReplayAccumulator {
    fn record_step(
        &mut self,
        sample: &CounterfactualTraceSample,
        intervened: bool,
        deep_focus: bool,
        is_high_value: bool,
        weights: AsymmetricLossWeights,
    ) {
        if intervened {
            self.simulated_interventions += 1;
            self.high_value_captured += usize::from(is_high_value);

            let accepted = matches!(sample.feedback, Some(ReplayFeedbackOutcome::Accepted));
            if deep_focus && !accepted {
                self.deep_focus_interruptions += 1;
                let intensity_factor = 1.0 + f64::from(sample.focus_intensity.clamp(0.0, 1.0));
                self.total_loss += weights.w_interrupt * intensity_factor;
            }

            match sample.feedback {
                Some(ReplayFeedbackOutcome::Accepted) => self.accepted_interventions += 1,
                Some(ReplayFeedbackOutcome::Rejected) => {
                    self.rejected_interventions += 1;
                    self.total_loss += weights.w_interrupt * if deep_focus { 0.5 } else { 0.75 };
                }
                Some(ReplayFeedbackOutcome::Deferred) => {
                    self.deferred_interventions += 1;
                    self.total_loss += weights.w_false_positive;
                }
                None if !deep_focus && !is_high_value => {
                    self.total_loss += weights.w_false_positive * 0.5;
                }
                None => {}
            }
        } else if is_high_value {
            self.total_loss += weights.w_miss;
        }
    }

    fn finish(
        self,
        label: &str,
        sample_len: usize,
        weights: AsymmetricLossWeights,
    ) -> CandidateReplayMetrics {
        let deep_focus_interruption_rate = if self.deep_focus_samples > 0 {
            self.deep_focus_interruptions as f64 / self.deep_focus_samples as f64
        } else {
            0.0
        };
        let labelled =
            self.accepted_interventions + self.rejected_interventions + self.deferred_interventions;
        let acceptance_precision = if labelled > 0 {
            self.accepted_interventions as f64 / labelled as f64
        } else if self.simulated_interventions > 0 {
            self.high_value_captured as f64 / self.simulated_interventions as f64
        } else {
            1.0
        };
        let high_value_recall = if self.high_value_opportunities > 0 {
            self.high_value_captured as f64 / self.high_value_opportunities as f64
        } else {
            1.0
        };

        CandidateReplayMetrics {
            candidate_label: label.to_string(),
            simulated_interventions: self.simulated_interventions,
            deep_focus_samples: self.deep_focus_samples,
            deep_focus_interruptions: self.deep_focus_interruptions,
            deep_focus_interruption_rate,
            accepted_interventions: self.accepted_interventions,
            rejected_interventions: self.rejected_interventions,
            deferred_interventions: self.deferred_interventions,
            acceptance_precision,
            high_value_opportunities: self.high_value_opportunities,
            high_value_captured: self.high_value_captured,
            high_value_recall,
            asymmetric_loss: self.total_loss / (sample_len.max(1) as f64),
            guardrail_passed: deep_focus_interruption_rate
                <= weights.max_deep_focus_interruption_rate,
        }
    }
}

fn bounded_tail<T>(slice: &[T], max_len: usize) -> &[T] {
    if slice.len() <= max_len {
        slice
    } else {
        &slice[slice.len() - max_len..]
    }
}

fn step_hysteresis(
    segment_start: &mut Option<DateTime<Utc>>,
    segment_event_count: &mut usize,
    score: f32,
    timestamp: DateTime<Utc>,
    params: &ResolvedParams,
) -> bool {
    if let Some(start) = *segment_start {
        let age_secs = (timestamp - start).num_seconds().max(0) as u64;
        if age_secs >= params.max_segment_secs
            || (score < params.t_low && age_secs >= params.min_segment_secs)
        {
            *segment_start = None;
            *segment_event_count = 0;
            return false;
        }
        if score > params.t_high && age_secs >= params.min_segment_secs {
            *segment_start = Some(timestamp);
            *segment_event_count = 0;
            return true;
        }
        false
    } else if score > params.t_high {
        *segment_start = Some(timestamp);
        *segment_event_count = 0;
        true
    } else {
        false
    }
}

fn is_pareto_eligible(
    baseline: &CandidateReplayMetrics,
    candidate: &CandidateReplayMetrics,
) -> bool {
    if candidate.asymmetric_loss >= baseline.asymmetric_loss {
        return false;
    }
    if candidate.deep_focus_interruption_rate > baseline.deep_focus_interruption_rate {
        return false;
    }
    candidate.guardrail_passed
        || (!baseline.guardrail_passed
            && candidate.deep_focus_interruption_rate < baseline.deep_focus_interruption_rate)
}

fn compare_metrics(a: &CandidateReplayMetrics, b: &CandidateReplayMetrics) -> Ordering {
    a.asymmetric_loss
        .total_cmp(&b.asymmetric_loss)
        .then_with(|| {
            a.deep_focus_interruption_rate
                .total_cmp(&b.deep_focus_interruption_rate)
        })
        .then_with(|| b.high_value_recall.total_cmp(&a.high_value_recall))
        .then_with(|| a.candidate_label.cmp(&b.candidate_label))
}
