//! Real `Scheduler` + file SQLite end-to-end tests for bounded same-process
//! backlog recovery when temporary egress gates reopen (#13404).

#![cfg(feature = "analysis")]

use super::super::recovery::{
    publish_persisted_upload, reprime_pending_uploads, retire_blocked_uploads,
};
use super::*;
use crate::focus_mode::FocusModeState;
use crate::scheduler::egress_policy::REDACTED_WINDOW_TITLE;
use crate::scheduler::shared_regime_state::SharedRegimeState;
use maekon_core::config::{AppConfig, PiiFilterLevel};
use maekon_core::error_codes::NetworkCode;
use maekon_core::models::context::WindowBounds;
use maekon_core::models::event::{ContextEvent, Event, EventBatch};
use maekon_core::ports::batch_sink::{BatchSink, QueuedUpload, UploadProvenance};
use maekon_core::ports::storage::StorageService;
use maekon_core::types::TimeWindow;
use maekon_monitor::input_activity::InputActivityCollector;
use maekon_network::batch_uploader::BatchUploader;
use maekon_storage::sqlite::storage_event_id;
use maekon_vision::privacy::sanitize_title_with_level;
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::atomic::AtomicBool;

fn update_cfg(cm: &ConfigManager, f: impl FnOnce(&mut AppConfig)) {
    cm.update_with(|cfg| {
        f(cfg);
        Ok(())
    })
    .expect("update config");
}

#[derive(Clone, Copy, Debug)]
enum TemporaryGate {
    UploadDisabled,
    ConsentDenied,
    ScheduleDeferred,
}

fn blocked_ledger_count(storage: &SqliteStorage) -> usize {
    storage
        .recent_egress(500)
        .into_iter()
        .filter(|row| row.disposition == "blocked")
        .count()
}

fn event_row_count(storage: &SqliteStorage) -> i64 {
    storage
        .connection_arc()
        .read_lock()
        .run::<_, i64, rusqlite::Error>(|c| {
            c.query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
        })
        .expect("count events")
}

type ReplyFn = Box<dyn FnOnce(&EventBatch) -> Result<(), CoreError> + Send>;

struct ScriptedApiClient {
    batches: Mutex<Vec<EventBatch>>,
    replies: Mutex<VecDeque<ReplyFn>>,
    heartbeats: AtomicUsize,
}

impl ScriptedApiClient {
    fn new(replies: Vec<ReplyFn>) -> Self {
        Self {
            batches: Mutex::new(Vec::new()),
            replies: Mutex::new(replies.into()),
            heartbeats: AtomicUsize::new(0),
        }
    }
    fn uploaded_events(&self) -> Vec<Event> {
        self.batches
            .lock()
            .iter()
            .flat_map(|b| b.events.iter().cloned())
            .collect()
    }
}

