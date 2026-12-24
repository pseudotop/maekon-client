use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::Notify;

#[tokio::test]
async fn pause_aba_thumbnail_never_reaches_pre_event_flush() {
    let started = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let processor = MarkerProcessor {
        started: Some(started.clone()),
        resume: Some(resume.clone()),
        ..Default::default()
    };
    let pause = CapturePauseState::new(Arc::new(AtomicBool::new(false)));
    let accepted_epoch = pause.snapshot().expect("tick starts open");
    let ring = CaptureRingBuffer::new(3, 2, 0.5);
    ring.push_authorized(marker_frame("before-pause", 231), marker_permit())
        .unwrap();
    let mut cadence = RingThumbnailCadence::default();
    let monitor = StubActivityMonitor {
        active_app: Some("Notes".into()),
        fail: false,
    };
    let visible = || vec!["Notes".to_string()];
    let context = RingThumbnailContext {
        pause: &pause,
        accepted_epoch: Some(accepted_epoch),
        ..ring_context(&monitor, None, &visible)
    };
    let capture = capture_ring_thumbnail_if_due(
        &mut cadence,
        &processor,
        &ring,
        &context,
        Duration::from_secs(5),
    );
    let transition = async {
        started.notified().await;
        assert!(pause.toggle().expect("pause during thumbnail acquisition"));
        assert!(!pause.toggle().expect("resume before acquisition completes"));
        resume.notify_one();
    };
    tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(capture, transition);
    })
    .await
    .expect("controlled thumbnail acquisition must finish");

    assert_eq!(processor.captures.load(Ordering::Relaxed), 1);
    {
        let bounds = processor.bounds.lock().unwrap();
        assert_eq!(bounds.len(), 1);
        assert!(bounds[0].is_none());
    }
    assert_eq!(
        pause.snapshot().expect("pause returned to open"),
        accepted_epoch
            .checked_add(2)
            .expect("two pause transitions")
    );
    assert!(
        matches!(
            pause.check(accepted_epoch).unwrap_err(),
            CoreError::PermissionDenied {
                code: maekon_core::error_codes::PermissionCode::PrivacyDenied,
                message,
            } if message == "capture denied: capture pause epoch changed"
        ),
        "tick epoch expired"
    );
    let flushed = ring
        .flush_authorized(1.0, &marker_permit())
        .expect("significant event flushes the real ring");
    assert!(
        flushed.is_empty(),
        "pause ABA ring marker reached pre-event flush"
    );

    let fresh_processor = MarkerProcessor::default();
    let fresh_context = RingThumbnailContext {
        accepted_epoch: Some(pause.snapshot().expect("later tick accepts new epoch")),
        ..context
    };
    cadence.last_capture_at = None;
    capture_ring_thumbnail_if_due(
        &mut cadence,
        &fresh_processor,
        &ring,
        &fresh_context,
        Duration::from_secs(5),
    )
    .await;
    let recovered = ring.flush_authorized(1.0, &marker_permit()).unwrap();
    assert_eq!(fresh_processor.captures.load(Ordering::Relaxed), 1);
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].frame.thumbnail_data, [193, 47, 82, 255]);
}

struct AwaitingMonitor {
    calls: std::sync::atomic::AtomicUsize,
    block_at: usize,
    started: Arc<Notify>,
    resume: Arc<Notify>,
}

impl AwaitingMonitor {
    fn new(block_at: usize) -> Self {
        Self {
            calls: std::sync::atomic::AtomicUsize::new(0),
            block_at,
            started: Arc::new(Notify::new()),
            resume: Arc::new(Notify::new()),
        }
    }
}

#[async_trait]
impl ActivityMonitor for AwaitingMonitor {
    async fn collect_context(&self) -> Result<UserContext, CoreError> {
        if self.calls.fetch_add(1, Ordering::Relaxed) + 1 == self.block_at {
            self.started.notify_one();
            self.resume.notified().await;
        }
        StubActivityMonitor {
            active_app: Some("Notes".into()),
            fail: false,
        }
        .collect_context()
        .await
    }
}

