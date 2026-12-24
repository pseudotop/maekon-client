//! Bounded, opt-in background preparation of local GUI structure.
//!
//! All timestamps are monotonic milliseconds from one clock. The caller
//! supplies only authorized observations and must revoke the scope on pause
//! or policy change. Every observation callback rechecks live authorization.
//! No pixels, recognized text, titles, OS handles or raw process IDs are kept.

use maekon_core::models::{dirty_region::DirtyRect, gui_interaction::GuiElementType};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Weak,
    },
};

#[cfg(test)]
mod tests;

const LIMIT: usize = 32;
const MAX_DAMAGE: usize = 64;
const QUIET_MS: u64 = 25;
const INTERVAL_MS: u64 = 80;
const MAX_WORK_MS: u64 = 80;
const TTL_MS: u64 = 1500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scope {
    pub session: u64,
    pub policy: u64,
}

/// Session-local slots. The process instance changes even when a slot is
/// reused. Window and element slots identify one lifetime in that instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identity {
    pub process: u64,
    pub instance: u64,
    pub window: u64,
    pub element: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    pub display: u32,
    pub bounds: DirtyRect,
}

impl Region {
    fn valid(self) -> bool {
        self.bounds.clip(u32::MAX, u32::MAX).is_some()
    }

    fn touches(self, other: Self) -> bool {
        let a = self.bounds;
        let b = other.bounds;
        self.display == other.display
            && a.left < b.right
            && b.left < a.right
            && a.top < b.bottom
            && b.top < a.bottom
    }
}

/// Layout includes the surrounding controls. Content must come from a fresh
/// observation, including when a repaint notification was lost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub id: Identity,
    pub region: Region,
    pub layout: u64,
    pub scale_milli: u32,
    pub content: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Observation {
    pub scope: Scope,
    pub target: Target,
}

impl Observation {
    fn valid(self, scope: Option<Scope>) -> bool {
        Some(self.scope) == scope && self.target.scale_milli != 0 && self.target.region.valid()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subject {
    Process(u64),
    Window { process: u64, window: u64 },
    Element(Identity),
}

impl Subject {
    fn contains(self, id: Identity) -> bool {
        match self {
            Self::Process(process) => id.process == process,
            Self::Window { process, window } => id.process == process && id.window == window,
            Self::Element(identity) => id == identity,
        }
    }
}

/// Supply both footprints for a move or resize, only the new one for a birth
/// and only the old one for a removal. Use Unknown for any uncertain extent.
#[derive(Clone, Copy)]
pub enum Change<'a> {
    Lifecycle {
        subject: Subject,
        before: Option<Region>,
        after: Option<Region>,
    },
    /// Raw, display-local rectangles, before any invalid items are discarded.
    Damage {
        display: u32,
        rects: &'a [DirtyRect],
    },
    Unknown,
}

impl Change<'_> {
    fn observable(self) -> bool {
        match self {
            Self::Unknown => false,
            Self::Damage { rects, .. } => {
                rects.len() <= MAX_DAMAGE
                    && rects.iter().all(|r| r.clip(u32::MAX, u32::MAX).is_some())
            }
            Self::Lifecycle { before, after, .. } => {
                (before.is_some() || after.is_some())
                    && before.into_iter().chain(after).all(Region::valid)
            }
        }
    }

    fn impact(self, target: Target) -> Impact {
        let touched = match self {
            Self::Lifecycle {
                subject,
                before,
                after,
            } => {
                if subject.contains(target.id) {
                    if before.is_none() || after.is_none() {
                        return Impact::Forget;
                    }
                    true
                } else {
                    before
                        .into_iter()
                        .chain(after)
                        .any(|region| target.region.touches(region))
                }
            }
            Self::Damage { display, rects } => rects
                .iter()
                .any(|&bounds| target.region.touches(Region { display, bounds })),
            Self::Unknown => return Impact::Forget,
        };
        if touched {
            Impact::Refresh
        } else {
            Impact::Keep
        }
    }
}

#[derive(PartialEq, Eq)]
enum Impact {
    Keep,
    Refresh,
    Forget,
}

/// A structural hint can save analysis. It carries no permission to act.
#[derive(Debug, PartialEq, Eq)]
pub enum Lookup {
    Ready(GuiElementType),
    Miss,
    Hold,
}

struct Entry {
    target: Target,
    changed: u64,
    until: u64,
    result: Option<GuiElementType>,
}

struct Work {
    expected: Observation,
    started: u64,
    deadline: u64,
    cancelled: AtomicBool,
}

/// A single cooperative worker. Dropping the ticket or report releases the slot.
pub struct Job(Arc<Work>);
pub struct Report(Job, GuiElementType, u64);

impl Job {
    /// Resolve this session-local identity again on the worker.
    pub fn identity(&self) -> Identity {
        self.0.expected.target.id
    }

    pub fn cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Acquire)
    }

    fn accepts(&self, now: u64, current: impl FnOnce() -> Option<Observation>) -> bool {
        !self.cancelled()
            && (self.0.started..self.0.deadline).contains(&now)
            && current() == Some(self.0.expected)
            && !self.cancelled()
    }

    /// Run on a low-priority worker. Long computations must poll cancelled().
    pub fn run(
        self,
        now: u64,
        current: impl FnOnce() -> Option<Observation>,
        analyze: impl FnOnce(Target, &Job) -> Option<GuiElementType>,
    ) -> Option<Report> {
        if !self.accepts(now, current) {
            return None;
        }
        let value = analyze(self.0.expected.target, &self)?;
        Some(Report(self, value, now))
    }
}

