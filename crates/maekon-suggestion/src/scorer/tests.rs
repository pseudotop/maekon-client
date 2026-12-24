use chrono::Utc;
use maekon_core::models::suggestion::{
    FeedbackTallyRecord, FeedbackType, SuggestionSource, SuggestionType,
};

use super::{
    ErrorCalibrationConfig, FeedbackScorer, ACCEPTANCE_BOOST, HEAVY_PENALTY, LIGHT_PENALTY,
    TALLY_DECAY_HOURS,
};

#[test]
fn insufficient_data_returns_zero() {
    let mut scorer = FeedbackScorer::new();
    for _ in 0..3 {
        scorer.record(
            SuggestionType::WorkGuidance,
            SuggestionSource::LlmServer,
            &FeedbackType::Rejected,
        );
    }
    let score = scorer.score(&SuggestionType::WorkGuidance, &SuggestionSource::LlmServer);
    assert!((score - 0.0).abs() < f64::EPSILON);
}

#[test]
fn high_rejection_applies_heavy_penalty() {
    let mut scorer = FeedbackScorer::new();
    for _ in 0..8 {
        scorer.record(
            SuggestionType::EmailDraft,
            SuggestionSource::RuleBased,
            &FeedbackType::Rejected,
        );
    }
    for _ in 0..2 {
        scorer.record(
            SuggestionType::EmailDraft,
            SuggestionSource::RuleBased,
            &FeedbackType::Accepted,
        );
    }
    let score = scorer.score(&SuggestionType::EmailDraft, &SuggestionSource::RuleBased);
    assert!((score - HEAVY_PENALTY).abs() < f64::EPSILON);
}

#[test]
fn medium_rejection_applies_light_penalty() {
    let mut scorer = FeedbackScorer::new();
    for _ in 0..6 {
        scorer.record(
            SuggestionType::ProductivityTip,
            SuggestionSource::LlmLocal,
            &FeedbackType::Rejected,
        );
    }
    for _ in 0..4 {
        scorer.record(
            SuggestionType::ProductivityTip,
            SuggestionSource::LlmLocal,
            &FeedbackType::Accepted,
        );
    }
    let score = scorer.score(
        &SuggestionType::ProductivityTip,
        &SuggestionSource::LlmLocal,
    );
    assert!((score - LIGHT_PENALTY).abs() < f64::EPSILON);
}

#[test]
fn high_acceptance_applies_boost() {
    let mut scorer = FeedbackScorer::new();
    for _ in 0..8 {
        scorer.record(
            SuggestionType::ContextBased,
            SuggestionSource::LlmServer,
            &FeedbackType::Accepted,
        );
    }
    for _ in 0..2 {
        scorer.record(
            SuggestionType::ContextBased,
            SuggestionSource::LlmServer,
            &FeedbackType::Rejected,
        );
    }
    let score = scorer.score(&SuggestionType::ContextBased, &SuggestionSource::LlmServer);
    assert!((score - ACCEPTANCE_BOOST).abs() < f64::EPSILON);
}

#[test]
fn neutral_ratio_returns_zero() {
    let mut scorer = FeedbackScorer::new();
    for _ in 0..3 {
        scorer.record(
            SuggestionType::WorkGuidance,
            SuggestionSource::LlmServer,
            &FeedbackType::Rejected,
        );
    }
    for _ in 0..3 {
        scorer.record(
            SuggestionType::WorkGuidance,
            SuggestionSource::LlmServer,
            &FeedbackType::Accepted,
        );
    }
    for _ in 0..4 {
        scorer.record(
            SuggestionType::WorkGuidance,
            SuggestionSource::LlmServer,
            &FeedbackType::Deferred,
        );
    }
    let score = scorer.score(&SuggestionType::WorkGuidance, &SuggestionSource::LlmServer);
    assert!((score - 0.0).abs() < f64::EPSILON);
}

#[test]
fn adjust_suppresses_low_relevance() {
    let mut scorer = FeedbackScorer::new();
    for _ in 0..10 {
        scorer.record(
            SuggestionType::WorkGuidance,
            SuggestionSource::LlmServer,
            &FeedbackType::Rejected,
        );
    }
    let mut relevance = 0.4;
    let should_queue = scorer.adjust(
        &SuggestionType::WorkGuidance,
        &SuggestionSource::LlmServer,
        &mut relevance,
    );
    assert!(!should_queue);
    assert!((relevance - 0.1).abs() < f64::EPSILON);
}

#[test]
fn adjust_allows_high_relevance() {
    let mut scorer = FeedbackScorer::new();
    for _ in 0..10 {
        scorer.record(
            SuggestionType::WorkGuidance,
            SuggestionSource::LlmServer,
            &FeedbackType::Rejected,
        );
    }
    let mut relevance = 0.9;
    let should_queue = scorer.adjust(
        &SuggestionType::WorkGuidance,
        &SuggestionSource::LlmServer,
        &mut relevance,
    );
    assert!(should_queue);
    assert!((relevance - 0.6).abs() < f64::EPSILON);
}

