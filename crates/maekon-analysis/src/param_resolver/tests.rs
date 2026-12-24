use chrono::{Duration, TimeZone, Utc};
use maekon_core::models::tiered_memory::{
    AsymmetricLossWeights, CalibrationEntry, CounterfactualTraceSample, PolicyPromotionConfig,
    PolicyStage, PresetProfile, PromotionDecision, Regime, RegimeFeatures, RegimeStatus,
    ReplayFeedbackOutcome, ShadowHoldReason, TriggerParams,
};
use maekon_core::models::work_session::AppCategory;

use super::ParamResolver;

fn make_regime_with_params(params: TriggerParams) -> Regime {
    Regime {
        regime_id: "r-test".to_string(),
        name: None,
        auto_label: "Test".to_string(),
        centroid: RegimeFeatures::default(),
        optimal_params: params,
        sample_count: 100,
        first_seen: Utc::now(),
        last_seen: Utc::now(),
        status: RegimeStatus::Active,
    }
}

fn make_replay_trace(count: usize) -> Vec<CounterfactualTraceSample> {
    let base = Utc.with_ymd_and_hms(2026, 12, 1, 10, 0, 0).unwrap();
    (0..count)
        .map(|i| {
            let deep_focus = i % 3 != 2;
            let score = if deep_focus { 0.68 } else { 0.88 };
            let entry = CalibrationEntry {
                timestamp: base + Duration::seconds((i as i64) * 180),
                event_type: "APP_SWITCH_NEW".to_string(),
                app_name: "VSCode".to_string(),
                app_category: AppCategory::Development,
                event_importance: score,
                density_signal: score,
                importance_signal: score,
                context_signal: score,
                buffer_signal: score,
                trigger_score: score,
                trigger_action: None,
                active_regime_id: None,
                params_version_id: "v1".to_string(),
                params_json: String::new(),
                is_noise: false,
            };
            if deep_focus {
                CounterfactualTraceSample::from_entry(entry)
                    .with_focus(0.92, true)
                    .with_feedback(ReplayFeedbackOutcome::Rejected)
            } else {
                CounterfactualTraceSample::from_entry(entry)
                    .with_focus(0.20, false)
                    .with_feedback(ReplayFeedbackOutcome::Accepted)
                    .with_high_value_transition(true)
            }
        })
        .collect()
}

#[test]
fn default_only_uses_preset() {
    let resolver = ParamResolver::new(PresetProfile::Developer);
    let params = resolver.resolve(None, &AppCategory::Other, "unknown");

    let expected = PresetProfile::Developer.default_params();
    assert!((params.t_high - expected.t_high).abs() < 1e-5);
    assert_eq!(params.max_segment_secs, expected.max_segment_secs);
}

#[test]
fn regime_overrides_specific_fields() {
    let resolver = ParamResolver::new(PresetProfile::General);

    let regime_params = TriggerParams {
        t_high: Some(0.90),
        min_segment_secs: Some(300),
        ..Default::default()
    };
    let regime = make_regime_with_params(regime_params);

    let params = resolver.resolve(Some(&regime), &AppCategory::Other, "unknown");

    assert!((params.t_high - 0.90).abs() < 1e-5);
    assert_eq!(params.min_segment_secs, 300);
    let defaults = PresetProfile::General.default_params();
    assert_eq!(params.buffer_capacity, defaults.buffer_capacity);
}

#[test]
fn category_override_on_top_of_regime() {
    let mut resolver = ParamResolver::new(PresetProfile::General);
    let regime = make_regime_with_params(TriggerParams {
        t_high: Some(0.80),
        ..Default::default()
    });
    resolver.set_category_override(
        AppCategory::Communication,
        TriggerParams {
            t_high: Some(0.50),
            ..Default::default()
        },
    );

    let params = resolver.resolve(Some(&regime), &AppCategory::Communication, "slack");
    assert!((params.t_high - 0.50).abs() < 1e-5);
}

#[test]
fn process_override_takes_highest_precedence() {
    let mut resolver = ParamResolver::new(PresetProfile::General);
    let regime = make_regime_with_params(TriggerParams {
        t_high: Some(0.80),
        ..Default::default()
    });
    resolver.set_category_override(
        AppCategory::Communication,
        TriggerParams {
            t_high: Some(0.50),
            ..Default::default()
        },
    );
    resolver.set_process_override(
        "Slack".to_string(),
        TriggerParams {
            t_high: Some(0.30),
            ..Default::default()
        },
    );

    let params = resolver.resolve(Some(&regime), &AppCategory::Communication, "Slack");
    assert!((params.t_high - 0.30).abs() < 1e-5);
}

