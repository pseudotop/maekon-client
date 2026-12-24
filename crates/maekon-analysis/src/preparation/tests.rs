use super::*;
use std::time::Duration;

const FIRST: Option<Scope> = Some(Scope {
    session: 1,
    policy: 2,
});

const fn offer() -> Offer {
    Offer {
        resident: false,
        bytes: 50,
        latency: Duration::from_millis(7),
    }
}

const fn budget() -> Budget {
    Budget {
        spare_bytes: 50,
        idle_for: Duration::from_millis(10),
        on_power_budget: true,
    }
}

struct Loaded(Reader, usize);
impl LocalResource for Loaded {
    fn reader(&self) -> Reader {
        self.0
    }
    fn bytes(&self) -> usize {
        self.1
    }
}

type Slot = Preparation<Loaded>;

fn visit(slot: &mut Slot, now: Instant, activity: Activity, reader: Reader) -> Option<Reader> {
    slot.demand(now, FIRST, activity, reader).map(|item| item.0)
}

fn cycle(slot: &mut Slot, now: Instant, repeats: usize) {
    for _ in 0..repeats {
        visit(slot, now, Activity::Compose, Reader::Korean);
        visit(slot, now, Activity::Calculate, Reader::Digits);
    }
}

fn begin(slot: &mut Slot, now: Instant) -> Option<Job> {
    slot.begin(now, FIRST, budget(), |_| Some(offer()))
}

fn trained(now: Instant) -> Slot {
    let mut slot = Slot::default();
    cycle(&mut slot, now, 6);
    slot
}

#[test]
fn observations_precede_every_hint_and_only_requested_resources_can_leave() {
    let now = Instant::now();
    let mut slot = Slot::default();
    cycle(&mut slot, now, 4);
    assert!(begin(&mut slot, now).is_none());
    cycle(&mut slot, now, 1);
    assert!(begin(&mut slot, now).is_none());
    cycle(&mut slot, now, 1);
    let job = begin(&mut slot, now).expect("support and two prior correct forecasts");
    assert_eq!(job.reader(), Reader::Korean);
    assert!(begin(&mut slot, now).is_none());
    let at = now + Duration::from_millis(7);
    assert!(slot.finish(at, FIRST, budget(), job, Some(Loaded(Reader::Korean, 50))));
    assert!(begin(&mut slot, at).is_none());
    assert_eq!(
        visit(&mut slot, at, Activity::Compose, Reader::Korean),
        Some(Reader::Korean)
    );
    assert_eq!(
        visit(&mut slot, at, Activity::Compose, Reader::Korean),
        None
    );
}

#[test]
fn second_order_history_disambiguates_a_common_middle_step() {
    let now = Instant::now();
    let mut slot = Slot::default();
    for _ in 0..6 {
        for (a, r) in [
            (Activity::Compose, Reader::Korean),
            (Activity::Review, Reader::Latin),
            (Activity::Calculate, Reader::Digits),
            (Activity::Review, Reader::Latin),
        ] {
            visit(&mut slot, now, a, r);
        }
    }
    let job = begin(&mut slot, now).expect("recent pair");
    assert_eq!(job.reader(), Reader::Korean);
    visit(&mut slot, now, Activity::Compose, Reader::Korean);
    assert!(job.cancelled(now));
    drop(job);
    visit(&mut slot, now, Activity::Review, Reader::Latin);
    assert_eq!(
        begin(&mut slot, now).map(|j| j.reader()),
        Some(Reader::Digits)
    );
}

