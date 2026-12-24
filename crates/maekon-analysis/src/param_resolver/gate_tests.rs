use chrono::{Duration, TimeZone, Utc};
use maekon_core::models::tiered_memory::{
    AsymmetricLossWeights, PolicyPromotionConfig, PolicyStage, PresetProfile, PromotionDecision,
    ReplayFeedbackOutcome, ShadowHoldReason, TriggerParams,
};
use maekon_core::models::work_session::AppCategory;

use super::ParamResolver;

fn t0() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 1, 9, 0, 0).unwrap()
}

#[test]
fn getters_empty_shadow_and_exact_promotion_gate_boundaries() {
    let custom_cfg = PolicyPromotionConfig {
        min_samples: 10,
        min_observation_window_secs: 600,
        max_asymmetric_loss_regression: 0.10,
        rollback_rejection_window: 4,
        rollback_min_rejections: 2,
        rollback_rejection_rate_threshold: 0.50,
        rollback_loss_drift_margin: 0.20,
    };
    let mut resolver = ParamResolver::with_promotion_config(PresetProfile::Developer, custom_cfg);
    assert_eq!(resolver.promotion_config(), &custom_cfg);
    assert_eq!(
        resolver.global_defaults(),
        &PresetProfile::Developer.default_params()
    );
    assert_eq!(resolver.rollback_count(&AppCategory::Development), 0);
    assert!(resolver
        .shadow_snapshot(&AppCategory::Development)
        .is_none());
    assert!(resolver
        .previous_verified_override(&AppCategory::Development)
        .is_none());

    // Without staged shadow, observe and replay both return NoShadowCandidate.
    assert_eq!(
        resolver.observe_shadow_evaluation(AppCategory::Development, 10, 1.0, 0.5, true, t0()),
        PromotionDecision::NoShadowCandidate
    );
    assert_eq!(
        resolver.evaluate_shadow_with_replay(
            AppCategory::Development,
            None,
            "VSCode",
            &[],
            AsymmetricLossWeights::default(),
            t0()
        ),
        PromotionDecision::NoShadowCandidate
    );

    // Stage shadow and check zero-sample snapshot defaults.
    let cand = TriggerParams {
        t_high: Some(0.83),
        ..Default::default()
    };
    resolver.stage_category_shadow(AppCategory::Development, cand.clone(), t0());
    let snap0 = resolver.shadow_snapshot(&AppCategory::Development).unwrap();
    assert_eq!(snap0.candidate, cand);
    assert_eq!(snap0.observed_samples, 0);
    assert_eq!(snap0.observation_window_secs, 0);
    assert!((snap0.mean_baseline_loss - 0.0).abs() < 1e-12);
    assert!((snap0.mean_shadow_loss - 0.0).abs() < 1e-12);
    assert_eq!(snap0.guardrail_breaches, 0);
    assert_eq!(snap0.stage, PolicyStage::Shadow);

    // Zero samples or NaN losses must not mutate weighted sums.
    assert_eq!(
        resolver.observe_shadow_evaluation(
            AppCategory::Development,
            0,
            10.0,
            10.0,
            true,
            t0() + Duration::seconds(100)
        ),
        PromotionDecision::HeldInShadow {
            reason: ShadowHoldReason::InsufficientSamples,
        }
    );
    assert_eq!(
        resolver.observe_shadow_evaluation(
            AppCategory::Development,
            5,
            f64::NAN,
            0.5,
            true,
            t0() + Duration::seconds(100)
        ),
        PromotionDecision::HeldInShadow {
            reason: ShadowHoldReason::InsufficientSamples,
        }
    );
    assert_eq!(
        resolver
            .shadow_snapshot(&AppCategory::Development)
            .unwrap()
            .observed_samples,
        0
    );

    // Two weighted batches: 4 samples (base=1.0, shadow=0.5) + 5 samples (base=2.0, shadow=1.4)
    // -> total=9 (<10), mean_base=(4+10)/9=14/9, mean_shadow=(2+7)/9=1.0, window=599s (<600).
    assert_eq!(
        resolver.observe_shadow_evaluation(
            AppCategory::Development,
            4,
            1.0,
            0.5,
            true,
            t0() + Duration::seconds(300)
        ),
        PromotionDecision::HeldInShadow {
            reason: ShadowHoldReason::InsufficientSamples,
        }
    );
    assert_eq!(
        resolver.observe_shadow_evaluation(
            AppCategory::Development,
            5,
            2.0,
            1.4,
            true,
            t0() + Duration::seconds(599)
        ),
        PromotionDecision::HeldInShadow {
            reason: ShadowHoldReason::InsufficientSamples,
        }
    );
    let snap9 = resolver.shadow_snapshot(&AppCategory::Development).unwrap();
    assert_eq!(snap9.observed_samples, 9);
    assert_eq!(snap9.observation_window_secs, 599);
    assert!((snap9.mean_baseline_loss - (14.0 / 9.0)).abs() < 1e-12);
    assert!((snap9.mean_shadow_loss - 1.0).abs() < 1e-12);

    // 1 more sample at 599s -> observed=10 (>=10), window=599 (<600) -> InsufficientObservationWindow.
    assert_eq!(
        resolver.observe_shadow_evaluation(
            AppCategory::Development,
            1,
            2.0,
            1.0,
            true,
            t0() + Duration::seconds(599)
        ),
        PromotionDecision::HeldInShadow {
            reason: ShadowHoldReason::InsufficientObservationWindow,
        }
    );

    // Earlier timestamp must not shrink observation_window_secs; exact 600s promotes!
    assert_eq!(
        resolver.observe_shadow_evaluation(
            AppCategory::Development,
            0,
            0.0,
            0.0,
            true,
            t0() + Duration::seconds(100)
        ),
        PromotionDecision::HeldInShadow {
            reason: ShadowHoldReason::InsufficientObservationWindow,
        }
    );
    assert_eq!(
        resolver.observe_shadow_evaluation(
            AppCategory::Development,
            0,
            0.0,
            0.0,
            true,
            t0() + Duration::seconds(600)
        ),
        PromotionDecision::PromotedToActive
    );
}

