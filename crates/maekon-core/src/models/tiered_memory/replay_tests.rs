use chrono::Utc;

use crate::models::work_session::AppCategory;

use super::*;

fn sample_entry() -> CalibrationEntry {
    CalibrationEntry {
        timestamp: Utc::now(),
        event_type: "APP_SWITCH_NEW".to_string(),
        app_name: "VSCode".to_string(),
        app_category: AppCategory::Development,
        event_importance: 0.5,
        density_signal: 0.3,
        importance_signal: 0.4,
        context_signal: 0.2,
        buffer_signal: 0.1,
        trigger_score: 0.35,
        trigger_action: None,
        active_regime_id: None,
        params_version_id: "v1".to_string(),
        params_json: String::new(),
        is_noise: false,
    }
}

#[test]
fn counterfactual_trace_sample_builders_and_deep_focus_boundaries() {
    let base = CounterfactualTraceSample::from_entry(sample_entry());
    assert_eq!(base.feedback, None);
    assert!((base.focus_intensity - 0.0).abs() < f32::EPSILON);
    assert!(!base.is_deep_focus);
    assert!(!base.high_value_transition);
    assert!(!base.in_deep_focus(0.70));

    let with_fb = base.clone().with_feedback(ReplayFeedbackOutcome::Accepted);
    assert_eq!(with_fb.feedback, Some(ReplayFeedbackOutcome::Accepted));

    let with_hv = base.clone().with_high_value_transition(true);
    assert!(with_hv.high_value_transition);

    // Explicit deep-focus flag alone must return true even with low intensity (kills || -> &&).
    let flag_only = base.clone().with_focus(0.10, true);
    assert!(flag_only.in_deep_focus(0.70));

    // Intensity at exact threshold with flag=false must return true (kills || -> && and >= -> <).
    let exact_thresh = base.clone().with_focus(0.70, false);
    assert!(exact_thresh.in_deep_focus(0.70));

    // Intensity strictly below threshold with flag=false must return false (kills >= -> < and -> true).
    let below_thresh = base.clone().with_focus(0.69, false);
    assert!(!below_thresh.in_deep_focus(0.70));

    // Focus intensity clamps into [0.0, 1.0].
    let clamped = base.with_focus(1.5, false);
    assert!((clamped.focus_intensity - 1.0).abs() < f32::EPSILON);
}

#[test]
fn asymmetric_loss_weights_validated_enforces_strict_asymmetry_and_sanitizes() {
    // w_miss=3.0 -> min_interrupt = 3.0 * 2.0 = 6.0 (distinct from 3.0 + 2.0 = 5.0 and 3.0 / 2.0 = 1.5).
    let custom = AsymmetricLossWeights {
        w_interrupt: 4.0,
        w_false_positive: 2.5,
        w_miss: 3.0,
        max_deep_focus_interruption_rate: 0.22,
        deep_focus_threshold: 0.75,
    }
    .validated();
    assert!((custom.w_miss - 3.0).abs() < 1e-9);
    assert!((custom.w_interrupt - 6.0).abs() < 1e-9);
    assert!((custom.w_false_positive - 2.5).abs() < 1e-9);
    assert!((custom.max_deep_focus_interruption_rate - 0.22).abs() < 1e-9);
    assert!((custom.deep_focus_threshold - 0.75).abs() < 1e-6);

    // Non-finite inputs fall back to safe finite defaults.
    let sanitized = AsymmetricLossWeights {
        w_interrupt: f64::NAN,
        w_false_positive: f64::INFINITY,
        w_miss: f64::NAN,
        max_deep_focus_interruption_rate: f64::NAN,
        deep_focus_threshold: f32::NAN,
    }
    .validated();
    assert!((sanitized.w_miss - 1.0).abs() < 1e-9);
    assert!((sanitized.w_interrupt - 5.0).abs() < 1e-9);
    assert!((sanitized.w_false_positive - 1.5).abs() < 1e-9);
    assert!((sanitized.max_deep_focus_interruption_rate - 0.15).abs() < 1e-9);
    assert!((sanitized.deep_focus_threshold - 0.70).abs() < 1e-6);
}

#[test]
fn resolved_params_with_overrides_and_weighted_score_exact_arithmetic() {
    let base = ResolvedParams {
        w_density: 0.10,
        w_importance: 0.20,
        w_context: 0.30,
        w_buffer: 0.40,
        t_high: 0.65,
        ..ResolvedParams::default()
    };

    let overridden = base.with_overrides(&TriggerParams {
        t_high: Some(0.84),
        ..Default::default()
    });
    assert!((overridden.t_high - 0.84).abs() < 1e-6);
    assert!((base.t_high - 0.65).abs() < 1e-6);

    // Distinct weights (0.1, 0.2, 0.3, 0.4) and distinct signals (0.5, 0.7, 0.9, 0.3):
    // 0.1*0.5 + 0.2*0.7 + 0.3*0.9 + 0.4*0.3 = 0.05 + 0.14 + 0.27 + 0.12 = 0.58.
    let score = base.compute_weighted_score(0.5, 0.7, 0.9, 0.3);
    assert!((score - 0.58).abs() < 1e-5, "expected 0.58, got {score}");
}
