//! Bounded MAE / WAPE prediction-error tracking and over-confidence margin
//! calibration for [`super::FeedbackScorer`] (#14405).
//!
//! Tracks predicted acceptance probability against realized user feedback
//! (`Accepted = 1.0`, `Deferred = 0.35`, `Rejected = 0.0`) inside a bounded
//! wall-clock-decaying window. When over-confidence drift is detected, computes
//! a conservative margin amplified by deep-focus rejection rate (`L_interrupt >> L_delay`).

use std::collections::VecDeque;

use chrono::{DateTime, Utc};
use maekon_core::models::suggestion::FeedbackType;

/// Hard cap on stored prediction-error samples per `(type, source)` bucket.
pub const MAX_CALIBRATION_WINDOW: usize = 128;

const REALIZED_ACCEPTED: f64 = 1.0;
const REALIZED_DEFERRED: f64 = 0.35;
const REALIZED_REJECTED: f64 = 0.0;

/// Single prediction-vs-outcome calibration observation.
#[derive(Debug, Clone, PartialEq)]
pub struct PredictionErrorObservation {
    pub predicted_acceptance: f64,
    pub realized_outcome: f64,
    pub is_deep_focus: bool,
    pub is_rejected: bool,
    pub recorded_at: DateTime<Utc>,
}

/// Configuration for bounded MAE/WAPE error tracking and conservative margining.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ErrorCalibrationConfig {
    /// Maximum observations retained per `(SuggestionType, SuggestionSource)`.
    pub window_capacity: usize,
    /// Minimum non-stale observations required before emitting a margin.
    pub min_samples: usize,
    /// Mean Absolute Error threshold contributing to drift detection.
    pub mae_drift_threshold: f64,
    /// Weighted Absolute Percentage Error threshold contributing to drift detection.
    pub wape_drift_threshold: f64,
    /// Minimum positive signed bias (`mean(predicted - realized)`) indicating over-confidence.
    pub overconfidence_bias_threshold: f64,
    /// Asymmetric multiplier applied when over-confidence occurs during deep focus.
    pub asymmetric_deep_focus_multiplier: f64,
    /// Upper clamp on the conservative confidence margin subtracted from score.
    pub max_conservative_margin: f64,
    /// Wall-clock decay window in hours (aligned with #7913 `TALLY_DECAY_HOURS`).
    pub decay_hours: i64,
}

impl Default for ErrorCalibrationConfig {
    fn default() -> Self {
        Self {
            window_capacity: 64,
            min_samples: 5,
            mae_drift_threshold: 0.25,
            wape_drift_threshold: 0.35,
            overconfidence_bias_threshold: 0.15,
            asymmetric_deep_focus_multiplier: 1.5,
            max_conservative_margin: 0.35,
            decay_hours: super::TALLY_DECAY_HOURS,
        }
    }
}

impl ErrorCalibrationConfig {
    /// Clamp configuration values to safe finite operating bounds.
    pub fn validated(self) -> Self {
        Self {
            window_capacity: self.window_capacity.clamp(1, MAX_CALIBRATION_WINDOW),
            min_samples: self.min_samples.max(1),
            mae_drift_threshold: sanitize_unit(self.mae_drift_threshold, 0.25),
            wape_drift_threshold: if self.wape_drift_threshold.is_finite() {
                self.wape_drift_threshold.max(0.05)
            } else {
                0.35
            },
            overconfidence_bias_threshold: sanitize_unit(self.overconfidence_bias_threshold, 0.15),
            asymmetric_deep_focus_multiplier: if self.asymmetric_deep_focus_multiplier.is_finite() {
                self.asymmetric_deep_focus_multiplier.clamp(1.0, 4.0)
            } else {
                1.5
            },
            max_conservative_margin: sanitize_unit(self.max_conservative_margin, 0.35),
            decay_hours: self.decay_hours.max(1),
        }
    }
}

/// Summary of prediction accuracy and conservative margin for one bucket.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PredictionErrorSummary {
    pub sample_count: usize,
    pub mae: f64,
    pub wape: f64,
    pub mean_signed_bias: f64,
    pub deep_focus_rejection_rate: f64,
    pub overconfidence_drift_detected: bool,
    pub conservative_margin: f64,
}

/// Bounded ring-buffer tracker computing MAE, WAPE, and conservative margin.
#[derive(Debug, Clone)]
pub struct ErrorCalibrationTracker {
    config: ErrorCalibrationConfig,
    observations: VecDeque<PredictionErrorObservation>,
}