#[tokio::test]
async fn not_due_thumbnail_still_invalidates_old_epoch_without_querying_apps() {
    for (toggles, has_origin) in [(0, true), (1, true), (2, true), (0, false)] {
        let pause = CapturePauseState::new(Arc::new(AtomicBool::new(false)));
        let decision = CaptureCacheEpoch::default().observe(true, &pause);
        let ring = CaptureRingBuffer::new(3, 2, 0.5);
        ring.push_authorized(marker_frame("old-marker", 231), marker_permit())
            .unwrap();
        let mut cadence = RingThumbnailCadence::default();
        assert!(cadence.should_capture(Instant::now(), Duration::from_secs(60)));
        let processor = MarkerProcessor::default();
        let monitor = AwaitingMonitor::new(usize::MAX);
        let visible = || vec!["Notes".to_string()];
        let context = RingThumbnailContext {
            pause: &pause,
            accepted_epoch: decision.pause_epoch.filter(|_| has_origin),
            ..ring_context(&monitor, None, &visible)
        };
        for _ in 0..toggles {
            pause.toggle().unwrap();
        }
        capture_ring_thumbnail_if_due(
            &mut cadence,
            &processor,
            &ring,
            &context,
            Duration::from_secs(60),
        )
        .await;
        assert_eq!(processor.captures.load(Ordering::Relaxed), 0);
        assert_eq!(monitor.calls.load(Ordering::Relaxed), 0);
        let flushed = ring.flush_authorized(1.0, &marker_permit()).unwrap();
        assert_eq!(flushed.len(), usize::from(toggles == 0 && has_origin));
    }
}

async fn exercise_app_observation_pause(block_at: usize) {
    let pause = CapturePauseState::new(Arc::new(AtomicBool::new(false)));
    let accepted_epoch = CaptureCacheEpoch::default()
        .observe(true, &pause)
        .pause_epoch;
    let monitor = AwaitingMonitor::new(block_at);
    let processor = MarkerProcessor::default();
    let ring = CaptureRingBuffer::new(3, 2, 0.5);
    ring.push_authorized(marker_frame("before-app-await", 231), marker_permit())
        .unwrap();
    let mut cadence = RingThumbnailCadence::default();
    let visible = || vec!["Notes".to_string()];
    let context = RingThumbnailContext {
        pause: &pause,
        accepted_epoch,
        ..ring_context(&monitor, None, &visible)
    };
    let capture_and_gate = async {
        capture_ring_thumbnail_if_due(
            &mut cadence,
            &processor,
            &ring,
            &context,
            Duration::from_secs(5),
        )
        .await;
        if block_at == 3 {
            // The same production gate runs after the helper, before ring flush.
            Some(context.denied(&ring).await)
        } else {
            None
        }
    };
    let transition = async {
        monitor.started.notified().await;
        assert!(pause.toggle().unwrap());
        assert!(!pause.toggle().unwrap());
        monitor.resume.notify_one();
    };
    let (post_helper_denied, ()) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(capture_and_gate, transition)
    })
    .await
    .expect("app observation barrier must complete");
    assert_eq!(monitor.calls.load(Ordering::Relaxed), block_at);
    assert_eq!(
        processor.captures.load(Ordering::Relaxed),
        usize::from(block_at > 1)
    );
    let flushed = ring.flush_authorized(1.0, &marker_permit()).unwrap();
    assert!(
        flushed.is_empty(),
        "post-app pause marker reached pre-event flush"
    );
    if let Some(denied) = post_helper_denied {
        assert!(denied, "production pre-flush gate must veto this tick");
    }
}

#[tokio::test]
async fn pause_during_initial_app_observation_prevents_thumbnail_acquisition() {
    exercise_app_observation_pause(1).await;
}

#[tokio::test]
async fn pause_during_final_app_observation_never_reaches_flush() {
    exercise_app_observation_pause(2).await;
}

#[tokio::test]
async fn pause_during_production_pre_flush_observation_retires_ring() {
    exercise_app_observation_pause(3).await;
}

/// Fails every acquisition with a chosen error under a chosen permit.
struct FailingThumbnail {
    inner: MarkerProcessor,
    permit: CapturePermit,
    error: fn() -> CoreError,
}

fn broken_acquisition() -> CoreError {
    CoreError::Internal {
        code: maekon_core::error_codes::InternalCode::Generic,
        message: "controlled acquisition error".into(),
    }
}

/// The window behind this permit is no longer on the screen.
struct LostScene;
impl maekon_core::ports::vision::CaptureGuard for LostScene {
    fn check(&self, access: CaptureAccess) -> Result<(), CoreError> {
        match access {
            CaptureAccess::CurrentScene => {
                Err(maekon_core::ports::vision::capture_denied("scene lost"))
            }
            _ => Ok(()),
        }
    }
}

#[async_trait]
impl FrameProcessor for FailingThumbnail {
    async fn capture_and_process(
        &self,
        _: &maekon_core::ports::vision::CaptureRequest,
    ) -> Result<maekon_core::models::frame::ProcessedFrame, CoreError> {
        panic!("ring fixture must use the actual thumbnail route")
    }

    fn begin_capture(&self, _: Option<&WindowInfo>) -> Result<CapturePermit, CoreError> {
        Ok(self.permit.clone())
    }
    async fn thumbnail_authorized(
        &self,
        bounds: Option<&WindowBounds>,
        origin: &CapturePermit,
    ) -> Result<Vec<u8>, CoreError> {
        self.inner.thumbnail_authorized(bounds, origin).await?;
        Err((self.error)())
    }
}

