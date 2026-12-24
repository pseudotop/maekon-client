//! Bounded preparation of installed local readers from coarse transitions.
//!
//! A controller owns one slot. Call `demand` after the foreground router has
//! selected its reader, then `begin` during idle time. The worker may initialize
//! the chosen local resource without input data. Call `update` on budget,
//! session or policy changes and `finish` when the worker returns. Neither
//! the predictor nor a prepared handle grants access to any content.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

const HISTORY: usize = 48;
const RECENT: usize = 10;
const MIN_SUPPORT: usize = 4;
const PAUSE: usize = 3;
const CONFIRMATIONS: u8 = 2;
const MAX_PREPARATION: Duration = Duration::from_secs(1);
const MAX_RESIDENCE: Duration = Duration::from_secs(2);

/// A coarse task category. Several tasks in one application can differ.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Activity {
    Compose,
    Review,
    Calculate,
    Confirm,
    InspectCode,
}

/// A class of reader selected by the local router for an actual request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reader {
    Korean,
    Latin,
    Digits,
    Code,
}

/// Local generations, reset when the session or policy changes.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Scope {
    pub session: u64,
    pub policy: u64,
}

/// Caller-supplied limits for idle work, including any prepared slot.
#[derive(Clone, Copy)]
pub struct Budget {
    pub spare_bytes: usize,
    pub idle_for: Duration,
    pub on_power_budget: bool,
}

/// Measured upper estimates for an installed resource. Missing estimates
/// or a resident entry make preparation ineligible.
#[derive(Clone, Copy)]
pub struct Offer {
    pub resident: bool,
    pub bytes: usize,
    pub latency: Duration,
}

/// A local handle. Implementations must distinguish incompatible variants
/// through the scope generation and release their allocation on drop.
pub trait LocalResource {
    fn reader(&self) -> Reader;
    fn bytes(&self) -> usize;
}

#[derive(Clone, Copy)]
struct Visit {
    activity: Activity,
    reader: Reader,
}

#[derive(Default)]
struct History(VecDeque<Visit>);

impl History {
    fn observe(&mut self, visit: Visit) {
        if self.0.len() == HISTORY {
            self.0.pop_front();
        }
        self.0.push_back(visit);
    }

    // The immediately preceding pair can separate paths that share a
    // middle step. Count the resource common to possible successors.
    fn predict(&self) -> Option<Reader> {
        let n = self.0.len();
        if n <= MIN_SUPPORT {
            return None;
        }
        for order in [2, 1] {
            let mut successors = (order..n)
                .rev()
                .filter(|&i| (1..=order).all(|d| self.0[i - d].activity == self.0[n - d].activity))
                .take(RECENT)
                .map(|i| self.0[i].reader);
            let Some(recent) = successors.next() else {
                continue;
            };
            let mut total = 1;
            let mut votes = 1;
            for r in successors {
                total += 1;
                votes += usize::from(r == recent);
            }
            if total >= MIN_SUPPORT {
                return (votes * 5 >= total * 4).then_some(recent);
            }
        }
        None
    }
}

struct Pending {
    cancelled: AtomicBool,
    reader: Reader,
    bytes: usize,
    started: Instant,
    deadline: Instant,
}

/// A single, non-cloneable ticket. Poll cancellation between loading steps.
/// The controller never waits for the worker to stop.
pub struct Job(Arc<Pending>);

impl Job {
    pub fn reader(&self) -> Reader {
        self.0.reader
    }

    pub fn cancelled(&self, now: Instant) -> bool {
        now < self.0.started || now >= self.0.deadline || self.0.cancelled.load(Ordering::Acquire)
    }
}

struct Ready<R> {
    handle: R,
    expires: Instant,
}

/// Volatile, single-owner state for one authorized stream.
pub struct Preparation<R> {
    scope: Option<Scope>,
    last: Option<Instant>,
    history: History,
    pause: usize,
    confirmations: u8,
    opportunity: bool,
    pending: Weak<Pending>,
    ready: Option<Ready<R>>,
}

impl<R> Default for Preparation<R> {
    fn default() -> Self {
        Self {
            scope: None,
            last: None,
            history: History::default(),
            pause: 0,
            confirmations: 0,
            opportunity: false,
            pending: Weak::new(),
            ready: None,
        }
    }
}

impl<R> Drop for Preparation<R> {
    fn drop(&mut self) {
        if let Some(job) = self.pending.upgrade() {
            job.cancelled.store(true, Ordering::Release);
        }
    }
}

