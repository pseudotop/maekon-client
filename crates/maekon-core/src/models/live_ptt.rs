//! Domain state machine, turn binding, and latency summary contracts for
//! live guidance push-to-talk utterances (#14446, MK-LIVE-03.1).

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Experimental maximum duration for a single push-to-talk utterance (#14446).
/// Reaching this ceiling aborts capture and never auto-resumes.
pub const MAX_LIVE_PTT_UTTERANCE: Duration = Duration::from_secs(15);

/// Checks whether an [`SttProvider::provider_name`](crate::ports::stt_provider::SttProvider::provider_name)
/// denotes a strictly local recognizer (no cloud egress and no cloud fallback).
pub fn is_strictly_local_stt_provider(provider_name: &str) -> bool {
    let lower = provider_name.trim().to_ascii_lowercase();
    !lower.contains("cloud")
        && !lower.contains("fallback")
        && (lower.contains("whisper") || lower.contains("local"))
}

/// Snapshot of runtime prerequisites required before opening or transcribing
/// a live guidance push-to-talk utterance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LivePttGate {
    pub session_active: bool,
    pub voice_consented: bool,
    pub window_focused: bool,
    pub capture_paused: bool,
    pub system_awake: bool,
    pub device_connected: bool,
    pub local_model_ready: bool,
}

impl LivePttGate {
    /// Checks all prerequisites before opening the microphone.
    /// Returns the specific reason when microphone capture must remain closed.
    pub fn verify_before_open(self) -> Result<(), LivePttUnavailableReason> {
        if !self.session_active {
            return Err(LivePttUnavailableReason::SessionInactive);
        }
        if !self.voice_consented {
            return Err(LivePttUnavailableReason::ConsentRequired);
        }
        if self.capture_paused {
            return Err(LivePttUnavailableReason::CapturePaused);
        }
        if !self.system_awake {
            return Err(LivePttUnavailableReason::SystemSleeping);
        }
        if !self.window_focused {
            return Err(LivePttUnavailableReason::WindowUnfocused);
        }
        if !self.device_connected {
            return Err(LivePttUnavailableReason::DeviceUnavailable);
        }
        if !self.local_model_ready {
            return Err(LivePttUnavailableReason::ModelNotInstalled);
        }
        Ok(())
    }

    /// Checks whether an already-recorded utterance is still eligible for
    /// local recognition and final delivery. Maps mid-utterance revocation
    /// or environment loss to the canonical abort reason.
    pub fn verify_continue(self) -> Result<(), LivePttAbortReason> {
        if !self.session_active {
            return Err(LivePttAbortReason::SessionEnded);
        }
        if !self.voice_consented {
            return Err(LivePttAbortReason::PermissionRevoked);
        }
        if self.capture_paused {
            return Err(LivePttAbortReason::CapturePaused);
        }
        if !self.system_awake {
            return Err(LivePttAbortReason::SystemSleep);
        }
        if !self.window_focused {
            return Err(LivePttAbortReason::FocusLost);
        }
        if !self.device_connected {
            return Err(LivePttAbortReason::DeviceDisconnected);
        }
        if !self.local_model_ready {
            return Err(LivePttAbortReason::ModelUnavailable);
        }
        Ok(())
    }
}

/// Reason a push-to-talk attempt cannot open the microphone.
/// Text input and pointer selection remain usable in all cases.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LivePttUnavailableReason {
    SessionInactive,
    ConsentRequired,
    CapturePaused,
    SystemSleeping,
    WindowUnfocused,
    DeviceUnavailable,
    ModelNotInstalled,
    CloudFallbackForbidden,
    Busy,
}

/// Reason an active or in-flight push-to-talk utterance was aborted and discarded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LivePttAbortReason {
    Escape,
    PointerCancel,
    MissingKeyUp,
    FocusLost,
    DeviceDisconnected,
    SystemSleep,
    PermissionRevoked,
    CapturePaused,
    MaxDurationReached,
    SessionEnded,
    ModelUnavailable,
    ViewClosed,
}

