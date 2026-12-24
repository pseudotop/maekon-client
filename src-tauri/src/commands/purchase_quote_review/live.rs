//! Bind one verified quote to the focused main window, and to one window of another
//! application after the user chose it (`search`). Its workers recheck the two selected
//! files and look at that one window.
pub(super) mod desktop;
mod search;

use super::{source::PriceCheck, ReviewAccess, ReviewFailure, ReviewResponse};
use desktop::{Desktop, Native};
use maekon_core::{
    models::{
        gui::price_cell::{Month, Spot},
        live_session::{
            LiveSession, Owner, Policy, Source, Surface, POLICY_VERSION, REVIEW_WINDOW,
        },
    },
    ports::vision::CaptureAccess,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tauri::{WebviewWindow, WindowEvent};
use uuid::Uuid;

fn now() -> Instant {
    tokio::time::Instant::now().into_std()
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Command {
    Start {
        attempt_id: Uuid,
        source_id: Uuid,
    },
    Status {
        session_id: Uuid,
    },
    Refresh {
        session_id: Uuid,
    },
    Stop {
        session_id: Uuid,
    },
    Windows {
        session_id: Uuid,
    },
    Find {
        session_id: Uuid,
        window: Uuid,
        month: Month,
    },
    Look {
        session_id: Uuid,
        seen: u64,
    },
    Pick {
        session_id: Uuid,
        scene: u64,
        spot: Spot,
    },
}

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum Reply {
    Active {
        session_id: Uuid,
        remaining_ms: u64,
    },
    Windows {
        session_id: Uuid,
        remaining_ms: u64,
        windows: Vec<search::Offer>,
    },
    /// Without a `view` the chosen window has not been read yet.
    Searching {
        session_id: Uuid,
        remaining_ms: u64,
        seen: u64,
        view: Option<Box<search::Found>>,
    },
    /// Other windows, or this one, may not be read now. The session goes on.
    Refused,
    /// Other windows cannot be read on this system. The session goes on.
    Unsupported,
    Ended,
    Changed,
    Blocked,
    Unavailable,
}

/// `Err` is an answer, too. It ends a command before its last step.
type Answer = Result<Reply, Reply>;

#[derive(Default)]
struct Runtime {
    live: LiveSession,
    timer: Option<tokio::task::JoinHandle<()>>,
    watching: bool,
    /// The windows in the last list, under ids that only the list knows.
    offered: Vec<(Uuid, u64)>,
    search: Option<search::Search>,
    /// The session that ended because the user was where it may not run.
    blocked: Option<Uuid>,
    voice: super::voice::VoiceSessions,
}

impl Runtime {
    /// Removes what belonged to a session that is over.
    fn clear(&mut self) {
        if let Some(timer) = self.timer.take() {
            timer.abort();
        }
        self.offered.clear();
        self.search = None;
        self.voice.on_session_ended();
    }

    fn stop(&mut self, id: Uuid) -> Option<Source> {
        let source = self.live.stop(id)?;
        self.clear();
        Some(source)
    }
}

#[derive(Clone, Default)]
pub(super) struct Sessions(Arc<Mutex<Runtime>>);

impl Sessions {
    pub(super) fn voice(&self) -> super::voice::VoiceSessions {
        self.0.lock().voice.clone()
    }

    /// Re-verifies that `id` is the live session and the foreground window policy still
    /// permits guidance, returning its positive generation number without disk I/O.
    pub(super) fn voice_generation(
        &self,
        access: &ReviewAccess,
        desktop: &Arc<dyn Desktop>,
        id: Uuid,
    ) -> Option<u64> {
        let owner = self.owner(id).ok()?;
        let gate = self.gate(desktop);
        checked(access, owner, |state, _| {
            state.live.status(id, gate, now())?;
            state.live.active_generation(id)
        })
    }

    /// Re-verifies both selected XLSX files on disk and the foreground window policy,
    /// returning the live session's positive generation number. Any failed check stops
    /// the session and closes voice capture.
    pub(super) async fn verify_voice_generation(
        &self,
        access: &ReviewAccess,
        desktop: &Arc<dyn Desktop>,
        id: Uuid,
    ) -> Option<u64> {
        let owner = self.owner(id).ok()?;
        verify(access, desktop, owner, false).await.ok()?;
        self.0.lock().live.active_generation(id)
    }

    /// Called while the picker lock is held. Never try to acquire it here.
    pub(super) fn revoke_source(&self, attempt: Uuid, selection: Uuid) {
        let mut state = self.0.lock();
        if let Some(owner) = state
            .live
            .owner()
            .filter(|o| o.source == Source { attempt, selection })
        {
            state.stop(owner.session);
        }
    }

    /// `Err` says how the session ended.
    fn owner(&self, id: Uuid) -> Result<Owner, Reply> {
        let state = self.0.lock();
        let owner = state.live.owner().filter(|o| o.session == id);
        owner.ok_or(if state.blocked == Some(id) {
            Reply::Blocked
        } else {
            Reply::Ended
        })
    }

    fn offered(&self, id: Uuid) -> Option<u64> {
        let state = self.0.lock();
        let offered = state.offered.iter().find(|(offer, _)| *offer == id);
        offered.map(|(_, window)| *window)
    }

    /// Where the user is, and whether the window they chose may still be read. Never ask
    /// while a lock is held: the system may need the main thread for the answer, and that
    /// may be waiting for the same lock.
    fn gate(&self, desktop: &Arc<dyn Desktop>) -> Policy<'static> {
        let sight = {
            let state = self.0.lock();
            let search = state.search.as_ref();
            search.map(|search| (search.window, search.permit.clone()))
        };
        let mut surface = desktop.surface(sight.as_ref().map(|(window, _)| *window));
        if let Some((_, permit)) = sight {
            let access = match surface {
                Surface::Switching => CaptureAccess::Retain,
                _ => CaptureAccess::CurrentScene,
            };
            if permit.check(access).is_err() {
                surface = Surface::Sensitive;
            }
        }
        Policy {
            surface,
            version: POLICY_VERSION,
        }
    }
}

/// Lock order is always picker then session. When starting from a window
/// event or a timeout, release the session lock before dropping picker data.
fn stop(access: &ReviewAccess, id: Uuid) {
    let source = access.sessions.0.lock().stop(id);
    if let Some(source) = source {
        access.forget_source(source.attempt, source.selection);
    }
}

fn arm(access: &ReviewAccess, id: Uuid, mut deadline: Instant) -> tokio::task::JoinHandle<()> {
    let picker = Arc::downgrade(&access.attempts);
    let sessions = Arc::downgrade(&access.sessions.0);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep_until(deadline.into()).await;
            let (Some(picker), Some(sessions)) = (picker.upgrade(), sessions.upgrade()) else {
                return;
            };
            let source = {
                let mut state = sessions.lock();
                if state.live.owner().is_none_or(|o| o.session != id) {
                    return;
                }
                // An explicit recheck may have moved the idle deadline while asleep.
                if let Some(next) = state.live.deadline().filter(|d| *d > now()) {
                    deadline = next;
                    continue;
                }
                state.stop(id)
            };
            if let Some(source) = source {
                ReviewAccess {
                    attempts: picker,
                    sessions: Sessions(sessions),
                }
                .forget_source(source.attempt, source.selection);
            }
            return;
        }
    })
}

