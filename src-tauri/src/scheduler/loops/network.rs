// OOS-TBD: ADR-013 file split — crossed 900 LOC with the #7946 re-prime
// helper + its tests; split candidates: sync/heartbeat loop separation.
use std::sync::Arc;
use std::time::Duration;
use tracing::{debug, info, warn};

use super::super::egress_policy::PlatformEgressPolicy;
use super::super::Scheduler;
// Only referenced by the #[cfg(test)] helper/ctors below (SchedulerRequiredDeps
// is a test-construction payload type, never touched by the loop-spawning code
// in this file's non-test scope) — gate the import to avoid an unused-import
// error in non-test builds.
#[cfg(test)]
use super::super::SchedulerRequiredDeps;

pub(super) mod recovery;
use recovery::{reprime_pending_uploads, retire_blocked_uploads};

/// Fixed, code-defined upload-channel authority label for the batch-upload
/// metrics (E20-43 #4835). Cardinality = 1 and contains NO user-identifying
/// data; it names the upload channel, never a user/host derived from input.
const BATCH_UPLOAD_AUTHORITY: &str = "batch-sink";

impl Scheduler {
    #[tracing::instrument(skip_all)]
    pub(in crate::scheduler) fn spawn_sync_loop(
        &self,
        sync_interval: Duration,
        egress_policy: Arc<PlatformEgressPolicy>,
        mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        let uploader4 = self.batch_sink.clone();
        let storage4 = self.storage.clone();
        let sqlite4 = self.sqlite_storage.clone();
        let frame_storage4 = self.frame_storage.clone();
        let egress4 = egress_policy;
        // #8050: a successful batch upload definitively proves the server is
        // reachable, so it is a valid POSITIVE confirmation for the server-health
        // flag. It is a secondary signal to the heartbeat: only successes are
        // recorded here. Upload failures are deliberately NOT written — a flush
        // error can be data/validation-specific (not a connectivity fault) and
        // would flap against the heartbeat, which owns the authoritative negative
        // signal.
        let server_health_flag = self.server_health_flag.clone();

        tokio::spawn(async move {
            let mut interval = super::intervals::coalescing_interval(sync_interval);

            loop {
                tokio::select! {
                    _ = interval.tick() => {
                        if let Some(ref sink) = uploader4 {
                            if egress4.is_enabled() {
                                // #7946, #13404: recover persisted unsent backlog on every
                                // enabled tick (including startup t=0) before flushing.
                                let (enqueued, retired) =
                                    reprime_pending_uploads(&storage4, &sqlite4, sink, &egress4)
                                        .await;
                                debug!(enqueued, retired, "upload spool recovery check completed");
                                match sink.flush().await {
                                    Ok(sent_ids) => {
                                        if !sent_ids.is_empty() {
                                            let count = sent_ids.len();
                                            debug!("batch: {count}items sent");
                                            if let Some(ref flag) = server_health_flag {
                                                flag.store(
                                                    true,
                                                    std::sync::atomic::Ordering::Relaxed,
                                                );
                                            }
                                            crate::telemetry::metrics::record_batch_upload_success(
                                                BATCH_UPLOAD_AUTHORITY,
                                            );
                                            if let Err(e) = storage4.mark_as_sent(&sent_ids).await {
                                                warn!(err.code = %e.code(), "mark sent failure: {e}");
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        crate::telemetry::metrics::record_batch_upload_failure(
                                            BATCH_UPLOAD_AUTHORITY,
                                        );
                                        warn!(err.code = %e.code(), "batch failure: {e}");
                                    }
                                }
                            }
                            retire_blocked_uploads(&storage4, &sqlite4, sink, &egress4, "sync").await;
                        }

                        // Log events dropped during this flush cycle
                        if let Some(ref sink) = uploader4 {
                            let dropped = sink.take_dropped_since_last();
                            if dropped > 0 {
                                warn!(count = dropped, "events dropped during flush cycle");
                            }
                        }

                        if let Err(e) = storage4.enforce_retention().await {
                            warn!(err.code = %e.code(), "event policy failure: {e}");
                        }

                        if let Some(ref fs) = frame_storage4 {
                            if let Err(e) = fs.enforce_retention().await {
                                warn!(err.code = %e.code(), "frame policy failure: {e}");
                            }
                            if let Err(e) = fs.enforce_storage_limit().await {
                                warn!(err.code = %e.code(), "frame failure: {e}");
                            }
                        }
                    }
                    _ = shutdown_rx.changed() => {
                        // Flush remaining events before shutdown, continuing past
                        // blocked-only batches so trailing items also drain.
                        if let Some(ref sink) = uploader4 {
                            if egress4.is_enabled() {
                                loop {
                                    match sink.flush().await {
                                        Ok(sent_ids) => {
                                            let blocked = retire_blocked_uploads(
                                                &storage4, &sqlite4, sink, &egress4, "shutdown",
                                            ).await;
                                            if !sent_ids.is_empty() {
                                                info!("shutdown flush: {} events sent", sent_ids.len());
                                                if let Err(e) = storage4.mark_as_sent(&sent_ids).await {
                                                    warn!(err.code = %e.code(), "shutdown mark sent failure: {e}");
                                                }
                                            }
                                            if sent_ids.is_empty() && blocked == 0 {
                                                break;
                                            }
                                        }
                                        Err(e) => {
                                            retire_blocked_uploads(
                                                &storage4, &sqlite4, sink, &egress4, "shutdown",
                                            ).await;
                                            warn!(err.code = %e.code(), "shutdown flush failed: {e}");
                                            break;
                                        }
                                    }
                                }
                            } else {
                                retire_blocked_uploads(
                                    &storage4, &sqlite4, sink, &egress4, "shutdown",
                                ).await;
                            }
                        }
                        info!("ended");
                        break;
                    }
                }
            }
        })
    }

    #[tracing::instrument(skip_all)]
    pub(in crate::scheduler) fn spawn_heartbeat_loop(
        &self,
        heartbeat_interval: Duration,
        session_id: String,
        egress_policy: Arc<PlatformEgressPolicy>,
        mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        let api = self.api_client.clone();
        let sid = session_id;
        // #8050: the heartbeat is the authoritative "server reachable" signal —
        // a dedicated periodic liveness RPC that runs every interval independent
        // of whether there is user data to upload, so its success/failure is the
        // most direct and consistent proxy for server connectivity. Store the
        // outcome so the health-check loop can surface it in the tray.
        let server_health_flag = self.server_health_flag.clone();

        tokio::spawn(async move {
            let api = match api {
                Some(a) => a,
                None => {
                    let _ = shutdown_rx.changed().await;
                    return;
                }
            };

            let mut interval = super::intervals::coalescing_interval(heartbeat_interval);

            loop {
                tokio::select! {
                    _ = interval.tick() => {
                        if egress_policy.is_enabled() {
                            // E20-43 #4835: NON-PII liveness signal. `record_*` is a
                            // no-op when the telemetry feature is off and a noop-meter
                            // drop when telemetry.enabled is false at runtime, so this
                            // is safe after the egress consent gate passes.
                            crate::telemetry::metrics::record_heartbeat();
                            crate::telemetry::metrics::record_loop_iteration("heartbeat");
                            let outcome = api.send_heartbeat(&sid).await;
                            if let Some(ref flag) = server_health_flag {
                                // #8050: authoritative server-connectivity write —
                                // `true` on a reachable server, `false` on a failed
                                // heartbeat (both directions).
                                flag.store(outcome.is_ok(), std::sync::atomic::Ordering::Relaxed);
                            }
                            if let Err(e) = outcome {
                                warn!(err.code = %e.code(), "heartbeat failure: {e}");
                            }
                        }
                    }
                    _ = shutdown_rx.changed() => {
                        info!("heartbeat ended");
                        break;
                    }
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scheduler::SchedulerConfig;
    use async_trait::async_trait;
    use chrono::Utc;
    use chrono::{Datelike, Duration as ChronoDuration};
    use maekon_core::config::{
        ExternalDataPolicy, TrackingScheduleConfig, TrackingWindow, Weekday,
    };
    use maekon_core::config_manager::ConfigManager;
    use maekon_core::consent::{ConsentManager, ConsentPermissions};
    use maekon_core::error::CoreError;
    use maekon_core::error_codes::InternalCode;
    use maekon_core::models::context::{ProcessInfo, UserContext, WindowInfo};
    use maekon_core::models::event::{Event, EventBatch, ProcessDetail};
    use maekon_core::models::frame::ProcessedFrame;
    use maekon_core::models::suggestion::SuggestionFeedback;
    use maekon_core::models::system::SystemMetrics;
    use maekon_core::models::tiered_memory::{Regime, RegimeFeatures, RegimeStatus, TriggerParams};
    use maekon_core::ports::api_client::{ApiClient, SessionCreateResponse};
    use maekon_core::ports::batch_sink::BatchSink;
    use maekon_core::ports::monitor::{ActivityMonitor, ProcessMonitor, SystemMonitor};
    use maekon_core::ports::regime_storage::RegimeStoragePort;
    use maekon_core::ports::scheduler_storage::SchedulerStorage;
    use maekon_core::ports::vision::{CaptureRequest, CaptureTrigger, FrameProcessor};
    use maekon_storage::sqlite::SqliteStorage;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::watch;

    fn unused_port_error(port: &str) -> CoreError {
        CoreError::Internal {
            code: InternalCode::Generic,
            message: format!("{port} test double should not be called"),
        }
    }

    struct NoopSystemMonitor;

    #[async_trait]
    impl SystemMonitor for NoopSystemMonitor {
        async fn collect_metrics(&self) -> Result<SystemMetrics, CoreError> {
            Err(unused_port_error("system monitor"))
        }
    }

    struct NoopActivityMonitor;

    #[async_trait]
    impl ActivityMonitor for NoopActivityMonitor {
        async fn collect_context(&self) -> Result<UserContext, CoreError> {
            Err(unused_port_error("activity monitor"))
        }
    }

    struct NoopProcessMonitor;

    #[async_trait]
    impl ProcessMonitor for NoopProcessMonitor {
        async fn get_active_window(&self) -> Result<Option<WindowInfo>, CoreError> {
            Ok(None)
        }

        async fn get_top_processes(&self, _limit: usize) -> Result<Vec<ProcessInfo>, CoreError> {
            Ok(Vec::new())
        }

        async fn get_detailed_processes(
            &self,
            _foreground_pid: Option<u32>,
            _top_n: usize,
        ) -> Result<Vec<ProcessDetail>, CoreError> {
            Ok(Vec::new())
        }
    }

    struct NoopCaptureTrigger;

    impl CaptureTrigger for NoopCaptureTrigger {
        fn should_capture(
            &self,
            _event: &maekon_core::models::event::ContextEvent,
        ) -> Option<CaptureRequest> {
            None
        }
    }

    struct NoopFrameProcessor;

    #[async_trait]
    impl FrameProcessor for NoopFrameProcessor {
        async fn capture_and_process(
            &self,
            _capture_request: &CaptureRequest,
        ) -> Result<ProcessedFrame, CoreError> {
            Err(unused_port_error("frame processor"))
        }
    }

    #[derive(Default)]
    struct CountingApiClient {
        heartbeats: AtomicUsize,
        /// #8050: when set, `send_heartbeat` returns `Err` so the server-health
        /// write path can be exercised in both directions. Defaults to `false`
        /// (Ok), keeping every existing test unchanged.
        fail_heartbeat: std::sync::atomic::AtomicBool,
    }

    #[derive(Default)]
    struct CountingBatchSink {
        flushes: AtomicUsize,
    }

    #[async_trait]
    impl BatchSink for CountingBatchSink {
        fn enqueue(&self, _item: maekon_core::ports::batch_sink::QueuedUpload) {}

        fn enqueue_many(&self, _items: Vec<maekon_core::ports::batch_sink::QueuedUpload>) {}

        async fn flush(&self) -> Result<Vec<String>, CoreError> {
            self.flushes.fetch_add(1, Ordering::SeqCst);
            Ok(vec!["counting-sink-evt".to_string()])
        }

        fn take_blocked_since_last(&self) -> Vec<String> {
            Vec::new()
        }
    }

    #[async_trait]
    impl ApiClient for CountingApiClient {
        async fn create_session(
            &self,
            _client_id: &str,
        ) -> Result<SessionCreateResponse, CoreError> {
            Err(unused_port_error("create_session"))
        }

        async fn end_session(&self, _session_id: &str) -> Result<(), CoreError> {
            Err(unused_port_error("end_session"))
        }

        async fn upload_batch(&self, _batch: &EventBatch) -> Result<(), CoreError> {
            Err(unused_port_error("upload_batch"))
        }

        async fn send_feedback(&self, _feedback: &SuggestionFeedback) -> Result<(), CoreError> {
            Err(unused_port_error("send_feedback"))
        }

        async fn send_heartbeat(&self, _session_id: &str) -> Result<(), CoreError> {
            self.heartbeats.fetch_add(1, Ordering::SeqCst);
            if self.fail_heartbeat.load(Ordering::SeqCst) {
                return Err(CoreError::Internal {
                    code: InternalCode::Generic,
                    message: "heartbeat: injected failure".to_string(),
                });
            }
            Ok(())
        }
    }

    /// #7737 C1 PR-2: shared literal-construction helper for the 3 test ctors
    /// below that build `Scheduler` directly — every `SchedulerRequiredDeps`
    /// field is non-Option (no `Default`/`..` escape on that struct, by
    /// design), so each needs all 8 fields filled with a cheap-but-real
    /// value. Storage-derived ports reuse the SAME in-memory `SqliteStorage`
    /// Arc (Port Instance Sharing, mirrors the production wiring in
    /// `agent_runtime/mod.rs`); `notification_manager`/`focus_analyzer`/
    /// `belief_revision` get manual stub notifiers/providers (project
    /// convention: no mockall). Mirrors `maekon-web`'s own
    /// `full_required_deps` test helper (#7738 D-2).
    fn minimal_required_deps(storage: &Arc<SqliteStorage>) -> SchedulerRequiredDeps {
        use maekon_core::models::suggestion::Suggestion;
        use maekon_core::ports::calibration_store::CalibrationReader;
        use maekon_core::ports::focus_storage::FocusStorage;
        use maekon_core::ports::frame_storage::FrameStoragePort;
        use maekon_core::ports::memory_graph_port::MemoryGraphPort;
        use maekon_core::ports::notifier::DesktopNotifier;
        use std::path::{Path, PathBuf};

        struct NoopNotifier;
        #[async_trait]
        impl DesktopNotifier for NoopNotifier {
            async fn show_suggestion(&self, _suggestion: &Suggestion) -> Result<(), CoreError> {
                Ok(())
            }

            async fn show_notification(&self, _title: &str, _body: &str) -> Result<(), CoreError> {
                Ok(())
            }

            async fn show_error(&self, _message: &str) -> Result<(), CoreError> {
                Ok(())
            }
        }

        struct NoopFrameStorage;
        #[async_trait]
        impl FrameStoragePort for NoopFrameStorage {
            async fn save_frame(
                &self,
                _timestamp: chrono::DateTime<Utc>,
                _data: &[u8],
            ) -> Result<PathBuf, CoreError> {
                Err(unused_port_error("frame storage"))
            }

            async fn save_frames_batch(
                &self,
                _frames: Vec<(chrono::DateTime<Utc>, Vec<u8>)>,
            ) -> Vec<Result<PathBuf, CoreError>> {
                Vec::new()
            }

            async fn load_frame(&self, _relative_path: &Path) -> Result<Vec<u8>, CoreError> {
                Err(unused_port_error("frame storage"))
            }

            async fn load_latest_frame(&self) -> Result<Option<(Vec<u8>, String)>, CoreError> {
                Ok(None)
            }

            async fn enforce_retention(&self) -> Result<usize, CoreError> {
                Ok(0)
            }

            async fn enforce_storage_limit(&self) -> Result<usize, CoreError> {
                Ok(0)
            }

            async fn delete_all_frames(&self) -> Result<usize, CoreError> {
                Ok(0)
            }
        }

        let notifier: Arc<dyn DesktopNotifier> = Arc::new(NoopNotifier);
        let notification_manager = Arc::new(crate::notification_manager::NotificationManager::new(
            maekon_core::config::NotificationConfig::default(),
            notifier.clone(),
        ));
        let focus_analyzer = Arc::new(
            maekon_analysis::focus_analyzer::FocusAnalyzer::with_defaults(
                storage.clone() as Arc<dyn FocusStorage>,
                notifier,
            ),
        );
        // #7737: intentionally leaked test-only tempdir (`.keep()`, not the
        // default drop-deletes `TempDir` guard) — `ConfigManager` caches its
        // config in memory after construction (only `update_with` touches
        // disk again), but nothing in this test module calls that, so the
        // leak is a no-op in practice; keeping the backing file alive avoids
        // any risk of a stray re-read racing the guard's drop.
        let config_dir = tempfile::tempdir().expect("tempdir").keep();
        let config_manager =
            ConfigManager::with_path(config_dir.join("config.json")).expect("ConfigManager");
        let belief_pii_filter: maekon_analysis::BeliefPiiFilter =
            Arc::new(|text: &str| text.to_string());
        let belief_revision = Arc::new(maekon_analysis::BeliefRevision::new(
            Arc::new(maekon_analysis::NoOpAnalysisProvider),
            storage.clone() as Arc<dyn MemoryGraphPort>,
            belief_pii_filter,
            0.9,
            false,
        ));

        SchedulerRequiredDeps {
            frame_storage: Arc::new(NoopFrameStorage),
            notification_manager,
            focus_analyzer,
            // ADR-033: same shared SqliteStorage Arc (stateless writer).
            memory_vault_writer: crate::vault_wiring::build_vault_writer(
                storage.clone(),
                None,
                config_manager.clone(),
            ),
            config_manager,
            memory_graph: storage.clone() as Arc<dyn MemoryGraphPort>,
            calibration_reader: storage.clone() as Arc<dyn CalibrationReader>,
            belief_revision,
            regime_storage: Arc::new(
                maekon_storage::regime_manager_state_store::SqliteRegimeManagerStateStore::new(
                    storage.connection_arc(),
                ),
            ) as Arc<dyn RegimeStoragePort>,
        }
    }

    #[test]
    fn with_required_deps_populates_all_nine_fields_and_shares_arcs() {
        // #7737 C1 PR-2: standalone regression coverage for
        // `with_required_deps` in isolation (the 3 ctors above/below also
        // exercise it, but only implicitly through their own loop-behavior
        // assertions). Mirrors #7738 D-2's
        // `memory_graph_binding_is_applied_to_core_state` — the SAME Arc
        // (not a copy) must land on the Scheduler (Port Instance Sharing).
        let storage = Arc::new(SqliteStorage::open_in_memory(30).expect("in-memory sqlite"));
        let deps = minimal_required_deps(&storage);
        let expected_memory_graph = deps.memory_graph.clone();
        let expected_regime_storage = deps.regime_storage.clone();
        let scheduler = Scheduler::new(
            SchedulerConfig::default(),
            Arc::new(NoopSystemMonitor),
            Arc::new(NoopActivityMonitor),
            Arc::new(NoopProcessMonitor),
            Arc::new(NoopCaptureTrigger),
            Arc::new(NoopFrameProcessor),
            storage.clone(),
            storage,
            None,
            None,
        )
        .with_required_deps(deps);

        assert!(scheduler.frame_storage.is_some());
        assert!(scheduler.notification_manager.is_some());
        assert!(scheduler.focus_analyzer.is_some());
        assert!(scheduler.config_manager.is_some());
        assert!(scheduler.belief_revision.is_some());
        assert!(scheduler.calibration_reader.is_some());
        // ADR-033: the vault writer must land on the Scheduler field the
        // aggregation loop clones (a mis-wired dep would silently disable
        // every mirror cycle).
        assert!(scheduler.memory_vault_writer.is_some());
        let applied_memory_graph = scheduler
            .memory_graph
            .expect("memory_graph must be Some after with_required_deps");
        assert!(
            Arc::ptr_eq(&applied_memory_graph, &expected_memory_graph),
            "with_required_deps must transfer the SAME memory_graph Arc, not a copy"
        );
        let applied_regime_storage = scheduler
            .regime_storage
            .expect("regime_storage must be Some after with_required_deps");
        assert!(
            Arc::ptr_eq(&applied_regime_storage, &expected_regime_storage),
            "with_required_deps must transfer the SAME regime_storage Arc, not a copy"
        );
    }

    fn scheduler_with_api(api_client: Arc<CountingApiClient>) -> Scheduler {
        let storage = Arc::new(SqliteStorage::open_in_memory(30).expect("in-memory sqlite"));
        let deps = minimal_required_deps(&storage);
        Scheduler::new(
            SchedulerConfig::default(),
            Arc::new(NoopSystemMonitor),
            Arc::new(NoopActivityMonitor),
            Arc::new(NoopProcessMonitor),
            Arc::new(NoopCaptureTrigger),
            Arc::new(NoopFrameProcessor),
            storage.clone(),
            storage,
            None,
            Some(api_client),
        )
        .with_required_deps(deps)
    }

    fn scheduler_with_batch_sink(batch_sink: Arc<CountingBatchSink>) -> Scheduler {
        let storage = Arc::new(SqliteStorage::open_in_memory(30).expect("in-memory sqlite"));
        let deps = minimal_required_deps(&storage);
        Scheduler::new(
            SchedulerConfig::default(),
            Arc::new(NoopSystemMonitor),
            Arc::new(NoopActivityMonitor),
            Arc::new(NoopProcessMonitor),
            Arc::new(NoopCaptureTrigger),
            Arc::new(NoopFrameProcessor),
            storage.clone(),
            storage,
            Some(batch_sink),
            None,
        )
        .with_required_deps(deps)
    }

    mod clock;
    mod live_policy;
    mod recovery;

    // ── #7574 regression: regime checkpoint sub-tick timer ─────────────────
    //
    // `spawn_aggregation_loop` lives in `system.rs`, but it is
    // `pub(in crate::scheduler)` and this module already carries the full
    // Noop-port scaffold + `SchedulerConfig`/`Scheduler` test wiring, so the
    // regression test is co-located here rather than duplicating that
    // scaffold in `system.rs`.

    /// Manual mock (project convention: no mockall) counting `save_all` calls
    /// so the test can observe checkpoint cadence without inspecting SQLite.
    #[derive(Default)]
    struct CountingRegimeStorage {
        save_all_calls: AtomicUsize,
    }

    #[async_trait]
    impl RegimeStoragePort for CountingRegimeStorage {
        async fn load_all(&self) -> Result<Vec<Regime>, CoreError> {
            Ok(Vec::new())
        }

        async fn save_all(&self, _regimes: &[Regime]) -> Result<(), CoreError> {
            self.save_all_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    fn test_regime() -> Regime {
        Regime {
            regime_id: "regime-test".to_string(),
            name: None,
            auto_label: "test".to_string(),
            centroid: RegimeFeatures::default(),
            optimal_params: TriggerParams::default(),
            sample_count: 1,
            first_seen: Utc::now(),
            last_seen: Utc::now(),
            status: RegimeStatus::Active,
        }
    }

    /// Waits for `counter` under a paused clock and full-workspace load. The
    /// spawned aggregation loop performs real-OS-thread `spawn_blocking`
    /// maintenance on its first tick, so a fixed number of immediate hand-offs
    /// can finish before maintenance on a slower Windows runner. A five-second
    /// real-time deadline bounds the wait while absorbing runner speed variance.
    async fn wait_for_count(counter: &AtomicUsize, expected: usize) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if counter.load(Ordering::SeqCst) >= expected {
                return;
            }
            // Re-drive the time driver so an already-due interval tick fires.
            tokio::time::advance(Duration::from_millis(1)).await;
            // Yield the runtime core so in-flight maintenance can complete and
            // the spawned loop can return to its `select!`.
            let _ = tokio::task::spawn_blocking(|| {
                std::thread::sleep(Duration::from_millis(10));
            })
            .await;
        }
        panic!("counter did not reach {expected} within the observation deadline");
    }

    fn scheduler_with_regime_checkpoint(
        aggregation_interval: Duration,
        regime_storage: Arc<CountingRegimeStorage>,
        regime_manager_arc: Arc<parking_lot::Mutex<maekon_analysis::RegimeManager>>,
    ) -> Scheduler {
        let storage = Arc::new(SqliteStorage::open_in_memory(30).expect("in-memory sqlite"));
        let mut deps = minimal_required_deps(&storage);
        // Override the stub regime_storage with the counting mock this test
        // asserts against.
        deps.regime_storage = regime_storage as Arc<dyn RegimeStoragePort>;
        Scheduler::new(
            SchedulerConfig {
                aggregation_interval,
                ..Default::default()
            },
            Arc::new(NoopSystemMonitor),
            Arc::new(NoopActivityMonitor),
            Arc::new(NoopProcessMonitor),
            Arc::new(NoopCaptureTrigger),
            Arc::new(NoopFrameProcessor),
            storage.clone(),
            storage,
            None,
            None,
        )
        .with_required_deps(deps)
        .with_regime_manager_arc(regime_manager_arc)
    }

    /// #7574: before the fix, the regime crash-durability checkpoint only ran
    /// nested inside the `interval.tick()` (aggregation) branch of
    /// `spawn_aggregation_loop`, so the documented ">= 30 min" gate could only
    /// ever be (re-)evaluated once per `aggregation_interval` (default 60 min
    /// in production). This test uses a 2-hour `aggregation_interval` — far
    /// longer than the fixed 30-minute checkpoint cadence — and advances the
    /// paused clock by 31 minutes. A second `save_all` call in that window can
    /// only be explained by a checkpoint timer that is independent of
    /// `aggregation_interval`; before the fix, the count would still read 1
    /// here (the aggregation tick would not fire again for another ~89 min).
    #[tokio::test(start_paused = true)]
    async fn regime_checkpoint_fires_independent_of_long_aggregation_interval() {
        let regime_storage = Arc::new(CountingRegimeStorage::default());
        let mut regime_manager = maekon_analysis::RegimeManager::new(
            &maekon_core::config::TieredMemoryConfig::default(),
        );
        regime_manager.hydrate_from(vec![test_regime()]);
        let regime_manager_arc = Arc::new(parking_lot::Mutex::new(regime_manager));

        let aggregation_interval = Duration::from_secs(2 * 3600); // 2 hours
        let scheduler = scheduler_with_regime_checkpoint(
            aggregation_interval,
            regime_storage.clone(),
            regime_manager_arc,
        );
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let handle = scheduler.spawn_aggregation_loop(
            aggregation_interval,
            None,
            None,
            Some(maekon_core::models::ai_summary::AiSummaryFailureReason::PipelineDisabled),
            shutdown_rx,
        );

        wait_for_count(&regime_storage.save_all_calls, 1).await;
        assert_eq!(
            regime_storage.save_all_calls.load(Ordering::SeqCst),
            1,
            "the first tick (t=0) must checkpoint immediately (last=None → due now)"
        );

        // Past the 30-min checkpoint cadence, but well short of the 2-hour
        // aggregation interval.
        tokio::time::advance(Duration::from_secs(31 * 60)).await;
        wait_for_count(&regime_storage.save_all_calls, 2).await;
        assert_eq!(
            regime_storage.save_all_calls.load(Ordering::SeqCst),
            2,
            "checkpoint must fire again on its own ~30-min timer even though \
             the 2-hour aggregation interval has not elapsed"
        );

        handle.abort();
    }

    // ── #7946: startup re-prime ─────────────────────────────────────────

    use maekon_core::ports::storage::StorageService;

    struct RecordingSink {
        items: parking_lot::Mutex<Vec<maekon_core::ports::batch_sink::QueuedUpload>>,
    }

    #[async_trait]
    impl BatchSink for RecordingSink {
        fn enqueue(&self, item: maekon_core::ports::batch_sink::QueuedUpload) {
            self.items.lock().push(item);
        }

        fn enqueue_many(&self, items: Vec<maekon_core::ports::batch_sink::QueuedUpload>) {
            self.items.lock().extend(items);
        }

        async fn flush(&self) -> Result<Vec<String>, CoreError> {
            Ok(Vec::new())
        }

        fn take_blocked_since_last(&self) -> Vec<String> {
            Vec::new()
        }
    }

    fn reprime_egress_policy(
        dir: &tempfile::TempDir,
        auto_exclude_sensitive: bool,
    ) -> crate::scheduler::egress_policy::PlatformEgressPolicy {
        let cm = Arc::new(ConsentManager::new(dir.path().join("consent.json")));
        cm.grant_consent(
            ConsentPermissions {
                telemetry: true,
                ..Default::default()
            },
            30,
        )
        .expect("grant_consent");
        let mut config = SchedulerConfig {
            upload_enabled: true,
            ..Default::default()
        };
        config.privacy_config.auto_exclude_sensitive = auto_exclude_sensitive;
        crate::scheduler::egress_policy::PlatformEgressPolicy::new(&config)
            .with_consent_manager(Some(cm))
    }

    /// Pending (persisted, unsent) uploadable events with bound provenance are
    /// re-primed into the sink with the ORIGINAL storage ids, and stay pending
    /// until a flush actually confirms them (re-prime itself never marks sent).
    #[tokio::test]
    async fn reprime_enqueues_pending_events_with_storage_ids() {
        let dir = tempfile::tempdir().expect("tempdir");
        let storage = Arc::new(SqliteStorage::open_in_memory(30).expect("in-memory sqlite"));
        let egress = reprime_egress_policy(&dir, true);
        let event = Event::Context(maekon_core::models::event::ContextEvent {
            app_name: "reprime-app".to_string(),
            window_title: "Reprime".to_string(),
            prev_app_name: None,
            timestamp: Utc::now(),
            ..Default::default()
        });
        let expected_id = maekon_storage::sqlite::storage_event_id(&event);
        let evidence = egress.capture_title_evidence(None, Some("Reprime"), "Reprime");
        let proof = egress
            .bind_source_title(&expected_id, &event, evidence.as_ref())
            .expect("bound provenance");
        assert!(StorageService::save_event_with_upload_provenance(
            storage.as_ref(),
            &event,
            Some(&proof),
        )
        .await
        .expect("save_event_with_upload_provenance"));

        let sink = Arc::new(RecordingSink {
            items: parking_lot::Mutex::new(Vec::new()),
        });

        let storage_dyn: Arc<dyn StorageService> = storage.clone();
        let sqlite_dyn: Arc<dyn SchedulerStorage> = storage.clone();
        let sink_dyn: Arc<dyn BatchSink> = sink.clone();
        let (enqueued, retired) =
            super::reprime_pending_uploads(&storage_dyn, &sqlite_dyn, &sink_dyn, &egress).await;

        assert_eq!((enqueued, retired), (1, 0));
        {
            let items = sink.items.lock();
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].storage_id, expected_id);
            assert!(items[0]
                .provenance
                .as_ref()
                .expect("re-primed item keeps bound provenance")
                .is_bound_to(&items[0].storage_id, &items[0].event));
        }

        // Not yet marked sent — only a confirmed flush marks rows.
        let still_pending = storage.get_pending_events(10).await.expect("pending");
        assert_eq!(still_pending.len(), 1);
    }

    /// A legacy window key must survive restart and acknowledgement (#14530).
    #[tokio::test]
    async fn reprime_acknowledges_the_persisted_legacy_window_id() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("legacy.db");
        let bounds = maekon_core::models::context::WindowBounds {
            x: 0,
            y: 0,
            width: 1280,
            height: 800,
        };
        let layout = maekon_monitor::window_layout::WindowLayoutTracker::new()
            .update("Editor", "Synthetic", Some(bounds))
            .expect("first focus");
        let legacy = format!("win_{}_Focus", layout.timestamp.timestamp_millis());
        let event = Event::Window(layout);
        assert_ne!(legacy, maekon_storage::sqlite::storage_event_id(&event));
        {
            let db = SqliteStorage::open(&path, 30, None).unwrap();
            db.save_event(&event).await.unwrap();
        }
        let conn = rusqlite::Connection::open(&path).unwrap();
        assert_eq!(
            conn.execute("UPDATE events SET event_id = ?1", [&legacy])
                .unwrap(),
            1
        );
        drop(conn);

        let sqlite = Arc::new(SqliteStorage::open(&path, 30, None).unwrap());
        let storage: Arc<dyn StorageService> = sqlite.clone();
        let sqlite_dyn: Arc<dyn SchedulerStorage> = sqlite;
        let sink = Arc::new(RecordingSink {
            items: parking_lot::Mutex::new(Vec::new()),
        });
        let sink_dyn: Arc<dyn BatchSink> = sink.clone();
        let result = super::reprime_pending_uploads(
            &storage,
            &sqlite_dyn,
            &sink_dyn,
            &reprime_egress_policy(&dir, false),
        )
        .await;
        assert_eq!(result, (1, 0));
        let queued = sink.items.lock()[0].storage_id.clone();
        assert_eq!(queued, legacy);
        assert!(sink.items.lock()[0].provenance.is_none());
        storage.mark_as_sent(&[queued]).await.unwrap();
        assert!(storage.get_pending_events(10).await.unwrap().is_empty());
    }

    /// Events the egress policy blocks (clipboard is fail-closed) are RETIRED
    /// at re-prime — marked sent so they stop re-priming forever — and never
    /// reach the sink.
    #[tokio::test]
    async fn reprime_retires_policy_blocked_events() {
        let dir = tempfile::tempdir().expect("tempdir");
        let storage = Arc::new(SqliteStorage::open_in_memory(30).expect("in-memory sqlite"));
        let event = Event::Clipboard(maekon_core::models::event::ClipboardEvent {
            timestamp: Utc::now(),
            content_type: maekon_core::models::event::ClipboardContentType::Text,
            char_count: 42,
            preview: None,
        });
        StorageService::save_event(storage.as_ref(), &event)
            .await
            .expect("save_event");

        let sink = Arc::new(RecordingSink {
            items: parking_lot::Mutex::new(Vec::new()),
        });
        let egress = reprime_egress_policy(&dir, true);

        let storage_dyn: Arc<dyn StorageService> = storage.clone();
        let sqlite_dyn: Arc<dyn SchedulerStorage> = storage.clone();
        let sink_dyn: Arc<dyn BatchSink> = sink.clone();
        let (enqueued, retired) =
            super::reprime_pending_uploads(&storage_dyn, &sqlite_dyn, &sink_dyn, &egress).await;

        assert_eq!((enqueued, retired), (0, 1));
        assert_eq!(sink.items.lock().len(), 0);

        // Retired: no longer pending, so it will not re-prime next start.
        let still_pending = storage.get_pending_events(10).await.expect("pending");
        assert_eq!(still_pending.len(), 0);
    }

    pub(super) struct FixedProcessMonitor {
        pub(super) process_name: String,
        pub(super) sampled: Option<Arc<tokio::sync::Notify>>,
    }

    #[async_trait]
    impl ProcessMonitor for FixedProcessMonitor {
        async fn get_active_window(&self) -> Result<Option<WindowInfo>, CoreError> {
            Ok(None)
        }
        async fn get_top_processes(&self, _limit: usize) -> Result<Vec<ProcessInfo>, CoreError> {
            Ok(Vec::new())
        }
        async fn get_detailed_processes(
            &self,
            _fg: Option<u32>,
            _n: usize,
        ) -> Result<Vec<ProcessDetail>, CoreError> {
            if let Some(ref notify) = self.sampled {
                notify.notify_one();
            }
            Ok(vec![ProcessDetail {
                name: self.process_name.clone(),
                pid: 101,
                cpu_percent: 1.0,
                memory_mb: 32.0,
                window_count: 1,
                is_foreground: true,
                running_secs: 10,
                executable_path: None,
            }])
        }
    }

    #[tokio::test]
    async fn events_producer_duplicate_erasure_and_storage_error_create_no_queue_work() {
        use maekon_monitor::input_activity::InputActivityCollector;

        #[derive(Clone, Copy)]
        enum Mode {
            Duplicate,
            Erasing,
            StorageError,
        }
        for mode in [Mode::Duplicate, Mode::Erasing, Mode::StorageError] {
            let dir = tempfile::tempdir().expect("tempdir");
            let cm = ConfigManager::with_path(dir.path().join("config.json")).expect("cfg");
            cm.update_with(|cfg| {
                cfg.vision.capture_enabled = true;
                cfg.schedule.active_hours_enabled = false;
                cfg.schedule.pause_on_battery_saver = false;
                cfg.monitor.upload_enabled = true;
                cfg.tracking_schedule.enabled = false;
                cfg.privacy.auto_exclude_sensitive = false;
                cfg.privacy.excluded_apps.clear();
                cfg.privacy.excluded_title_patterns.clear();
                Ok(())
            })
            .expect("update cfg");
            let consent = Arc::new(ConsentManager::new(dir.path().join("consent.json")));
            consent
                .grant_consent(
                    ConsentPermissions {
                        screen_capture: true,
                        process_monitoring: true,
                        telemetry: true,
                        ..Default::default()
                    },
                    30,
                )
                .expect("grant consent");
            let policy = Arc::new(
                PlatformEgressPolicy::new(&SchedulerConfig {
                    upload_enabled: true,
                    ..Default::default()
                })
                .with_config_manager(Some(cm.clone()))
                .with_consent_manager(Some(consent.clone())),
            );
            let sqlite = Arc::new(
                SqliteStorage::open(&dir.path().join("events_edge.db"), 30, None).expect("open db"),
            );
            match mode {
                Mode::Duplicate => sqlite
                    .connection_arc()
                    .write_lock()
                    .run((), |c| {
                        c.execute_batch(
                            "PRAGMA recursive_triggers=ON;
                            CREATE TEMP TABLE dup_seen(id TEXT PRIMARY KEY);
                            CREATE TEMP TRIGGER dup_proc BEFORE INSERT ON events
                            WHEN NEW.event_type='process_snapshot'
                            AND NOT EXISTS(SELECT 1 FROM dup_seen WHERE id=NEW.event_id)
                            BEGIN
                                INSERT INTO dup_seen VALUES(NEW.event_id);
                                INSERT INTO events(event_id,event_type,timestamp,data,upload_provenance)
                                VALUES(NEW.event_id,NEW.event_type,NEW.timestamp,NEW.data,NULL);
                            END;",
                        )
                    })
                    .expect("duplicate trigger"),
                Mode::Erasing => sqlite.erasing().store(true, Ordering::SeqCst),
                Mode::StorageError => sqlite
                    .connection_arc()
                    .write_lock()
                    .run((), |c| {
                        c.execute_batch(
                            "CREATE TEMP TRIGGER fail_proc BEFORE INSERT ON events
                            WHEN NEW.event_type='process_snapshot'
                            BEGIN SELECT RAISE(ABORT, 'injected process insert error'); END;",
                        )
                    })
                    .expect("error trigger"),
            }

            let sink = Arc::new(RecordingSink {
                items: parking_lot::Mutex::new(Vec::new()),
            });
            let sampled = Arc::new(tokio::sync::Notify::new());
            let mut deps = minimal_required_deps(&sqlite);
            deps.config_manager = cm;
            let scheduler = Scheduler::new(
                SchedulerConfig::default(),
                Arc::new(NoopSystemMonitor),
                Arc::new(NoopActivityMonitor),
                Arc::new(FixedProcessMonitor {
                    process_name: "EditorProc".into(),
                    sampled: Some(sampled.clone()),
                }),
                Arc::new(NoopCaptureTrigger),
                Arc::new(NoopFrameProcessor),
                sqlite.clone(),
                sqlite.clone(),
                Some(sink.clone()),
                None,
            )
            .with_required_deps(deps)
            .with_consent_manager(consent);

            let (tx, rx) = watch::channel(false);
            let handle = scheduler.spawn_event_snapshot_loop(
                Duration::from_secs(3600),
                Duration::from_secs(3600),
                policy,
                Arc::new(InputActivityCollector::new()),
                rx,
            );
            tokio::time::timeout(Duration::from_secs(2), sampled.notified())
                .await
                .expect("process tick must run");
            tokio::time::sleep(Duration::from_millis(50)).await;
            let _ = tx.send(true);
            handle.await.expect("events loop join");

            sqlite.erasing().store(false, Ordering::SeqCst);
            assert!(sink.items.lock().is_empty());
            assert_eq!(
                sqlite
                    .recent_egress(50)
                    .into_iter()
                    .filter(|r| r.disposition == "blocked")
                    .count(),
                0
            );
            if matches!(mode, Mode::Duplicate) {
                let rows = sqlite
                    .get_pending_events_with_upload_provenance(10)
                    .await
                    .expect("pending");
                assert_eq!(rows.len(), 1);
                assert!(rows[0].provenance.is_none());
            } else {
                let count: i64 = sqlite
                    .connection_arc()
                    .read_lock()
                    .run(|c| c.query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0)))
                    .expect("count");
                assert_eq!(count, 0);
            }
        }
    }
}
