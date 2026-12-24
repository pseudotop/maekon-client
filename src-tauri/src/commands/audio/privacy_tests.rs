use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use maekon_core::config_manager::ConfigManager;
use maekon_core::consent::{ConsentManager, ConsentPermissions};
use maekon_core::error::CoreError;
use maekon_core::models::audio::{AudioBuffer, TranscriptionResult, VadConfig};
use maekon_core::ports::audio_capture::AudioCapturePort;
use maekon_core::ports::consent_manager::ConsentManagerPort;
use maekon_core::ports::stt_provider::SttProvider;

use crate::runtime_state::{AudioContext, AudioRuntimeState};

use super::{
    ensure_capture_permitted, new_vad_speech_signal_channel, reconcile_audio_privacy_gate,
    run_vad_receiver, stop_and_transcribe_inner,
};

struct StatefulAudioCapture {
    capturing: AtomicBool,
    vad_active: AtomicBool,
    samples: parking_lot::Mutex<Vec<f32>>,
    cancel_calls: AtomicUsize,
    stop_calls: AtomicUsize,
    stop_vad_calls: AtomicUsize,
}

impl StatefulAudioCapture {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            capturing: AtomicBool::new(false),
            vad_active: AtomicBool::new(false),
            samples: parking_lot::Mutex::new(Vec::new()),
            cancel_calls: AtomicUsize::new(0),
            stop_calls: AtomicUsize::new(0),
            stop_vad_calls: AtomicUsize::new(0),
        })
    }

    fn seed_ptt_recording(&self, samples: Vec<f32>) {
        self.capturing.store(true, Ordering::SeqCst);
        *self.samples.lock() = samples;
    }

    fn seed_vad_listening(&self) {
        self.vad_active.store(true, Ordering::SeqCst);
    }
}

impl AudioCapturePort for StatefulAudioCapture {
    fn start(&self) -> Result<(), CoreError> {
        self.capturing.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn stop(&self) -> Result<AudioBuffer, CoreError> {
        self.stop_calls.fetch_add(1, Ordering::SeqCst);
        self.capturing.store(false, Ordering::SeqCst);
        let samples = std::mem::take(&mut *self.samples.lock());
        Ok(AudioBuffer::new(samples))
    }

    fn cancel_capture(&self) -> Result<(), CoreError> {
        self.cancel_calls.fetch_add(1, Ordering::SeqCst);
        self.capturing.store(false, Ordering::SeqCst);
        self.samples.lock().clear();
        Ok(())
    }

    fn is_capturing(&self) -> bool {
        self.capturing.load(Ordering::SeqCst)
    }

    fn start_vad(
        &self,
        _config: VadConfig,
        _on_speech_signal: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<(), CoreError> {
        self.vad_active.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn stop_vad(&self) -> Result<(), CoreError> {
        self.vad_active.store(false, Ordering::SeqCst);
        self.stop_vad_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn is_vad_active(&self) -> bool {
        self.vad_active.load(Ordering::SeqCst)
    }

    fn drain_speech_buffer(&self) -> Result<AudioBuffer, CoreError> {
        Ok(AudioBuffer::new(Vec::new()))
    }
}

struct CountingStt {
    calls: AtomicUsize,
}

impl CountingStt {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
        })
    }
}

#[async_trait::async_trait]
impl SttProvider for CountingStt {
    async fn transcribe(&self, _audio: AudioBuffer) -> Result<TranscriptionResult, CoreError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(TranscriptionResult {
            text: "transcribed".to_string(),
            language: Some("en".to_string()),
            duration_secs: 1.0,
            processing_secs: 0.1,
        })
    }

    fn provider_name(&self) -> &str {
        "counting-stt"
    }
}