#[test]
fn two_possible_next_steps_can_share_a_reader() {
    let now = Instant::now();
    for (alternative, expected) in [
        (Reader::Digits, Some(Reader::Digits)),
        (Reader::Latin, None),
    ] {
        let mut slot = Slot::default();
        for i in 0..12 {
            visit(&mut slot, now, Activity::Compose, Reader::Korean);
            visit(&mut slot, now, Activity::Review, Reader::Latin);
            if i % 2 == 0 {
                visit(&mut slot, now, Activity::Calculate, Reader::Digits);
            } else {
                visit(&mut slot, now, Activity::Confirm, alternative);
            }
        }
        visit(&mut slot, now, Activity::Compose, Reader::Korean);
        visit(&mut slot, now, Activity::Review, Reader::Latin);
        assert_eq!(begin(&mut slot, now).map(|j| j.reader()), expected);
    }
}

#[test]
fn demand_interrupts_a_job_without_waiting_for_the_worker() {
    let now = Instant::now();
    let mut slot = trained(now);
    let job = begin(&mut slot, now).expect("start");
    assert_eq!(
        visit(&mut slot, now, Activity::Compose, Reader::Korean),
        None
    );
    assert!(job.cancelled(now));
    assert!(begin(&mut slot, now).is_none());
    assert!(!slot.finish(now, FIRST, budget(), job, Some(Loaded(Reader::Korean, 50))));
    assert_eq!(
        begin(&mut slot, now).map(|j| j.reader()),
        Some(Reader::Digits)
    );
}

#[test]
fn a_miss_cannot_select_the_reader_and_subsequent_hints_pause() {
    let now = Instant::now();
    let mut slot = trained(now);
    let job = begin(&mut slot, now).expect("start");
    assert!(slot.finish(now, FIRST, budget(), job, Some(Loaded(Reader::Korean, 10))));
    assert_eq!(
        visit(&mut slot, now, Activity::Compose, Reader::Latin),
        None
    );
    assert!(begin(&mut slot, now).is_none());
    visit(&mut slot, now, Activity::Calculate, Reader::Digits);
    assert!(begin(&mut slot, now).is_none());
    cycle(&mut slot, now, 6);
    assert!(begin(&mut slot, now).is_some());
}

#[test]
fn a_job_predicted_to_finish_at_the_expiry_cannot_be_used() {
    let now = Instant::now();
    let mut slot = trained(now);
    let deadline = budget().idle_for;
    let same = Offer {
        latency: deadline,
        ..offer()
    };
    assert!(slot.begin(now, FIRST, budget(), |_| Some(same)).is_none());
    let within = Offer {
        latency: deadline - Duration::from_nanos(1),
        ..offer()
    };
    let job = slot
        .begin(now, FIRST, budget(), |_| Some(within))
        .expect("just in time");
    assert!(slot.finish(
        now + within.latency,
        FIRST,
        budget(),
        job,
        Some(Loaded(Reader::Korean, 50))
    ));
}

#[test]
fn only_an_active_forecast_miss_extends_the_cooldown() {
    let now = Instant::now();
    let end = now + budget().idle_for;
    for (at, stopped, cooldown) in [
        (end - Duration::from_nanos(1), false, PAUSE),
        (end - Duration::from_nanos(1), true, 0),
        (end, false, 0),
        (end + Duration::from_nanos(1), false, 0),
    ] {
        let mut slot = trained(now);
        let job = begin(&mut slot, now).expect("start");
        if stopped {
            slot.stop();
        }
        assert_eq!(visit(&mut slot, at, Activity::Review, Reader::Latin), None);
        assert!(job.cancelled(at));
        assert_eq!(slot.pause, cooldown);
    }
}

#[test]
fn only_installed_cold_resources_within_budget_can_start() {
    let now = Instant::now();
    for candidate in [
        None,
        Some(Offer {
            resident: true,
            ..offer()
        }),
        Some(Offer {
            bytes: 51,
            ..offer()
        }),
        Some(Offer {
            bytes: 0,
            ..offer()
        }),
        Some(Offer {
            latency: Duration::from_millis(11),
            ..offer()
        }),
        Some(Offer {
            latency: Duration::ZERO,
            ..offer()
        }),
    ] {
        assert!(trained(now)
            .begin(now, FIRST, budget(), |_| candidate)
            .is_none());
    }
    for limited in [
        Budget {
            on_power_budget: false,
            ..budget()
        },
        Budget {
            spare_bytes: 49,
            ..budget()
        },
        Budget {
            idle_for: Duration::from_millis(6),
            ..budget()
        },
    ] {
        assert!(trained(now)
            .begin(now, FIRST, limited, |_| Some(offer()))
            .is_none());
    }
}

