//! Auto-tuning: per-category EMA statistics tracking and drift detection.
//!
//! `EmaStatsTracker` maintains running EMA of event rate and importance per
//! category, and generates per-category `TriggerParams` overrides.
//!
//! `DriftDetector` monitors an EWMA of a signal and flags when the signal
//! deviates beyond a configurable number of sigma (concept drift detection).

use std::collections::{HashMap, VecDeque};

use maekon_core::models::tiered_memory::{
    AsymmetricLossWeights, CounterfactualTraceSample, ResolvedParams, TriggerParams,
};

use crate::counterfactual_replay::{
    empirical_quantile, CounterfactualReplayReport, CounterfactualReplaySimulator, ReplayCandidate,
};

/// Bounded per-category importance sample history retained for empirical quantiles.
const MAX_EMPIRICAL_SAMPLES_PER_CATEGORY: usize = 256;

// ---------------------------------------------------------------------------
// EmaStatsTracker
// ---------------------------------------------------------------------------

/// Per-category running statistics.
#[derive(Debug, Clone)]
pub struct CategoryStats {
    /// Exponential moving average of event rate.
    pub ema_event_rate: f32,
    /// Exponential moving average of importance.
    pub ema_importance: f32,
    /// Running variance of importance (derived from Welford's algorithm).
    pub ema_variance: f32,
    /// Total number of observations.
    pub sample_count: u64,
    // Welford's running mean and M2 for variance calculation.
    welford_mean: f64,
    welford_m2: f64,
    // Bounded rolling window of raw importance values for non-Gaussian quantiles.
    recent_importance: VecDeque<f32>,
}

impl CategoryStats {
    fn new() -> Self {
        Self {
            ema_event_rate: 0.0,
            ema_importance: 0.0,
            ema_variance: 0.0,
            sample_count: 0,
            welford_mean: 0.0,
            welford_m2: 0.0,
            recent_importance: VecDeque::with_capacity(MAX_EMPIRICAL_SAMPLES_PER_CATEGORY),
        }
    }

    fn push_importance(&mut self, value: f32) {
        if !value.is_finite() {
            return;
        }
        if self.recent_importance.len() >= MAX_EMPIRICAL_SAMPLES_PER_CATEGORY {
            self.recent_importance.pop_front();
        }
        self.recent_importance.push_back(value);
    }

    /// Compute an empirical quantile from the bounded rolling importance window.
    pub fn empirical_importance_quantile(&self, quantile: f32) -> Option<f32> {
        if self.recent_importance.is_empty() {
            return None;
        }
        let mut sorted: Vec<f32> = self.recent_importance.iter().copied().collect();
        sorted.sort_by(|a, b| a.total_cmp(b));
        Some(empirical_quantile(&sorted, quantile))
    }
}

/// Tracks per-category EMA statistics for auto-tuning trigger parameters.
#[derive(Debug, Clone)]
pub struct EmaStatsTracker {
    category_stats: HashMap<String, CategoryStats>,
    alpha: f32,
}

impl EmaStatsTracker {
    /// Create a new tracker with the given EMA smoothing factor.
    ///
    /// `alpha` should be in (0, 1); typical value: 0.05.
    pub fn new(alpha: f32) -> Self {
        Self {
            category_stats: HashMap::new(),
            alpha: alpha.clamp(0.001, 0.999),
        }
    }

