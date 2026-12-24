//! Suggestion feedback scoring, #7913 wall-clock decay persistence, and
//! MAE/WAPE prediction-error self-calibration (#14405).

pub mod calibration;
mod shadow;

#[cfg(test)]
mod calibration_tests;
#[cfg(test)]
mod shadow_tests;
#[cfg(test)]
mod tests;

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use maekon_core::models::suggestion::{
    FeedbackTallyRecord, FeedbackType, SuggestionSource, SuggestionType,
};

pub use calibration::{
    ErrorCalibrationConfig, ErrorCalibrationTracker, PredictionErrorObservation,
    PredictionErrorSummary,
};
pub use shadow::{summarize_shadow_baseline, summarize_shadow_capture};

const MIN_SAMPLES: u32 = 5;
const HIGH_REJECTION_THRESHOLD: f64 = 0.7;
const MEDIUM_REJECTION_THRESHOLD: f64 = 0.5;
const HIGH_ACCEPTANCE_THRESHOLD: f64 = 0.7;
const HEAVY_PENALTY: f64 = -0.3;
const LIGHT_PENALTY: f64 = -0.15;
const ACCEPTANCE_BOOST: f64 = 0.1;
const SUPPRESSION_THRESHOLD: f64 = 0.2;

/// Sliding-window length (hours) for the scorer's self-decay: a `(type, source)`
/// tally older than this reads as neutral (score 0.0) and is reset on the next
/// `record`. Rationale: relevance preferences drift over a work session, so a
/// day-old rejection streak should not keep suppressing suggestions forever; 12h
/// ~= one working day, letting yesterday's mood fade by the next morning.
///
/// #7913 T2.1c made this WALL-CLOCK-anchored across restarts: `last_updated` is
/// persisted with the tally, so a daily-restart user neither loses state (the old
/// RAM-only bug) nor escapes decay (a naive "reset last_updated on load" bug).
/// Do NOT silently change this length — coaching/relevance product behavior
/// already shifted once this week (#7930); a change needs its own decision.
pub(crate) const TALLY_DECAY_HOURS: i64 = 12;

struct FeedbackTally {
    accepted: u32,
    rejected: u32,
    deferred: u32,
    last_updated: DateTime<Utc>,
}

impl FeedbackTally {
    fn new_at(now: DateTime<Utc>) -> Self {
        Self {
            accepted: 0,
            rejected: 0,
            deferred: 0,
            last_updated: now,
        }
    }

    fn total(&self) -> u32 {
        self.accepted + self.rejected + self.deferred
    }

    fn is_stale_at(&self, now: DateTime<Utc>) -> bool {
        now.signed_duration_since(self.last_updated).num_hours() > TALLY_DECAY_HOURS
    }
}

pub struct FeedbackScorer {
    tallies: HashMap<(SuggestionType, SuggestionSource), FeedbackTally>,
    calibrators: HashMap<(SuggestionType, SuggestionSource), ErrorCalibrationTracker>,
    calibration_config: ErrorCalibrationConfig,
}

impl FeedbackScorer {
    pub fn new() -> Self {
        Self::with_calibration_config(ErrorCalibrationConfig::default())
    }

    /// Create a scorer with an explicit prediction-error calibration configuration.
    pub fn with_calibration_config(calibration_config: ErrorCalibrationConfig) -> Self {
        Self {
            tallies: HashMap::new(),
            calibrators: HashMap::new(),
            calibration_config: calibration_config.validated(),
        }
    }

    /// Record a feedback event for a suggestion type+source pair.
    pub fn record(
        &mut self,
        suggestion_type: SuggestionType,
        source: SuggestionSource,
        feedback: &FeedbackType,
    ) {
        self.record_at(suggestion_type, source, feedback, Utc::now());
    }