#[tokio::test]
async fn failed_acquisition_retires_old_ring_only_when_access_was_refused_or_lost() {
    let refused: fn() -> CoreError =
        || maekon_core::ports::vision::capture_denied("acquisition refused");
    for (error, permit, kept) in [
        (broken_acquisition as fn() -> CoreError, marker_permit(), 1),
        (refused, marker_permit(), 0),
        (
            broken_acquisition,
            CapturePermit::new(Arc::new(LostScene)),
            0,
        ),
    ] {
        let processor = FailingThumbnail {
            inner: MarkerProcessor::default(),
            permit,
            error,
        };
        let monitor = StubActivityMonitor {
            active_app: Some("Notes".into()),
            fail: false,
        };
        let ring = CaptureRingBuffer::new(3, 2, 0.5);
        ring.push_authorized(marker_frame("before-error", 231), marker_permit())
            .unwrap();
        let outcome = capture_ring_thumbnail_if_due(
            &mut RingThumbnailCadence::default(),
            &processor,
            &ring,
            &ring_context(&monitor, None, &Vec::new),
            Duration::ZERO,
        )
        .await;
        assert!(matches!(outcome, PreviewOutcome::Denied));
        assert_eq!(processor.inner.captures.load(Ordering::Relaxed), 1);
        let flushed = ring.flush_authorized(1.0, &marker_permit()).unwrap();
        assert_eq!(flushed.len(), kept);
    }
}

#[tokio::test]
async fn acquisition_error_after_pause_aba_retires_old_ring() {
    for revoke in [false, true] {
        let started = Arc::new(Notify::new());
        let resume = Arc::new(Notify::new());
        let processor = FailingThumbnail {
            inner: MarkerProcessor {
                started: Some(started.clone()),
                resume: Some(resume.clone()),
                ..Default::default()
            },
            permit: marker_permit(),
            error: broken_acquisition,
        };
        let pause = CapturePauseState::new(Arc::new(AtomicBool::new(false)));
        let monitor = StubActivityMonitor {
            active_app: Some("Notes".into()),
            fail: false,
        };
        let visible = || vec!["Notes".to_string()];
        let context = RingThumbnailContext {
            pause: &pause,
            accepted_epoch: pause.snapshot().ok(),
            ..ring_context(&monitor, None, &visible)
        };
        let ring = CaptureRingBuffer::new(3, 2, 0.5);
        ring.push_authorized(marker_frame("before-error", 231), marker_permit())
            .unwrap();
        let mut cadence = RingThumbnailCadence::default();
        let capture = capture_ring_thumbnail_if_due(
            &mut cadence,
            &processor,
            &ring,
            &context,
            Duration::from_secs(5),
        );
        let transition = async {
            started.notified().await;
            if revoke {
                assert!(pause.toggle().unwrap());
                assert!(!pause.toggle().unwrap());
            }
            resume.notify_one();
        };
        tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(capture, transition);
        })
        .await
        .expect("error acquisition barrier must complete");
        assert_eq!(processor.inner.captures.load(Ordering::Relaxed), 1);
        let flushed = ring.flush_authorized(1.0, &marker_permit()).unwrap();
        assert_eq!(flushed.len(), usize::from(!revoke));
    }
}