#[test]
fn decay_resets_stale_tallies() {
    let mut scorer = FeedbackScorer::new();
    scorer.record(
        SuggestionType::EmailDraft,
        SuggestionSource::RuleBased,
        &FeedbackType::Rejected,
    );
    if let Some(tally) = scorer
        .tallies
        .get_mut(&(SuggestionType::EmailDraft, SuggestionSource::RuleBased))
    {
        tally.rejected = 10;
        tally.last_updated = Utc::now() - chrono::Duration::hours(13);
    }
    let score = scorer.score(&SuggestionType::EmailDraft, &SuggestionSource::RuleBased);
    assert!((score - 0.0).abs() < f64::EPSILON);

    scorer.record(
        SuggestionType::EmailDraft,
        SuggestionSource::RuleBased,
        &FeedbackType::Rejected,
    );
    let score = scorer.score(&SuggestionType::EmailDraft, &SuggestionSource::RuleBased);
    assert!((score - 0.0).abs() < f64::EPSILON);
}

#[test]
fn unknown_type_source_returns_zero() {
    let scorer = FeedbackScorer::new();
    let score = scorer.score(
        &SuggestionType::WorkflowOptimization,
        &SuggestionSource::LlmLocal,
    );
    assert!((score - 0.0).abs() < f64::EPSILON);
}

/// #7913 T2.1c — snapshot/hydrate round-trips a live tally so the learned
/// penalty survives a restart (a fresh scorer hydrated from the snapshot
/// reproduces the same score).
#[test]
fn snapshot_and_hydrate_roundtrip_preserves_score() {
    let mut scorer = FeedbackScorer::new();
    for _ in 0..10 {
        scorer.record(
            SuggestionType::EmailDraft,
            SuggestionSource::RuleBased,
            &FeedbackType::Rejected,
        );
    }
    let before = scorer.score(&SuggestionType::EmailDraft, &SuggestionSource::RuleBased);
    assert!((before - HEAVY_PENALTY).abs() < f64::EPSILON);

    let snapshot = scorer.snapshot();
    assert_eq!(snapshot.len(), 1);

    // A fresh scorer hydrated from the snapshot reproduces the same score.
    let mut restored = FeedbackScorer::new();
    restored.hydrate(snapshot);
    let after = restored.score(&SuggestionType::EmailDraft, &SuggestionSource::RuleBased);
    assert!((after - HEAVY_PENALTY).abs() < f64::EPSILON);
}

/// #7913 T2.1c — DECAY on load: a persisted tally whose `last_updated` is
/// older than `TALLY_DECAY_HOURS` reads as decayed (score 0.0) after hydrate,
/// because the wall-clock anchor is preserved rather than reset.
#[test]
fn hydrate_applies_wall_clock_decay_for_stale_last_updated() {
    let stale = FeedbackTallyRecord {
        suggestion_type: SuggestionType::WorkGuidance,
        source: SuggestionSource::LlmServer,
        accepted: 0,
        rejected: 10,
        deferred: 0,
        last_updated: Utc::now() - chrono::Duration::hours(TALLY_DECAY_HOURS + 1),
    };
    let mut scorer = FeedbackScorer::new();
    scorer.hydrate(vec![stale]);

    let score = scorer.score(&SuggestionType::WorkGuidance, &SuggestionSource::LlmServer);
    assert!(
        (score - 0.0).abs() < f64::EPSILON,
        "a tally aged past the decay window must read as neutral on load, got {score}"
    );

    let fresh = FeedbackTallyRecord {
        suggestion_type: SuggestionType::WorkGuidance,
        source: SuggestionSource::LlmServer,
        accepted: 0,
        rejected: 10,
        deferred: 0,
        last_updated: Utc::now(),
    };
    let mut scorer2 = FeedbackScorer::new();
    scorer2.hydrate(vec![fresh]);
    let score2 = scorer2.score(&SuggestionType::WorkGuidance, &SuggestionSource::LlmServer);
    assert!(
        (score2 - HEAVY_PENALTY).abs() < f64::EPSILON,
        "a fresh tally must retain its learned penalty, got {score2}"
    );
}

