use super::*;
use std::sync::Barrier;

const REVIEW: Policy<'static> = Policy {
    surface: Surface::Review(REVIEW_WINDOW),
    version: POLICY_VERSION,
};
const OWNER: Owner = Owner {
    session: Uuid::from_u128(1),
    source: Source {
        attempt: Uuid::from_u128(2),
        selection: Uuid::from_u128(3),
    },
};

#[test]
fn no_consent_or_untrusted_surface_never_issues_a_permit() {
    let now = Instant::now();
    let mut live = LiveSession::default();
    assert!(live.begin(OWNER.session, REVIEW, now, true).is_none());
    for policy in [
        Policy {
            surface: Surface::Unknown,
            ..REVIEW
        },
        Policy {
            surface: Surface::Locked,
            ..REVIEW
        },
        Policy {
            surface: Surface::Sensitive,
            ..REVIEW
        },
        Policy {
            surface: Surface::Review("other"),
            ..REVIEW
        },
        Policy {
            surface: Surface::Confirmation("other"),
            ..REVIEW
        },
        Policy {
            version: POLICY_VERSION + 1,
            ..REVIEW
        },
    ] {
        assert!(live.start(OWNER, policy, now).is_none());
        let work = live.start(OWNER, REVIEW, now).unwrap();
        assert!(live.publish(work, policy, now).is_none());
        assert!(live.owner().is_none());
        assert!(live.deadline().is_none());
        assert!(live.status(OWNER.session, REVIEW, now).is_none());
    }
}

#[test]
fn frames_and_publication_do_not_extend_idle_and_the_deadline_is_exclusive() {
    let start = Instant::now();
    let mut live = LiveSession::default();
    let first = live.start(OWNER, REVIEW, start).unwrap();
    assert_eq!(live.deadline(), Some(start + IDLE));
    let before = start + IDLE - Duration::from_nanos(1);
    assert_eq!(
        live.publish(first, REVIEW, before),
        Some(Duration::from_nanos(1))
    );
    let pending = live.begin(OWNER.session, REVIEW, before, false).unwrap();
    // Even a delayed timer cannot allow a new block to be read at the deadline.
    assert!(pending.may_read(move || before)());
    assert!(!pending.may_read(move || start + IDLE)());
    assert!(live.begin(OWNER.session, REVIEW, before, true).is_none());
    assert!(live.publish(pending, REVIEW, start + IDLE).is_none());
    assert!(live
        .begin(
            OWNER.session,
            REVIEW,
            start + IDLE + Duration::from_nanos(1),
            true
        )
        .is_none());
    assert!(live.owner().is_none());
}

#[test]
fn refreshing_and_inline_confirmation_never_move_absolute_expiry() {
    let start = Instant::now();
    let mut live = LiveSession::default();
    let first = live.start(OWNER, REVIEW, start).unwrap();
    let confirmation = Policy {
        surface: Surface::Confirmation(REVIEW_WINDOW),
        ..REVIEW
    };
    assert_eq!(live.publish(first, confirmation, start), Some(IDLE));
    for seconds in [59, 118, 177, 236, 295] {
        let now = start + Duration::from_secs(seconds);
        let read = live.begin(OWNER.session, REVIEW, now, true).unwrap();
        assert_eq!(
            live.publish(read, REVIEW, now),
            Some(IDLE.min(start + MAX_LIFETIME - now))
        );
    }
    let end = start + MAX_LIFETIME;
    assert_eq!(live.deadline(), Some(end));
    assert_eq!(
        live.status(OWNER.session, REVIEW, end - Duration::from_nanos(1)),
        Some(Duration::from_nanos(1))
    );
    assert!(live.begin(OWNER.session, REVIEW, end, true).is_none());
    assert!(live
        .status(OWNER.session, REVIEW, end + Duration::from_secs(1))
        .is_none());
}

#[test]
fn generation_rejects_a_late_publication_even_if_the_id_is_reused() {
    let mut live = LiveSession::default();
    let now = Instant::now();
    let a = live.start(OWNER, REVIEW, now).unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let worker_gate = barrier.clone();
    let worker = std::thread::spawn(move || {
        worker_gate.wait();
        assert!(a.cancelled());
        a
    });
    let weak = Arc::downgrade(live.active.as_ref().unwrap().job.as_ref().unwrap());
    assert!(live.stop(OWNER.session) == Some(OWNER.source));
    assert!(live.stop(OWNER.session).is_none());
    assert!(live.active.is_none());
    assert_eq!(weak.strong_count(), 1);
    let replacement = Owner {
        source: Source {
            selection: Uuid::from_u128(4),
            ..OWNER.source
        },
        ..OWNER
    };
    let b = live.start(replacement, REVIEW, now).unwrap();
    barrier.wait();
    let late = worker.join().unwrap();
    assert!(live.publish(late, REVIEW, now).is_none());
    assert!(weak.upgrade().is_none());
    assert!(live.owner() == Some(replacement));
    assert!(live.publish(b, REVIEW, now).is_some());
    assert!(live.active.as_ref().unwrap().job.is_none());
}

