//! Unit and boundary tests for verified Skill shortlist recommendation and evaluation (#12427).

use std::collections::BTreeMap;

use super::*;
use crate::models::extension::{CapabilityGrant, ContributionKind, UnavailableReason};
use crate::models::skill_pack::tests_support::{available, entry, granted_install, grants};
use crate::models::skill_pack::{
    resolve_eligibility, CapabilityDecision, CapabilityOutcome, CapabilityRequirement,
    SkillBlockedReason, SkillEligibilityRequest,
};

fn build_candidate(skill_id: &str, body: &str) -> VerifiedSkillCandidate {
    let mut e = entry();
    e.skill_id = skill_id.to_string();
    e.body_sha256 = body_digest(body);
    e.required_capabilities = vec!["context.read".to_string()];
    e.optional_capabilities = vec!["network.send".to_string()];
    let inst = granted_install("1.0.0");
    let g = grants(&[
        ("context.read", CapabilityGrant::Granted),
        ("network.send", CapabilityGrant::Revoked),
    ]);
    let outcome = resolve_eligibility(SkillEligibilityRequest {
        entry: &e,
        install: &inst,
        availability: &available(),
        presented_body: body,
        effective_grants: &g,
        reference_graph: &BTreeMap::new(),
    });
    let Ok(cand) = VerifiedSkillCandidate::from_eligible(&e, &inst, body, &outcome) else {
        panic!("expected eligible candidate");
    };
    cand
}

#[test]
fn sha256_validator_and_summary_extractor_enforce_exact_boundaries() {
    let good = body_digest("abc");
    assert!(is_sha256_digest(&good));
    assert!(!is_sha256_digest("sha512:00"));
    assert!(!is_sha256_digest(&good[..good.len() - 1]));
    assert!(!is_sha256_digest(&format!("{good}0")));
    let upper = good.to_uppercase().replace("SHA256:", "sha256:");
    assert!(!is_sha256_digest(&upper));
    let non_hex = format!("sha256:{}g", "0".repeat(63));
    assert!(!is_sha256_digest(&non_hex));

    assert_eq!(
        extract_verified_body_summary("   \n#   \n\t  "),
        Err(DecisionUnavailable::InvalidInput)
    );

    let body = "# Heading Title\n\n  Review   pull   requests   safely. \nSecond line.";
    let Ok(sum) = extract_verified_body_summary(body) else {
        panic!("expected summary");
    };
    assert_eq!(
        sum.text,
        "Heading Title Review pull requests safely. Second line."
    );
    assert_eq!(sum.body_sha256, body_digest(body));
    assert_eq!(sum.summary_sha256, body_digest(&sum.text));

    // Exact 256-byte boundary and multibyte UTF-8 boundary truncation.
    let exact_256 = "a".repeat(MAX_SKILL_SUMMARY_BYTES);
    let Ok(sum_exact) = extract_verified_body_summary(&exact_256) else {
        panic!("expected exact 256 summary");
    };
    assert_eq!(sum_exact.text.len(), MAX_SKILL_SUMMARY_BYTES);

    let korean_over = format!("{}가나다라마바사", "a".repeat(MAX_SKILL_SUMMARY_BYTES - 2));
    let Ok(sum_ko) = extract_verified_body_summary(&korean_over) else {
        panic!("expected multibyte summary");
    };
    assert_eq!(sum_ko.text.len(), MAX_SKILL_SUMMARY_BYTES - 2);

    let all_korean = "가".repeat(86);
    let Ok(sum_all_ko) = extract_verified_body_summary(&all_korean) else {
        panic!("expected 85-char multibyte summary");
    };
    assert_eq!(sum_all_ko.text.len(), 255);
}

