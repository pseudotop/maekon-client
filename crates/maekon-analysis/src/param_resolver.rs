//! CSS-cascade parameter resolution (ADR-012 §4) with Shadow -> Verified -> Active
//! policy promotion and automatic rollback gate (#14405).
//!
//! Resolves final `ResolvedParams` through a 4-level cascade:
//! Default -> Regime -> Category -> Process.
//!
//! Shadow candidate overrides live strictly inside `ParamResolver`'s per-category
//! policy slots (outside `Regime`'s ADR-018 wire layout) and never affect
//! `resolve()` until promoted.

use std::collections::{HashMap, VecDeque};

use chrono::{DateTime, Utc};
use maekon_core::models::tiered_memory::{
    AsymmetricLossWeights, CounterfactualTraceSample, PolicyPromotionConfig, PolicyStage,
    PresetProfile, PromotionDecision, Regime, ReplayFeedbackOutcome, ResolvedParams,
    ShadowCandidateSnapshot, ShadowHoldReason, TriggerParams,
};
use maekon_core::models::work_session::AppCategory;

use crate::counterfactual_replay::CounterfactualReplaySimulator;

#[derive(Debug, Clone)]
struct ShadowSlot {
    candidate: TriggerParams,
    staged_at: DateTime<Utc>,
    last_observed_at: DateTime<Utc>,
    observed_samples: u64,
    baseline_loss_weighted_sum: f64,
    shadow_loss_weighted_sum: f64,
    guardrail_breaches: u64,
    stage: PolicyStage,
}

impl ShadowSlot {
    fn new(candidate: TriggerParams, now: DateTime<Utc>) -> Self {
        Self {
            candidate,
            staged_at: now,
            last_observed_at: now,
            observed_samples: 0,
            baseline_loss_weighted_sum: 0.0,
            shadow_loss_weighted_sum: 0.0,
            guardrail_breaches: 0,
            stage: PolicyStage::Shadow,
        }
    }

    fn observation_window_secs(&self) -> i64 {
        (self.last_observed_at - self.staged_at)
            .num_seconds()
            .max(0)
    }

    fn mean_baseline_loss(&self) -> f64 {
        if self.observed_samples == 0 {
            0.0
        } else {
            self.baseline_loss_weighted_sum / (self.observed_samples as f64)
        }
    }

    fn mean_shadow_loss(&self) -> f64 {
        if self.observed_samples == 0 {
            0.0
        } else {
            self.shadow_loss_weighted_sum / (self.observed_samples as f64)
        }
    }