// Needs a live window, which the mutants runner does not have. It decides nothing.
#[mutants::skip]
fn watch(window: &WebviewWindow, access: &ReviewAccess) {
    if std::mem::replace(&mut access.sessions.0.lock().watching, true) {
        return;
    }
    let picker = Arc::downgrade(&access.attempts);
    let sessions = access.sessions.clone();
    window.on_window_event(move |event| {
        if let Some(attempts) = picker.upgrade() {
            let sessions = sessions.clone();
            leave(&ReviewAccess { attempts, sessions }, event);
        }
    });
}

/// Guidance ends as soon as the user leaves or closes the main window. With a window they
/// chose, the search notices where they go.
fn leave(access: &ReviewAccess, event: &WindowEvent) {
    if !matches!(
        event,
        WindowEvent::Focused(false) | WindowEvent::CloseRequested { .. } | WindowEvent::Destroyed
    ) {
        return;
    }
    let owner = {
        let mut state = access.sessions.0.lock();
        if matches!(event, WindowEvent::Destroyed) {
            state.watching = false;
        }
        let may_go = matches!(event, WindowEvent::Focused(_)) && state.live.chosen().is_some();
        state.live.owner().filter(|_| !may_go)
    };
    if let Some(owner) = owner {
        stop(access, owner.session);
    }
}

/// The user is where guidance may not run, so it did not simply end.
fn blocks(gate: Policy<'_>) -> bool {
    matches!(
        gate.surface,
        Surface::Sensitive | Surface::Locked | Surface::Unknown
    )
}

/// The caller has checked that the request comes from the main window.
pub(super) async fn handle(
    window: &WebviewWindow,
    access: &ReviewAccess,
    command: Command,
) -> Reply {
    if matches!(command, Command::Start { .. }) {
        watch(window, access);
    }
    let desktop: Arc<dyn Desktop> = Arc::new(Native::new(window));
    execute(access, command, &desktop).await
}

