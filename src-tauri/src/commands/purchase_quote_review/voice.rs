//! Native push-to-talk runtime bridge for active quote guidance (#14446, MK-LIVE-03.1).
//!
//! Binds [`LivePttController`] to the live quote guidance session so:
//! - Microphone capture opens only in the main review window while a verified quote
//!   session is active, explicit voice consent is granted, capture is unpaused, and
//!   STT is strictly local (no cloud egress, no cloud fallback, no background download).
//! - Release closes the microphone stream FIRST before re-verifying session/file/privacy
//!   gates or invoking the local recognizer.
//! - Session stop, idle/lifetime expiry, saved-copy hash change, window loss, privacy mode,
//!   capture pause, consent revocation, 15s ceiling, and view teardown immediately cancel
//!   capture, wipe buffered PCM, and suppress late results.
//! - Zero audio files and zero transcript rows are persisted.

use std::sync::{atomic::Ordering, Arc};
use std::time::{Duration, Instant};

use maekon_core::config::SttProviderKind;
use maekon_core::error::CoreError;
use maekon_core::error_codes::AudioCode;
use maekon_core::models::audio::live_ptt::{
    LivePttAbortReason, LivePttFinalOutcome, LivePttGate, LivePttLatencyDistribution,
    LivePttPortMetrics, LivePttPressDecision, LivePttTelemetrySnapshot, LivePttTrigger,
    LivePttUnavailableReason, MAX_LIVE_PTT_UTTERANCE,
};
use maekon_core::models::audio::AudioBuffer;
use maekon_core::ports::audio_capture::AudioCapturePort;
use maekon_core::ports::consent_manager::ConsentGate;
use maekon_core::ports::stt_provider::SttProvider;
use maekon_core::services::live_ptt_controller::LivePttController;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, WebviewWindow};
use uuid::Uuid;

use super::live::desktop::{Desktop, Native};
use super::ReviewAccess;
use crate::runtime_state::AudioRuntimeState;

const WATCHDOG_POLL_INTERVAL: Duration = Duration::from_millis(40);

