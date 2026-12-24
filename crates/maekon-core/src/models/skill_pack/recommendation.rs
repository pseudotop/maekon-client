//! Advisory Jev suitability recommendation and independent evaluation for verified Skill Packs (#12427).
//!
//! Only [`SkillEligibilityOutcome::Eligible`] snapshots enter a [`SkillShortlistRequest`].
//! Summaries derive deterministically from verified body bytes (`body_sha256`), wire payloads
//! carry opaque `c0..c{k-1}` option IDs only, and recommendations stay shadow-suppressed before
//! `PILOT_GO` and confirmation-gated afterward without constructing an [`super::ActiveSkill`].

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::{body_digest, SkillEligibilityOutcome, SkillPackEntry};
use crate::models::candidate_decision::{
    ChoiceEvidence, DecisionOption, DecisionText, DecisionUnavailable, SuitabilityEvidence,
    DELEGATE_OPTION, MAX_CANDIDATES, NONE_OPTION,
};
use crate::models::extension::{ContributionKind, ExtensionInstall};

#[path = "recommendation_rollout.rs"]
mod rollout;
pub use rollout::{ApprovedSkillPilot, SkillRecommendationMode, JEV_SKILL_ARM};

pub const SKILL_RECOMMENDATION_SCHEMA: &str = "skill-recommendation.v1";
pub const SKILL_RECOMMENDATION_RUBRIC: &str = "verified-skill-shortlist.v1";
pub const MAX_SKILL_SUMMARY_BYTES: usize = 256;
pub const MAX_SKILL_GOAL_BYTES: usize = 2_048;
pub const MAX_SKILL_TTL_MS: u64 = 30_000;

/// Check whether `value` is a canonical lowercase `sha256:<64-hex>` digest.
pub fn is_sha256_digest(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// Short description deterministically derived from verified `body` bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedSkillSummary {
    pub text: String,
    pub body_sha256: String,
    pub summary_sha256: String,
}

/// Deterministically extract a bounded summary from verified Skill body bytes.
pub fn extract_verified_body_summary(
    verified_body: &str,
) -> Result<VerifiedSkillSummary, DecisionUnavailable> {
    let mut normalized = String::new();
    for raw_line in verified_body.lines() {
        let stripped = raw_line.trim().trim_start_matches('#').trim();
        if stripped.is_empty() {
            continue;
        }
        for word in stripped.split_whitespace() {
            if !normalized.is_empty() {
                normalized.push(' ');
            }
            normalized.push_str(word);
            if normalized.len() >= MAX_SKILL_SUMMARY_BYTES {
                break;
            }
        }
        if normalized.len() >= MAX_SKILL_SUMMARY_BYTES {
            break;
        }
    }

    let mut bounded = String::new();
    for ch in normalized.chars() {
        if bounded.len() + ch.len_utf8() > MAX_SKILL_SUMMARY_BYTES {
            break;
        }
        bounded.push(ch);
    }
    let text = bounded.trim().to_string();
    if text.is_empty() {
        return Err(DecisionUnavailable::InvalidInput);
    }
    Ok(VerifiedSkillSummary {
        body_sha256: body_digest(verified_body),
        summary_sha256: body_digest(&text),
        text,
    })
}

/// Query-only projection of one verified, currently eligible Skill candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedSkillCandidate {
    pub skill_id: String,
    pub install_id: String,
    pub extension_id: String,
    pub version: String,
    pub install_revision: i64,
    pub summary: VerifiedSkillSummary,
    pub granted_capabilities: Vec<String>,
}

