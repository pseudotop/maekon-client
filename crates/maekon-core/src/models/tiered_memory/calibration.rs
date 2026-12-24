use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::models::work_session::AppCategory;

use super::trigger::TriggerAction;

// ---------------------------------------------------------------------------
// CalibrationEntry — one row per trigger event for offline analysis
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CalibrationEntry {
    pub timestamp: DateTime<Utc>,
    pub event_type: String,
    pub app_name: String,
    pub app_category: AppCategory,
    pub event_importance: f32,
    pub density_signal: f32,
    pub importance_signal: f32,
    pub context_signal: f32,
    pub buffer_signal: f32,
    pub trigger_score: f32,
    pub trigger_action: Option<TriggerAction>,
    pub active_regime_id: Option<String>,
    pub params_version_id: String,
    /// Serialized JSON of the ResolvedParams used when this entry was produced.
    /// Written to `trigger_params_snapshots` during `log_batch`; not read back
    /// for analysis queries.
    #[serde(default)]
    pub params_json: String,
    pub is_noise: bool,
}

// ---------------------------------------------------------------------------
// Counterfactual trace replay models (#14405)
// ---------------------------------------------------------------------------

/// Observed user feedback outcome attached to a historical replay sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ReplayFeedbackOutcome {
    Accepted,
    Deferred,
    Rejected,
}

/// Historical trigger sample enriched with focus state and observed outcome
/// for deterministic on-device counterfactual replay.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CounterfactualTraceSample {
    pub entry: CalibrationEntry,
    /// Recorded user feedback if an intervention occurred at this point.
    #[serde(default)]
    pub feedback: Option<ReplayFeedbackOutcome>,
    /// Normalized focus intensity in `[0.0, 1.0]`.
    #[serde(default)]
    pub focus_intensity: f32,
    /// Explicit deep-focus indicator for interruption guardrail accounting.
    #[serde(default)]
    pub is_deep_focus: bool,
    /// Whether this event marks a high-value transition worth capturing.
    #[serde(default)]
    pub high_value_transition: bool,
}

impl CounterfactualTraceSample {
    /// Wrap a raw `CalibrationEntry` with neutral default replay metadata.
    pub fn from_entry(entry: CalibrationEntry) -> Self {
        Self {
            entry,
            feedback: None,
            focus_intensity: 0.0,
            is_deep_focus: false,
            high_value_transition: false,
        }
    }

    /// Attach observed user feedback.
    pub fn with_feedback(mut self, feedback: ReplayFeedbackOutcome) -> Self {
        self.feedback = Some(feedback);
        self
    }

    /// Attach focus intensity and explicit deep-focus flag.
    pub fn with_focus(mut self, focus_intensity: f32, is_deep_focus: bool) -> Self {
        self.focus_intensity = focus_intensity.clamp(0.0, 1.0);
        self.is_deep_focus = is_deep_focus;
        self
    }

    /// Mark whether this sample represents a high-value transition opportunity.
    pub fn with_high_value_transition(mut self, high_value: bool) -> Self {
        self.high_value_transition = high_value;
        self
    }

    /// Return whether this sample is in deep focus under the given threshold.
    pub fn in_deep_focus(&self, deep_focus_threshold: f32) -> bool {
        self.is_deep_focus || self.focus_intensity >= deep_focus_threshold
    }
}

/// Asymmetric objective weights enforcing `L_interrupt >> L_delay`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AsymmetricLossWeights {
    /// Heavy penalty for interrupting deep focus or causing a rejected intervention.
    pub w_interrupt: f64,
    /// Moderate penalty for low-value or deferred false-positive interventions.
    pub w_false_positive: f64,
    /// Lower penalty for delaying or missing a high-value transition.
    pub w_miss: f64,
    /// Hard upper bound on simulated deep-focus interruption rate in `[0.0, 1.0]`.
    pub max_deep_focus_interruption_rate: f64,
    /// Focus intensity cutoff at or above which a sample counts as deep focus.
    pub deep_focus_threshold: f32,
}

impl Default for AsymmetricLossWeights {
    fn default() -> Self {
        Self {
            w_interrupt: 5.0,
            w_false_positive: 1.5,
            w_miss: 1.0,
            max_deep_focus_interruption_rate: 0.15,
            deep_focus_threshold: 0.70,
        }
    }
}

impl AsymmetricLossWeights {
    /// Sanitize weights so `w_interrupt > w_miss > 0.0` always holds.
    pub fn validated(self) -> Self {
        let w_miss = if self.w_miss.is_finite() {
            self.w_miss.max(0.05)
        } else {
            1.0
        };
        let min_interrupt = w_miss * 2.0;
        let w_interrupt = if self.w_interrupt.is_finite() {
            self.w_interrupt.max(min_interrupt)
        } else {
            min_interrupt.max(5.0)
        };
        let w_false_positive = if self.w_false_positive.is_finite() {
            self.w_false_positive.clamp(0.0, w_interrupt)
        } else {
            1.5_f64.min(w_interrupt)
        };
        let max_rate = if self.max_deep_focus_interruption_rate.is_finite() {
            self.max_deep_focus_interruption_rate.clamp(0.0, 1.0)
        } else {
            0.15
        };
        let threshold = if self.deep_focus_threshold.is_finite() {
            self.deep_focus_threshold.clamp(0.0, 1.0)
        } else {
            0.70
        };
        Self {
            w_interrupt,
            w_false_positive,
            w_miss,
            max_deep_focus_interruption_rate: max_rate,
            deep_focus_threshold: threshold,
        }
    }
}

/// Aggregated counterfactual replay metrics for a single parameter candidate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CandidateReplayMetrics {
    pub candidate_label: String,
    pub simulated_interventions: usize,
    pub deep_focus_samples: usize,
    pub deep_focus_interruptions: usize,
    pub deep_focus_interruption_rate: f64,
    pub accepted_interventions: usize,
    pub rejected_interventions: usize,
    pub deferred_interventions: usize,
    pub acceptance_precision: f64,
    pub high_value_opportunities: usize,
    pub high_value_captured: usize,
    pub high_value_recall: f64,
    pub asymmetric_loss: f64,
    pub guardrail_passed: bool,
}
