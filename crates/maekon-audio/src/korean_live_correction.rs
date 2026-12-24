//! Three-modality Korean live correction harness (`KeyboardText`, `PttTranscriptHandoff`,
//! and `SyntheticAudioBuffer` via local [`SttProvider`] + [`LivePttController`]) separating
//! speech-recognition errors from intent-classification errors (#14448, MK-LIVE-03.2).

use std::sync::Arc;
use std::time::{Duration, Instant};

use maekon_core::models::audio::live_correction::{
    classify_korean_live_utterance, LiveSelectionContext, LiveUtteranceIntent,
    ReviewedQuoteBaseline,
};
use maekon_core::models::audio::live_ptt::{
    LivePttFinalOutcome, LivePttGate, LivePttHandoff, LivePttPressDecision, LivePttTrigger,
};
use maekon_core::ports::audio_capture::AudioCapturePort;
use maekon_core::ports::stt_provider::SttProvider;
use maekon_core::services::live_ptt_controller::LivePttController;
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum ModalityDiagnosticVerdict {
    AllModalitiesConsistent,
    SttRecognitionMismatch {
        expected_transcript: String,
        recognized_transcript: Option<String>,
    },
    IntentInterpretationMismatch {
        expected_intent: LiveUtteranceIntent,
        observed_intent: LiveUtteranceIntent,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ThreeModalityScriptReport {
    pub script_id: String,
    pub canonical_script_text: String,
    pub keyboard_intent: LiveUtteranceIntent,
    pub transcript_handoff_intent: LiveUtteranceIntent,
    pub synthetic_audio_transcript: Option<String>,
    pub synthetic_audio_intent: Option<LiveUtteranceIntent>,
    pub diagnostic: ModalityDiagnosticVerdict,
}

/// Evaluates one canonical Korean script identically across direct keyboard text,
/// completed push-to-talk transcript handoff, and a synthetic push-to-talk audio run,
/// isolating STT recognition drift from intent classifier drift.
#[allow(clippy::too_many_arguments)]
pub async fn evaluate_script_across_three_modalities(
    script_id: &str,
    canonical_script_text: &str,
    expected_intent: &LiveUtteranceIntent,
    baseline: &ReviewedQuoteBaseline,
    selection: &LiveSelectionContext,
    capture: Arc<dyn AudioCapturePort>,
    stt: Arc<dyn SttProvider>,
    utterance_duration: Duration,
) -> ThreeModalityScriptReport {
    let keyboard_intent =
        classify_korean_live_utterance(canonical_script_text, false, baseline, selection);

    let handoff = LivePttHandoff {
        session_generation: 1,
        turn_number: 1,
        outcome: LivePttFinalOutcome::Transcript {
            text: canonical_script_text.to_owned(),
        },
    };
    let transcript_handoff_intent = match &handoff.outcome {
        LivePttFinalOutcome::Transcript { text } => {
            classify_korean_live_utterance(text, false, baseline, selection)
        }
        _ => unreachable!(),
    };

    let controller = LivePttController::new(capture, Some(stt));
    controller.bind_session(1);
    let gate = LivePttGate {
        session_active: true,
        voice_consented: true,
        window_focused: true,
        capture_paused: false,
        system_awake: true,
        device_connected: true,
        local_model_ready: true,
    };
    let started = Instant::now();
    let audio_handoff = match controller.press_at(gate, LivePttTrigger::PointerButton, started) {
        LivePttPressDecision::OpenMicrophone {
            session_generation,
            turn_number,
        } => {
            controller
                .release_and_transcribe_at(
                    session_generation,
                    turn_number,
                    started + utterance_duration,
                    || gate,
                )
                .await
        }
        LivePttPressDecision::IgnoreKeyRepeat { .. } | LivePttPressDecision::Reject { .. } => None,
    };

    let (synthetic_audio_transcript, synthetic_audio_intent) =
        match audio_handoff.map(|h| h.outcome) {
            Some(LivePttFinalOutcome::Transcript { text }) => {
                let intent = classify_korean_live_utterance(&text, false, baseline, selection);
                (Some(text), Some(intent))
            }
            _ => (None, None),
        };

    let diagnostic = if &keyboard_intent != expected_intent {
        ModalityDiagnosticVerdict::IntentInterpretationMismatch {
            expected_intent: expected_intent.clone(),
            observed_intent: keyboard_intent.clone(),
        }
    } else if synthetic_audio_transcript.as_deref() != Some(canonical_script_text) {
        ModalityDiagnosticVerdict::SttRecognitionMismatch {
            expected_transcript: canonical_script_text.to_owned(),
            recognized_transcript: synthetic_audio_transcript.clone(),
        }
    } else {
        ModalityDiagnosticVerdict::AllModalitiesConsistent
    };

    ThreeModalityScriptReport {
        script_id: script_id.to_owned(),
        canonical_script_text: canonical_script_text.to_owned(),
        keyboard_intent,
        transcript_handoff_intent,
        synthetic_audio_transcript,
        synthetic_audio_intent,
        diagnostic,
    }
}

#[cfg(test)]
#[path = "korean_live_correction_tests.rs"]
mod tests;