    fn snapshot(&self) -> ShadowCandidateSnapshot {
        ShadowCandidateSnapshot {
            candidate: self.candidate.clone(),
            observed_samples: self.observed_samples,
            observation_window_secs: self.observation_window_secs(),
            mean_baseline_loss: self.mean_baseline_loss(),
            mean_shadow_loss: self.mean_shadow_loss(),
            guardrail_breaches: self.guardrail_breaches,
            stage: self.stage,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct PostPromotionOutcome {
    feedback: ReplayFeedbackOutcome,
    observed_loss: f64,
}

#[derive(Debug, Clone, Default)]
struct CategoryPolicySlot {
    previous_verified: Option<TriggerParams>,
    promoted_active: bool,
    verified_loss_baseline: Option<f64>,
    shadow: Option<ShadowSlot>,
    post_promotion_outcomes: VecDeque<PostPromotionOutcome>,
    rollback_count: u64,
}

/// Resolves trigger parameters through a 4-level CSS-style cascade:
///
/// 1. **Default** — from the role-based `PresetProfile`
/// 2. **Regime** — per-regime overrides from clustering analysis
/// 3. **Category** — per-app-category overrides (e.g., all Communication apps)
/// 4. **Process** — per-process overrides (e.g., "slack" specifically)
///
/// Each level only overrides `Some` fields; `None` fields pass through.
pub struct ParamResolver {
    global_defaults: ResolvedParams,
    category_overrides: HashMap<AppCategory, TriggerParams>,
    process_overrides: HashMap<String, TriggerParams>,
    promotion_config: PolicyPromotionConfig,
    policy_slots: HashMap<AppCategory, CategoryPolicySlot>,
}

impl ParamResolver {
    /// Create a new resolver from a preset profile with default promotion gates.
    pub fn new(preset: PresetProfile) -> Self {
        Self::with_promotion_config(preset, PolicyPromotionConfig::default())
    }

    /// Create a new resolver with explicit Shadow -> Active promotion and rollback gates.
    pub fn with_promotion_config(
        preset: PresetProfile,
        promotion_config: PolicyPromotionConfig,
    ) -> Self {
        Self {
            global_defaults: preset.default_params(),
            category_overrides: HashMap::new(),
            process_overrides: HashMap::new(),
            promotion_config,
            policy_slots: HashMap::new(),
        }
    }

    /// Return the active promotion and rollback gate configuration.
    pub fn promotion_config(&self) -> &PolicyPromotionConfig {
        &self.promotion_config
    }

    /// Resolve final params given current regime, app category, and process name.
    ///
    /// Cascade: Default -> Regime -> Category -> Process.
    /// Staged `Shadow` candidates are intentionally excluded from `resolve()`.
    pub fn resolve(
        &self,
        regime: Option<&Regime>,
        category: &AppCategory,
        process: &str,
    ) -> ResolvedParams {
        let mut params = self.global_defaults.clone();

        // Level 1: Regime overrides
        if let Some(r) = regime {
            params.apply_overrides(&r.optimal_params);
        }

        // Level 2: Category overrides (Active verified only)
        if let Some(cat_override) = self.category_overrides.get(category) {
            params.apply_overrides(cat_override);
        }

        // Level 3: Process overrides (case-insensitive)
        let process_lower = process.to_lowercase();
        if let Some(proc_override) = self.process_overrides.get(&process_lower) {
            params.apply_overrides(proc_override);
        }

        params
    }

    /// Set a category-level active override directly.
    pub fn set_category_override(&mut self, category: AppCategory, params: TriggerParams) {
        self.category_overrides.insert(category, params);
        if let Some(slot) = self.policy_slots.get_mut(&category) {
            slot.promoted_active = false;
            slot.post_promotion_outcomes.clear();
        }
    }

    /// Set a process-level override (stored lowercase).
    pub fn set_process_override(&mut self, process: String, params: TriggerParams) {
        self.process_overrides
            .insert(process.to_lowercase(), params);
    }

    /// Stage a candidate override in the `Shadow` slot without mutating `Active`
    /// resolution output.
    pub fn stage_category_shadow(
        &mut self,
        category: AppCategory,
        candidate: TriggerParams,
        now: DateTime<Utc>,
    ) {
        let slot = self.policy_slots.entry(category).or_default();
        slot.shadow = Some(ShadowSlot::new(candidate, now));
    }

    /// Record a counterfactual comparison batch for a staged `Shadow` candidate
    /// and promote `Shadow -> Verified -> Active` only when minimum sample count,
    /// observation window, guardrail, and zero-regression checks all pass.
    pub fn observe_shadow_evaluation(
        &mut self,
        category: AppCategory,
        sample_count: u64,
        baseline_asymmetric_loss: f64,
        shadow_asymmetric_loss: f64,
        shadow_guardrail_passed: bool,
        now: DateTime<Utc>,
    ) -> PromotionDecision {
        let config = self.promotion_config;
        let slot = self.policy_slots.entry(category).or_default();
        let Some(shadow) = slot.shadow.as_mut() else {
            return PromotionDecision::NoShadowCandidate;
        };

        if baseline_asymmetric_loss.is_finite() && shadow_asymmetric_loss.is_finite() {
            let weight = sample_count as f64;
            shadow.observed_samples = shadow.observed_samples.saturating_add(sample_count);
            shadow.baseline_loss_weighted_sum += baseline_asymmetric_loss.max(0.0) * weight;
            shadow.shadow_loss_weighted_sum += shadow_asymmetric_loss.max(0.0) * weight;
        }
        shadow.last_observed_at = shadow.last_observed_at.max(now);
        if !shadow_guardrail_passed {
            shadow.guardrail_breaches = shadow.guardrail_breaches.saturating_add(1);
        }

        if shadow.observed_samples < config.min_samples {
            return PromotionDecision::HeldInShadow {
                reason: ShadowHoldReason::InsufficientSamples,
            };
        }
        if shadow.observation_window_secs() < config.min_observation_window_secs {
            return PromotionDecision::HeldInShadow {
                reason: ShadowHoldReason::InsufficientObservationWindow,
            };
        }
        if shadow.guardrail_breaches > 0 {
            return PromotionDecision::HeldInShadow {
                reason: ShadowHoldReason::GuardrailViolation,
            };
        }

        let mean_baseline = shadow.mean_baseline_loss();
        let mean_shadow = shadow.mean_shadow_loss();
        let allowed_regression = config.max_asymmetric_loss_regression.max(0.0);
        if mean_shadow > mean_baseline + allowed_regression {
            return PromotionDecision::HeldInShadow {
                reason: ShadowHoldReason::AsymmetricLossRegression,
            };
        }

        // Shadow -> Verified -> Active transition.
        shadow.stage = PolicyStage::Verified;
        let promoted_params = shadow.candidate.clone();
        slot.previous_verified = self.category_overrides.get(&category).cloned();
        self.category_overrides.insert(category, promoted_params);
        slot.promoted_active = true;
        slot.verified_loss_baseline = Some(mean_shadow);
        slot.post_promotion_outcomes.clear();
        slot.shadow = None;

        PromotionDecision::PromotedToActive
    }

    /// Evaluate the staged `Shadow` candidate against the current `Active`
    /// resolved policy via counterfactual trace replay and run the promotion gate.
    pub fn evaluate_shadow_with_replay(
        &mut self,
        category: AppCategory,
        regime: Option<&Regime>,
        process: &str,
        trace: &[CounterfactualTraceSample],
        loss_weights: AsymmetricLossWeights,
        now: DateTime<Utc>,
    ) -> PromotionDecision {
        let Some(candidate) = self
            .policy_slots
            .get(&category)
            .and_then(|slot| slot.shadow.as_ref())
            .map(|shadow| shadow.candidate.clone())
        else {
            return PromotionDecision::NoShadowCandidate;
        };

        let active_baseline = self.resolve(regime, &category, process);
        let simulator = CounterfactualReplaySimulator::new(loss_weights);
        let baseline_metrics = simulator.simulate_candidate(
            &active_baseline,
            "active_baseline",
            &TriggerParams::default(),
            trace,
        );
        let shadow_metrics =
            simulator.simulate_candidate(&active_baseline, "shadow_candidate", &candidate, trace);

        self.observe_shadow_evaluation(
            category,
            trace.len() as u64,
            baseline_metrics.asymmetric_loss,
            shadow_metrics.asymmetric_loss,
            shadow_metrics.guardrail_passed,
            now,
        )
    }

    /// Monitor post-promotion feedback outcomes and automatically roll back to
    /// the prior verified `Active` snapshot if a rejection spike or loss drift
    /// exceeds configured thresholds.
    pub fn record_active_feedback(
        &mut self,
        category: AppCategory,
        feedback: ReplayFeedbackOutcome,
        observed_loss: f64,
    ) -> PromotionDecision {
        let config = self.promotion_config;
        let Some(slot) = self.policy_slots.get_mut(&category) else {
            return PromotionDecision::ActiveHealthy;
        };
        if !slot.promoted_active {
            return PromotionDecision::ActiveHealthy;
        }

        let window_cap = config.rollback_rejection_window.max(1);
        if slot.post_promotion_outcomes.len() >= window_cap {
            slot.post_promotion_outcomes.pop_front();
        }
        slot.post_promotion_outcomes
            .push_back(PostPromotionOutcome {
                feedback,
                observed_loss: if observed_loss.is_finite() {
                    observed_loss.max(0.0)
                } else {
                    0.0
                },
            });

        let total = slot.post_promotion_outcomes.len();
        let rejections = slot
            .post_promotion_outcomes
            .iter()
            .filter(|o| matches!(o.feedback, ReplayFeedbackOutcome::Rejected))
            .count();
        let rejection_rate = rejections as f64 / (total.max(1) as f64);
        let rejection_spike = rejections >= config.rollback_min_rejections
            && rejection_rate >= config.rollback_rejection_rate_threshold;

        let mean_observed_loss = slot
            .post_promotion_outcomes
            .iter()
            .map(|o| o.observed_loss)
            .sum::<f64>()
            / (total.max(1) as f64);
        let loss_drift = total >= config.rollback_min_rejections
            && slot.verified_loss_baseline.is_some_and(|verified| {
                mean_observed_loss > verified + config.rollback_loss_drift_margin
            });

        if rejection_spike || loss_drift {
            match slot.previous_verified.take() {
                Some(prev) => {
                    self.category_overrides.insert(category, prev);
                }
                None => {
                    self.category_overrides.remove(&category);
                }
            }
            slot.promoted_active = false;
            slot.verified_loss_baseline = None;
            slot.post_promotion_outcomes.clear();
            slot.rollback_count = slot.rollback_count.saturating_add(1);
            return PromotionDecision::RolledBackToPrevious;
        }

        PromotionDecision::ActiveHealthy
    }

    /// Inspect the staged `Shadow` candidate snapshot for a category, if present.
    pub fn shadow_snapshot(&self, category: &AppCategory) -> Option<ShadowCandidateSnapshot> {
        self.policy_slots
            .get(category)
            .and_then(|slot| slot.shadow.as_ref())
            .map(ShadowSlot::snapshot)
    }

    /// Inspect the stored prior verified active override for a category, if any.
    pub fn previous_verified_override(&self, category: &AppCategory) -> Option<&TriggerParams> {
        self.policy_slots
            .get(category)
            .and_then(|slot| slot.previous_verified.as_ref())
    }

    /// Return the number of automatic rollbacks executed for a category.
    pub fn rollback_count(&self, category: &AppCategory) -> u64 {
        self.policy_slots
            .get(category)
            .map_or(0, |slot| slot.rollback_count)
    }

    /// Get a reference to the current global defaults.
    pub fn global_defaults(&self) -> &ResolvedParams {
        &self.global_defaults
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod gate_tests;
#[cfg(test)]
mod tests;