    /// Record a feedback event at an explicit wall-clock timestamp.
    pub fn record_at(
        &mut self,
        suggestion_type: SuggestionType,
        source: SuggestionSource,
        feedback: &FeedbackType,
        now: DateTime<Utc>,
    ) {
        let tally = self
            .tallies
            .entry((suggestion_type, source))
            .or_insert_with(|| FeedbackTally::new_at(now));

        if tally.is_stale_at(now) {
            *tally = FeedbackTally::new_at(now);
        }

        match feedback {
            FeedbackType::Accepted => tally.accepted += 1,
            FeedbackType::Rejected => tally.rejected += 1,
            FeedbackType::Deferred => tally.deferred += 1,
        }
        tally.last_updated = now;
    }

    /// Record a feedback event together with the model's predicted acceptance
    /// probability and deep-focus indicator for MAE/WAPE error calibration.
    pub fn record_with_prediction(
        &mut self,
        suggestion_type: SuggestionType,
        source: SuggestionSource,
        predicted_acceptance: f64,
        feedback: &FeedbackType,
        is_deep_focus: bool,
    ) {
        self.record_with_prediction_at(
            suggestion_type,
            source,
            predicted_acceptance,
            feedback,
            is_deep_focus,
            Utc::now(),
        );
    }

    /// Deterministic-clock variant of [`Self::record_with_prediction`].
    pub fn record_with_prediction_at(
        &mut self,
        suggestion_type: SuggestionType,
        source: SuggestionSource,
        predicted_acceptance: f64,
        feedback: &FeedbackType,
        is_deep_focus: bool,
        now: DateTime<Utc>,
    ) {
        self.record_at(suggestion_type.clone(), source.clone(), feedback, now);
        let config = self.calibration_config;
        let tracker = self
            .calibrators
            .entry((suggestion_type, source))
            .or_insert_with(|| ErrorCalibrationTracker::new(config));
        tracker.record(predicted_acceptance, feedback, is_deep_focus, now);
    }

    /// Return MAE/WAPE prediction-error diagnostics for a `(type, source)` pair.
    pub fn calibration_summary(
        &self,
        suggestion_type: &SuggestionType,
        source: &SuggestionSource,
    ) -> PredictionErrorSummary {
        self.calibration_summary_at(suggestion_type, source, Utc::now())
    }

    /// Deterministic-clock variant of [`Self::calibration_summary`].
    pub fn calibration_summary_at(
        &self,
        suggestion_type: &SuggestionType,
        source: &SuggestionSource,
        now: DateTime<Utc>,
    ) -> PredictionErrorSummary {
        self.calibrators
            .get(&(suggestion_type.clone(), source.clone()))
            .map(|tracker| tracker.summarize(now))
            .unwrap_or_default()
    }

    /// Compute a relevance boost/penalty for a suggestion type+source pair.
    /// Returns a value in [-0.3, +0.1] or 0.0 if insufficient data.
    pub fn score(&self, suggestion_type: &SuggestionType, source: &SuggestionSource) -> f64 {
        self.score_at(suggestion_type, source, Utc::now())
    }

    /// Deterministic-clock variant of [`Self::score`].
    pub fn score_at(
        &self,
        suggestion_type: &SuggestionType,
        source: &SuggestionSource,
        now: DateTime<Utc>,
    ) -> f64 {
        let Some(tally) = self.tallies.get(&(suggestion_type.clone(), source.clone())) else {
            return 0.0;
        };

        if tally.is_stale_at(now) || tally.total() < MIN_SAMPLES {
            return 0.0;
        }

        let total = f64::from(tally.total());
        let rejection_ratio = f64::from(tally.rejected) / total;
        let acceptance_ratio = f64::from(tally.accepted) / total;

        if rejection_ratio > HIGH_REJECTION_THRESHOLD {
            HEAVY_PENALTY
        } else if rejection_ratio > MEDIUM_REJECTION_THRESHOLD {
            LIGHT_PENALTY
        } else if acceptance_ratio > HIGH_ACCEPTANCE_THRESHOLD {
            ACCEPTANCE_BOOST
        } else {
            0.0
        }
    }