fn default_trigger() -> Trigger {
    Trigger::Pointer
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Trigger {
    Pointer,
    Keyboard { repeat: bool },
}

impl Trigger {
    fn into_core(self) -> LivePttTrigger {
        match self {
            Self::Pointer => LivePttTrigger::PointerButton,
            Self::Keyboard { repeat } => LivePttTrigger::KeyboardHold { repeat },
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Command {
    Open {
        session_id: Uuid,
        voice_consented: bool,
        #[serde(default = "default_trigger")]
        trigger: Trigger,
    },
    Release {
        session_id: Uuid,
        turn_number: u64,
        voice_consented: bool,
    },
    Abort {
        reason: LivePttAbortReason,
    },
    Teardown,
    Telemetry,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum Reply {
    Opened {
        session_generation: u64,
        turn_number: u64,
    },
    IgnoredRepeat {
        session_generation: u64,
        turn_number: u64,
    },
    Rejected {
        reason: LivePttUnavailableReason,
    },
    Completed {
        session_generation: u64,
        turn_number: u64,
        outcome: LivePttFinalOutcome,
        telemetry: LivePttTelemetrySnapshot,
    },
    Aborted {
        telemetry: LivePttTelemetrySnapshot,
    },
    Telemetry {
        telemetry: LivePttTelemetrySnapshot,
    },
}

pub(super) struct AudioPorts {
    pub capture: Option<Arc<dyn AudioCapturePort>>,
    pub stt: Option<Arc<dyn SttProvider>>,
    pub cloud_configured: bool,
    pub capture_paused: bool,
    pub global_audio_permitted: bool,
}

pub(super) trait VoiceEnvironment: Send + Sync {
    fn desktop(&self) -> Arc<dyn Desktop>;
    fn audio_ports(&self) -> AudioPorts;
    #[mutants::skip]
    fn max_utterance(&self) -> Duration {
        MAX_LIVE_PTT_UTTERANCE
    }
}

struct DisconnectedCapture;

impl AudioCapturePort for DisconnectedCapture {
    fn start(&self) -> Result<(), CoreError> {
        Err(CoreError::AudioCapture {
            code: AudioCode::CaptureFailed,
            message: "audio capture device unavailable".into(),
        })
    }

    fn stop(&self) -> Result<AudioBuffer, CoreError> {
        Ok(AudioBuffer::new(Vec::new()))
    }

    fn cancel_capture(&self) -> Result<(), CoreError> {
        Ok(())
    }

    fn is_capturing(&self) -> bool {
        false
    }
}

fn empty_telemetry() -> LivePttTelemetrySnapshot {
    LivePttTelemetrySnapshot {
        port: LivePttPortMetrics::default(),
        release_to_device_close: LivePttLatencyDistribution::from_samples(&[], 0),
        utterance_end_to_final_transcript: LivePttLatencyDistribution::from_samples(&[], 0),
    }
}

#[derive(Default)]
struct Inner {
    bound_ports: Option<(usize, usize)>,
    controller: Option<Arc<LivePttController>>,
    watchdog: Option<tokio::task::JoinHandle<()>>,
}

impl Inner {
    fn disarm(&mut self) {
        if let Some(handle) = self.watchdog.take() {
            handle.abort();
        }
    }

    fn controller_for(
        &mut self,
        capture: Option<Arc<dyn AudioCapturePort>>,
        stt: Option<Arc<dyn SttProvider>>,
    ) -> Arc<LivePttController> {
        let cap_id = capture
            .as_ref()
            .map_or(0, |c| Arc::as_ptr(c) as *const () as usize);
        let stt_id = stt
            .as_ref()
            .map_or(0, |s| Arc::as_ptr(s) as *const () as usize);
        if self.bound_ports == Some((cap_id, stt_id)) {
            if let Some(existing) = &self.controller {
                return Arc::clone(existing);
            }
        }
        self.disarm();
        if let Some(previous) = self.controller.take() {
            let _ = previous.teardown_view();
        }
        let port = capture.unwrap_or_else(|| Arc::new(DisconnectedCapture));
        let created = Arc::new(LivePttController::new(port, stt));
        self.bound_ports = Some((cap_id, stt_id));
        self.controller = Some(Arc::clone(&created));
        created
    }
}

#[derive(Clone, Default)]
pub(super) struct VoiceSessions(Arc<Mutex<Inner>>);

impl VoiceSessions {
    /// Invoked whenever the owning live quote session ends, expires, loses its allowed
    /// window, or fails file re-verification. Immediately closes any open microphone stream.
    pub(super) fn on_session_ended(&self) {
        let controller = {
            let mut state = self.0.lock();
            state.disarm();
            state.controller.clone()
        };
        if let Some(controller) = controller {
            let _ = controller.abort(LivePttAbortReason::SessionEnded);
            controller.bind_session(0);
        }
    }
}

struct AppVoiceEnvironment {
    app: AppHandle,
    desktop: Arc<dyn Desktop>,
    initial_stt: Option<Arc<dyn SttProvider>>,
}

impl VoiceEnvironment for AppVoiceEnvironment {
    #[mutants::skip]
    fn desktop(&self) -> Arc<dyn Desktop> {
        Arc::clone(&self.desktop)
    }

    #[mutants::skip]
    fn audio_ports(&self) -> AudioPorts {
        let Some(audio_state) = self.app.try_state::<AudioRuntimeState>() else {
            return AudioPorts {
                capture: None,
                stt: None,
                cloud_configured: false,
                capture_paused: true,
                global_audio_permitted: false,
            };
        };
        let cfg = audio_state.config_manager().snapshot();
        let cloud_configured = cfg.audio.stt_provider == SttProviderKind::Cloud;
        let paused =
            audio_state.capture_paused().load(Ordering::Acquire) || cfg.vision.privacy_mode;
        let global_audio_permitted = match audio_state.consent_manager() {
            Some(cm) => {
                let consent = ConsentGate::from_ref(Some(cm)).permissions_snapshot();
                crate::scheduler::audio_capture_permitted_now(&cfg, &consent, paused)
            }
            None => cfg.audio.enabled && !paused,
        };
        let capture = if cfg.audio.enabled {
            audio_state.audio().capture.clone()
        } else {
            None
        };
        let stt = audio_state
            .audio()
            .stt_engine
            .try_read()
            .ok()
            .and_then(|guard| guard.clone())
            .or_else(|| self.initial_stt.clone());
        AudioPorts {
            capture,
            stt,
            cloud_configured,
            capture_paused: paused,
            global_audio_permitted,
        }
    }
}

/// The caller (`review_purchase_quote`) has already verified that the request originates
/// from `REVIEW_WINDOW`.
#[mutants::skip]
pub(super) async fn handle(
    app: &AppHandle,
    window: &WebviewWindow,
    access: &ReviewAccess,
    command: Command,
) -> Reply {
    let initial_stt = match app.try_state::<AudioRuntimeState>() {
        Some(state) => state.audio().stt_engine.read().await.clone(),
        None => None,
    };
    let env: Arc<dyn VoiceEnvironment> = Arc::new(AppVoiceEnvironment {
        app: app.clone(),
        desktop: Arc::new(Native::new(window)),
        initial_stt,
    });
    execute(access, command, &env).await
}

fn build_gate(session_active: bool, voice_consented: bool, ports: &AudioPorts) -> LivePttGate {
    LivePttGate {
        session_active,
        voice_consented: voice_consented && ports.global_audio_permitted,
        window_focused: session_active,
        capture_paused: ports.capture_paused,
        system_awake: true,
        device_connected: ports.capture.is_some(),
        local_model_ready: ports.stt.is_some(),
    }
}

fn spawn_watchdog(
    controller: Arc<LivePttController>,
    env: Arc<dyn VoiceEnvironment>,
    started_at: Instant,
) -> tokio::task::JoinHandle<()> {
    let ceiling = env.max_utterance();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(WATCHDOG_POLL_INTERVAL).await;
            let ports = env.audio_ports();
            if ports.capture_paused {
                let _ = controller.abort(LivePttAbortReason::CapturePaused);
                return;
            }
            if !ports.global_audio_permitted {
                let _ = controller.abort(LivePttAbortReason::PermissionRevoked);
                return;
            }
            if ports.capture.is_none() {
                let _ = controller.abort(LivePttAbortReason::DeviceDisconnected);
                return;
            }
            if Instant::now().saturating_duration_since(started_at) >= ceiling {
                let _ = controller.abort(LivePttAbortReason::MaxDurationReached);
                return;
            }
        }
    })
}

pub(super) async fn execute(
    access: &ReviewAccess,
    command: Command,
    env: &Arc<dyn VoiceEnvironment>,
) -> Reply {
    let voice = access.sessions.voice();
    match command {
        Command::Open {
            session_id,
            voice_consented,
            trigger,
        } => {
            let ports = env.audio_ports();
            if ports.cloud_configured {
                return Reply::Rejected {
                    reason: LivePttUnavailableReason::CloudFallbackForbidden,
                };
            }
            let desktop = env.desktop();
            let generation = access
                .sessions
                .verify_voice_generation(access, &desktop, session_id)
                .await;
            let controller = voice
                .0
                .lock()
                .controller_for(ports.capture.clone(), ports.stt.clone());
            let Some(gen) = generation else {
                controller.bind_session(0);
                return Reply::Rejected {
                    reason: LivePttUnavailableReason::SessionInactive,
                };
            };
            controller.bind_session(gen);
            let gate = build_gate(true, voice_consented, &ports);
            let started_at = Instant::now();
            match controller.press_at(gate, trigger.into_core(), started_at) {
                LivePttPressDecision::OpenMicrophone {
                    session_generation,
                    turn_number,
                } => {
                    let handle =
                        spawn_watchdog(Arc::clone(&controller), Arc::clone(env), started_at);
                    let mut state = voice.0.lock();
                    state.disarm();
                    state.watchdog = Some(handle);
                    Reply::Opened {
                        session_generation,
                        turn_number,
                    }
                }
                LivePttPressDecision::IgnoreKeyRepeat {
                    session_generation,
                    turn_number,
                } => Reply::IgnoredRepeat {
                    session_generation,
                    turn_number,
                },
                LivePttPressDecision::Reject { reason } => Reply::Rejected { reason },
            }
        }
        Command::Release {
            session_id,
            turn_number,
            voice_consented,
        } => {
            let controller = {
                let mut state = voice.0.lock();
                state.disarm();
                state.controller.clone()
            };
            let Some(controller) = controller else {
                return Reply::Completed {
                    session_generation: 0,
                    turn_number,
                    outcome: LivePttFinalOutcome::Cancelled {
                        reason: LivePttAbortReason::SessionEnded,
                    },
                    telemetry: empty_telemetry(),
                };
            };
            let desktop = env.desktop();
            let initial_gen = access
                .sessions
                .voice_generation(access, &desktop, session_id)
                .unwrap_or(0);
            if initial_gen == 0 {
                let aborted = controller.abort(LivePttAbortReason::SessionEnded);
                let telemetry = controller.telemetry();
                let (gen, outcome) = aborted
                    .map(|h| (h.session_generation, h.outcome))
                    .unwrap_or((
                        0,
                        LivePttFinalOutcome::Cancelled {
                            reason: LivePttAbortReason::SessionEnded,
                        },
                    ));
                return Reply::Completed {
                    session_generation: gen,
                    turn_number,
                    outcome,
                    telemetry,
                };
            }
            let env_ref = Arc::clone(env);
            let handoff = controller
                .release_and_transcribe(initial_gen, turn_number, || {
                    let live_ports = env_ref.audio_ports();
                    if live_ports.cloud_configured {
                        return LivePttGate {
                            local_model_ready: false,
                            ..build_gate(true, voice_consented, &live_ports)
                        };
                    }
                    let still_active = access
                        .sessions
                        .voice_generation(access, &desktop, session_id)
                        == Some(initial_gen);
                    build_gate(still_active, voice_consented, &live_ports)
                })
                .await;
            let mut outcome = match handoff {
                Some(h) => h.outcome,
                None => LivePttFinalOutcome::Cancelled {
                    reason: LivePttAbortReason::SessionEnded,
                },
            };
            if let LivePttFinalOutcome::Transcript { .. } | LivePttFinalOutcome::Silence = &outcome
            {
                if access
                    .sessions
                    .verify_voice_generation(access, &desktop, session_id)
                    .await
                    != Some(initial_gen)
                {
                    outcome = LivePttFinalOutcome::Cancelled {
                        reason: LivePttAbortReason::SessionEnded,
                    };
                }
            }
            let telemetry = controller.telemetry();
            Reply::Completed {
                session_generation: initial_gen,
                turn_number,
                outcome,
                telemetry,
            }
        }
        Command::Abort { reason } => {
            let controller = {
                let mut state = voice.0.lock();
                state.disarm();
                state.controller.clone()
            };
            let telemetry = controller.map_or_else(empty_telemetry, |ctrl| {
                let _ = ctrl.abort(reason);
                ctrl.telemetry()
            });
            Reply::Aborted { telemetry }
        }
        Command::Teardown => {
            let controller = {
                let mut state = voice.0.lock();
                state.disarm();
                state.controller.clone()
            };
            let telemetry = controller.map_or_else(empty_telemetry, |ctrl| {
                let _ = ctrl.teardown_view();
                ctrl.telemetry()
            });
            Reply::Aborted { telemetry }
        }
        Command::Telemetry => {
            let controller = voice.0.lock().controller.clone();
            let telemetry = controller.map_or_else(empty_telemetry, |ctrl| ctrl.telemetry());
            Reply::Telemetry { telemetry }
        }
    }
}

#[cfg(test)]
mod tests;