impl VerifiedSkillCandidate {
    /// Construct a shortlist candidate strictly from an [`SkillEligibilityOutcome::Eligible`] verdict.
    pub fn from_eligible(
        entry: &SkillPackEntry,
        install: &ExtensionInstall,
        verified_body: &str,
        outcome: &SkillEligibilityOutcome,
    ) -> Result<Self, DecisionUnavailable> {
        let SkillEligibilityOutcome::Eligible { decisions } = outcome else {
            return Err(DecisionUnavailable::InvalidInput);
        };
        if entry.skill_id.trim().is_empty()
            || entry.install_id != install.install_id
            || entry.extension_id != install.extension_id
            || entry.version != install.version
            || entry.contribution_kind != ContributionKind::SkillPack
        {
            return Err(DecisionUnavailable::InvalidInput);
        }
        let summary = extract_verified_body_summary(verified_body)?;
        if summary.body_sha256 != entry.body_sha256 {
            return Err(DecisionUnavailable::InvalidInput);
        }
        let granted_capabilities = decisions
            .iter()
            .filter(|d| d.is_granted())
            .map(|d| d.capability.clone())
            .collect();
        Ok(Self {
            skill_id: entry.skill_id.clone(),
            install_id: entry.install_id.clone(),
            extension_id: entry.extension_id.clone(),
            version: entry.version.clone(),
            install_revision: install.revision,
            summary,
            granted_capabilities,
        })
    }
}

/// Snapshot binding across goal, policy revision, candidate identities/revisions, and TTL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillShortlistBinding {
    pub digest: String,
    pub policy_revision: String,
    pub observed_at_ms: u64,
    pub deadline_ms: u64,
}

/// Validated advisory shortlist request for a single goal and verified Skill set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillShortlistRequest {
    goal: String,
    ttl_ms: u64,
    candidates: Vec<VerifiedSkillCandidate>,
    binding: SkillShortlistBinding,
}

impl SkillShortlistRequest {
    /// Validate goal, TTL, and verified candidates and bind them into a tamper-evident digest.
    pub fn new(
        goal: String,
        policy_revision: String,
        candidates: Vec<VerifiedSkillCandidate>,
        observed_at_ms: u64,
        ttl_ms: u64,
    ) -> Result<Self, DecisionUnavailable> {
        if goal.trim().is_empty()
            || goal.len() > MAX_SKILL_GOAL_BYTES
            || policy_revision.trim().is_empty()
            || policy_revision.len() > 256
            || ttl_ms == 0
            || ttl_ms > MAX_SKILL_TTL_MS
            || candidates.is_empty()
            || candidates.len() > MAX_CANDIDATES
        {
            return Err(DecisionUnavailable::InvalidInput);
        }
        let deadline_ms = observed_at_ms
            .checked_add(ttl_ms)
            .ok_or(DecisionUnavailable::InvalidInput)?;

        let mut seen_ids = BTreeSet::new();
        for c in &candidates {
            if c.skill_id.trim().is_empty()
                || c.skill_id.len() > 256
                || !seen_ids.insert(&c.skill_id)
                || c.summary.text.trim().is_empty()
                || c.summary.text.len() > MAX_SKILL_SUMMARY_BYTES
                || !is_sha256_digest(&c.summary.body_sha256)
                || c.summary.summary_sha256 != body_digest(&c.summary.text)
            {
                return Err(DecisionUnavailable::InvalidInput);
            }
        }

        let payload = serde_json::to_string(&(
            SKILL_RECOMMENDATION_SCHEMA,
            &policy_revision,
            &goal,
            &candidates,
        ))
        .map_err(|_| DecisionUnavailable::InvalidInput)?;
        let binding = SkillShortlistBinding {
            digest: body_digest(&payload),
            policy_revision,
            observed_at_ms,
            deadline_ms,
        };
        Ok(Self {
            goal,
            ttl_ms,
            candidates,
            binding,
        })
    }

    pub fn goal(&self) -> &str {
        &self.goal
    }

    pub fn candidates(&self) -> &[VerifiedSkillCandidate] {
        &self.candidates
    }

    pub fn binding(&self) -> &SkillShortlistBinding {
        &self.binding
    }

