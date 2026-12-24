use std::collections::VecDeque;
use std::time::Instant;

use maekon_core::models::tiered_memory::{
    CalibrationEntry, CounterfactualTraceSample, ReplayFeedbackOutcome,
};

/// Default bounded replay window capacity when using `CalibrationBuffer::new`.
pub const DEFAULT_REPLAY_WINDOW_CAPACITY: usize = 512;

/// Hard cap on in-memory replay trace samples to guarantee bounded memory.
pub const MAX_REPLAY_WINDOW_CAPACITY: usize = 2048;

/// In-memory buffer that accumulates `CalibrationEntry` values and signals
/// when a flush is needed — either because the buffer is full or because
/// the flush interval has elapsed.
///
/// Also maintains a bounded sliding window of [`CounterfactualTraceSample`]
/// entries for deterministic on-device counterfactual replay.
pub struct CalibrationBuffer {
    entries: Vec<CalibrationEntry>,
    max_size: usize,
    flush_interval_secs: u64,
    last_flush: Instant,
    replay_window: VecDeque<CounterfactualTraceSample>,
    replay_capacity: usize,
}

impl CalibrationBuffer {
    pub fn new(max_size: usize, flush_interval_secs: u64) -> Self {
        let replay_capacity =
            max_size.clamp(DEFAULT_REPLAY_WINDOW_CAPACITY, MAX_REPLAY_WINDOW_CAPACITY);
        Self::with_replay_capacity(max_size, flush_interval_secs, replay_capacity)
    }

    /// Create a calibration buffer with an explicit bounded replay window capacity.
    pub fn with_replay_capacity(
        max_size: usize,
        flush_interval_secs: u64,
        replay_capacity: usize,
    ) -> Self {
        let bounded_replay = replay_capacity.clamp(1, MAX_REPLAY_WINDOW_CAPACITY);
        Self {
            entries: Vec::with_capacity(max_size),
            max_size,
            flush_interval_secs,
            last_flush: Instant::now(),
            replay_window: VecDeque::with_capacity(bounded_replay),
            replay_capacity: bounded_replay,
        }
    }

    /// Push an entry into the buffer and mirror it into the bounded replay window.
    /// Returns `Some(batch)` when a flush is needed (capacity reached or
    /// interval elapsed), `None` otherwise.
    pub fn push(&mut self, entry: CalibrationEntry) -> Option<Vec<CalibrationEntry>> {
        self.record_replay_sample(CounterfactualTraceSample::from_entry(entry.clone()));
        self.push_entry_only(entry)
    }

    /// Push a replay-enriched sample into both the flush queue and bounded replay window.
    pub fn push_trace_sample(
        &mut self,
        sample: CounterfactualTraceSample,
    ) -> Option<Vec<CalibrationEntry>> {
        let entry = sample.entry.clone();
        self.record_replay_sample(sample);
        self.push_entry_only(entry)
    }

    /// Annotate the most recent replay sample with observed feedback and focus state.
    pub fn annotate_latest_replay_sample(
        &mut self,
        feedback: Option<ReplayFeedbackOutcome>,
        focus_intensity: f32,
        is_deep_focus: bool,
        high_value_transition: bool,
    ) -> bool {
        let Some(latest) = self.replay_window.back_mut() else {
            return false;
        };
        if let Some(outcome) = feedback {
            latest.feedback = Some(outcome);
        }
        latest.focus_intensity = focus_intensity.clamp(0.0, 1.0);
        latest.is_deep_focus = is_deep_focus;
        latest.high_value_transition = high_value_transition;
        true
    }

    /// Snapshot the bounded in-memory replay trace in chronological order.
    pub fn replay_snapshot(&self) -> Vec<CounterfactualTraceSample> {
        self.replay_window.iter().cloned().collect()
    }

    /// Number of samples currently retained in the bounded replay window.
    pub fn replay_len(&self) -> usize {
        self.replay_window.len()
    }

    /// Configured maximum capacity of the replay window.
    pub fn replay_capacity(&self) -> usize {
        self.replay_capacity
    }

    /// Clear retained replay samples without altering pending flush entries.
    pub fn clear_replay_window(&mut self) {
        self.replay_window.clear();
    }

    /// Drain all buffered entries regardless of thresholds.
    pub fn force_flush(&mut self) -> Vec<CalibrationEntry> {
        self.last_flush = Instant::now();
        std::mem::take(&mut self.entries)
    }