fn checked<T>(
    access: &ReviewAccess,
    owner: Owner,
    apply: impl FnOnce(&mut Runtime, Duration) -> Option<T>,
) -> Option<T> {
    let source = owner.source;
    let result = access
        .with_current_source(source.attempt, source.selection, |remaining| {
            let mut state = access.sessions.0.lock();
            let result = apply(&mut state, remaining);
            if state.live.owner().is_none() {
                state.clear();
            }
            result
        })
        .flatten();
    if result.is_none() {
        stop(access, owner.session);
        access.forget_source(source.attempt, source.selection);
    }
    result
}

/// How many milliseconds are left, or how the session ended.
fn left(gate: Policy<'_>, remaining: Option<Duration>) -> Result<u64, Reply> {
    match remaining {
        Some(left) if !left.is_zero() => Ok(left.as_millis().max(1) as u64),
        _ if blocks(gate) => Err(Reply::Blocked),
        _ => Err(Reply::Ended),
    }
}

/// Applies one step to the running session. A step without a result ends it.
fn advance(
    access: &ReviewAccess,
    owner: Owner,
    gate: Policy<'_>,
    step: impl FnOnce(&mut Runtime) -> Option<Duration>,
) -> Result<u64, Reply> {
    let remaining = checked(access, owner, |state, remaining| {
        step(state).map(|left| left.min(remaining))
    });
    left(gate, remaining)
}

pub(super) async fn execute(
    access: &ReviewAccess,
    command: Command,
    desktop: &Arc<dyn Desktop>,
) -> Reply {
    let answer = match command {
        Command::Start {
            attempt_id,
            source_id,
        } => {
            let owner = Owner {
                session: Uuid::new_v4(),
                source: Source {
                    attempt: attempt_id,
                    selection: source_id,
                },
            };
            active(owner, verify(access, desktop, owner, true).await)
        }
        Command::Stop { session_id } => {
            stop(access, session_id);
            Err(Reply::Ended)
        }
        Command::Status { session_id } => status(access, desktop, session_id),
        Command::Refresh { session_id } => match access.sessions.owner(session_id) {
            Ok(owner) => active(owner, verify(access, desktop, owner, false).await),
            Err(over) => Err(over),
        },
        Command::Windows { session_id } => search::windows(access, desktop, session_id).await,
        Command::Find {
            session_id,
            window,
            month,
        } => search::find(access, desktop, session_id, window, month).await,
        Command::Look { session_id, seen } => search::look(access, desktop, session_id, seen).await,
        Command::Pick {
            session_id,
            scene,
            spot,
        } => search::pick(access, desktop, session_id, scene, spot),
    };
    answer.unwrap_or_else(|over| over)
}

fn active(owner: Owner, remaining_ms: Result<u64, Reply>) -> Answer {
    Ok(Reply::Active {
        session_id: owner.session,
        remaining_ms: remaining_ms?,
    })
}

fn status(access: &ReviewAccess, desktop: &Arc<dyn Desktop>, id: Uuid) -> Answer {
    let owner = access.sessions.owner(id)?;
    let gate = access.sessions.gate(desktop);
    let remaining = advance(access, owner, gate, |state| {
        state.live.status(id, gate, now())
    });
    active(owner, remaining)
}

/// Checks both selected files again and returns how much time is left.
async fn verify(
    access: &ReviewAccess,
    desktop: &Arc<dyn Desktop>,
    owner: Owner,
    starting: bool,
) -> Result<u64, Reply> {
    let gate = access.sessions.gate(desktop);
    let id = owner.session;
    let work = checked(access, owner, |state, _| {
        if starting {
            let work = state.live.start(owner, gate, now())?;
            state.timer = Some(arm(access, id, state.live.deadline()?));
            Some(work)
        } else {
            state.live.begin(id, gate, now(), true)
        }
    });
    let work = work.ok_or(if blocks(gate) {
        Reply::Blocked
    } else {
        Reply::Unavailable
    })?;
    let Source { attempt, selection } = owner.source;
    let result = access
        .check_price_while(attempt, PriceCheck::Recheck(selection), work.may_read(now))
        .await;
    if !matches!(result, ReviewResponse::PriceReady { source_id, .. } if source_id == selection) {
        stop(access, id);
        return Err(match result {
            ReviewResponse::Unverified {
                reason: ReviewFailure::SavedCopyChanged,
            } => Reply::Changed,
            _ => Reply::Unavailable,
        });
    }
    let gate = access.sessions.gate(desktop);
    advance(access, owner, gate, |state| {
        state.live.publish(work, gate, now())
    })
}

#[cfg(test)]
pub(super) mod tests;
