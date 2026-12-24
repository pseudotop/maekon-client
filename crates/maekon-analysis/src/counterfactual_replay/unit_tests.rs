use std::cmp::Ordering;

use chrono::{Duration, TimeZone, Utc};
use maekon_core::models::tiered_memory::{
    AsymmetricLossWeights, CalibrationEntry, CandidateReplayMetrics, CounterfactualTraceSample,
    ReplayFeedbackOutcome, ResolvedParams, TriggerParams,
};
use maekon_core::models::work_session::AppCategory;

use super::{
    bounded_tail, compare_metrics, empirical_quantile, is_pareto_eligible, step_hysteresis,
    CounterfactualReplaySimulator,
};

fn base_time() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 1, 9, 0, 0).unwrap()
}

fn entry_at(
    secs: i64,
    density: f32,
    importance: f32,
    context: f32,
    buffer: f32,
) -> CalibrationEntry {
    CalibrationEntry {
        timestamp: base_time() + Duration::seconds(secs),
        event_type: "APP_SWITCH_NEW".to_string(),
        app_name: "VSCode".to_string(),
        app_category: AppCategory::Development,
        event_importance: importance,
        density_signal: density,
        importance_signal: importance,
        context_signal: context,
        buffer_signal: buffer,
        trigger_score: 0.5,
        trigger_action: None,
        active_regime_id: None,
        params_version_id: "v1".to_string(),
        params_json: String::new(),
        is_noise: false,
    }
}

fn uniform_sample(
    secs: i64,
    level: f32,
    feedback: Option<ReplayFeedbackOutcome>,
    focus_intensity: f32,
    is_deep_focus: bool,
    high_value: bool,
) -> CounterfactualTraceSample {
    let mut s = CounterfactualTraceSample::from_entry(entry_at(secs, level, level, level, level))
        .with_focus(focus_intensity, is_deep_focus)
        .with_high_value_transition(high_value);
    if let Some(fb) = feedback {
        s = s.with_feedback(fb);
    }
    s
}

#[test]
fn empirical_quantile_exact_arithmetic_kills_all_operator_mutants() {
    let sorted = [0.10_f32, 0.40, 0.90, 1.50];
    // q=0.25 -> pos = 0.75, lo=0, hi=1, frac=0.75 -> 0.10 + 0.75 * 0.30 = 0.325.
    assert!((empirical_quantile(&sorted, 0.25) - 0.325).abs() < 1e-6);
    // q=0.50 -> pos = 1.50, lo=1, hi=2, frac=0.50 -> 0.40 + 0.50 * 0.50 = 0.650.
    assert!((empirical_quantile(&sorted, 0.50) - 0.650).abs() < 1e-6);
    // q=0.75 -> pos = 2.25, lo=2, hi=3, frac=0.25 -> 0.90 + 0.25 * 0.60 = 1.050.
    assert!((empirical_quantile(&sorted, 0.75) - 1.050).abs() < 1e-6);
}

#[test]
fn simulator_getters_bounded_tail_and_buffer_capacity_recalculation() {
    let custom_weights = AsymmetricLossWeights {
        w_interrupt: 7.0,
        w_false_positive: 2.0,
        w_miss: 1.5,
        max_deep_focus_interruption_rate: 0.25,
        deep_focus_threshold: 0.72,
    };
    let sim = CounterfactualReplaySimulator::with_bounds(custom_weights, 10, 5);
    let got = sim.loss_weights();
    assert!((got.w_interrupt - 7.0).abs() < 1e-9);
    assert!((got.w_miss - 1.5).abs() < 1e-9);

    assert_eq!(bounded_tail(&[1, 2, 3], 3), &[1, 2, 3]);
    assert_eq!(bounded_tail(&[1, 2, 3, 4, 5], 2), &[4, 5]);

    // Buffer capacity override recalculates buffer_signal = seg_events / buffer_capacity.
    // With w_buffer=1.0, seg_events=1, buffer_capacity=2 -> score=0.5 <= 0.6 (no trigger),
    // seg_events=2 -> score=1.0 > 0.6 (triggers!).
    let baseline = ResolvedParams {
        w_density: 0.0,
        w_importance: 0.0,
        w_context: 0.0,
        w_buffer: 1.0,
        t_high: 0.6,
        t_low: 0.1,
        min_segment_secs: 60,
        max_segment_secs: 600,
        ..ResolvedParams::default()
    };
    let trace = vec![
        CounterfactualTraceSample::from_entry(entry_at(0, 0.0, 0.0, 0.0, 0.0)),
        CounterfactualTraceSample::from_entry(entry_at(100, 0.0, 0.0, 0.0, 0.0)),
    ];
    let with_cap = sim.simulate_candidate(
        &baseline,
        "cap_2",
        &TriggerParams {
            buffer_capacity: Some(2),
            ..Default::default()
        },
        &trace,
    );
    assert_eq!(with_cap.simulated_interventions, 1);

    // buffer_capacity == Some(0) falls back to entry.buffer_signal (0.0 -> 0 interventions).
    let with_zero_cap = sim.simulate_candidate(
        &baseline,
        "cap_0",
        &TriggerParams {
            buffer_capacity: Some(0),
            ..Default::default()
        },
        &trace,
    );
    assert_eq!(with_zero_cap.simulated_interventions, 0);
}