#[test]
fn revocation_and_late_stop_are_scoped_and_idempotent() {
    let now = Instant::now();
    let mut live = LiveSession::default();
    let job = live.start(OWNER, REVIEW, now).unwrap();
    assert!(live.start(OWNER, REVIEW, now).is_none());
    let locked = Policy {
        surface: Surface::Locked,
        ..REVIEW
    };
    assert!(live.status(OWNER.session, locked, now).is_none());
    assert!(job.cancelled());
    let replacement = Owner {
        session: Uuid::from_u128(5),
        ..OWNER
    };
    let next = live.start(replacement, REVIEW, now).unwrap();
    assert!(live.stop(OWNER.session).is_none());
    assert!(live.status(OWNER.session, locked, now).is_none());
    assert!(!next.cancelled());
    drop(live);
    assert!(next.cancelled());
    assert!(LiveSession::default().owner().is_none());
}

#[test]
fn only_the_review_window_under_the_current_policy_allows_review() {
    for (surface, version, allowed) in [
        (Surface::Review(REVIEW_WINDOW), POLICY_VERSION, true),
        (Surface::Confirmation(REVIEW_WINDOW), POLICY_VERSION, true),
        (Surface::Review("overlay"), POLICY_VERSION, false),
        (Surface::Confirmation("overlay"), POLICY_VERSION, false),
        (Surface::Review(REVIEW_WINDOW), POLICY_VERSION + 1, false),
        (Surface::Sensitive, POLICY_VERSION, false),
        (Surface::Locked, POLICY_VERSION, false),
        (Surface::Unknown, POLICY_VERSION, false),
    ] {
        assert_eq!(Policy { surface, version }.allows_review(), allowed);
    }
}

const ERP: u64 = 40;

