//! Per-attempt live upload policy partitioning for [`super::BatchUploader`].

use maekon_core::models::event::Event;
use maekon_core::ports::batch_sink::{QueuedUpload, UploadDecision, UploadPolicy};

pub(super) struct AttemptPartition {
    pub(super) allowed_items: Vec<QueuedUpload>,
    pub(super) wire_events: Vec<Event>,
    pub(super) blocked_ids: Vec<String>,
    pub(super) deferred_items: Vec<QueuedUpload>,
}

impl AttemptPartition {
    pub(super) fn defer_all(items: Vec<QueuedUpload>) -> Self {
        Self {
            allowed_items: Vec::new(),
            wire_events: Vec::new(),
            blocked_ids: Vec::new(),
            deferred_items: items,
        }
    }
}

/// Evaluate each queued item against the live `UploadPolicy` using a fresh
/// payload clone so the queued item's original `storage_id`, `event`, and
/// `provenance` remain intact for retries and requeueing.
pub(super) fn partition_for_attempt(
    items: Vec<QueuedUpload>,
    policy: Option<&dyn UploadPolicy>,
) -> AttemptPartition {
    let mut allowed_items = Vec::with_capacity(items.len());
    let mut wire_events = Vec::with_capacity(items.len());
    let mut blocked_ids = Vec::new();
    let mut deferred_items = Vec::new();

    for item in items {
        let Some(policy) = policy else {
            wire_events.push(item.event.clone());
            allowed_items.push(item);
            continue;
        };

        let mut payload = item.event.clone();
        match policy.evaluate(&item.storage_id, &mut payload, item.provenance.as_ref()) {
            UploadDecision::Allow => {
                wire_events.push(payload);
                allowed_items.push(item);
            }
            UploadDecision::Block => {
                blocked_ids.push(item.storage_id);
            }
            UploadDecision::Defer => {
                deferred_items.push(item);
            }
        }
    }

    AttemptPartition {
        allowed_items,
        wire_events,
        blocked_ids,
        deferred_items,
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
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
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    type ScriptedReply = Box<dyn FnOnce(&EventBatch) -> Result<(), CoreError> + Send>;

    struct ScriptedApiClient {
        batches: Mutex<Vec<EventBatch>>,
        replies: Mutex<VecDeque<ScriptedReply>>,
    }

    impl ScriptedApiClient {
        fn new(replies: Vec<ScriptedReply>) -> Self {
            Self {
                batches: Mutex::new(Vec::new()),
                replies: Mutex::new(replies.into()),
            }
        }

        fn batches(&self) -> Vec<EventBatch> {
            self.batches.lock().clone()
        }
    }

    #[async_trait::async_trait]
    impl ApiClient for ScriptedApiClient {
        async fn create_session(
            &self,
            client_id: &str,
        ) -> Result<SessionCreateResponse, CoreError> {
            Ok(SessionCreateResponse {
                session_id: format!("sess_{client_id}"),
                user_id: "user_1".to_string(),
                client_id: client_id.to_string(),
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
                Some(handler) => handler(batch),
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

    fn context_item(id: &str, app: &str, title: &str, with_proof: bool) -> QueuedUpload {
        let event = Event::Context(ContextEvent {
            app_name: app.to_string(),
            window_title: title.to_string(),
            ..Default::default()
        });
        let provenance = with_proof.then(|| {
            UploadProvenance::new(id, &event, [0x42; 32], true, true).expect("bound proof")
        });
        QueuedUpload {
            storage_id: id.to_string(),
            event,
            provenance,
        }
    }

    fn network_err(msg: &str) -> CoreError {
        CoreError::Network {
            code: NetworkCode::Generic,
            message: msg.to_string(),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn mixed_batch_sends_only_sanitized_allowed_and_separates_blocked_and_deferred() {
        let client = Arc::new(ScriptedApiClient::new(Vec::new()));
        let policy = Arc::new(
            |storage_id: &str, event: &mut Event, provenance: Option<&UploadProvenance>| {
                if let Some(proof) = provenance {
                    assert!(
                        proof.is_bound_to(storage_id, event),
                        "policy must receive proof bound to original queued payload"
                    );
                }
                match storage_id {
                    "allow-known" => {
                        assert!(provenance.is_some());
                        if let Event::Context(ctx) = event {
                            ctx.window_title = "[REDACTED]".into();
                        }
                        UploadDecision::Allow
                    }
                    "allow-unknown" => {
                        assert!(provenance.is_none());
                        UploadDecision::Allow
                    }
                    "block-item" => UploadDecision::Block,
                    "defer-item" => UploadDecision::Defer,
                    other => panic!("unexpected storage_id: {other}"),
                }
            },
        );
        let uploader = BatchUploader::new(client.clone(), "sess_mixed".into(), 10, 0)
            .with_dynamic_batch(false)
            .with_upload_policy(policy);
        let sink: Arc<dyn BatchSink> = Arc::new(uploader);

        sink.enqueue_many(vec![
            context_item("allow-known", "Editor", "raw-known", true),
            context_item("block-item", "Secret", "raw-block", true),
            context_item("defer-item", "Notes", "raw-defer", true),
            context_item("allow-unknown", "Browser", "raw-unknown", false),
        ]);

        let uploaded = sink.flush().await.expect("mixed flush must succeed");
        assert_eq!(
            uploaded,
            vec!["allow-known".to_string(), "allow-unknown".to_string()]
        );
        assert_eq!(
            sink.take_blocked_since_last(),
            vec!["block-item".to_string()]
        );
        assert!(sink.take_blocked_since_last().is_empty());

        let batches = client.batches();
        assert_eq!(batches.len(), 1);
        let titles: Vec<&str> = batches[0]
            .events
            .iter()
            .map(|e| match e {
                Event::Context(ctx) => ctx.window_title.as_str(),
                other => panic!("expected Context event, got {other:?}"),
            })
            .collect();
        assert_eq!(titles, vec!["[REDACTED]", "raw-unknown"]);

        let wire_json = serde_json::to_string(&batches[0]).expect("serialize batch");
        for marker in [
            "raw-known",
            "raw-block",
            "raw-defer",
            "upload_provenance",
            "event_fingerprint",
            "title_policy_fingerprint",
        ] {
            assert!(
                !wire_json.contains(marker),
                "wire batch leaked forbidden marker {marker}: {wire_json}"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn all_blocked_batch_never_calls_transport_or_marks_upload_healthy() {
        let client = Arc::new(ScriptedApiClient::new(Vec::new()));
        let health = Arc::new(AtomicBool::new(false));
        let mut uploader = BatchUploader::new(client.clone(), "sess_block_only".into(), 10, 0)
            .with_health_flag(health.clone())
            .with_upload_policy(Arc::new(
                |_: &str, _: &mut Event, _: Option<&UploadProvenance>| UploadDecision::Block,
            ));

        // Also put the breaker into HalfOpen to verify probe release without false health.
        let fast_breaker = CircuitBreaker::new(CircuitBreakerConfig {
            failure_threshold: 1,
            initial_cooldown: Duration::from_millis(20),
            max_cooldown: Duration::from_millis(100),
            half_open_probes: 1,
        });
        fast_breaker.record_failure();
        std::thread::sleep(Duration::from_millis(30));
        uploader.circuit_breaker = fast_breaker;

        uploader.enqueue(context_item("blk-1", "Vault", "secret", true));
        uploader.enqueue(context_item("blk-2", "Vault", "secret-2", false));

        let uploaded = uploader
            .flush()
            .await
            .expect("block-only flush returns Ok([])");
        assert!(uploaded.is_empty());
        assert_eq!(
            uploader.take_blocked_since_last(),
            vec!["blk-1".to_string(), "blk-2".to_string()]
        );
        assert_eq!(uploader.queue_size(), 0);
        assert!(client.batches().is_empty());
        assert!(
            !health.load(Ordering::Relaxed),
            "block-only flush must not set last_upload_ok = true"
        );
        assert!(
            matches!(uploader.circuit_breaker.check(), CircuitState::Closed),
            "HalfOpen probe must be released when policy empties attempt 0"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn deferred_items_stay_queued_with_original_provenance_and_resume_later() {
        let allow_now = Arc::new(AtomicBool::new(false));
        let allow_for_policy = Arc::clone(&allow_now);
        let saw_provenance = Arc::new(AtomicUsize::new(0));
        let saw_for_policy = Arc::clone(&saw_provenance);

        let client = Arc::new(ScriptedApiClient::new(Vec::new()));
        let uploader = BatchUploader::new(client.clone(), "sess_defer".into(), 10, 0)
            .with_upload_policy(Arc::new(
                move |storage_id: &str,
                      event: &mut Event,
                      provenance: Option<&UploadProvenance>| {
                    let proof = provenance.expect("deferred item must keep original provenance");
                    assert!(proof.is_bound_to(storage_id, event));
                    saw_for_policy.fetch_add(1, Ordering::SeqCst);
                    if allow_for_policy.load(Ordering::SeqCst) {
                        UploadDecision::Allow
                    } else {
                        UploadDecision::Defer
                    }
                },
            ));

        uploader.enqueue(context_item("def-1", "Editor", "draft", true));
        let first = uploader
            .flush()
            .await
            .expect("initial defer returns Ok([])");
        assert!(first.is_empty());
        assert!(uploader.take_blocked_since_last().is_empty());
        assert_eq!(uploader.queue_size(), 1);
        assert!(client.batches().is_empty());

        allow_now.store(true, Ordering::SeqCst);
        let resumed = uploader
            .flush()
            .await
            .expect("resumed flush uploads deferred item");
        assert_eq!(resumed, vec!["def-1".to_string()]);
        assert_eq!(uploader.queue_size(), 0);
        assert_eq!(client.batches().len(), 1);
        assert_eq!(saw_provenance.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn retry_barrier_re_evaluates_policy_excludes_newly_blocked_and_resanitizes_kept() {
        let restricted = Arc::new(AtomicBool::new(false));
        let restricted_for_fail = Arc::clone(&restricted);
        let restricted_for_policy = Arc::clone(&restricted);

        let client = Arc::new(ScriptedApiClient::new(vec![
            Box::new(move |batch| {
                assert_eq!(
                    batch.events.len(),
                    2,
                    "attempt 0 sees both initially allowed items"
                );
                restricted_for_fail.store(true, Ordering::SeqCst);
                Err(network_err("transient attempt 0"))
            }),
            Box::new(|batch| {
                assert_eq!(
                    batch.events.len(),
                    1,
                    "retry must exclude newly blocked item"
                );
                let Event::Context(ctx) = &batch.events[0] else {
                    panic!("expected Context event");
                };
                assert_eq!(ctx.app_name, "KeepApp");
                assert_eq!(ctx.window_title, "strict-redacted");
                Ok(())
            }),
        ]));

        let uploader = BatchUploader::new(client.clone(), "sess_retry_filter".into(), 10, 1)
            .with_upload_policy(Arc::new(
                move |storage_id: &str,
                      event: &mut Event,
                      provenance: Option<&UploadProvenance>| {
                    let proof = provenance.expect("original proof survives to retry");
                    assert!(
                        proof.is_bound_to(storage_id, event),
                        "attempt 0 payload mutation must never contaminate queued item"
                    );
                    let is_restricted = restricted_for_policy.load(Ordering::SeqCst);
                    if is_restricted && storage_id == "drop-on-retry" {
                        return UploadDecision::Block;
                    }
                    if let Event::Context(ctx) = event {
                        ctx.window_title = if is_restricted {
                            "strict-redacted".into()
                        } else {
                            "basic-masked".into()
                        };
                    }
                    UploadDecision::Allow
                },
            ));

        uploader.enqueue(context_item(
            "keep-on-retry",
            "KeepApp",
            "original-keep",
            true,
        ));
        uploader.enqueue(context_item(
            "drop-on-retry",
            "DropApp",
            "original-drop",
            true,
        ));

        let uploaded = uploader
            .flush()
            .await
            .expect("retry succeeds with kept item");
        assert_eq!(uploaded, vec!["keep-on-retry".to_string()]);
        assert_eq!(
            uploader.take_blocked_since_last(),
            vec!["drop-on-retry".to_string()]
        );
        assert_eq!(uploader.queue_size(), 0);
        assert_eq!(client.batches().len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn retry_becoming_deferred_preserves_queue_and_surfaces_prior_transport_failure() {
        let deferred = Arc::new(AtomicBool::new(false));
        let deferred_for_fail = Arc::clone(&deferred);
        let deferred_for_policy = Arc::clone(&deferred);
        let health = Arc::new(AtomicBool::new(true));

        let client = Arc::new(ScriptedApiClient::new(vec![Box::new(move |_| {
            deferred_for_fail.store(true, Ordering::SeqCst);
            Err(network_err("attempt 0 timeout"))
        })]));

        let mut uploader = BatchUploader::new(client.clone(), "sess_retry_defer".into(), 10, 1)
            .with_health_flag(health.clone())
            .with_upload_policy(Arc::new(
                move |storage_id: &str,
                      event: &mut Event,
                      provenance: Option<&UploadProvenance>| {
                    assert!(provenance.is_none());
                    assert_eq!(storage_id, "defer-after-fail");
                    if let Event::Context(ctx) = event {
                        assert_eq!(ctx.window_title, "original-title");
                    }
                    if deferred_for_policy.load(Ordering::SeqCst) {
                        UploadDecision::Defer
                    } else {
                        UploadDecision::Allow
                    }
                },
            ));

        let fast_breaker = CircuitBreaker::new(CircuitBreakerConfig {
            failure_threshold: 1,
            initial_cooldown: Duration::from_millis(20),
            max_cooldown: Duration::from_millis(200),
            half_open_probes: 1,
        });
        fast_breaker.record_failure();
        std::thread::sleep(Duration::from_millis(30));
        uploader.circuit_breaker = fast_breaker;

        uploader.enqueue(context_item(
            "defer-after-fail",
            "Editor",
            "original-title",
            false,
        ));

        let err = uploader.flush().await.unwrap_err();
        assert!(
            matches!(err, NetworkError::Core(CoreError::Network { ref message, .. }) if message == "attempt 0 timeout"),
            "must preserve prior retryable transport error, got: {err:?}"
        );
        assert_eq!(
            client.batches().len(),
            1,
            "deferred retry must not call transport"
        );
        assert_eq!(uploader.queue_size(), 1, "deferred item must stay queued");
        assert!(uploader.take_blocked_since_last().is_empty());
        assert!(!health.load(Ordering::Relaxed));
        assert_eq!(uploader.failed_batches(), 1);
        assert!(
            matches!(uploader.circuit_breaker.check(), CircuitState::Open { .. }),
            "HalfOpen probe failure must re-open breaker, never falsely close it"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn unknown_item_allowed_unconstrained_then_blocked_on_retry_without_laundering() {
        let title_restricted = Arc::new(AtomicBool::new(false));
        let restrict_on_fail = Arc::clone(&title_restricted);
        let restrict_for_policy = Arc::clone(&title_restricted);
        let seen_provenance_count = Arc::new(AtomicUsize::new(0));
        let seen_for_policy = Arc::clone(&seen_provenance_count);

        let client = Arc::new(ScriptedApiClient::new(vec![Box::new(move |_| {
            restrict_on_fail.store(true, Ordering::SeqCst);
            Err(network_err("attempt 0 drop"))
        })]));

        let uploader = BatchUploader::new(client.clone(), "sess_unknown_retry".into(), 10, 1)
            .with_upload_policy(Arc::new(
                move |_: &str, _: &mut Event, provenance: Option<&UploadProvenance>| {
                    if provenance.is_some() {
                        seen_for_policy.fetch_add(1, Ordering::SeqCst);
                    }
                    if restrict_for_policy.load(Ordering::SeqCst) && provenance.is_none() {
                        UploadDecision::Block
                    } else {
                        UploadDecision::Allow
                    }
                },
            ));

        uploader.enqueue(context_item("unknown-1", "Editor", "benign [EMAIL]", false));

        let err = uploader.flush().await.unwrap_err();
        assert!(
            matches!(err, NetworkError::Core(CoreError::Network { ref message, .. }) if message == "attempt 0 drop"),
            "must preserve attempt 0 failure when retry blocks all remaining items, got: {err:?}"
        );
        assert_eq!(client.batches().len(), 1);
        assert_eq!(seen_provenance_count.load(Ordering::SeqCst), 0);
        assert_eq!(uploader.queue_size(), 0);
        assert_eq!(
            uploader.take_blocked_since_last(),
            vec!["unknown-1".to_string()]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn permanent_4xx_drops_only_allowed_count_preserving_blocked_and_deferred() {
        let client = Arc::new(ScriptedApiClient::new(vec![Box::new(|batch| {
            assert_eq!(batch.events.len(), 1);
            Err(CoreError::Auth {
                code: AuthCode::Failed,
                message: "permanent 401".into(),
            })
        })]));

        let uploader = BatchUploader::new(client.clone(), "sess_perm_mixed".into(), 10, 2)
            .with_upload_policy(Arc::new(
                |storage_id: &str, _: &mut Event, _: Option<&UploadProvenance>| match storage_id {
                    "allow-1" => UploadDecision::Allow,
                    "block-1" => UploadDecision::Block,
                    "defer-1" => UploadDecision::Defer,
                    other => panic!("unexpected id: {other}"),
                },
            ));

        uploader.enqueue_many(vec![
            context_item("allow-1", "Editor", "a", true),
            context_item("block-1", "Secret", "b", true),
            context_item("defer-1", "Notes", "c", true),
        ]);

        let err = uploader.flush().await.unwrap_err();
        assert!(
            matches!(err, NetworkError::Core(CoreError::Auth { .. })),
            "expected permanent Auth error, got: {err:?}"
        );
        assert_eq!(uploader.total_dropped(), 1);
        assert_eq!(uploader.queue_size(), 1);
        assert_eq!(
            uploader.take_blocked_since_last(),
            vec!["block-1".to_string()]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn retry_suppressed_by_schedule_predicate_requeues_and_preserves_error() {
        let suppressed = Arc::new(AtomicBool::new(false));
        let suppress_on_fail = Arc::clone(&suppressed);
        let suppress_for_pred = Arc::clone(&suppressed);

        let client = Arc::new(ScriptedApiClient::new(vec![Box::new(move |_| {
            suppress_on_fail.store(true, Ordering::SeqCst);
            Err(network_err("attempt 0 before schedule mute"))
        })]));

        let uploader = BatchUploader::new(client.clone(), "sess_retry_suppr".into(), 10, 1)
            .with_suppression_predicate(Arc::new(move || suppress_for_pred.load(Ordering::SeqCst)));

        uploader.enqueue(context_item("suppr-1", "Editor", "draft", true));
        let err = uploader.flush().await.unwrap_err();
        assert!(
            matches!(err, NetworkError::Core(CoreError::Network { ref message, .. }) if message == "attempt 0 before schedule mute"),
            "suppressed retry must preserve prior network error, got: {err:?}"
        );
        assert_eq!(client.batches().len(), 1);
        assert_eq!(uploader.queue_size(), 1);
        assert!(uploader.take_blocked_since_last().is_empty());
    }

    #[test]
    fn requeue_items_enforces_exact_queue_capacity_boundary() {
        let client = Arc::new(ScriptedApiClient::new(Vec::new()));
        let uploader = BatchUploader::new(client, "sess_cap".into(), 10, 0).with_max_queue_size(3);

        uploader.enqueue(context_item("e1", "Editor", "t1", false));
        uploader.requeue_items(vec![
            context_item("e2", "Editor", "t2", false),
            context_item("e3", "Editor", "t3", false),
        ]);
        assert_eq!(uploader.queue_size(), 3);
        assert_eq!(
            uploader.total_dropped(),
            0,
            "filling exact capacity must not drop oldest items"
        );

        uploader.requeue_items(vec![context_item("e4", "Editor", "t4", false)]);
        assert_eq!(uploader.queue_size(), 3);
        assert_eq!(
            uploader.total_dropped(),
            1,
            "exceeding capacity by 1 must drop exactly 1 oldest item"
        );
    }
}