#[tokio::test]
async fn capture_native_policy_blocks_incomplete_or_shared_display_before_pixels_and_disk() {
    use maekon_core::config_manager::ConfigManager;
    use maekon_core::consent::{ConsentManager, ConsentPermissions};
    use maekon_core::ports::vision::{
        CaptureDisplay, CaptureObservationError, CaptureObserver, CaptureScene, CaptureWindow,
    };
    use maekon_storage::frame_storage::FrameFileStorage;
    use maekon_vision::capture_authority::{CaptureEnvironment, LiveCaptureAuthority};
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    };
    struct Desktop(AtomicUsize);
    impl CaptureObserver for Desktop {
        fn check_permission(&self) -> Result<(), CaptureObservationError> {
            Ok(())
        }
        fn observe(&self, display: Option<u32>) -> Result<CaptureScene, CaptureObservationError> {
            let mode = self.0.load(Ordering::SeqCst);
            if mode == 2 {
                return Err(CaptureObservationError::EnumerationFailed);
            }
            let bounds = |x| WindowBounds {
                x,
                y: 0,
                width: 1000,
                height: 800,
            };
            let displays = [
                CaptureDisplay {
                    id: 7,
                    bounds: bounds(-1000),
                },
                CaptureDisplay {
                    id: 9,
                    bounds: bounds(0),
                },
            ];
            let mut active = CaptureWindow {
                native_id: 1,
                pid: 1,
                app_name: "Notes".into(),
                title: "Synthetic".into(),
                bounds: bounds(-1000),
            };
            if mode == 3 {
                active.pid = 99;
            }
            let background = CaptureWindow {
                native_id: 2,
                pid: 2,
                app_name: "Blocked".into(),
                title: "".into(),
                bounds: bounds(if mode == 1 { -1 } else { 0 }),
            };
            maekon_monitor::capture_observer::capture_scene_from_windows(
                &displays,
                vec![active, background],
                1,
                display,
            )
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let config = ConfigManager::with_paths(dir.path().join("policy.json"), None).unwrap();
    config
        .update_with(|cfg| {
            cfg.vision.capture_enabled = true;
            cfg.schedule.active_hours_enabled = false;
            cfg.tracking_schedule.enabled = false;
            cfg.privacy.excluded_apps = vec!["Blocked".into()];
            Ok(())
        })
        .unwrap();
    let consent = Arc::new(ConsentManager::new(dir.path().join("consent.json")));
    let grant = || {
        consent
            .grant_consent(
                ConsentPermissions {
                    screen_capture: true,
                    window_title_collection: false,
                    ..Default::default()
                },
                30,
            )
            .unwrap()
    };
    grant();
    let pause = Arc::new(CapturePauseState::new(Arc::new(AtomicBool::new(false))));
    let desktop = Arc::new(Desktop(AtomicUsize::new(0)));
    let authority = LiveCaptureAuthority::new(
        config,
        consent.clone(),
        pause.clone(),
        desktop.clone(),
        Arc::new(|| CaptureEnvironment {
            now: chrono::Local::now(),
            battery_saver_active: false,
        }),
    );
    let processor = MarkerProcessor {
        authority: Some(Arc::new(authority)),
        ..Default::default()
    };
    let monitor = StubActivityMonitor {
        active_app: Some("Notes".into()),
        fail: false,
    };
    let expected = WindowInfo {
        pid: 1,
        app_name: "Notes".into(),
        title: "Synthetic".into(),
        app_bundle_id: None,
        bounds: None,
    };
    let context = RingThumbnailContext {
        pause: &pause,
        accepted_epoch: pause.snapshot().ok(),
        expected: Some(&expected),
        window_title: "",
        ..ring_context(&monitor, None, &Vec::new)
    };
    let storage = FrameFileStorage::new(dir.path().to_owned(), 100, 7)
        .await
        .unwrap();
    let ring = CaptureRingBuffer::new(3, 2, 0.5);
    let origin = processor.begin_capture(Some(&expected)).unwrap();
    for mode in [1, 2, 3] {
        desktop.0.store(mode, Ordering::SeqCst);
        let result = capture_ring_thumbnail_if_due(
            &mut RingThumbnailCadence::default(),
            &processor,
            &ring,
            &context,
            Duration::ZERO,
        )
        .await;
        assert!(matches!(result, PreviewOutcome::Denied));
        capture_post_event(&processor, None, &origin, &storage).await;
        assert_eq!(processor.captures.load(Ordering::SeqCst), 0);
        desktop.0.store(0, Ordering::SeqCst);
        flush_pre_event(&ring, 1., &origin, &storage).await;
        assert!(storage.load_latest_frame().await.unwrap().is_none());
    }
    // The excluded app sits entirely on display 9. Its edge touches display 7.
    for revoked in [true, false] {
        let outcome = capture_ring_thumbnail_if_due(
            &mut RingThumbnailCadence::default(),
            &processor,
            &ring,
            &context,
            Duration::ZERO,
        )
        .await;
        assert!(matches!(outcome, PreviewOutcome::Captured(_, None)));
        if revoked {
            consent.revoke_consent().unwrap();
            grant();
        }
        let fresh = processor.begin_capture(Some(&expected)).unwrap();
        flush_pre_event(&ring, 1., &fresh, &storage).await;
        let actual = storage.load_latest_frame().await.unwrap().map(|v| v.0);
        assert_eq!(actual, (!revoked).then_some(vec![193, 47, 82, 255]));
        if !revoked {
            let frames = || {
                std::fs::read_dir(dir.path().join("frames"))
                    .unwrap()
                    .flat_map(|day| std::fs::read_dir(day.unwrap().path()).unwrap())
                    .count()
            };
            assert_eq!(frames(), 1);
            capture_post_event(&processor, None, &fresh, &storage).await;
            assert_eq!(processor.captures.load(Ordering::SeqCst), 3);
            assert_eq!(frames(), 2, "the post-event frame is stored as well");
        }
    }
}
