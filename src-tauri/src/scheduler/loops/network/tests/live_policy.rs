//! End-to-end live privacy policy tests for re-prime, periodic sync, retry,
//! shutdown flush, and production `UploadPolicy` assembly (#13395).

use super::*;
use crate::scheduler::egress_policy::REDACTED_WINDOW_TITLE;
use maekon_core::config::{AppConfig, PiiFilterLevel};
use maekon_core::models::event::{
    ContextEvent, InputActivityEvent, KeyboardActivity, MouseActivity, ProcessDetail,
    ProcessSnapshotEvent, SystemEvent, SystemEventType,
};
use maekon_core::ports::batch_sink::{QueuedUpload, UploadDecision, UploadProvenance};
use maekon_core::ports::consent_manager::ConsentManagerPort;
use maekon_storage::sqlite::storage_event_id;
use maekon_vision::privacy::sanitize_title_with_level;
use parking_lot::Mutex;
use std::sync::atomic::AtomicBool;

fn update_cfg(cm: &ConfigManager, f: impl FnOnce(&mut AppConfig)) {
    cm.update_with(|cfg| {
        f(cfg);
        Ok(())
    })
    .expect("update config");
}

fn live_policy_setup() -> (
    tempfile::TempDir,
    ConfigManager,
    Arc<ConsentManager>,
    Arc<PlatformEgressPolicy>,
) {
    let dir = tempfile::tempdir().expect("tempdir");
    let cm = ConfigManager::with_path(dir.path().join("config.json")).expect("ConfigManager");
    update_cfg(&cm, |cfg| {
        cfg.monitor.upload_enabled = true;
        cfg.tracking_schedule.enabled = false;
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
                telemetry: true,
                ..Default::default()
            },
            30,
        )
        .expect("grant telemetry");
    let policy = Arc::new(
        PlatformEgressPolicy::new(&SchedulerConfig::default())
            .with_config_manager(Some(cm.clone()))
            .with_consent_manager(Some(consent.clone())),
    );
    (dir, cm, consent, policy)
}

fn scheduler_for_storage(
    storage: Arc<SqliteStorage>,
    sink: Arc<dyn BatchSink>,
    health: Arc<AtomicBool>,
) -> Scheduler {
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
        Some(sink),
        None,
    )
    .with_required_deps(deps)
    .with_health_flags(
        health,
        Arc::new(AtomicBool::new(true)),
        Arc::new(AtomicBool::new(true)),
    )
}

fn blocked_ledger_count(storage: &SqliteStorage) -> usize {
    storage
        .recent_egress(200)
        .into_iter()
        .filter(|row| row.disposition == "blocked")
        .count()
}

fn context_event(app: &str, title: &str, offset_secs: i64) -> Event {
    Event::Context(ContextEvent {
        app_name: app.to_string(),
        window_title: title.to_string(),
        prev_app_name: None,
        timestamp: Utc::now() + ChronoDuration::seconds(offset_secs),
        ..Default::default()
    })
}

fn input_event(app: &str) -> Event {
    Event::Input(InputActivityEvent {
        timestamp: Utc::now(),
        period_secs: 30,
        mouse: MouseActivity::default(),
        keyboard: KeyboardActivity::default(),
        app_name: app.to_string(),
        keystroke_profile: None,
    })
}

fn process_event(app: &str) -> Event {
    Event::Process(ProcessSnapshotEvent {
        timestamp: Utc::now(),
        processes: vec![ProcessDetail {
            name: app.to_string(),
            pid: 1,
            cpu_percent: 0.0,
            memory_mb: 10.0,
            window_count: 1,
            is_foreground: true,
            running_secs: 5,
            executable_path: None,
        }],
        total_process_count: 1,
    })
}

async fn run_reprime(
    storage: &Arc<SqliteStorage>,
    sink: &Arc<RecordingSink>,
    egress: &PlatformEgressPolicy,
) -> (usize, usize) {
    let s: Arc<dyn StorageService> = storage.clone();
    let q: Arc<dyn SchedulerStorage> = storage.clone();
    let k: Arc<dyn BatchSink> = sink.clone();
    super::super::reprime_pending_uploads(&s, &q, &k, egress).await
}

