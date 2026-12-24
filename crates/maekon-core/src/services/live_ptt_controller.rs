//! Local push-to-talk utterance controller for active live guidance (#14446, MK-LIVE-03.1).
//!
//! Enforces:
//! - Microphone opens only while held under active session + explicit voice consent + local STT.
//! - Release closes the capture stream FIRST before re-checking gates or invoking local STT.
//! - Escape, pointer cancel, missing key-up, focus loss, device disconnect, system sleep,
//!   consent revocation, 15s ceiling, and view teardown close capture immediately and discard
//!   buffered audio and any in-flight recognition result without auto-resume.
//! - Cloud/fallback STT providers are rejected with zero microphone opens and zero network egress;
//!   missing local models never trigger background downloads.
//! - Zero audio files and zero transcript rows are persisted.

use std::sync::Arc;
use std::time::Instant;

use parking_lot::Mutex;

use crate::models::audio::live_ptt::{
    is_strictly_local_stt_provider, LivePttAbortReason, LivePttFinalOutcome, LivePttGate,
    LivePttHandoff, LivePttLatencyDistribution, LivePttPartialPreview, LivePttPortMetrics,
    LivePttPressDecision, LivePttTelemetrySnapshot, LivePttTrigger, LivePttTurnTracker,
    LivePttUnavailableReason, MAX_LIVE_PTT_UTTERANCE,
};
use crate::ports::audio_capture::AudioCapturePort;
use crate::ports::stt_provider::SttProvider;

#[derive(Default)]
struct ControllerState {
    tracker: LivePttTurnTracker,
    capture_started_at: Option<Instant>,
    port_metrics: LivePttPortMetrics,
    release_close_samples_us: Vec<u64>,
    release_close_failures: u64,
    utterance_final_samples_us: Vec<u64>,
    utterance_final_failures: u64,
}

struct ActiveTranscriptionGuard<'a> {
    state: &'a Mutex<ControllerState>,
}

impl Drop for ActiveTranscriptionGuard<'_> {
    fn drop(&mut self) {
        let mut guard = self.state.lock();
        guard.port_metrics.active_transcriptions -= 1;
    }
}

/// Runtime controller coordinating push-to-talk capture, immediate device release,
/// local-only transcription, and port/latency telemetry for one guidance surface.
pub struct LivePttController {
    capture: Arc<dyn AudioCapturePort>,
    stt: Option<Arc<dyn SttProvider>>,
    state: Mutex<ControllerState>,
    #[cfg(test)]
    omit_close_on_release_for_test: std::sync::atomic::AtomicBool,
}

