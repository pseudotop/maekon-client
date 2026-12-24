use super::*;

// ---- EmaStatsTracker tests ----

#[test]
fn ema_convergence() {
    let mut tracker = EmaStatsTracker::new(0.1);
    for _ in 0..200 {
        tracker.update("dev", "vscode", 0.5, 0.8);
    }
    let stats = &tracker.category_stats["dev"];
    assert!((stats.ema_event_rate - 0.5).abs() < 0.01);
    assert!((stats.ema_importance - 0.8).abs() < 0.01);
}

#[test]
fn variance_tracking() {
    let mut tracker = EmaStatsTracker::new(0.1);
    for i in 0..100 {
        let importance = if i % 2 == 0 { 0.3 } else { 0.7 };
        tracker.update("comm", "slack", 0.5, importance);
    }
    let stats = &tracker.category_stats["comm"];
    assert!(stats.ema_variance > 0.01);
    assert_eq!(stats.sample_count, 100);
}

#[test]
fn threshold_computation() {
    let mut tracker = EmaStatsTracker::new(0.1);
    for i in 0..100 {
        let importance = if i % 2 == 0 { 0.3 } else { 0.7 };
        tracker.update("browser", "chrome", 0.5, importance);
    }
    let threshold = tracker.threshold("browser", 1.0).unwrap();
    let mean = tracker.category_stats["browser"].ema_importance;
    assert!(threshold > mean);
    assert!(tracker.threshold("nonexistent", 1.0).is_none());
}

#[test]
fn override_generation_with_min_samples() {
    let mut tracker = EmaStatsTracker::new(0.1);
    for i in 0..10 {
        let importance = 0.5 + (i as f32) * 0.01;
        tracker.update("few", "app", 0.5, importance);
    }
    for i in 0..30 {
        let importance = if i % 2 == 0 { 0.3 } else { 0.7 };
        tracker.update("enough", "app", 0.5, importance);
    }
    let overrides = tracker.generate_overrides();
    assert!(!overrides.contains_key("few"));
    assert!(overrides.contains_key("enough"));
    let params = &overrides["enough"];
    assert!(params.t_high.unwrap() > params.t_low.unwrap());
    assert!(params.alpha_long.is_some());
}

#[test]
fn override_generation_skip_zero_variance() {
    let mut tracker = EmaStatsTracker::new(0.1);
    for _ in 0..30 {
        tracker.update("constant", "app", 0.5, 0.5);
    }
    assert!(!tracker.generate_overrides().contains_key("constant"));
}

#[test]
fn empirical_quantile_window_eviction_nan_filtering_and_candidate_exact_fields() {
    let mut stats = CategoryStats::new();
    assert_eq!(stats.empirical_importance_quantile(0.5), None);
    stats.push_importance(f32::NAN);
    assert_eq!(stats.empirical_importance_quantile(0.5), None);

    // Push 100 low values then MAX_EMPIRICAL_SAMPLES_PER_CATEGORY high values:
    // oldest 100 must be evicted so median == 0.85 (kills >= -> < and push_importance -> ()).
    for _ in 0..100 {
        stats.push_importance(0.10);
    }
    for _ in 0..MAX_EMPIRICAL_SAMPLES_PER_CATEGORY {
        stats.push_importance(0.85);
    }
    let q50 = stats.empirical_importance_quantile(0.50).unwrap();
    assert!((q50 - 0.85).abs() < 1e-6, "expected 0.85, got {q50}");

    // Unknown category yields empty candidates.
    let mut tracker = EmaStatsTracker::new(0.1);
    assert!(tracker.build_category_candidates("missing").is_empty());

    // 19 samples (< 20) yields zero candidates; 20th sample unlocks Gaussian + 3 empirical candidates.
    for i in 0..19 {
        let imp = if i % 2 == 0 { 0.20 } else { 0.80 };
        tracker.update("dev", "vscode", 0.5, imp);
    }
    assert!(tracker.build_category_candidates("dev").is_empty());

    tracker.update("dev", "vscode", 0.5, 0.80);
    let cands = tracker.build_category_candidates("dev");
    assert_eq!(cands.len(), 4);
    let q25 = cands
        .iter()
        .find(|c| c.label == "ema_empirical_q25_q75")
        .unwrap();
    let sigma = tracker.category_stats()["dev"].ema_variance.max(0.0).sqrt();
    let expected_alpha = (1.0 / (1.0 + sigma * 10.0)).clamp(0.01, 0.3);
    assert!((q25.overrides.alpha_long.unwrap() - expected_alpha).abs() < 1e-6);
    assert!((q25.overrides.t_low.unwrap() - 0.20).abs() < 1e-5);
    assert!((q25.overrides.t_high.unwrap() - 0.80).abs() < 1e-5);

    // Constant importance (0 variance) still produces empirical candidates clamped at t_low + 0.05!
    for _ in 0..20 {
        tracker.update("flat", "app", 0.5, 0.40);
    }
    let flat_cands = tracker.build_category_candidates("flat");
    assert_eq!(flat_cands.len(), 3);
    let flat_q25 = flat_cands
        .iter()
        .find(|c| c.label == "ema_empirical_q25_q75")
        .unwrap();
    assert!((flat_q25.overrides.t_low.unwrap() - 0.40).abs() < 1e-5);
    assert!((flat_q25.overrides.t_high.unwrap() - 0.45).abs() < 1e-5);
    assert!((flat_q25.overrides.alpha_long.unwrap() - 0.30).abs() < 1e-5);
}

// ---- DriftDetector tests ----

#[test]
fn stable_data_no_drift() {
    let mut detector = DriftDetector::new(0.1, 2.0);
    let mut drift_count = 0;
    for _ in 0..100 {
        if detector.observe(0.5) {
            drift_count += 1;
        }
    }
    assert!(drift_count <= 1);
}

#[test]
fn shifted_data_detects_drift() {
    let mut detector = DriftDetector::new(0.05, 2.0);
    for _ in 0..200 {
        detector.observe(0.5);
    }
    let mut drift_detected = false;
    for _ in 0..5 {
        if detector.observe(0.95) {
            drift_detected = true;
            break;
        }
    }
    assert!(drift_detected);
}

#[test]
fn reset_clears_state() {
    let mut detector = DriftDetector::new(0.1, 2.0);
    for _ in 0..50 {
        detector.observe(0.5);
    }
    assert!(detector.is_initialized());
    detector.reset();
    assert!(!detector.is_initialized());
    assert!((detector.current_ewma() - 0.0).abs() < 1e-6);
}

#[test]
fn first_observation_never_drifts() {
    let mut detector = DriftDetector::new(0.1, 2.0);
    assert!(!detector.observe(100.0));
}