#[tokio::test]
async fn file_sqlite_reopen_allows_same_title_policy_and_app_only_changes() {
    let (dir, cm, consent, policy) = live_policy_setup();
    let db_path = dir.path().join("reopen_allow.db");
    update_cfg(&cm, |cfg| {
        cfg.privacy.excluded_title_patterns = vec!["*Confidential*".into()];
    });

    let raw = "Roadmap for alice@example.com";
    let masked = sanitize_title_with_level(raw, PiiFilterLevel::Basic);
    assert_ne!(raw, masked, "masking must lose title information");
    let event = context_event("Editor", &masked, 0);
    let expected_id = storage_event_id(&event);
    let snap = cm.snapshot();
    let evidence = policy.capture_title_evidence(Some(&snap.privacy), Some(raw), &masked);
    let proof = policy
        .bind_source_title(&expected_id, &event, evidence.as_ref())
        .expect("known proof");
    assert!(proof.title_information_lost);

    {
        let db = SqliteStorage::open(&db_path, 30, None).expect("open file db");
        assert!(db
            .save_event_with_upload_provenance(&event, Some(&proof))
            .await
            .expect("atomic save"));
    }

    // Reopen with app-only exclusion + equivalent (reordered/duplicate/cased) title rule.
    update_cfg(&cm, |cfg| {
        cfg.privacy.excluded_apps.push("OtherVault".into());
        cfg.privacy.excluded_title_patterns =
            vec!["*confidential*".into(), "*CONFIDENTIAL*".into()];
    });

    let reopened = Arc::new(SqliteStorage::open(&db_path, 30, None).expect("reopen db"));
    let reopened_policy = PlatformEgressPolicy::new(&SchedulerConfig::default())
        .with_config_manager(Some(cm))
        .with_consent_manager(Some(consent));
    let sink = Arc::new(RecordingSink {
        items: Mutex::new(Vec::new()),
    });
    let (enqueued, retired) = run_reprime(&reopened, &sink, &reopened_policy).await;
    assert_eq!((enqueued, retired), (1, 0));
    assert_eq!(blocked_ledger_count(&reopened), 0);
    let items = sink.items.lock();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].storage_id, expected_id);
    assert!(items[0]
        .provenance
        .as_ref()
        .expect("known proof preserved across reopen")
        .is_bound_to(&items[0].storage_id, &items[0].event));
}