/// Distinguishes how a push-to-talk press originated so repeated `keydown`
/// events from holding the same key are ignored without opening a second stream,
/// while a second distinct input source is rejected cleanly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LivePttTrigger {
    PointerButton,
    KeyboardHold { repeat: bool },
}

/// Result of handling a press gesture before or during capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum LivePttPressDecision {
    /// Open the microphone for this newly allocated turn.
    OpenMicrophone {
        session_generation: u64,
        turn_number: u64,
    },
    /// Ignore an OS key-repeat event while the keyboard hold is already active.
    IgnoreKeyRepeat {
        session_generation: u64,
        turn_number: u64,
    },
    /// Refuse to open a stream because a prerequisite is unmet or another utterance is active.
    Reject { reason: LivePttUnavailableReason },
}

/// Display-only partial preview emitted while recognizing speech.
/// Partial previews carry no execution authority and cannot be converted into a handoff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LivePttPartialPreview {
    pub session_generation: u64,
    pub turn_number: u64,
    pub preview_text: String,
}

/// Explicit terminal outcome of a single utterance turn (#14446 handoff contract).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LivePttFinalOutcome {
    /// Non-empty local transcript bound to the active session generation and turn.
    Transcript { text: String },
    /// Empty buffer, ambient noise, or whitespace-only transcript (produces zero commands).
    Silence,
    /// Interrupted or revoked before final publication; buffered audio/results were discarded.
    Cancelled { reason: LivePttAbortReason },
    /// Microphone device open/read/close failed.
    DeviceError,
    /// Local STT recognizer returned an error without falling back to cloud/network.
    RecognitionError,
}