#[test]
fn guardrail_violation_and_exact_allowed_regression_boundary() {
    let cfg = PolicyPromotionConfig {
        min_samples: 10,
        min_observation_window_secs: 600,
        max_asymmetric_loss_regression: 0.10,
        ..PolicyPromotionConfig::default()
    };
    let mut resolver = ParamResolver::with_promotion_config(PresetProfile::General, cfg);

    // Guardrail breach holds candidate even with better loss, samples, and window.
    resolver.stage_category_shadow(
        AppCategory::Browser,
        TriggerParams {
            t_high: Some(0.80),
            ..Default::default()
        },
        t0(),
    );
    assert_eq!(
        resolver.observe_shadow_evaluation(
            AppCategory::Browser,
            10,
            2.0,
            0.2,
            false,
            t0() + Duration::seconds(600)
        ),
        PromotionDecision::HeldInShadow {
            reason: ShadowHoldReason::GuardrailViolation,
        }
    );
    assert_eq!(
        resolver
            .shadow_snapshot(&AppCategory::Browser)
            .unwrap()
            .guardrail_breaches,
        1
    );

    // Exact regression boundary: mean_shadow == mean_baseline + 0.10 (1.10 == 1.00 + 0.10) promotes!
    resolver.stage_category_shadow(
        AppCategory::Browser,
        TriggerParams {
            t_high: Some(0.81),
            ..Default::default()
        },
        t0(),
    );
    assert_eq!(
        resolver.observe_shadow_evaluation(
            AppCategory::Browser,
            10,
            1.0,
            1.10,
            true,
            t0() + Duration::seconds(600)
        ),
        PromotionDecision::PromotedToActive
    );
    assert!(
        (resolver
            .resolve(None, &AppCategory::Browser, "chrome")
            .t_high
            - 0.81)
            .abs()
            < 1e-5
    );
}

