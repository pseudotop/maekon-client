use chrono::{Duration, TimeZone, Utc};
use maekon_core::models::suggestion::{FeedbackType, SuggestionSource, SuggestionType};

use super::calibration::{ErrorCalibrationConfig, ErrorCalibrationTracker};
use super::{
    FeedbackScorer, FeedbackTally, ACCEPTANCE_BOOST, HEAVY_PENALTY, LIGHT_PENALTY,
    TALLY_DECAY_HOURS,
};

#[test]
fn feedback_tally_total_and_exact_twelve_hour_decay_boundary() {
    let t0 = Utc.with_ymd_and_hms(2026, 12, 1, 9, 0, 0).unwrap();
    let mut tally = FeedbackTally::new_at(t0);
    assert_eq!(tally.total(), 0);
    tally.accepted = 2;
    tally.rejected = 3;
    tally.deferred = 4;
    // 2 + 3 + 4 = 9 (kills + -> -, + -> *, and constant return mutants).
    assert_eq!(tally.total(), 9);

    // Exact 12h boundary is NOT stale (> 12, not >= 12); 13h IS stale.
    assert!(!tally.is_stale_at(t0 + Duration::hours(TALLY_DECAY_HOURS)));
    assert!(tally.is_stale_at(t0 + Duration::hours(TALLY_DECAY_HOURS + 1)));
    assert!(!tally.is_stale_at(t0 + Duration::hours(TALLY_DECAY_HOURS - 1)));
}

#[test]
fn scorer_exact_ratio_and_sample_boundaries_and_convenience_methods() {
    let t0 = Utc.with_ymd_and_hms(2026, 12, 1, 10, 0, 0).unwrap();
    let ty = SuggestionType::WorkGuidance;
    let src = SuggestionSource::LlmServer;

    // 4 samples (< MIN_SAMPLES=5) -> 0.0; 5th sample activates penalty (kills < -> <=, ==, >).
    let mut s = FeedbackScorer::new();
    for _ in 0..4 {
        s.record_at(ty.clone(), src.clone(), &FeedbackType::Rejected, t0);
    }
    assert!((s.score_at(&ty, &src, t0) - 0.0).abs() < f64::EPSILON);
    s.record_at(ty.clone(), src.clone(), &FeedbackType::Rejected, t0);
    assert!((s.score_at(&ty, &src, t0) - HEAVY_PENALTY).abs() < f64::EPSILON);

    // Exact 0.70 rejection (7/10) must apply LIGHT_PENALTY, NOT HEAVY (> 0.7).
    let mut s70 = FeedbackScorer::new();
    for i in 0..10 {
        let fb = if i < 7 {
            FeedbackType::Rejected
        } else {
            FeedbackType::Accepted
        };
        s70.record_at(ty.clone(), src.clone(), &fb, t0);
    }
    assert!((s70.score_at(&ty, &src, t0) - LIGHT_PENALTY).abs() < f64::EPSILON);

    // Exact 0.50 rejection (5/10) must be neutral 0.0 (> 0.5).
    let mut s50 = FeedbackScorer::new();
    for i in 0..10 {
        let fb = if i < 5 {
            FeedbackType::Rejected
        } else {
            FeedbackType::Deferred
        };
        s50.record_at(ty.clone(), src.clone(), &fb, t0);
    }
    assert!((s50.score_at(&ty, &src, t0) - 0.0).abs() < f64::EPSILON);

    // Exact 0.70 acceptance (7/10) must be neutral 0.0 (> 0.7).
    let mut a70 = FeedbackScorer::new();
    for i in 0..10 {
        let fb = if i < 7 {
            FeedbackType::Accepted
        } else {
            FeedbackType::Deferred
        };
        a70.record_at(ty.clone(), src.clone(), &fb, t0);
    }
    assert!((a70.score_at(&ty, &src, t0) - 0.0).abs() < f64::EPSILON);

    // Exact boundary for adjust_at: relevance 0.5 + (-0.3) = 0.2 >= 0.2 -> true.
    let mut rel = 0.5;
    assert!(s.adjust_at(&ty, &src, &mut rel, t0));
    assert!((rel - 0.2).abs() < 1e-12);

    // Exercise wall-clock wrappers: tally_record, record_with_prediction,
    // calibration_summary, and calibrated_score.
    let mut live = FeedbackScorer::new();
    assert!(live.tally_record(&ty, &src).is_none());
    for i in 0..6 {
        let fb = if i < 4 {
            FeedbackType::Rejected
        } else {
            FeedbackType::Deferred
        };
        live.record_with_prediction(ty.clone(), src.clone(), 0.90, &fb, true);
    }
    let rec = live.tally_record(&ty, &src).unwrap();
    assert_eq!(rec.rejected, 4);
    assert_eq!(rec.deferred, 2);
    assert_eq!(rec.accepted, 0);

    let sum = live.calibration_summary(&ty, &src);
    assert_eq!(sum.sample_count, 6);
    assert!(sum.overconfidence_drift_detected);
    let expected_cal = (LIGHT_PENALTY - sum.conservative_margin).clamp(-0.65, ACCEPTANCE_BOOST);
    assert!((live.calibrated_score(&ty, &src) - expected_cal).abs() < 1e-12);
    assert!(live.calibrated_score(&ty, &src) < LIGHT_PENALTY);
}