impl ErrorCalibrationTracker {
    /// Create an empty tracker with validated bounds.
    pub fn new(config: ErrorCalibrationConfig) -> Self {
        let config = config.validated();
        Self {
            observations: VecDeque::with_capacity(config.window_capacity),
            config,
        }
    }

    /// Record a predicted acceptance probability and its realized user feedback.
    pub fn record(
        &mut self,
        predicted_acceptance: f64,
        feedback: &FeedbackType,
        is_deep_focus: bool,
        now: DateTime<Utc>,
    ) {
        self.prune_stale(now);

        let predicted = if predicted_acceptance.is_finite() {
            predicted_acceptance.clamp(0.0, 1.0)
        } else {
            0.5
        };
        let realized = match feedback {
            FeedbackType::Accepted => REALIZED_ACCEPTED,
            FeedbackType::Deferred => REALIZED_DEFERRED,
            FeedbackType::Rejected => REALIZED_REJECTED,
        };

        if self.observations.len() >= self.config.window_capacity {
            self.observations.pop_front();
        }
        self.observations.push_back(PredictionErrorObservation {
            predicted_acceptance: predicted,
            realized_outcome: realized,
            is_deep_focus,
            is_rejected: matches!(feedback, FeedbackType::Rejected),
            recorded_at: now,
        });
    }

    /// Compute MAE, WAPE, over-confidence drift flag, and conservative margin
    /// across all non-stale observations relative to `now`.
    pub fn summarize(&self, now: DateTime<Utc>) -> PredictionErrorSummary {
        let mut count: usize = 0;
        let mut sum_abs_error: f64 = 0.0;
        let mut sum_signed_bias: f64 = 0.0;
        let mut sum_realized: f64 = 0.0;
        let mut deep_focus_count: usize = 0;
        let mut deep_focus_rejected: usize = 0;

        for obs in &self.observations {
            if is_stale_at(obs.recorded_at, now, self.config.decay_hours) {
                continue;
            }
            count += 1;
            let signed_error = obs.predicted_acceptance - obs.realized_outcome;
            sum_abs_error += signed_error.abs();
            sum_signed_bias += signed_error;
            sum_realized += obs.realized_outcome.abs();
            if obs.is_deep_focus {
                deep_focus_count += 1;
                if obs.is_rejected {
                    deep_focus_rejected += 1;
                }
            }
        }

        if count == 0 {
            return PredictionErrorSummary::default();
        }

        let n = count as f64;
        let mae = sum_abs_error / n;
        let wape = if sum_realized > 0.0 {
            sum_abs_error / sum_realized
        } else if sum_abs_error > 0.0 {
            1.0
        } else {
            0.0
        };
        let mean_signed_bias = sum_signed_bias / n;
        let deep_focus_rejection_rate = if deep_focus_count > 0 {
            deep_focus_rejected as f64 / deep_focus_count as f64
        } else {
            0.0
        };

        let overconfidence_drift_detected = count >= self.config.min_samples
            && mean_signed_bias >= self.config.overconfidence_bias_threshold
            && (mae >= self.config.mae_drift_threshold || wape >= self.config.wape_drift_threshold);

        let conservative_margin = if overconfidence_drift_detected {
            let base_margin = 0.5 * mae + 0.5 * mean_signed_bias.max(0.0);
            let deep_focus_scale = 1.0
                + deep_focus_rejection_rate * (self.config.asymmetric_deep_focus_multiplier - 1.0);
            (base_margin * deep_focus_scale).clamp(0.0, self.config.max_conservative_margin)
        } else {
            0.0
        };

        PredictionErrorSummary {
            sample_count: count,
            mae,
            wape,
            mean_signed_bias,
            deep_focus_rejection_rate,
            overconfidence_drift_detected,
            conservative_margin,
        }
    }

    /// Number of currently stored observations (before lazy decay filtering).
    pub fn len(&self) -> usize {
        self.observations.len()
    }

    /// Whether the tracker has no stored observations.
    pub fn is_empty(&self) -> bool {
        self.observations.is_empty()
    }

    fn prune_stale(&mut self, now: DateTime<Utc>) {
        while let Some(front) = self.observations.front() {
            if is_stale_at(front.recorded_at, now, self.config.decay_hours) {
                self.observations.pop_front();
            } else {
                break;
            }
        }
    }
}

fn is_stale_at(recorded_at: DateTime<Utc>, now: DateTime<Utc>, decay_hours: i64) -> bool {
    now.signed_duration_since(recorded_at).num_hours() > decay_hours
}

fn sanitize_unit(value: f64, fallback: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        fallback
    }
}
