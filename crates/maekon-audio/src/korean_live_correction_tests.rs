use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use maekon_core::error::CoreError;
use maekon_core::models::audio::live_correction::{
    LiveSelectionContext, LiveUtteranceIntent, NonCommandKind, RelativeMonthHint,
    ReviewedQuoteBaseline, SourceConflictReason,
};
use maekon_core::models::audio::{AudioBuffer, TranscriptionResult};
use maekon_core::models::purchase_quote_review::QuantityUnit;
use maekon_core::ports::audio_capture::AudioCapturePort;
use maekon_core::ports::stt_provider::SttProvider;

use super::*;

struct SyntheticPcmCapture {
    capturing: AtomicBool,
    samples: Vec<f32>,
}

impl SyntheticPcmCapture {
    fn speech() -> Arc<Self> {
        Arc::new(Self {
            capturing: AtomicBool::new(false),
            samples: vec![0.25; 8_000],
        })
    }
}

impl AudioCapturePort for SyntheticPcmCapture {
    fn start(&self) -> Result<(), CoreError> {
        self.capturing.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn stop(&self) -> Result<AudioBuffer, CoreError> {
        self.capturing.store(false, Ordering::SeqCst);
        Ok(AudioBuffer::new(self.samples.clone()))
    }

    fn is_capturing(&self) -> bool {
        self.capturing.load(Ordering::SeqCst)
    }
}

struct DeterministicLocalStt {
    name: &'static str,
    output_text: String,
}

impl DeterministicLocalStt {
    fn whisper(text: &str) -> Arc<Self> {
        Arc::new(Self {
            name: "whisper_local",
            output_text: text.to_owned(),
        })
    }

    fn cloud_forbidden(text: &str) -> Arc<Self> {
        Arc::new(Self {
            name: "cloud_stt",
            output_text: text.to_owned(),
        })
    }
}

#[async_trait]
impl SttProvider for DeterministicLocalStt {
    async fn transcribe(&self, audio: AudioBuffer) -> Result<TranscriptionResult, CoreError> {
        Ok(TranscriptionResult {
            text: self.output_text.clone(),
            language: Some("ko".to_owned()),
            duration_secs: audio.duration_secs,
            processing_secs: 0.01,
        })
    }

