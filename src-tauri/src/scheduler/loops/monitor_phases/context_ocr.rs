//! Event OCR uses the original ring acquisition, independent of storage importance.
use maekon_core::models::ocr_context::{
    ChangeBasisPoints, OcrCompletion, OcrContextState, OcrError, OcrObservation, OcrOutcome,
    OcrPolicy, OcrReadiness, OcrSampleStamp, OcrScope,
};
use maekon_core::ports::vision::{CaptureAccess, CapturePermit, ContextOcrSample};
use std::time::{Duration, Instant};

/// At most one unpolled reader. Its pixels, capture time and authority travel together.
struct PendingRead {
    sample: ContextOcrSample,
    stamp: OcrSampleStamp,
    origin: CapturePermit,
    analysis_allowed: Box<dyn Fn() -> bool + Send>,
}

pub(in crate::scheduler::loops) struct ContextOcr {
    start: Instant,
    state: OcrContextState,
    previous: Option<(Vec<u64>, CapturePermit)>,
    pending: Option<PendingRead>,
    scope: u64,
}

impl ContextOcr {
    pub(in crate::scheduler::loops) fn new() -> Self {
        let mut state = OcrContextState::new(OcrPolicy::event_context());
        let _ = state.reset(0, true);
        Self {
            start: Instant::now(),
            state,
            previous: None,
            pending: None,
            scope: 0,
        }
    }

    fn millis(&self, instant: Instant) -> u64 {
        instant
            .saturating_duration_since(self.start)
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX)
    }

    pub(in crate::scheduler::loops) fn discard(&mut self) {
        self.pending = None;
        self.previous = None;
        // Preserve the charge for a failed or abandoned attempt across disable/re-enable.
        let _ = self.state.reset(self.millis(Instant::now()), true);
    }

    /// Register the sample and tell whether the text read so far is out of date.
    fn observe(
        &mut self,
        at: u64,
        signature: Vec<u64>,
        permit: &CapturePermit,
    ) -> Option<(OcrSampleStamp, bool)> {
        let display = permit.display_id()?;
        let prior = self.previous.take();
        let same_scope = prior.as_ref().is_some_and(|(old, origin)| {
            origin.display_id() == Some(display)
                && old.len() == signature.len()
                && origin.check(CaptureAccess::CurrentScene).is_ok()
                && origin.check(CaptureAccess::Ocr).is_ok()
        });
        let change = if let Some((old, _)) = prior.filter(|_| same_scope) {
            old.iter().zip(&signature).filter(|(a, b)| a != b).count()
        } else {
            self.scope = self.scope.checked_add(1)?;
            0
        };
        let fraction = change.saturating_mul(10_000).checked_div(signature.len())?;
        let scope = OcrScope {
            scene_epoch: self.scope,
            monitor_epoch: u64::from(display),
            authority_epoch: self.scope,
        };
        let sample = self
            .state
            .observe(
                at,
                Some(scope),
                OcrObservation::Known {
                    change: ChangeBasisPoints::new(fraction.try_into().ok()?).ok()?,
                    // One changed physical tile can contain the only changed cell in a large table.
                    roi_changed: change > 0,
                },
            )
            .ok()?;
        self.previous = Some((signature, permit.clone()));
        // A new scope and a changed tile both leave the state asking for a refresh.
        let readiness = self.state.assessment(at).ok()?.readiness;
        Some((sample, !matches!(readiness, OcrReadiness::Current)))
    }

    pub(in crate::scheduler::loops) async fn refresh(
        &mut self,
        sample: ContextOcrSample,
        origin: &CapturePermit,
        invalidate: impl FnOnce(),
        analysis_allowed: impl Fn() -> bool + Send + 'static,
    ) -> Option<String> {
        self.refresh_with_clock(sample, origin, invalidate, analysis_allowed, Instant::now)
            .await
    }

    async fn refresh_with_clock(
        &mut self,
        mut sample: ContextOcrSample,
        origin: &CapturePermit,
        invalidate: impl FnOnce(),
        analysis_allowed: impl Fn() -> bool + Send + 'static,
        clock: impl Fn() -> Instant,
    ) -> Option<String> {
        // Even a rejected new acquisition must supersede the earlier pixels.
        self.pending = None;
        if origin.check(CaptureAccess::Ocr).is_err() {
            invalidate();
            self.discard();
            return None;
        }
        let sampled_at = self.millis(sample.sampled_at);
        let signature = std::mem::take(&mut sample.signature);
        let Some((stamp, obsolete)) = self.observe(sampled_at, signature, origin) else {
            invalidate();
            self.discard();
            return None;
        };
        if obsolete {
            invalidate();
        }
        self.pending = Some(PendingRead {
            sample,
            stamp,
            origin: origin.clone(),
            analysis_allowed: Box::new(analysis_allowed),
        });
        self.resume_with_clock(clock).await.map(|(_, _, text)| text)
    }

    /// Retry on a normal tick without a new preview. Never sleep or acquire pixels here.
    pub(in crate::scheduler::loops) async fn resume(
        &mut self,
    ) -> Option<(Instant, CapturePermit, String)> {
        self.resume_with_clock(Instant::now).await
    }

    async fn resume_with_clock(
        &mut self,
        clock: impl Fn() -> Instant,
    ) -> Option<(Instant, CapturePermit, String)> {
        let pending = self.pending.take()?;
        let allowed = |origin: &CapturePermit, analysis: &dyn Fn() -> bool| {
            analysis()
                && origin.check(CaptureAccess::Retain).is_ok()
                && origin.check(CaptureAccess::CurrentScene).is_ok()
                && origin.check(CaptureAccess::Ocr).is_ok()
        };
        if !allowed(&pending.origin, &pending.analysis_allowed) {
            self.discard();
            return None;
        }
        let request = match self.state.reserve(self.millis(clock()), pending.stamp) {
            Ok(request) => request,
            Err(OcrError::Throttled { .. }) => {
                self.pending = Some(pending);
                return None;
            }
            Err(_) => return None,
        };
        let PendingRead {
            sample,
            origin,
            analysis_allowed,
            ..
        } = pending;
        let result = tokio::time::timeout(Duration::from_secs(4), sample.reader).await;
        let text = result.ok().and_then(Result::ok).flatten();
        let outcome = match &text {
            Some(t) if !t.trim().is_empty() => OcrOutcome::NonEmptySuccess,
            Some(_) => OcrOutcome::Empty,
            None => OcrOutcome::Failed,
        };
        if !allowed(&origin, &analysis_allowed) {
            self.discard();
            return None;
        }
        match self.state.complete(self.millis(clock()), request, outcome) {
            Ok(OcrCompletion::Accepted(_)) => Some((sample.sampled_at, origin, text?)),
            _ => None,
        }
    }
}

#[cfg(test)]
#[path = "context_ocr_tests.rs"]
mod tests;