    /// Number of entries currently buffered.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the buffer is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn record_replay_sample(&mut self, sample: CounterfactualTraceSample) {
        if self.replay_window.len() >= self.replay_capacity {
            self.replay_window.pop_front();
        }
        self.replay_window.push_back(sample);
    }

    fn push_entry_only(&mut self, entry: CalibrationEntry) -> Option<Vec<CalibrationEntry>> {
        self.entries.push(entry);

        let capacity_full = self.entries.len() >= self.max_size;
        let interval_elapsed = self.last_flush.elapsed().as_secs() >= self.flush_interval_secs;

        if capacity_full || interval_elapsed {
            Some(self.force_flush())
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use maekon_core::models::work_session::AppCategory;

    fn make_entry() -> CalibrationEntry {
        CalibrationEntry {
            timestamp: Utc::now(),
            event_type: "APP_SWITCH_NEW".to_string(),
            app_name: "VSCode".to_string(),
            app_category: AppCategory::Development,
            event_importance: 0.5,
            density_signal: 0.3,
            importance_signal: 0.4,
            context_signal: 0.2,
            buffer_signal: 0.1,
            trigger_score: 0.6,
            trigger_action: None,
            active_regime_id: None,
            params_version_id: "v1".to_string(),
            params_json: String::new(),
            is_noise: false,
        }
    }

    #[test]
    fn flush_on_capacity() {
        let mut buf = CalibrationBuffer::new(3, 9999);

        assert!(buf.push(make_entry()).is_none());
        assert!(buf.push(make_entry()).is_none());
        let batch = buf.push(make_entry());
        assert!(batch.is_some());
        assert_eq!(batch.unwrap().len(), 3);
        assert!(buf.is_empty());
    }

    #[test]
    fn flush_on_interval() {
        let mut buf = CalibrationBuffer::new(9999, 0); // 0-second interval → immediate flush

        let batch = buf.push(make_entry());
        assert!(batch.is_some());
        assert_eq!(batch.unwrap().len(), 1);
    }

    #[test]
    fn force_flush_empty() {
        let mut buf = CalibrationBuffer::new(10, 60);
        let batch = buf.force_flush();
        assert!(batch.is_empty());
    }

    #[test]
    fn force_flush_partial() {
        let mut buf = CalibrationBuffer::new(10, 60);
        buf.push(make_entry()); // won't trigger auto-flush
        buf.push(make_entry());
        assert_eq!(buf.len(), 2);

        let batch = buf.force_flush();
        assert_eq!(batch.len(), 2);
        assert!(buf.is_empty());
    }

    #[test]
    fn empty_state() {
        let buf = CalibrationBuffer::new(10, 60);
        assert!(buf.is_empty());
        assert_eq!(buf.len(), 0);
        assert_eq!(buf.replay_len(), 0);
    }

    #[test]
    fn replay_window_stays_bounded_and_preserves_annotations() {
        let mut buf = CalibrationBuffer::with_replay_capacity(10, 9999, 3);
        assert_eq!(buf.replay_capacity(), 3);

        for i in 0..5 {
            let mut entry = make_entry();
            entry.trigger_score = (i as f32) * 0.1;
            buf.push(entry);
            assert!(buf.annotate_latest_replay_sample(
                Some(ReplayFeedbackOutcome::Rejected),
                0.85,
                true,
                false,
            ));
        }

        assert_eq!(buf.replay_len(), 3);
        let snap = buf.replay_snapshot();
        assert_eq!(snap.len(), 3);
        assert!((snap[0].entry.trigger_score - 0.2).abs() < 1e-5);
        assert!((snap[2].entry.trigger_score - 0.4).abs() < 1e-5);
        assert!(snap[2].is_deep_focus);
        assert_eq!(snap[2].feedback, Some(ReplayFeedbackOutcome::Rejected));

        buf.clear_replay_window();
        assert_eq!(buf.replay_len(), 0);
        assert!(buf.replay_snapshot().is_empty());
        // Clearing replay window must preserve pending flush entries.
        assert_eq!(buf.len(), 5);
    }

    #[test]
    fn push_trace_sample_and_empty_annotation_behavior() {
        let mut buf = CalibrationBuffer::with_replay_capacity(2, 9999, 4);
        assert!(!buf.annotate_latest_replay_sample(None, 0.5, false, false));

        let s1 = CounterfactualTraceSample::from_entry(make_entry())
            .with_feedback(ReplayFeedbackOutcome::Accepted)
            .with_focus(0.3, false)
            .with_high_value_transition(true);
        assert!(buf.push_trace_sample(s1).is_none());
        assert_eq!(buf.replay_len(), 1);

        let s2 = CounterfactualTraceSample::from_entry(make_entry())
            .with_feedback(ReplayFeedbackOutcome::Deferred)
            .with_focus(0.8, true);
        let batch = buf.push_trace_sample(s2).unwrap();
        assert_eq!(batch.len(), 2);
        assert!(buf.is_empty());
        assert_eq!(buf.replay_len(), 2);
        let snap = buf.replay_snapshot();
        assert_eq!(snap[0].feedback, Some(ReplayFeedbackOutcome::Accepted));
        assert!(snap[0].high_value_transition);
        assert_eq!(snap[1].feedback, Some(ReplayFeedbackOutcome::Deferred));
        assert!(snap[1].is_deep_focus);
    }
}