#[test]
fn simulator_exact_loss_accounting_for_all_feedback_and_focus_branches() {
    let weights = AsymmetricLossWeights {
        w_interrupt: 6.0,
        w_false_positive: 2.0,
        w_miss: 1.5,
        max_deep_focus_interruption_rate: 0.50,
        deep_focus_threshold: 0.70,
    };
    let sim = CounterfactualReplaySimulator::new(weights);
    let baseline = ResolvedParams {
        t_high: 0.50,
        t_low: 0.20,
        min_segment_secs: 60,
        max_segment_secs: 600,
        ..ResolvedParams::default()
    };

    // 7 samples spaced by 120s (>= min_segment_secs=60s):
    // 0) score=0.80 -> intervenes, deep_focus=true (intensity=0.75), Rejected:
    //    loss += 6.0 * (1.0 + 0.75) + 6.0 * 0.5 = 10.5 + 3.0 = 13.5
    // 1) score=0.80 -> intervenes, deep_focus=false, Rejected:
    //    loss += 6.0 * 0.75 = 4.5
    // 2) score=0.80 -> intervenes, deep_focus=false, Deferred:
    //    loss += 2.0
    // 3) score=0.80 -> intervenes, deep_focus=false, None, high_value=false:
    //    loss += 2.0 * 0.5 = 1.0
    // 4) score=0.80 -> intervenes, deep_focus=false, None, high_value=true:
    //    loss += 0.0 (captured high-value)
    // 5) score=0.80 -> intervenes, deep_focus=true (intensity=0.9), Accepted:
    //    loss += 0.0 (accepted in deep focus is NOT an interruption!)
    // 6) score=0.30 -> no intervention, deep_focus=false, None, high_value=true:
    //    loss += 1.5 (missed high-value)
    let trace = vec![
        uniform_sample(
            0,
            0.80,
            Some(ReplayFeedbackOutcome::Rejected),
            0.75,
            true,
            false,
        ),
        uniform_sample(
            120,
            0.80,
            Some(ReplayFeedbackOutcome::Rejected),
            0.2,
            false,
            false,
        ),
        uniform_sample(
            240,
            0.80,
            Some(ReplayFeedbackOutcome::Deferred),
            0.2,
            false,
            false,
        ),
        uniform_sample(360, 0.80, None, 0.2, false, false),
        uniform_sample(480, 0.80, None, 0.2, false, true),
        uniform_sample(
            600,
            0.80,
            Some(ReplayFeedbackOutcome::Accepted),
            0.9,
            true,
            false,
        ),
        uniform_sample(720, 0.30, None, 0.2, false, true),
    ];

    let m = sim.simulate_candidate(&baseline, "exact", &TriggerParams::default(), &trace);
    assert_eq!(m.simulated_interventions, 6);
    assert_eq!(m.deep_focus_samples, 2);
    assert_eq!(m.deep_focus_interruptions, 1);
    assert!((m.deep_focus_interruption_rate - 0.5).abs() < 1e-12);
    // Exact boundary: 0.5 <= 0.5 -> guardrail_passed == true!
    assert!(m.guardrail_passed);
    assert_eq!(m.accepted_interventions, 1);
    assert_eq!(m.rejected_interventions, 2);
    assert_eq!(m.deferred_interventions, 1);
    // precision = 1 / (1 + 2 + 1) = 0.25
    assert!((m.acceptance_precision - 0.25).abs() < 1e-12);
    // high_value opportunities: samples 4, 5 (Accepted), 6 = 3; captured: 4, 5 = 2 -> 2/3
    assert_eq!(m.high_value_opportunities, 3);
    assert_eq!(m.high_value_captured, 2);
    assert!((m.high_value_recall - (2.0 / 3.0)).abs() < 1e-12);
    // total_loss = 13.5 + 4.5 + 2.0 + 1.0 + 0.0 + 0.0 + 1.5 = 22.5; mean = 22.5 / 7.0
    assert!(
        (m.asymmetric_loss - (22.5 / 7.0)).abs() < 1e-12,
        "got {}",
        m.asymmetric_loss
    );

    // Unlabelled high-value intervention alone must incur 0.0 loss (kills delete ! on !is_high_value).
    let unlab_hv = vec![uniform_sample(0, 0.80, None, 0.1, false, true)];
    let muh = sim.simulate_candidate(&baseline, "unlab_hv", &TriggerParams::default(), &unlab_hv);
    assert!((muh.asymmetric_loss - 0.0).abs() < 1e-12);

    // Unlabelled interventions with zero deep focus samples:
    // tests deep_focus_samples == 0, labelled == 0 && simulated > 0, and high_value_opportunities == 0.
    let unlabelled = vec![
        uniform_sample(0, 0.80, None, 0.1, false, true),
        uniform_sample(120, 0.80, None, 0.1, false, false),
    ];
    let mu = sim.simulate_candidate(&baseline, "unlab", &TriggerParams::default(), &unlabelled);
    assert!((mu.deep_focus_interruption_rate - 0.0).abs() < 1e-12);
    assert!((mu.acceptance_precision - 0.5).abs() < 1e-12);
    assert!((mu.asymmetric_loss - 0.5).abs() < 1e-12);

    // Zero interventions and zero high-value opportunities -> precision=1.0, recall=1.0.
    let quiet = vec![uniform_sample(0, 0.10, None, 0.1, false, false)];
    let mq = sim.simulate_candidate(&baseline, "quiet", &TriggerParams::default(), &quiet);
    assert_eq!(mq.simulated_interventions, 0);
    assert!((mq.acceptance_precision - 1.0).abs() < 1e-12);
    assert!((mq.high_value_recall - 1.0).abs() < 1e-12);
}