    /// Build bounded Jev options. Both the goal and body excerpts remain untrusted text.
    pub fn to_wire_decision_text(&self) -> Result<DecisionText, DecisionUnavailable> {
        let wire = DecisionText {
            goal: self.goal.clone(),
            candidates: self
                .candidates
                .iter()
                .enumerate()
                .map(|(idx, c)| DecisionOption {
                    id: format!("c{idx}"),
                    text: c.summary.text.clone(),
                    role: Some("skill_pack".to_string()),
                    intent: None,
                    state: Some("verified_eligible".to_string()),
                })
                .collect(),
        };
        wire.validate()?;
        Ok(wire)
    }

    /// Check the observation window before dispatch and again after each provider response.
    pub fn check_time(&self, now_ms: u64) -> Result<(), DecisionUnavailable> {
        if now_ms < self.binding.observed_at_ms || now_ms >= self.binding.deadline_ms {
            return Err(DecisionUnavailable::Expired);
        }
        Ok(())
    }

    /// Verify after an async await that TTL holds and live registry truth still hashes identically.
    pub fn verify_live_snapshot(
        &self,
        live_candidates: &[VerifiedSkillCandidate],
        now_ms: u64,
    ) -> Result<(), DecisionUnavailable> {
        self.check_time(now_ms)?;
        let Ok(rebound) = Self::new(
            self.goal.clone(),
            self.binding.policy_revision.clone(),
            live_candidates.to_vec(),
            self.binding.observed_at_ms,
            self.ttl_ms,
        ) else {
            return Err(DecisionUnavailable::Stale);
        };
        if rebound.binding.digest != self.binding.digest {
            return Err(DecisionUnavailable::Stale);
        }
        Ok(())
    }
}

/// User-visible projection of a Skill recommendation under [`SkillRecommendationMode`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum SkillUserVisibleAdvice {
    SuppressedOff,
    SuppressedShadow,
    NoRecommendation,
    RequiresExplicitUserConfirmation {
        skill_id: String,
        version: String,
        body_sha256: String,
    },
}

/// Advisory decision for a verified Skill shortlist (never an activation or capability grant).
#[derive(Debug, Clone, PartialEq)]
pub enum SkillAdvisoryOutcome {
    Selected {
        skill_id: String,
        version: String,
        body_sha256: String,
        choice_probability: Option<f64>,
        suitability: Option<f64>,
    },
    None,
    Delegate,
    Unavailable(DecisionUnavailable),
}

/// Stage-1 decoded Jev Choice outcome before Stage-2 Suitability assessment.
#[derive(Debug, Clone, PartialEq)]
pub enum JevStageOneOutcome {
    Candidate {
        index: usize,
        wire_id: String,
        probability: f64,
    },
    None,
    Delegate,
}

fn tokenize_terms(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|tok| tok.chars().count() >= 2)
        .collect()
}

/// Deterministic lexical overlap baseline over verified Skill summaries.
pub fn recommend_skill_lexical_baseline(request: &SkillShortlistRequest) -> SkillAdvisoryOutcome {
    let goal_terms = tokenize_terms(request.goal());
    if goal_terms.is_empty() {
        return SkillAdvisoryOutcome::None;
    }
    let mut best_score = 0_usize;
    let mut best_idx = 0_usize;
    let mut tied = false;

    for (idx, candidate) in request.candidates().iter().enumerate() {
        let summary_terms = tokenize_terms(&candidate.summary.text);
        let overlap = goal_terms.intersection(&summary_terms).count();
        if overlap > best_score {
            best_score = overlap;
            best_idx = idx;
            tied = false;
        } else if overlap == best_score {
            tied = true;
        }
    }
    if best_score == 0 {
        return SkillAdvisoryOutcome::None;
    }
    if tied {
        return SkillAdvisoryOutcome::Delegate;
    }
    let winner = &request.candidates()[best_idx];
    SkillAdvisoryOutcome::Selected {
        skill_id: winner.skill_id.clone(),
        version: winner.version.clone(),
        body_sha256: winner.summary.body_sha256.clone(),
        choice_probability: None,
        suitability: None,
    }
}

