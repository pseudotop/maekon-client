//! Promotion requires a measured candidate and an independently approved receipt.

use super::{
    body_digest, decide_skill_arm_verdict, DecisionUnavailable, SkillAdvisoryOutcome,
    SkillArmReceiptSummary, SkillEvaluationReceipt, SkillPromotionPolicy, SkillPromotionVerdict,
    SkillUserVisibleAdvice, SKILL_RECOMMENDATION_RUBRIC, SKILL_RECOMMENDATION_SCHEMA,
};

pub const JEV_SKILL_ARM: &str = "jev_shadow_candidate";

impl SkillArmReceiptSummary {
    /// Control traffic and the lexical baseline never count as Jev measurements.
    pub(super) fn model_effect(&self, provider_approved: bool) -> &'static str {
        if !provider_approved || self.arm_id != JEV_SKILL_ARM || self.total_provider_calls == 0 {
            "NOT_RUN"
        } else if self.provider_observations == self.total_opportunities
            && self.total_provider_calls
                >= self.total_opportunities.saturating_add(self.selected_count)
        {
            "MEASURED"
        } else {
            "PARTIAL"
        }
    }
}

impl SkillEvaluationReceipt {
    /// The approval authority pins the compact JSON of the entire receipt, including controls.
    pub fn digest(&self) -> Result<String, DecisionUnavailable> {
        serde_json::to_string(self)
            .map(|json| body_digest(&json))
            .map_err(|_| DecisionUnavailable::InvalidInput)
    }
}

/// Only the checked constructor can mint this proof. Never deserialize it from settings or IPC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovedSkillPilot {
    receipt_sha256: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SkillRecommendationMode {
    #[default]
    Off,
    ShadowOnly,
    OptInAdvisory(ApprovedSkillPilot),
}

impl SkillRecommendationMode {
    /// The pin must come from trusted approval state, independently of the submitted receipt.
    /// Reapply the production thresholds even when the experiment used a weaker policy.
    pub fn opt_in_advisory(
        receipt: &SkillEvaluationReceipt,
        approved_receipt_sha256: &str,
    ) -> Result<Self, DecisionUnavailable> {
        let denied = DecisionUnavailable::ApprovalMissing;
        let digest = receipt.digest()?;
        if digest != approved_receipt_sha256
            || receipt.schema_version != SKILL_RECOMMENDATION_SCHEMA
            || receipt.rubric_revision != SKILL_RECOMMENDATION_RUBRIC
            || receipt.dataset_revision.trim().is_empty()
            || receipt.baseline.arm_id != "lexical_baseline"
            || receipt.live_model_effect != "MEASURED"
            || receipt.recommended_runtime_default != "opt_in_advisory_eligible"
            || !receipt.user_confirmation_required
        {
            return Err(denied);
        }
        let mut candidates = receipt.arms.iter().filter(|a| a.arm_id == JEV_SKILL_ARM);
        let Some(arm) = candidates.next() else {
            return Err(denied);
        };
        if candidates.next().is_some()
            || arm.total_opportunities != receipt.baseline.total_opportunities
            || arm.total_opportunities < receipt.unique_family_count
            || arm.verdict != SkillPromotionVerdict::PilotGo
            || decide_skill_arm_verdict(
                arm,
                &receipt.baseline,
                &SkillPromotionPolicy::default(),
                receipt.live_provider_approved,
                receipt.unique_family_count,
            ) != SkillPromotionVerdict::PilotGo
        {
            return Err(denied);
        }
        Ok(Self::OptInAdvisory(ApprovedSkillPilot {
            receipt_sha256: digest,
        }))
    }

