//! Bounded same-process upload backlog recovery and persisted producer egress
//! retirement (#7946, #13395, #13404).

use std::collections::HashSet;
use std::sync::Arc;
use tracing::{debug, warn};

use maekon_core::models::event::Event;
use maekon_core::ports::batch_sink::{BatchSink, QueuedUpload, UploadDecision, UploadProvenance};
use maekon_core::ports::scheduler_storage::SchedulerStorage;
use maekon_core::ports::storage::StorageService;

use super::super::super::egress_policy::{
    egress_byte_count, egress_event_type, record_event_egress, PlatformEgressPolicy,
};

/// Upper bound on unsent SQLite rows scanned per sync tick (#7946, #13404).
///
/// Pagination contract:
/// - Each tick queries at most `REPRIME_LIMIT` oldest unsent rows via the
///   erasure-aware `StorageService::get_pending_events_with_upload_provenance`
///   funnel and admits at most `sink.recovery_headroom()` new `Allow` rows so
///   recovery stays strictly below the 80% queue pressure warning threshold.
/// - Rows already active in `sink` (`sink.contains_pending(&storage_id)`) are
///   skipped without re-evaluation, retirement, or consuming enqueue headroom,
///   preventing duplicate queue copies and avoiding starvation of trailing
///   DB-only rows behind already-queued entries.
/// - When the backlog exceeds one page (`> REPRIME_LIMIT` or `> headroom`),
///   the current tick's `flush()` -> `mark_as_sent` and `Block` retirement
///   advance the front of the `is_sent = 0 ORDER BY timestamp ASC` window so
///   subsequent sync ticks recover remaining pages sequentially.
pub(super) const REPRIME_LIMIT: usize = 1_000;

/// Evaluate a newly persisted producer event against the live egress policy.
///
/// - `Allow`: enqueues the sanitized payload with its next bound provenance
///   and records an `"uploaded"` egress audit row.
/// - `Block`: retires the persisted row via `retire_pending` and records a
///   single `"blocked"` audit row only when this call retired it, so a sync
///   tick that judges the same row at the same moment cannot audit it again,
///   while never hiding a storage failure behind a false audit.
/// - `Defer`: preserves `is_sent = 0` in storage without enqueueing or
///   retiring so same-process recovery resumes it once temporary gates reopen.
pub(in crate::scheduler::loops) async fn publish_persisted_upload(
    storage: &Arc<dyn StorageService>,
    sqlite: &Arc<dyn SchedulerStorage>,
    sink: &Arc<dyn BatchSink>,
    egress: &PlatformEgressPolicy,
    storage_id: String,
    mut event: Event,
    provenance: Option<&UploadProvenance>,
) {
    let etype = egress_event_type(&event);
    let bytes = egress_byte_count(&event);
    let consent_state = egress.consent_state_snapshot();
    let (decision, next_provenance) =
        egress.evaluate_with_provenance(&storage_id, &mut event, provenance);
    match decision {
        UploadDecision::Allow => {
            sink.enqueue(QueuedUpload {
                storage_id,
                event,
                provenance: next_provenance,
            });
            record_event_egress(sqlite, etype, bytes, "uploaded", &consent_state).await;
        }
        UploadDecision::Block => match storage.retire_pending(&[storage_id]).await {
            // The sync loop can retire and audit this row first.
            Ok(retired) if retired.is_empty() => {}
            Ok(_) => {
                record_event_egress(sqlite, etype, bytes, "blocked", &consent_state).await;
            }
            Err(e) => {
                warn!(
                    err.code = %e.code(),
                    "producer: retire of policy-blocked event failed: {e}"
                );
            }
        },
        UploadDecision::Defer => {}
    }
}

