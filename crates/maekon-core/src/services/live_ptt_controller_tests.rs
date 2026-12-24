use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use parking_lot::Mutex;
use tokio::sync::Notify;

use super::*;
use crate::error::CoreError;
use crate::error_codes::AudioCode;
use crate::models::audio::{AudioBuffer, TranscriptionResult};

fn open_gate() -> LivePttGate {
    LivePttGate {
        session_active: true,
        voice_consented: true,
        window_focused: true,
        capture_paused: false,
        system_awake: true,
        device_connected: true,
        local_model_ready: true,
    }
}

struct FakeCapture {
    capturing: AtomicBool,
    fail_start: AtomicBool,
    fail_stop: AtomicBool,
    starts: AtomicU64,
    stops: AtomicU64,
    cancels: AtomicU64,
    next_samples: Mutex<Vec<f32>>,
}

impl FakeCapture {
    fn new(samples: Vec<f32>) -> Arc<Self> {
        Arc::new(Self {
            capturing: AtomicBool::new(false),
            fail_start: AtomicBool::new(false),
            fail_stop: AtomicBool::new(false),
            starts: AtomicU64::new(0),
            stops: AtomicU64::new(0),
            cancels: AtomicU64::new(0),
            next_samples: Mutex::new(samples),
        })
    }
}

impl AudioCapturePort for FakeCapture {
    fn start(&self) -> Result<(), CoreError> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        if self.fail_start.load(Ordering::SeqCst) {
            return Err(CoreError::AudioCapture {
                code: AudioCode::CaptureFailed,
                message: "no input device".into(),
            });
        }
        if self.capturing.swap(true, Ordering::SeqCst) {
            return Err(CoreError::AudioCapture {
                code: AudioCode::CaptureFailed,
                message: "already capturing".into(),
            });
        }
        Ok(())
    }

    fn stop(&self) -> Result<AudioBuffer, CoreError> {
        self.stops.fetch_add(1, Ordering::SeqCst);
        self.capturing.store(false, Ordering::SeqCst);
        if self.fail_stop.load(Ordering::SeqCst) {
            return Err(CoreError::AudioCapture {
                code: AudioCode::CaptureFailed,
                message: "device unplugged during stop".into(),
            });
        }
        let samples = self.next_samples.lock().clone();
        Ok(AudioBuffer::new(samples))
    }

    fn cancel_capture(&self) -> Result<(), CoreError> {
        self.cancels.fetch_add(1, Ordering::SeqCst);
        self.capturing.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn is_capturing(&self) -> bool {
        self.capturing.load(Ordering::SeqCst)
    }
}

struct FakeStt {
    name_is_cloud: AtomicBool,
    calls: AtomicU64,
    fail: AtomicBool,
    reply_text: Mutex<String>,
    barrier: Option<(Arc<Notify>, Arc<Notify>)>,
}

impl FakeStt {
    fn local(text: &str) -> Arc<Self> {
        Arc::new(Self {
            name_is_cloud: AtomicBool::new(false),
            calls: AtomicU64::new(0),
            fail: AtomicBool::new(false),
            reply_text: Mutex::new(text.to_string()),
            barrier: None,
        })
    }

    fn cloud() -> Arc<Self> {
        Arc::new(Self {
            name_is_cloud: AtomicBool::new(true),
            calls: AtomicU64::new(0),
            fail: AtomicBool::new(false),
            reply_text: Mutex::new("must-not-run".into()),
            barrier: None,
        })
    }

    fn with_barrier(text: &str) -> (Arc<Self>, Arc<Notify>, Arc<Notify>) {
        let entered = Arc::new(Notify::new());
        let resume = Arc::new(Notify::new());
        let stt = Arc::new(Self {
            name_is_cloud: AtomicBool::new(false),
            calls: AtomicU64::new(0),
            fail: AtomicBool::new(false),
            reply_text: Mutex::new(text.to_string()),
            barrier: Some((Arc::clone(&entered), Arc::clone(&resume))),
        });
        (stt, entered, resume)
    }
}