    fn provider_name(&self) -> &str {
        self.name
    }
}

fn baseline() -> ReviewedQuoteBaseline {
    ReviewedQuoteBaseline {
        item_code: "B-208".to_owned(),
        unit_price_krw: 14_800,
        unit: QuantityUnit::Each,
    }
}

fn selection() -> LiveSelectionContext {
    LiveSelectionContext {
        selected_targets: vec!["B-208@7/2026-12.confirmed".to_owned()],
        neighbor_targets: vec!["B-280@7/2026-12.confirmed".to_owned()],
        default_unique_target: Some("B-208@7/2026-12.confirmed".to_owned()),
    }
}

#[tokio::test]
async fn evaluates_synthetic_korean_scripts_across_text_transcript_and_synthetic_audio_modalities()
{
    let base = baseline();
    let sel = selection();

    let scripts: [(&str, &str, LiveUtteranceIntent); 4] = [
        (
            "SCRIPT-MONTH-REPAIR",
            "지난달 단가… 아니 이번 달 확정 단가 보여 줘",
            LiveUtteranceIntent::Guidance {
                month_hint: Some(RelativeMonthHint::CurrentMonth),
                resolved_target_id: Some("B-208@7/2026-12.confirmed".to_owned()),
                self_repaired: true,
            },
        ),
        (
            "SCRIPT-PRICE-CONFLICT",
            "14,800원 아니 148,000원",
            LiveUtteranceIntent::SourceConflictHold {
                reason: SourceConflictReason::PriceConflictWithReviewedSource {
                    spoken_krw: 148_000,
                    reviewed_krw: 14_800,
                },
            },
        ),
        (
            "SCRIPT-QUOTED-SPEECH",
            "그 사람이 넣어 달라고 했대",
            LiveUtteranceIntent::NonCommand {
                kind: NonCommandKind::QuotedOrReportedSpeech,
            },
        ),
        ("SCRIPT-STOP", "멈춰", LiveUtteranceIntent::Stop),
    ];

    for (id, script, expected) in &scripts {
        let report = evaluate_script_across_three_modalities(
            id,
            script,
            expected,
            &base,
            &sel,
            SyntheticPcmCapture::speech(),
            DeterministicLocalStt::whisper(script),
            Duration::from_millis(600),
        )
        .await;
        assert_eq!(report.script_id, *id);
        assert_eq!(report.canonical_script_text, *script);
        assert_eq!(
            report.diagnostic,
            ModalityDiagnosticVerdict::AllModalitiesConsistent
        );
        assert_eq!(&report.keyboard_intent, expected);
        assert_eq!(&report.transcript_handoff_intent, expected);
        assert_eq!(report.synthetic_audio_transcript.as_deref(), Some(*script));
        assert_eq!(report.synthetic_audio_intent.as_ref(), Some(expected));
    }

    // Recognition error (STT misheard 14,800 KRW as 148,000 KRW) is isolated from intent error!
    let expected_preview = LiveUtteranceIntent::WritePreviewRequest {
        resolved_target_id: "B-208@7/2026-12.confirmed".to_owned(),
        verified_price_krw: Some(14_800),
        self_repaired: false,
    };
    let stt_drift = evaluate_script_across_three_modalities(
        "SCRIPT-STT-DRIFT",
        "여기에 14,800원 넣어 줘",
        &expected_preview,
        &base,
        &sel,
        SyntheticPcmCapture::speech(),
        DeterministicLocalStt::whisper("여기에 148,000원 넣어 줘"),
        Duration::from_millis(600),
    )
    .await;
    assert_eq!(
        stt_drift.diagnostic,
        ModalityDiagnosticVerdict::SttRecognitionMismatch {
            expected_transcript: "여기에 14,800원 넣어 줘".to_owned(),
            recognized_transcript: Some("여기에 148,000원 넣어 줘".to_owned()),
        }
    );

    // Cloud STT rejection leaves synthetic_audio_transcript == None -> SttRecognitionMismatch(None).
    let cloud_rejected = evaluate_script_across_three_modalities(
        "SCRIPT-CLOUD-REJECT",
        "멈춰",
        &LiveUtteranceIntent::Stop,
        &base,
        &sel,
        SyntheticPcmCapture::speech(),
        DeterministicLocalStt::cloud_forbidden("멈춰"),
        Duration::from_millis(500),
    )
    .await;
    assert_eq!(
        cloud_rejected.diagnostic,
        ModalityDiagnosticVerdict::SttRecognitionMismatch {
            expected_transcript: "멈춰".to_owned(),
            recognized_transcript: None,
        }
    );

    // Intent interpretation mismatch when caller's expected intent disagrees across all modalities.
    let intent_drift = evaluate_script_across_three_modalities(
        "SCRIPT-INTENT-DRIFT",
        "그 사람이 넣어 달라고 했대",
        &LiveUtteranceIntent::Stop,
        &base,
        &sel,
        SyntheticPcmCapture::speech(),
        DeterministicLocalStt::whisper("그 사람이 넣어 달라고 했대"),
        Duration::from_millis(500),
    )
    .await;
    assert_eq!(
        intent_drift.diagnostic,
        ModalityDiagnosticVerdict::IntentInterpretationMismatch {
            expected_intent: LiveUtteranceIntent::Stop,
            observed_intent: LiveUtteranceIntent::NonCommand {
                kind: NonCommandKind::QuotedOrReportedSpeech,
            },
        }
    );

    // Over-15s utterance hits MAX_LIVE_PTT_UTTERANCE ceiling (catches started + duration vs started - duration).
    let over_ceiling = evaluate_script_across_three_modalities(
        "SCRIPT-OVER-15S",
        "멈춰",
        &LiveUtteranceIntent::Stop,
        &base,
        &sel,
        SyntheticPcmCapture::speech(),
        DeterministicLocalStt::whisper("멈춰"),
        Duration::from_secs(16),
    )
    .await;
    assert_eq!(
        over_ceiling.diagnostic,
        ModalityDiagnosticVerdict::SttRecognitionMismatch {
            expected_transcript: "멈춰".to_owned(),
            recognized_transcript: None,
        }
    );
}