/// Recover persisted-but-unsent rows from SQLite into `sink` under live egress
/// policy and bounded headroom (#7946, #13395, #13404).
///
/// Returns `(enqueued, retired)` where `retired` counts only rows that this
/// call retired.
pub(super) async fn reprime_pending_uploads(
    storage: &Arc<dyn StorageService>,
    sqlite: &Arc<dyn SchedulerStorage>,
    sink: &Arc<dyn BatchSink>,
    egress: &PlatformEgressPolicy,
) -> (usize, usize) {
    let headroom = sink.recovery_headroom();
    if headroom == 0 {
        return (0, 0);
    }
    let pending = match storage
        .get_pending_events_with_upload_provenance(REPRIME_LIMIT)
        .await
    {
        Ok(pending) => pending,
        Err(e) => {
            warn!(err.code = %e.code(), "re-prime: pending-event load failed: {e}");
            return (0, 0);
        }
    };

    let mut enqueued = 0usize;
    let mut retired: Vec<String> = Vec::new();
    let mut blocked_audit: Vec<(&'static str, i64, String)> = Vec::new();
    for row in pending {
        // Egress masking and key upgrades can both change a derived id.
        // Only the persisted key can acknowledge this row (#7946, #14530).
        let Some(storage_id) = row.storage_id else {
            continue;
        };
        if sink.contains_pending(&storage_id) {
            continue;
        }
        let etype = egress_event_type(&row.event);
        let bytes = egress_byte_count(&row.event);
        let mut event = row.event;
        match egress.evaluate_with_provenance(&storage_id, &mut event, row.provenance.as_ref()) {
            (UploadDecision::Allow, next_provenance) => {
                sink.enqueue(QueuedUpload {
                    storage_id,
                    event,
                    provenance: next_provenance,
                });
                enqueued += 1;
                if enqueued == headroom {
                    break;
                }
            }
            (UploadDecision::Block, _) => {
                retired.push(storage_id);
                blocked_audit.push((etype, bytes, egress.consent_state_snapshot()));
            }
            (UploadDecision::Defer, _) => {}
        }
    }
    let retired_count = if retired.is_empty() {
        0
    } else {
        match storage.retire_pending(&retired).await {
            Ok(claimed) => {
                // The producer can retire and audit a row after this page was
                // read, so audit only the rows that this call retired.
                let claimed: HashSet<String> = claimed.into_iter().collect();
                for (storage_id, (etype, bytes, consent_state)) in retired.iter().zip(blocked_audit)
                {
                    if claimed.contains(storage_id) {
                        record_event_egress(sqlite, etype, bytes, "blocked", &consent_state).await;
                    }
                }
                claimed.len()
            }
            Err(e) => {
                warn!(
                    err.code = %e.code(),
                    count = retired.len(),
                    "re-prime: retire of policy-blocked events failed: {e}"
                );
                0
            }
        }
    };
    (enqueued, retired_count)
}

/// Drain policy-blocked storage IDs reported by `BatchSink` and retire them
/// separately from uploaded IDs and transport health metrics. Storage failures
/// are logged without emitting false `"blocked"` audits.
pub(super) async fn retire_blocked_uploads(
    storage: &Arc<dyn StorageService>,
    sqlite: &Arc<dyn SchedulerStorage>,
    sink: &Arc<dyn BatchSink>,
    egress: &PlatformEgressPolicy,
    phase: &str,
) -> usize {
    let blocked_ids = sink.take_blocked_since_last();
    if blocked_ids.is_empty() {
        return 0;
    }
    let count = blocked_ids.len();
    match storage.retire_pending(&blocked_ids).await {
        Ok(retired) => {
            let consent_state = egress.consent_state_snapshot();
            // Another caller can retire and audit a reported row first.
            for _ in &retired {
                record_event_egress(sqlite, "QueuedUpload", 0, "blocked", &consent_state).await;
            }
            debug!(count, "{phase}: retired policy-blocked upload events");
            count
        }
        Err(e) => {
            warn!(
                err.code = %e.code(),
                count,
                "{phase}: retire of policy-blocked events failed: {e}"
            );
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use chrono::{DateTime, Duration as ChronoDuration, Utc};
    use maekon_core::config::{ExternalDataPolicy, PiiFilterLevel};
    use maekon_core::config_manager::ConfigManager;
    use maekon_core::consent::{ConsentManager, ConsentPermissions};
    use maekon_core::error::CoreError;
    use maekon_core::error_codes::StorageCode;
    use maekon_core::models::ai_summary::AiSummaryArtifact;
    use maekon_core::models::event::{ContextEvent, SystemEvent, SystemEventType};
    use maekon_core::models::suggestion::Suggestion;
    use maekon_core::models::tiered_memory::SegmentSummary;
    use maekon_core::ports::batch_sink::PendingEvent;
    use maekon_storage::sqlite::{storage_event_id, SqliteStorage};
    use parking_lot::Mutex;
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use crate::scheduler::SchedulerConfig;

    struct VecSink {
        items: Mutex<Vec<QueuedUpload>>,
    }

    #[async_trait]
    impl BatchSink for VecSink {
        fn enqueue(&self, item: QueuedUpload) {
            self.items.lock().push(item);
        }
        fn enqueue_many(&self, items: Vec<QueuedUpload>) {
            self.items.lock().extend(items);
        }
        async fn flush(&self) -> Result<Vec<String>, CoreError> {
            Ok(Vec::new())
        }
        fn take_blocked_since_last(&self) -> Vec<String> {
            Vec::new()
        }
    }

    struct ZeroHeadroomSink {
        enqueued: AtomicUsize,
        blocked: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl BatchSink for ZeroHeadroomSink {
        fn enqueue(&self, _item: QueuedUpload) {
            self.enqueued.fetch_add(1, Ordering::SeqCst);
        }
        fn enqueue_many(&self, items: Vec<QueuedUpload>) {
            self.enqueued.fetch_add(items.len(), Ordering::SeqCst);
        }
        async fn flush(&self) -> Result<Vec<String>, CoreError> {
            Ok(Vec::new())
        }
        fn take_blocked_since_last(&self) -> Vec<String> {
            std::mem::take(&mut *self.blocked.lock())
        }
        fn recovery_headroom(&self) -> usize {
            0
        }
    }

    struct FailingMarkStorage {
        inner: Arc<SqliteStorage>,
        fail_mark: AtomicBool,
        /// Another caller retires these ids right after the next pending read.
        retired_after_read: Mutex<Vec<String>>,
    }

    impl FailingMarkStorage {
        fn check_mark(&self) -> Result<(), CoreError> {
            if self.fail_mark.load(Ordering::SeqCst) {
                return Err(CoreError::Storage {
                    code: StorageCode::Failed,
                    message: "injected mark_as_sent failure".to_string(),
                });
            }
            Ok(())
        }
    }

    #[async_trait]
    impl StorageService for FailingMarkStorage {
        async fn save_event(&self, event: &Event) -> Result<(), CoreError> {
            self.inner.save_event(event).await
        }
        async fn save_event_with_upload_provenance(
            &self,
            event: &Event,
            provenance: Option<&UploadProvenance>,
        ) -> Result<bool, CoreError> {
            self.inner
                .save_event_with_upload_provenance(event, provenance)
                .await
        }
        async fn get_events(
            &self,
            from: DateTime<Utc>,
            to: DateTime<Utc>,
            limit: usize,
        ) -> Result<Vec<Event>, CoreError> {
            self.inner.get_events(from, to, limit).await
        }
        async fn get_pending_events(&self, limit: usize) -> Result<Vec<Event>, CoreError> {
            self.inner.get_pending_events(limit).await
        }
        async fn get_pending_events_with_upload_provenance(
            &self,
            limit: usize,
        ) -> Result<Vec<PendingEvent>, CoreError> {
            let page = self
                .inner
                .get_pending_events_with_upload_provenance(limit)
                .await?;
            let ids = std::mem::take(&mut *self.retired_after_read.lock());
            self.inner.mark_as_sent(&ids).await?;
            Ok(page)
        }
        async fn mark_as_sent(&self, event_ids: &[String]) -> Result<(), CoreError> {
            self.check_mark()?;
            self.inner.mark_as_sent(event_ids).await
        }
        async fn retire_pending(&self, event_ids: &[String]) -> Result<Vec<String>, CoreError> {
            self.check_mark()?;
            self.inner.retire_pending(event_ids).await
        }
        async fn enforce_retention(&self) -> Result<usize, CoreError> {
            self.inner.enforce_retention().await
        }
        async fn save_suggestion(&self, suggestion: &Suggestion) -> Result<(), CoreError> {
            self.inner.save_suggestion(suggestion).await
        }
        async fn save_activity_segment(&self, summary: &SegmentSummary) -> Result<(), CoreError> {
            self.inner.save_activity_segment(summary).await
        }
        async fn update_segment_llm_summary(&self, id: &str, text: &str) -> Result<(), CoreError> {
            self.inner.update_segment_llm_summary(id, text).await
        }
        async fn update_segment_ai_summary(
            &self,
            id: &str,
            artifact: &AiSummaryArtifact,
        ) -> Result<(), CoreError> {
            self.inner.update_segment_ai_summary(id, artifact).await
        }
    }

    fn enabled_policy() -> (tempfile::TempDir, ConfigManager, PlatformEgressPolicy) {
        let dir = tempfile::tempdir().expect("tempdir");
        let cm = ConfigManager::with_path(dir.path().join("config.json")).expect("ConfigManager");
        cm.update_with(|cfg| {
            cfg.monitor.upload_enabled = true;
            cfg.tracking_schedule.enabled = false;
            cfg.privacy.auto_exclude_sensitive = false;
            cfg.privacy.excluded_apps.clear();
            cfg.privacy.excluded_title_patterns.clear();
            cfg.privacy.pii_filter_level = PiiFilterLevel::Basic;
            cfg.ai_provider.external_data_policy = ExternalDataPolicy::AllowFiltered;
            Ok(())
        })
        .expect("update config");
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
        let policy = PlatformEgressPolicy::new(&SchedulerConfig {
            upload_enabled: true,
            ..Default::default()
        })
        .with_config_manager(Some(cm.clone()))
        .with_consent_manager(Some(consent));
        (dir, cm, policy)
    }

    fn blocked_audits(storage: &SqliteStorage) -> usize {
        storage
            .recent_egress(200)
            .into_iter()
            .filter(|row| row.disposition == "blocked")
            .count()
    }

    #[tokio::test]
    async fn failing_mark_as_sent_never_emits_false_blocked_audits_or_hides_errors() {
        let (_dir, cm, policy) = enabled_policy();
        cm.update_with(|cfg| {
            cfg.privacy.excluded_apps.push("BlockedApp".to_string());
            Ok(())
        })
        .expect("exclude app");

        let sqlite = Arc::new(SqliteStorage::open_in_memory(30).expect("sqlite"));
        let failing = Arc::new(FailingMarkStorage {
            inner: sqlite.clone(),
            fail_mark: AtomicBool::new(true),
            retired_after_read: Mutex::default(),
        });
        let storage_dyn: Arc<dyn StorageService> = failing.clone();
        let sqlite_dyn: Arc<dyn SchedulerStorage> = sqlite.clone();
        let rec_sink = Arc::new(VecSink {
            items: Mutex::new(Vec::new()),
        });
        let sink_dyn: Arc<dyn BatchSink> = rec_sink.clone();

        let evt = Event::Context(ContextEvent {
            app_name: "BlockedApp".to_string(),
            window_title: "secret".to_string(),
            timestamp: Utc::now(),
            ..Default::default()
        });
        let id = storage_event_id(&evt);
        assert!(sqlite
            .save_event_with_upload_provenance(&evt, None)
            .await
            .expect("save"));

        // 1. Producer retirement failure emits 0 blocked audits and leaves row pending.
        publish_persisted_upload(
            &storage_dyn,
            &sqlite_dyn,
            &sink_dyn,
            &policy,
            id.clone(),
            evt,
            None,
        )
        .await;
        assert_eq!(blocked_audits(&sqlite), 0);
        assert_eq!(
            sqlite.get_pending_events(10).await.expect("pending").len(),
            1
        );

        // 2. Recovery retirement failure returns retired=0 and emits 0 blocked audits.
        assert_eq!(
            reprime_pending_uploads(&storage_dyn, &sqlite_dyn, &sink_dyn, &policy).await,
            (0, 0)
        );
        assert_eq!(blocked_audits(&sqlite), 0);

        // 3. Uploader blocked retirement failure returns 0 and emits 0 blocked audits.
        let pre_blocked = Arc::new(ZeroHeadroomSink {
            enqueued: AtomicUsize::new(0),
            blocked: Mutex::new(vec![id]),
        });
        let pre_dyn: Arc<dyn BatchSink> = pre_blocked.clone();
        assert_eq!(
            retire_blocked_uploads(&storage_dyn, &sqlite_dyn, &pre_dyn, &policy, "sync").await,
            0
        );
        assert_eq!(blocked_audits(&sqlite), 0);

        // 4. Zero headroom skips recovery cleanly without enqueueing or retiring.
        failing.fail_mark.store(false, Ordering::SeqCst);
        assert_eq!(
            reprime_pending_uploads(&storage_dyn, &sqlite_dyn, &pre_dyn, &policy).await,
            (0, 0)
        );
        assert_eq!(pre_blocked.enqueued.load(Ordering::SeqCst), 0);
        assert_eq!(
            sqlite.get_pending_events(10).await.expect("pending").len(),
            1
        );

        // 5. Once storage recovers and headroom > 0, retirement runs once.
        assert_eq!(
            reprime_pending_uploads(&storage_dyn, &sqlite_dyn, &sink_dyn, &policy).await,
            (0, 1)
        );
        assert_eq!(blocked_audits(&sqlite), 1);
        assert!(sqlite
            .get_pending_events(10)
            .await
            .expect("pending")
            .is_empty());
    }

    #[tokio::test]
    async fn blocked_event_retired_by_another_caller_is_not_audited_again() {
        let (_dir, cm, policy) = enabled_policy();
        cm.update_with(|cfg| {
            cfg.privacy.excluded_apps.push("BlockedApp".to_string());
            Ok(())
        })
        .expect("exclude app");

        let sqlite = Arc::new(SqliteStorage::open_in_memory(30).expect("sqlite"));
        let racing = Arc::new(FailingMarkStorage {
            inner: sqlite.clone(),
            fail_mark: AtomicBool::new(false),
            retired_after_read: Mutex::default(),
        });
        let storage_dyn: Arc<dyn StorageService> = racing.clone();
        let sqlite_dyn: Arc<dyn SchedulerStorage> = sqlite.clone();
        let sink_dyn: Arc<dyn BatchSink> = Arc::new(VecSink {
            items: Mutex::new(Vec::new()),
        });
        let mut saved = Vec::new();
        for (age, title) in [
            (3, "first"),
            (2, "the second title is longer"),
            (1, "third"),
        ] {
            let evt = Event::Context(ContextEvent {
                app_name: "BlockedApp".to_string(),
                window_title: title.to_string(),
                timestamp: Utc::now() - ChronoDuration::seconds(age),
                ..Default::default()
            });
            sqlite.save_event(&evt).await.expect("save");
            saved.push((storage_event_id(&evt), evt));
        }
        let (first_id, first) = saved[0].clone();
        let (_, second) = saved[1].clone();
        let (third_id, _) = saved[2].clone();

        // 1. The producer retires two rows after recovery read all three.
        *racing.retired_after_read.lock() = vec![first_id.clone(), third_id.clone()];
        assert_eq!(
            reprime_pending_uploads(&storage_dyn, &sqlite_dyn, &sink_dyn, &policy).await,
            (0, 1)
        );
        let audits = sqlite.recent_egress(10);
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].disposition, "blocked");
        assert_eq!(audits[0].byte_count, egress_byte_count(&second));

        // 2. Recovery retired the row before the producer reached it.
        publish_persisted_upload(
            &storage_dyn,
            &sqlite_dyn,
            &sink_dyn,
            &policy,
            first_id.clone(),
            first,
            None,
        )
        .await;
        assert_eq!(blocked_audits(&sqlite), 1);

        // 3. The uploader reports ids that are already retired.
        let reported: Arc<dyn BatchSink> = Arc::new(ZeroHeadroomSink {
            enqueued: AtomicUsize::new(0),
            blocked: Mutex::new(vec![first_id, third_id]),
        });
        assert_eq!(
            retire_blocked_uploads(&storage_dyn, &sqlite_dyn, &reported, &policy, "sync").await,
            2,
            "a shutdown flush must keep going past a batch that was only blocked"
        );
        assert_eq!(blocked_audits(&sqlite), 1);
    }

    #[tokio::test]
    async fn backlog_exceeding_reprime_page_limit_recovers_sequentially_across_pages() {
        let (dir, _cm, policy) = enabled_policy();
        let sqlite =
            Arc::new(SqliteStorage::open(&dir.path().join("pages.db"), 30, None).expect("db"));

        let total = REPRIME_LIMIT + 5;
        let base_ts = Utc::now() - ChronoDuration::seconds(total as i64);
        let events: Vec<Event> = (0..total)
            .map(|idx| {
                Event::System(SystemEvent {
                    event_id: uuid::Uuid::new_v4(),
                    event_type: SystemEventType::MetricsUpdate,
                    timestamp: base_ts + ChronoDuration::milliseconds(idx as i64),
                    data: serde_json::json!({ "page_seq": idx }),
                })
            })
            .collect();
        let expected_ids: HashSet<String> = events.iter().map(storage_event_id).collect();
        sqlite.save_events_batch(&events).expect("seed > 1 page");

        let storage_dyn: Arc<dyn StorageService> = sqlite.clone();
        let sqlite_dyn: Arc<dyn SchedulerStorage> = sqlite.clone();
        let sink = Arc::new(VecSink {
            items: Mutex::new(Vec::new()),
        });
        let sink_dyn: Arc<dyn BatchSink> = sink.clone();

        // Page 1 is strictly bounded at REPRIME_LIMIT.
        assert_eq!(
            reprime_pending_uploads(&storage_dyn, &sqlite_dyn, &sink_dyn, &policy).await,
            (REPRIME_LIMIT, 0)
        );
        let page1_ids: Vec<String> = std::mem::take(&mut *sink.items.lock())
            .into_iter()
            .map(|q| q.storage_id)
            .collect();
        sqlite.mark_as_sent(&page1_ids).await.expect("mark page 1");

        // Page 2 recovers the exact remaining 5 rows.
        assert_eq!(
            reprime_pending_uploads(&storage_dyn, &sqlite_dyn, &sink_dyn, &policy).await,
            (5, 0)
        );
        let page2_ids: Vec<String> = std::mem::take(&mut *sink.items.lock())
            .into_iter()
            .map(|q| q.storage_id)
            .collect();
        sqlite.mark_as_sent(&page2_ids).await.expect("mark page 2");

        let all_recovered: HashSet<String> = page1_ids.into_iter().chain(page2_ids).collect();
        assert_eq!(all_recovered, expected_ids);
        assert!(sqlite
            .get_pending_events(10)
            .await
            .expect("pending")
            .is_empty());
    }
}