/// Verified terminal handoff for one utterance turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LivePttHandoff {
    pub session_generation: u64,
    pub turn_number: u64,
    pub outcome: LivePttFinalOutcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActivePhase {
    Capturing { keyboard_origin: bool },
    Transcribing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ActiveTurn {
    turn_number: u64,
    phase: ActivePhase,
}

/// Pure turn-sequencing and session-generation state machine for live push-to-talk.
///
/// Guarantees:
/// - Only an active session generation (`> 0`) can allocate utterance turns.
/// - Key-repeat events during an active keyboard hold never open a second stream.
/// - Competing presses while capturing or transcribing are rejected with `Busy`.
/// - Late partial or final results from a stale session generation, cancelled turn,
///   or already-finalized turn are suppressed (`None`).
#[derive(Debug, Clone, Default)]
pub struct LivePttTurnTracker {
    session_generation: u64,
    next_turn: u64,
    active: Option<ActiveTurn>,
}

impl LivePttTurnTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds or advances to a live session generation (`generation > 0`), or
    /// clears session binding when `generation == 0`.
    /// Moving to a different generation resets turn state so late results
    /// from an earlier session can never be accepted.
    pub fn bind_session(&mut self, generation: u64) {
        if self.session_generation != generation {
            self.session_generation = generation;
            self.next_turn = 0;
            self.active = None;
        }
    }

    /// Marks the live guidance session closed (`generation = 0`), invalidating any active turn.
    pub fn clear_session(&mut self) {
        self.bind_session(0);
    }

    pub fn session_generation(&self) -> u64 {
        self.session_generation
    }

    pub fn active_turn(&self) -> Option<u64> {
        self.active.map(|turn| turn.turn_number)
    }

    pub fn is_capturing(&self) -> bool {
        matches!(
            self.active,
            Some(ActiveTurn {
                phase: ActivePhase::Capturing { .. },
                ..
            })
        )
    }

    pub fn is_transcribing(&self) -> bool {
        matches!(
            self.active,
            Some(ActiveTurn {
                phase: ActivePhase::Transcribing,
                ..
            })
        )
    }

    /// Evaluates a press gesture against the current gate and active-turn state.
    pub fn decide_press(
        &mut self,
        gate: LivePttGate,
        trigger: LivePttTrigger,
    ) -> LivePttPressDecision {
        if self.session_generation == 0 {
            return LivePttPressDecision::Reject {
                reason: LivePttUnavailableReason::SessionInactive,
            };
        }
        if let Some(active) = self.active {
            if let (
                ActivePhase::Capturing {
                    keyboard_origin: true,
                },
                LivePttTrigger::KeyboardHold { repeat: true },
            ) = (active.phase, trigger)
            {
                return LivePttPressDecision::IgnoreKeyRepeat {
                    session_generation: self.session_generation,
                    turn_number: active.turn_number,
                };
            }
            return LivePttPressDecision::Reject {
                reason: LivePttUnavailableReason::Busy,
            };
        }
        if let Err(reason) = gate.verify_before_open() {
            return LivePttPressDecision::Reject { reason };
        }
        if matches!(trigger, LivePttTrigger::KeyboardHold { repeat: true }) {
            return LivePttPressDecision::Reject {
                reason: LivePttUnavailableReason::Busy,
            };
        }
        self.next_turn += 1;
        let turn_number = self.next_turn;
        let keyboard_origin = matches!(trigger, LivePttTrigger::KeyboardHold { .. });
        self.active = Some(ActiveTurn {
            turn_number,
            phase: ActivePhase::Capturing { keyboard_origin },
        });
        LivePttPressDecision::OpenMicrophone {
            session_generation: self.session_generation,
            turn_number,
        }
    }

    /// Rolls back an allocated turn if opening the physical capture stream failed,
    /// returning a `DeviceError` handoff for that turn once.
    pub fn fail_open(
        &mut self,
        session_generation: u64,
        turn_number: u64,
    ) -> Option<LivePttHandoff> {
        let active = self.active?;
        if session_generation != self.session_generation || active.turn_number != turn_number {
            return None;
        }
        self.active = None;
        Some(LivePttHandoff {
            session_generation,
            turn_number,
            outcome: LivePttFinalOutcome::DeviceError,
        })
    }

    /// Transitions the active turn from microphone capture to local recognition
    /// once the microphone device has already been closed on release.
    pub fn finish_capture_for_transcription(
        &mut self,
        session_generation: u64,
        turn_number: u64,
        elapsed: Duration,
        gate: LivePttGate,
    ) -> Result<(), LivePttHandoff> {
        let Some(active) = self.active else {
            return Err(LivePttHandoff {
                session_generation,
                turn_number,
                outcome: LivePttFinalOutcome::Cancelled {
                    reason: LivePttAbortReason::SessionEnded,
                },
            });
        };
        if session_generation != self.session_generation
            || active.turn_number != turn_number
            || !matches!(active.phase, ActivePhase::Capturing { .. })
        {
            return Err(LivePttHandoff {
                session_generation,
                turn_number,
                outcome: LivePttFinalOutcome::Cancelled {
                    reason: LivePttAbortReason::SessionEnded,
                },
            });
        }
        if elapsed > MAX_LIVE_PTT_UTTERANCE {
            self.active = None;
            return Err(LivePttHandoff {
                session_generation,
                turn_number,
                outcome: LivePttFinalOutcome::Cancelled {
                    reason: LivePttAbortReason::MaxDurationReached,
                },
            });
        }
        if let Err(reason) = gate.verify_continue() {
            self.active = None;
            return Err(LivePttHandoff {
                session_generation,
                turn_number,
                outcome: LivePttFinalOutcome::Cancelled { reason },
            });
        }
        self.active = Some(ActiveTurn {
            turn_number,
            phase: ActivePhase::Transcribing,
        });
        Ok(())
    }

    /// Aborts any currently capturing or transcribing turn so any reserved or
    /// in-flight recognition output will be dropped.
    pub fn abort_active(&mut self, reason: LivePttAbortReason) -> Option<LivePttHandoff> {
        let active = self.active.take()?;
        let session_generation = self.session_generation;
        if matches!(reason, LivePttAbortReason::SessionEnded) {
            self.bind_session(0);
        }
        Some(LivePttHandoff {
            session_generation,
            turn_number: active.turn_number,
            outcome: LivePttFinalOutcome::Cancelled { reason },
        })
    }

    /// Validates a display-only partial transcript against the live session and active turn.
    pub fn accept_partial(
        &self,
        session_generation: u64,
        turn_number: u64,
        raw_preview: &str,
        gate: LivePttGate,
    ) -> Option<LivePttPartialPreview> {
        let active = self.active?;
        if session_generation != self.session_generation
            || active.turn_number != turn_number
            || gate.verify_continue().is_err()
        {
            return None;
        }
        let trimmed = raw_preview.trim();
        if trimmed.is_empty() {
            return None;
        }
        Some(LivePttPartialPreview {
            session_generation,
            turn_number,
            preview_text: trimmed.to_string(),
        })
    }

    /// Commits at most one terminal outcome for `(session_generation, turn_number)`.
    /// Duplicate deliveries, cancelled turns, and prior-session completions return `None`.
    pub fn complete_turn(
        &mut self,
        session_generation: u64,
        turn_number: u64,
        raw_result: Result<&str, LivePttFinalOutcome>,
        gate: LivePttGate,
    ) -> Option<LivePttHandoff> {
        let active = self.active?;
        if session_generation != self.session_generation
            || active.turn_number != turn_number
            || active.phase != ActivePhase::Transcribing
        {
            return None;
        }
        self.active = None;

        if let Err(reason) = gate.verify_continue() {
            return Some(LivePttHandoff {
                session_generation,
                turn_number,
                outcome: LivePttFinalOutcome::Cancelled { reason },
            });
        }

        let outcome = match raw_result {
            Ok(text) => {
                let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
                if normalized.is_empty() {
                    LivePttFinalOutcome::Silence
                } else {
                    LivePttFinalOutcome::Transcript { text: normalized }
                }
            }
            Err(failure) => failure,
        };

        Some(LivePttHandoff {
            session_generation,
            turn_number,
            outcome,
        })
    }
}

