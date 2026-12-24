//! Thread-safe execution gate coordinating Korean live corrections, immediate Escape/Stop
//! cancellation, and late-response permutation rejection before GUI proposal/write dispatch
//! (#14448, MK-LIVE-03.2).

use std::sync::{Mutex, MutexGuard};

use maekon_core::models::audio::live_correction::{
    LiveCorrectionMetrics, LiveCorrectionStateMachine, LiveExecutionStage, LiveInputOrigin,
    LiveSelectionContext, LiveUtteranceIntent, ReviewedQuoteBaseline, SyntheticReplayRow,
};
use maekon_core::models::audio::live_ptt::{LivePttHandoff, LivePttPartialPreview};

pub struct LiveCorrectionExecutionGuard {
    inner: Mutex<LiveCorrectionStateMachine>,
}

impl LiveCorrectionExecutionGuard {
    pub fn new(session_generation: u64, baseline: ReviewedQuoteBaseline) -> Self {
        Self {
            inner: Mutex::new(LiveCorrectionStateMachine::new(
                session_generation,
                baseline,
            )),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, LiveCorrectionStateMachine> {
        match self.inner.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        }
    }

    pub fn begin_utterance_or_edit(
        &self,
        utterance_id: &str,
        is_voice_press: bool,
        started_us: u64,
        held_us: u64,
    ) -> u64 {
        self.lock_state()
            .begin_utterance_or_edit(utterance_id, is_voice_press, started_us, held_us)
    }

    pub fn observe_partial_preview(
        &self,
        utterance_id: &str,
        preview: &LivePttPartialPreview,
    ) -> bool {
        self.lock_state()
            .observe_partial_preview(utterance_id, preview)
    }

    pub fn trigger_immediate_stop(
        &self,
        utterance_id: &str,
        origin: LiveInputOrigin,
        recognized_us: u64,
        cancel_delivered_us: u64,
    ) {
        self.lock_state().trigger_immediate_stop(
            utterance_id,
            origin,
            recognized_us,
            cancel_delivered_us,
        );
    }

    pub fn submit_keyboard_text(
        &self,
        utterance_id: &str,
        turn_number: u64,
        text: &str,
        selection: &LiveSelectionContext,
        stop_cancel_latency_us: Option<u64>,
    ) -> Option<LiveUtteranceIntent> {
        self.lock_state().apply_keyboard_text(
            utterance_id,
            turn_number,
            text,
            selection,
            stop_cancel_latency_us,
        )
    }

    pub fn submit_ptt_handoff(
        &self,
        utterance_id: &str,
        handoff: &LivePttHandoff,
        selection: &LiveSelectionContext,
        stop_cancel_latency_us: Option<u64>,
    ) -> Option<LiveUtteranceIntent> {
        self.lock_state().apply_ptt_handoff(
            utterance_id,
            handoff,
            selection,
            stop_cancel_latency_us,
        )
    }

    pub fn receive_async_candidate(
        &self,
        utterance_id: &str,
        session_generation: u64,
        turn_number: u64,
        target_id: &str,
    ) -> bool {
        self.lock_state().receive_late_proposal_candidate(
            utterance_id,
            session_generation,
            turn_number,
            target_id,
        )
    }

    pub fn approve_by_explicit_button(
        &self,
        utterance_id: &str,
        expected_turn: u64,
        expected_revision: u64,
    ) -> bool {
        self.lock_state().approve_current_proposal_by_button(
            utterance_id,
            expected_turn,
            expected_revision,
        )
    }

    pub fn dispatch_approved_write(
        &self,
        utterance_id: &str,
        expected_turn: u64,
        expected_revision: u64,
        reply_lost: bool,
    ) -> bool {
        self.lock_state().execute_approved_write(
            utterance_id,
            expected_turn,
            expected_revision,
            reply_lost,
        )
    }

    pub fn set_read_consent_granted(&self, granted: bool) {
        self.lock_state().set_read_consent_granted(granted);
    }

    pub fn can_observe_post_write_target(&self, utterance_id: &str) -> bool {
        self.lock_state()
            .can_observe_post_write_target(utterance_id)
    }

    pub fn voice_stop_available(&self) -> bool {
        self.lock_state().voice_stop_available()
    }

    pub fn current_stage(&self) -> LiveExecutionStage {
        self.lock_state().stage().clone()
    }

    pub fn metrics(&self) -> LiveCorrectionMetrics {
        self.lock_state().metrics()
    }

    pub fn replay_table(&self) -> Vec<SyntheticReplayRow> {
        self.lock_state().replay_table().to_vec()
    }
}

#[cfg(test)]
#[path = "live_correction_guard_tests.rs"]
mod tests;