impl LivePttController {
    pub fn new(capture: Arc<dyn AudioCapturePort>, stt: Option<Arc<dyn SttProvider>>) -> Self {
        Self {
            capture,
            stt,
            state: Mutex::new(ControllerState::default()),
            #[cfg(test)]
            omit_close_on_release_for_test: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Binds or switches the controller to a live guidance session generation.
    /// Switching away from an active capture closes and wipes the device stream first.
    pub fn bind_session(&self, generation: u64) {
        let should_cancel_stream = {
            let guard = self.state.lock();
            guard.tracker.session_generation() != generation && guard.tracker.is_capturing()
        };
        if should_cancel_stream {
            let _ = self.capture.cancel_capture();
        }
        let mut guard = self.state.lock();
        if guard.tracker.session_generation() != generation {
            if guard.tracker.is_capturing() {
                guard.capture_started_at = None;
                guard.port_metrics.active_streams -= 1;
                guard.port_metrics.cancel_calls += 1;
                guard.port_metrics.close_calls += 1;
            }
            guard.tracker.bind_session(generation);
        }
    }

    /// Tears down the guidance voice surface when the view closes.
    /// Closes any open microphone stream immediately and invalidates any in-flight
    /// transcription turn so reopening the view starts with zero leaked streams.
    pub fn teardown_view(&self) -> Option<LivePttHandoff> {
        let handoff = self.abort(LivePttAbortReason::ViewClosed);
        {
            let mut guard = self.state.lock();
            guard.tracker.clear_session();
        }
        handoff
    }

    /// Evaluates a press gesture at the current monotonic instant.
    pub fn press(&self, gate: LivePttGate, trigger: LivePttTrigger) -> LivePttPressDecision {
        self.press_at(gate, trigger, Instant::now())
    }

    /// Evaluates a press gesture at an explicit monotonic `now` instant.
    pub fn press_at(
        &self,
        mut gate: LivePttGate,
        trigger: LivePttTrigger,
        now: Instant,
    ) -> LivePttPressDecision {
        match self.stt.as_ref() {
            Some(provider) if !is_strictly_local_stt_provider(provider.provider_name()) => {
                return LivePttPressDecision::Reject {
                    reason: LivePttUnavailableReason::CloudFallbackForbidden,
                };
            }
            Some(_) => {}
            None => {
                gate.local_model_ready = false;
            }
        }

        let decision = {
            let mut guard = self.state.lock();
            let decision = guard.tracker.decide_press(gate, trigger);
            if matches!(
                decision,
                LivePttPressDecision::Reject {
                    reason: LivePttUnavailableReason::ModelNotInstalled
                }
            ) {
                guard.port_metrics.model_not_installed_rejections += 1;
            }
            decision
        };

        let LivePttPressDecision::OpenMicrophone {
            session_generation,
            turn_number,
        } = decision
        else {
            return decision;
        };

        {
            let mut guard = self.state.lock();
            guard.port_metrics.open_calls += 1;
        }

        if self.capture.start().is_err() {
            let _ = self
                .state
                .lock()
                .tracker
                .fail_open(session_generation, turn_number);
            return LivePttPressDecision::Reject {
                reason: LivePttUnavailableReason::DeviceUnavailable,
            };
        }

        {
            let mut guard = self.state.lock();
            guard.capture_started_at = Some(now);
            guard.port_metrics.active_streams += 1;
        }
        decision
    }

    /// Checks whether an active capture has reached [`MAX_LIVE_PTT_UTTERANCE`] (15s)
    /// at `now`, aborting and closing the microphone without auto-resume when reached.
    pub fn enforce_max_duration(&self, now: Instant) -> Option<LivePttHandoff> {
        let expired = {
            let guard = self.state.lock();
            guard.tracker.is_capturing()
                && guard.capture_started_at.is_some_and(|started| {
                    now.saturating_duration_since(started) >= MAX_LIVE_PTT_UTTERANCE
                })
        };
        if expired {
            self.abort(LivePttAbortReason::MaxDurationReached)
        } else {
            None
        }
    }

    /// Immediately aborts an active capture or in-flight recognition turn,
    /// closing the microphone first if open and discarding incomplete speech.
    pub fn abort(&self, reason: LivePttAbortReason) -> Option<LivePttHandoff> {
        let should_close_device = {
            let guard = self.state.lock();
            guard.tracker.is_capturing()
        };
        if should_close_device {
            let _ = self.capture.cancel_capture();
        }
        let mut guard = self.state.lock();
        if guard.tracker.is_capturing() {
            guard.capture_started_at = None;
            guard.port_metrics.active_streams -= 1;
            guard.port_metrics.close_calls += 1;
        }
        let handoff = guard.tracker.abort_active(reason);
        if handoff.is_some() {
            guard.port_metrics.cancel_calls += 1;
        }
        handoff
    }

    /// Validates a display-only partial transcript preview for the active turn.
    pub fn preview_partial(
        &self,
        session_generation: u64,
        turn_number: u64,
        raw_preview: &str,
        gate: LivePttGate,
    ) -> Option<LivePttPartialPreview> {
        let guard = self.state.lock();
        guard
            .tracker
            .accept_partial(session_generation, turn_number, raw_preview, gate)
    }

    /// Releases the microphone button/key at `Instant::now()`, closing the device
    /// first and running local-only recognition on the completed utterance.
    pub async fn release_and_transcribe(
        &self,
        session_generation: u64,
        turn_number: u64,
        live_gate: impl Fn() -> LivePttGate,
    ) -> Option<LivePttHandoff> {
        self.release_and_transcribe_at(session_generation, turn_number, Instant::now(), live_gate)
            .await
    }

    /// Releases the microphone at an explicit `released_at` instant.
    pub async fn release_and_transcribe_at(
        &self,
        session_generation: u64,
        turn_number: u64,
        released_at: Instant,
        live_gate: impl Fn() -> LivePttGate,
    ) -> Option<LivePttHandoff> {
        let started_at = {
            let guard = self.state.lock();
            if guard.tracker.session_generation() != session_generation
                || guard.tracker.active_turn() != Some(turn_number)
                || !guard.tracker.is_capturing()
            {
                return None;
            }
            guard.capture_started_at.unwrap_or(released_at)
        };

        // (1) Close the physical microphone stream FIRST before gate checks or STT.
        let close_timer = Instant::now();
        #[cfg(test)]
        let omit_close = self
            .omit_close_on_release_for_test
            .load(std::sync::atomic::Ordering::SeqCst);
        #[cfg(not(test))]
        let omit_close = false;

        let stop_result = if omit_close {
            Ok(crate::models::audio::AudioBuffer::new(Vec::new()))
        } else {
            self.capture.stop()
        };
        let close_elapsed_us = close_timer.elapsed().as_micros() as u64;
        let utterance_end_timer = Instant::now();

        let mut buffer = match stop_result {
            Ok(buf) => {
                if !omit_close {
                    let mut guard = self.state.lock();
                    guard.capture_started_at = None;
                    guard.port_metrics.active_streams -= 1;
                    guard.port_metrics.close_calls += 1;
                    guard.port_metrics.read_calls += 1;
                    guard.release_close_samples_us.push(close_elapsed_us);
                }
                buf
            }
            Err(_) => {
                let mut guard = self.state.lock();
                guard.capture_started_at = None;
                guard.port_metrics.active_streams -= 1;
                guard.port_metrics.close_calls += 1;
                guard.release_close_failures += 1;
                guard.utterance_final_failures += 1;
                return guard.tracker.fail_open(session_generation, turn_number);
            }
        };

        // (2) Re-check 15s ceiling and live consent/focus/device gate after closing capture.
        let capture_elapsed = released_at.saturating_duration_since(started_at);
        let transition = self.state.lock().tracker.finish_capture_for_transcription(
            session_generation,
            turn_number,
            capture_elapsed,
            live_gate(),
        );
        if let Err(cancelled) = transition {
            buffer.samples.fill(0.0);
            std::hint::black_box(buffer.samples.as_mut_slice());
            buffer.samples.clear();
            return Some(cancelled);
        }

        // (3) Empty capture produces Silence without invoking STT or network.
        if buffer.is_empty() {
            let final_us = utterance_end_timer.elapsed().as_micros() as u64;
            let handoff = {
                let mut guard = self.state.lock();
                let handoff = guard.tracker.complete_turn(
                    session_generation,
                    turn_number,
                    Ok(""),
                    live_gate(),
                );
                if handoff.is_some() {
                    guard.utterance_final_samples_us.push(final_us);
                }
                handoff
            };
            return handoff;
        }

        // (4) Verify strictly local STT provider (no cloud fallback, no auto-download).
        let Some(provider) = self
            .stt
            .as_ref()
            .filter(|p| is_strictly_local_stt_provider(p.provider_name()))
            .cloned()
        else {
            buffer.samples.fill(0.0);
            std::hint::black_box(buffer.samples.as_mut_slice());
            buffer.samples.clear();
            let mut guard = self.state.lock();
            guard.utterance_final_failures += 1;
            return guard.tracker.complete_turn(
                session_generation,
                turn_number,
                Err(LivePttFinalOutcome::Cancelled {
                    reason: LivePttAbortReason::ModelUnavailable,
                }),
                live_gate(),
            );
        };

        {
            let mut guard = self.state.lock();
            guard.port_metrics.active_transcriptions += 1;
        }
        let _inflight = ActiveTranscriptionGuard { state: &self.state };

        let stt_result = provider.transcribe(buffer).await;
        let final_us = utterance_end_timer.elapsed().as_micros() as u64;

        let mut guard = self.state.lock();
        match stt_result {
            Ok(transcription) => {
                let handoff = guard.tracker.complete_turn(
                    session_generation,
                    turn_number,
                    Ok(&transcription.text),
                    live_gate(),
                );
                if handoff.is_some() {
                    guard.utterance_final_samples_us.push(final_us);
                }
                handoff
            }
            Err(_) => {
                let handoff = guard.tracker.complete_turn(
                    session_generation,
                    turn_number,
                    Err(LivePttFinalOutcome::RecognitionError),
                    live_gate(),
                );
                if handoff.is_some() {
                    guard.utterance_final_failures += 1;
                }
                handoff
            }
        }
    }

    /// Returns a snapshot of port call counters and p50/p95 latency distributions.
    pub fn telemetry(&self) -> LivePttTelemetrySnapshot {
        let guard = self.state.lock();
        LivePttTelemetrySnapshot {
            port: guard.port_metrics,
            release_to_device_close: LivePttLatencyDistribution::from_samples(
                &guard.release_close_samples_us,
                guard.release_close_failures,
            ),
            utterance_end_to_final_transcript: LivePttLatencyDistribution::from_samples(
                &guard.utterance_final_samples_us,
                guard.utterance_final_failures,
            ),
        }
    }
}

#[cfg(test)]
#[path = "live_ptt_controller_tests.rs"]
mod tests;
