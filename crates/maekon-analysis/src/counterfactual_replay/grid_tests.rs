use chrono::{Duration, TimeZone, Utc};
use maekon_core::models::tiered_memory::{
    AsymmetricLossWeights, CalibrationEntry, CounterfactualTraceSample, ReplayFeedbackOutcome,
    ResolvedParams, TriggerParams,
};
use maekon_core::models::work_session::AppCategory;

use super::{CounterfactualReplaySimulator, ReplayCandidate};

fn uniform_sample(
    secs: i64,
    level: f32,
    feedback: Option<ReplayFeedbackOutcome>,
    focus_intensity: f32,
    is_deep_focus: bool,
    high_value: bool,
) -> CounterfactualTraceSample {
    let base = Utc.with_ymd_and_hms(2026, 12, 1, 9, 0, 0).unwrap();
    let entry = CalibrationEntry {
        timestamp: base + Duration::seconds(secs),
        event_type: "APP_SWITCH_NEW".to_string(),
        app_name: "VSCode".to_string(),
        app_category: AppCategory::Development,
        event_importance: level,
        density_signal: level,
        importance_signal: level,
        context_signal: level,
        buffer_signal: level,
        trigger_score: 0.5,
        trigger_action: None,
        active_regime_id: None,
        params_version_id: "v1".to_string(),
        params_json: String::new(),
        is_noise: false,
    };
    let mut s = CounterfactualTraceSample::from_entry(entry)
        .with_focus(focus_intensity, is_deep_focus)
        .with_high_value_transition(high_value);
    if let Some(fb) = feedback {
        s = s.with_feedback(fb);
    }
    s
}

