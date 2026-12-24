use super::super::{fixtures, ReviewRequest};
use super::*;
use desktop::Eyes;
use maekon_core::{models::live_session::IDLE, ports::vision::CaptureAuthority};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A system that only knows where the user is.
struct Place<F>(F);

impl<F: Fn() -> Surface<'static> + Send + Sync> Desktop for Place<F> {
    fn surface(&self, _: Option<u64>) -> Surface<'static> {
        self.0()
    }

    fn authority(&self) -> Option<Arc<dyn CaptureAuthority>> {
        None
    }

    fn eyes(&self) -> std::io::Result<Eyes> {
        panic!("nothing may look at another window")
    }

    fn pointer(&self) -> Option<(i32, i32)> {
        panic!("nothing may look at another window")
    }
}

/// The user works in the main window.
fn here() -> Arc<dyn Desktop> {
    Arc::new(Place(|| Surface::Review(REVIEW_WINDOW)))
}

pub(super) async fn selected(access: &ReviewAccess, dir: &std::path::Path) -> Command {
    let attempt_id = Uuid::new_v4();
    let source_id = fixtures::select(access, attempt_id, dir).await;
    Command::Start {
        attempt_id,
        source_id,
    }
}

pub(super) fn session(response: Reply) -> Uuid {
    let Reply::Active {
        session_id,
        remaining_ms,
    } = response
    else {
        panic!("expected active session");
    };
    assert!((1..=60_000).contains(&remaining_ms));
    session_id
}

pub(super) fn assert_cleared(access: &ReviewAccess) {
    assert!(access.attempts.lock().unwrap().guidance.is_none());
    let state = access.sessions.0.lock();
    assert!(state.live.owner().is_none());
    assert!(state.timer.is_none());
    assert!(state.search.is_none());
    assert!(state.offered.is_empty());
}

#[test]
fn renderer_cannot_set_scope_clock_or_rights() {
    let command = json!({"action":"start","attempt_id":Uuid::new_v4(),"source_id":Uuid::new_v4()});
    let request = |command| json!({"action":"guidance","command":command});
    assert!(matches!(
        serde_json::from_value(request(command.clone())),
        Ok(ReviewRequest::Guidance {
            command: Command::Start { .. }
        })
    ));
    for field in [
        "window",
        "policy",
        "now",
        "remaining_ms",
        "session_id",
        "microphone",
        "capture",
        "input",
        "price",
    ] {
        let mut forged = command.clone();
        forged[field] = json!(true);
        let error = fixtures::rejection(request(forged));
        assert!(
            error.contains(&format!("unknown field `{field}`")),
            "{error}"
        );
    }
    let error = fixtures::rejection(request(json!({"action":"capture"})));
    assert!(error.contains("unknown variant `capture`"), "{error}");
}

#[test]
fn a_session_without_time_left_has_ended_and_outside_its_windows_it_is_blocked() {
    for (surface, blocked) in [
        (Surface::Review(REVIEW_WINDOW), false),
        (Surface::Chosen(7), false),
        (Surface::Switching, false),
        (Surface::Sensitive, true),
        (Surface::Locked, true),
        (Surface::Unknown, true),
    ] {
        let gate = Policy {
            surface,
            version: POLICY_VERSION,
        };
        assert!(matches!(left(gate, Some(Duration::from_nanos(1))), Ok(1)));
        assert!(matches!(left(gate, Some(IDLE)), Ok(60_000)));
        for none in [None, Some(Duration::ZERO)] {
            let Err(over) = left(gate, none) else {
                panic!("no time is left");
            };
            assert_eq!(matches!(over, Reply::Blocked), blocked);
            assert_eq!(matches!(over, Reply::Ended), !blocked);
        }
    }
}

#[tokio::test]
async fn leaving_the_main_window_ends_its_session() {
    for (event, ends) in [
        (WindowEvent::Focused(true), false),
        (WindowEvent::Focused(false), true),
        (WindowEvent::Destroyed, true),
    ] {
        let access = ReviewAccess::default();
        let dir = tempfile::tempdir().unwrap();
        let start = selected(&access, dir.path()).await;
        let id = session(execute(&access, start, &here()).await);
        access.sessions.0.lock().watching = true;
        leave(&access, &event);
        assert_eq!(access.sessions.owner(id).is_err(), ends, "{event:?}");
        if ends {
            assert_cleared(&access);
        }
        // A window that comes back after that must be watched again.
        let destroyed = matches!(event, WindowEvent::Destroyed);
        assert_eq!(access.sessions.0.lock().watching, !destroyed);
    }
}

