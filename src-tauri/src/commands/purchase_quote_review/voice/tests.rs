use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use maekon_core::models::audio::TranscriptionResult;
use maekon_core::models::live_session::{Surface, REVIEW_WINDOW};
use maekon_core::ports::vision::CaptureAuthority;
use serde_json::json;

use super::super::{fixtures, live, refused_origin, ReviewRequest};
use super::*;

struct FakeDesktop<F>(F);

impl<F: Fn() -> Surface<'static> + Send + Sync> Desktop for FakeDesktop<F> {
    fn surface(&self, _: Option<u64>) -> Surface<'static> {
        self.0()
    }

    fn authority(&self) -> Option<Arc<dyn CaptureAuthority>> {
        None
    }

    fn eyes(&self) -> std::io::Result<live::desktop::Eyes> {
        panic!("voice guidance must never inspect external windows")
    }

    fn pointer(&self) -> Option<(i32, i32)> {
        panic!("voice guidance must never query pointer coordinates")
    }
}

struct FakeCapture {
    capturing: AtomicBool,
    starts: AtomicUsize,
    stops: AtomicUsize,
    cancels: AtomicUsize,
    samples: Mutex<Vec<f32>>,
}

impl FakeCapture {
    fn new(samples: Vec<f32>) -> Self {
        Self {
            capturing: AtomicBool::new(false),
            starts: AtomicUsize::new(0),
            stops: AtomicUsize::new(0),
            cancels: AtomicUsize::new(0),
            samples: Mutex::new(samples),
        }
    }
}

impl AudioCapturePort for FakeCapture {
    fn start(&self) -> Result<(), CoreError> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        self.capturing.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn stop(&self) -> Result<AudioBuffer, CoreError> {
        self.stops.fetch_add(1, Ordering::SeqCst);
        self.capturing.store(false, Ordering::SeqCst);
        Ok(AudioBuffer::new(self.samples.lock().clone()))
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
    name: &'static str,
    text: Mutex<String>,
    calls: AtomicUsize,
    on_transcribe: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl FakeStt {
    fn local(text: &str) -> Self {
        Self {
            name: "whisper-local",
            text: Mutex::new(text.into()),
            calls: AtomicUsize::new(0),
            on_transcribe: Mutex::new(None),
        }
    }
}

#[async_trait]
impl SttProvider for FakeStt {
    async fn transcribe(&self, audio: AudioBuffer) -> Result<TranscriptionResult, CoreError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(hook) = self.on_transcribe.lock().take() {
            hook();
        }
        Ok(TranscriptionResult {
            text: self.text.lock().clone(),
            language: Some("ko".into()),
            duration_secs: audio.duration_secs,
            processing_secs: 0.01,
        })
    }

    fn provider_name(&self) -> &str {
        self.name
    }
}

struct TestEnv {
    desktop: Arc<dyn Desktop>,
    capture: Mutex<Option<Arc<dyn AudioCapturePort>>>,
    stt: Mutex<Option<Arc<dyn SttProvider>>>,
    cloud_configured: AtomicBool,
    capture_paused: AtomicBool,
    global_audio_permitted: AtomicBool,
    ceiling: Duration,
}

impl TestEnv {
    fn new(capture: Option<Arc<FakeCapture>>, stt: Option<Arc<FakeStt>>) -> Arc<Self> {
        Arc::new(Self {
            desktop: Arc::new(FakeDesktop(|| Surface::Review(REVIEW_WINDOW))),
            capture: Mutex::new(capture.map(|c| c as Arc<dyn AudioCapturePort>)),
            stt: Mutex::new(stt.map(|s| s as Arc<dyn SttProvider>)),
            cloud_configured: AtomicBool::new(false),
            capture_paused: AtomicBool::new(false),
            global_audio_permitted: AtomicBool::new(true),
            ceiling: MAX_LIVE_PTT_UTTERANCE,
        })
    }
}

impl VoiceEnvironment for TestEnv {
    fn desktop(&self) -> Arc<dyn Desktop> {
        Arc::clone(&self.desktop)
    }

    fn audio_ports(&self) -> AudioPorts {
        AudioPorts {
            capture: self.capture.lock().clone(),
            stt: self.stt.lock().clone(),
            cloud_configured: self.cloud_configured.load(Ordering::SeqCst),
            capture_paused: self.capture_paused.load(Ordering::SeqCst),
            global_audio_permitted: self.global_audio_permitted.load(Ordering::SeqCst),
        }
    }

