use chrono::{Duration, TimeZone, Utc};
use maekon_core::models::tiered_memory::{
    AsymmetricLossWeights, CalibrationEntry, CounterfactualTraceSample, ReplayFeedbackOutcome,
    ResolvedParams, TriggerParams,
};
use maekon_core::models::work_session::AppCategory;

use crate::auto_tuner::EmaStatsTracker;

use super::{
    empirical_quantile, CounterfactualReplaySimulator, ReplayCandidate, MAX_CANDIDATE_GRID,
    MAX_REPLAY_SAMPLES,
};

fn make_sample(
    idx: i64,
    score_level: f32,
    feedback: Option<ReplayFeedbackOutcome>,
    focus_intensity: f32,
    is_deep_focus: bool,
    high_value_transition: bool,
) -> CounterfactualTraceSample {
    let base = Utc.with_ymd_and_hms(2026, 12, 1, 9, 0, 0).unwrap();
    // Space samples by 180s (> default min_segment_secs=120s) so each candidate
    // threshold decision is independently observable across the trace.
    let entry = CalibrationEntry {
        timestamp: base + Duration::seconds(idx * 180),
        event_type: "APP_SWITCH_NEW".to_string(),
        app_name: "VSCode".to_string(),
        app_category: AppCategory::Development,
        event_importance: score_level,
        density_signal: score_level,
        importance_signal: score_level,
        context_signal: score_level,
        buffer_signal: score_level,
        trigger_score: score_level,
        trigger_action: None,
        active_regime_id: Some("regime-0".to_string()),
        params_version_id: "v1".to_string(),
        params_json: String::new(),
        is_noise: false,
    };
    let mut sample = CounterfactualTraceSample::from_entry(entry)
        .with_focus(focus_intensity, is_deep_focus)
        .with_high_value_transition(high_value_transition);
    if let Some(fb) = feedback {
        sample = sample.with_feedback(fb);
    }
    sample
}

/// Build a skewed bimodal focus trace where:
/// - 48 samples are low-activity background/idle events (~0.08)
/// - 32 samples are sustained deep-focus coding blocks (~0.66..0.70, rejected if interrupted)
/// - 8 samples are genuine high-value transitions (~0.88..0.92, accepted)
///
/// Because low-activity samples dominate the left tail, `ema_importance + 0.674 * sigma`
/// lands near ~0.55–0.60 — strictly below the deep-focus mode — increasing deep-focus
/// interruptions compared to the active baseline (`t_high = 0.65`).
fn build_skewed_bimodal_trace() -> Vec<CounterfactualTraceSample> {
    let mut trace = Vec::new();
    let mut idx: i64 = 0;
    for cycle in 0..4 {
        // High-value transitions (2 per cycle -> 8 total, scores in [0.88, 0.92])
        for j in 0..2 {
            let level = 0.88 + ((j + cycle) % 3) as f32 * 0.02;
            trace.push(make_sample(
                idx,
                level,
                Some(ReplayFeedbackOutcome::Accepted),
                0.20,
                false,
                true,
            ));
            idx += 1;
        }
        // Deep-focus cluster (8 per cycle -> 32 total, scores in [0.64, 0.70])
        for j in 0..8 {
            let level = 0.64 + ((j % 4) as f32) * 0.02;
            trace.push(make_sample(
                idx,
                level,
                Some(ReplayFeedbackOutcome::Rejected),
                0.92,
                true,
                false,
            ));
            idx += 1;
        }
        // Skewed low-activity tail (12 per cycle -> 48 total, scores in [0.06, 0.11])
        for j in 0..12 {
            let level = 0.06 + ((j % 6) as f32) * 0.01;
            trace.push(make_sample(idx, level, None, 0.10, false, false));
            idx += 1;
        }
    }
    trace
}