#[async_trait]
impl ApiClient for ScriptedApiClient {
    async fn create_session(&self, id: &str) -> Result<SessionCreateResponse, CoreError> {
        Ok(SessionCreateResponse {
            session_id: format!("sess_{id}"),
            user_id: "u".into(),
            client_id: id.into(),
            capabilities: Vec::new(),
        })
    }
    async fn end_session(&self, _id: &str) -> Result<(), CoreError> {
        Ok(())
    }
    async fn upload_batch(&self, batch: &EventBatch) -> Result<(), CoreError> {
        if let Some(reply) = self.replies.lock().pop_front() {
            return reply(batch);
        }
        self.batches.lock().push(batch.clone());
        Ok(())
    }
    async fn send_feedback(&self, _fb: &SuggestionFeedback) -> Result<(), CoreError> {
        Ok(())
    }
    async fn send_heartbeat(&self, _id: &str) -> Result<(), CoreError> {
        self.heartbeats.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

struct FixedWindowMonitor(&'static str, &'static str);

#[async_trait]
impl ActivityMonitor for FixedWindowMonitor {
    async fn collect_context(&self) -> Result<UserContext, CoreError> {
        Ok(UserContext {
            timestamp: Utc::now(),
            active_window: Some(WindowInfo {
                app_name: self.0.into(),
                title: self.1.into(),
                app_bundle_id: None,
                pid: 42,
                bounds: Some(WindowBounds {
                    x: 0,
                    y: 0,
                    width: 1280,
                    height: 800,
                }),
            }),
            processes: Vec::new(),
        })
    }
}

struct Harness {
    dir: tempfile::TempDir,
    cm: ConfigManager,
    consent: Arc<ConsentManager>,
    policy: Arc<PlatformEgressPolicy>,
    sqlite: Arc<SqliteStorage>,
    api: Arc<ScriptedApiClient>,
    uploader: Arc<BatchUploader>,
    health: Arc<AtomicBool>,
}

impl Harness {
    fn new(gate: TemporaryGate, db_name: &str, replies: Vec<ReplyFn>) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let cm = ConfigManager::with_path(dir.path().join("config.json")).expect("ConfigManager");
        let upload_enabled = !matches!(gate, TemporaryGate::UploadDisabled);
        let schedule_closed = matches!(gate, TemporaryGate::ScheduleDeferred);
        let telemetry_granted = !matches!(gate, TemporaryGate::ConsentDenied);
        update_cfg(&cm, |cfg| {
            cfg.vision.capture_enabled = true;
            cfg.schedule.active_hours_enabled = false;
            cfg.schedule.pause_on_battery_saver = false;
            cfg.monitor.upload_enabled = upload_enabled;
            cfg.tracking_schedule = TrackingScheduleConfig {
                enabled: schedule_closed,
                windows: if schedule_closed {
                    vec![TrackingWindow {
                        start: "09:00".into(),
                        end: "10:00".into(),
                        days_of_week: Vec::new(),
                        label: "closed schedule".into(),
                    }]
                } else {
                    Vec::new()
                },
                timezone: "Local".into(),
            };
            cfg.privacy.auto_exclude_sensitive = false;
            cfg.privacy.excluded_apps.clear();
            cfg.privacy.excluded_app_patterns.clear();
            cfg.privacy.excluded_title_patterns.clear();
            cfg.privacy.pii_filter_level = PiiFilterLevel::Basic;
            cfg.ai_provider.external_data_policy = ExternalDataPolicy::AllowFiltered;
        });
        let consent = Arc::new(ConsentManager::new(dir.path().join("consent.json")));
        consent
            .grant_consent(
                ConsentPermissions {
                    screen_capture: true,
                    window_title_collection: true,
                    process_monitoring: true,
                    input_activity: true,
                    telemetry: telemetry_granted,
                    ..Default::default()
                },
                30,
            )
            .expect("grant initial consent");
        let policy = Arc::new(
            PlatformEgressPolicy::new(&SchedulerConfig {
                upload_enabled,
                ..Default::default()
            })
            .with_config_manager(Some(cm.clone()))
            .with_consent_manager(Some(consent.clone())),
        );
        let sqlite = Arc::new(
            SqliteStorage::open(&dir.path().join(db_name), 30, None).expect("open file db"),
        );
        let api = Arc::new(ScriptedApiClient::new(replies));
        let uploader = Arc::new(
            BatchUploader::new(api.clone(), format!("sess_{db_name}"), 10, 0)
                .with_upload_policy(policy.clone()),
        );
        Self {
            dir,
            cm,
            consent,
            policy,
            sqlite,
            api,
            uploader,
            health: Arc::new(AtomicBool::new(false)),
        }
    }

    fn scheduler(
        &self,
        activity: Arc<dyn ActivityMonitor>,
        process: Arc<dyn ProcessMonitor>,
        with_api: bool,
    ) -> Scheduler {
        let mut deps = minimal_required_deps(&self.sqlite);
        deps.config_manager = self.cm.clone();
        Scheduler::new(
            SchedulerConfig::default(),
            Arc::new(NoopSystemMonitor),
            activity,
            process,
            Arc::new(NoopCaptureTrigger),
            Arc::new(NoopFrameProcessor),
            self.sqlite.clone(),
            self.sqlite.clone(),
            Some(self.uploader.clone()),
            with_api.then(|| self.api.clone() as Arc<dyn ApiClient>),
        )
        .with_required_deps(deps)
        .with_consent_manager(self.consent.clone())
        .with_health_flags(
            self.health.clone(),
            Arc::new(AtomicBool::new(true)),
            Arc::new(AtomicBool::new(true)),
        )
    }

    fn seed_known(
        &self,
        app: &str,
        raw_title: &str,
        offset_secs: i64,
    ) -> (Event, String, UploadProvenance) {
        let snap = self.cm.snapshot();
        let masked = sanitize_title_with_level(raw_title, snap.privacy.pii_filter_level);
        let event = ctx_evt(app, &masked, offset_secs);
        let id = storage_event_id(&event);
        let ev = self
            .policy
            .capture_title_evidence(Some(&snap.privacy), Some(raw_title), &masked);
        let proof = self
            .policy
            .bind_source_title(&id, &event, ev.as_ref())
            .expect("bound proof");
        (event, id, proof)
    }
}

fn ctx_evt(app: &str, title: &str, offset_secs: i64) -> Event {
    Event::Context(ContextEvent {
        app_name: app.into(),
        window_title: title.into(),
        prev_app_name: None,
        timestamp: Utc::now() + ChronoDuration::seconds(offset_secs),
        ..Default::default()
    })
}

fn reopen_gate(gate: TemporaryGate, cm: &ConfigManager, consent: &ConsentManager) {
    match gate {
        TemporaryGate::UploadDisabled => update_cfg(cm, |c| c.monitor.upload_enabled = true),
        TemporaryGate::ConsentDenied => consent
            .grant_consent(
                ConsentPermissions {
                    screen_capture: true,
                    window_title_collection: true,
                    process_monitoring: true,
                    input_activity: true,
                    telemetry: true,
                    ..Default::default()
                },
                30,
            )
            .expect("grant telemetry"),
        TemporaryGate::ScheduleDeferred => update_cfg(cm, |c| c.tracking_schedule.enabled = false),
    }
}

fn sent_state_by_id(storage: &SqliteStorage, event_id: &str) -> Option<i64> {
    storage
        .connection_arc()
        .read_lock()
        .run::<_, Option<i64>, rusqlite::Error>(|c| {
            let mut stmt = c.prepare("SELECT is_sent FROM events WHERE event_id = ?1")?;
            let mut rows = stmt.query([event_id])?;
            rows.next()?.map(|r| r.get(0)).transpose()
        })
        .expect("query is_sent")
}

async fn wait_empty_pending(sqlite: &SqliteStorage) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while !sqlite
            .get_pending_events(20)
            .await
            .expect("pending")
            .is_empty()
        {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("pending rows must settle within bounded ticks");
}

#[tokio::test]
async fn startup_disabled_gates_resume_persisted_backlog_in_same_scheduler() {
    for gate in [
        TemporaryGate::UploadDisabled,
        TemporaryGate::ConsentDenied,
        TemporaryGate::ScheduleDeferred,
    ] {
        let h = Harness::new(gate, "backlog.db", Vec::new());
        let (event, expected_id, proof) = h.seed_known("Editor", "Spec for user@example.com", 0);
        assert!(h
            .sqlite
            .save_event_with_upload_provenance(&event, Some(&proof))
            .await
            .expect("seed"));

        let sched = h.scheduler(
            Arc::new(NoopActivityMonitor),
            Arc::new(NoopProcessMonitor),
            false,
        );
        let (tx, rx) = watch::channel(false);
        let handle = sched.spawn_sync_loop(Duration::from_millis(20), h.policy.clone(), rx);

        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(h.api.uploaded_events().len(), 0);
        assert_eq!(sent_state_by_id(&h.sqlite, &expected_id), Some(0));

        reopen_gate(gate, &h.cm, &h.consent);
        wait_empty_pending(&h.sqlite).await;
        let _ = tx.send(true);
        handle.await.expect("sync join");

        assert_eq!(h.api.uploaded_events().len(), 1);
        assert_eq!(sent_state_by_id(&h.sqlite, &expected_id), Some(1));
        assert!(h.health.load(Ordering::Relaxed));
    }
}

#[tokio::test]
async fn producer_defer_persisted_events_resume_after_gate_reopens() {
    let h = Harness::new(TemporaryGate::UploadDisabled, "prod_defer.db", Vec::new());
    let input_collector = Arc::new(InputActivityCollector::new());
    input_collector.record_click();
    let sched = h.scheduler(
        Arc::new(FixedWindowMonitor("Editor", "Notes for dev@example.com")),
        Arc::new(FixedProcessMonitor {
            process_name: "Editor".into(),
            sampled: None,
        }),
        false,
    );
    let (mon_tx, mon_rx) = watch::channel(false);
    let (ev_tx, ev_rx) = watch::channel(false);
    let (sync_tx, sync_rx) = watch::channel(false);
    let sync_handle = sched.spawn_sync_loop(Duration::from_millis(20), h.policy.clone(), sync_rx);
    let mon_handle = sched.spawn_monitor_loop(
        Duration::from_secs(3600),
        u64::MAX,
        "sess_prod".into(),
        h.policy.clone(),
        Arc::new(InputActivityCollector::new()),
        None,
        Arc::new(SharedRegimeState::new()),
        Arc::new(FocusModeState::new()),
        mon_rx,
        None,
    );
    let ev_handle = sched.spawn_event_snapshot_loop(
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        h.policy.clone(),
        input_collector,
        ev_rx,
    );

    tokio::time::timeout(Duration::from_secs(3), async {
        while h
            .sqlite
            .get_pending_events_with_upload_provenance(20)
            .await
            .expect("pending")
            .len()
            < 4
        {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("producers must persist Window, Context, Process, and Input rows");
    let _ = mon_tx.send(true);
    let _ = ev_tx.send(true);
    mon_handle.await.expect("monitor join");
    ev_handle.await.expect("events join");
    assert_eq!(h.api.uploaded_events().len(), 0);
    assert_eq!(h.uploader.queue_size(), 0);

    update_cfg(&h.cm, |c| c.monitor.upload_enabled = true);
    wait_empty_pending(&h.sqlite).await;
    let _ = sync_tx.send(true);
    sync_handle.await.expect("sync join");
    assert_eq!(h.api.uploaded_events().len(), 4);
    assert!(h.health.load(Ordering::Relaxed));
}

#[tokio::test]
async fn overlapping_queued_retrying_producer_and_repeated_defer_allow_admit_no_duplicates() {
    let mut h = Harness::new(TemporaryGate::UploadDisabled, "dedup.db", Vec::new());
    let (e_q, id_q, p_q) = h.seed_known("Editor", "already-queued", 0);
    let (e_r, id_r, p_r) = h.seed_known("Editor", "retry-requeued", 1);
    let (e_db, id_db, p_db) = h.seed_known("Editor", "db-only-row", 2);
    for (evt, proof) in [(&e_q, &p_q), (&e_r, &p_r), (&e_db, &p_db)] {
        assert!(h
            .sqlite
            .save_event_with_upload_provenance(evt, Some(proof))
            .await
            .expect("seed"));
    }

    // Two transient failures (< breaker threshold 3) each re-defer immediately.
    let (cm1, cm2) = (h.cm.clone(), h.cm.clone());
    h.api = Arc::new(ScriptedApiClient::new(vec![
        Box::new(move |b| {
            assert_eq!(b.events.len(), 3);
            update_cfg(&cm1, |c| c.monitor.upload_enabled = false);
            Err(CoreError::Network {
                code: NetworkCode::Generic,
                message: "outage 1".into(),
            })
        }),
        Box::new(move |b| {
            assert_eq!(b.events.len(), 3);
            update_cfg(&cm2, |c| c.monitor.upload_enabled = false);
            Err(CoreError::Network {
                code: NetworkCode::Generic,
                message: "outage 2".into(),
            })
        }),
    ]));
    h.uploader = Arc::new(
        BatchUploader::new(h.api.clone(), "sess_overlap".into(), 10, 0)
            .with_upload_policy(h.policy.clone()),
    );
    for (id, evt, proof) in [(id_q.clone(), e_q, p_q), (id_r.clone(), e_r, p_r)] {
        h.uploader.enqueue(QueuedUpload {
            storage_id: id,
            event: evt,
            provenance: Some(proof),
        });
    }

    let sched = h.scheduler(
        Arc::new(NoopActivityMonitor),
        Arc::new(NoopProcessMonitor),
        false,
    );
    let (tx, rx) = watch::channel(false);
    let handle = sched.spawn_sync_loop(Duration::from_millis(20), h.policy.clone(), rx);

    for expected_fails in 1..=2 {
        update_cfg(&h.cm, |c| c.monitor.upload_enabled = true);
        tokio::time::timeout(Duration::from_secs(2), async {
            while h.uploader.failed_batches() < expected_fails {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("scripted transient failure must execute");
        assert_eq!(h.uploader.queue_size(), 3);
        assert!(!h.health.load(Ordering::Relaxed));
    }

    let (e_prod, id_prod, p_prod) = h.seed_known("Editor", "live-producer", 3);
    assert!(h
        .sqlite
        .save_event_with_upload_provenance(&e_prod, Some(&p_prod))
        .await
        .expect("save"));
    let s_dyn: Arc<dyn StorageService> = h.sqlite.clone();
    let q_dyn: Arc<dyn SchedulerStorage> = h.sqlite.clone();
    let k_dyn: Arc<dyn BatchSink> = h.uploader.clone();
    update_cfg(&h.cm, |c| c.monitor.upload_enabled = true);
    publish_persisted_upload(
        &s_dyn,
        &q_dyn,
        &k_dyn,
        &h.policy,
        id_prod.clone(),
        e_prod,
        Some(&p_prod),
    )
    .await;
    assert!(h.uploader.queue_size() <= 4);

    wait_empty_pending(&h.sqlite).await;
    let _ = tx.send(true);
    handle.await.expect("sync join");

    assert_eq!(h.api.uploaded_events().len(), 4);
    assert!(h.health.load(Ordering::Relaxed));
    for id in [&id_q, &id_r, &id_db, &id_prod] {
        assert_eq!(sent_state_by_id(&h.sqlite, id), Some(1));
    }
}

#[tokio::test]
async fn live_policy_changes_during_db_deferral_and_retry_never_launder_unknown() {
    let h = Harness::new(TemporaryGate::UploadDisabled, "policy.db", Vec::new());
    update_cfg(&h.cm, |c| {
        c.privacy.excluded_title_patterns = vec!["*Confidential*".into()]
    });
    let (same_evt, same_id, same_proof) =
        h.seed_known("Editor", "Roadmap for alice@example.com", 0);
    assert!(same_proof.title_information_lost);
    let (app_evt, app_id, app_proof) = h.seed_known("BecomeExcluded", "plain", 1);
    let unknown_evt = ctx_evt("Editor", "legacy [EMAIL]", 2);
    let unknown_id = storage_event_id(&unknown_evt);
    assert!(h
        .sqlite
        .save_event_with_upload_provenance(&same_evt, Some(&same_proof))
        .await
        .expect("save"));
    assert!(h
        .sqlite
        .save_event_with_upload_provenance(&app_evt, Some(&app_proof))
        .await
        .expect("save"));
    h.sqlite
        .save_event(&unknown_evt)
        .await
        .expect("save unknown");

    update_cfg(&h.cm, |c| {
        c.privacy.excluded_apps.push("BecomeExcluded".into());
        c.privacy.excluded_title_patterns = vec!["*confidential*".into()];
        c.ai_provider.external_data_policy = ExternalDataPolicy::PiiFilterStrict;
        c.monitor.upload_enabled = true;
    });
    let sched = h.scheduler(
        Arc::new(NoopActivityMonitor),
        Arc::new(NoopProcessMonitor),
        false,
    );
    let (tx, rx) = watch::channel(false);
    let handle = sched.spawn_sync_loop(Duration::from_millis(20), h.policy.clone(), rx);
    wait_empty_pending(&h.sqlite).await;
    let _ = tx.send(true);
    handle.await.expect("join");

    let sent = h.api.uploaded_events();
    assert_eq!(sent.len(), 1);
    let Event::Context(ctx) = &sent[0] else {
        panic!("expected Context")
    };
    assert_eq!(ctx.window_title, REDACTED_WINDOW_TITLE);
    for id in [&same_id, &app_id, &unknown_id] {
        assert_eq!(sent_state_by_id(&h.sqlite, id), Some(1));
    }
    assert_eq!(blocked_ledger_count(&h.sqlite), 2);

    // Changed title policy + info loss blocks Known; Unknown stays Unknown across retry.
    update_cfg(&h.cm, |c| {
        c.monitor.upload_enabled = false;
        c.privacy.excluded_title_patterns.clear();
        c.ai_provider.external_data_policy = ExternalDataPolicy::AllowFiltered;
    });
    let (lost_evt, lost_id, lost_proof) = h.seed_known("Editor", "Draft for bob@example.com", 10);
    assert!(h
        .sqlite
        .save_event_with_upload_provenance(&lost_evt, Some(&lost_proof))
        .await
        .expect("save"));
    update_cfg(&h.cm, |c| {
        c.privacy.excluded_title_patterns = vec!["*payroll*".into()];
        c.monitor.upload_enabled = true;
    });
    let s_dyn: Arc<dyn StorageService> = h.sqlite.clone();
    let q_dyn: Arc<dyn SchedulerStorage> = h.sqlite.clone();
    let rec_dyn: Arc<dyn BatchSink> = Arc::new(RecordingSink {
        items: Mutex::new(Vec::new()),
    });
    assert_eq!(
        reprime_pending_uploads(&s_dyn, &q_dyn, &rec_dyn, &h.policy).await,
        (0, 1)
    );
    assert_eq!(sent_state_by_id(&h.sqlite, &lost_id), Some(1));

    update_cfg(&h.cm, |c| {
        c.privacy.excluded_title_patterns.clear();
        c.monitor.upload_enabled = false;
    });
    let unk2 = ctx_evt("Editor", "benign [EMAIL]", 20);
    let unk2_id = storage_event_id(&unk2);
    h.sqlite.save_event(&unk2).await.expect("save unk2");
    let cm_fail = h.cm.clone();
    let retry_api = Arc::new(ScriptedApiClient::new(vec![Box::new(move |_| {
        update_cfg(&cm_fail, |c| {
            c.privacy.excluded_title_patterns.push("*secret*".into())
        });
        Err(CoreError::Network {
            code: NetworkCode::Generic,
            message: "drop before retry".into(),
        })
    })]));
    let retry_uploader = Arc::new(
        BatchUploader::new(retry_api.clone(), "sess_unk".into(), 10, 1)
            .with_upload_policy(h.policy.clone()),
    );
    update_cfg(&h.cm, |c| c.monitor.upload_enabled = true);
    let retry_sink: Arc<dyn BatchSink> = retry_uploader.clone();
    assert_eq!(
        reprime_pending_uploads(&s_dyn, &q_dyn, &retry_sink, &h.policy).await,
        (1, 0)
    );
    let err = retry_uploader.flush().await.unwrap_err();
    assert!(
        matches!(
            err,
            maekon_network::NetworkError::Core(CoreError::Network { .. })
        ),
        "attempt 0 failure must surface, got: {err:?}"
    );
    assert!(retry_api.uploaded_events().is_empty());
    assert_eq!(
        retire_blocked_uploads(&s_dyn, &q_dyn, &retry_sink, &h.policy, "sync").await,
        1
    );
    assert_eq!(sent_state_by_id(&h.sqlite, &unk2_id), Some(1));
}

#[tokio::test]
async fn hard_block_at_producer_retires_once_across_ticks_toggles_and_restart() {
    let h = Harness::new(TemporaryGate::UploadDisabled, "block_once.db", Vec::new());
    update_cfg(&h.cm, |c| {
        c.monitor.upload_enabled = true;
        c.privacy.excluded_apps.push("BlockedVault".into());
    });
    let sched = h.scheduler(
        Arc::new(FixedWindowMonitor("BlockedVault", "Secret vault")),
        Arc::new(NoopProcessMonitor),
        false,
    );
    let (mon_tx, mon_rx) = watch::channel(false);
    let (sync_tx, sync_rx) = watch::channel(false);
    let mon_handle = sched.spawn_monitor_loop(
        Duration::from_secs(3600),
        u64::MAX,
        "sess_block".into(),
        h.policy.clone(),
        Arc::new(InputActivityCollector::new()),
        None,
        Arc::new(SharedRegimeState::new()),
        Arc::new(FocusModeState::new()),
        mon_rx,
        None,
    );
    let sync_handle = sched.spawn_sync_loop(Duration::from_millis(20), h.policy.clone(), sync_rx);

    tokio::time::timeout(Duration::from_secs(3), async {
        while blocked_ledger_count(&h.sqlite) < 2 {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("producer must retire and audit both Window and Context blocked rows");
    let _ = mon_tx.send(true);
    mon_handle.await.expect("monitor join");

    update_cfg(&h.cm, |c| c.monitor.upload_enabled = false);
    tokio::time::sleep(Duration::from_millis(45)).await;
    update_cfg(&h.cm, |c| c.monitor.upload_enabled = true);
    tokio::time::sleep(Duration::from_millis(65)).await;
    let _ = sync_tx.send(true);
    sync_handle.await.expect("sync join");

    assert_eq!(h.api.uploaded_events().len(), 0);
    assert!(!h.health.load(Ordering::Relaxed));
    assert_eq!(blocked_ledger_count(&h.sqlite), 2);
    assert!(h
        .sqlite
        .get_pending_events(10)
        .await
        .expect("pending")
        .is_empty());

    let db_path = h.dir.path().join("block_once.db");
    let policy = h.policy.clone();
    drop(sched);
    drop(h.sqlite);
    let reopened = Arc::new(SqliteStorage::open(&db_path, 30, None).expect("reopen"));
    let s_dyn: Arc<dyn StorageService> = reopened.clone();
    let q_dyn: Arc<dyn SchedulerStorage> = reopened.clone();
    let sink: Arc<dyn BatchSink> = Arc::new(RecordingSink {
        items: Mutex::new(Vec::new()),
    });
    assert_eq!(
        reprime_pending_uploads(&s_dyn, &q_dyn, &sink, &policy).await,
        (0, 0)
    );
    assert_eq!(blocked_ledger_count(&reopened), 2);
}

#[tokio::test]
async fn erasure_during_and_before_gate_reopen_never_recreates_or_uploads_deleted_rows() {
    let h = Harness::new(TemporaryGate::UploadDisabled, "erasure.db", Vec::new());
    let (old_evt, old_id, old_proof) = h.seed_known("Editor", "erase-in-range", -7200);
    let (keep_evt, keep_id, keep_proof) = h.seed_known("Editor", "keep-outside-range", 0);
    assert!(h
        .sqlite
        .save_event_with_upload_provenance(&old_evt, Some(&old_proof))
        .await
        .expect("save"));
    assert!(h
        .sqlite
        .save_event_with_upload_provenance(&keep_evt, Some(&keep_proof))
        .await
        .expect("save"));

    let sched = h.scheduler(
        Arc::new(NoopActivityMonitor),
        Arc::new(NoopProcessMonitor),
        false,
    );
    h.sqlite.erasing().store(true, Ordering::SeqCst);
    update_cfg(&h.cm, |c| c.monitor.upload_enabled = true);
    let (tx, rx) = watch::channel(false);
    let handle = sched.spawn_sync_loop(Duration::from_millis(20), h.policy.clone(), rx);
    tokio::time::sleep(Duration::from_millis(65)).await;
    assert_eq!(h.api.uploaded_events().len(), 0);
    assert_eq!(h.uploader.queue_size(), 0);

    update_cfg(&h.cm, |c| c.monitor.upload_enabled = false);
    tokio::time::sleep(Duration::from_millis(40)).await;
    h.sqlite.erasing().store(false, Ordering::SeqCst);
    let window = TimeWindow::from_rfc3339_pair(
        &(Utc::now() - ChronoDuration::hours(3)).to_rfc3339(),
        &(Utc::now() - ChronoDuration::hours(1)).to_rfc3339(),
    )
    .expect("window");
    assert_eq!(
        h.sqlite
            .delete_data_in_range(&window, true, false, false, false, false)
            .expect("range")
            .events_deleted,
        1
    );
    assert_eq!(sent_state_by_id(&h.sqlite, &old_id), None);

    update_cfg(&h.cm, |c| c.monitor.upload_enabled = true);
    wait_empty_pending(&h.sqlite).await;
    assert_eq!(h.api.uploaded_events().len(), 1);
    assert_eq!(sent_state_by_id(&h.sqlite, &keep_id), Some(1));

    update_cfg(&h.cm, |c| c.monitor.upload_enabled = false);
    tokio::time::sleep(Duration::from_millis(40)).await;
    let (wipe_evt, _, wipe_proof) = h.seed_known("Editor", "wipe-all", 10);
    assert!(h
        .sqlite
        .save_event_with_upload_provenance(&wipe_evt, Some(&wipe_proof))
        .await
        .expect("save"));
    h.sqlite.delete_all_data().expect("delete_all_data");
    assert_eq!(event_row_count(&h.sqlite), 0);

    update_cfg(&h.cm, |c| c.monitor.upload_enabled = true);
    tokio::time::sleep(Duration::from_millis(65)).await;
    let _ = tx.send(true);
    handle.await.expect("sync join");
    assert_eq!(h.api.uploaded_events().len(), 1);
    assert_eq!(event_row_count(&h.sqlite), 0);
    assert_eq!(h.uploader.queue_size(), 0);
}

#[tokio::test]
async fn bounded_recovery_drains_multi_page_backlog_without_pressure_warning_or_starvation() {
    let mut h = Harness::new(TemporaryGate::UploadDisabled, "bounded.db", Vec::new());
    let expired_evt = ctx_evt("OldApp", "expired", -(35 * 86_400));
    let expired_id = storage_event_id(&expired_evt);
    h.sqlite
        .save_event(&expired_evt)
        .await
        .expect("save expired");
    h.sqlite
        .mark_as_sent(std::slice::from_ref(&expired_id))
        .await
        .expect("mark expired");

    let mut seeded = Vec::new();
    for idx in 0..15 {
        let (evt, id, proof) = h.seed_known("Editor", &format!("item-{idx}"), idx as i64);
        assert!(h
            .sqlite
            .save_event_with_upload_provenance(&evt, Some(&proof))
            .await
            .expect("seed"));
        seeded.push((evt, id, proof));
    }
    h.uploader = Arc::new(
        BatchUploader::new(h.api.clone(), "sess_bounded".into(), 4, 0)
            .with_dynamic_batch(false)
            .with_max_queue_size(10)
            .with_upload_policy(h.policy.clone()),
    );
    for (evt, id, proof) in seeded.iter().take(2) {
        h.uploader.enqueue(QueuedUpload {
            storage_id: id.clone(),
            event: evt.clone(),
            provenance: Some(proof.clone()),
        });
    }

    let sched = h.scheduler(
        Arc::new(NoopActivityMonitor),
        Arc::new(NoopProcessMonitor),
        true,
    );
    let (sync_tx, sync_rx) = watch::channel(false);
    let (hb_tx, hb_rx) = watch::channel(false);
    let sync_handle = sched.spawn_sync_loop(Duration::from_millis(20), h.policy.clone(), sync_rx);
    let hb_handle = sched.spawn_heartbeat_loop(
        Duration::from_millis(25),
        "sess_bounded".into(),
        h.policy.clone(),
        hb_rx,
    );

    update_cfg(&h.cm, |c| c.monitor.upload_enabled = true);
    let mut peak_queue = 0usize;
    tokio::time::timeout(Duration::from_secs(3), async {
        while !h
            .sqlite
            .get_pending_events(20)
            .await
            .expect("pending")
            .is_empty()
            || h.api.heartbeats.load(Ordering::SeqCst) == 0
        {
            peak_queue = peak_queue.max(h.uploader.queue_size());
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("multi-page backlog must drain while heartbeat continues");
    let _ = sync_tx.send(true);
    let _ = hb_tx.send(true);
    sync_handle.await.expect("sync join");
    hb_handle.await.expect("heartbeat join");

    assert_eq!(h.api.uploaded_events().len(), 15);
    assert_eq!(h.uploader.total_dropped(), 0);
    assert!(
        peak_queue < 8,
        "peak={peak_queue} must stay strictly below 80% warn (8/10)"
    );
    assert!(h.api.heartbeats.load(Ordering::SeqCst) >= 1);
    assert_eq!(sent_state_by_id(&h.sqlite, &expired_id), None);
    assert!(h.health.load(Ordering::Relaxed));
}