#[test]
fn step_hysteresis_covers_all_threshold_and_duration_boundaries() {
    let params = ResolvedParams {
        t_high: 0.70,
        t_low: 0.30,
        min_segment_secs: 100,
        max_segment_secs: 300,
        ..ResolvedParams::default()
    };
    let t0 = base_time();
    let mut start = None;
    let mut events = 1;

    // Exact t_high when closed does NOT open (> t_high, not >=).
    assert!(!step_hysteresis(&mut start, &mut events, 0.70, t0, &params));
    assert!(start.is_none());

    // Strictly above t_high opens segment.
    assert!(step_hysteresis(&mut start, &mut events, 0.71, t0, &params));
    assert_eq!(start, Some(t0));

    // Before min_segment_secs (99s): neither score < t_low nor score > t_high closes/restarts.
    assert!(!step_hysteresis(
        &mut start,
        &mut events,
        0.10,
        t0 + Duration::seconds(99),
        &params
    ));
    assert_eq!(start, Some(t0));
    assert!(!step_hysteresis(
        &mut start,
        &mut events,
        0.95,
        t0 + Duration::seconds(99),
        &params
    ));
    assert_eq!(start, Some(t0));

    // At exact min_segment_secs (100s): score == t_low does NOT close (< t_low, not <=);
    // score == t_high does NOT restart (> t_high, not >=).
    assert!(!step_hysteresis(
        &mut start,
        &mut events,
        0.30,
        t0 + Duration::seconds(100),
        &params
    ));
    assert_eq!(start, Some(t0));
    assert!(!step_hysteresis(
        &mut start,
        &mut events,
        0.70,
        t0 + Duration::seconds(100),
        &params
    ));
    assert_eq!(start, Some(t0));

    // Strictly above t_high at age >= min_segment_secs restarts segment.
    let t1 = t0 + Duration::seconds(100);
    assert!(step_hysteresis(&mut start, &mut events, 0.75, t1, &params));
    assert_eq!(start, Some(t1));

    // Strictly below t_low at age >= min_segment_secs closes segment.
    assert!(!step_hysteresis(
        &mut start,
        &mut events,
        0.29,
        t1 + Duration::seconds(100),
        &params
    ));
    assert!(start.is_none());

    // Re-open and hit exact max_segment_secs (300s) -> force closes even with high score.
    let t2 = t1 + Duration::seconds(150);
    assert!(step_hysteresis(&mut start, &mut events, 0.90, t2, &params));
    assert!(!step_hysteresis(
        &mut start,
        &mut events,
        0.95,
        t2 + Duration::seconds(300),
        &params
    ));
    assert!(start.is_none());
}