#[test]
fn calibrated_score_clamps_negative_floor_and_subtracts_margin() {
    let t0 = Utc.with_ymd_and_hms(2026, 12, 1, 10, 0, 0).unwrap();
    let ty = SuggestionType::EmailDraft;
    let src = SuggestionSource::RuleBased;
    let cfg = ErrorCalibrationConfig {
        max_conservative_margin: 0.45,
        ..ErrorCalibrationConfig::default()
    };
    let mut scorer = FeedbackScorer::with_calibration_config(cfg);
    // 6/6 rejected with predicted 1.0 -> base = -0.30, margin = 0.45 -> -0.75 clamped to -0.65.
    for i in 0..6 {
        scorer.record_with_prediction_at(
            ty.clone(),
            src.clone(),
            1.0,
            &FeedbackType::Rejected,
            true,
            t0 + Duration::minutes(i),
        );
    }
    let score = scorer.calibrated_score_at(&ty, &src, t0 + Duration::minutes(10));
    assert!((score - (-0.65)).abs() < 1e-12, "got {score}");
}

#[test]
fn error_calibration_config_validated_preserves_custom_and_clamps_non_finite() {
    let custom = ErrorCalibrationConfig {
        window_capacity: 10,
        min_samples: 3,
        mae_drift_threshold: 0.22,
        wape_drift_threshold: 0.44,
        overconfidence_bias_threshold: 0.12,
        asymmetric_deep_focus_multiplier: 2.2,
        max_conservative_margin: 0.48,
        decay_hours: 8,
    }
    .validated();
    assert_eq!(custom.window_capacity, 10);
    assert_eq!(custom.min_samples, 3);
    assert!((custom.mae_drift_threshold - 0.22).abs() < 1e-12);
    assert!((custom.wape_drift_threshold - 0.44).abs() < 1e-12);
    assert!((custom.overconfidence_bias_threshold - 0.12).abs() < 1e-12);
    assert!((custom.asymmetric_deep_focus_multiplier - 2.2).abs() < 1e-12);
    assert!((custom.max_conservative_margin - 0.48).abs() < 1e-12);
    assert_eq!(custom.decay_hours, 8);

    let fallback = ErrorCalibrationConfig {
        window_capacity: 0,
        min_samples: 0,
        mae_drift_threshold: f64::NAN,
        wape_drift_threshold: f64::NAN,
        overconfidence_bias_threshold: f64::INFINITY,
        asymmetric_deep_focus_multiplier: f64::NAN,
        max_conservative_margin: f64::NEG_INFINITY,
        decay_hours: 0,
    }
    .validated();
    assert_eq!(fallback.window_capacity, 1);
    assert_eq!(fallback.min_samples, 1);
    assert!((fallback.mae_drift_threshold - 0.25).abs() < 1e-12);
    assert!((fallback.wape_drift_threshold - 0.35).abs() < 1e-12);
    assert!((fallback.overconfidence_bias_threshold - 0.15).abs() < 1e-12);
    assert!((fallback.asymmetric_deep_focus_multiplier - 1.5).abs() < 1e-12);
    assert!((fallback.max_conservative_margin - 0.35).abs() < 1e-12);
    assert_eq!(fallback.decay_hours, 1);
}