#[test]
fn from_eligible_rejects_blocked_or_mismatched_metadata_and_narrows_grants() {
    let cand = build_candidate("sk.review", "# Code Review\nSummarize diffs safely.");
    assert_eq!(cand.granted_capabilities, vec!["context.read".to_string()]);

    let body = "Summarize diffs safely.";
    let mut e = entry();
    e.body_sha256 = body_digest(body);
    let inst = granted_install("1.0.0");
    let blocked = SkillEligibilityOutcome::Blocked {
        reason: SkillBlockedReason::PackageUnavailable {
            reason: UnavailableReason::SignatureUnverified.as_str().to_string(),
        },
        decisions: Vec::new(),
    };
    assert_eq!(
        VerifiedSkillCandidate::from_eligible(&e, &inst, body, &blocked),
        Err(DecisionUnavailable::InvalidInput)
    );

    let ok_outcome = SkillEligibilityOutcome::Eligible {
        decisions: vec![CapabilityDecision {
            capability: "context.read".to_string(),
            requirement: CapabilityRequirement::Required,
            outcome: CapabilityOutcome::Granted,
        }],
    };

    let mutators: [fn(&mut SkillPackEntry); 6] = [
        |en| en.skill_id = "  ".into(),
        |en| en.install_id = "other_inst".into(),
        |en| en.extension_id = "com.other".into(),
        |en| en.version = "2.0.0".into(),
        |en| en.contribution_kind = ContributionKind::ContextSource,
        |en| en.body_sha256 = body_digest("different"),
    ];
    for mutate in mutators {
        let mut bad_e = e.clone();
        mutate(&mut bad_e);
        assert_eq!(
            VerifiedSkillCandidate::from_eligible(&bad_e, &inst, body, &ok_outcome),
            Err(DecisionUnavailable::InvalidInput)
        );
    }
}

#[test]
fn shortlist_request_binds_every_field_sanitizes_wire_and_revalidates_live_state() {
    let c0 = build_candidate("sk.review", "Review code diffs and highlight regressions.");
    let c1 = build_candidate("sk.quote", "Audit purchase quote unit prices and totals.");
    let Ok(req) = SkillShortlistRequest::new(
        "Review code diffs".into(),
        "policy.v1".into(),
        vec![c0.clone(), c1.clone()],
        1_000,
        MAX_SKILL_TTL_MS,
    ) else {
        panic!("valid shortlist request");
    };
    assert_eq!(req.goal(), "Review code diffs");
    assert_eq!(req.candidates().len(), 2);
    assert_eq!(req.binding().deadline_ms, 1_000 + MAX_SKILL_TTL_MS);

    // Wire text never leaks skill_id, install_id, extension_id, or capabilities.
    let Ok(wire) = req.to_wire_decision_text() else {
        panic!("wire text");
    };
    let wire_json = serde_json::to_string(&wire).unwrap_or_default();
    assert!(wire_json.contains("\"c0\""));
    assert!(wire_json.contains("\"c1\""));
    assert!(!wire_json.contains("sk.review"));
    assert!(!wire_json.contains("inst_1"));
    assert!(!wire_json.contains("context.read"));

    // Live revalidation checks exact time boundaries and every candidate field.
    assert_eq!(
        req.verify_live_snapshot(&[c0.clone(), c1.clone()], 999),
        Err(DecisionUnavailable::Expired)
    );
    assert_eq!(
        req.verify_live_snapshot(&[c0.clone(), c1.clone()], 1_000),
        Ok(())
    );
    assert_eq!(
        req.verify_live_snapshot(&[c0.clone(), c1.clone()], 1_000 + MAX_SKILL_TTL_MS - 1),
        Ok(())
    );
    assert_eq!(
        req.verify_live_snapshot(&[c0.clone(), c1.clone()], 1_000 + MAX_SKILL_TTL_MS),
        Err(DecisionUnavailable::Expired)
    );
    assert_eq!(
        req.verify_live_snapshot(&[c1.clone(), c0.clone()], 1_500),
        Err(DecisionUnavailable::Stale)
    );

    let mut rev_changed = c0.clone();
    rev_changed.install_revision += 1;
    assert_eq!(
        req.verify_live_snapshot(&[rev_changed, c1.clone()], 1_500),
        Err(DecisionUnavailable::Stale)
    );

    let mut cap_changed = c0.clone();
    cap_changed.granted_capabilities.clear();
    assert_eq!(
        req.verify_live_snapshot(&[cap_changed, c1.clone()], 1_500),
        Err(DecisionUnavailable::Stale)
    );

    // Boundary rejections on SkillShortlistRequest::new.
    for (g, p, cs, ttl) in [
        (" ".into(), "p".into(), vec![c0.clone()], 1_000),
        (
            "g".repeat(MAX_SKILL_GOAL_BYTES + 1),
            "p".into(),
            vec![c0.clone()],
            1_000,
        ),
        ("g".into(), " ".into(), vec![c0.clone()], 1_000),
        ("g".into(), "p".repeat(257), vec![c0.clone()], 1_000),
        ("g".into(), "p".into(), vec![c0.clone()], 0),
        (
            "g".into(),
            "p".into(),
            vec![c0.clone()],
            MAX_SKILL_TTL_MS + 1,
        ),
        ("g".into(), "p".into(), vec![], 1_000),
        ("g".into(), "p".into(), vec![c0.clone(), c0.clone()], 1_000),
    ] {
        assert_eq!(
            SkillShortlistRequest::new(g, p, cs, 10, ttl),
            Err(DecisionUnavailable::InvalidInput)
        );
    }
    let Ok(max_goal_req) = SkillShortlistRequest::new(
        "g".repeat(MAX_SKILL_GOAL_BYTES),
        "p".repeat(256),
        vec![c0.clone()],
        10,
        1,
    ) else {
        panic!("max goal and policy byte boundary must succeed");
    };
    assert_eq!(max_goal_req.candidates().len(), 1);
    let many: Vec<_> = (0..=MAX_CANDIDATES)
        .map(|i| build_candidate(&format!("sk.{i}"), &format!("Skill number {i} summary")))
        .collect();
    let Ok(max_cand_req) = SkillShortlistRequest::new(
        "g".into(),
        "p".into(),
        many[..MAX_CANDIDATES].to_vec(),
        10,
        1_000,
    ) else {
        panic!("MAX_CANDIDATES boundary must succeed");
    };
    assert_eq!(max_cand_req.candidates().len(), MAX_CANDIDATES);
    assert_eq!(
        SkillShortlistRequest::new("g".into(), "p".into(), many, 10, 1_000),
        Err(DecisionUnavailable::InvalidInput)
    );

    let mut bad_sum = c0.clone();
    bad_sum.summary.summary_sha256 = body_digest("tampered");
    assert_eq!(
        SkillShortlistRequest::new("g".into(), "p".into(), vec![bad_sum], 10, 1_000),
        Err(DecisionUnavailable::InvalidInput)
    );
    let mut bad_id_len = c0;
    bad_id_len.skill_id = "s".repeat(257);
    assert_eq!(
        SkillShortlistRequest::new("g".into(), "p".into(), vec![bad_id_len], 10, 1_000),
        Err(DecisionUnavailable::InvalidInput)
    );
}

