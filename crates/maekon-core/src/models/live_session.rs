//! Short-lived, read-only consent for the local quote review.
//! The adapter supplies a monotonic instant for each transition. No renderer clock,
//! input permission, microphone permission or screen capture grant is accepted.
//!
//! The user can add one window of another application (#14442). The session then lasts
//! while they work in either of the two. It does not say whether that window may be read:
//! the capture authority decides that, at every look.
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use uuid::Uuid;

pub const IDLE: Duration = Duration::from_secs(60);
pub const MAX_LIFETIME: Duration = Duration::from_secs(300);
/// Enough for the taskbar or Alt+Tab. Nothing is read while the user switches windows.
pub const SWITCHING: Duration = Duration::from_secs(5);
pub const POLICY_VERSION: u32 = 1;
pub const REVIEW_WINDOW: &str = "main";

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Source {
    pub attempt: Uuid,
    pub selection: Uuid,
}

/// The inline confirmation lives inside the same trusted window. A separate
/// application, including another sheet with the same title, is outside scope unless the
/// user chose that very window.
#[derive(Clone, Copy)]
pub enum Surface<'a> {
    Review(&'a str),
    Confirmation(&'a str),
    /// The native handle of the window the user works in.
    Chosen(u64),
    /// The user is on the way from one window to the other.
    Switching,
    Sensitive,
    Locked,
    Unknown,
}

#[derive(Clone, Copy)]
pub struct Policy<'a> {
    pub surface: Surface<'a>,
    pub version: u32,
}

impl Policy<'_> {
    pub fn allows_review(self) -> bool {
        self.permits(REVIEW_WINDOW, POLICY_VERSION)
    }

    fn permits(self, window: &str, version: u32) -> bool {
        self.version == version
            && matches!(self.surface, Surface::Review(id) | Surface::Confirmation(id) if id == window)
    }

    fn permits_chosen(self, window: u64, version: u32) -> bool {
        self.version == version && matches!(self.surface, Surface::Chosen(id) if id == window)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Owner {
    pub session: Uuid,
    pub source: Source,
}

struct Active {
    owner: Owner,
    window: &'static str,
    version: u32,
    started: Instant,
    last_action: Instant,
    job: Option<Arc<AtomicBool>>,
    /// The one window of another application the user added.
    chosen: Option<u64>,
    switching_since: Option<Instant>,
}

impl Active {
    fn deadline(&self) -> Instant {
        (self.last_action + IDLE).min(self.started + MAX_LIFETIME)
    }

    fn permits(&mut self, policy: Policy<'_>, now: Instant) -> bool {
        let Some(chosen) = self.chosen else {
            return policy.permits(self.window, self.version);
        };
        if policy.version == self.version && matches!(policy.surface, Surface::Switching) {
            let since = *self.switching_since.get_or_insert(now);
            return now.saturating_duration_since(since) < SWITCHING;
        }
        self.switching_since = None;
        policy.permits(self.window, self.version) || policy.permits_chosen(chosen, self.version)
    }
}

/// Single-use publication permit. Cancellation is cooperative during a read.
/// Publication always checks the generation, even for an uncooperative worker.
pub struct Work {
    generation: u64,
    session: Uuid,
    deadline: Instant,
    cancelled: Arc<AtomicBool>,
}

impl Work {
    /// Pass the read loop a cancellation check without handing it the publication permit.
    pub fn may_read(
        &self,
        now: impl Fn() -> Instant + Send + 'static,
    ) -> impl Fn() -> bool + Send + 'static {
        let signal = Arc::clone(&self.cancelled);
        let deadline = self.deadline;
        move || !signal.load(Ordering::Acquire) && now() < deadline
    }

    pub fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}

#[derive(Default)]
pub struct LiveSession {
    generation: u64,
    active: Option<Active>,
}

impl LiveSession {
    pub fn owner(&self) -> Option<Owner> {
        self.active.as_ref().map(|a| a.owner)
    }