#[test]
fn candidate_grid_covers_empty_dedup_midpoint_clamping_and_context_weights() {
    let sim = CounterfactualReplaySimulator::new(AsymmetricLossWeights::default());
    let baseline = ResolvedParams::default();

    // Empty trace returns deduplicated extra candidates only.
    let dup = ReplayCandidate::new(
        "dup",
        TriggerParams {
            t_high: Some(0.75),
            ..Default::default()
        },
    );
    let empty_grid = sim.build_candidate_grid(&baseline, &[], &[dup.clone(), dup]);
    assert_eq!(empty_grid.len(), 1);

    // Trace with NaN sample, deep-focus samples (0.45..0.50), and separated high-value (0.80..0.90).
    let trace = vec![
        uniform_sample(0, f32::NAN, None, 0.1, false, false),
        uniform_sample(180, 0.20, None, 0.1, false, false),
        uniform_sample(
            360,
            0.45,
            Some(ReplayFeedbackOutcome::Rejected),
            0.9,
            true,
            false,
        ),
        uniform_sample(
            540,
            0.50,
            Some(ReplayFeedbackOutcome::Rejected),
            0.9,
            true,
            false,
        ),
        uniform_sample(720, 0.80, None, 0.2, false, true),
        uniform_sample(
            900,
            0.90,
            Some(ReplayFeedbackOutcome::Accepted),
            0.2,
            false,
            false,
        ),
    ];
    let grid = sim.build_candidate_grid(&baseline, &trace, &[]);

    let shield90 = grid.iter().find(|c| c.label == "focus_shield_p90").unwrap();
    let shield95 = grid.iter().find(|c| c.label == "focus_shield_p95").unwrap();
    let mid = grid
        .iter()
        .find(|c| c.label == "focus_transition_midpoint")
        .unwrap();
    let ctx = grid
        .iter()
        .find(|c| c.label == "context_priority_quantile")
        .unwrap();

    // df_scores = [0.45, 0.50] -> p90=0.495 (+0.02=0.515), p95=0.4975 (+0.03=0.5275).
    assert!((shield90.overrides.t_high.unwrap() - 0.515).abs() < 1e-4);
    assert!((shield95.overrides.t_high.unwrap() - 0.5275).abs() < 1e-4);
    // hv_scores = [0.80, 0.90] -> hv_p25 = 0.825 > df_p95 = 0.4975 -> midpoint = 0.66125.
    assert!((mid.overrides.t_high.unwrap() - 0.66125).abs() < 1e-4);

    // Context priority candidate sets all 6 fields.
    assert_eq!(ctx.overrides.w_density, Some(0.15));
    assert_eq!(ctx.overrides.w_importance, Some(0.35));
    assert_eq!(ctx.overrides.w_context, Some(0.40));
    assert_eq!(ctx.overrides.w_buffer, Some(0.10));
    assert!(ctx.overrides.t_high.unwrap() > ctx.overrides.t_low.unwrap());

    // Exact equality hv_p25 == df_p95 must omit focus_transition_midpoint (kills > -> >=).
    // Include outer low/high scores so (t_low, 0.50) would be unique if >= were emitted.
    let equal_trace = vec![
        uniform_sample(0, 0.10, None, 0.1, false, false),
        uniform_sample(60, 0.15, None, 0.1, false, false),
        uniform_sample(120, 0.20, None, 0.1, false, false),
        uniform_sample(180, 0.25, None, 0.1, false, false),
        uniform_sample(
            360,
            0.50,
            Some(ReplayFeedbackOutcome::Rejected),
            0.9,
            true,
            false,
        ),
        uniform_sample(
            540,
            0.50,
            Some(ReplayFeedbackOutcome::Rejected),
            0.9,
            true,
            false,
        ),
        uniform_sample(720, 0.50, None, 0.2, false, true),
        uniform_sample(
            900,
            0.50,
            Some(ReplayFeedbackOutcome::Accepted),
            0.2,
            false,
            false,
        ),
        uniform_sample(1080, 0.80, None, 0.1, false, false),
        uniform_sample(1260, 0.95, None, 0.1, false, false),
    ];
    let equal_boundary = sim.build_candidate_grid(&baseline, &equal_trace, &[]);
    assert!(!equal_boundary
        .iter()
        .any(|c| c.label == "focus_transition_midpoint"));

    // Deep-focus scores below all-scores p30 clamp focus_shield to min_t_high = t_low + 0.05.
    let low_df_trace = vec![
        uniform_sample(
            0,
            0.20,
            Some(ReplayFeedbackOutcome::Rejected),
            0.9,
            true,
            false,
        ),
        uniform_sample(180, 0.60, None, 0.1, false, false),
        uniform_sample(360, 0.80, None, 0.1, false, false),
        uniform_sample(540, 0.90, None, 0.1, false, false),
    ];
    let low_df_grid = sim.build_candidate_grid(&baseline, &low_df_trace, &[]);
    let low_shield = low_df_grid
        .iter()
        .find(|c| c.label == "focus_shield_p90")
        .unwrap();
    assert!((low_shield.overrides.t_low.unwrap() - 0.56).abs() < 1e-4);
    assert!((low_shield.overrides.t_high.unwrap() - 0.61).abs() < 1e-4);

    // Exact max_candidates cap kills < -> <= in push_candidate.
    let capped_sim =
        CounterfactualReplaySimulator::with_bounds(AsymmetricLossWeights::default(), 64, 2);
    let capped_grid = capped_sim.build_candidate_grid(&baseline, &low_df_trace, &[]);
    assert_eq!(capped_grid.len(), 2);

    // Trace with NO deep focus samples omits focus_shield candidates.
    let no_df = vec![
        uniform_sample(0, 0.20, None, 0.1, false, false),
        uniform_sample(180, 0.80, None, 0.1, false, false),
    ];
    let no_df_grid = sim.build_candidate_grid(&baseline, &no_df, &[]);
    assert!(!no_df_grid
        .iter()
        .any(|c| c.label.starts_with("focus_shield")));

    // Flat trace exercises t_low + 0.05 clamping and t_high - 0.05 clamping.
    let flat = vec![uniform_sample(0, 0.40, None, 0.1, false, false); 4];
    let flat_grid = sim.build_candidate_grid(&baseline, &flat, &[]);
    let q25 = flat_grid
        .iter()
        .find(|c| c.label == "quantile_p25_p75")
        .unwrap();
    assert!((q25.overrides.t_low.unwrap() - 0.40).abs() < 1e-5);
    assert!((q25.overrides.t_high.unwrap() - 0.45).abs() < 1e-5);
    let flat_ctx = flat_grid
        .iter()
        .find(|c| c.label == "context_priority_quantile")
        .unwrap();
    assert!((flat_ctx.overrides.t_low.unwrap() - 0.35).abs() < 1e-5);
}