#[tokio::test]
async fn superseded_sessions_and_late_stops_do_not_touch_the_new_choice() {
    let access = ReviewAccess::default();
    let dir = tempfile::tempdir().unwrap();
    let first = selected(&access, dir.path()).await;
    let a = session(execute(&access, first, &here()).await);
    let second = selected(&access, dir.path()).await;
    assert!(matches!(access.sessions.owner(a), Err(Reply::Ended)));
    let b = session(execute(&access, second, &here()).await);
    assert_ne!(a, b);
    for command in [
        Command::Stop { session_id: a },
        Command::Refresh { session_id: a },
        Command::Status { session_id: a },
    ] {
        assert!(matches!(
            execute(&access, command, &here()).await,
            Reply::Ended
        ));
    }
    assert_eq!(
        session(execute(&access, Command::Refresh { session_id: b }, &here()).await),
        b
    );
    for _ in 0..2 {
        assert!(matches!(
            execute(&access, Command::Stop { session_id: b }, &here()).await,
            Reply::Ended
        ));
        assert_cleared(&access);
    }
}

#[tokio::test]
async fn file_change_before_start_or_refresh_revokes_both_handles() {
    for initial in [true, false] {
        let access = ReviewAccess::default();
        let dir = tempfile::tempdir().unwrap();
        let start = selected(&access, dir.path()).await;
        let command = if initial {
            start
        } else {
            Command::Refresh {
                session_id: session(execute(&access, start, &here()).await),
            }
        };
        std::fs::write(dir.path().join("quote.xlsx"), b"replaced").unwrap();
        assert!(matches!(
            execute(&access, command, &here()).await,
            Reply::Changed
        ));
        assert_cleared(&access);
    }
}

#[tokio::test]
async fn privacy_switch_before_read_or_before_publication_discards_the_result() {
    for allowed_checks in [0, 1] {
        let access = ReviewAccess::default();
        let dir = tempfile::tempdir().unwrap();
        let start = selected(&access, dir.path()).await;
        let checks = Arc::new(AtomicUsize::new(0));
        let asked = Arc::clone(&checks);
        let desktop: Arc<dyn Desktop> = Arc::new(Place(move || {
            if asked.fetch_add(1, Ordering::Relaxed) < allowed_checks {
                Surface::Review(REVIEW_WINDOW)
            } else {
                Surface::Sensitive
            }
        }));
        let result = execute(&access, start, &desktop).await;
        assert!(matches!(result, Reply::Blocked));
        assert_eq!(checks.load(Ordering::Relaxed), allowed_checks + 1);
        assert_cleared(&access);
    }
}

#[tokio::test(start_paused = true)]
async fn starting_near_source_expiry_never_grants_an_extra_minute() {
    let access = ReviewAccess::default();
    let dir = tempfile::tempdir().unwrap();
    let start = selected(&access, dir.path()).await;
    tokio::time::advance(Duration::from_secs(290)).await;
    let response = execute(&access, start, &here()).await;
    assert!(matches!(
        response,
        Reply::Active {
            remaining_ms: 10_000,
            ..
        }
    ));
    let session_id = session(response);
    tokio::time::advance(Duration::from_secs(10)).await;
    tokio::task::yield_now().await;
    assert_cleared(&access);
    assert!(matches!(
        execute(&access, Command::Refresh { session_id }, &here()).await,
        Reply::Ended
    ));
}

#[tokio::test(start_paused = true)]
async fn an_explicit_recheck_moves_the_deadline_that_the_native_timer_follows() {
    let access = ReviewAccess::default();
    let dir = tempfile::tempdir().unwrap();
    let start = selected(&access, dir.path()).await;
    let session_id = session(execute(&access, start, &here()).await);
    tokio::time::advance(IDLE / 2).await;
    session(execute(&access, Command::Refresh { session_id }, &here()).await);
    // The first deadline passes while the session is still in use.
    tokio::time::advance(IDLE / 2).await;
    tokio::task::yield_now().await;
    assert!(matches!(
        execute(&access, Command::Status { session_id }, &here()).await,
        Reply::Active {
            remaining_ms: 30_000,
            ..
        }
    ));
    tokio::time::advance(IDLE / 2).await;
    tokio::task::yield_now().await;
    assert_cleared(&access);
}

#[tokio::test(start_paused = true)]
async fn native_expiry_works_without_a_renderer_or_further_polls() {
    let access = ReviewAccess::default();
    let dir = tempfile::tempdir().unwrap();
    let start = selected(&access, dir.path()).await;
    let session_id = session(execute(&access, start, &here()).await);
    tokio::time::advance(IDLE - Duration::from_millis(1)).await;
    assert!(matches!(
        execute(&access, Command::Status { session_id }, &here()).await,
        Reply::Active {
            remaining_ms: 1,
            ..
        }
    ));
    tokio::time::advance(Duration::from_millis(1)).await;
    tokio::task::yield_now().await;
    assert_cleared(&access);
}