#[async_trait]
impl SttProvider for FakeStt {
    async fn transcribe(&self, audio: AudioBuffer) -> Result<TranscriptionResult, CoreError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert!(
            !self.name_is_cloud.load(Ordering::SeqCst),
            "cloud STT must never be invoked"
        );
        if let Some((entered, resume)) = &self.barrier {
            // Confirm physical microphone is ALREADY closed before STT runs.
            entered.notify_one();
            resume.notified().await;
        }
        if self.fail.load(Ordering::SeqCst) {
            return Err(CoreError::SpeechToText {
                code: AudioCode::SttFailed,
                message: "local model inference error".into(),
            });
        }
        let text = self.reply_text.lock().clone();
        Ok(TranscriptionResult {
            text,
            language: Some("ko".into()),
            duration_secs: audio.duration_secs,
            processing_secs: 0.01,
        })
    }

    fn provider_name(&self) -> &str {
        if self.name_is_cloud.load(Ordering::SeqCst) {
            "openai-whisper-cloud"
        } else {
            "whisper-local"
        }
    }
}

fn verify_release_closed_device(
    capture: &FakeCapture,
    snapshot: &LivePttTelemetrySnapshot,
) -> bool {
    !capture.is_capturing() && snapshot.port.active_streams == 0 && snapshot.port.close_calls >= 1
}