    /// Update statistics with a new observation.
    ///
    /// `_process` is accepted for call-site compatibility but is intentionally
    /// not tracked: per-process stats were never read for any output and grew
    /// unbounded (one entry per unique process name, never evicted).
    pub fn update(&mut self, category: &str, _process: &str, event_rate: f32, importance: f32) {
        // --- Category stats ---
        let cat = self
            .category_stats
            .entry(category.to_string())
            .or_insert_with(CategoryStats::new);

        cat.sample_count += 1;
        cat.push_importance(importance);

        if cat.sample_count == 1 {
            // First sample — initialize
            cat.ema_event_rate = event_rate;
            cat.ema_importance = importance;
            cat.welford_mean = importance as f64;
            cat.welford_m2 = 0.0;
            cat.ema_variance = 0.0;
        } else {
            // EMA update
            cat.ema_event_rate += self.alpha * (event_rate - cat.ema_event_rate);
            cat.ema_importance += self.alpha * (importance - cat.ema_importance);

            // Welford's online variance (importance)
            let n = cat.sample_count as f64;
            let delta = importance as f64 - cat.welford_mean;
            cat.welford_mean += delta / n;
            let delta2 = importance as f64 - cat.welford_mean;
            cat.welford_m2 += delta * delta2;
            cat.ema_variance = if n > 1.0 {
                (cat.welford_m2 / (n - 1.0)) as f32
            } else {
                0.0
            };
        }
    }

    /// Get adaptive threshold for a category at `mean + sigma_multiplier * sigma`.
    ///
    /// Returns `None` if the category has no data or insufficient variance.
    pub fn threshold(&self, category: &str, sigma_multiplier: f32) -> Option<f32> {
        let cat = self.category_stats.get(category)?;
        if cat.sample_count < 2 {
            return None;
        }
        let sigma = cat.ema_variance.max(0.0).sqrt();
        Some(cat.ema_importance + sigma_multiplier * sigma)
    }

    /// Generate per-category `TriggerParams` overrides from learned statistics.
    ///
    /// Percentiles are approximated via normal distribution:
    /// - `t_high` ~ mean + 0.674 * sigma (approx 75th percentile)
    /// - `t_low`  ~ mean - 0.674 * sigma (approx 25th percentile)
    ///
    /// Only categories with >= `MIN_SAMPLES` observations are included.
    pub fn generate_overrides(&self) -> HashMap<String, TriggerParams> {
        const MIN_SAMPLES: u64 = 20;
        const Z_75: f32 = 0.674;

        let mut overrides = HashMap::new();

        for (category, stats) in &self.category_stats {
            if stats.sample_count < MIN_SAMPLES {
                continue;
            }

            let sigma = stats.ema_variance.max(0.0).sqrt();
            if sigma < 1e-6 {
                // Negligible variance — skip override
                continue;
            }

            let t_high = (stats.ema_importance + Z_75 * sigma).clamp(0.0, 1.0);
            let t_low = (stats.ema_importance - Z_75 * sigma).clamp(0.0, 1.0);

            // alpha_long based on inverse of variance: stable categories get
            // slower adaptation (higher alpha_long -> more smoothing).
            let alpha_long = (1.0 / (1.0 + sigma * 10.0)).clamp(0.01, 0.3);

            overrides.insert(
                category.clone(),
                TriggerParams {
                    t_high: Some(t_high),
                    t_low: Some(t_low),
                    alpha_long: Some(alpha_long),
                    ..Default::default()
                },
            );
        }

        overrides
    }

    /// Build both the legacy Gaussian `mean ± 0.674*sigma` proposal and
    /// empirical-quantile candidates for one category.
    pub fn build_category_candidates(&self, category: &str) -> Vec<ReplayCandidate> {
        let mut candidates = Vec::new();
        let Some(stats) = self.category_stats.get(category) else {
            return candidates;
        };

        if let Some(gaussian) = self.generate_overrides().remove(category) {
            candidates.push(ReplayCandidate::new("ema_gaussian_z75", gaussian));
        }

        if stats.sample_count >= 20 {
            let sigma = stats.ema_variance.max(0.0).sqrt();
            let alpha_long = (1.0 / (1.0 + sigma * 10.0)).clamp(0.01, 0.3);
            for (q_low, q_high, label) in [
                (0.25_f32, 0.75_f32, "ema_empirical_q25_q75"),
                (0.30_f32, 0.85_f32, "ema_empirical_q30_q85"),
                (0.35_f32, 0.90_f32, "ema_empirical_q35_q90"),
            ] {
                if let (Some(lo), Some(hi)) = (
                    stats.empirical_importance_quantile(q_low),
                    stats.empirical_importance_quantile(q_high),
                ) {
                    let t_low = lo.clamp(0.05, 0.90);
                    let t_high = hi.clamp(t_low + 0.05, 0.98);
                    candidates.push(ReplayCandidate::new(
                        label,
                        TriggerParams {
                            t_high: Some(t_high),
                            t_low: Some(t_low),
                            alpha_long: Some(alpha_long),
                            ..Default::default()
                        },
                    ));
                }
            }
        }

        candidates
    }