#[tokio::test]
async fn file_sqlite_reopen_blocks_lost_known_after_title_policy_change_and_keeps_corrupt_unknown()
{
    let (dir, cm, consent, policy) = live_policy_setup();
    let db_path = dir.path().join("reopen_block.db");
    let raw = "Spec for bob@example.com";
    let masked = sanitize_title_with_level(raw, PiiFilterLevel::Basic);
    let known_evt = context_event("Editor", &masked, 0);
    let known_id = storage_event_id(&known_evt);
    let snap = cm.snapshot();
    let evidence = policy.capture_title_evidence(Some(&snap.privacy), Some(raw), &masked);
    let proof = policy
        .bind_source_title(&known_id, &known_evt, evidence.as_ref())
        .expect("known proof");

    let legacy_evt = context_event("Editor", "legacy-null", 1);
    let malformed_evt = context_event("Editor", "malformed-proof", 2);
    let version_evt = context_event("Editor", "version-proof", 3);
    let wrong_evt = context_event("Editor", "wrong-event-proof", 4);
    let mut bad_ver = UploadProvenance::new(
        &storage_event_id(&version_evt),
        &version_evt,
        proof.title_policy_fingerprint,
        false,
        true,
    )
    .expect("proof");
    bad_ver.version = 99;
    let wrong_proof = UploadProvenance::new(
        "some-other-id",
        &wrong_evt,
        proof.title_policy_fingerprint,
        false,
        true,
    )
    .expect("wrong proof");

    {
        let db = SqliteStorage::open(&db_path, 30, None).expect("open db");
        assert!(db
            .save_event_with_upload_provenance(&known_evt, Some(&proof))
            .await
            .expect("save known"));
        for evt in [&legacy_evt, &malformed_evt, &version_evt, &wrong_evt] {
            db.save_event(evt).await.expect("save unknown variant");
        }
        let conn = db.connection_arc();
        conn.write_lock()
            .run((), |c| {
                c.execute(
                    "UPDATE events SET upload_provenance = '{bad-json' WHERE event_id = ?1",
                    [storage_event_id(&malformed_evt)],
                )?;
                c.execute(
                    "UPDATE events SET upload_provenance = ?1 WHERE event_id = ?2",
                    rusqlite::params![
                        serde_json::to_string(&bad_ver).expect("json"),
                        storage_event_id(&version_evt),
                    ],
                )?;
                c.execute(
                    "UPDATE events SET upload_provenance = ?1 WHERE event_id = ?2",
                    rusqlite::params![
                        serde_json::to_string(&wrong_proof).expect("json"),
                        storage_event_id(&wrong_evt),
                    ],
                )?;
                Ok::<(), rusqlite::Error>(())
            })
            .expect("seed corrupt provenance variants");
    }

    // While app was closed, a new title exclusion pattern was added.
    update_cfg(&cm, |cfg| {
        cfg.privacy.excluded_title_patterns = vec!["*payroll*".into()];
    });

    let reopened = Arc::new(SqliteStorage::open(&db_path, 30, None).expect("reopen"));
    let reopened_policy = PlatformEgressPolicy::new(&SchedulerConfig::default())
        .with_config_manager(Some(cm))
        .with_consent_manager(Some(consent));
    let sink = Arc::new(RecordingSink {
        items: Mutex::new(Vec::new()),
    });
    let (enqueued, retired) = run_reprime(&reopened, &sink, &reopened_policy).await;
    assert_eq!((enqueued, retired), (0, 5));
    assert!(sink.items.lock().is_empty());
    assert_eq!(blocked_ledger_count(&reopened), 5);
    assert!(
        reopened
            .get_pending_events_with_upload_provenance(20)
            .await
            .expect("pending")
            .is_empty(),
        "blocked rows must stay retired after reopen"
    );
}

#[tokio::test]
async fn reprime_preserves_deferred_rows_and_never_applies_title_unknown_to_non_title_events() {
    let (_dir, cm, consent, policy) = live_policy_setup();
    update_cfg(&cm, |cfg| {
        cfg.privacy.auto_exclude_sensitive = true;
        cfg.privacy.excluded_title_patterns = vec!["*secret*".into()];
    });

    let sqlite = Arc::new(SqliteStorage::open_in_memory(30).expect("sqlite"));
    let input = input_event("Editor");
    let process = process_event("Editor");
    let system = Event::System(SystemEvent {
        event_id: uuid::Uuid::new_v4(),
        event_type: SystemEventType::MetricsUpdate,
        timestamp: Utc::now(),
        data: serde_json::json!({"ok": true}),
    });
    let unknown_ctx = context_event("Editor", "legacy-context", 5);
    for evt in [&input, &process, &system, &unknown_ctx] {
        sqlite.save_event(evt).await.expect("save");
    }

    let sink = Arc::new(RecordingSink {
        items: Mutex::new(Vec::new()),
    });

    // Temporary Defer (upload disabled): nothing enqueued, nothing retired, no blocked audit.
    update_cfg(&cm, |cfg| cfg.monitor.upload_enabled = false);
    assert_eq!(run_reprime(&sqlite, &sink, &policy).await, (0, 0));
    assert_eq!(
        sqlite.get_pending_events(10).await.expect("pending").len(),
        4
    );
    assert_eq!(blocked_ledger_count(&sqlite), 0);

    // Re-enable upload, then revoke consent -> still Defer, nothing retired.
    update_cfg(&cm, |cfg| cfg.monitor.upload_enabled = true);
    consent.revoke_consent().expect("revoke");
    assert_eq!(run_reprime(&sqlite, &sink, &policy).await, (0, 0));
    assert_eq!(
        sqlite.get_pending_events(10).await.expect("pending").len(),
        4
    );

    // Grant telemetry again: Input/Process/System are Allowed despite title restrictions,
    // while Unknown Context is conservatively Blocked and retired.
    consent
        .grant_consent(
            ConsentPermissions {
                telemetry: true,
                ..Default::default()
            },
            30,
        )
        .expect("re-grant telemetry");
    let (enqueued, retired) = run_reprime(&sqlite, &sink, &policy).await;
    assert_eq!((enqueued, retired), (3, 1));
    assert_eq!(blocked_ledger_count(&sqlite), 1);
    assert_eq!(sink.items.lock().len(), 3);
}