#[tokio::test]
async fn zero_microphone_reads_before_consent_when_model_missing_or_cloud_configured() {
    let capture = FakeCapture::new(vec![0.2; 1600]);
    let stt = FakeStt::local("이번 달 단가 보여 줘");

    // 1. Before session start and before voice consent: 0 opens, 0 reads.
    let controller = LivePttController::new(capture.clone(), Some(stt.clone()));
    assert_eq!(
        controller.press(open_gate(), LivePttTrigger::PointerButton),
        LivePttPressDecision::Reject {
            reason: LivePttUnavailableReason::SessionInactive
        }
    );
    controller.bind_session(1);
    let mut no_consent = open_gate();
    no_consent.voice_consented = false;
    assert_eq!(
        controller.press(no_consent, LivePttTrigger::PointerButton),
        LivePttPressDecision::Reject {
            reason: LivePttUnavailableReason::ConsentRequired
        }
    );
    assert_eq!(capture.starts.load(Ordering::SeqCst), 0);
    assert_eq!(controller.telemetry().port.open_calls, 0);
    assert_eq!(controller.telemetry().port.read_calls, 0);

    // 2. Missing local model: 0 opens, 0 downloads/network calls, increments model_not_installed_rejections.
    let no_model_controller = LivePttController::new(capture.clone(), None);
    no_model_controller.bind_session(1);
    assert_eq!(
        no_model_controller.press(open_gate(), LivePttTrigger::PointerButton),
        LivePttPressDecision::Reject {
            reason: LivePttUnavailableReason::ModelNotInstalled
        }
    );
    let no_model_metrics = no_model_controller.telemetry().port;
    assert_eq!(no_model_metrics.open_calls, 0);
    assert_eq!(no_model_metrics.model_not_installed_rejections, 1);
    assert_eq!(no_model_metrics.external_egress_attempts, 0);

    // 3. Cloud STT provider is rejected fail-closed with 0 opens and 0 STT calls.
    let cloud_stt = FakeStt::cloud();
    let cloud_controller = LivePttController::new(capture.clone(), Some(cloud_stt.clone()));
    cloud_controller.bind_session(1);
    assert_eq!(
        cloud_controller.press(open_gate(), LivePttTrigger::PointerButton),
        LivePttPressDecision::Reject {
            reason: LivePttUnavailableReason::CloudFallbackForbidden
        }
    );
    assert_eq!(capture.starts.load(Ordering::SeqCst), 0);
    assert_eq!(cloud_stt.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn normal_korean_utterance_closes_device_before_stt_and_suppresses_duplicates() {
    let capture = FakeCapture::new(vec![0.15; 3200]);
    let (stt, entered_stt, resume_stt) = FakeStt::with_barrier("  이번 달 단가 보여 줘 ");
    let controller = Arc::new(LivePttController::new(capture.clone(), Some(stt.clone())));
    controller.bind_session(10);

    let t0 = Instant::now();
    assert_eq!(
        controller.press_at(
            open_gate(),
            LivePttTrigger::KeyboardHold { repeat: false },
            t0
        ),
        LivePttPressDecision::OpenMicrophone {
            session_generation: 10,
            turn_number: 1,
        }
    );
    assert!(capture.is_capturing());
    assert_eq!(controller.telemetry().port.active_streams, 1);

    // Key repeat and competing pointer press never open a duplicate stream.
    assert_eq!(
        controller.press_at(
            open_gate(),
            LivePttTrigger::KeyboardHold { repeat: true },
            t0 + Duration::from_millis(50),
        ),
        LivePttPressDecision::IgnoreKeyRepeat {
            session_generation: 10,
            turn_number: 1,
        }
    );
    assert_eq!(
        controller.press_at(
            open_gate(),
            LivePttTrigger::PointerButton,
            t0 + Duration::from_millis(60),
        ),
        LivePttPressDecision::Reject {
            reason: LivePttUnavailableReason::Busy
        }
    );
    assert_eq!(capture.starts.load(Ordering::SeqCst), 1);

    // Display-only partial preview works during active turn.
    assert_eq!(
        controller.preview_partial(10, 1, " 이번 달 ", open_gate()),
        Some(LivePttPartialPreview {
            session_generation: 10,
            turn_number: 1,
            preview_text: "이번 달".into(),
        })
    );

    // Mismatched session or turn during active capture returns None and keeps stream open.
    assert_eq!(
        controller
            .release_and_transcribe_at(999, 1, t0 + Duration::from_secs(1), open_gate)
            .await,
        None
    );
    assert_eq!(
        controller
            .release_and_transcribe_at(10, 999, t0 + Duration::from_secs(1), open_gate)
            .await,
        None
    );
    assert!(capture.is_capturing());

    // Release spawns local recognition; verify device is ALREADY closed while STT is running!
    let ctrl_clone = Arc::clone(&controller);
    let release_task = tokio::spawn(async move {
        ctrl_clone
            .release_and_transcribe_at(10, 1, t0 + Duration::from_secs(2), open_gate)
            .await
    });

    tokio::time::timeout(Duration::from_secs(3), entered_stt.notified())
        .await
        .expect("STT barrier must be reached");
    assert!(
        !capture.is_capturing(),
        "device must close before STT starts"
    );
    let mid_metrics = controller.telemetry().port;
    assert_eq!(mid_metrics.active_streams, 0);
    assert_eq!(mid_metrics.close_calls, 1);
    assert_eq!(mid_metrics.read_calls, 1);
    assert_eq!(mid_metrics.active_transcriptions, 1);

    resume_stt.notify_one();
    let handoff = release_task.await.unwrap();
    assert_eq!(
        handoff,
        Some(LivePttHandoff {
            session_generation: 10,
            turn_number: 1,
            outcome: LivePttFinalOutcome::Transcript {
                text: "이번 달 단가 보여 줘".into(),
            },
        })
    );

    // Duplicate release for the same turn returns None with 0 extra reads.
    assert_eq!(
        controller.release_and_transcribe(10, 1, open_gate).await,
        None
    );

    let snapshot = controller.telemetry();
    assert!(verify_release_closed_device(&capture, &snapshot));
    assert_eq!(snapshot.port.open_calls, 1);
    assert_eq!(snapshot.port.read_calls, 1);
    assert_eq!(snapshot.port.close_calls, 1);
    assert_eq!(snapshot.port.cancel_calls, 0);
    assert_eq!(snapshot.port.active_transcriptions, 0);
    assert_eq!(snapshot.port.external_egress_attempts, 0);
    assert_eq!(snapshot.port.persisted_recordings, 0);
    assert_eq!(snapshot.release_to_device_close.completed_samples, 1);
    assert_eq!(snapshot.release_to_device_close.failed_attempts, 0);
    assert_eq!(
        snapshot.utterance_end_to_final_transcript.completed_samples,
        1
    );
    assert_eq!(
        snapshot.utterance_end_to_final_transcript.failed_attempts,
        0
    );
}

#[tokio::test]
async fn planted_mutation_omitting_close_on_release_is_caught_by_stream_close_verification() {
    let capture = FakeCapture::new(vec![0.0; 0]);
    let stt = FakeStt::local("단가");
    let controller = LivePttController::new(capture.clone(), Some(stt));
    controller.bind_session(1);
    controller
        .omit_close_on_release_for_test
        .store(true, Ordering::SeqCst);

    assert_eq!(
        controller.press(open_gate(), LivePttTrigger::PointerButton),
        LivePttPressDecision::OpenMicrophone {
            session_generation: 1,
            turn_number: 1,
        }
    );
    let _ = controller.release_and_transcribe(1, 1, open_gate).await;
    let mutated_snapshot = controller.telemetry();
    assert!(
        !verify_release_closed_device(&capture, &mutated_snapshot),
        "planted close-omission defect must violate verify_release_closed_device"
    );
}

#[tokio::test]
async fn abort_paths_15s_ceiling_midflight_revocation_and_view_teardown_leave_zero_leaks() {
    let capture = FakeCapture::new(vec![0.25; 1600]);
    let (stt, entered_stt, resume_stt) = FakeStt::with_barrier("늦은 전사 결과");
    let controller = Arc::new(LivePttController::new(capture.clone(), Some(stt.clone())));
    controller.bind_session(20);

    // 1. Escape, FocusLost, MissingKeyUp, PointerCancel, DeviceDisconnected, SystemSleep during capture.
    for (idx, reason) in [
        LivePttAbortReason::Escape,
        LivePttAbortReason::FocusLost,
        LivePttAbortReason::MissingKeyUp,
        LivePttAbortReason::PointerCancel,
        LivePttAbortReason::DeviceDisconnected,
        LivePttAbortReason::SystemSleep,
    ]
    .into_iter()
    .enumerate()
    {
        let expected_turn = (idx as u64) + 1;
        assert_eq!(
            controller.press(open_gate(), LivePttTrigger::PointerButton),
            LivePttPressDecision::OpenMicrophone {
                session_generation: 20,
                turn_number: expected_turn,
            }
        );
        assert!(capture.is_capturing());
        assert_eq!(
            controller.abort(reason),
            Some(LivePttHandoff {
                session_generation: 20,
                turn_number: expected_turn,
                outcome: LivePttFinalOutcome::Cancelled { reason },
            })
        );
        assert!(!capture.is_capturing());
        let port = controller.telemetry().port;
        assert_eq!(port.active_streams, 0);
        assert_eq!(port.close_calls, expected_turn);
        assert_eq!(port.cancel_calls, expected_turn);
    }
    assert_eq!(stt.calls.load(Ordering::SeqCst), 0);

    // 2. 15-second ceiling via enforce_max_duration: 14.999s stays active, 15.000s aborts without auto-resume.
    let start = Instant::now();
    assert_eq!(
        controller.press_at(open_gate(), LivePttTrigger::PointerButton, start),
        LivePttPressDecision::OpenMicrophone {
            session_generation: 20,
            turn_number: 7,
        }
    );
    assert_eq!(
        controller.enforce_max_duration(start + Duration::from_millis(14_999)),
        None
    );
    assert!(capture.is_capturing());
    assert_eq!(
        controller.enforce_max_duration(start + MAX_LIVE_PTT_UTTERANCE),
        Some(LivePttHandoff {
            session_generation: 20,
            turn_number: 7,
            outcome: LivePttFinalOutcome::Cancelled {
                reason: LivePttAbortReason::MaxDurationReached,
            },
        })
    );
    assert!(!capture.is_capturing());
    assert_eq!(
        controller.enforce_max_duration(start + Duration::from_secs(20)),
        None
    );

    // 3. Switching session generation while capturing closes the stream immediately.
    assert_eq!(
        controller.press_at(open_gate(), LivePttTrigger::PointerButton, start),
        LivePttPressDecision::OpenMicrophone {
            session_generation: 20,
            turn_number: 8,
        }
    );
    assert!(capture.is_capturing());
    controller.bind_session(20); // identical generation keeps stream open
    assert!(capture.is_capturing());
    controller.bind_session(21); // new generation cancels active stream
    assert!(!capture.is_capturing());
    let switched_port = controller.telemetry().port;
    assert_eq!(switched_port.active_streams, 0);
    assert_eq!(switched_port.close_calls, 8);
    assert_eq!(switched_port.cancel_calls, 8);

    // Fresh controller session switch from 0 -> 1 close/cancel calls catches *= and -= mutations.
    let fresh_capture = FakeCapture::new(vec![0.1; 160]);
    let fresh_ctrl = LivePttController::new(fresh_capture, Some(FakeStt::local("단가")));
    fresh_ctrl.bind_session(1);
    assert_eq!(
        fresh_ctrl.press_at(open_gate(), LivePttTrigger::PointerButton, start),
        LivePttPressDecision::OpenMicrophone {
            session_generation: 1,
            turn_number: 1,
        }
    );
    fresh_ctrl.bind_session(2);
    assert_eq!(fresh_ctrl.telemetry().port.close_calls, 1);
    assert_eq!(fresh_ctrl.telemetry().port.cancel_calls, 1);

    // 4. Mid-transcription view teardown drops late recognition output and leaves 0 active streams/tasks.
    assert_eq!(
        controller.press_at(open_gate(), LivePttTrigger::PointerButton, start),
        LivePttPressDecision::OpenMicrophone {
            session_generation: 21,
            turn_number: 1,
        }
    );
    let ctrl_clone = Arc::clone(&controller);
    let inflight = tokio::spawn(async move {
        ctrl_clone
            .release_and_transcribe_at(21, 1, start + Duration::from_secs(1), open_gate)
            .await
    });
    tokio::time::timeout(Duration::from_secs(3), entered_stt.notified())
        .await
        .expect("STT barrier must be reached");
    assert_eq!(
        controller.teardown_view(),
        Some(LivePttHandoff {
            session_generation: 21,
            turn_number: 1,
            outcome: LivePttFinalOutcome::Cancelled {
                reason: LivePttAbortReason::ViewClosed,
            },
        })
    );
    resume_stt.notify_one();
    assert_eq!(
        inflight.await.unwrap(),
        None,
        "late transcript from closed view/session must never be delivered"
    );

    // Reopening view under session 22 has zero residual streams or transcriptions.
    controller.bind_session(22);
    let post_reopen = controller.telemetry().port;
    assert_eq!(post_reopen.active_streams, 0);
    assert_eq!(post_reopen.active_transcriptions, 0);
}

#[tokio::test]
async fn silence_device_errors_stt_failures_and_midhold_provider_drift_report_denominators() {
    let capture = FakeCapture::new(Vec::new());
    let stt = FakeStt::local("");
    let controller = LivePttController::new(capture.clone(), Some(stt.clone()));
    controller.bind_session(30);

    // 1. Empty capture buffer -> Silence without calling STT.
    assert_eq!(
        controller.press(open_gate(), LivePttTrigger::PointerButton),
        LivePttPressDecision::OpenMicrophone {
            session_generation: 30,
            turn_number: 1,
        }
    );
    assert_eq!(
        controller.release_and_transcribe(30, 1, open_gate).await,
        Some(LivePttHandoff {
            session_generation: 30,
            turn_number: 1,
            outcome: LivePttFinalOutcome::Silence,
        })
    );
    assert_eq!(stt.calls.load(Ordering::SeqCst), 0);

    // 2. Device start failure -> Reject(DeviceUnavailable), active_streams stays 0.
    capture.fail_start.store(true, Ordering::SeqCst);
    assert_eq!(
        controller.press(open_gate(), LivePttTrigger::PointerButton),
        LivePttPressDecision::Reject {
            reason: LivePttUnavailableReason::DeviceUnavailable,
        }
    );
    capture.fail_start.store(false, Ordering::SeqCst);
    assert_eq!(controller.telemetry().port.active_streams, 0);

    // 3. Device stop failure -> DeviceError, increments release_close_failures & utterance_final_failures.
    *capture.next_samples.lock() = vec![0.3; 800];
    capture.fail_stop.store(true, Ordering::SeqCst);
    assert_eq!(
        controller.press(open_gate(), LivePttTrigger::PointerButton),
        LivePttPressDecision::OpenMicrophone {
            session_generation: 30,
            turn_number: 3,
        }
    );
    assert_eq!(
        controller.release_and_transcribe(30, 3, open_gate).await,
        Some(LivePttHandoff {
            session_generation: 30,
            turn_number: 3,
            outcome: LivePttFinalOutcome::DeviceError,
        })
    );
    capture.fail_stop.store(false, Ordering::SeqCst);

    // 4. Local STT recognition error -> RecognitionError, increments utterance_final_failures.
    stt.fail.store(true, Ordering::SeqCst);
    assert_eq!(
        controller.press(open_gate(), LivePttTrigger::PointerButton),
        LivePttPressDecision::OpenMicrophone {
            session_generation: 30,
            turn_number: 4,
        }
    );
    assert_eq!(
        controller.release_and_transcribe(30, 4, open_gate).await,
        Some(LivePttHandoff {
            session_generation: 30,
            turn_number: 4,
            outcome: LivePttFinalOutcome::RecognitionError,
        })
    );
    stt.fail.store(false, Ordering::SeqCst);

    // 5. Mid-hold drift to cloud provider is blocked before transcribe with Cancelled(ModelUnavailable).
    assert_eq!(
        controller.press(open_gate(), LivePttTrigger::PointerButton),
        LivePttPressDecision::OpenMicrophone {
            session_generation: 30,
            turn_number: 5,
        }
    );
    stt.name_is_cloud.store(true, Ordering::SeqCst);
    assert_eq!(
        controller.release_and_transcribe(30, 5, open_gate).await,
        Some(LivePttHandoff {
            session_generation: 30,
            turn_number: 5,
            outcome: LivePttFinalOutcome::Cancelled {
                reason: LivePttAbortReason::ModelUnavailable,
            },
        })
    );

    let telemetry = controller.telemetry();
    assert_eq!(telemetry.port.active_streams, 0);
    assert_eq!(telemetry.port.active_transcriptions, 0);
    assert_eq!(telemetry.port.close_calls, 4);
    assert_eq!(telemetry.release_to_device_close.completed_samples, 3);
    assert_eq!(telemetry.release_to_device_close.failed_attempts, 1);
    assert_eq!(
        telemetry
            .utterance_end_to_final_transcript
            .completed_samples,
        1
    );
    assert_eq!(
        telemetry.utterance_end_to_final_transcript.failed_attempts,
        3
    );

    // Fresh controller stop-error path verifies close_calls increments 0 -> 1 on device stop failure.
    let stop_fail_cap = FakeCapture::new(vec![0.2; 160]);
    stop_fail_cap.fail_stop.store(true, Ordering::SeqCst);
    let stop_fail_ctrl = LivePttController::new(stop_fail_cap, Some(FakeStt::local("단가")));
    stop_fail_ctrl.bind_session(1);
    assert_eq!(
        stop_fail_ctrl.press(open_gate(), LivePttTrigger::PointerButton),
        LivePttPressDecision::OpenMicrophone {
            session_generation: 1,
            turn_number: 1,
        }
    );
    assert_eq!(
        stop_fail_ctrl.release_and_transcribe(1, 1, open_gate).await,
        Some(LivePttHandoff {
            session_generation: 1,
            turn_number: 1,
            outcome: LivePttFinalOutcome::DeviceError,
        })
    );
    assert_eq!(stop_fail_ctrl.telemetry().port.close_calls, 1);
}