#[test]
fn error_calibration_tracker_exact_mae_wape_margin_and_ring_buffer_pruning() {
    let t0 = Utc.with_ymd_and_hms(2026, 12, 1, 8, 0, 0).unwrap();
    let cfg = ErrorCalibrationConfig {
        window_capacity: 5,
        min_samples: 5,
        mae_drift_threshold: 0.30,
        wape_drift_threshold: 0.80,
        overconfidence_bias_threshold: 0.20,
        asymmetric_deep_focus_multiplier: 1.8,
        max_conservative_margin: 0.90,
        decay_hours: 12,
    };
    let mut tracker = ErrorCalibrationTracker::new(cfg);
    assert!(tracker.is_empty());
    assert_eq!(tracker.len(), 0);
    assert_eq!(tracker.summarize(t0).sample_count, 0);

    // Push 2 stale samples (>12h old); subsequent fresh push must prune them (kills prune_stale -> ()).
    tracker.record(0.9, &FeedbackType::Rejected, true, t0 - Duration::hours(14));
    tracker.record(0.9, &FeedbackType::Rejected, true, t0 - Duration::hours(13));
    assert_eq!(tracker.len(), 2);
    assert!(!tracker.is_empty());

    // Push 6 fresh samples into capacity 5: oldest fresh sample is also evicted (kills >= -> <).
    tracker.record(0.1, &FeedbackType::Accepted, false, t0); // evicted once 6th fresh arrives
                                                             // Remaining 5 samples:
                                                             // 1) pred=0.9, Accepted(1.0), df=false -> err=-0.1, abs=0.1, real=1.0
                                                             // 2) pred=0.8, Deferred(0.35), df=true -> err=+0.45, abs=0.45, real=0.35
                                                             // 3) pred=0.7, Rejected(0.0), df=true  -> err=+0.70, abs=0.70, real=0.0
                                                             // 4) pred=0.6, Rejected(0.0), df=true  -> err=+0.60, abs=0.60, real=0.0
                                                             // 5) pred=0.5, Accepted(1.0), df=false -> err=-0.50, abs=0.50, real=1.0
    tracker.record(
        0.9,
        &FeedbackType::Accepted,
        false,
        t0 + Duration::minutes(1),
    );
    tracker.record(
        0.8,
        &FeedbackType::Deferred,
        true,
        t0 + Duration::minutes(2),
    );
    tracker.record(
        0.7,
        &FeedbackType::Rejected,
        true,
        t0 + Duration::minutes(3),
    );
    tracker.record(
        0.6,
        &FeedbackType::Rejected,
        true,
        t0 + Duration::minutes(4),
    );
    tracker.record(
        0.5,
        &FeedbackType::Accepted,
        false,
        t0 + Duration::minutes(5),
    );
    assert_eq!(tracker.len(), 5);

    // Exact 12h after t0+1min -> all 5 still non-stale (kills > -> >= in is_stale_at).
    let s = tracker.summarize(t0 + Duration::minutes(1) + Duration::hours(12));
    // sum_abs_error = 0.1 + 0.45 + 0.70 + 0.60 + 0.50 = 2.35
    // sum_signed_bias = -0.1 + 0.45 + 0.70 + 0.60 - 0.50 = 1.15
    // sum_realized = 1.0 + 0.35 + 0.0 + 0.0 + 1.0 = 2.35
    // mae = 2.35 / 5 = 0.47, wape = 2.35 / 2.35 = 1.0, bias = 1.15 / 5 = 0.23
    // df_count = 3, df_rejected = 2 -> df_rej_rate = 2/3
    // base_margin = 0.5 * 0.47 + 0.5 * 0.23 = 0.35
    // df_scale = 1.0 + (2/3) * (1.8 - 1.0) = 1.0 + 1.6/3.0
    // expected_margin = 0.35 * (1.0 + 1.6/3.0)
    let expected_df_rate = 2.0 / 3.0;
    let expected_margin = 0.35 * (1.0 + expected_df_rate * 0.8);
    assert_eq!(s.sample_count, 5);
    assert!((s.mae - 0.47).abs() < 1e-12, "mae={}", s.mae);
    assert!((s.wape - 1.0).abs() < 1e-12, "wape={}", s.wape);
    assert!(
        (s.mean_signed_bias - 0.23).abs() < 1e-12,
        "bias={}",
        s.mean_signed_bias
    );
    assert!((s.deep_focus_rejection_rate - expected_df_rate).abs() < 1e-12);
    assert!(s.overconfidence_drift_detected);
    assert!((s.conservative_margin - expected_margin).abs() < 1e-12);
}