fn build_audio_state(
    dir: &std::path::Path,
    capture: Arc<StatefulAudioCapture>,
    stt: Arc<CountingStt>,
) -> (AudioRuntimeState, ConfigManager) {
    let cfg = ConfigManager::with_paths(dir.join("config.json"), None).expect("config manager");
    cfg.update_with(|c| {
        c.audio.enabled = true;
        Ok(())
    })
    .expect("enable audio");
    let cm = ConsentManager::new(dir.join("consent.json"));
    cm.grant_consent(
        ConsentPermissions {
            microphone: true,
            ..Default::default()
        },
        30,
    )
    .expect("grant mic consent");
    let audio = AudioContext {
        capture: Some(capture as Arc<dyn AudioCapturePort>),
        synthetic_fixture: false,
        stt_engine: Arc::new(tokio::sync::RwLock::new(Some(stt as Arc<dyn SttProvider>))),
        model_downloader: None,
        model_dir: dir.join("models"),
        downloading: Arc::new(AtomicBool::new(false)),
        download_cancel: Arc::new(AtomicBool::new(false)),
        vad_state: Arc::new(parking_lot::Mutex::new("idle".into())),
    };
    let state = AudioRuntimeState::new(
        cfg.clone(),
        Some(Arc::new(cm) as Arc<dyn ConsentManagerPort>),
        Arc::new(AtomicBool::new(false)),
        audio,
        None,
    );
    (state, cfg)
}

#[test]
fn ensure_capture_permitted_blocks_privacy_mode_independently_of_capture_paused() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (state, cfg) =
        build_audio_state(dir.path(), StatefulAudioCapture::new(), CountingStt::new());

    assert_eq!(
        ensure_capture_permitted(&state).expect("audio capture permitted when Privacy Mode is off"),
        ()
    );

    cfg.update_with(|c| {
        c.vision.privacy_mode = true;
        Ok(())
    })
    .expect("enable privacy mode");
    let err = ensure_capture_permitted(&state).expect_err("privacy mode must deny audio");
    assert_eq!(err.code, "validation.invalid_arguments");
    assert!(
        err.message.contains("Privacy Mode"),
        "expected Privacy Mode explanation, got: {}",
        err.message
    );
    assert!(
        !state.capture_paused().load(Ordering::SeqCst),
        "privacy_mode must not overwrite capture_paused"
    );

    // Turning privacy_mode off while capture_paused=false restores audio capture.
    cfg.update_with(|c| {
        c.vision.privacy_mode = false;
        Ok(())
    })
    .expect("disable privacy mode");
    assert_eq!(
        ensure_capture_permitted(&state).expect("audio capture permitted when Privacy Mode is off"),
        ()
    );

    // When capture_paused=true, toggling privacy_mode true->false preserves the pause veto.
    state.capture_paused().store(true, Ordering::SeqCst);
    cfg.update_with(|c| {
        c.vision.privacy_mode = true;
        Ok(())
    })
    .expect("re-enable privacy mode");
    cfg.update_with(|c| {
        c.vision.privacy_mode = false;
        Ok(())
    })
    .expect("disable privacy mode while paused");
    assert!(
        state.capture_paused().load(Ordering::SeqCst),
        "capture_paused must stay true after privacy_mode release"
    );
    let paused_err =
        ensure_capture_permitted(&state).expect_err("pause veto must remain active after release");
    assert_eq!(paused_err.code, "validation.invalid_arguments");
    assert!(
        paused_err.message.contains("pause"),
        "expected non-privacy-mode pause message, got: {}",
        paused_err.message
    );
}

#[tokio::test(start_paused = true)]
async fn reconcile_audio_privacy_gate_stops_vad_immediately_without_backstop_wait() {
    let dir = tempfile::tempdir().expect("temp dir");
    let capture = StatefulAudioCapture::new();
    capture.seed_vad_listening();
    let stt = CountingStt::new();
    let (state, cfg) = build_audio_state(dir.path(), capture.clone(), stt);

    let vad_state = Arc::new(parking_lot::Mutex::new("listening".to_string()));
    let emitted = Arc::new(parking_lot::Mutex::new(
        Vec::<(String, serde_json::Value)>::new(),
    ));
    let emitted_sink = emitted.clone();
    let (_tx, rx) = new_vad_speech_signal_channel();
    let handle = tokio::spawn(run_vad_receiver(
        rx,
        capture.clone(),
        state.audio().stt_engine.clone(),
        vad_state.clone(),
        cfg.clone(),
        state.consent_manager().cloned(),
        state.capture_paused().clone(),
        state.audio_regate().clone(),
        None,
        move |event, payload| {
            emitted_sink.lock().push((event.to_string(), payload));
        },
    ));

    // Consume the immediate t=0 interval tick with the gate OPEN so the next
    // backstop tick is strictly 2s in the future.
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert!(
        !reconcile_audio_privacy_gate(&state),
        "open gate must be a no-op"
    );
    assert_eq!(capture.stop_vad_calls.load(Ordering::SeqCst), 0);
    assert!(!handle.is_finished());

    // Enable Privacy Mode and reconcile WITHOUT advancing virtual time.
    cfg.update_with(|c| {
        c.vision.privacy_mode = true;
        Ok(())
    })
    .expect("enable privacy mode");
    assert!(
        reconcile_audio_privacy_gate(&state),
        "closed gate must signal immediate VAD teardown"
    );
    handle.await.expect("vad receiver must exit immediately");

    assert_eq!(capture.stop_vad_calls.load(Ordering::SeqCst), 1);
    assert!(!capture.is_vad_active());
    assert_eq!(*vad_state.lock(), "idle");
    assert!(
        emitted
            .lock()
            .iter()
            .any(|(event, payload)| event == "vad-state-changed"
                && payload["reason"] == "privacy_gate_closed"),
        "reconcile must emit privacy_gate_closed"
    );
    assert!(
        !state.capture_paused().load(Ordering::SeqCst),
        "privacy mode teardown must not mutate capture_paused"
    );
}