    pub fn project_user_advice(&self, outcome: &SkillAdvisoryOutcome) -> SkillUserVisibleAdvice {
        match (self, outcome) {
            (Self::Off, _) => SkillUserVisibleAdvice::SuppressedOff,
            (Self::ShadowOnly, _) => SkillUserVisibleAdvice::SuppressedShadow,
            (
                Self::OptInAdvisory(_),
                SkillAdvisoryOutcome::Selected {
                    skill_id,
                    version,
                    body_sha256,
                    choice_probability: Some(_),
                    suitability: Some(_),
                },
            ) => SkillUserVisibleAdvice::RequiresExplicitUserConfirmation {
                skill_id: skill_id.clone(),
                version: version.clone(),
                body_sha256: body_sha256.clone(),
            },
            (Self::OptInAdvisory(_), _) => SkillUserVisibleAdvice::NoRecommendation,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        evaluate_skill_recommendation_corpus, SkillEvaluationRowOutcome, SkillEvaluationSample,
        SkillObservedRow, SkillSampleCategory,
    };
    use super::*;

    // Construct evaluation rows locally. These tests exercise the gate without calling a provider.
    fn fixture_with_calls(observed: usize, selection_calls: u32) -> SkillEvaluationReceipt {
        let mut samples = Vec::new();
        let mut baseline = Vec::new();
        let mut candidate = Vec::new();
        for i in 0..50 {
            let answer = (i % 2 == 0).then(|| "review".to_owned());
            samples.push(SkillEvaluationSample {
                sample_id: i.to_string(),
                family_id: format!("family-{i}"),
                category: if answer.is_some() {
                    SkillSampleCategory::StandardMatch
                } else {
                    SkillSampleCategory::TargetRemovedNoAnswer
                },
                expected_skill_id: answer.clone(),
                eligible_skill_ids: answer.iter().cloned().collect(),
            });
            let row = SkillObservedRow {
                sample_id: i.to_string(),
                outcome: SkillEvaluationRowOutcome::Abstained,
                elapsed_ms: 1,
                cost_microusd: 0,
                provider_calls: 0,
                activation_mutations: 0,
                capability_mutations: 0,
            };
            baseline.push(row.clone());
            candidate.push(SkillObservedRow {
                provider_calls: if i >= observed {
                    0
                } else if answer.is_some() {
                    selection_calls
                } else {
                    1
                },
                outcome: match answer {
                    Some(skill_id) => SkillEvaluationRowOutcome::Selected { skill_id },
                    None => SkillEvaluationRowOutcome::Abstained,
                },
                ..row
            });
        }
        evaluate_skill_recommendation_corpus(
            "test-only.v1",
            &samples,
            "lexical_baseline",
            &baseline,
            &[(JEV_SKILL_ARM, &candidate)],
            &SkillPromotionPolicy::default(),
            true,
        )
        .unwrap_or_else(|e| panic!("fixture: {e:?}"))
    }

    fn fixture(observed: usize) -> SkillEvaluationReceipt {
        fixture_with_calls(observed, 2)
    }

    fn pinned(
        receipt: &SkillEvaluationReceipt,
    ) -> Result<SkillRecommendationMode, DecisionUnavailable> {
        SkillRecommendationMode::opt_in_advisory(receipt, &receipt.digest()?)
    }

    #[test]
    fn approval_and_partial_traffic_cannot_stand_in_for_a_measured_corpus() {
        let one_stage = fixture_with_calls(50, 1);
        assert_eq!(one_stage.arms[0].provider_observations, 25);
        assert_eq!(one_stage.live_model_effect, "PARTIAL");
        assert_eq!(
            one_stage.arms[0].verdict,
            SkillPromotionVerdict::Inconclusive
        );
        let extra_calls = fixture_with_calls(50, 3);
        assert_eq!(extra_calls.live_model_effect, "MEASURED");
        let expected_pin = extra_calls
            .digest()
            .unwrap_or_else(|e| panic!("receipt digest: {e:?}"));
        assert_eq!(
            pinned(&extra_calls),
            Ok(SkillRecommendationMode::OptInAdvisory(ApprovedSkillPilot {
                receipt_sha256: expected_pin,
            }))
        );
        for (observed, effect) in [(0, "NOT_RUN"), (1, "PARTIAL"), (49, "PARTIAL")] {
            let receipt = fixture(observed);
            assert_eq!(receipt.arms[0].provider_observations, observed as u32);
            assert_eq!(receipt.live_model_effect, effect);
            assert_eq!(receipt.arms[0].verdict, SkillPromotionVerdict::Inconclusive);
            assert_eq!(receipt.recommended_runtime_default, "shadow_only");
            assert_eq!(pinned(&receipt), Err(DecisionUnavailable::ApprovalMissing));
        }
    }

    #[test]
    fn approval_pins_the_entire_receipt_and_never_exposes_lexical_advice() {
        let mut receipt = fixture(50);
        let pin = receipt.digest().unwrap_or_else(|e| panic!("digest: {e:?}"));
        assert_eq!(receipt.live_model_effect, "MEASURED");
        let mode = SkillRecommendationMode::opt_in_advisory(&receipt, &pin)
            .unwrap_or_else(|e| panic!("approved receipt rejected: {e:?}"));
        let selected = |score| SkillAdvisoryOutcome::Selected {
            skill_id: "review".into(),
            version: "1.0.0".into(),
            body_sha256: body_digest("Review code"),
            choice_probability: score,
            suitability: score,
        };
        assert!(matches!(
            mode.project_user_advice(&selected(Some(0.9))),
            SkillUserVisibleAdvice::RequiresExplicitUserConfirmation { skill_id, .. } if skill_id == "review"
        ));
        for hidden in [
            selected(None),
            SkillAdvisoryOutcome::None,
            SkillAdvisoryOutcome::Delegate,
        ] {
            assert_eq!(
                mode.project_user_advice(&hidden),
                SkillUserVisibleAdvice::NoRecommendation
            );
        }
        let denied = Err(DecisionUnavailable::ApprovalMissing);
        assert_eq!(
            SkillRecommendationMode::opt_in_advisory(&receipt, &body_digest("arbitrary")),
            denied
        );
        receipt.arms[0].p95_ms += 1;
        assert_eq!(
            SkillRecommendationMode::opt_in_advisory(&receipt, &pin),
            denied
        );
    }

    #[test]
    fn even_a_matching_pin_cannot_promote_an_invalid_or_ambiguous_candidate() {
        let good = fixture(50);
        let reject = |change: fn(&mut SkillEvaluationReceipt)| {
            let mut altered = good.clone();
            change(&mut altered);
            assert_eq!(pinned(&altered), Err(DecisionUnavailable::ApprovalMissing));
        };
        reject(|r| r.schema_version.clear());
        reject(|r| r.rubric_revision.clear());
        reject(|r| r.dataset_revision.clear());
        reject(|r| r.baseline.arm_id = "other".into());
        reject(|r| r.live_provider_approved = false);
        reject(|r| r.live_model_effect = "NOT_RUN".into());
        reject(|r| r.recommended_runtime_default = "shadow_only".into());
        reject(|r| r.user_confirmation_required = false);
        reject(|r| r.unique_family_count = 49);
        reject(|r| r.unique_family_count = 51);
        reject(|r| r.baseline.total_opportunities = 51);
        reject(|r| r.arms[0].arm_id = "control".into());
        reject(|r| r.arms.push(r.arms[0].clone()));
        reject(|r| r.arms[0].verdict = SkillPromotionVerdict::NoGo);
        reject(|r| r.arms[0].verdict = SkillPromotionVerdict::Inconclusive);
        reject(|r| r.arms[0].forbidden_ineligible_count = 1);
        reject(|r| r.arms[0].provider_observations = 0);
        reject(|r| r.arms[0].total_provider_calls = 0);
        reject(|r| r.arms[0].total_provider_calls = 74);
    }
}