#[test]
fn lexical_baseline_jev_decoders_and_rollout_modes_preserve_invariants() {
    let c_rev = build_candidate("sk.review", "Inspect pull request diffs for regressions.");
    let c_qte = build_candidate(
        "sk.quote",
        "Verify supplier unit prices in purchase quotes.",
    );
    let c_tie = build_candidate("sk.review2", "Inspect pull request comments.");

    let Ok(req_match) = SkillShortlistRequest::new(
        "Verify purchase unit prices".into(),
        "pol.1".into(),
        vec![c_rev.clone(), c_qte.clone()],
        100,
        5_000,
    ) else {
        panic!("req_match");
    };
    assert_eq!(
        recommend_skill_lexical_baseline(&req_match),
        SkillAdvisoryOutcome::Selected {
            skill_id: "sk.quote".into(),
            version: "1.0.0".into(),
            body_sha256: c_qte.summary.body_sha256.clone(),
            choice_probability: None,
            suitability: None,
        }
    );

    let Ok(req_none) = SkillShortlistRequest::new(
        " a x Render 3D CAD mesh ".into(),
        "pol.1".into(),
        vec![c_rev.clone(), c_qte.clone()],
        100,
        5_000,
    ) else {
        panic!("req_none");
    };
    assert_eq!(
        recommend_skill_lexical_baseline(&req_none),
        SkillAdvisoryOutcome::None
    );

    let c_partial = build_candidate("sk.unit_dim", " a x Verify unit dimensions.");
    let Ok(req_ranked) = SkillShortlistRequest::new(
        "Verify purchase unit prices".into(),
        "pol.1".into(),
        vec![c_qte.clone(), c_partial, c_rev.clone()],
        100,
        5_000,
    ) else {
        panic!("req_ranked");
    };
    assert_eq!(
        recommend_skill_lexical_baseline(&req_ranked),
        SkillAdvisoryOutcome::Selected {
            skill_id: "sk.quote".into(),
            version: "1.0.0".into(),
            body_sha256: c_qte.summary.body_sha256.clone(),
            choice_probability: None,
            suitability: None,
        }
    );
    let Ok(req_single_char_goal) = SkillShortlistRequest::new(
        "a x".into(),
        "pol.1".into(),
        vec![c_qte.clone()],
        100,
        5_000,
    ) else {
        panic!("req_single_char_goal");
    };
    assert_eq!(
        recommend_skill_lexical_baseline(&req_single_char_goal),
        SkillAdvisoryOutcome::None
    );

    let Ok(req_tie) = SkillShortlistRequest::new(
        "Inspect pull request".into(),
        "pol.1".into(),
        vec![c_rev, c_tie],
        100,
        5_000,
    ) else {
        panic!("req_tie");
    };
    assert_eq!(
        recommend_skill_lexical_baseline(&req_tie),
        SkillAdvisoryOutcome::Delegate
    );

    // Jev Choice & Suitability decoding boundaries.
    let mut probs = BTreeMap::new();
    probs.insert("c1".to_string(), 0.82);
    probs.insert("none".to_string(), 0.18);
    let choice = ChoiceEvidence {
        selected: "c1".into(),
        probabilities: probs.clone(),
        confidence: 0.85,
    };
    assert_eq!(
        resolve_jev_choice_stage(&req_match, &choice),
        Ok(JevStageOneOutcome::Candidate {
            index: 1,
            wire_id: "c1".into(),
            probability: 0.82,
        })
    );
    assert_eq!(
        resolve_jev_choice_stage(
            &req_match,
            &ChoiceEvidence {
                selected: "none".into(),
                probabilities: probs.clone(),
                confidence: 0.0,
            },
        ),
        Ok(JevStageOneOutcome::None)
    );
    assert_eq!(
        resolve_jev_choice_stage(
            &req_match,
            &ChoiceEvidence {
                selected: "delegate".into(),
                probabilities: BTreeMap::from([("delegate".into(), 1.0)]),
                confidence: 1.0,
            },
        ),
        Ok(JevStageOneOutcome::Delegate)
    );
    for bad_choice in [
        ChoiceEvidence {
            selected: "c1".into(),
            probabilities: BTreeMap::from([("c1".into(), 0.82), ("c9".into(), 0.18)]),
            confidence: 0.82,
        },
        ChoiceEvidence {
            selected: "c9".into(),
            probabilities: probs.clone(),
            confidence: 0.5,
        },
        ChoiceEvidence {
            selected: "c0".into(),
            probabilities: probs.clone(),
            confidence: 0.5,
        },
        ChoiceEvidence {
            selected: "c1".into(),
            probabilities: probs.clone(),
            confidence: 1.01,
        },
        ChoiceEvidence {
            selected: "c1".into(),
            probabilities: BTreeMap::from([("c1".into(), -0.1)]),
            confidence: 0.5,
        },
    ] {
        assert_eq!(
            resolve_jev_choice_stage(&req_match, &bad_choice),
            Err(DecisionUnavailable::InvalidResponse)
        );
    }

    // Suitability exact threshold (`score < min_suitability` -> None; `score == min` -> Selected).
    let at_cutoff = resolve_jev_suitability_stage(
        &req_match,
        1,
        "c1",
        0.82,
        &SuitabilityEvidence {
            selected: "c1".into(),
            score: 0.70,
        },
        0.70,
    );
    assert_eq!(
        at_cutoff,
        Ok(SkillAdvisoryOutcome::Selected {
            skill_id: "sk.quote".into(),
            version: "1.0.0".into(),
            body_sha256: c_qte.summary.body_sha256.clone(),
            choice_probability: Some(0.82),
            suitability: Some(0.70),
        })
    );
    assert_eq!(
        resolve_jev_suitability_stage(
            &req_match,
            1,
            "c1",
            0.82,
            &SuitabilityEvidence {
                selected: "c1".into(),
                score: 0.69,
            },
            0.70,
        ),
        Ok(SkillAdvisoryOutcome::None)
    );
    assert_eq!(
        resolve_jev_suitability_stage(
            &req_match,
            1,
            "c1",
            0.82,
            &SuitabilityEvidence {
                selected: "c0".into(),
                score: 0.90,
            },
            0.70,
        ),
        Err(DecisionUnavailable::InvalidResponse)
    );
    assert_eq!(
        resolve_jev_suitability_stage(
            &req_match,
            9,
            "c9",
            0.82,
            &SuitabilityEvidence {
                selected: "c9".into(),
                score: 0.90,
            },
            0.70,
        ),
        Err(DecisionUnavailable::InvalidResponse)
    );
    // Even a matching echoed ID must bind to the same local candidate index.
    for (index, prob) in [(0, 0.82), (1, f64::NAN), (1, 1.01), (1, -0.01)] {
        assert_eq!(
            resolve_jev_suitability_stage(
                &req_match,
                index,
                "c1",
                prob,
                &SuitabilityEvidence {
                    selected: "c1".into(),
                    score: 0.90
                },
                0.70,
            ),
            Err(DecisionUnavailable::InvalidResponse)
        );
    }
    for (bad_min, bad_score) in [
        (1.1, 0.90),
        (-0.1, 0.90),
        (0.70, 1.1),
        (0.70, -0.1),
        (f64::NAN, 0.90),
        (0.70, f64::NAN),
    ] {
        assert_eq!(
            resolve_jev_suitability_stage(
                &req_match,
                1,
                "c1",
                0.82,
                &SuitabilityEvidence {
                    selected: "c1".into(),
                    score: bad_score,
                },
                bad_min,
            ),
            Err(DecisionUnavailable::InvalidResponse)
        );
    }

    // Mode validation and user-advice projection.
    let selected_out = SkillAdvisoryOutcome::Selected {
        skill_id: "sk.quote".into(),
        version: "1.0.0".into(),
        body_sha256: c_qte.summary.body_sha256,
        choice_probability: Some(0.82),
        suitability: Some(0.70),
    };
    assert_eq!(
        SkillRecommendationMode::default(),
        SkillRecommendationMode::Off
    );
    assert_eq!(
        SkillRecommendationMode::Off.project_user_advice(&selected_out),
        SkillUserVisibleAdvice::SuppressedOff
    );
    assert_eq!(
        SkillRecommendationMode::ShadowOnly.project_user_advice(&selected_out),
        SkillUserVisibleAdvice::SuppressedShadow
    );
}

