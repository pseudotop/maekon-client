//! Latest-only event inference. The monitor never waits for an analysis slot.
use std::{
    future::Future,
    pin::Pin,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use maekon_core::{
    config_manager::ConfigManager,
    error::CoreError,
    ports::{
        consent_manager::ConsentManagerPort,
        vision::{capture_denied, CaptureAccess, CaptureGuard, CapturePermit},
    },
};
use parking_lot::Mutex;
use tokio::{sync::watch, time::Instant as Deadline};

use super::super::super::analysis_invocation_guard::AnalysisGrant;

// Include time waiting for OCR and the worker in the sample age. The execution
// budget also covers provider setup and publication, not only the network call.
const MAX_SAMPLE_AGE: Duration = Duration::from_secs(30);
const JOB_BUDGET: Duration = Duration::from_secs(15);

struct EventGuard {
    origin: CapturePermit,
    grant: AnalysisGrant,
    current: Arc<AtomicBool>,
    deadline: Deadline,
}

impl EventGuard {
    fn check_generation(&self) -> Result<(), CoreError> {
        if self.current.load(Ordering::Acquire) && Deadline::now() < self.deadline {
            Ok(())
        } else {
            Err(capture_denied("event analysis superseded or expired"))
        }
    }
}

impl CaptureGuard for EventGuard {
    fn check(&self, access: CaptureAccess) -> Result<(), CoreError> {
        self.check_generation()?;
        if matches!(
            access,
            CaptureAccess::Acquire { .. } | CaptureAccess::FullText
        ) {
            return Err(capture_denied(
                "event analysis cannot request more capture data",
            ));
        }
        self.origin.check(access)?;
        // Analyzer and sink boundaries ask for Retain followed by Ocr. Observe
        // the foreground once for the pair, including immediately before use.
        if matches!(access, CaptureAccess::Ocr) {
            self.origin.check(CaptureAccess::CurrentScene)?;
        }
        self.grant.check()?;
        self.check_generation()
    }
}

/// Closing either end revokes every clone of the permit. This includes a
/// provider future dropped at its timeout and a superseded, never-polled job.
struct Generation(Arc<AtomicBool>);

impl Drop for Generation {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

type Job = Pin<Box<dyn Future<Output = ()> + Send>>;
// The watch channel owns exactly one pending job. Its mutex only moves the
// non-Sync future out of the slot. No lock survives to a poll of that future.
type Slot = Mutex<Option<Job>>;

/// Dropping the worker revokes its permits and closes the channel. That ends
/// `run` together with the job in progress.
pub(crate) struct EventAnalysisWorker {
    latest: watch::Sender<Slot>,
    generation: Option<Generation>,
}

impl EventAnalysisWorker {
    pub(crate) fn new() -> Self {
        let (latest, rx) = watch::channel(Mutex::new(None));
        tokio::spawn(run(rx));
        Self {
            latest,
            generation: None,
        }
    }

    pub(crate) fn invalidate(&mut self) {
        self.generation = None;
        self.latest.send_replace(Mutex::new(None));
    }

    pub(crate) fn submit<F, Fut>(
        &mut self,
        origin: CapturePermit,
        consent: Option<Arc<dyn ConsentManagerPort>>,
        config: Option<ConfigManager>,
        sampled_at: Instant,
        job: F,
    ) where
        F: FnOnce(CapturePermit) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        // Revoke the previous job synchronously, even if the replacement has
        // already expired or no longer has the authority to start.
        self.generation = None;
        let sampled_at = Deadline::from_std(sampled_at);
        let now = Deadline::now();
        if sampled_at > now || now.duration_since(sampled_at) >= MAX_SAMPLE_AGE {
            self.invalidate();
            return;
        }
        let Some(grant) = AnalysisGrant::bind(config, consent) else {
            self.invalidate();
            return;
        };
        let deadline = (sampled_at + MAX_SAMPLE_AGE).min(now + JOB_BUDGET);
        let current = Arc::new(AtomicBool::new(true));
        self.generation = Some(Generation(current.clone()));
        let lifetime = Generation(current.clone());
        let permit = CapturePermit::new(Arc::new(EventGuard {
            origin,
            grant,
            current,
            deadline,
        }));
        let pending: Job = Box::pin(async move {
            let _lifetime = lifetime;
            if permit.check(CaptureAccess::Retain).is_ok() {
                let _ = tokio::time::timeout_at(deadline, job(permit)).await;
            }
        });
        self.latest.send_replace(Mutex::new(Some(pending)));
    }
}

async fn run(mut latest: watch::Receiver<Slot>) {
    loop {
        let pending = latest.borrow_and_update().lock().take();
        if let Some(job) = pending {
            // Replacing the slot drops the old provider future before polling
            // its successor. ContextAnalyzer can reclaim the abandoned claim
            // on its next invocation without waiting for the watchdog.
            tokio::select! {
                biased;
                change = latest.changed() => if change.is_err() { break },
                () = job => {}
            }
        } else if latest.changed().await.is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::capture_origin::{authority, permit, revoke_aba, Fixture, Gate};
    use super::*;
    use crate::local_analysis_status::LocalAnalysisStatusKind;
    use crate::notification_manager::NotificationManager;
    use async_trait::async_trait;
    use maekon_core::config::NotificationConfig;
    use maekon_core::models::suggestion::Suggestion;
    use maekon_core::ports::{notifier::DesktopNotifier, vision::CapturePauseState};
    use std::sync::atomic::AtomicUsize;
    use tokio::sync::oneshot;
    use tokio::time::{advance, timeout};

    struct Scene {
        original: CapturePermit,
        current: Arc<AtomicBool>,
    }

    impl CaptureGuard for Scene {
        fn check(&self, access: CaptureAccess) -> Result<(), CoreError> {
            self.original.check(access)?;
            if matches!(access, CaptureAccess::CurrentScene)
                && !self.current.load(Ordering::Acquire)
            {
                return Err(capture_denied("test scene changed"));
            }
            Ok(())
        }

        fn display_id(&self) -> Option<u32> {
            Some(7)
        }
    }

    #[derive(Default)]
    struct Toast {
        calls: AtomicUsize,
        gate: Option<Arc<Gate>>,
    }

    #[async_trait]
    impl DesktopNotifier for Toast {
        async fn show_suggestion(&self, _: &Suggestion) -> Result<(), CoreError> {
            if let Some(gate) = &self.gate {
                gate.once().await;
            }
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        async fn show_notification(&self, _: &str, _: &str) -> Result<(), CoreError> {
            unreachable!()
        }
        async fn show_error(&self, _: &str) -> Result<(), CoreError> {
            unreachable!()
        }
    }

    struct Harness {
        fixture: Arc<Fixture>,
        gate: Arc<Gate>,
        config: ConfigManager,
        _dir: tempfile::TempDir,
        pause: Arc<CapturePauseState>,
        ocr_revoked: Arc<AtomicBool>,
        scene: Arc<AtomicBool>,
        toast: Arc<Toast>,
    }

    impl Harness {
        fn new() -> Self {
            let gate = Arc::new(Gate::default());
            let (pause, ocr_revoked) = authority();
            let dir = tempfile::tempdir().unwrap();
            let config = ConfigManager::with_paths(dir.path().join("config.json"), None).unwrap();
            config
                .update_with(|cfg| {
                    cfg.analysis.enabled = true;
                    Ok(())
                })
                .unwrap();
            Self {
                fixture: Arc::new(Fixture::new(None, Some(gate.clone()))),
                gate,
                config,
                _dir: dir,
                pause,
                ocr_revoked,
                scene: Arc::new(AtomicBool::new(true)),
                toast: Arc::new(Toast::default()),
            }
        }

        fn origin(&self) -> CapturePermit {
            CapturePermit::new(Arc::new(Scene {
                original: permit(&self.pause, &self.ocr_revoked),
                current: self.scene.clone(),
            }))
        }

        fn submit(
            &self,
            worker: &mut EventAnalysisWorker,
            hint: &'static str,
            age: Duration,
        ) -> oneshot::Receiver<LocalAnalysisStatusKind> {
            self.submit_sample(
                worker,
                self.origin(),
                (Deadline::now() - age).into_std(),
                hint.to_owned(),
            )
        }

        fn submit_sample(
            &self,
            worker: &mut EventAnalysisWorker,
            origin: CapturePermit,
            sampled_at: Instant,
            hint: String,
        ) -> oneshot::Receiver<LocalAnalysisStatusKind> {
            let fixture = self.fixture.clone();
            let (tx, rx) = oneshot::channel();
            let notifier = Arc::new(NotificationManager::new(
                NotificationConfig {
                    enabled: true,
                    ..Default::default()
                },
                self.toast.clone(),
            ));
            worker.submit(
                origin,
                Some(fixture.consent.clone()),
                Some(self.config.clone()),
                sampled_at,
                move |bound| async move {
                    let status = fixture.run_input(&bound, &hint, Some(&notifier)).await;
                    let _ = tx.send(status.status);
                },
            );
            rx
        }

        async fn wait_for_provider(&self) {
            timeout(Duration::from_secs(1), self.gate.started.notified())
                .await
                .unwrap();
        }

        async fn assert_no_publication(&self) {
            assert!(self.fixture.storage.saved.lock().unwrap().is_empty());
            assert!(self.fixture.queue.lock().await.is_empty());
            assert_eq!(self.fixture.emits.load(Ordering::SeqCst), 0);
            assert_eq!(self.toast.calls.load(Ordering::SeqCst), 0);
        }
    }

    /// A job the worker lets go of closes its reply channel without a status.
    async fn assert_dropped(reply: oneshot::Receiver<LocalAnalysisStatusKind>, within: Duration) {
        timeout(within, reply)
            .await
            .expect("the worker must let go of the job in time")
            .expect_err("a dropped job must not report a status");
    }

    #[tokio::test]
    async fn refreshed_ocr_supersedes_the_delayed_same_window_prompt_and_reaches_every_sink() {
        use crate::scheduler::loops::monitor_phases::ContextOcr;
        use maekon_core::ports::vision::ContextOcrSample;

        let h = Harness::new();
        let mut worker = EventAnalysisWorker::new();
        let stale = h.submit(&mut worker, "이전 가격", Duration::ZERO);
        h.wait_for_provider().await;
        let origin = h.origin();
        let mut context = ContextOcr::new();
        let sampled_at = Instant::now();
        let sample = ContextOcrSample {
            signature: vec![14, 8, 1],
            sampled_at,
            reader: Box::pin(async { Ok(Some("수정한 공급단가 KRW".to_owned())) }),
        };
        let hint = context
            .refresh(sample, &origin, || worker.invalidate(), || true)
            .await
            .unwrap();
        assert_dropped(stale, Duration::from_secs(1)).await;
        h.assert_no_publication().await;
        let result = h.submit_sample(&mut worker, origin.clone(), sampled_at, hint);
        assert_eq!(result.await.unwrap(), LocalAnalysisStatusKind::Generated);
        let inputs = h.fixture.provider.inputs.lock().unwrap().clone();
        assert_eq!(inputs.len(), 2);
        assert!(inputs[0].contains("이전 가격"));
        assert!(inputs[1].contains("수정한 공급단가 KRW"));
        assert!(!inputs[1].contains("이전 가격"));
        assert_eq!(h.fixture.storage.saved.lock().unwrap().len(), 2);
        assert_eq!(h.fixture.queue.lock().await.len(), 2);
        assert_eq!(h.fixture.emits.load(Ordering::SeqCst), 1);
        assert_eq!(h.toast.calls.load(Ordering::SeqCst), 1);

        let unchanged = ContextOcrSample {
            signature: vec![14, 8, 1],
            sampled_at: Instant::now(),
            reader: Box::pin(async { panic!("static sample must not invoke OCR") }),
        };
        assert!(context
            .refresh(unchanged, &origin, || panic!("unchanged scene"), || true)
            .await
            .is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn blocked_provider_does_not_block_sampling_and_only_newest_ocr_reaches_outputs() {
        let h = Harness::new();
        let mut worker = EventAnalysisWorker::new();
        let first = h.submit(&mut worker, "이전 견적", Duration::ZERO);
        h.wait_for_provider().await;
        // The monitor can observe another tick during the unresolved call.
        advance(Duration::from_secs(1)).await;
        assert_eq!(h.fixture.provider.inputs.lock().unwrap().len(), 1);
        h.assert_no_publication().await;
        // No yielding between submissions: overwrite one pending slot, rather
        // than creating a future per tick that can later enter the provider.
        let mut pending = Vec::new();
        for _ in 0..100 {
            pending.push(h.submit(&mut worker, "intermediate", Duration::ZERO));
        }
        let last = h.submit(&mut worker, "새 견적 revision B", Duration::ZERO);
        assert!(pending
            .iter_mut()
            .all(|rx| matches!(rx.try_recv(), Err(oneshot::error::TryRecvError::Closed))));
        assert_dropped(first, Duration::from_millis(50)).await;
        assert_eq!(last.await.unwrap(), LocalAnalysisStatusKind::Generated);
        let inputs = h.fixture.provider.inputs.lock().unwrap().clone();
        assert_eq!(inputs.len(), 2);
        assert!(inputs[0].contains("이전 견적"));
        assert!(inputs[1].contains("새 견적 revision B"));
        assert!(!inputs[1].contains("이전 견적"));
        assert_eq!(h.fixture.storage.saved.lock().unwrap().len(), 2);
        assert_eq!(h.fixture.queue.lock().await.len(), 2);
        assert_eq!(h.fixture.emits.load(Ordering::SeqCst), 1);
        assert_eq!(h.toast.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn revoked_event_never_reaches_storage_queue_overlay_or_toast() {
        for mutation in ["consent", "pause", "scene", "ocr", "config"] {
            let h = Harness::new();
            let mut worker = EventAnalysisWorker::new();
            let outcome = h.submit(&mut worker, "저장 전 확인", Duration::ZERO);
            h.wait_for_provider().await;
            match mutation {
                "consent" => h.fixture.consent.revoke_consent().unwrap(),
                "pause" => revoke_aba(&h.pause),
                "scene" => h.scene.store(false, Ordering::Release),
                "ocr" => h.ocr_revoked.store(true, Ordering::Release),
                "config" => {
                    for enabled in [false, true] {
                        h.config
                            .update_with(|cfg| {
                                cfg.analysis.enabled = enabled;
                                Ok(())
                            })
                            .unwrap();
                    }
                }
                _ => unreachable!(),
            }
            h.gate.release.notify_one();
            assert_eq!(
                outcome.await.unwrap(),
                LocalAnalysisStatusKind::PolicyBlocked,
                "{mutation}"
            );
            h.assert_no_publication().await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn replacement_and_timeouts_release_the_real_analyzer_without_a_watchdog_wait() {
        for reason in ["invalidate", "drop", "timeout", "age"] {
            let h = Harness::new();
            let mut worker = EventAnalysisWorker::new();
            let age = if reason == "age" {
                MAX_SAMPLE_AGE - Duration::from_secs(1)
            } else {
                Duration::ZERO
            };
            let result = h.submit(&mut worker, "이전 화면", age);
            h.wait_for_provider().await;
            match reason {
                "invalidate" => worker.invalidate(),
                "drop" => worker = EventAnalysisWorker::new(),
                "timeout" => advance(JOB_BUDGET).await,
                "age" => advance(Duration::from_secs(1)).await,
                _ => unreachable!(),
            }
            assert_dropped(result, Duration::from_millis(50)).await;
            h.assert_no_publication().await;
            let retry = h.submit(&mut worker, "다시 확인", Duration::ZERO);
            assert_eq!(retry.await.unwrap(), LocalAnalysisStatusKind::Generated);
            assert_eq!(h.fixture.provider.inputs.lock().unwrap().len(), 2);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn expired_or_denied_inputs_do_not_invoke_the_provider() {
        let h = Harness::new();
        let mut worker = EventAnalysisWorker::new();
        let stale = h.submit(&mut worker, "stale", MAX_SAMPLE_AGE);
        assert_dropped(stale, Duration::from_millis(50)).await;
        let later = (Deadline::now() + Duration::from_secs(1)).into_std();
        let future = h.submit_sample(&mut worker, h.origin(), later, "future".to_owned());
        assert_dropped(future, Duration::from_millis(50)).await;
        h.fixture.consent.revoke_consent().unwrap();
        let denied = h.submit(&mut worker, "denied", Duration::ZERO);
        assert_dropped(denied, Duration::from_millis(50)).await;
        assert!(h.fixture.provider.inputs.lock().unwrap().is_empty());
        h.assert_no_publication().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_permit_copied_out_of_a_job_ends_with_that_job() {
        let h = Harness::new();
        for replace in [false, true] {
            let mut worker = EventAnalysisWorker::new();
            let (give, take) = oneshot::channel();
            worker.submit(
                h.origin(),
                Some(h.fixture.consent.clone()),
                Some(h.config.clone()),
                Deadline::now().into_std(),
                move |permit| async move {
                    give.send(permit).expect("the test keeps the receiver");
                    std::future::pending::<()>().await;
                },
            );
            let copy = take.await.expect("the job starts");
            copy.check(CaptureAccess::Retain).unwrap();
            if replace {
                let _next = h.submit(&mut worker, "next", Duration::ZERO);
            } else {
                worker.invalidate();
            }
            copy.check(CaptureAccess::Retain)
                .expect_err("the job is over before its future is dropped");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_event_permit_ends_exactly_at_its_deadline() {
        let h = Harness::new();
        let guard = EventGuard {
            origin: h.origin(),
            grant: AnalysisGrant::bind(Some(h.config.clone()), Some(h.fixture.consent.clone()))
                .unwrap(),
            current: Arc::new(AtomicBool::new(true)),
            deadline: Deadline::now() + JOB_BUDGET,
        };
        let last = Duration::from_millis(1);
        advance(JOB_BUDGET - last).await;
        guard.check(CaptureAccess::Ocr).unwrap();
        advance(last).await;
        guard
            .check(CaptureAccess::Ocr)
            .expect_err("the budget is spent");
    }

    #[tokio::test]
    async fn only_an_urgent_suggestion_outside_focus_time_raises_a_toast() {
        use super::super::{enqueue_and_surface, RelevanceGates};
        use maekon_core::ports::analysis_provider::AnalysisProvider;

        let h = Harness::new();
        h.gate.release.notify_one();
        let suggestions = h.fixture.provider.analyze("synthetic", "").await.unwrap();
        let [urgent, normal] = <[Suggestion; 2]>::try_from(suggestions).unwrap();
        for (suggestion, focus, toasts) in [
            (&urgent, false, 1),
            (&urgent, true, 0),
            (&normal, false, 0),
            (&normal, true, 0),
        ] {
            let toast = Arc::new(Toast::default());
            let notifier = Arc::new(NotificationManager::new(
                NotificationConfig {
                    enabled: true,
                    ..Default::default()
                },
                toast.clone(),
            ));
            let queue = Fixture::new(None, None).queue;
            let gates = RelevanceGates::pass_through();
            let items = vec![suggestion.clone()];
            let admitted =
                enqueue_and_surface(&queue, items, gates, None, Some(&notifier), focus).await;
            assert_eq!(admitted, 1);
            assert_eq!(
                toast.calls.load(Ordering::SeqCst),
                toasts,
                "{} focus={focus}",
                suggestion.suggestion_id
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn scene_switch_during_toast_wait_stops_delivery_but_keeps_committed_effects() {
        let mut h = Harness::new();
        let gate = Arc::new(Gate::default());
        h.toast = Arc::new(Toast {
            gate: Some(gate.clone()),
            ..Default::default()
        });
        let mut worker = EventAnalysisWorker::new();
        let result = h.submit(&mut worker, "확인 완료", Duration::ZERO);
        h.wait_for_provider().await;
        h.gate.release.notify_one();
        timeout(Duration::from_secs(1), gate.started.notified())
            .await
            .unwrap();
        h.scene.store(false, Ordering::Release);
        gate.release.notify_one();
        assert_eq!(
            result.await.unwrap(),
            LocalAnalysisStatusKind::PolicyBlocked
        );
        assert_eq!(h.fixture.storage.saved.lock().unwrap().len(), 2);
        assert_eq!(h.fixture.queue.lock().await.len(), 2);
        assert_eq!(h.fixture.emits.load(Ordering::SeqCst), 1);
        assert_eq!(h.toast.calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn periodic_publication_rechecks_the_grant_after_storage_and_queue_waits() {
        use super::super::{enqueue_and_surface_with_capture_origin, RelevanceGates};
        use crate::scheduler::loops::analysis_invocation_guard::{
            guarded_effect, PeriodicPublication,
        };
        use maekon_core::ports::{analysis_provider::AnalysisProvider, storage::StorageService};
        use std::task::Poll;

        let h = Harness::new();
        let bind = || {
            PeriodicPublication::bind(
                Some(h.config.clone()),
                Some(h.fixture.consent.clone()),
                &h.pause,
            )
            .unwrap()
        };
        let publication = bind();
        h.gate.release.notify_one();
        let suggestions = h
            .fixture
            .provider
            .analyze("synthetic AX/history", "")
            .await
            .unwrap();
        let (release, wait) = oneshot::channel();
        let mut save = tokio_test::task::spawn(guarded_effect(Some(&publication), async {
            wait.await.unwrap();
            h.fixture
                .storage
                .save_suggestion(&suggestions[0])
                .await
                .unwrap();
        }));
        assert!(save.poll().is_pending());
        revoke_aba(&h.pause);
        release.send(()).unwrap();
        assert!(matches!(save.poll(), Poll::Ready(Err(_))));
        drop(save);
        assert!(h.fixture.storage.saved.lock().unwrap().is_empty());

        let publish = |guard| {
            enqueue_and_surface_with_capture_origin(
                &h.fixture.queue,
                suggestions.clone(),
                RelevanceGates::pass_through(),
                None,
                None,
                false,
                Some(guard),
            )
        };
        let fresh = bind();
        let held = h.fixture.queue.lock().await;
        let mut enqueue = tokio_test::task::spawn(publish(&fresh));
        assert!(enqueue.poll().is_pending());
        let consent = &h.fixture.consent;
        let permissions = consent.effective_consent().unwrap().permissions;
        consent.revoke_consent().unwrap();
        consent.grant_consent(permissions, 30).unwrap();
        drop(held);
        assert!(matches!(enqueue.poll(), Poll::Ready(Err(_))));
        drop(enqueue);
        assert!(h.fixture.queue.lock().await.is_empty());
        let replacement = bind();
        assert_eq!(publish(&replacement).await.unwrap(), 2);
        assert_eq!(h.fixture.queue.lock().await.len(), 2);
    }
}
