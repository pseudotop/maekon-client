//! Audio capture and speech-to-text data types.

#[path = "live_correction.rs"]
pub mod live_correction;
#[path = "live_ptt.rs"]
pub mod live_ptt;

use serde::{Deserialize, Serialize};

use crate::models::purchase_quote_review::QuantityUnit;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveInputOrigin {
    KeyboardText,
    PushToTalkTranscript,
    StopButton,
    EscapeKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelativeMonthHint {
    PreviousMonth,
    CurrentMonth,
    NextMonth,
    ExplicitMonth(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeicticTargetHint {
    CurrentSelection,
    AdjacentCell,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AmbiguityPromptKind {
    NeedSingleCurrentSelection,
    MultipleNeighborCells,
    MissingNeighborCell,
    UnclearTargetReference,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NonCommandKind {
    QuotedOrReportedSpeech,
    DeclarativeChitchat,
    AffirmationWithoutButtonAuthority,
    NoiseOrSilence,
    TruncatedPartial,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SourceConflictReason {
    PriceConflictWithReviewedSource {
        spoken_krw: u64,
        reviewed_krw: u64,
    },
    UnitConflictWithReviewedSource {
        spoken_unit: QuantityUnit,
        reviewed_unit: QuantityUnit,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReviewedQuoteBaseline {
    pub item_code: String,
    pub unit_price_krw: u64,
    pub unit: QuantityUnit,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveSelectionContext {
    pub selected_targets: Vec<String>,
    pub neighbor_targets: Vec<String>,
    pub default_unique_target: Option<String>,
}

/// Raw 16kHz mono f32 PCM audio buffer.
#[derive(Debug, Clone)]
pub struct AudioBuffer {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
    pub duration_secs: f32,
}

impl AudioBuffer {
    /// Create a new buffer from 16kHz mono samples.
    pub fn new(samples: Vec<f32>) -> Self {
        let duration_secs = samples.len() as f32 / 16000.0;
        Self {
            samples,
            sample_rate: 16000,
            duration_secs,
        }
    }

    /// Whether the buffer contains no audio data.
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// Encode PCM samples as a WAV byte buffer (16-bit, 16kHz, mono).
    /// Used for uploading to cloud STT APIs that accept WAV format.
    pub fn to_wav_bytes(&self) -> Vec<u8> {
        let num_samples = self.samples.len();
        let data_size = (num_samples * 2) as u32; // 16-bit = 2 bytes per sample
        let file_size = 36 + data_size;

        let mut buf = Vec::with_capacity(44 + data_size as usize);

        // RIFF header
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&file_size.to_le_bytes());
        buf.extend_from_slice(b"WAVE");

        // fmt sub-chunk
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&16u32.to_le_bytes()); // sub-chunk size
        buf.extend_from_slice(&1u16.to_le_bytes()); // PCM format
        buf.extend_from_slice(&1u16.to_le_bytes()); // mono
        buf.extend_from_slice(&16000u32.to_le_bytes()); // sample rate
        buf.extend_from_slice(&32000u32.to_le_bytes()); // byte rate (16000 * 1 * 2)
        buf.extend_from_slice(&2u16.to_le_bytes()); // block align (1 * 2)
        buf.extend_from_slice(&16u16.to_le_bytes()); // bits per sample

        // data sub-chunk
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_size.to_le_bytes());
        for &sample in &self.samples {
            let clamped = (sample.clamp(-1.0, 1.0) * 32767.0) as i16;
            buf.extend_from_slice(&clamped.to_le_bytes());
        }

        buf
    }
}

/// Configuration for Voice Activity Detection (passed from config to AudioCapture).
#[derive(Debug, Clone)]
pub struct VadConfig {
    pub threshold: f32,
    pub silence_ms: u32,
    pub min_speech_ms: u32,
}

/// STT transcription result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscriptionResult {
    pub text: String,
    pub language: Option<String>,
    pub duration_secs: f32,
    pub processing_secs: f32,
}

/// A persisted speech-to-text transcription (V47, #8059).
///
/// Local-only by design: transcripts are voice content that stays on the device
/// ("meetings stay on your machine too"), so this record carries NO HLC/sync
/// columns and never enters the cross-device sync outbox. The `text` is the
/// PII-masked transcript — masking happens at the STT provider boundary, before
/// this record is ever built — so a persisted transcript inherits the same
/// privacy discipline as every other stored user artifact.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TranscriptRecord {
    /// Stable unique id. Also the `search_fts.segment_id` key for this row's
    /// keyword-search index entry.
    pub id: String,
    /// RFC3339 wall-clock time the utterance was transcribed. Range
    /// delete/query and age-retention sweeps filter on this column.
    pub timestamp: String,
    /// Length of the transcribed audio in seconds.
    pub duration_secs: f32,
    /// STT engine that produced the text: `whisper` | `cloud` | `fallback`.
    pub source: String,
    /// Detected language tag, when the provider reports one.
    pub language: Option<String>,
    /// PII-masked transcript text.
    pub text: String,
    /// RFC3339 time the row was persisted.
    pub created_at: String,
}

impl TranscriptRecord {
    /// Build a persistable record from a completed transcription, stamping a
    /// fresh id + wall-clock timestamps.
    ///
    /// `source` is the normalized STT engine label (`whisper` | `cloud` |
    /// `fallback`). The caller passes the already-PII-masked
    /// `TranscriptionResult` (masking runs at the provider boundary), so `text`
    /// inherits the mask.
    pub fn from_transcription(source: &str, result: &TranscriptionResult) -> Self {
        let now = chrono::Utc::now().to_rfc3339();
        Self {
            id: format!("transcript-{}", uuid::Uuid::new_v4()),
            timestamp: now.clone(),
            duration_secs: result.duration_secs,
            source: source.to_string(),
            language: result.language.clone(),
            text: result.text.clone(),
            created_at: now,
        }
    }
}

use crate::config::WhisperModelSize;

/// Download progress event sent via channel.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadProgress {
    pub progress_pct: Option<u8>,
    pub bytes_downloaded: u64,
    pub total_bytes: Option<u64>,
}

/// Model download/install status.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum ModelDownloadStatus {
    NotInstalled,
    Downloading {
        progress_pct: Option<u8>,
        bytes_downloaded: u64,
        total_bytes: Option<u64>,
    },
    Ready {
        path: String,
        size_bytes: u64,
    },
    Error {
        message: String,
    },
}

/// Combined audio subsystem status for the frontend.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioStatus {
    pub enabled: bool,
    pub selected_model: WhisperModelSize,
    pub model_status: ModelDownloadStatus,
    pub stt_provider_loaded: bool,
    #[serde(default)]
    pub stt_provider: String,
    /// Current mic input mode: "push_to_talk" or "voice_activity".
    #[serde(default)]
    pub mic_input_mode: String,
    /// VAD state: "idle", "listening", "speech", "transcribing".
    #[serde(default)]
    pub vad_state: String,
    /// #9639: whether this build compiled the cloud STT provider. No release
    /// target enables `cloud-stt`, yet the settings UI unconditionally showed
    /// a cloud radio + API-key field — a visibly dead control. The UI hides
    /// the option when this is false.
    #[serde(default)]
    pub cloud_stt_available: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_calculates_duration() {
        let buf = AudioBuffer::new(vec![0.0; 16000]);
        assert_eq!(buf.duration_secs, 1.0);
        assert_eq!(buf.sample_rate, 16000);
        assert!(!buf.is_empty());
    }

    #[test]
    fn new_half_second() {
        let buf = AudioBuffer::new(vec![0.0; 8000]);
        assert!((buf.duration_secs - 0.5).abs() < f32::EPSILON);
    }

    #[test]
    fn empty_buffer() {
        let buf = AudioBuffer::new(vec![]);
        assert!(buf.is_empty());
        assert_eq!(buf.duration_secs, 0.0);
    }

    #[test]
    fn whisper_model_size_serde_round_trip() {
        let size = crate::config::WhisperModelSize::Small;
        let json = serde_json::to_string(&size).unwrap();
        assert_eq!(json, "\"small\"");
        let restored: crate::config::WhisperModelSize = serde_json::from_str(&json).unwrap();
        assert_eq!(restored, size);
    }

    #[test]
    fn whisper_model_size_default_is_base() {
        assert_eq!(
            crate::config::WhisperModelSize::default(),
            crate::config::WhisperModelSize::Base
        );
    }

    #[test]
    fn model_download_status_serde_tagged() {
        let ready = ModelDownloadStatus::Ready {
            path: "/tmp/model.bin".into(),
            size_bytes: 142_000_000,
        };
        let json = serde_json::to_string(&ready).unwrap();
        assert!(json.contains("\"state\":\"ready\""));
        let restored: ModelDownloadStatus = serde_json::from_str(&json).unwrap();
        assert!(matches!(restored, ModelDownloadStatus::Ready { .. }));
    }

    #[test]
    fn model_download_status_not_installed_serde() {
        let status = ModelDownloadStatus::NotInstalled;
        let json = serde_json::to_string(&status).unwrap();
        assert_eq!(json, "{\"state\":\"not_installed\"}");
    }

    #[test]
    fn download_progress_with_none_pct() {
        let p = DownloadProgress {
            progress_pct: None,
            bytes_downloaded: 1024,
            total_bytes: None,
        };
        let json = serde_json::to_string(&p).unwrap();
        assert!(json.contains("\"progress_pct\":null"));
    }

    #[test]
    fn audio_status_serde() {
        let status = AudioStatus {
            enabled: true,
            selected_model: crate::config::WhisperModelSize::Base,
            model_status: ModelDownloadStatus::NotInstalled,
            stt_provider_loaded: false,
            stt_provider: String::new(),
            mic_input_mode: "push_to_talk".into(),
            vad_state: "idle".into(),
            cloud_stt_available: false,
        };
        let json = serde_json::to_string(&status).unwrap();
        let restored: AudioStatus = serde_json::from_str(&json).unwrap();
        assert!(restored.enabled);
        assert!(!restored.stt_provider_loaded);
        assert_eq!(restored.mic_input_mode, "push_to_talk");
        assert_eq!(restored.vad_state, "idle");
    }

    #[test]
    fn audio_status_missing_vad_fields_uses_defaults() {
        let json = r#"{"enabled":true,"selected_model":"base","model_status":{"state":"not_installed"},"stt_provider_loaded":false,"stt_provider":""}"#;
        let status: AudioStatus = serde_json::from_str(json).unwrap();
        assert_eq!(status.mic_input_mode, "");
        assert_eq!(status.vad_state, "");
    }

    #[test]
    fn vad_config_creation() {
        let cfg = VadConfig {
            threshold: 0.02,
            silence_ms: 800,
            min_speech_ms: 300,
        };
        assert!((cfg.threshold - 0.02).abs() < f32::EPSILON);
        assert_eq!(cfg.silence_ms, 800);
        assert_eq!(cfg.min_speech_ms, 300);
    }

    #[test]
    fn to_wav_bytes_valid_header() {
        let buf = AudioBuffer::new(vec![0.0; 16000]); // 1 second
        let wav = buf.to_wav_bytes();
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(&wav[36..40], b"data");
        // Total: 44 header + 32000 data = 32044
        assert_eq!(wav.len(), 44 + 32000);
    }

    #[test]
    fn to_wav_bytes_pcm16_conversion() {
        let buf = AudioBuffer::new(vec![1.0, -1.0, 0.0]);
        let wav = buf.to_wav_bytes();
        // PCM16 data starts at offset 44
        let s1 = i16::from_le_bytes([wav[44], wav[45]]);
        let s2 = i16::from_le_bytes([wav[46], wav[47]]);
        let s3 = i16::from_le_bytes([wav[48], wav[49]]);
        assert_eq!(s1, 32767); // 1.0 * 32767
        assert_eq!(s2, -32767); // -1.0 * 32767
        assert_eq!(s3, 0);
    }

    #[test]
    fn to_wav_bytes_clamps_out_of_range() {
        let buf = AudioBuffer::new(vec![2.0, -2.0]); // beyond [-1, 1]
        let wav = buf.to_wav_bytes();
        let s1 = i16::from_le_bytes([wav[44], wav[45]]);
        let s2 = i16::from_le_bytes([wav[46], wav[47]]);
        assert_eq!(s1, 32767); // clamped to 1.0
        assert_eq!(s2, -32767); // clamped to -1.0
    }

    #[test]
    fn to_wav_bytes_empty() {
        let buf = AudioBuffer::new(vec![]);
        let wav = buf.to_wav_bytes();
        assert_eq!(wav.len(), 44); // header only
    }

    #[test]
    fn transcript_record_from_transcription_copies_masked_fields() {
        let result = TranscriptionResult {
            text: "quarterly planning sync".to_string(),
            language: Some("en".to_string()),
            duration_secs: 12.5,
            processing_secs: 3.0,
        };
        let record = TranscriptRecord::from_transcription("whisper", &result);

        assert_eq!(record.text, "quarterly planning sync");
        assert_eq!(record.source, "whisper");
        assert_eq!(record.language.as_deref(), Some("en"));
        assert!((record.duration_secs - 12.5).abs() < f32::EPSILON);
        // A fresh id + non-empty timestamps must be stamped.
        assert!(
            record.id.starts_with("transcript-"),
            "id must be namespaced"
        );
        assert!(!record.timestamp.is_empty(), "timestamp must be stamped");
        assert_eq!(
            record.timestamp, record.created_at,
            "both stamps are the transcription instant"
        );
    }

    #[test]
    fn transcript_record_ids_are_unique() {
        let result = TranscriptionResult {
            text: "hello".to_string(),
            language: None,
            duration_secs: 1.0,
            processing_secs: 0.5,
        };
        let a = TranscriptRecord::from_transcription("cloud", &result);
        let b = TranscriptRecord::from_transcription("cloud", &result);
        assert_ne!(a.id, b.id, "each record must get a distinct id");
    }
}