    /// Evaluate EMA Gaussian and empirical-quantile proposals via counterfactual
    /// trace replay under asymmetric interruption loss (`L_interrupt >> L_delay`).
    pub fn select_counterfactual_override(
        &self,
        category: &str,
        baseline: &ResolvedParams,
        trace: &[CounterfactualTraceSample],
        loss_weights: AsymmetricLossWeights,
    ) -> CounterfactualReplayReport {
        let simulator = CounterfactualReplaySimulator::new(loss_weights);
        let extra = self.build_category_candidates(category);
        simulator.replay_and_select(baseline, trace, &extra)
    }

    /// Read-only access to category stats.
    pub fn category_stats(&self) -> &HashMap<String, CategoryStats> {
        &self.category_stats
    }
}

// ---------------------------------------------------------------------------
// DriftDetector
// ---------------------------------------------------------------------------

/// EWMA-based drift detector.
///
/// Maintains an exponentially weighted moving average and variance of a signal.
/// Reports drift when `|value - ewma| > threshold_sigma * sqrt(variance)`.
#[derive(Debug, Clone)]
pub struct DriftDetector {
    ewma: f32,
    ewma_variance: f32,
    alpha: f32,
    threshold_sigma: f32,
    initialized: bool,
}

impl DriftDetector {
    /// Create a new drift detector.
    ///
    /// - `alpha`: EWMA smoothing factor (typical: 0.05–0.1).
    /// - `threshold_sigma`: number of sigma for drift threshold (typical: 2.0–3.0).
    pub fn new(alpha: f32, threshold_sigma: f32) -> Self {
        Self {
            ewma: 0.0,
            ewma_variance: 0.0,
            alpha: alpha.clamp(0.001, 0.999),
            // Clamp to a sane positive floor (review4 F13). The user-config
            // `auto_tuning.drift_threshold` is unbounded at every other layer; a
            // 0 / negative value makes `deviation.abs() > threshold_sigma * sigma`
            // fire on every observation, forcing continuous re-clustering.
            threshold_sigma: threshold_sigma.max(0.5),
            initialized: false,
        }
    }

    /// Feed a new observation. Returns `true` if drift is detected.
    pub fn observe(&mut self, value: f32) -> bool {
        if !self.initialized {
            self.ewma = value;
            self.ewma_variance = 0.0;
            self.initialized = true;
            return false;
        }

        let deviation = value - self.ewma;

        // Update EWMA
        self.ewma += self.alpha * deviation;

        // Update EWMA variance (exponentially weighted)
        self.ewma_variance =
            (1.0 - self.alpha) * (self.ewma_variance + self.alpha * deviation * deviation);

        // Check drift
        let sigma = self.ewma_variance.max(0.0).sqrt();
        if sigma < 1e-9 {
            return false;
        }

        deviation.abs() > self.threshold_sigma * sigma
    }

    /// Reset the detector state after an acknowledged drift (e.g., after re-clustering).
    pub fn reset(&mut self) {
        self.ewma = 0.0;
        self.ewma_variance = 0.0;
        self.initialized = false;
    }

    /// Current EWMA value.
    pub fn current_ewma(&self) -> f32 {
        self.ewma
    }

    /// Whether the detector has been initialized with at least one observation.
    pub fn is_initialized(&self) -> bool {
        self.initialized
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