    /// Positive, monotonically advancing generation number for the active session `id`.
    pub fn active_generation(&self, session: Uuid) -> Option<u64> {
        self.owner()
            .filter(|o| o.session == session)
            .map(|_| self.generation.saturating_add(1))
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.active.as_ref().map(Active::deadline)
    }

    /// The window of another application that belongs to the running session.
    pub fn chosen(&self) -> Option<u64> {
        self.active.as_ref()?.chosen
    }

    /// Replacement requires revoking the previous source before starting a new one.
    pub fn start(&mut self, owner: Owner, policy: Policy<'_>, now: Instant) -> Option<Work> {
        if self.active.is_some()
            || owner.session.is_nil()
            || owner.source.attempt.is_nil()
            || owner.source.selection.is_nil()
            || !policy.allows_review()
            || self.generation == u64::MAX
        {
            return None;
        }
        self.active = Some(Active {
            owner,
            window: REVIEW_WINDOW,
            version: POLICY_VERSION,
            started: now,
            last_action: now,
            job: None,
            chosen: None,
            switching_since: None,
        });
        self.begin(owner.session, policy, now, false)
    }

    /// Adds a window of another application, or replaces it. Only a choice made in the
    /// review window counts.
    pub fn choose_window(
        &mut self,
        session: Uuid,
        window: u64,
        policy: Policy<'_>,
        now: Instant,
    ) -> Option<Duration> {
        self.status(session, policy, now)?;
        let active = self.active.as_mut()?;
        if window == 0 || !policy.permits(active.window, active.version) {
            return None;
        }
        active.chosen = Some(window);
        self.used(session, policy, now)
    }

    /// An explicit choice of the user starts the idle time again, never the lifetime.
    pub fn used(&mut self, session: Uuid, policy: Policy<'_>, now: Instant) -> Option<Duration> {
        self.status(session, policy, now)?;
        let active = self.active.as_mut()?;
        active.last_action = now;
        Some(active.deadline().duration_since(now))
    }

    /// The adapter holds its session lock across the decision and use of the result.
    /// An event for an older ID must never revoke the new owner.
    pub fn status(&mut self, session: Uuid, policy: Policy<'_>, now: Instant) -> Option<Duration> {
        let active = self
            .active
            .as_mut()
            .filter(|a| a.owner.session == session)?;
        let deadline = active.deadline();
        if !active.permits(policy, now) || now < active.last_action || now >= deadline {
            self.stop(session);
            return None;
        }
        Some(deadline.duration_since(now))
    }

    /// At most one read may be outstanding. Only an explicit interaction can
    /// refresh idle time, and even that cannot revive an expired session.
    pub fn begin(
        &mut self,
        session: Uuid,
        policy: Policy<'_>,
        now: Instant,
        user_action: bool,
    ) -> Option<Work> {
        self.status(session, policy, now)?;
        let active = self.active.as_mut().filter(|a| a.job.is_none())?;
        if user_action {
            active.last_action = now;
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        active.job = Some(Arc::clone(&cancelled));
        Some(Work {
            generation: self.generation,
            session,
            deadline: active.deadline(),
            cancelled,
        })
    }

    /// Consuming the permit prevents a second publication from the same read.
    pub fn publish(&mut self, work: Work, policy: Policy<'_>, now: Instant) -> Option<Duration> {
        if work.generation != self.generation {
            return None;
        }
        let remaining = self.status(work.session, policy, now)?;
        self.active.as_mut()?.job.take()?;
        Some(remaining)
    }

    /// Invalidate the generation before signalling workers or releasing evidence.
    pub fn stop(&mut self, session: Uuid) -> Option<Source> {
        if self.owner()?.session != session {
            return None;
        }
        self.generation = self.generation.saturating_add(1);
        let active = self.active.take()?;
        if let Some(cancelled) = active.job {
            cancelled.store(true, Ordering::Release);
        }
        Some(active.owner.source)
    }
}

impl Drop for LiveSession {
    fn drop(&mut self) {
        if let Some(owner) = self.owner() {
            self.stop(owner.session);
        }
    }
}

#[cfg(test)]
mod tests;