#[test]
fn weights_normalized_after_cascade() {
    let mut resolver = ParamResolver::new(PresetProfile::General);
    resolver.set_process_override(
        "vscode".to_string(),
        TriggerParams {
            w_density: Some(0.8),
            w_importance: Some(0.8),
            ..Default::default()
        },
    );

    let params = resolver.resolve(None, &AppCategory::Development, "vscode");
    let sum = params.w_density + params.w_importance + params.w_context + params.w_buffer;
    assert!((sum - 1.0).abs() < 1e-5);
}

#[test]
fn process_override_case_insensitive() {
    let mut resolver = ParamResolver::new(PresetProfile::General);
    resolver.set_process_override(
        "VSCode".to_string(),
        TriggerParams {
            t_high: Some(0.99),
            ..Default::default()
        },
    );

    assert!(
        (resolver
            .resolve(None, &AppCategory::Development, "vscode")
            .t_high
            - 0.99)
            .abs()
            < 1e-5
    );
    assert!(
        (resolver
            .resolve(None, &AppCategory::Development, "VSCODE")
            .t_high
            - 0.99)
            .abs()
            < 1e-5
    );
}

#[test]
fn no_overrides_returns_defaults() {
    let resolver = ParamResolver::new(PresetProfile::Manager);
    let expected = PresetProfile::Manager.default_params();
    let params = resolver.resolve(None, &AppCategory::Other, "anything");

    assert!((params.w_density - expected.w_density).abs() < 1e-5);
    assert!((params.t_high - expected.t_high).abs() < 1e-5);
    assert_eq!(params.min_segment_secs, expected.min_segment_secs);
}

#[test]
fn shadow_candidate_held_on_insufficient_samples_window_or_regression_without_polluting_resolve() {
    let config = PolicyPromotionConfig {
        min_samples: 20,
        min_observation_window_secs: 1800,
        max_asymmetric_loss_regression: 0.0,
        ..PolicyPromotionConfig::default()
    };
    let mut resolver = ParamResolver::with_promotion_config(PresetProfile::General, config);
    let baseline_t_high = resolver
        .resolve(None, &AppCategory::Development, "VSCode")
        .t_high;

    let t0 = Utc.with_ymd_and_hms(2026, 12, 1, 9, 0, 0).unwrap();
    resolver.stage_category_shadow(
        AppCategory::Development,
        TriggerParams {
            t_high: Some(0.82),
            ..Default::default()
        },
        t0,
    );

    // 1. Insufficient samples (< 20) -> held in Shadow, resolve() untouched.
    let d1 = resolver.observe_shadow_evaluation(
        AppCategory::Development,
        10,
        1.2,
        0.4,
        true,
        t0 + Duration::seconds(2000),
    );
    assert_eq!(
        d1,
        PromotionDecision::HeldInShadow {
            reason: ShadowHoldReason::InsufficientSamples,
        }
    );
    assert!(
        (resolver
            .resolve(None, &AppCategory::Development, "VSCode")
            .t_high
            - baseline_t_high)
            .abs()
            < 1e-5
    );
    assert_eq!(
        resolver
            .shadow_snapshot(&AppCategory::Development)
            .unwrap()
            .stage,
        PolicyStage::Shadow
    );

    // 2. Enough samples (>= 20) but insufficient window (< 1800s) -> held in Shadow.
    resolver.stage_category_shadow(
        AppCategory::Development,
        TriggerParams {
            t_high: Some(0.82),
            ..Default::default()
        },
        t0,
    );
    let d2 = resolver.observe_shadow_evaluation(
        AppCategory::Development,
        25,
        1.2,
        0.4,
        true,
        t0 + Duration::seconds(600),
    );
    assert_eq!(
        d2,
        PromotionDecision::HeldInShadow {
            reason: ShadowHoldReason::InsufficientObservationWindow,
        }
    );
    assert!(
        (resolver
            .resolve(None, &AppCategory::Development, "VSCode")
            .t_high
            - baseline_t_high)
            .abs()
            < 1e-5
    );

    // 3. Enough samples + window, but worse asymmetric loss -> held in Shadow.
    resolver.stage_category_shadow(
        AppCategory::Development,
        TriggerParams {
            t_high: Some(0.45),
            ..Default::default()
        },
        t0,
    );
    let d3 = resolver.observe_shadow_evaluation(
        AppCategory::Development,
        30,
        0.5,
        0.8,
        true,
        t0 + Duration::seconds(2000),
    );
    assert_eq!(
        d3,
        PromotionDecision::HeldInShadow {
            reason: ShadowHoldReason::AsymmetricLossRegression,
        }
    );
    assert!(
        (resolver
            .resolve(None, &AppCategory::Development, "VSCode")
            .t_high
            - baseline_t_high)
            .abs()
            < 1e-5
    );
}