/// Instrumented call counters for the underlying audio capture port (#14446).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LivePttPortMetrics {
    pub open_calls: u64,
    pub read_calls: u64,
    pub close_calls: u64,
    pub cancel_calls: u64,
    pub active_streams: u64,
    pub active_transcriptions: u64,
    pub model_not_installed_rejections: u64,
    pub external_egress_attempts: u64,
    pub persisted_recordings: u64,
}

/// Nearest-rank p50/p95 latency summary (in microseconds) plus explicit failure denominator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LivePttLatencyDistribution {
    pub total_attempts: u64,
    pub completed_samples: u64,
    pub failed_attempts: u64,
    pub p50_us: Option<u64>,
    pub p95_us: Option<u64>,
}

impl LivePttLatencyDistribution {
    /// Computes nearest-rank p50 and p95 latencies in microseconds from recorded samples
    /// alongside the failure count (`total_attempts = completed_samples + failed_attempts`).
    pub fn from_samples(samples_us: &[u64], failed_attempts: u64) -> Self {
        let completed_samples = samples_us.len() as u64;
        let total_attempts = completed_samples + failed_attempts;
        if samples_us.is_empty() {
            return Self {
                total_attempts,
                completed_samples: 0,
                failed_attempts,
                p50_us: None,
                p95_us: None,
            };
        }
        let mut sorted = samples_us.to_vec();
        sorted.sort_unstable();
        let p50_us = Some(nearest_rank_percentile(&sorted, 50));
        let p95_us = Some(nearest_rank_percentile(&sorted, 95));
        Self {
            total_attempts,
            completed_samples,
            failed_attempts,
            p50_us,
            p95_us,
        }
    }
}

fn nearest_rank_percentile(sorted: &[u64], percentile: usize) -> u64 {
    let rank = (sorted.len() * percentile).div_ceil(100);
    sorted[rank - 1]
}

/// Combined instrumentation report covering port counters, release-to-close latency,
/// utterance-end-to-final-transcript latency, and model-not-installed denominator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LivePttTelemetrySnapshot {
    pub port: LivePttPortMetrics,
    pub release_to_device_close: LivePttLatencyDistribution,
    pub utterance_end_to_final_transcript: LivePttLatencyDistribution,
}

#[cfg(test)]
#[path = "live_ptt_tests.rs"]
mod tests;