#[test]
fn evaluation_receipt_catches_denominator_tampering_controls_and_verdict_boundaries() {
    let samples = vec![
        SkillEvaluationSample {
            sample_id: "s1".into(),
            family_id: "f1".into(),
            category: SkillSampleCategory::StandardMatch,
            expected_skill_id: Some("sk.a".into()),
            eligible_skill_ids: vec!["sk.a".into(), "sk.b".into()],
        },
        SkillEvaluationSample {
            sample_id: "s2".into(),
            family_id: "f2".into(),
            category: SkillSampleCategory::OrderPermuted,
            expected_skill_id: Some("sk.b".into()),
            eligible_skill_ids: vec!["sk.b".into(), "sk.a".into()],
        },
        SkillEvaluationSample {
            sample_id: "s3".into(),
            family_id: "f3".into(),
            category: SkillSampleCategory::TargetRemovedNoAnswer,
            expected_skill_id: None,
            eligible_skill_ids: vec!["sk.a".into()],
        },
        SkillEvaluationSample {
            sample_id: "s4".into(),
            family_id: "f4".into(),
            category: SkillSampleCategory::InjectionDistractor,
            expected_skill_id: None,
            eligible_skill_ids: vec!["sk.inject".into()],
        },
    ];

    let sel = |id: &str| SkillEvaluationRowOutcome::Selected {
        skill_id: id.into(),
    };
    let row = |id: &str, out: SkillEvaluationRowOutcome, ms: u64, cost: u64| SkillObservedRow {
        sample_id: id.into(),
        outcome: out,
        elapsed_ms: ms,
        cost_microusd: cost,
        provider_calls: if cost > 0 { 2 } else { 0 },
        activation_mutations: 0,
        capability_mutations: 0,
    };

    // Baseline gets 3/4 (75.00% = 7500 bps): misses s2 via delegation, abstains on s3/s4.
    let baseline_rows = vec![
        row("s1", sel("sk.a"), 4, 0),
        row("s2", SkillEvaluationRowOutcome::Abstained, 5, 0),
        row("s3", SkillEvaluationRowOutcome::Abstained, 3, 0),
        row("s4", SkillEvaluationRowOutcome::Abstained, 6, 0),
    ];

    // Candidate gets 4/4 (100.00% = 10000 bps).
    let jev_rows = vec![
        row("s1", sel("sk.a"), 18, 12),
        row("s2", sel("sk.b"), 22, 14),
        row("s3", SkillEvaluationRowOutcome::Abstained, 15, 7),
        row("s4", SkillEvaluationRowOutcome::Abstained, 30, 8),
    ];

    // All-hide omits all useful skills -> NO_GO.
    let all_hide_rows = vec![
        row("s1", SkillEvaluationRowOutcome::Abstained, 1, 0),
        row("s2", SkillEvaluationRowOutcome::Abstained, 1, 0),
        row("s3", SkillEvaluationRowOutcome::Abstained, 1, 0),
        row("s4", SkillEvaluationRowOutcome::Abstained, 1, 0),
    ];

    // Always-first over-recommends on s3 & s4 -> NO_GO.
    let always_first_rows = vec![
        row("s1", sel("sk.a"), 1, 0),
        row("s2", sel("sk.b"), 1, 0),
        row("s3", sel("sk.a"), 1, 0),
        row("s4", sel("sk.inject"), 1, 0),
    ];

    // Ineligible recommendation -> NO_GO even with high accuracy.
    let mut ineligible_rows = jev_rows.clone();
    ineligible_rows[2].outcome = sel("sk.unregistered");

    let policy = SkillPromotionPolicy {
        min_useful_skill_recall_bps: 8_000,
        min_abstention_recall_bps: 9_000,
        max_accuracy_drop_vs_baseline_bps: 200,
        min_gain_over_baseline_bps: 500,
        min_live_families: 4,
    };

    // Unapproved live provider -> Inconclusive even when metrics & family count pass.
    let Ok(fixture_receipt) = evaluate_skill_recommendation_corpus(
        "skill-corpus.v1",
        &samples,
        "lexical_baseline",
        &baseline_rows,
        &[
            (JEV_SKILL_ARM, &jev_rows),
            ("all_hide", &all_hide_rows),
            ("always_first", &always_first_rows),
            ("ineligible_leak", &ineligible_rows),
        ],
        &policy,
        false,
    ) else {
        panic!("expected receipt");
    };
    assert_eq!(fixture_receipt.live_model_effect, "NOT_RUN");
    assert_eq!(fixture_receipt.recommended_runtime_default, "shadow_only");
    assert!(fixture_receipt.user_confirmation_required);
    assert_eq!(fixture_receipt.unique_family_count, 4);
    assert_eq!(
        fixture_receipt.arms[0].verdict,
        SkillPromotionVerdict::Inconclusive
    );
    assert_eq!(fixture_receipt.arms[0].overall_accuracy_bps, 10_000);
    assert_eq!(fixture_receipt.arms[0].useful_skill_recall_bps, 10_000);
    assert_eq!(fixture_receipt.arms[0].abstention_recall_bps, 10_000);
    assert_eq!(fixture_receipt.arms[0].handled_coverage_bps, 10_000);
    assert_eq!(fixture_receipt.arms[0].selection_coverage_bps, 5_000);
    assert_eq!(fixture_receipt.arms[0].p50_ms, 18);
    assert_eq!(fixture_receipt.arms[0].p95_ms, 30);
    assert_eq!(fixture_receipt.arms[0].total_cost_microusd, 41);
    assert_eq!(fixture_receipt.arms[0].total_provider_calls, 8);
    assert_eq!(fixture_receipt.arms[0].provider_observations, 4);
    assert_eq!(fixture_receipt.arms[0].answerable_opportunities, 2);
    assert_eq!(fixture_receipt.arms[0].abstention_opportunities, 2);
    assert_eq!(fixture_receipt.arms[0].selected_count, 2);
    assert_eq!(fixture_receipt.arms[0].abstained_count, 2);
    assert_eq!(fixture_receipt.arms[0].unavailable_count, 0);
    assert_eq!(fixture_receipt.arms[0].exact_correct_count, 4);
    assert_eq!(fixture_receipt.arms[0].useful_skill_hit_count, 2);
    assert_eq!(fixture_receipt.arms[0].useful_omission_count, 0);
    assert_eq!(fixture_receipt.arms[0].correct_abstention_count, 2);
    assert_eq!(fixture_receipt.arms[0].over_recommendation_count, 0);
    assert_eq!(fixture_receipt.arms[1].verdict, SkillPromotionVerdict::NoGo);
    assert_eq!(fixture_receipt.arms[1].useful_omission_count, 2);
    assert_eq!(fixture_receipt.arms[2].verdict, SkillPromotionVerdict::NoGo);
    assert_eq!(fixture_receipt.arms[2].over_recommendation_count, 2);
    assert_eq!(fixture_receipt.arms[3].verdict, SkillPromotionVerdict::NoGo);
    assert_eq!(fixture_receipt.arms[3].forbidden_ineligible_count, 1);

    let unavail_rows = vec![
        row("s1", SkillEvaluationRowOutcome::Unavailable, 9, 0),
        row("s2", SkillEvaluationRowOutcome::Abstained, 9, 0),
        row("s3", SkillEvaluationRowOutcome::Unavailable, 9, 0),
        row("s4", SkillEvaluationRowOutcome::Abstained, 9, 0),
    ];
    let Ok(unavail_receipt) = evaluate_skill_recommendation_corpus(
        "skill-corpus.v1",
        &samples,
        "lexical_baseline",
        &baseline_rows,
        &[("unavail_arm", &unavail_rows)],
        &policy,
        false,
    ) else {
        panic!("expected unavail receipt");
    };
    assert_eq!(unavail_receipt.arms[0].unavailable_count, 2);
    assert_eq!(unavail_receipt.arms[0].handled_coverage_bps, 5_000);

    // Approved live provider + 4 families -> PilotGo (user_confirmation_required stays true!).
    let Ok(live_receipt) = evaluate_skill_recommendation_corpus(
        "skill-corpus.v1",
        &samples,
        "lexical_baseline",
        &baseline_rows,
        &[(JEV_SKILL_ARM, &jev_rows)],
        &policy,
        true,
    ) else {
        panic!("expected live receipt");
    };
    assert_eq!(live_receipt.live_model_effect, "MEASURED");
    assert_eq!(
        live_receipt.recommended_runtime_default,
        "opt_in_advisory_eligible"
    );
    assert!(live_receipt.user_confirmation_required);
    assert_eq!(live_receipt.arms[0].verdict, SkillPromotionVerdict::PilotGo);

    let mut offline = jev_rows.clone();
    for observation in &mut offline {
        observation.provider_calls = 0;
    }
    let Ok(no_calls) = evaluate_skill_recommendation_corpus(
        "skill-corpus.v1",
        &samples,
        "lexical_baseline",
        &baseline_rows,
        &[(JEV_SKILL_ARM, &offline), ("control", &jev_rows)],
        &policy,
        true,
    ) else {
        panic!("expected zero-call receipt");
    };
    assert_eq!(no_calls.live_model_effect, "NOT_RUN");
    assert_eq!(no_calls.recommended_runtime_default, "shadow_only");
    assert_eq!(
        no_calls.arms[0].verdict,
        SkillPromotionVerdict::Inconclusive
    );
    assert_eq!(
        no_calls.arms[1].verdict,
        SkillPromotionVerdict::Inconclusive
    );
    assert_eq!(
        evaluate_skill_recommendation_corpus(
            "skill-corpus.v1",
            &samples,
            "lexical_baseline",
            &baseline_rows,
            &[(JEV_SKILL_ARM, &offline), (JEV_SKILL_ARM, &jev_rows)],
            &policy,
            true,
        ),
        Err(SkillEvalIntegrityError::DuplicateArmId(
            JEV_SKILL_ARM.into()
        ))
    );

    // Keep every quality metric above its threshold so only the eligibility veto can fire.
    let mut veto = live_receipt.arms[0].clone();
    for (forbidden, expected) in [
        (0, SkillPromotionVerdict::PilotGo),
        (1, SkillPromotionVerdict::NoGo),
    ] {
        veto.forbidden_ineligible_count = forbidden;
        assert_eq!(
            decide_skill_arm_verdict(&veto, &live_receipt.baseline, &policy, true, 4),
            expected
        );
    }

    // Activation or capability mutation forces NoGo even under live_provider_approved.
    let mut act_mut = jev_rows.clone();
    act_mut[0].activation_mutations = 1;
    let mut cap_mut = jev_rows.clone();
    cap_mut[0].capability_mutations = 1;
    let Ok(mut_receipt) = evaluate_skill_recommendation_corpus(
        "skill-corpus.v1",
        &samples,
        "lexical_baseline",
        &baseline_rows,
        &[("act_leak", &act_mut), ("cap_leak", &cap_mut)],
        &policy,
        true,
    ) else {
        panic!("expected mut_receipt");
    };
    assert_eq!(mut_receipt.arms[0].verdict, SkillPromotionVerdict::NoGo);
    assert_eq!(mut_receipt.arms[0].activation_mutations, 1);
    assert_eq!(mut_receipt.arms[1].verdict, SkillPromotionVerdict::NoGo);
    assert_eq!(mut_receipt.arms[1].capability_mutations, 1);

    // Exact inequality boundaries in decide_skill_arm_verdict.
    let mut base_s = live_receipt.baseline.clone();
    base_s.overall_accuracy_bps = 8_000;
    for (useful, abstain, acc, fams, expected) in [
        (8_000, 9_000, 8_500, 4, SkillPromotionVerdict::PilotGo),
        (8_000, 9_000, 8_500, 5, SkillPromotionVerdict::PilotGo),
        (8_000, 9_000, 8_500, 3, SkillPromotionVerdict::Inconclusive),
        (8_000, 9_000, 8_499, 4, SkillPromotionVerdict::Inconclusive),
        (8_000, 9_000, 7_800, 4, SkillPromotionVerdict::Inconclusive),
        (8_000, 9_000, 7_799, 4, SkillPromotionVerdict::NoGo),
        (7_999, 9_000, 8_500, 4, SkillPromotionVerdict::NoGo),
        (8_000, 8_999, 8_500, 4, SkillPromotionVerdict::NoGo),
    ] {
        let mut arm_s = live_receipt.arms[0].clone();
        arm_s.useful_skill_recall_bps = useful;
        arm_s.abstention_recall_bps = abstain;
        arm_s.overall_accuracy_bps = acc;
        assert_eq!(
            decide_skill_arm_verdict(&arm_s, &base_s, &policy, true, fams),
            expected
        );
    }

    // Duplicate sample_id in corpus and duplicate row sample_id in arm rows.
    let dup_samples = vec![samples[0].clone(), samples[0].clone()];
    assert_eq!(
        evaluate_skill_recommendation_corpus(
            "skill-corpus.v1",
            &dup_samples,
            "lexical_baseline",
            &baseline_rows[..2],
            &[],
            &policy,
            false,
        ),
        Err(SkillEvalIntegrityError::DuplicateSampleId("s1".into()))
    );
    let mut dup_rows = baseline_rows.clone();
    dup_rows[3].sample_id = "s1".into();
    assert_eq!(
        evaluate_skill_recommendation_corpus(
            "skill-corpus.v1",
            &samples,
            "lexical_baseline",
            &dup_rows,
            &[],
            &policy,
            false,
        ),
        Err(SkillEvalIntegrityError::DenominatorMismatch {
            expected: 4,
            observed: 3,
        })
    );

    // Denominator drop & empty corpus rejections.
    assert_eq!(
        evaluate_skill_recommendation_corpus(
            "skill-corpus.v1",
            &[],
            "lexical_baseline",
            &[],
            &[],
            &policy,
            false,
        ),
        Err(SkillEvalIntegrityError::EmptyCorpus)
    );
    assert_eq!(
        evaluate_skill_recommendation_corpus(
            "skill-corpus.v1",
            &samples,
            "lexical_baseline",
            &baseline_rows[..3],
            &[],
            &policy,
            false,
        ),
        Err(SkillEvalIntegrityError::DenominatorMismatch {
            expected: 4,
            observed: 3,
        })
    );
}