#[test]
fn bimodal_trace_rejects_gaussian_candidate_and_selects_asymmetric_optimal_quantile() {
    let trace = build_skewed_bimodal_trace();
    let mut tracker = EmaStatsTracker::new(0.05);
    for sample in &trace {
        tracker.update(
            "development",
            "VSCode",
            sample.entry.density_signal,
            sample.entry.event_importance,
        );
    }

    // Active baseline has t_high = 0.65, which hits only the upper part of the
    // deep-focus mode (0.66..0.70), while Gaussian mean+0.674*sigma drops below 0.64
    // and increases deep-focus interruptions even further.
    let baseline = ResolvedParams::default();
    let report = tracker.select_counterfactual_override(
        "development",
        &baseline,
        &trace,
        AsymmetricLossWeights::default(),
    );

    let gaussian = report
        .candidates
        .iter()
        .find(|m| m.candidate_label == "ema_gaussian_z75")
        .expect("Gaussian EMA candidate must be evaluated in replay grid");

    assert!(
        gaussian.deep_focus_interruptions > report.baseline.deep_focus_interruptions,
        "Gaussian mean+0.674*sigma must increase deep-focus interruptions (gaussian={} vs baseline={})",
        gaussian.deep_focus_interruptions,
        report.baseline.deep_focus_interruptions
    );
    assert!(
        !gaussian.guardrail_passed,
        "Gaussian candidate must breach deep-focus interruption guardrail on skewed bimodal trace"
    );

    let selected_label = report
        .selected_label
        .as_deref()
        .expect("replay must select an improving quantile/shielded candidate");
    let selected = report
        .selected_metrics
        .as_ref()
        .expect("selected metrics must be present");

    assert_ne!(
        selected_label, "ema_gaussian_z75",
        "counterfactual replay must reject Gaussian candidate in favor of quantile/asymmetric optimum"
    );
    assert!(selected.guardrail_passed);
    assert_eq!(
        selected.deep_focus_interruptions, 0,
        "selected candidate should eliminate deep-focus interruptions"
    );
    assert!(
        selected.high_value_recall >= 0.99,
        "selected candidate should retain high-value transitions, got {}",
        selected.high_value_recall
    );
    assert!(
        selected.asymmetric_loss < report.baseline.asymmetric_loss,
        "selected asymmetric loss ({}) must strictly improve over baseline ({})",
        selected.asymmetric_loss,
        report.baseline.asymmetric_loss
    );
    assert!(
        selected.asymmetric_loss < gaussian.asymmetric_loss,
        "selected asymmetric loss ({}) must beat Gaussian ({})",
        selected.asymmetric_loss,
        gaussian.asymmetric_loss
    );
}

#[test]
fn falsification_candidate_increasing_deep_focus_interruptions_is_rejected() {
    let trace = build_skewed_bimodal_trace();
    // Baseline already sits cleanly between deep-focus (0.70) and high-value (0.86).
    let baseline = ResolvedParams {
        t_high: 0.78,
        t_low: 0.25,
        ..ResolvedParams::default()
    };
    let simulator = CounterfactualReplaySimulator::default();
    let aggressive = ReplayCandidate::new(
        "aggressive_lower_threshold",
        TriggerParams {
            t_high: Some(0.55),
            t_low: Some(0.20),
            ..Default::default()
        },
    );

    let report = simulator.evaluate_candidates(&baseline, &trace, &[aggressive]);
    assert_eq!(report.baseline.deep_focus_interruptions, 0);
    assert!(report.candidates[0].deep_focus_interruptions > 0);
    assert!(
        report.candidates[0].asymmetric_loss > report.baseline.asymmetric_loss,
        "asymmetric loss must penalize deep-focus interruptions heavily"
    );
    assert_eq!(
        report.selected_overrides, None,
        "worse candidate must never be selected"
    );
}

#[test]
fn replay_is_deterministic_and_enforces_sample_and_candidate_bounds() {
    let base_trace = build_skewed_bimodal_trace();
    let mut long_trace = Vec::with_capacity(MAX_REPLAY_SAMPLES + 128);
    for rep in 0..40 {
        for (offset, item) in base_trace.iter().enumerate() {
            let mut cloned = item.clone();
            let step = (rep * base_trace.len() + offset) as i64;
            cloned.entry.timestamp =
                Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap() + Duration::seconds(step * 180);
            long_trace.push(cloned);
        }
    }

    let mut many_candidates = Vec::new();
    for i in 0..(MAX_CANDIDATE_GRID + 10) {
        let th = (0.40 + (i as f32) * 0.012).min(0.98);
        many_candidates.push(ReplayCandidate::new(
            format!("cand_{i:02}"),
            TriggerParams {
                t_high: Some(th),
                t_low: Some(0.20),
                ..Default::default()
            },
        ));
    }

    let simulator =
        CounterfactualReplaySimulator::with_bounds(AsymmetricLossWeights::default(), 128, 8);
    let baseline = ResolvedParams::default();
    let first = simulator.evaluate_candidates(&baseline, &long_trace, &many_candidates);
    let second = simulator.evaluate_candidates(&baseline, &long_trace, &many_candidates);

    assert_eq!(
        first, second,
        "counterfactual replay must be 100% deterministic"
    );
    assert_eq!(first.sample_count, 128);
    assert_eq!(first.candidates.len(), 8);
}

#[test]
fn empirical_quantile_interpolates_deterministically() {
    assert!((empirical_quantile(&[], 0.5) - 0.0).abs() < f32::EPSILON);
    assert!((empirical_quantile(&[0.42], 0.9) - 0.42).abs() < f32::EPSILON);
    let sorted = [0.10_f32, 0.20, 0.30, 0.90];
    assert!((empirical_quantile(&sorted, 0.0) - 0.10).abs() < 1e-6);
    assert!((empirical_quantile(&sorted, 0.5) - 0.25).abs() < 1e-6);
    assert!((empirical_quantile(&sorted, 1.0) - 0.90).abs() < 1e-6);
}
