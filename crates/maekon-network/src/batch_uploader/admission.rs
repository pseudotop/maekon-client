//! Active storage-ID deduplication, in-flight leases, and bounded recovery
//! headroom for [`super::BatchUploader`].

use parking_lot::Mutex;
use std::collections::HashSet;

/// Tracks every `storage_id` currently queued or in-flight/retrying in a
/// `BatchUploader` so DB backlog recovery and concurrent producers never
/// admit duplicate queue copies for an already-active row.
#[derive(Default)]
pub(super) struct ActiveUploads {
    pub(super) ids: Mutex<HashSet<String>>,
}

pub(super) struct InFlightLease<'a> {
    pub(super) tracker: &'a ActiveUploads,
    pub(super) ids: Vec<String>,
}

impl Drop for InFlightLease<'_> {
    fn drop(&mut self) {
        let mut guard = self.tracker.ids.lock();
        for id in &self.ids {
            guard.remove(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::BatchUploader;
    use crate::error::NetworkError;
    use maekon_core::error::CoreError;
    use maekon_core::error_codes::{AuthCode, NetworkCode};
    use maekon_core::models::event::{ContextEvent, Event, EventBatch};
    use maekon_core::models::suggestion::SuggestionFeedback;
    use maekon_core::ports::api_client::{ApiClient, SessionCreateResponse};
    use maekon_core::ports::batch_sink::{
        BatchSink, QueuedUpload, UploadDecision, UploadProvenance,
    };
    use parking_lot::Mutex;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use tokio::sync::Notify;

    type ReplyFn = Box<dyn FnOnce(&EventBatch) -> Result<(), CoreError> + Send>;

    struct ScriptedClient {
        batches: Mutex<Vec<EventBatch>>,
        replies: Mutex<VecDeque<ReplyFn>>,
        entered: Option<Arc<Notify>>,
        release: Option<Arc<Notify>>,
    }

    impl ScriptedClient {
        fn new(replies: Vec<ReplyFn>) -> Self {
            Self {
                batches: Mutex::new(Vec::new()),
                replies: Mutex::new(replies.into()),
                entered: None,
                release: None,
            }
        }

        fn gated(entered: Arc<Notify>, release: Arc<Notify>, replies: Vec<ReplyFn>) -> Self {
            Self {
                batches: Mutex::new(Vec::new()),
                replies: Mutex::new(replies.into()),
                entered: Some(entered),
                release: Some(release),
            }
        }
    }

    #[async_trait::async_trait]
    impl ApiClient for ScriptedClient {
        async fn create_session(
            &self,
            client_id: &str,
        ) -> Result<SessionCreateResponse, CoreError> {
            Ok(SessionCreateResponse {
                session_id: format!("sess_{client_id}"),
                user_id: "u".to_string(),
                client_id: client_id.to_string(),
                capabilities: Vec::new(),
            })
        }

        async fn end_session(&self, _session_id: &str) -> Result<(), CoreError> {
            Ok(())
        }

        async fn upload_batch(&self, batch: &EventBatch) -> Result<(), CoreError> {
            self.batches.lock().push(batch.clone());
            if let Some(ref entered) = self.entered {
                entered.notify_one();
            }
            if let Some(ref release) = self.release {
                release.notified().await;
            }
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

    fn item(id: &str) -> QueuedUpload {
        QueuedUpload {
            storage_id: id.to_string(),
            event: Event::Context(ContextEvent {
                app_name: "Editor".to_string(),
                window_title: format!("title-{id}"),
                ..Default::default()
            }),
            provenance: None,
        }
    }

    fn net_err(msg: &str) -> CoreError {
        CoreError::Network {
            code: NetworkCode::Generic,
            message: msg.to_string(),
        }
    }

    #[test]
    fn duplicate_enqueue_and_enqueue_many_do_not_grow_or_evict_queue() {
        let client = Arc::new(ScriptedClient::new(Vec::new()));
        let uploader =
            BatchUploader::new(client, "sess_dedup".to_string(), 10, 0).with_max_queue_size(2);
        let sink: &dyn BatchSink = &uploader;

        sink.enqueue(item("id-1"));
        sink.enqueue(item("id-2"));
        assert_eq!(uploader.queue_size(), 2);
        assert!(sink.contains_pending("id-1"));
        assert!(sink.contains_pending("id-2"));

        // Duplicate admission must neither push nor evict oldest valid entry.
        sink.enqueue(item("id-1"));
        sink.enqueue_many(vec![item("id-2"), item("id-1")]);
        assert_eq!(uploader.queue_size(), 2);
        assert_eq!(uploader.total_dropped(), 0);
        assert!(sink.contains_pending("id-1"));
        assert!(sink.contains_pending("id-2"));

        // Intra-batch duplicates in enqueue_many admit only one copy.
        let uploader2 = BatchUploader::new(
            Arc::new(ScriptedClient::new(Vec::new())),
            "sess_batch_dedup".to_string(),
            10,
            0,
        );
        let sink2: &dyn BatchSink = &uploader2;
        sink2.enqueue_many(vec![item("dup"), item("dup"), item("fresh")]);
        assert_eq!(uploader2.queue_size(), 2);
        assert!(sink2.contains_pending("dup"));
        assert!(sink2.contains_pending("fresh"));
    }

    #[test]
    fn overflow_drop_releases_evicted_id_for_future_recovery() {
        let client = Arc::new(ScriptedClient::new(Vec::new()));
        let uploader =
            BatchUploader::new(client, "sess_evict".to_string(), 10, 0).with_max_queue_size(2);
        let sink: &dyn BatchSink = &uploader;

        sink.enqueue(item("old-1"));
        sink.enqueue(item("keep-2"));
        sink.enqueue(item("new-3"));
        assert_eq!(uploader.queue_size(), 2);
        assert_eq!(uploader.total_dropped(), 1);
        assert!(
            !sink.contains_pending("old-1"),
            "evicted oldest row must be released so DB recovery can re-admit it"
        );
        assert!(sink.contains_pending("keep-2"));
        assert!(sink.contains_pending("new-3"));

        // Evicted id can be re-admitted cleanly once evicted.
        sink.enqueue(item("old-1"));
        assert!(sink.contains_pending("old-1"));
        assert!(!sink.contains_pending("keep-2"));
    }

    #[test]
    fn recovery_headroom_stays_strictly_below_warn_ratio() {
        let client = Arc::new(ScriptedClient::new(Vec::new()));
        for (max_q, expected_empty) in [
            (0, 0),
            (1, 0),
            (2, 1),
            (4, 3),
            (5, 3),
            (10, 7),
            (10_000, 7_999),
        ] {
            let uploader = BatchUploader::new(client.clone(), "sess_hr".to_string(), 10, 0)
                .with_max_queue_size(max_q);
            let sink: &dyn BatchSink = &uploader;
            assert_eq!(
                sink.recovery_headroom(),
                expected_empty,
                "max_queue_size={max_q}"
            );
        }

        let uploader =
            BatchUploader::new(client, "sess_hr_fill".to_string(), 10, 0).with_max_queue_size(10);
        let sink: &dyn BatchSink = &uploader;
        let headroom = sink.recovery_headroom();
        assert_eq!(headroom, 7);
        for idx in 0..headroom {
            sink.enqueue(item(&format!("fill-{idx}")));
        }
        assert_eq!(sink.recovery_headroom(), 0);
        assert_eq!(uploader.queue_size(), 7);
        assert!(
            !uploader.pressure_warned.load(Ordering::Relaxed),
            "filling up to recovery_headroom must stay below 80% pressure warning"
        );
        // One more item crosses 80% (8/10) and trips the warning flag.
        sink.enqueue(item("cross-warn"));
        assert!(uploader.pressure_warned.load(Ordering::Relaxed));
        assert_eq!(sink.recovery_headroom(), 0);
    }

    #[tokio::test]
    async fn in_flight_retry_requeue_block_upload_and_cancel_transitions_are_exact() {
        // 1. In-flight flush blocks duplicate admission, then releases on Ok.
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let client = Arc::new(ScriptedClient::gated(
            entered.clone(),
            release.clone(),
            Vec::new(),
        ));
        let uploader = Arc::new(
            BatchUploader::new(client.clone(), "sess_inflight".to_string(), 10, 0)
                .with_max_queue_size(10),
        );
        let sink: Arc<dyn BatchSink> = uploader.clone();
        sink.enqueue(item("inflight-1"));
        assert_eq!(sink.recovery_headroom(), 6);

        let flush_sink = sink.clone();
        let flush_task = tokio::spawn(async move { flush_sink.flush().await });
        entered.notified().await;

        assert!(
            sink.contains_pending("inflight-1"),
            "in-flight item must stay tracked while upload_batch awaits"
        );
        assert_eq!(
            sink.recovery_headroom(),
            6,
            "in-flight item must still count against recovery headroom"
        );
        // Concurrent recovery/producer cannot insert a duplicate copy while in-flight.
        sink.enqueue(item("inflight-1"));
        assert_eq!(uploader.queue_size(), 0);

        release.notify_one();
        let sent = flush_task
            .await
            .expect("join")
            .expect("in-flight flush succeeds");
        assert_eq!(sent, vec!["inflight-1".to_string()]);
        assert!(
            !sink.contains_pending("inflight-1"),
            "uploaded id must be released so a failed mark_as_sent can recover later"
        );
        assert_eq!(sink.recovery_headroom(), 7);

        // 2. Cancelled in-flight flush releases lease cleanly via Drop.
        let entered2 = Arc::new(Notify::new());
        let release2 = Arc::new(Notify::new());
        let cancel_uploader = Arc::new(BatchUploader::new(
            Arc::new(ScriptedClient::gated(
                entered2.clone(),
                release2,
                Vec::new(),
            )),
            "sess_cancel".to_string(),
            10,
            0,
        ));
        let cancel_sink: Arc<dyn BatchSink> = cancel_uploader.clone();
        cancel_sink.enqueue(item("cancel-1"));
        let task_sink = cancel_sink.clone();
        let handle = tokio::spawn(async move { task_sink.flush().await });
        entered2.notified().await;
        assert!(cancel_sink.contains_pending("cancel-1"));
        handle.abort();
        let _ = handle.await;
        assert!(
            !cancel_sink.contains_pending("cancel-1"),
            "aborting flush must release in-flight id"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn retrying_requeued_blocked_and_permanent_4xx_maintain_exact_active_set() {
        let allow_retry = Arc::new(AtomicBool::new(false));
        let allow_for_policy = allow_retry.clone();
        let client = Arc::new(ScriptedClient::new(vec![
            Box::new(|_| Err(net_err("transient 1"))),
            Box::new(|_| Err(net_err("transient 2"))),
            Box::new(|_| {
                Err(CoreError::Auth {
                    code: AuthCode::Failed,
                    message: "permanent 401".to_string(),
                })
            }),
        ]));
        let uploader = BatchUploader::new(client.clone(), "sess_states".to_string(), 10, 1)
            .with_upload_policy(Arc::new(
                move |id: &str, _: &mut Event, _: Option<&UploadProvenance>| match id {
                    "blk-id" => UploadDecision::Block,
                    "def-id" if !allow_for_policy.load(Ordering::SeqCst) => UploadDecision::Defer,
                    _ => UploadDecision::Allow,
                },
            ));
        let sink: &dyn BatchSink = &uploader;

        sink.enqueue_many(vec![item("retry-id"), item("blk-id"), item("def-id")]);
        let err = uploader.flush().await.unwrap_err();
        assert!(
            matches!(err, NetworkError::Core(CoreError::Network { .. })),
            "expected retry exhaustion network error, got: {err:?}"
        );
        assert_eq!(sink.take_blocked_since_last(), vec!["blk-id".to_string()]);
        assert!(
            !sink.contains_pending("blk-id"),
            "policy-blocked id must be released from active set"
        );
        assert!(
            sink.contains_pending("retry-id"),
            "failed requeued id must remain active"
        );
        assert!(
            sink.contains_pending("def-id"),
            "deferred requeued id must remain active"
        );

        // Attempting duplicate enqueue of requeued/deferred ids must be ignored.
        sink.enqueue(item("retry-id"));
        sink.enqueue(item("def-id"));
        assert_eq!(uploader.queue_size(), 2);

        // Next flush hits permanent 401 on retry-id (def-id still deferred):
        // retry-id must be released; def-id stays active.
        let err2 = uploader.flush().await.unwrap_err();
        assert!(
            matches!(err2, NetworkError::Core(CoreError::Auth { .. })),
            "expected permanent 401 error, got: {err2:?}"
        );
        assert!(
            !sink.contains_pending("retry-id"),
            "permanent 4xx dropped id must be released from active set"
        );
        assert!(sink.contains_pending("def-id"));

        // Re-allow def-id and flush to completion.
        allow_retry.store(true, Ordering::SeqCst);
        let sent = sink.flush().await.expect("final flush succeeds");
        assert_eq!(sent, vec!["def-id".to_string()]);
        assert!(!sink.contains_pending("def-id"));
    }

    #[test]
    fn with_max_queue_size_builder_and_stats() {
        let client = Arc::new(ScriptedClient::new(Vec::new()));
        let uploader = BatchUploader::new(client.clone(), "sess_builder".to_string(), 100, 3)
            .with_max_queue_size(500);
        assert_eq!(uploader.max_queue_size(), 500);

        let uploader2 =
            BatchUploader::new(client, "sess_stats2".to_string(), 50, 3).with_max_queue_size(2000);
        assert_eq!(uploader2.stats().max_queue_size, 2000);
    }

    #[test]
    fn concurrent_enqueue_respects_capacity() {
        use std::sync::atomic::AtomicUsize;
        use std::thread;

        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let client = Arc::new(ScriptedClient::new(Vec::new()));
        let uploader = Arc::new(
            BatchUploader::new(client, "sess_concurrent_bp".to_string(), 100, 3)
                .with_max_queue_size(100),
        );

        let mut handles = vec![];
        for _ in 0..10 {
            let uploader = Arc::clone(&uploader);
            handles.push(thread::spawn(move || {
                for _ in 0..100 {
                    let n = SEQ.fetch_add(1, Ordering::Relaxed);
                    uploader.enqueue(item(&format!("conc-{n}")));
                }
            }));
        }
        for h in handles {
            h.join().expect("thread join");
        }
        assert!(
            uploader.queue_size() <= 150,
            "queue_size {} should be near max_queue_size 100",
            uploader.queue_size()
        );
    }
}