impl<R: LocalResource> Preparation<R> {
    fn sync(&mut self, now: Instant, scope: Option<Scope>) {
        if scope.is_none() || self.scope != scope || self.last.is_some_and(|t| now < t) {
            self.stop();
            self.history.0.clear();
            self.pause = 0;
            self.confirmations = 0;
            self.scope = scope;
        }
        self.last = Some(now);
        if self.ready.as_ref().is_some_and(|r| now >= r.expires) {
            self.ready = None;
        }
    }

    /// Abandon speculative work while keeping allowed transition history.
    /// Pass no scope to `update` to forget it as well.
    pub fn stop(&mut self) {
        if let Some(p) = self.pending.upgrade() {
            p.cancelled.store(true, Ordering::Release);
        }
        self.ready = None;
        self.opportunity = false;
    }

    /// Apply a fresh budget, including to work that has not returned yet.
    pub fn update(&mut self, now: Instant, scope: Option<Scope>, budget: Budget) {
        self.sync(now, scope);
        if !budget.on_power_budget {
            self.stop();
            return;
        }
        if let Some(p) = self.pending.upgrade() {
            if now >= p.deadline
                || p.bytes > budget.spare_bytes
                || p.deadline.saturating_duration_since(now) > budget.idle_for
            {
                p.cancelled.store(true, Ordering::Release);
            }
        }
        if self
            .ready
            .as_ref()
            .is_some_and(|r| r.handle.bytes() > budget.spare_bytes)
        {
            self.ready = None;
        }
    }

    /// Supply the requested reader independently of any hint. A miss, a
    /// late job or a cold start returns immediately to the normal path.
    pub fn demand(
        &mut self,
        now: Instant,
        scope: Option<Scope>,
        activity: Activity,
        reader: Reader,
    ) -> Option<R> {
        self.sync(now, scope);
        scope?;
        let ready = self.ready.take().map(|r| r.handle);
        let mut predicted = ready.as_ref().map(LocalResource::reader);
        if let Some(p) = self.pending.upgrade() {
            if !p.cancelled.swap(true, Ordering::AcqRel) && now < p.deadline {
                predicted = Some(p.reader);
            }
        }
        // Score the forecast made from the previous prefix before adding
        // this observation. Cold jobs must earn their place even on a
        // device where the last two resources already fit in memory.
        self.confirmations = if self.history.predict() == Some(reader) {
            self.confirmations.saturating_add(1)
        } else {
            0
        };
        self.history.observe(Visit { activity, reader });
        self.pause = if predicted.is_some_and(|r| r != reader) {
            PAUSE
        } else {
            self.pause.saturating_sub(1)
        };
        self.opportunity = self.pause == 0 && self.confirmations >= CONFIRMATIONS;
        ready.filter(|resource| resource.reader() == reader)
    }

    /// Look up an installed reader in the caller's local inventory. Dropping
    /// the job releases its slot. A cancelled worker still occupies that slot
    /// until it returns so that slow teardown cannot pile up workers.
    pub fn begin(
        &mut self,
        now: Instant,
        scope: Option<Scope>,
        budget: Budget,
        installed: impl FnOnce(Reader) -> Option<Offer>,
    ) -> Option<Job> {
        self.update(now, scope, budget);
        if !self.opportunity || self.ready.is_some() || self.pending.upgrade().is_some() {
            return None;
        }
        let reader = self.history.predict()?;
        let offer = installed(reader)?;
        let allowed = budget.idle_for.min(MAX_PREPARATION);
        if offer.resident
            || offer.bytes == 0
            || offer.bytes > budget.spare_bytes
            || offer.latency.is_zero()
            || offer.latency >= allowed
        {
            return None;
        }
        let pending = Arc::new(Pending {
            reader,
            started: now,
            deadline: now.checked_add(allowed)?,
            cancelled: AtomicBool::new(false),
            bytes: offer.bytes,
        });
        self.opportunity = false;
        self.pending = Arc::downgrade(&pending);
        Some(Job(pending))
    }

    /// Publish only a bounded, compatible handle returned for this ticket.
    pub fn finish(
        &mut self,
        now: Instant,
        scope: Option<Scope>,
        budget: Budget,
        job: Job,
        result: Option<R>,
    ) -> bool {
        self.update(now, scope, budget);
        if !self
            .pending
            .upgrade()
            .is_some_and(|p| Arc::ptr_eq(&job.0, &p))
        {
            return false;
        }
        if job.cancelled(now) {
            return false;
        }
        let Some(handle) = result else { return false };
        if handle.reader() != job.reader() || handle.bytes() == 0 || handle.bytes() > job.0.bytes {
            return false;
        }
        let Some(expires) = now.checked_add(MAX_RESIDENCE) else {
            return false;
        };
        self.ready = Some(Ready { handle, expires });
        true
    }
}

#[cfg(test)]
mod tests;