#[test]
fn revocation_new_scope_or_shutdown_drops_history_and_both_slot_states() {
    let now = Instant::now();
    for changed in [
        None,
        Some(Scope {
            session: 2,
            policy: 2,
        }),
        Some(Scope {
            session: 1,
            policy: 3,
        }),
    ] {
        let mut slot = trained(now);
        let job = begin(&mut slot, now).expect("start");
        slot.update(now, changed, budget());
        assert!(job.cancelled(now));
        assert!(!slot.finish(now, FIRST, budget(), job, Some(Loaded(Reader::Korean, 45))));
        assert!(begin(&mut slot, now).is_none());
        let mut ready = trained(now);
        let job = begin(&mut ready, now).expect("start");
        assert!(ready.finish(now, FIRST, budget(), job, Some(Loaded(Reader::Korean, 50))));
        assert!(ready
            .demand(now, changed, Activity::Compose, Reader::Korean)
            .is_none());
        assert!(begin(&mut ready, now).is_none());
    }
    let mut slot = trained(now);
    let job = begin(&mut slot, now).expect("start");
    drop(slot);
    assert!(job.cancelled(now));
}

#[test]
fn a_worker_cannot_publish_after_expiry_or_across_instances() {
    let now = Instant::now();
    let mut slot = trained(now);
    let job = begin(&mut slot, now).expect("start");
    let end = now + budget().idle_for;
    assert!(job.cancelled(end));
    assert!(!slot.finish(end, FIRST, budget(), job, Some(Loaded(Reader::Korean, 50))));
    let mut a = trained(now);
    let mut b = trained(now);
    let a_job = begin(&mut a, now).expect("first");
    let b_job = begin(&mut b, now).expect("second");
    assert!(!b.finish(
        now,
        FIRST,
        budget(),
        a_job,
        Some(Loaded(Reader::Korean, 50))
    ));
    assert!(b.finish(
        now,
        FIRST,
        budget(),
        b_job,
        Some(Loaded(Reader::Korean, 50))
    ));
    assert!(visit(
        &mut b,
        now + Duration::from_secs(60),
        Activity::Compose,
        Reader::Korean
    )
    .is_none());
}

#[test]
fn invalid_handles_pressure_and_clock_reversal_discard_speculative_work() {
    let now = Instant::now();
    for result in [
        None,
        Some(Loaded(Reader::Latin, 10)),
        Some(Loaded(Reader::Korean, 51)),
        Some(Loaded(Reader::Korean, 0)),
    ] {
        let mut slot = trained(now);
        let job = begin(&mut slot, now).expect("start");
        assert!(!slot.finish(now, FIRST, budget(), job, result));
        assert_eq!(
            visit(&mut slot, now, Activity::Compose, Reader::Korean),
            None
        );
    }
    for (at, cap) in [
        (
            now,
            Budget {
                spare_bytes: 49,
                ..budget()
            },
        ),
        (
            now,
            Budget {
                on_power_budget: false,
                ..budget()
            },
        ),
        (now - Duration::from_nanos(1), budget()),
    ] {
        let mut slot = trained(now);
        let job = begin(&mut slot, now).expect("start");
        slot.update(at, FIRST, cap);
        assert!(job.cancelled(at));
        let mut ready = trained(now);
        let job = begin(&mut ready, now).expect("start");
        assert!(ready.finish(now, FIRST, budget(), job, Some(Loaded(Reader::Korean, 50))));
        ready.update(at, FIRST, cap);
        assert_eq!(
            visit(&mut ready, now, Activity::Compose, Reader::Korean),
            None
        );
    }
}