    fn max_utterance(&self) -> Duration {
        self.ceiling
    }
}

async fn start_guidance(access: &ReviewAccess, dir: &std::path::Path, env: &TestEnv) -> Uuid {
    let attempt_id = Uuid::new_v4();
    let source_id = fixtures::select(access, attempt_id, dir).await;
    let start = live::Command::Start {
        attempt_id,
        source_id,
    };
    let live::Reply::Active {
        session_id,
        remaining_ms,
    } = live::execute(access, start, &env.desktop()).await
    else {
        panic!("expected active quote guidance session");
    };
    assert!((1..=60_000).contains(&remaining_ms));
    session_id
}

#[test]
fn disconnected_capture_stub_fails_closed_with_audio_capture_error() {
    let stub = DisconnectedCapture;
    let err = stub
        .start()
        .expect_err("disconnected capture stub must refuse start");
    assert!(matches!(
        err,
        CoreError::AudioCapture {
            code: AudioCode::CaptureFailed,
            ..
        }
    ));
    let buf = stub.stop().expect("stop returns empty buffer");
    assert!(buf.is_empty());
    assert_eq!(stub.cancel_capture().expect("cancel succeeds"), ());
    assert!(!stub.is_capturing());
}

#[test]
fn voice_ipc_enforces_main_window_origin_and_strict_schema() {
    let open = json!({
        "action": "voice",
        "command": {
            "action": "open",
            "session_id": Uuid::new_v4(),
            "voice_consented": true
        }
    });
    let parsed: ReviewRequest = serde_json::from_value(open).expect("valid open payload");
    assert!(!refused_origin(&parsed, REVIEW_WINDOW));
    assert!(refused_origin(&parsed, "tracking-panel"));
    assert!(refused_origin(&parsed, "magic-overlay"));

    let ReviewRequest::Voice {
        command: Command::Open { trigger, .. },
    } = parsed
    else {
        panic!("expected Voice::Open");
    };
    assert_eq!(trigger, Trigger::Pointer);

    let forged = json!({
        "action": "voice",
        "command": {
            "action": "open",
            "session_id": Uuid::new_v4(),
            "voice_consented": true,
            "session_generation": 99
        }
    });
    let err = match serde_json::from_value::<ReviewRequest>(forged) {
        Err(e) => e.to_string(),
        Ok(_) => panic!("renderer must not inject session_generation"),
    };
    assert!(err.contains("unknown field `session_generation`"), "{err}");
}

#[tokio::test]
async fn active_session_opens_closes_before_local_stt_ignores_key_repeat_and_tracks_telemetry() {
    let dir = tempfile::tempdir().expect("tempdir");
    let access = ReviewAccess::default();
    let capture = Arc::new(FakeCapture::new(vec![0.25; 1600]));
    let stt = Arc::new(FakeStt::local("이번 달 단가 보여 줘"));
    let capture_in_stt = Arc::clone(&capture);
    *stt.on_transcribe.lock() = Some(Box::new(move || {
        assert!(
            !capture_in_stt.is_capturing(),
            "microphone stream must close before local STT runs"
        );
    }));
    let env = TestEnv::new(Some(Arc::clone(&capture)), Some(Arc::clone(&stt)));
    let env_dyn: Arc<dyn VoiceEnvironment> = env.clone();

    // Release / abort / teardown / telemetry before any session opens fail closed cleanly.
    let pre_tel = execute(&access, Command::Telemetry, &env_dyn).await;
    assert_eq!(
        pre_tel,
        Reply::Telemetry {
            telemetry: empty_telemetry()
        }
    );
    let pre_abort = execute(
        &access,
        Command::Abort {
            reason: LivePttAbortReason::Escape,
        },
        &env_dyn,
    )
    .await;
    assert_eq!(
        pre_abort,
        Reply::Aborted {
            telemetry: empty_telemetry()
        }
    );
    let pre_teardown = execute(&access, Command::Teardown, &env_dyn).await;
    assert_eq!(
        pre_teardown,
        Reply::Aborted {
            telemetry: empty_telemetry()
        }
    );
    let pre_rel = execute(
        &access,
        Command::Release {
            session_id: Uuid::new_v4(),
            turn_number: 1,
            voice_consented: true,
        },
        &env_dyn,
    )
    .await;
    assert_eq!(
        pre_rel,
        Reply::Completed {
            session_generation: 0,
            turn_number: 1,
            outcome: LivePttFinalOutcome::Cancelled {
                reason: LivePttAbortReason::SessionEnded
            },
            telemetry: empty_telemetry()
        }
    );

    let session_id = start_guidance(&access, dir.path(), &env).await;

    // Keyboard press opens once; OS key repeat is ignored; concurrent pointer press is Busy.
    let opened = execute(
        &access,
        Command::Open {
            session_id,
            voice_consented: true,
            trigger: Trigger::Keyboard { repeat: false },
        },
        &env_dyn,
    )
    .await;
    assert_eq!(
        opened,
        Reply::Opened {
            session_generation: 1,
            turn_number: 1
        }
    );
    assert!(capture.is_capturing());

    let repeated = execute(
        &access,
        Command::Open {
            session_id,
            voice_consented: true,
            trigger: Trigger::Keyboard { repeat: true },
        },
        &env_dyn,
    )
    .await;
    assert_eq!(
        repeated,
        Reply::IgnoredRepeat {
            session_generation: 1,
            turn_number: 1
        }
    );
    assert_eq!(capture.starts.load(Ordering::SeqCst), 1);

    let second_source = execute(
        &access,
        Command::Open {
            session_id,
            voice_consented: true,
            trigger: Trigger::Pointer,
        },
        &env_dyn,
    )
    .await;
    assert_eq!(
        second_source,
        Reply::Rejected {
            reason: LivePttUnavailableReason::Busy
        }
    );

    let completed = execute(
        &access,
        Command::Release {
            session_id,
            turn_number: 1,
            voice_consented: true,
        },
        &env_dyn,
    )
    .await;
    let Reply::Completed {
        session_generation,
        turn_number,
        outcome,
        telemetry,
    } = completed
    else {
        panic!("expected completed utterance");
    };
    assert_eq!(session_generation, 1);
    assert_eq!(turn_number, 1);
    assert_eq!(
        outcome,
        LivePttFinalOutcome::Transcript {
            text: "이번 달 단가 보여 줘".into()
        }
    );
    assert!(!capture.is_capturing());
    assert_eq!(telemetry.port.open_calls, 1);
    assert_eq!(telemetry.port.close_calls, 1);
    assert_eq!(telemetry.port.active_streams, 0);
    assert_eq!(telemetry.port.persisted_recordings, 0);
    assert_eq!(telemetry.port.external_egress_attempts, 0);
    assert_eq!(telemetry.release_to_device_close.completed_samples, 1);
    assert_eq!(
        telemetry
            .utterance_end_to_final_transcript
            .completed_samples,
        1
    );
}

#[tokio::test]
async fn cloud_missing_model_consent_pause_and_inactive_session_open_zero_streams() {
    let dir = tempfile::tempdir().expect("tempdir");
    let access = ReviewAccess::default();
    let capture = Arc::new(FakeCapture::new(vec![0.1; 800]));
    let stt = Arc::new(FakeStt::local("확인"));
    let env = TestEnv::new(Some(Arc::clone(&capture)), Some(Arc::clone(&stt)));
    let env_dyn: Arc<dyn VoiceEnvironment> = env.clone();

    // Inactive session before start -> SessionInactive, 0 opens.
    assert_eq!(
        execute(
            &access,
            Command::Open {
                session_id: Uuid::new_v4(),
                voice_consented: true,
                trigger: Trigger::Pointer,
            },
            &env_dyn
        )
        .await,
        Reply::Rejected {
            reason: LivePttUnavailableReason::SessionInactive
        }
    );

    let session_id = start_guidance(&access, dir.path(), &env).await;

    // Cloud STT configuration -> CloudFallbackForbidden, 0 opens.
    env.cloud_configured.store(true, Ordering::SeqCst);
    assert_eq!(
        execute(
            &access,
            Command::Open {
                session_id,
                voice_consented: true,
                trigger: Trigger::Pointer,
            },
            &env_dyn
        )
        .await,
        Reply::Rejected {
            reason: LivePttUnavailableReason::CloudFallbackForbidden
        }
    );
    env.cloud_configured.store(false, Ordering::SeqCst);

    // Missing per-session consent or global audio permission -> ConsentRequired, 0 opens.
    assert_eq!(
        execute(
            &access,
            Command::Open {
                session_id,
                voice_consented: false,
                trigger: Trigger::Pointer,
            },
            &env_dyn
        )
        .await,
        Reply::Rejected {
            reason: LivePttUnavailableReason::ConsentRequired
        }
    );
    env.global_audio_permitted.store(false, Ordering::SeqCst);
    assert_eq!(
        execute(
            &access,
            Command::Open {
                session_id,
                voice_consented: true,
                trigger: Trigger::Pointer,
            },
            &env_dyn
        )
        .await,
        Reply::Rejected {
            reason: LivePttUnavailableReason::ConsentRequired
        }
    );
    env.global_audio_permitted.store(true, Ordering::SeqCst);

    // Capture paused -> CapturePaused, 0 opens.
    env.capture_paused.store(true, Ordering::SeqCst);
    assert_eq!(
        execute(
            &access,
            Command::Open {
                session_id,
                voice_consented: true,
                trigger: Trigger::Pointer,
            },
            &env_dyn
        )
        .await,
        Reply::Rejected {
            reason: LivePttUnavailableReason::CapturePaused
        }
    );
    env.capture_paused.store(false, Ordering::SeqCst);

    // Missing local STT model -> ModelNotInstalled, increments model_not_installed_rejections.
    *env.stt.lock() = None;
    assert_eq!(
        execute(
            &access,
            Command::Open {
                session_id,
                voice_consented: true,
                trigger: Trigger::Pointer,
            },
            &env_dyn
        )
        .await,
        Reply::Rejected {
            reason: LivePttUnavailableReason::ModelNotInstalled
        }
    );
    let Reply::Telemetry { telemetry } = execute(&access, Command::Telemetry, &env_dyn).await
    else {
        panic!("expected telemetry");
    };
    assert_eq!(telemetry.port.model_not_installed_rejections, 1);

    // Disconnected device -> DeviceUnavailable, 0 opens on FakeCapture.
    *env.stt.lock() = Some(stt);
    *env.capture.lock() = None;
    assert_eq!(
        execute(
            &access,
            Command::Open {
                session_id,
                voice_consented: true,
                trigger: Trigger::Pointer,
            },
            &env_dyn
        )
        .await,
        Reply::Rejected {
            reason: LivePttUnavailableReason::DeviceUnavailable
        }
    );
    assert_eq!(capture.starts.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn session_stop_file_tamper_watchdog_revocations_and_teardown_cancel_immediately() {
    // 1. Stopping the guidance session while holding immediately cancels capture.
    let dir = tempfile::tempdir().expect("tempdir");
    let access = ReviewAccess::default();
    let capture = Arc::new(FakeCapture::new(vec![0.2; 800]));
    let stt = Arc::new(FakeStt::local("단가"));
    let env = TestEnv::new(Some(Arc::clone(&capture)), Some(Arc::clone(&stt)));
    let env_dyn: Arc<dyn VoiceEnvironment> = env.clone();
    let session_id = start_guidance(&access, dir.path(), &env).await;

    assert!(matches!(
        execute(
            &access,
            Command::Open {
                session_id,
                voice_consented: true,
                trigger: Trigger::Pointer,
            },
            &env_dyn
        )
        .await,
        Reply::Opened { .. }
    ));
    assert!(capture.is_capturing());

    live::execute(&access, live::Command::Stop { session_id }, &env.desktop()).await;
    assert!(!capture.is_capturing());
    assert_eq!(capture.cancels.load(Ordering::SeqCst), 1);

    // Late release after session stop cannot invoke STT or publish a transcript.
    let late = execute(
        &access,
        Command::Release {
            session_id,
            turn_number: 1,
            voice_consented: true,
        },
        &env_dyn,
    )
    .await;
    assert!(matches!(
        late,
        Reply::Completed {
            outcome: LivePttFinalOutcome::Cancelled {
                reason: LivePttAbortReason::SessionEnded
            },
            ..
        }
    ));
    assert_eq!(stt.calls.load(Ordering::SeqCst), 0);

    // 2. Saved XLSX copy tampering or mid-hold cloud drift blocks final transcript publication.
    let dir2 = tempfile::tempdir().expect("tempdir2");
    let access2 = ReviewAccess::default();
    let capture2 = Arc::new(FakeCapture::new(vec![0.3; 800]));
    let stt2 = Arc::new(FakeStt::local("무효 결과"));
    let quote_path = dir2.path().join("quote.xlsx");
    *stt2.on_transcribe.lock() = Some(Box::new(move || {
        std::fs::write(&quote_path, b"tampered").expect("tamper quote workbook");
    }));
    let env2 = TestEnv::new(Some(Arc::clone(&capture2)), Some(Arc::clone(&stt2)));
    let env2_dyn: Arc<dyn VoiceEnvironment> = env2.clone();
    let sid2 = start_guidance(&access2, dir2.path(), &env2).await;
    assert!(matches!(
        execute(
            &access2,
            Command::Open {
                session_id: sid2,
                voice_consented: true,
                trigger: Trigger::Pointer,
            },
            &env2_dyn
        )
        .await,
        Reply::Opened { .. }
    ));
    let tampered = execute(
        &access2,
        Command::Release {
            session_id: sid2,
            turn_number: 1,
            voice_consented: true,
        },
        &env2_dyn,
    )
    .await;
    assert!(matches!(
        tampered,
        Reply::Completed {
            outcome: LivePttFinalOutcome::Cancelled {
                reason: LivePttAbortReason::SessionEnded
            },
            ..
        }
    ));

    // 2b. Mid-hold cloud drift on Release rejects before calling STT.
    let dir2b = tempfile::tempdir().expect("tempdir2b");
    let stt2b = Arc::new(FakeStt::local("클라우드 차단"));
    let env2b = TestEnv::new(Some(Arc::clone(&capture2)), Some(Arc::clone(&stt2b)));
    let env2b_dyn: Arc<dyn VoiceEnvironment> = env2b.clone();
    let sid2b = start_guidance(&access2, dir2b.path(), &env2b).await;
    assert!(matches!(
        execute(
            &access2,
            Command::Open {
                session_id: sid2b,
                voice_consented: true,
                trigger: Trigger::Pointer,
            },
            &env2b_dyn
        )
        .await,
        Reply::Opened { .. }
    ));
    env2b.cloud_configured.store(true, Ordering::SeqCst);
    let cloud_blocked = execute(
        &access2,
        Command::Release {
            session_id: sid2b,
            turn_number: 1,
            voice_consented: true,
        },
        &env2b_dyn,
    )
    .await;
    assert!(matches!(
        cloud_blocked,
        Reply::Completed {
            outcome: LivePttFinalOutcome::Cancelled {
                reason: LivePttAbortReason::ModelUnavailable
            },
            ..
        }
    ));
    assert_eq!(stt2b.calls.load(Ordering::SeqCst), 0);

    // 3. Watchdog closes capture automatically on ceiling, pause, permission revocation, and disconnect.
    let dir3 = tempfile::tempdir().expect("tempdir3");
    let access3 = ReviewAccess::default();
    let capture3 = Arc::new(FakeCapture::new(vec![0.2; 800]));
    let stt3 = Arc::new(FakeStt::local("단가"));
    let env3 = Arc::new(TestEnv {
        desktop: Arc::new(FakeDesktop(|| Surface::Review(REVIEW_WINDOW))),
        capture: Mutex::new(Some(Arc::clone(&capture3) as Arc<dyn AudioCapturePort>)),
        stt: Mutex::new(Some(Arc::clone(&stt3) as Arc<dyn SttProvider>)),
        cloud_configured: AtomicBool::new(false),
        capture_paused: AtomicBool::new(false),
        global_audio_permitted: AtomicBool::new(true),
        ceiling: Duration::from_millis(160),
    });
    let env3_dyn: Arc<dyn VoiceEnvironment> = env3.clone();
    let sid3 = start_guidance(&access3, dir3.path(), &env3).await;

    // 3a. Before ceiling (65ms > 40ms poll, < 160ms ceiling) capture stays open; releasing
    //     disarms the first watchdog so a second utterance is not killed by the first timer,
    //     and holding past 160ms on the second utterance auto-aborts cleanly.
    assert!(matches!(
        execute(
            &access3,
            Command::Open {
                session_id: sid3,
                voice_consented: true,
                trigger: Trigger::Pointer,
            },
            &env3_dyn
        )
        .await,
        Reply::Opened { turn_number: 1, .. }
    ));
    tokio::time::sleep(Duration::from_millis(65)).await;
    assert!(
        capture3.is_capturing(),
        "watchdog must not abort before ceiling"
    );
    assert!(matches!(
        execute(
            &access3,
            Command::Release {
                session_id: sid3,
                turn_number: 1,
                voice_consented: true,
            },
            &env3_dyn
        )
        .await,
        Reply::Completed { .. }
    ));
    tokio::time::sleep(Duration::from_millis(35)).await;
    assert!(matches!(
        execute(
            &access3,
            Command::Open {
                session_id: sid3,
                voice_consented: true,
                trigger: Trigger::Pointer,
            },
            &env3_dyn
        )
        .await,
        Reply::Opened { turn_number: 2, .. }
    ));
    tokio::time::sleep(Duration::from_millis(90)).await;
    assert!(
        capture3.is_capturing(),
        "disarmed watchdog from turn 1 must not abort turn 2 early"
    );
    tokio::time::sleep(Duration::from_millis(140)).await;
    assert!(!capture3.is_capturing());

    // 3b. Capture pause, global audio revocation, and device disconnect auto-abort via watchdog.
    let env4 = TestEnv::new(Some(Arc::clone(&capture3)), Some(Arc::clone(&stt3)));
    let env4_dyn: Arc<dyn VoiceEnvironment> = env4.clone();
    let sid4 = start_guidance(&access3, dir3.path(), &env4).await;
    assert!(matches!(
        execute(
            &access3,
            Command::Open {
                session_id: sid4,
                voice_consented: true,
                trigger: Trigger::Pointer,
            },
            &env4_dyn
        )
        .await,
        Reply::Opened { .. }
    ));
    env4.capture_paused.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(!capture3.is_capturing());
    env4.capture_paused.store(false, Ordering::SeqCst);

    assert!(matches!(
        execute(
            &access3,
            Command::Open {
                session_id: sid4,
                voice_consented: true,
                trigger: Trigger::Pointer,
            },
            &env4_dyn
        )
        .await,
        Reply::Opened { .. }
    ));
    env4.global_audio_permitted.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(!capture3.is_capturing());
    env4.global_audio_permitted.store(true, Ordering::SeqCst);

    assert!(matches!(
        execute(
            &access3,
            Command::Open {
                session_id: sid4,
                voice_consented: true,
                trigger: Trigger::Pointer,
            },
            &env4_dyn
        )
        .await,
        Reply::Opened { .. }
    ));
    *env4.capture.lock() = None;
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(!capture3.is_capturing());

    // 4. Port swap tears down the previous controller cleanly, and explicit Abort / Teardown leave 0 active streams.
    let capture_replacement = Arc::new(FakeCapture::new(vec![0.2; 800]));
    *env4.capture.lock() = Some(Arc::clone(&capture_replacement) as Arc<dyn AudioCapturePort>);
    assert!(matches!(
        execute(
            &access3,
            Command::Open {
                session_id: sid4,
                voice_consented: true,
                trigger: Trigger::Pointer,
            },
            &env4_dyn
        )
        .await,
        Reply::Opened { .. }
    ));
    assert!(capture_replacement.is_capturing());
    let aborted = execute(
        &access3,
        Command::Abort {
            reason: LivePttAbortReason::Escape,
        },
        &env4_dyn,
    )
    .await;
    let Reply::Aborted { telemetry } = aborted else {
        panic!("expected aborted reply");
    };
    assert_eq!(telemetry.port.active_streams, 0);
    assert!(!capture_replacement.is_capturing());

    assert!(matches!(
        execute(
            &access3,
            Command::Open {
                session_id: sid4,
                voice_consented: true,
                trigger: Trigger::Pointer,
            },
            &env4_dyn
        )
        .await,
        Reply::Opened { .. }
    ));
    let torn_down = execute(&access3, Command::Teardown, &env4_dyn).await;
    let Reply::Aborted { telemetry } = torn_down else {
        panic!("expected teardown reply");
    };
    assert_eq!(telemetry.port.active_streams, 0);
    assert!(!capture_replacement.is_capturing());
}
