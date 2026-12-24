//! Looks for the field of the checked price in one window the user chose, and follows it
//! while they work there (#14442). It reads what that window offers to assistive
//! technology and draws one outline. It never clicks, types, copies, moves the focus or
//! issues an execution ticket.
use super::{
    super::Attempts, advance, blocks, desktop::Desktop, now, verify, Answer, Owner, Policy, Reply,
    ReviewAccess, Runtime, Sessions, Source, Surface,
};
use maekon_core::{
    models::gui::price_cell::{Current, Month, Reason, Spot, Target, Wanted},
    ports::{
        table_reader::{Reading, TableReadError, TableReader},
        vision::CapturePermit,
    },
    services::price_guidance::{Outline, PriceGuidance, Shown},
};
use serde::Serialize;
use std::{
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use tokio::sync::watch;
use uuid::Uuid;

/// The longest a `look` waits for something new. Then it says at least how much time is
/// left.
const NEWS: Duration = Duration::from_secs(1);
/// The shortest. A window that changes all the time must not keep the app busy. The page
/// cannot count this time itself: its timers slow down while another window covers it.
const PACE: Duration = Duration::from_millis(50);
/// How often the search asks where the user is while nothing is read or an answer is late.
const WATCH: Duration = Duration::from_millis(100);

/// A window to choose. The id stands for it only until the next list is made.
#[derive(Serialize)]
pub(crate) struct Offer {
    id: Uuid,
    app: String,
    title: String,
}

/// A cell in words. Everything else that is known about it stays here, also its raw text.
#[derive(Serialize)]
pub(crate) struct Field {
    spot: Spot,
    item: String,
    headings: Vec<String>,
    now: Current,
}

#[derive(Serialize)]
pub(crate) struct Found {
    scene: u64,
    outline: Outline,
    reason: Option<Reason>,
    target: Option<Field>,
    candidates: Vec<Field>,
}

/// Dropping it ends the looks and removes the outline.
pub(super) struct Search {
    id: Uuid,
    pub(super) window: u64,
    pub(super) permit: CapturePermit,
    price: u64,
    guidance: PriceGuidance,
    shown: Option<Shown>,
    news: watch::Sender<u64>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for Search {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

impl Search {
    fn publish(&mut self, shown: Shown) {
        if self.shown.as_ref() != Some(&shown) {
            self.shown = Some(shown);
            self.news.send_modify(|seen| *seen += 1);
        }
    }

    fn found(&self) -> Option<Box<Found>> {
        let field = |target: &Target| Field {
            spot: target.spot,
            item: target.item.clone(),
            headings: target.headings.clone(),
            now: Current::compare(&target.current, self.price),
        };
        let Shown { view, outline } = self.shown.as_ref()?;
        Some(Box::new(Found {
            scene: view.scene,
            outline: *outline,
            reason: view.reason,
            target: view.target.as_ref().map(field),
            candidates: view.candidates.iter().map(field).collect(),
        }))
    }
}

impl Runtime {
    /// Changes what the search shows, and returns the pause before the next look. A cell
    /// the user chose on the way starts the idle time again.
    fn show(
        &mut self,
        gate: Policy<'_>,
        change: impl FnOnce(&mut PriceGuidance) -> Option<Shown>,
    ) -> Option<Duration> {
        let session = self.live.owner()?.session;
        let search = self.search.as_mut()?;
        let picks = search.guidance.picks();
        let shown = change(&mut search.guidance)?;
        let pause = shown.pause();
        search.publish(shown);
        if search.guidance.picks() > picks {
            self.live.used(session, gate, now());
        }
        Some(pause)
    }
}

impl Sessions {
    fn news(&self) -> Option<watch::Receiver<u64>> {
        let state = self.0.lock();
        state.search.as_ref().map(|search| search.news.subscribe())
    }
}

/// For questions about every open window, and for starting threads.
async fn blocking<T: Send + 'static>(
    ask: impl FnOnce() -> Option<T> + Send + 'static,
) -> Option<T> {
    tokio::task::spawn_blocking(ask).await.ok().flatten()
}

/// Titles are read only when the user asks for the list in the main window.
pub(super) async fn windows(access: &ReviewAccess, desktop: &Arc<dyn Desktop>, id: Uuid) -> Answer {
    let owner = access.sessions.owner(id)?;
    let authority = desktop.authority().ok_or(Reply::Unsupported)?;
    let gate = access.sessions.gate(desktop);
    advance(access, owner, gate, |state| {
        state.live.used(id, gate, now())
    })?;
    if !gate.allows_review() {
        return Err(Reply::Refused);
    }
    let listed = blocking(move || authority.choosable_windows().ok()).await;
    let listed = listed.ok_or(Reply::Refused)?;
    let (windows, offered) = listed
        .into_iter()
        .map(|window| {
            let id = Uuid::new_v4();
            let offer = Offer {
                id,
                app: window.app_name,
                title: window.title,
            };
            (offer, (id, window.native_id))
        })
        .unzip();
    let gate = access.sessions.gate(desktop);
    let remaining_ms = advance(access, owner, gate, |state| {
        let left = state.live.status(id, gate, now())?;
        state.offered = offered;
        Some(left)
    })?;
    Ok(Reply::Windows {
        session_id: id,
        remaining_ms,
        windows,
    })
}

/// Turns the guidance to the window the user chose from the last list. A window it was
/// turned to before is left alone from then on.
pub(super) async fn find(
    access: &ReviewAccess,
    desktop: &Arc<dyn Desktop>,
    id: Uuid,
    window: Uuid,
    month: Month,
) -> Answer {
    let owner = access.sessions.owner(id)?;
    let authority = desktop.authority().ok_or(Reply::Unsupported)?;
    let window = access.sessions.offered(window).ok_or(Reply::Refused)?;
    let Source { attempt, selection } = owner.source;
    let wanted = access.wanted(attempt, selection, month);
    let (wanted, price) = wanted.ok_or(Reply::Refused)?;
    let system = Arc::clone(desktop);
    let opened = blocking(move || {
        let permit = authority.authorize_window(window).ok()?;
        Some((permit, system.eyes().ok()?))
    });
    let (permit, eyes) = opened.await.ok_or(Reply::Refused)?;
    let follower = Follower {
        picker: Arc::downgrade(&access.attempts),
        sessions: Arc::downgrade(&access.sessions.0),
        desktop: Arc::clone(desktop),
        reader: eyes.reader,
        owner,
        id: Uuid::new_v4(),
        window,
        wanted: wanted.clone(),
    };
    let search = Search {
        id: follower.id,
        window,
        permit,
        price,
        guidance: PriceGuidance::new(wanted, window, eyes.outline),
        shown: None,
        news: watch::Sender::new(0),
        task: None,
    };
    let gate = access.sessions.gate(desktop);
    advance(access, owner, gate, |state| {
        state.search = None;
        let left = state.live.choose_window(id, window, gate, now())?;
        state.search = Some(search);
        Some(left)
    })?;
    // Nothing is read from the window before both files were checked once more.
    let remaining_ms = verify(access, desktop, owner, false).await?;
    let mut state = access.sessions.0.lock();
    let search = state.search.as_mut();
    if let Some(search) = search.filter(|search| search.id == follower.id) {
        search.task = Some(tokio::spawn(follower.run()));
    }
    Ok(Reply::Searching {
        session_id: id,
        remaining_ms,
        seen: 0,
        view: None,
    })
}

/// Answers when there is something the caller has not seen, after [`PACE`] to [`NEWS`].
pub(super) async fn look(
    access: &ReviewAccess,
    desktop: &Arc<dyn Desktop>,
    id: Uuid,
    seen: u64,
) -> Answer {
    access.sessions.owner(id)?;
    if let Some(mut news) = access.sessions.news() {
        let change = async {
            let _ = tokio::time::timeout(NEWS, news.wait_for(|latest| *latest != seen)).await;
        };
        // However this ends, `current` asks the session itself.
        let _ = tokio::join!(change, tokio::time::sleep(PACE));
    }
    current(access, desktop, id, |_, _| ())
}

/// Chooses a cell from the list of scene `scene`. For an outdated list nothing is chosen,
/// and the answer shows the present one.
pub(super) fn pick(
    access: &ReviewAccess,
    desktop: &Arc<dyn Desktop>,
    id: Uuid,
    scene: u64,
    spot: Spot,
) -> Answer {
    current(access, desktop, id, |state, gate| {
        state.show(gate, |guidance| guidance.choose(scene, spot));
    })
}

/// What the search shows after `change`, if the user may still see it.
fn current(
    access: &ReviewAccess,
    desktop: &Arc<dyn Desktop>,
    id: Uuid,
    change: impl FnOnce(&mut Runtime, Policy<'_>),
) -> Answer {
    let owner = access.sessions.owner(id)?;
    let gate = access.sessions.gate(desktop);
    let mut shown = None;
    let remaining_ms = advance(access, owner, gate, |state| {
        state.live.status(id, gate, now())?;
        change(state, gate);
        let search = state.search.as_ref();
        shown = search.map(|search| (*search.news.borrow(), search.found()));
        state.live.status(id, gate, now())
    })?;
    Ok(match shown {
        None => Reply::Active {
            session_id: id,
            remaining_ms,
        },
        Some((seen, view)) => Reply::Searching {
            session_id: id,
            remaining_ms,
            seen,
            view,
        },
    })
}

/// Looks at the window again and again. It holds nothing that would keep the session or
/// the selected files alive.
struct Follower {
    picker: Weak<Mutex<Attempts>>,
    sessions: Weak<parking_lot::Mutex<Runtime>>,
    desktop: Arc<dyn Desktop>,
    reader: Arc<dyn TableReader>,
    owner: Owner,
    /// The search it works for.
    id: Uuid,
    window: u64,
    wanted: Wanted,
}

impl Follower {
    async fn run(self) {
        while let Some(pause) = self.look().await {
            tokio::time::sleep(pause).await;
        }
    }

    /// One look, and the pause after it. `None` when the search is over.
    async fn look(&self) -> Option<Duration> {
        let mut answer = std::pin::pin!(async {
            let pointer = self.desktop.pointer();
            self.reader.read(self.window, pointer, &self.wanted).await
        });
        // Asked before the read and during a slow one, so that a window that does not
        // answer cannot delay the end of the search.
        while !self.is_between_windows()? {
            if let Ok(answer) = tokio::time::timeout(WATCH, &mut answer).await {
                return self.publish(answer);
            }
        }
        Some(WATCH)
    }

    /// On the way from one window to the other nothing is read and nothing stays shown.
    fn is_between_windows(&self) -> Option<bool> {
        self.in_session(|state, gate| {
            let between = matches!(gate.surface, Surface::Switching);
            if between {
                state.show(gate, |guidance| Some(guidance.look_away()));
            }
            between
        })
    }

    /// The user may have left, or the permission may be gone, since the look began.
    fn publish(&self, answer: Result<Reading, TableReadError>) -> Option<Duration> {
        self.in_session(|state, gate| {
            state.show(gate, |guidance| {
                Some(match gate.surface {
                    Surface::Switching => guidance.look_away(),
                    _ => guidance.look(answer, now()),
                })
            })
        })?
    }

    /// `None` when another search took over or the session is over. If it ends here, the
    /// price selection ends with it.
    fn in_session<T>(&self, apply: impl FnOnce(&mut Runtime, Policy<'_>) -> T) -> Option<T> {
        let access = ReviewAccess {
            attempts: self.picker.upgrade()?,
            sessions: Sessions(self.sessions.upgrade()?),
        };
        let gate = access.sessions.gate(&self.desktop);
        let id = self.owner.session;
        {
            let mut state = access.sessions.0.lock();
            let search = state.search.as_ref();
            search.filter(|search| search.id == self.id)?;
            if state.live.status(id, gate, now()).is_some() {
                return Some(apply(&mut state, gate));
            }
            state.blocked = blocks(gate).then_some(id);
            state.clear();
        }
        let Source { attempt, selection } = self.owner.source;
        access.forget_source(attempt, selection);
        None
    }
}

#[cfg(test)]
mod tests;