#[test]
fn rollback_handles_non_promoted_eviction_loss_drift_and_none_previous_baseline() {
    let cfg = PolicyPromotionConfig {
        min_samples: 10,
        min_observation_window_secs: 600,
        max_asymmetric_loss_regression: 0.0,
        rollback_rejection_window: 4,
        rollback_min_rejections: 2,
        rollback_rejection_rate_threshold: 0.50,
        rollback_loss_drift_margin: 0.20,
    };
    let mut resolver = ParamResolver::with_promotion_config(PresetProfile::General, cfg);
    let default_t_high = resolver.global_defaults().t_high;

    // Feedback on non-promoted override stays ActiveHealthy.
    resolver.set_category_override(
        AppCategory::Communication,
        TriggerParams {
            t_high: Some(0.55),
            ..Default::default()
        },
    );
    for _ in 0..4 {
        assert_eq!(
            resolver.record_active_feedback(
                AppCategory::Communication,
                ReplayFeedbackOutcome::Rejected,
                5.0
            ),
            PromotionDecision::ActiveHealthy
        );
    }

    // Promote Development from NO prior category override (previous_verified == None), verified_loss = 0.50.
    resolver.stage_category_shadow(
        AppCategory::Development,
        TriggerParams {
            t_high: Some(0.85),
            ..Default::default()
        },
        t0(),
    );
    assert_eq!(
        resolver.observe_shadow_evaluation(
            AppCategory::Development,
            10,
            1.0,
            0.50,
            true,
            t0() + Duration::seconds(600)
        ),
        PromotionDecision::PromotedToActive
    );

    // Rolling window eviction: 1 rejection followed by 4 acceptances at exact drift boundary (0.50 + 0.20 = 0.70)
    // evicts the old rejection so adding 1 more rejection yields 1/4 (25% < 50%), staying healthy!
    assert_eq!(
        resolver.record_active_feedback(
            AppCategory::Development,
            ReplayFeedbackOutcome::Rejected,
            0.70
        ),
        PromotionDecision::ActiveHealthy
    );
    for _ in 0..4 {
        assert_eq!(
            resolver.record_active_feedback(
                AppCategory::Development,
                ReplayFeedbackOutcome::Accepted,
                0.70
            ),
            PromotionDecision::ActiveHealthy
        );
    }
    assert_eq!(
        resolver.record_active_feedback(
            AppCategory::Development,
            ReplayFeedbackOutcome::Rejected,
            0.70
        ),
        PromotionDecision::ActiveHealthy
    );

    // Pure loss drift (zero rejections, 4 Accepted at loss=0.80 > 0.50 + 0.20) triggers rollback
    // and removes the category override to restore preset default_t_high!
    assert_eq!(
        resolver.record_active_feedback(
            AppCategory::Development,
            ReplayFeedbackOutcome::Accepted,
            0.85
        ),
        PromotionDecision::RolledBackToPrevious
    );
    assert_eq!(resolver.rollback_count(&AppCategory::Development), 1);
    assert!(
        (resolver
            .resolve(None, &AppCategory::Development, "VSCode")
            .t_high
            - default_t_high)
            .abs()
            < 1e-5
    );

    // Second promotion with window=5: 2 rejections out of 5 (40% < 50%) has
    // rejections >= min_rejections (2) yet must stay ActiveHealthy (kills / -> % and / -> *).
    let cfg_rate = PolicyPromotionConfig {
        min_samples: 10,
        min_observation_window_secs: 600,
        max_asymmetric_loss_regression: 0.0,
        rollback_rejection_window: 5,
        rollback_min_rejections: 2,
        rollback_rejection_rate_threshold: 0.50,
        rollback_loss_drift_margin: 0.50,
    };
    let mut rate_resolver = ParamResolver::with_promotion_config(PresetProfile::General, cfg_rate);
    rate_resolver.stage_category_shadow(
        AppCategory::Development,
        TriggerParams {
            t_high: Some(0.88),
            ..Default::default()
        },
        t0(),
    );
    assert_eq!(
        rate_resolver.observe_shadow_evaluation(
            AppCategory::Development,
            10,
            1.0,
            0.50,
            true,
            t0() + Duration::seconds(600)
        ),
        PromotionDecision::PromotedToActive
    );
    for _ in 0..3 {
        assert_eq!(
            rate_resolver.record_active_feedback(
                AppCategory::Development,
                ReplayFeedbackOutcome::Accepted,
                0.40
            ),
            PromotionDecision::ActiveHealthy
        );
    }
    assert_eq!(
        rate_resolver.record_active_feedback(
            AppCategory::Development,
            ReplayFeedbackOutcome::Rejected,
            0.40
        ),
        PromotionDecision::ActiveHealthy
    );
    // 2/5 = 0.40 < 0.50 -> still healthy (while 2%5=2.0 and 2*5=10.0 would falsely roll back).
    assert_eq!(
        rate_resolver.record_active_feedback(
            AppCategory::Development,
            ReplayFeedbackOutcome::Rejected,
            0.40
        ),
        PromotionDecision::ActiveHealthy
    );
    // Next rejection evicts an Accepted -> 3/5 = 0.60 >= 0.50 -> rolls back!
    assert_eq!(
        rate_resolver.record_active_feedback(
            AppCategory::Development,
            ReplayFeedbackOutcome::Rejected,
            0.40
        ),
        PromotionDecision::RolledBackToPrevious
    );
    assert_eq!(rate_resolver.rollback_count(&AppCategory::Development), 1);
}