#[test]
fn replay_verified_shadow_promotes_and_rejection_spike_auto_rolls_back_to_prior_verified() {
    let config = PolicyPromotionConfig {
        min_samples: 24,
        min_observation_window_secs: 1800,
        max_asymmetric_loss_regression: 0.0,
        rollback_rejection_window: 5,
        rollback_min_rejections: 3,
        rollback_rejection_rate_threshold: 0.60,
        rollback_loss_drift_margin: 0.25,
    };
    let mut resolver = ParamResolver::with_promotion_config(PresetProfile::General, config);

    // Establish an initial verified active category override (t_high = 0.65).
    resolver.set_category_override(
        AppCategory::Development,
        TriggerParams {
            t_high: Some(0.65),
            ..Default::default()
        },
    );

    let t0 = Utc.with_ymd_and_hms(2026, 12, 1, 9, 0, 0).unwrap();
    resolver.stage_category_shadow(
        AppCategory::Development,
        TriggerParams {
            t_high: Some(0.78),
            t_low: Some(0.25),
            ..Default::default()
        },
        t0,
    );

    let trace = make_replay_trace(30);

    // First evaluation before observation window expires must stay in Shadow.
    let early = resolver.evaluate_shadow_with_replay(
        AppCategory::Development,
        None,
        "VSCode",
        &trace[..15],
        AsymmetricLossWeights::default(),
        t0 + Duration::seconds(900),
    );
    assert_eq!(
        early,
        PromotionDecision::HeldInShadow {
            reason: ShadowHoldReason::InsufficientSamples,
        }
    );
    assert!(
        (resolver
            .resolve(None, &AppCategory::Development, "VSCode")
            .t_high
            - 0.65)
            .abs()
            < 1e-5
    );

    // Second evaluation satisfies samples >= 24, window >= 1800s, guardrail, and 0 regression.
    let promoted = resolver.evaluate_shadow_with_replay(
        AppCategory::Development,
        None,
        "VSCode",
        &trace[15..],
        AsymmetricLossWeights::default(),
        t0 + Duration::seconds(2400),
    );
    assert_eq!(promoted, PromotionDecision::PromotedToActive);
    assert!(
        (resolver
            .resolve(None, &AppCategory::Development, "VSCode")
            .t_high
            - 0.78)
            .abs()
            < 1e-5
    );
    assert!(resolver
        .shadow_snapshot(&AppCategory::Development)
        .is_none());
    assert_eq!(
        resolver
            .previous_verified_override(&AppCategory::Development)
            .and_then(|p| p.t_high),
        Some(0.65)
    );

    // Post-promotion rejection burst triggers immediate automatic rollback to 0.65.
    assert_eq!(
        resolver.record_active_feedback(
            AppCategory::Development,
            ReplayFeedbackOutcome::Accepted,
            0.05
        ),
        PromotionDecision::ActiveHealthy
    );
    assert_eq!(
        resolver.record_active_feedback(
            AppCategory::Development,
            ReplayFeedbackOutcome::Rejected,
            0.20
        ),
        PromotionDecision::ActiveHealthy
    );
    assert_eq!(
        resolver.record_active_feedback(
            AppCategory::Development,
            ReplayFeedbackOutcome::Rejected,
            0.20
        ),
        PromotionDecision::ActiveHealthy
    );
    let rollback = resolver.record_active_feedback(
        AppCategory::Development,
        ReplayFeedbackOutcome::Rejected,
        0.20,
    );
    assert_eq!(rollback, PromotionDecision::RolledBackToPrevious);
    assert_eq!(resolver.rollback_count(&AppCategory::Development), 1);
    assert!(
        (resolver
            .resolve(None, &AppCategory::Development, "VSCode")
            .t_high
            - 0.65)
            .abs()
            < 1e-5,
        "rollback must restore prior verified Active params"
    );
}