#[test]
fn error_calibration_tracker_zero_realized_and_boolean_gate_edges() {
    let t0 = Utc.with_ymd_and_hms(2026, 12, 1, 8, 0, 0).unwrap();

    // All rejected with predicted 0.0 -> sum_realized == 0.0, sum_abs_error == 0.0 -> wape == 0.0.
    let mut zero_err = ErrorCalibrationTracker::new(ErrorCalibrationConfig::default());
    for i in 0..5 {
        zero_err.record(
            0.0,
            &FeedbackType::Rejected,
            false,
            t0 + Duration::minutes(i),
        );
    }
    let s0 = zero_err.summarize(t0 + Duration::minutes(5));
    assert!((s0.wape - 0.0).abs() < 1e-12);
    assert!((s0.deep_focus_rejection_rate - 0.0).abs() < 1e-12);
    assert!(!s0.overconfidence_drift_detected);

    // All rejected with predicted 0.5 -> sum_realized == 0.0, sum_abs_error > 0.0 -> wape == 1.0.
    let mut all_rej = ErrorCalibrationTracker::new(ErrorCalibrationConfig::default());
    for i in 0..5 {
        all_rej.record(
            0.5,
            &FeedbackType::Rejected,
            false,
            t0 + Duration::minutes(i),
        );
    }
    let s1 = all_rej.summarize(t0 + Duration::minutes(5));
    assert!((s1.wape - 1.0).abs() < 1e-12);
    assert!(s1.overconfidence_drift_detected);

    // Test independent MAE vs WAPE OR-gate and min_samples / bias AND-gates:
    // Case A: count == 4 (< min_samples=5) with huge bias/mae/wape -> false.
    let mut too_few = ErrorCalibrationTracker::new(ErrorCalibrationConfig::default());
    for i in 0..4 {
        too_few.record(
            0.9,
            &FeedbackType::Rejected,
            false,
            t0 + Duration::minutes(i),
        );
    }
    assert!(
        !too_few
            .summarize(t0 + Duration::minutes(5))
            .overconfidence_drift_detected
    );

    // Case B: MAE >= 0.25 ONLY (WAPE < 0.35 because all Accepted? Wait: Deferred/Accepted):
    // pred=0.25 on 5 Accepted -> bias=-0.75 (negative) -> false (kills bias gate).
    let mut neg_bias = ErrorCalibrationTracker::new(ErrorCalibrationConfig::default());
    for i in 0..5 {
        neg_bias.record(
            0.25,
            &FeedbackType::Accepted,
            false,
            t0 + Duration::minutes(i),
        );
    }
    assert!(
        !neg_bias
            .summarize(t0 + Duration::minutes(5))
            .overconfidence_drift_detected
    );

    // Case C: bias >= 0.15, MAE < 0.25 (0.20), WAPE >= 0.35 (0.20/0.35 = 0.571) -> true (WAPE only).
    let mut wape_only = ErrorCalibrationTracker::new(ErrorCalibrationConfig::default());
    for i in 0..5 {
        wape_only.record(
            0.55,
            &FeedbackType::Deferred,
            false,
            t0 + Duration::minutes(i),
        );
    }
    let sw = wape_only.summarize(t0 + Duration::minutes(5));
    assert!(sw.mae < 0.25 && sw.wape >= 0.35 && sw.mean_signed_bias >= 0.15);
    assert!(sw.overconfidence_drift_detected);

    // Case D: bias >= 0.15, MAE >= 0.25 (0.26), WAPE < 0.35 (0.26 / 0.8 = 0.325) -> true (MAE only).
    let cfg_d = ErrorCalibrationConfig {
        mae_drift_threshold: 0.25,
        wape_drift_threshold: 0.35,
        overconfidence_bias_threshold: 0.15,
        ..ErrorCalibrationConfig::default()
    };
    let mut mae_only = ErrorCalibrationTracker::new(cfg_d);
    // 4 Accepted(1.0) with pred=1.0 (err=0), 1 Rejected(0.0) with pred=1.0 (err=1.0):
    // Wait: MAE=0.20. Use 2 Deferred(0.35) pred=1.0 (err=0.65 each -> 1.30) + 3 Accepted(1.0) pred=1.0 (err=0):
    // sum_abs=1.30 -> MAE=0.26 >= 0.25, bias=0.26 >= 0.15, sum_real=3.70 -> WAPE=1.30/3.70=0.351.
    // Set wape_drift_threshold=0.50 so WAPE (0.351) < 0.50 while MAE (0.26) >= 0.25!
    let mut mae_only_strict = ErrorCalibrationTracker::new(ErrorCalibrationConfig {
        wape_drift_threshold: 0.50,
        ..cfg_d
    });
    for i in 0..5 {
        let fb = if i < 2 {
            FeedbackType::Deferred
        } else {
            FeedbackType::Accepted
        };
        mae_only_strict.record(1.0, &fb, false, t0 + Duration::minutes(i));
        mae_only.record(
            0.51,
            &FeedbackType::Deferred,
            false,
            t0 + Duration::minutes(i),
        );
    }
    let sm = mae_only_strict.summarize(t0 + Duration::minutes(5));
    assert!(sm.mae >= 0.25 && sm.wape < 0.50 && sm.mean_signed_bias >= 0.15);
    assert!(sm.overconfidence_drift_detected);

    // Case E: bias >= 0.15 (0.16), MAE < 0.25 (0.16), WAPE < 0.50 (0.16/0.35=0.457) -> false!
    let mut neither = ErrorCalibrationTracker::new(ErrorCalibrationConfig {
        wape_drift_threshold: 0.50,
        ..cfg_d
    });
    for i in 0..5 {
        neither.record(
            0.51,
            &FeedbackType::Deferred,
            false,
            t0 + Duration::minutes(i),
        );
    }
    let sn = neither.summarize(t0 + Duration::minutes(5));
    assert!(sn.mean_signed_bias >= 0.15 && sn.mae < 0.25 && sn.wape < 0.50);
    assert!(!sn.overconfidence_drift_detected);
}