/// One instance per source stream. Only regions that were requested recently
/// are eligible. New elements can invalidate other regions but never add work.
#[derive(Default)]
pub struct Refresh {
    scope: Option<Scope>,
    sequence: Option<u64>,
    clock: u64,
    entries: VecDeque<Entry>,
    active: Weak<Work>,
    next_start: u64,
    last_request: Option<u64>,
    prior_request: Option<u64>,
}

impl Drop for Refresh {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl Refresh {
    fn cancel(&self) {
        if let Some(job) = self.active.upgrade() {
            job.cancelled.store(true, Ordering::Release);
        }
    }

    fn clear(&mut self) {
        self.cancel();
        self.entries.clear();
        self.last_request = None;
        self.prior_request = None;
    }

    pub fn set_scope(&mut self, authorized: Option<Scope>) {
        if self.scope != authorized {
            self.clear();
            self.sequence = None;
            self.scope = authorized;
        }
    }

    fn advance(&mut self, now: u64) -> bool {
        if now < self.clock {
            self.set_scope(None);
            return false;
        }
        self.clock = now;
        self.entries.retain(|e| now < e.until);
        if let Some(job) = self.active.upgrade() {
            if now >= job.deadline {
                self.cancel();
            }
        }
        self.scope.is_some()
    }

    /// A gap, a backwards sequence or an uncertain observation invalidates
    /// all structure. Repeated notifications are folded into the same entry.
    pub fn notify(&mut self, now: u64, sequence: u64, change: Change<'_>) {
        if !self.advance(now) {
            return;
        }
        let previous = self.sequence.replace(sequence);
        if previous.is_some_and(|n| sequence != n && n.checked_add(1) != Some(sequence))
            || !change.observable()
        {
            self.clear();
            return;
        }
        if let Some(job) = self.active.upgrade() {
            if change.impact(job.expected.target) != Impact::Keep {
                self.cancel();
            }
        }
        self.entries
            .retain_mut(|entry| match change.impact(entry.target) {
                Impact::Keep => true,
                Impact::Forget => false,
                Impact::Refresh => {
                    entry.changed = now;
                    entry.result = None;
                    true
                }
            });
    }

    /// Foreground interest always takes precedence. A stale or denied request
    /// neither populates the queue nor retrieves an old result.
    pub fn lookup(
        &mut self,
        now: u64,
        expected: Observation,
        current: impl FnOnce() -> Option<Observation>,
    ) -> Lookup {
        self.cancel();
        if !self.advance(now) {
            return Lookup::Hold;
        }
        let target = expected.target;
        let old = self
            .entries
            .iter()
            .position(|e| e.target.id == target.id)
            .and_then(|i| self.entries.remove(i));
        if !expected.valid(self.scope) || current() != Some(expected) {
            return Lookup::Hold;
        }
        if self.last_request != Some(now) {
            self.prior_request = self.last_request.replace(now);
        }
        if let Some(entry) = old.filter(|e| e.target == target) {
            let result = entry.result.clone().map_or(Lookup::Miss, Lookup::Ready);
            self.entries.push_back(entry);
            return result;
        }
        if self.entries.len() == LIMIT {
            self.entries.pop_front();
        }
        self.entries.push_back(Entry {
            target,
            changed: now,
            until: now.saturating_add(TTL_MS),
            result: None,
        });
        Lookup::Miss
    }

    /// The host supplies its current idle budget. Passing None preempts work.
    /// A cancelled job still owns the one worker slot until it returns.
    pub fn next(
        &mut self,
        now: u64,
        idle_ms: Option<u64>,
        current: impl FnOnce(Identity) -> Option<Observation>,
    ) -> Option<Job> {
        if !self.advance(now) {
            return None;
        }
        let Some(budget) = idle_ms.filter(|b| *b > 0) else {
            self.cancel();
            return None;
        };
        // A single request is poor evidence of more work. Count distinct
        // foreground observations only, regardless of notification volume.
        if now.saturating_sub(self.prior_request?) >= TTL_MS {
            return None;
        }
        if now < self.next_start || self.active.upgrade().is_some() {
            return None;
        }
        let index = self
            .entries
            .iter()
            .position(|e| e.result.is_none() && now.saturating_sub(e.changed) >= QUIET_MS)?;
        let mut entry = self.entries.remove(index)?;
        let id = entry.target.id;
        let fresh = current(id)?;
        if !fresh.valid(self.scope) || fresh.target.id != id {
            return None;
        }
        entry.target = fresh.target;
        let deadline = now.checked_add(budget.min(MAX_WORK_MS))?.min(entry.until);
        let ticket = Arc::new(Work {
            expected: fresh,
            started: now,
            deadline,
            cancelled: AtomicBool::new(false),
        });
        self.active = Arc::downgrade(&ticket);
        self.entries.push_back(entry);
        self.next_start = now.saturating_add(INTERVAL_MS);
        Some(Job(ticket))
    }

    /// Only the issuing cache accepts a report, with another live observation.
    pub fn finish(
        &mut self,
        now: u64,
        report: Report,
        current: impl FnOnce() -> Option<Observation>,
    ) -> bool {
        let Report(job, value, sampled) = report;
        if !self.advance(now) || !self.active.ptr_eq(&Arc::downgrade(&job.0)) {
            return false;
        }
        let target = job.0.expected.target;
        if now < sampled || !job.accepts(now, current) {
            return false;
        }
        let Some(entry) = self.entries.iter_mut().find(|e| e.target == target) else {
            return false;
        };
        entry.result = Some(value);
        true
    }
}
