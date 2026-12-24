//! A source exists only for the matching native review that created it.
use super::{
    live::Sessions, Attempts, CheckedWorkbooks, Mutex, ReviewAccess, ReviewFailure, ReviewResponse,
    Uuid,
};
use maekon_core::models::{
    gui::price_cell::{Month, Wanted},
    live_session::MAX_LIFETIME,
    purchase_quote_review::UnitPriceSource,
};
use std::{
    sync::{Arc, Weak},
    time::Duration,
};
use tokio::time::Instant;

pub(super) const GUIDANCE_MS: u64 = MAX_LIFETIME.as_millis() as u64;

pub(super) enum PriceCheck {
    Choose(u32),
    Recheck(Uuid),
}

struct Selection {
    id: Uuid,
    row: u32,
    evidence: UnitPriceSource,
}

pub(super) struct Guidance {
    attempt_id: Uuid,
    sessions: Sessions,
    files: Arc<CheckedWorkbooks>,
    selection: Option<Selection>,
    checking: bool,
    expires: Instant,
    timer: tokio::task::JoinHandle<()>,
}

impl Guidance {
    pub(super) fn new(
        id: Uuid,
        files: CheckedWorkbooks,
        owner: Weak<Mutex<Attempts>>,
        sessions: Sessions,
    ) -> Self {
        let expires = Instant::now() + Duration::from_millis(GUIDANCE_MS);
        // Retain neither the picker paths nor a strong reference to the command state.
        let timer = tokio::spawn(async move {
            tokio::time::sleep_until(expires).await;
            if let Some(owner) = owner.upgrade() {
                if let Ok(mut state) = owner.lock() {
                    state.expire(id, expires);
                }
            }
        });
        Self {
            attempt_id: id,
            sessions,
            files: Arc::new(files),
            selection: None,
            checking: false,
            expires,
            timer,
        }
    }

    /// A finished check, or one for replaced files, must not publish.
    fn is_checking(&self, files: &Arc<CheckedWorkbooks>) -> bool {
        self.checking && Arc::ptr_eq(&self.files, files)
    }
}

impl Drop for Guidance {
    fn drop(&mut self) {
        self.timer.abort();
        if let Some(selected) = &self.selection {
            self.sessions.revoke_source(self.attempt_id, selected.id);
        }
    }
}

impl Attempts {
    fn expire(&mut self, id: Uuid, now: Instant) {
        if self.active == Some(id) && self.guidance.as_ref().is_some_and(|g| now >= g.expires) {
            self.cancel(id);
        }
    }

    fn guidance_for(&mut self, id: Uuid) -> Option<&mut Guidance> {
        self.expire(id, Instant::now());
        if self.active != Some(id) {
            return None;
        }
        self.guidance.as_mut()
    }

    fn selected(&mut self, id: Uuid, source: Uuid) -> Option<&Selection> {
        let selection = self.guidance_for(id)?.selection.as_ref();
        selection.filter(|s| s.id == source)
    }

    fn begin_check(&mut self, id: Uuid, check: PriceCheck) -> Option<(u32, Arc<CheckedWorkbooks>)> {
        let guidance = self.guidance_for(id)?;
        if guidance.checking {
            return None;
        }
        let row = match (&guidance.selection, check) {
            (None, PriceCheck::Choose(row)) => row,
            (Some(s), PriceCheck::Recheck(source)) if source == s.id => s.row,
            _ => return None,
        };
        guidance.checking = true;
        Some((row, Arc::clone(&guidance.files)))
    }

    fn finish_check(
        &mut self,
        id: Uuid,
        files: &Arc<CheckedWorkbooks>,
        row: u32,
        result: Result<UnitPriceSource, ReviewFailure>,
    ) -> ReviewResponse {
        let Some(guidance) = self.guidance_for(id).filter(|g| g.is_checking(files)) else {
            return ReviewResponse::Superseded;
        };
        guidance.checking = false;
        let evidence = match result {
            Err(reason) => {
                self.cancel(id);
                return ReviewResponse::Unverified { reason };
            }
            Ok(evidence) => evidence,
        };
        if guidance
            .selection
            .as_ref()
            .is_some_and(|s| s.row != row || s.evidence != evidence)
        {
            self.cancel(id);
            return ReviewResponse::Unverified {
                reason: ReviewFailure::SavedCopyChanged,
            };
        }
        let selected = guidance.selection.get_or_insert_with(|| Selection {
            id: Uuid::new_v4(),
            row,
            evidence,
        });
        ReviewResponse::PriceReady {
            source_id: selected.id,
            row_index: selected.row,
        }
    }
}

impl ReviewAccess {
    /// The closure runs under the review lock. It must be short and must not re-enter it.
    pub(super) fn with_current_source<T>(
        &self,
        attempt_id: Uuid,
        source_id: Uuid,
        f: impl FnOnce(Duration) -> T,
    ) -> Option<T> {
        let mut state = self.attempts.lock().ok()?;
        let guidance = state.guidance_for(attempt_id)?;
        if guidance.selection.as_ref()?.id != source_id {
            return None;
        }
        let remaining = guidance.expires.checked_duration_since(Instant::now())?;
        (!remaining.is_zero()).then(|| f(remaining))
    }

    pub(super) fn forget_source(&self, attempt_id: Uuid, source_id: Uuid) {
        if let Ok(mut state) = self.attempts.lock() {
            if state.selected(attempt_id, source_id).is_some() {
                state.cancel(attempt_id);
            }
        }
    }

    /// What to look for in another application, and the price to compare it with. Both come
    /// from the checked files, never from the renderer.
    pub(super) fn wanted(
        &self,
        attempt_id: Uuid,
        source_id: Uuid,
        month: Month,
    ) -> Option<(Wanted, u64)> {
        let mut state = self.attempts.lock().ok()?;
        let price = &state.selected(attempt_id, source_id)?.evidence;
        let wanted = Wanted::new(&price.item_code, price.currency, price.unit, month)?;
        Some((wanted, price.unit_price))
    }

    pub(super) async fn check_price(&self, id: Uuid, check: PriceCheck) -> ReviewResponse {
        self.check_price_while(id, check, || true).await
    }

    /// Called under the source lock. The extra cancellation check must be non-blocking.
    pub(super) async fn check_price_while(
        &self,
        id: Uuid,
        check: PriceCheck,
        current: impl Fn() -> bool + Send + 'static,
    ) -> ReviewResponse {
        let Some((row, files)) = self
            .attempts
            .lock()
            .ok()
            .filter(|_| current())
            .and_then(|mut g| g.begin_check(id, check))
        else {
            return ReviewResponse::Superseded;
        };
        // A cancelled read must not hold the mutex needed by a new selection or by Esc.
        let state = Arc::clone(&self.attempts);
        let job = Arc::clone(&files);
        let result = tokio::task::spawn_blocking(move || {
            job.recheck(row as usize, || {
                state.lock().is_ok_and(|mut s| {
                    current() && s.guidance_for(id).is_some_and(|g| g.is_checking(&job))
                })
            })
        })
        .await
        .unwrap_or(Err(ReviewFailure::Unreadable));
        self.attempts
            .lock()
            .map_or(ReviewResponse::Superseded, |mut g| {
                g.finish_check(id, &files, row, result)
            })
    }
}

#[cfg(test)]
mod tests;