#[test]
fn mae_wape_overconfidence_drift_applies_conservative_margin() {
    let mut scorer = FeedbackScorer::new();
    let now = Utc::now();

    // Model predicts high acceptance (0.85), but user rejects 4 of 6 and defers 2
    // during deep focus -> large MAE, WAPE, and positive over-confidence bias.
    for i in 0..6 {
        let fb = if i < 4 {
            FeedbackType::Rejected
        } else {
            FeedbackType::Deferred
        };
        scorer.record_with_prediction_at(
            SuggestionType::WorkGuidance,
            SuggestionSource::LlmServer,
            0.85,
            &fb,
            true,
            now + chrono::Duration::minutes(i),
        );
    }

    let eval_time = now + chrono::Duration::minutes(10);
    let summary = scorer.calibration_summary_at(
        &SuggestionType::WorkGuidance,
        &SuggestionSource::LlmServer,
        eval_time,
    );
    assert_eq!(summary.sample_count, 6);
    assert!(summary.mae > 0.70, "expected high MAE, got {}", summary.mae);
    assert!(
        summary.wape > 1.0,
        "expected high WAPE, got {}",
        summary.wape
    );
    assert!(summary.overconfidence_drift_detected);
    assert!(summary.conservative_margin > 0.25);

    // Calibrated score must be strictly more conservative than raw tally score.
    let raw = scorer.score_at(
        &SuggestionType::WorkGuidance,
        &SuggestionSource::LlmServer,
        eval_time,
    );
    let calibrated = scorer.calibrated_score_at(
        &SuggestionType::WorkGuidance,
        &SuggestionSource::LlmServer,
        eval_time,
    );
    assert!(calibrated < raw);

    // Relevance 0.50 would pass raw LIGHT_PENALTY (-0.15 -> 0.35 >= 0.2),
    // but over-confidence margin suppresses it below SUPPRESSION_THRESHOLD.
    let mut relevance = 0.50;
    let admitted = scorer.adjust_at(
        &SuggestionType::WorkGuidance,
        &SuggestionSource::LlmServer,
        &mut relevance,
        eval_time,
    );
    assert!(
        !admitted,
        "over-confidence margin should suppress suggestion"
    );
}

#[test]
fn well_calibrated_or_underconfident_predictions_apply_zero_margin() {
    let mut scorer = FeedbackScorer::new();
    let now = Utc::now();

    // Under-confident model predicts 0.60, user accepts all 6 -> negative bias.
    for i in 0..6 {
        scorer.record_with_prediction_at(
            SuggestionType::ContextBased,
            SuggestionSource::LlmLocal,
            0.60,
            &FeedbackType::Accepted,
            false,
            now + chrono::Duration::minutes(i),
        );
    }
    let eval_time = now + chrono::Duration::minutes(10);
    let summary = scorer.calibration_summary_at(
        &SuggestionType::ContextBased,
        &SuggestionSource::LlmLocal,
        eval_time,
    );
    assert_eq!(summary.sample_count, 6);
    assert!(summary.mean_signed_bias < 0.0);
    assert!(!summary.overconfidence_drift_detected);
    assert!((summary.conservative_margin - 0.0).abs() < f64::EPSILON);
}

#[test]
fn deep_focus_rejections_amplify_conservative_margin_asymmetrically() {
    let config = ErrorCalibrationConfig {
        max_conservative_margin: 0.60,
        ..ErrorCalibrationConfig::default()
    };
    let mut normal_scorer = FeedbackScorer::with_calibration_config(config);
    let mut focus_scorer = FeedbackScorer::with_calibration_config(config);
    let now = Utc::now();

    for i in 0..6 {
        let fb = if i < 3 {
            FeedbackType::Rejected
        } else {
            FeedbackType::Accepted
        };
        normal_scorer.record_with_prediction_at(
            SuggestionType::ProductivityTip,
            SuggestionSource::RuleBased,
            0.90,
            &fb,
            false,
            now + chrono::Duration::minutes(i),
        );
        focus_scorer.record_with_prediction_at(
            SuggestionType::ProductivityTip,
            SuggestionSource::RuleBased,
            0.90,
            &fb,
            true,
            now + chrono::Duration::minutes(i),
        );
    }

    let eval_time = now + chrono::Duration::minutes(10);
    let normal_summary = normal_scorer.calibration_summary_at(
        &SuggestionType::ProductivityTip,
        &SuggestionSource::RuleBased,
        eval_time,
    );
    let focus_summary = focus_scorer.calibration_summary_at(
        &SuggestionType::ProductivityTip,
        &SuggestionSource::RuleBased,
        eval_time,
    );
    assert!(normal_summary.overconfidence_drift_detected);
    assert!(focus_summary.overconfidence_drift_detected);
    assert!(
        focus_summary.conservative_margin > normal_summary.conservative_margin,
        "deep-focus rejections must amplify conservative margin: focus={} normal={}",
        focus_summary.conservative_margin,
        normal_summary.conservative_margin
    );
}

#[test]
fn calibration_errors_decay_after_twelve_hour_wall_clock_window() {
    let mut scorer = FeedbackScorer::new();
    let base = Utc::now() - chrono::Duration::hours(TALLY_DECAY_HOURS + 2);
    for i in 0..6 {
        scorer.record_with_prediction_at(
            SuggestionType::EmailDraft,
            SuggestionSource::LlmServer,
            0.95,
            &FeedbackType::Rejected,
            true,
            base + chrono::Duration::minutes(i),
        );
    }
    let summary = scorer.calibration_summary_at(
        &SuggestionType::EmailDraft,
        &SuggestionSource::LlmServer,
        Utc::now(),
    );
    assert_eq!(summary.sample_count, 0);
    assert!(!summary.overconfidence_drift_detected);
    assert!((summary.conservative_margin - 0.0).abs() < f64::EPSILON);
}