#[tokio::test]
async fn disabled_egress_still_drains_buffered_blocked_ids_on_tick_and_shutdown() {
    struct PreBlockedSink {
        flushes: AtomicUsize,
        blocked: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl BatchSink for PreBlockedSink {
        fn enqueue(&self, _item: QueuedUpload) {}
        fn enqueue_many(&self, _items: Vec<QueuedUpload>) {}
        async fn flush(&self) -> Result<Vec<String>, CoreError> {
            self.flushes.fetch_add(1, Ordering::SeqCst);
            Ok(Vec::new())
        }
        fn take_blocked_since_last(&self) -> Vec<String> {
            std::mem::take(&mut *self.blocked.lock())
        }
    }

    let (_dir, cm, _consent, policy) = live_policy_setup();
    update_cfg(&cm, |cfg| cfg.monitor.upload_enabled = false);

    let sqlite = Arc::new(SqliteStorage::open_in_memory(30).expect("sqlite"));
    let blocked_evt = context_event("Vault", "secret", 0);
    let deferred_evt = context_event("Editor", "keep-pending", 1);
    let blocked_id = storage_event_id(&blocked_evt);
    let deferred_id = storage_event_id(&deferred_evt);
    sqlite.save_event(&blocked_evt).await.expect("save blocked");
    sqlite
        .save_event(&deferred_evt)
        .await
        .expect("save deferred");

    let sink = Arc::new(PreBlockedSink {
        flushes: AtomicUsize::new(0),
        blocked: Mutex::new(vec![blocked_id.clone()]),
    });
    let health = Arc::new(AtomicBool::new(false));
    let scheduler = scheduler_for_storage(sqlite.clone(), sink.clone(), health.clone());
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let handle = scheduler.spawn_sync_loop(Duration::from_millis(15), policy, shutdown_rx);

    tokio::time::timeout(Duration::from_secs(5), async {
        while sqlite.get_pending_events(10).await.expect("pending").len() > 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("periodic tick must drain blocked IDs even while egress is disabled");

    // Buffer a second blocked ID right before shutdown while egress is still disabled.
    let shutdown_blocked_evt = context_event("Vault", "shutdown-secret", 2);
    let shutdown_blocked_id = storage_event_id(&shutdown_blocked_evt);
    sqlite
        .save_event(&shutdown_blocked_evt)
        .await
        .expect("save shutdown blocked");
    sink.blocked.lock().push(shutdown_blocked_id);

    shutdown_tx.send(true).expect("shutdown");
    handle.await.expect("sync loop shutdown");

    assert_eq!(sink.flushes.load(Ordering::SeqCst), 0);
    assert!(
        !health.load(Ordering::Relaxed),
        "blocked retirement must not mark server_health_flag healthy"
    );
    let remaining = sqlite
        .get_pending_events_with_upload_provenance(10)
        .await
        .expect("pending");
    assert_eq!(remaining.len(), 1);
    assert_eq!(
        remaining[0].storage_id.as_deref(),
        Some(deferred_id.as_str())
    );
    assert_eq!(blocked_ledger_count(&sqlite), 2);
}

#[test]
fn scheduler_build_upload_policy_reacts_live_to_config_and_consent() {
    let (_dir, cm, consent, _) = live_policy_setup();
    let upload_policy = Scheduler::build_upload_policy(
        &AppConfig::default_config(),
        Some(cm.clone()),
        Some(consent.clone() as Arc<dyn ConsentManagerPort>),
    );

    let mut evt = context_event("Editor", "mail user@example.com", 0);
    assert_eq!(
        upload_policy.evaluate("id-1", &mut evt, None),
        UploadDecision::Allow
    );
    let Event::Context(ctx) = &evt else {
        panic!("expected Context")
    };
    assert!(ctx.window_title.contains("[EMAIL]"));

    update_cfg(&cm, |cfg| {
        cfg.ai_provider.external_data_policy = ExternalDataPolicy::PiiFilterStrict;
    });
    let mut strict_evt = context_event("Editor", "plain title", 1);
    assert_eq!(
        upload_policy.evaluate("id-2", &mut strict_evt, None),
        UploadDecision::Allow
    );
    let Event::Context(strict_ctx) = &strict_evt else {
        panic!("expected Context")
    };
    assert_eq!(strict_ctx.window_title, REDACTED_WINDOW_TITLE);

    update_cfg(&cm, |cfg| {
        cfg.privacy.excluded_app_patterns.push("*edit*".into());
    });
    assert_eq!(
        upload_policy.evaluate("id-3", &mut context_event("Editor", "plain", 2), None),
        UploadDecision::Block
    );

    consent.revoke_consent().expect("revoke");
    assert_eq!(
        upload_policy.evaluate("id-4", &mut context_event("Other", "plain", 3), None),
        UploadDecision::Defer
    );
}

#[tokio::test]
async fn snapshot_events_follow_live_policy_and_keep_defer_distinct_from_block() {
    let (_dir, cm, _consent, policy) = live_policy_setup();
    update_cfg(&cm, |cfg| {
        cfg.privacy.auto_exclude_sensitive = true;
        cfg.privacy.excluded_title_patterns = vec!["*secret*".into()];
    });
    let sqlite = Arc::new(SqliteStorage::open_in_memory(30).expect("sqlite"));
    let sqlite_dyn: Arc<dyn SchedulerStorage> = sqlite.clone();
    let sink = Arc::new(RecordingSink {
        items: Mutex::new(Vec::new()),
    });
    let sink_dyn: Arc<dyn BatchSink> = sink.clone();
    let input = input_event("Code");
    let proc_evt = process_event("Code");
    let run = |evt| {
        super::super::super::events::enqueue_snapshot_event(&sink_dyn, &sqlite_dyn, &policy, evt)
    };
    run(input.clone()).await;
    run(proc_evt.clone()).await;
    let uploaded_count = || {
        sqlite
            .recent_egress(20)
            .into_iter()
            .filter(|r| r.disposition == "uploaded")
            .count()
    };
    assert_eq!(
        (
            sink.items.lock().len(),
            uploaded_count(),
            blocked_ledger_count(&sqlite)
        ),
        (2, 2, 0)
    );

    update_cfg(&cm, |cfg| cfg.privacy.excluded_apps.push("Code".into()));
    run(input.clone()).await;
    run(proc_evt).await;
    assert_eq!(
        (sink.items.lock().len(), blocked_ledger_count(&sqlite)),
        (2, 2)
    );

    update_cfg(&cm, |cfg| cfg.monitor.upload_enabled = false);
    run(input).await;
    assert_eq!(
        (sink.items.lock().len(), blocked_ledger_count(&sqlite)),
        (2, 2)
    );
}

#[cfg(feature = "server")]
mod server_transport_tests {
    use super::*;
    use maekon_core::error_codes::NetworkCode;
    use maekon_network::batch_uploader::BatchUploader;
    use std::collections::VecDeque;

    type ReplyFn = Box<dyn FnOnce(&EventBatch) -> Result<(), CoreError> + Send>;

    struct LiveTestApiClient {
        batches: Mutex<Vec<EventBatch>>,
        replies: Mutex<VecDeque<ReplyFn>>,
    }

    impl LiveTestApiClient {
        fn new(replies: Vec<ReplyFn>) -> Self {
            Self {
                batches: Mutex::new(Vec::new()),
                replies: Mutex::new(replies.into()),
            }
        }
    }

    #[async_trait]
    impl ApiClient for LiveTestApiClient {
        async fn create_session(
            &self,
            client_id: &str,
        ) -> Result<SessionCreateResponse, CoreError> {
            Ok(SessionCreateResponse {
                session_id: format!("sess_{client_id}"),
                user_id: "u".into(),
                client_id: client_id.into(),
                capabilities: Vec::new(),
            })
        }
        async fn end_session(&self, _session_id: &str) -> Result<(), CoreError> {
            Ok(())
        }
        async fn upload_batch(&self, batch: &EventBatch) -> Result<(), CoreError> {
            self.batches.lock().push(batch.clone());
            let reply = self.replies.lock().pop_front();
            match reply {
                Some(f) => f(batch),
                None => Ok(()),
            }
        }
        async fn send_feedback(&self, _feedback: &SuggestionFeedback) -> Result<(), CoreError> {
            Ok(())
        }
        async fn send_heartbeat(&self, _session_id: &str) -> Result<(), CoreError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn unknown_row_allowed_unconstrained_then_blocked_on_retry_with_real_policy() {
        let (_dir, cm, _consent, policy) = live_policy_setup();
        let cm_for_barrier = cm.clone();
        let api = Arc::new(LiveTestApiClient::new(vec![Box::new(move |batch| {
            assert_eq!(batch.events.len(), 1);
            // Add a title pattern that does NOT match the visible masked title:
            // only an un-laundered Unknown stays conservatively Blocked.
            cm_for_barrier
                .update_with(|cfg| {
                    cfg.privacy.excluded_title_patterns.push("*secret*".into());
                    Ok(())
                })
                .expect("add title rule before retry");
            Err(CoreError::Network {
                code: NetworkCode::Generic,
                message: "retryable network drop".into(),
            })
        })]));

        let uploader = BatchUploader::new(api.clone(), "sess_e2e_unknown".into(), 10, 1)
            .with_upload_policy(policy.clone());
        let evt = context_event("Editor", "benign [EMAIL]", 0);
        let id = storage_event_id(&evt);
        let mut initial_payload = evt.clone();
        let (decision, next_proof) =
            policy.evaluate_with_provenance(&id, &mut initial_payload, None);
        assert_eq!(decision, UploadDecision::Allow);
        assert!(
            next_proof.is_none(),
            "unconstrained Allow must not launder Unknown"
        );

        uploader.enqueue(QueuedUpload {
            storage_id: id.clone(),
            event: initial_payload,
            provenance: next_proof,
        });

        let err = uploader.flush().await.unwrap_err();
        assert!(
            matches!(
                err,
                maekon_network::NetworkError::Core(CoreError::Network { .. })
            ),
            "real attempt-0 transport failure must surface, got: {err:?}"
        );
        assert_eq!(
            api.batches.lock().len(),
            1,
            "blocked retry must not re-send"
        );
        assert_eq!(uploader.take_blocked_since_last(), vec![id]);
        assert_eq!(uploader.queue_size(), 0);
    }

    #[tokio::test]
    async fn blocked_first_shutdown_retires_blocked_batch_flushes_trailing_and_stays_retired() {
        let (dir, cm, consent, policy) = live_policy_setup();
        let db_path = dir.path().join("shutdown_blocked_first.db");
        let sqlite = Arc::new(SqliteStorage::open(&db_path, 30, None).expect("open db"));

        let api = Arc::new(LiveTestApiClient::new(Vec::new()));
        // max_batch_size = 1 forces two batches: batch 1 is ALL-Block, batch 2 is Allow.
        let uploader = Arc::new(
            BatchUploader::new(api.clone(), "sess_shutdown".into(), 1, 0)
                .with_dynamic_batch(false)
                .with_upload_policy(policy.clone()),
        );
        let first_evt = context_event("BecomeSecret", "first-window", 0);
        let second_evt = context_event("KeepEditor", "second-window", 1);
        let snap = cm.snapshot();
        for (evt, raw) in [(&first_evt, "first-window"), (&second_evt, "second-window")] {
            let id = storage_event_id(evt);
            let ev = policy.capture_title_evidence(Some(&snap.privacy), Some(raw), raw);
            let proof = policy.bind_source_title(&id, evt, ev.as_ref());
            assert!(sqlite
                .save_event_with_upload_provenance(evt, proof.as_ref())
                .await
                .expect("save"));
            uploader.enqueue(QueuedUpload {
                storage_id: id,
                event: evt.clone(),
                provenance: proof,
            });
        }
        update_cfg(&cm, |cfg| cfg.monitor.upload_enabled = false);

        let sink: Arc<dyn BatchSink> = uploader.clone();
        let health = Arc::new(AtomicBool::new(false));
        let scheduler = scheduler_for_storage(sqlite.clone(), sink, health.clone());

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let handle =
            scheduler.spawn_sync_loop(Duration::from_secs(3600), policy.clone(), shutdown_rx);
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(
            uploader.queue_size(),
            2,
            "t=0 tick must not flush while paused"
        );

        // Re-enable upload and exclude the first app LIVE before shutdown.
        cm.update_with(|cfg| {
            cfg.monitor.upload_enabled = true;
            cfg.privacy.excluded_apps.push("BecomeSecret".into());
            Ok(())
        })
        .expect("exclude first app before shutdown");

        shutdown_tx.send(true).expect("trigger shutdown");
        handle.await.expect("shutdown join");

        let batches = api.batches.lock().clone();
        assert_eq!(
            batches.len(),
            1,
            "only trailing allowed batch may be uploaded"
        );
        let sent_apps: Vec<&str> = batches[0]
            .events
            .iter()
            .map(|e| match e {
                Event::Context(c) => c.app_name.as_str(),
                other => panic!("expected Context, got {other:?}"),
            })
            .collect();
        assert_eq!(sent_apps, vec!["KeepEditor"]);
        assert!(blocked_ledger_count(&sqlite) >= 1);
        assert!(
            sqlite
                .get_pending_events_with_upload_provenance(10)
                .await
                .expect("pending")
                .is_empty(),
            "both blocked and uploaded rows must be retired in SQLite"
        );
        drop(scheduler);
        drop(sqlite);

        // Reopen file DB after restart: neither excluded nor uploaded row resurrects.
        let reopened = Arc::new(SqliteStorage::open(&db_path, 30, None).expect("reopen"));
        let reopened_policy = PlatformEgressPolicy::new(&SchedulerConfig::default())
            .with_config_manager(Some(cm))
            .with_consent_manager(Some(consent));
        let restart_sink = Arc::new(RecordingSink {
            items: Mutex::new(Vec::new()),
        });
        assert_eq!(
            run_reprime(&reopened, &restart_sink, &reopened_policy).await,
            (0, 0)
        );
        assert!(restart_sink.items.lock().is_empty());
    }

    #[tokio::test]
    async fn shutdown_error_on_mixed_batch_still_retires_blocked_and_preserves_failed_allowed() {
        let (_dir, cm, _consent, policy) = live_policy_setup();
        let sqlite = Arc::new(SqliteStorage::open_in_memory(30).expect("sqlite"));
        let blocked_evt = context_event("DropMe", "w1", 0);
        let allowed_evt = context_event("KeepMe", "w2", 1);
        let blocked_id = storage_event_id(&blocked_evt);
        let allowed_id = storage_event_id(&allowed_evt);
        sqlite.save_event(&blocked_evt).await.expect("save 1");
        sqlite.save_event(&allowed_evt).await.expect("save 2");

        let api = Arc::new(LiveTestApiClient::new(vec![Box::new(|batch| {
            assert_eq!(batch.events.len(), 1);
            Err(CoreError::Network {
                code: NetworkCode::Generic,
                message: "shutdown transport error".into(),
            })
        })]));
        let uploader = Arc::new(
            BatchUploader::new(api.clone(), "sess_err_shutdown".into(), 10, 0)
                .with_upload_policy(policy.clone()),
        );
        uploader.enqueue(QueuedUpload {
            storage_id: blocked_id,
            event: blocked_evt,
            provenance: None,
        });
        uploader.enqueue(QueuedUpload {
            storage_id: allowed_id.clone(),
            event: allowed_evt,
            provenance: None,
        });
        update_cfg(&cm, |cfg| cfg.monitor.upload_enabled = false);

        let sink: Arc<dyn BatchSink> = uploader.clone();
        let health = Arc::new(AtomicBool::new(false));
        let scheduler = scheduler_for_storage(sqlite.clone(), sink, health.clone());

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let handle = scheduler.spawn_sync_loop(Duration::from_secs(3600), policy, shutdown_rx);
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(
            uploader.queue_size(),
            2,
            "t=0 tick must not flush while paused"
        );

        cm.update_with(|cfg| {
            cfg.monitor.upload_enabled = true;
            cfg.privacy.excluded_apps.push("DropMe".into());
            Ok(())
        })
        .expect("exclude DropMe");

        shutdown_tx.send(true).expect("shutdown");
        handle.await.expect("join");

        assert!(!health.load(Ordering::Relaxed));
        let remaining = sqlite
            .get_pending_events_with_upload_provenance(10)
            .await
            .expect("pending");
        assert_eq!(remaining.len(), 1);
        assert_eq!(
            remaining[0].storage_id.as_deref(),
            Some(allowed_id.as_str())
        );
        assert_eq!(blocked_ledger_count(&sqlite), 1);
    }

    #[tokio::test]
    async fn periodic_sync_tick_retires_blocked_without_flipping_server_health_flag() {
        let (_dir, cm, _consent, policy) = live_policy_setup();
        let sqlite = Arc::new(SqliteStorage::open_in_memory(30).expect("sqlite"));
        let blocked_evt = context_event("BlockedLater", "title", 0);
        let blocked_id = storage_event_id(&blocked_evt);
        sqlite.save_event(&blocked_evt).await.expect("save");

        let api = Arc::new(LiveTestApiClient::new(Vec::new()));
        let uploader = Arc::new(
            BatchUploader::new(api.clone(), "sess_tick_block".into(), 10, 0)
                .with_upload_policy(policy.clone()),
        );
        uploader.enqueue(QueuedUpload {
            storage_id: blocked_id,
            event: blocked_evt,
            provenance: None,
        });
        update_cfg(&cm, |cfg| {
            cfg.privacy.excluded_apps.push("BlockedLater".into());
        });

        let health = Arc::new(AtomicBool::new(false));
        let scheduler = scheduler_for_storage(sqlite.clone(), uploader, health.clone());
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let handle = scheduler.spawn_sync_loop(Duration::from_millis(15), policy, shutdown_rx);

        tokio::time::timeout(Duration::from_secs(5), async {
            while !sqlite
                .get_pending_events(10)
                .await
                .expect("pending")
                .is_empty()
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("periodic tick must retire blocked row");

        shutdown_tx.send(true).expect("shutdown");
        handle.await.expect("join");

        assert!(
            api.batches.lock().is_empty(),
            "blocked row must never hit wire"
        );
        assert!(
            !health.load(Ordering::Relaxed),
            "blocked-only tick must never flip server_health_flag true"
        );
        assert!(blocked_ledger_count(&sqlite) >= 1);
    }
}