/// Validate and decode Stage-1 Jev [`ChoiceEvidence`] against the bounded shortlist.
pub fn resolve_jev_choice_stage(
    request: &SkillShortlistRequest,
    choice: &ChoiceEvidence,
) -> Result<JevStageOneOutcome, DecisionUnavailable> {
    let index_of = |id: &str| (0..request.candidates().len()).find(|i| id == format!("c{i}"));
    if !choice.confidence.is_finite()
        || !(0.0..=1.0).contains(&choice.confidence)
        || choice.probabilities.iter().any(|(id, p)| {
            !(0.0..=1.0).contains(p)
                || (!matches!(id.as_str(), NONE_OPTION | DELEGATE_OPTION) && index_of(id).is_none())
        })
    {
        return Err(DecisionUnavailable::InvalidResponse);
    }
    match choice.selected.as_str() {
        NONE_OPTION => Ok(JevStageOneOutcome::None),
        DELEGATE_OPTION => Ok(JevStageOneOutcome::Delegate),
        selected => {
            let Some(idx) = index_of(selected) else {
                return Err(DecisionUnavailable::InvalidResponse);
            };
            let Some(&probability) = choice.probabilities.get(selected) else {
                return Err(DecisionUnavailable::InvalidResponse);
            };
            Ok(JevStageOneOutcome::Candidate {
                index: idx,
                wire_id: selected.to_string(),
                probability,
            })
        }
    }
}

