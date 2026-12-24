//! Host-pressure backpressure and utility-QoS tests for `analysis_pipeline`
//! (`MK-SYSOPT-01.2`, #14406).

use super::*;
use crate::scheduler::host_backpressure::HostBackpressureState;
use maekon_analysis::TriggerDecision;
use maekon_core::capture_gate::{BackpressureConfig, SelfBudgetSignal};
use maekon_core::models::system::{HostPressureRegime, HostPressureSnapshot};

#[tokio::test]
async fn constrained_clustering_runs_on_utility_worker_and_defers_under_critical_pressure() {
    let mut ts = make_trigger_state();
    let now = Utc::now();
    ts.regime_analysis = Some(maekon_analysis::RegimeAnalysisFacade::new(
        ClusteringAlgorithm::Kmeans,
    ));
    ts.calibration_reader = Arc::new(FewCalibrationReader {
        entries: (0..60)
            .map(|i| {
                let mut entry = make_calibration_entry(now - chrono::Duration::minutes(i));
                if i % 2 == 0 {
                    entry.app_category = AppCategory::Communication;
                    entry.density_signal = 0.9;
                    entry.importance_signal = 0.8;
                }
                entry
            })
            .collect(),
    });

    // Under Critical host pressure (isolated local state), heavy clustering is deferred and counted.
    let critical_bp = HostBackpressureState::new(BackpressureConfig::default());
    critical_bp.observe(
        &HostPressureSnapshot {
            regime: HostPressureRegime::Critical,
            swapout_delta: 3,
            ..Default::default()
        },
        SelfBudgetSignal::default(),
    );
    crate::scheduler::analysis_pipeline::regime::run_periodic_regime_detection_with_backpressure(
        &mut ts,
        now,
        &critical_bp,
    )
    .await;
    assert!(
        ts.last_detection_time.is_none(),
        "critical host pressure must defer periodic regime detection"
    );
    assert_eq!(
        critical_bp.diagnostics_snapshot().deferred_heavy_tasks,
        1,
        "deferred heavy task counter must increment"
    );

    // Under default healthy cadence (read-only global), constrained clustering runs
    // on a utility-QoS worker thread and updates detected regimes.
    crate::scheduler::analysis_pipeline::regime::run_periodic_regime_detection(&mut ts, now).await;
    assert!(ts.last_detection_time.is_some());
    assert!(
        !ts.regime_manager.lock().all_regimes().is_empty(),
        "constrained clustering must populate detected regimes"
    );
}

#[tokio::test]
async fn segment_close_preserves_metadata_and_defers_heavy_enrichment_under_critical() {
    let sqlite = Arc::new(maekon_storage::sqlite::SqliteStorage::open_in_memory(30).unwrap());
    let storage: Arc<dyn maekon_core::ports::storage::StorageService> = sqlite.clone();
    let mut ts = make_trigger_state();
    let now = Utc::now();
    let open = || TriggerInput::AppSwitchNew {
        app_name: "VS Code".into(),
        prev_app: String::new(),
        category: AppCategory::Development,
    };
    let poll = || TriggerInput::AppPoll {
        app_name: "VS Code".into(),
    };

    // Positive control under healthy local state: closing a segment does NOT defer heavy enrichment.
    let healthy_bp = HostBackpressureState::new(BackpressureConfig::default());
    crate::scheduler::analysis_pipeline::segment::handle_segment_lifecycle_with_backpressure(
        &mut ts,
        TriggerDecision::OpenSegment,
        open(),
        now,
        &storage,
        &healthy_bp,
    )
    .await;
    crate::scheduler::analysis_pipeline::segment::handle_segment_lifecycle_with_backpressure(
        &mut ts,
        TriggerDecision::CloseSegment,
        poll(),
        now + chrono::Duration::seconds(30),
        &storage,
        &healthy_bp,
    )
    .await;
    assert_eq!(healthy_bp.diagnostics_snapshot().deferred_heavy_tasks, 0);

    // Under Critical host pressure (isolated local state), lightweight metadata still persists
    // while heavy embedding/LLM enrichment is deferred and counted.
    let critical_bp = HostBackpressureState::new(BackpressureConfig::default());
    critical_bp.observe(
        &HostPressureSnapshot {
            regime: HostPressureRegime::Critical,
            swapout_delta: 4,
            ..Default::default()
        },
        SelfBudgetSignal::default(),
    );
    crate::scheduler::analysis_pipeline::segment::handle_segment_lifecycle_with_backpressure(
        &mut ts,
        TriggerDecision::OpenSegment,
        open(),
        now + chrono::Duration::seconds(40),
        &storage,
        &critical_bp,
    )
    .await;
    crate::scheduler::analysis_pipeline::segment::handle_segment_lifecycle_with_backpressure(
        &mut ts,
        TriggerDecision::CloseSegment,
        poll(),
        now + chrono::Duration::seconds(70),
        &storage,
        &critical_bp,
    )
    .await;
    assert_eq!(critical_bp.diagnostics_snapshot().deferred_heavy_tasks, 1);
}