    /// Compute the tally boost/penalty minus any conservative over-confidence
    /// margin derived from MAE/WAPE prediction-error tracking.
    pub fn calibrated_score(
        &self,
        suggestion_type: &SuggestionType,
        source: &SuggestionSource,
    ) -> f64 {
        self.calibrated_score_at(suggestion_type, source, Utc::now())
    }

    /// Deterministic-clock variant of [`Self::calibrated_score`].
    pub fn calibrated_score_at(
        &self,
        suggestion_type: &SuggestionType,
        source: &SuggestionSource,
        now: DateTime<Utc>,
    ) -> f64 {
        let base = self.score_at(suggestion_type, source, now);
        let margin = self
            .calibration_summary_at(suggestion_type, source, now)
            .conservative_margin;
        (base - margin).clamp(-0.65, ACCEPTANCE_BOOST)
    }

    /// Adjust a suggestion's relevance_score in-place. Returns true if the
    /// suggestion should be queued, false if suppressed (relevance < threshold).
    pub fn adjust(
        &self,
        suggestion_type: &SuggestionType,
        source: &SuggestionSource,
        relevance: &mut f64,
    ) -> bool {
        self.adjust_at(suggestion_type, source, relevance, Utc::now())
    }

    /// Deterministic-clock variant of [`Self::adjust`].
    pub fn adjust_at(
        &self,
        suggestion_type: &SuggestionType,
        source: &SuggestionSource,
        relevance: &mut f64,
        now: DateTime<Utc>,
    ) -> bool {
        let boost = self.calibrated_score_at(suggestion_type, source, now);
        *relevance = (*relevance + boost).clamp(0.0, 1.0);
        *relevance >= SUPPRESSION_THRESHOLD
    }

    /// Snapshot the tally for one `(type, source)` as a persistable record for
    /// write-through after `record` (#7913 T2.1c). `None` when no tally exists.
    pub fn tally_record(
        &self,
        suggestion_type: &SuggestionType,
        source: &SuggestionSource,
    ) -> Option<FeedbackTallyRecord> {
        let tally = self
            .tallies
            .get(&(suggestion_type.clone(), source.clone()))?;
        Some(FeedbackTallyRecord {
            suggestion_type: suggestion_type.clone(),
            source: source.clone(),
            accepted: tally.accepted,
            rejected: tally.rejected,
            deferred: tally.deferred,
            last_updated: tally.last_updated,
        })
    }

    /// Snapshot every tally as persistable records (#7913 T2.1c).
    pub fn snapshot(&self) -> Vec<FeedbackTallyRecord> {
        self.tallies
            .iter()
            .map(|((suggestion_type, source), tally)| FeedbackTallyRecord {
                suggestion_type: suggestion_type.clone(),
                source: source.clone(),
                accepted: tally.accepted,
                rejected: tally.rejected,
                deferred: tally.deferred,
                last_updated: tally.last_updated,
            })
            .collect()
    }

    /// Load persisted tallies on startup (#7913 T2.1c), PRESERVING each
    /// `last_updated` so the 12h self-decay stays wall-clock-anchored: a tally
    /// that aged past `TALLY_DECAY_HOURS` while the process was down reads as
    /// decayed (score 0.0) via the existing `is_stale_at` path, and is reset on
    /// its next `record` — the decay clock is NOT restarted by the load.
    pub fn hydrate(&mut self, records: Vec<FeedbackTallyRecord>) {
        for r in records {
            self.tallies.insert(
                (r.suggestion_type, r.source),
                FeedbackTally {
                    accepted: r.accepted,
                    rejected: r.rejected,
                    deferred: r.deferred,
                    last_updated: r.last_updated,
                },
            );
        }
    }
}

impl Default for FeedbackScorer {
    fn default() -> Self {
        Self::new()
    }
}