#[test]
fn pareto_eligibility_and_compare_metrics_tie_breakers() {
    let mk = |label: &str, loss: f64, intr: f64, recall: f64, ok: bool| CandidateReplayMetrics {
        candidate_label: label.to_string(),
        simulated_interventions: 1,
        deep_focus_samples: 10,
        deep_focus_interruptions: 1,
        deep_focus_interruption_rate: intr,
        accepted_interventions: 1,
        rejected_interventions: 0,
        deferred_interventions: 0,
        acceptance_precision: 1.0,
        high_value_opportunities: 1,
        high_value_captured: 1,
        high_value_recall: recall,
        asymmetric_loss: loss,
        guardrail_passed: ok,
    };

    let base_ok = mk("base", 1.0, 0.10, 0.80, true);
    // Equal loss is NOT eligible (< baseline.asymmetric_loss).
    assert!(!is_pareto_eligible(
        &base_ok,
        &mk("eq", 1.0, 0.05, 0.9, true)
    ));
    // Lower loss with equal interruption rate IS eligible (<= baseline rate).
    assert!(is_pareto_eligible(
        &base_ok,
        &mk("good", 0.8, 0.10, 0.9, true)
    ));
    // Higher interruption rate is NOT eligible.
    assert!(!is_pareto_eligible(
        &base_ok,
        &mk("worse_intr", 0.5, 0.12, 1.0, true)
    ));
    // Baseline passed guardrail, candidate failed guardrail -> NOT eligible.
    assert!(!is_pareto_eligible(
        &base_ok,
        &mk("fail_guard", 0.5, 0.09, 1.0, false)
    ));

    // When baseline itself breached guardrail, candidate still failing guardrail is eligible
    // ONLY if it strictly reduces interruption rate.
    let base_bad = mk("base_bad", 2.0, 0.40, 0.80, false);
    assert!(is_pareto_eligible(
        &base_bad,
        &mk("improve_intr", 1.5, 0.30, 0.8, false)
    ));
    assert!(!is_pareto_eligible(
        &base_bad,
        &mk("same_intr", 1.5, 0.40, 0.8, false)
    ));

    // Deterministic tie-breaking: loss -> interruption_rate -> high_value_recall (desc) -> label.
    assert_eq!(
        compare_metrics(&mk("a", 0.5, 0.2, 0.5, true), &mk("b", 0.6, 0.0, 1.0, true)),
        Ordering::Less
    );
    assert_eq!(
        compare_metrics(&mk("a", 0.5, 0.1, 0.5, true), &mk("b", 0.5, 0.2, 1.0, true)),
        Ordering::Less
    );
    assert_eq!(
        compare_metrics(&mk("a", 0.5, 0.1, 0.9, true), &mk("b", 0.5, 0.1, 0.8, true)),
        Ordering::Less
    );
    assert_eq!(
        compare_metrics(&mk("a", 0.5, 0.1, 0.9, true), &mk("b", 0.5, 0.1, 0.9, true)),
        Ordering::Less
    );
}