#[tokio::test]
async fn reconcile_audio_privacy_gate_cancels_active_ptt_and_blocks_post_release_revival() {
    let dir = tempfile::tempdir().expect("temp dir");
    let capture = StatefulAudioCapture::new();
    let stt = CountingStt::new();
    let (state, cfg) = build_audio_state(dir.path(), capture.clone(), stt.clone());

    // Case 1: PTT active -> privacy_mode=true -> immediate cancel_capture,
    // and calling stop_and_transcribe while still in privacy_mode returns Err with 0 STT calls.
    capture.seed_ptt_recording(vec![0.25, 0.5, 0.75]);
    assert!(capture.is_capturing());
    assert!(!reconcile_audio_privacy_gate(&state));
    assert_eq!(capture.cancel_calls.load(Ordering::SeqCst), 0);

    cfg.update_with(|c| {
        c.vision.privacy_mode = true;
        Ok(())
    })
    .expect("enable privacy mode");
    assert!(reconcile_audio_privacy_gate(&state));
    assert_eq!(capture.cancel_calls.load(Ordering::SeqCst), 1);
    assert!(!capture.is_capturing());

    let err = stop_and_transcribe_inner(&state)
        .await
        .expect_err("stop_and_transcribe must reject while Privacy Mode is active");
    assert_eq!(err.code, "validation.invalid_arguments");
    assert!(err.message.contains("Privacy Mode"));
    assert_eq!(stt.calls.load(Ordering::SeqCst), 0);

    // Case 2 (ABA non-revival): PTT active -> privacy_mode=true (canceled + wiped)
    // -> privacy_mode=false BEFORE stop_and_transcribe -> discarded buffer MUST NOT revive.
    cfg.update_with(|c| {
        c.vision.privacy_mode = false;
        Ok(())
    })
    .expect("disable privacy mode");
    capture.seed_ptt_recording(vec![0.4, 0.6, 0.8]);
    cfg.update_with(|c| {
        c.vision.privacy_mode = true;
        Ok(())
    })
    .expect("enable privacy mode mid-recording");
    assert!(reconcile_audio_privacy_gate(&state));
    assert_eq!(capture.cancel_calls.load(Ordering::SeqCst), 2);
    assert!(!capture.is_capturing());

    cfg.update_with(|c| {
        c.vision.privacy_mode = false;
        Ok(())
    })
    .expect("disable privacy mode before stop_and_transcribe");
    let empty_result = stop_and_transcribe_inner(&state)
        .await
        .expect("empty buffer returns empty result without calling STT");
    assert_eq!(empty_result.text, "");
    assert_eq!(
        stt.calls.load(Ordering::SeqCst),
        0,
        "pre-privacy-mode PTT audio must never be transcribed after privacy_mode release"
    );

    // Positive control: a brand-new recording started after release transcribes once.
    capture.seed_ptt_recording(vec![0.1, 0.2, 0.3]);
    let fresh = stop_and_transcribe_inner(&state)
        .await
        .expect("fresh PTT recording after privacy_mode release must transcribe");
    assert_eq!(fresh.text, "transcribed");
    assert_eq!(stt.calls.load(Ordering::SeqCst), 1);
}