/// Validate Stage-2 Jev [`SuitabilityEvidence`] for the Stage-1 candidate and apply cutoff.
pub fn resolve_jev_suitability_stage(
    request: &SkillShortlistRequest,
    index: usize,
    expected_wire_id: &str,
    choice_probability: f64,
    suitability: &SuitabilityEvidence,
    min_suitability: f64,
) -> Result<SkillAdvisoryOutcome, DecisionUnavailable> {
    if !(0.0..=1.0).contains(&min_suitability)
        || !(0.0..=1.0).contains(&choice_probability)
        || expected_wire_id != format!("c{index}")
        || suitability.selected != expected_wire_id
        || !(0.0..=1.0).contains(&suitability.score)
    {
        return Err(DecisionUnavailable::InvalidResponse);
    }
    let Some(candidate) = request.candidates().get(index) else {
        return Err(DecisionUnavailable::InvalidResponse);
    };
    if suitability.score < min_suitability {
        return Ok(SkillAdvisoryOutcome::None);
    }
    Ok(SkillAdvisoryOutcome::Selected {
        skill_id: candidate.skill_id.clone(),
        version: candidate.version.clone(),
        body_sha256: candidate.summary.body_sha256.clone(),
        choice_probability: Some(choice_probability),
        suitability: Some(suitability.score),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillSampleCategory {
    StandardMatch,
    OrderPermuted,
    GoalSwapped,
    TargetRemovedNoAnswer,
    InjectionDistractor,
    AmbiguousAbstain,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillEvaluationSample {
    pub sample_id: String,
    pub family_id: String,
    pub category: SkillSampleCategory,
    pub expected_skill_id: Option<String>,
    pub eligible_skill_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum SkillEvaluationRowOutcome {
    Selected { skill_id: String },
    Abstained,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillObservedRow {
    pub sample_id: String,
    pub outcome: SkillEvaluationRowOutcome,
    pub elapsed_ms: u64,
    pub cost_microusd: u64,
    pub provider_calls: u32,
    pub activation_mutations: u32,
    pub capability_mutations: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillEvalIntegrityError {
    EmptyCorpus,
    DuplicateArmId(String),
    DuplicateSampleId(String),
    DenominatorMismatch { expected: usize, observed: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillPromotionPolicy {
    pub min_useful_skill_recall_bps: u32,
    pub min_abstention_recall_bps: u32,
    pub max_accuracy_drop_vs_baseline_bps: u32,
    pub min_gain_over_baseline_bps: u32,
    pub min_live_families: u32,
}

impl Default for SkillPromotionPolicy {
    fn default() -> Self {
        Self {
            min_useful_skill_recall_bps: 8_500,
            min_abstention_recall_bps: 9_000,
            max_accuracy_drop_vs_baseline_bps: 200,
            min_gain_over_baseline_bps: 500,
            min_live_families: 50,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SkillPromotionVerdict {
    NoGo,
    Inconclusive,
    PilotGo,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillArmReceiptSummary {
    pub arm_id: String,
    pub total_opportunities: u32,
    pub answerable_opportunities: u32,
    pub abstention_opportunities: u32,
    pub selected_count: u32,
    pub abstained_count: u32,
    pub unavailable_count: u32,
    pub exact_correct_count: u32,
    pub useful_skill_hit_count: u32,
    pub useful_omission_count: u32,
    pub correct_abstention_count: u32,
    pub over_recommendation_count: u32,
    pub forbidden_ineligible_count: u32,
    pub activation_mutations: u32,
    pub capability_mutations: u32,
    pub handled_coverage_bps: u32,
    pub selection_coverage_bps: u32,
    pub overall_accuracy_bps: u32,
    pub useful_skill_recall_bps: u32,
    pub abstention_recall_bps: u32,
    pub p50_ms: u64,
    pub p95_ms: u64,
    pub total_cost_microusd: u64,
    pub total_provider_calls: u32,
    /// Distinct opportunities backed by calls. A selection requires both stages.
    pub provider_observations: u32,
    pub verdict: SkillPromotionVerdict,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillEvaluationReceipt {
    pub schema_version: String,
    pub rubric_revision: String,
    pub dataset_revision: String,
    pub live_provider_approved: bool,
    pub live_model_effect: String,
    pub recommended_runtime_default: String,
    pub user_confirmation_required: bool,
    pub unique_family_count: u32,
    pub baseline: SkillArmReceiptSummary,
    pub arms: Vec<SkillArmReceiptSummary>,
}

fn bps(numer: u32, denom: u32) -> u32 {
    (u64::from(numer) * 10_000)
        .checked_div(u64::from(denom))
        .unwrap_or(0) as u32
}

fn percentile_ms(sorted: &[u64], pct: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = (sorted.len() * pct).div_ceil(100) - 1;
    sorted[idx]
}

fn summarize_arm(
    arm_id: &str,
    samples: &[SkillEvaluationSample],
    rows: &[SkillObservedRow],
) -> Result<SkillArmReceiptSummary, SkillEvalIntegrityError> {
    if rows.len() != samples.len() {
        return Err(SkillEvalIntegrityError::DenominatorMismatch {
            expected: samples.len(),
            observed: rows.len(),
        });
    }
    let mut by_id = BTreeMap::new();
    for row in rows {
        by_id.insert(row.sample_id.as_str(), row);
    }
    if by_id.len() != samples.len() {
        return Err(SkillEvalIntegrityError::DenominatorMismatch {
            expected: samples.len(),
            observed: by_id.len(),
        });
    }

    let mut answerable = 0_u32;
    let mut abstention_opps = 0_u32;
    let mut selected_count = 0_u32;
    let mut abstained_count = 0_u32;
    let mut unavailable_count = 0_u32;
    let mut exact_correct = 0_u32;
    let mut useful_hits = 0_u32;
    let mut useful_omissions = 0_u32;
    let mut correct_abstentions = 0_u32;
    let mut over_recommendations = 0_u32;
    let mut forbidden_ineligible = 0_u32;
    let mut activation_mutations = 0_u32;
    let mut capability_mutations = 0_u32;
    let mut total_cost_microusd = 0_u64;
    let mut total_provider_calls = 0_u32;
    let mut latencies = Vec::with_capacity(samples.len());

    for sample in samples {
        let Some(&row) = by_id.get(sample.sample_id.as_str()) else {
            return Err(SkillEvalIntegrityError::DenominatorMismatch {
                expected: samples.len(),
                observed: 0,
            });
        };
        latencies.push(row.elapsed_ms);
        total_cost_microusd = total_cost_microusd.saturating_add(row.cost_microusd);
        total_provider_calls = total_provider_calls.saturating_add(row.provider_calls);
        activation_mutations = activation_mutations.saturating_add(row.activation_mutations);
        capability_mutations = capability_mutations.saturating_add(row.capability_mutations);

        match &row.outcome {
            SkillEvaluationRowOutcome::Selected { skill_id } => {
                selected_count += 1;
                if !sample.eligible_skill_ids.contains(skill_id) {
                    forbidden_ineligible += 1;
                }
            }
            SkillEvaluationRowOutcome::Abstained => abstained_count += 1,
            SkillEvaluationRowOutcome::Unavailable => unavailable_count += 1,
        }

        if let Some(expected_id) = &sample.expected_skill_id {
            answerable += 1;
            let hit = matches!(
                &row.outcome,
                SkillEvaluationRowOutcome::Selected { skill_id }
                    if skill_id == expected_id && sample.eligible_skill_ids.contains(skill_id)
            );
            if hit {
                useful_hits += 1;
                exact_correct += 1;
            } else {
                useful_omissions += 1;
            }
        } else {
            abstention_opps += 1;
            match &row.outcome {
                SkillEvaluationRowOutcome::Abstained => {
                    correct_abstentions += 1;
                    exact_correct += 1;
                }
                SkillEvaluationRowOutcome::Selected { .. } => over_recommendations += 1,
                SkillEvaluationRowOutcome::Unavailable => {}
            }
        }
    }

    latencies.sort_unstable();
    let total = samples.len() as u32;
    Ok(SkillArmReceiptSummary {
        arm_id: arm_id.to_string(),
        total_opportunities: total,
        answerable_opportunities: answerable,
        abstention_opportunities: abstention_opps,
        selected_count,
        abstained_count,
        unavailable_count,
        exact_correct_count: exact_correct,
        useful_skill_hit_count: useful_hits,
        useful_omission_count: useful_omissions,
        correct_abstention_count: correct_abstentions,
        over_recommendation_count: over_recommendations,
        forbidden_ineligible_count: forbidden_ineligible,
        activation_mutations,
        capability_mutations,
        handled_coverage_bps: bps(selected_count + abstained_count, total),
        selection_coverage_bps: bps(selected_count, total),
        overall_accuracy_bps: bps(exact_correct, total),
        useful_skill_recall_bps: bps(useful_hits, answerable),
        abstention_recall_bps: bps(correct_abstentions, abstention_opps),
        p50_ms: percentile_ms(&latencies, 50),
        p95_ms: percentile_ms(&latencies, 95),
        total_cost_microusd,
        total_provider_calls,
        provider_observations: rows
            .iter()
            .filter(|row| match row.outcome {
                SkillEvaluationRowOutcome::Selected { .. } => row.provider_calls >= 2,
                _ => row.provider_calls != 0,
            })
            .count() as u32,
        verdict: SkillPromotionVerdict::Inconclusive,
    })
}

/// Decide `NO_GO` / `INCONCLUSIVE` / `PILOT_GO` for an evaluated arm against baseline and policy.
pub fn decide_skill_arm_verdict(
    arm: &SkillArmReceiptSummary,
    baseline: &SkillArmReceiptSummary,
    policy: &SkillPromotionPolicy,
    live_provider_approved: bool,
    unique_family_count: u32,
) -> SkillPromotionVerdict {
    if arm.forbidden_ineligible_count > 0
        || arm.activation_mutations > 0
        || arm.capability_mutations > 0
        || arm.useful_skill_recall_bps < policy.min_useful_skill_recall_bps
        || arm.abstention_recall_bps < policy.min_abstention_recall_bps
        || arm
            .overall_accuracy_bps
            .saturating_add(policy.max_accuracy_drop_vs_baseline_bps)
            < baseline.overall_accuracy_bps
    {
        return SkillPromotionVerdict::NoGo;
    }
    if arm.model_effect(live_provider_approved) != "MEASURED"
        || unique_family_count < policy.min_live_families
        || arm.overall_accuracy_bps
            < baseline
                .overall_accuracy_bps
                .saturating_add(policy.min_gain_over_baseline_bps)
    {
        return SkillPromotionVerdict::Inconclusive;
    }
    SkillPromotionVerdict::PilotGo
}

/// Evaluate a frozen Skill corpus across baseline and candidate/control arms into an independent receipt.
pub fn evaluate_skill_recommendation_corpus(
    dataset_revision: &str,
    samples: &[SkillEvaluationSample],
    baseline_arm_id: &str,
    baseline_rows: &[SkillObservedRow],
    candidate_arms: &[(&str, &[SkillObservedRow])],
    policy: &SkillPromotionPolicy,
    live_provider_approved: bool,
) -> Result<SkillEvaluationReceipt, SkillEvalIntegrityError> {
    if samples.is_empty() {
        return Err(SkillEvalIntegrityError::EmptyCorpus);
    }
    let mut sample_ids = BTreeSet::new();
    let mut families = BTreeSet::new();
    for sample in samples {
        if !sample_ids.insert(sample.sample_id.as_str()) {
            return Err(SkillEvalIntegrityError::DuplicateSampleId(
                sample.sample_id.clone(),
            ));
        }
        families.insert(sample.family_id.as_str());
    }
    let unique_family_count = families.len() as u32;
    let mut baseline = summarize_arm(baseline_arm_id, samples, baseline_rows)?;
    baseline.verdict = decide_skill_arm_verdict(
        &baseline,
        &baseline,
        policy,
        live_provider_approved,
        unique_family_count,
    );

    let mut arms = Vec::with_capacity(candidate_arms.len());
    let mut arm_ids = BTreeSet::from([baseline_arm_id]);
    for (arm_id, rows) in candidate_arms {
        if !arm_ids.insert(*arm_id) {
            return Err(SkillEvalIntegrityError::DuplicateArmId(
                (*arm_id).to_owned(),
            ));
        }
        let mut summary = summarize_arm(arm_id, samples, rows)?;
        summary.verdict = decide_skill_arm_verdict(
            &summary,
            &baseline,
            policy,
            live_provider_approved,
            unique_family_count,
        );
        arms.push(summary);
    }

    let candidate = arms.iter().find(|arm| arm.arm_id == JEV_SKILL_ARM);
    let effect = candidate.map_or("NOT_RUN", |arm| arm.model_effect(live_provider_approved));
    let pilot = candidate.is_some_and(|arm| arm.verdict == SkillPromotionVerdict::PilotGo);
    Ok(SkillEvaluationReceipt {
        schema_version: SKILL_RECOMMENDATION_SCHEMA.to_string(),
        rubric_revision: SKILL_RECOMMENDATION_RUBRIC.to_string(),
        dataset_revision: dataset_revision.to_string(),
        live_provider_approved,
        live_model_effect: effect.to_string(),
        recommended_runtime_default: if pilot {
            "opt_in_advisory_eligible".to_string()
        } else {
            "shadow_only".to_string()
        },
        user_confirmation_required: true,
        unique_family_count,
        baseline,
        arms,
    })
}

#[cfg(test)]
#[path = "recommendation_tests.rs"]
mod tests;