fn on(surface: Surface<'static>) -> Policy<'static> {
    Policy { surface, ..REVIEW }
}

/// A session whose first read is published.
fn running(now: Instant) -> LiveSession {
    let mut live = LiveSession::default();
    let work = live.start(OWNER, REVIEW, now).unwrap();
    assert_eq!(live.publish(work, REVIEW, now), Some(IDLE));
    live
}

#[test]
fn a_chosen_window_joins_the_review_window_and_no_other_does() {
    let now = Instant::now();
    let session = OWNER.session;
    for (surface, allowed) in [
        (Surface::Review(REVIEW_WINDOW), true),
        (Surface::Confirmation(REVIEW_WINDOW), true),
        (Surface::Chosen(ERP), true),
        (Surface::Switching, true),
        (Surface::Chosen(ERP + 1), false),
        (Surface::Review("overlay"), false),
        (Surface::Sensitive, false),
        (Surface::Locked, false),
        (Surface::Unknown, false),
    ] {
        let mut live = running(now);
        assert_eq!(live.chosen(), None);
        assert_eq!(live.choose_window(session, ERP, REVIEW, now), Some(IDLE));
        assert_eq!(live.chosen(), Some(ERP));
        let status = live.status(session, on(surface), now);
        assert_eq!(status.is_some(), allowed);
        assert_eq!(live.owner().is_some(), allowed);
        assert_eq!(live.chosen().is_some(), allowed);

        let mut live = running(now);
        live.choose_window(session, ERP, REVIEW, now).unwrap();
        let outdated = Policy {
            version: POLICY_VERSION + 1,
            ..on(surface)
        };
        assert_eq!(live.status(session, outdated, now), None);
    }
    // Without a choice, neither the other window nor the way there belongs to the session.
    for surface in [Surface::Chosen(ERP), Surface::Switching] {
        let mut live = running(now);
        assert_eq!(live.status(session, on(surface), now), None);
        assert!(live.owner().is_none());
    }
}

#[test]
fn a_window_is_chosen_only_in_the_review_window_and_for_the_running_session() {
    let now = Instant::now();
    let session = OWNER.session;
    let mut live = running(now);
    let other = Uuid::from_u128(9);
    assert_eq!(live.choose_window(other, ERP, REVIEW, now), None);
    assert_eq!(live.choose_window(session, 0, REVIEW, now), None);
    assert_eq!(live.chosen(), None);
    live.choose_window(session, ERP, REVIEW, now).unwrap();
    // In the chosen window the session goes on, but it cannot be turned to a third one.
    let there = on(Surface::Chosen(ERP));
    assert_eq!(live.choose_window(session, 41, there, now), None);
    assert_eq!(live.chosen(), Some(ERP));
    assert_eq!(live.choose_window(session, 41, REVIEW, now), Some(IDLE));
    assert_eq!(live.chosen(), Some(41));
    assert_eq!(live.status(session, there, now), None);
}

#[test]
fn switching_windows_may_not_take_long() {
    let start = Instant::now();
    let session = OWNER.session;
    let mut live = running(start);
    live.choose_window(session, ERP, REVIEW, start).unwrap();
    let at = |seconds| start + Duration::from_secs(seconds);
    let switching = on(Surface::Switching);
    let there = on(Surface::Chosen(ERP));
    // Each arrival starts the time anew.
    for (seconds, policy) in [
        (1, switching),
        (5, switching),
        (6, there),
        (7, switching),
        (11, switching),
        (12, REVIEW),
        (13, switching),
    ] {
        assert!(live.status(session, policy, at(seconds)).is_some());
    }
    let last = at(13) + SWITCHING - Duration::from_nanos(1);
    assert!(live.status(session, switching, last).is_some());
    assert_eq!(live.status(session, switching, at(13) + SWITCHING), None);
    assert!(live.owner().is_none());
}

#[test]
fn only_a_choice_starts_the_idle_time_again_and_never_the_lifetime() {
    let start = Instant::now();
    let session = OWNER.session;
    let at = |seconds| start + Duration::from_secs(seconds);
    let there = on(Surface::Chosen(ERP));
    let mut live = running(start);
    live.choose_window(session, ERP, REVIEW, at(30)).unwrap();
    assert_eq!(live.deadline(), Some(at(90)));
    live.status(session, there, at(60)).unwrap();
    assert_eq!(live.deadline(), Some(at(90)));
    for seconds in [80, 130, 180, 230] {
        assert_eq!(live.used(session, there, at(seconds)), Some(IDLE));
    }
    assert_eq!(live.used(session, there, at(280)), Some(at(300) - at(280)));
    assert_eq!(live.used(session, there, at(300)), None);
    assert!(live.owner().is_none());

    let mut live = running(start);
    assert_eq!(live.used(Uuid::from_u128(9), REVIEW, at(1)), None);
    assert_eq!(live.used(session, on(Surface::Locked), at(1)), None);
    assert!(live.owner().is_none());
}

#[test]
fn a_refused_start_issues_nothing_and_spends_no_generation() {
    let now = Instant::now();
    let source = OWNER.source;
    let nil = Uuid::nil();
    let locked = Policy {
        surface: Surface::Locked,
        ..REVIEW
    };
    for (session, attempt, selection, policy, generation) in [
        (nil, source.attempt, source.selection, REVIEW, 0),
        (OWNER.session, nil, source.selection, REVIEW, 0),
        (OWNER.session, source.attempt, nil, REVIEW, 0),
        (OWNER.session, source.attempt, source.selection, locked, 0),
        // With no generation left, a late permit could no longer be told apart from a new one.
        (
            OWNER.session,
            source.attempt,
            source.selection,
            REVIEW,
            u64::MAX,
        ),
    ] {
        let mut live = LiveSession {
            generation,
            active: None,
        };
        let owner = Owner {
            session,
            source: Source { attempt, selection },
        };
        assert!(live.start(owner, policy, now).is_none());
        assert!(live.owner().is_none());
        assert_eq!(live.generation, generation);
    }
    assert!(LiveSession::default().start(OWNER, REVIEW, now).is_some());
}

#[test]
fn active_generation_is_positive_unique_and_bound_to_the_active_session_id() {
    let now = Instant::now();
    let mut live = LiveSession::default();
    assert_eq!(live.active_generation(OWNER.session), None);
    live.start(OWNER, REVIEW, now).expect("first start");
    assert_eq!(live.active_generation(OWNER.session), Some(1));
    assert_eq!(live.active_generation(Uuid::from_u128(99)), None);
    live.stop(OWNER.session).expect("stop first session");
    assert_eq!(live.active_generation(OWNER.session), None);

    let second = Owner {
        session: Uuid::from_u128(42),
        source: OWNER.source,
    };
    live.start(second, REVIEW, now).expect("second start");
    assert_eq!(live.active_generation(OWNER.session), None);
    assert_eq!(live.active_generation(second.session), Some(2));
}
