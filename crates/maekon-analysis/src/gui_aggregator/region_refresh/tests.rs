use super::*;

const AUTH: Scope = Scope {
    session: 1,
    policy: 2,
};
fn spot(id: u32) -> Observation {
    Observation {
        scope: AUTH,
        target: Target {
            id: Identity {
                process: 10,
                instance: 11,
                window: 12,
                element: u64::from(id),
            },
            region: Region {
                display: 0,
                bounds: DirtyRect {
                    left: id * 20,
                    top: 10,
                    right: id * 20 + 20,
                    bottom: 20,
                },
            },
            layout: 10,
            scale_milli: 1000,
            content: 12,
        },
    }
}

fn panel() -> Refresh {
    let mut r = Refresh::default();
    r.set_scope(Some(AUTH));
    r
}

fn queue(r: &mut Refresh, at: u64, item: Observation) {
    // Two distinct demands put this stream into its active period.
    assert_eq!(r.lookup(at, item, || Some(item)), Lookup::Miss);
    assert_eq!(r.lookup(at + 1, item, || Some(item)), Lookup::Miss);
}

fn start(r: &mut Refresh, at: u64, item: Observation) -> Job {
    r.next(at, Some(60), |id| {
        assert_eq!(id, item.target.id);
        Some(item)
    })
    .unwrap()
}

fn finish(r: &mut Refresh, at: u64, job: Job, item: Observation) -> bool {
    assert_eq!(job.identity(), item.target.id);
    let Some(report) = job.run(
        at,
        || Some(item),
        |target, work| {
            assert_eq!(target, item.target);
            assert!(!work.cancelled());
            Some(GuiElementType::TextInput)
        },
    ) else {
        return false;
    };
    r.finish(at, report, || Some(item))
}

fn warmed() -> (Refresh, Observation) {
    let mut r = panel();
    let a = spot(1);
    queue(&mut r, 0, a);
    let job = start(&mut r, 25, a);
    assert!(finish(&mut r, 40, job, a));
    (r, a)
}

#[test]
fn missing_notification_never_serves_stale_content_or_another_incarnation() {
    let (mut r, a) = warmed();
    assert_eq!(
        r.lookup(41, a, || Some(a)),
        Lookup::Ready(GuiElementType::TextInput)
    );
    for mut b in [a; 2].into_iter().enumerate() {
        if b.0 == 0 {
            b.1.target.content += 1;
        } else {
            b.1.target.id.instance += 1;
        }
        let (mut cache, _) = warmed();
        assert_eq!(cache.lookup(42, a, || Some(b.1)), Lookup::Hold);
        assert_eq!(cache.lookup(43, a, || Some(a)), Lookup::Miss);
    }
    let mut newer = a;
    newer.target.content += 1;
    queue(&mut r, 44, newer);
    assert_eq!(r.lookup(45, newer, || None), Lookup::Hold);
    assert_eq!(r.lookup(46, newer, || Some(newer)), Lookup::Miss);
}

#[test]
fn adjacent_damage_reuses_structure_but_one_pixel_cancels_a_late_worker() {
    let (mut r, a) = warmed();
    let mut edge = spot(2).target.region.bounds;
    r.notify(
        42,
        1,
        Change::Damage {
            display: 0,
            rects: &[edge],
        },
    );
    assert_eq!(
        r.lookup(43, a, || Some(a)),
        Lookup::Ready(GuiElementType::TextInput)
    );
    edge.left -= 1;
    r.notify(
        50,
        2,
        Change::Damage {
            display: 0,
            rects: &[edge],
        },
    );
    assert_eq!(r.lookup(55, a, || Some(a)), Lookup::Miss);
    let job = start(&mut r, 110, a);
    let report = job
        .run(111, || Some(a), |_, _| Some(GuiElementType::Button))
        .unwrap();
    r.notify(
        120,
        3,
        Change::Damage {
            display: 0,
            rects: &[edge],
        },
    );
    assert!(!r.finish(121, report, || Some(a)));
    assert_eq!(r.lookup(125, a, || Some(a)), Lookup::Miss);
}

#[test]
fn a_revocation_and_regrant_cannot_revive_running_or_ready_entries() {
    let mut r = panel();
    let a = spot(1);
    queue(&mut r, 0, a);
    let job = start(&mut r, 25, a);
    r.set_scope(None);
    assert!(job.cancelled());
    assert_eq!(r.lookup(26, a, || Some(a)), Lookup::Hold);
    r.set_scope(Some(AUTH));
    assert!(!finish(&mut r, 27, job, a));
    queue(&mut r, 28, a);
}

#[test]
fn both_footprints_invalidate_occlusion_and_a_reused_slot_is_not_an_update() {
    for (before, after) in [
        (Some(spot(1).target.region), Some(spot(2).target.region)),
        (Some(spot(2).target.region), Some(spot(1).target.region)),
        (None, Some(spot(1).target.region)),
        (Some(spot(1).target.region), None),
    ] {
        let (mut r, a) = warmed();
        r.notify(
            60,
            2,
            Change::Lifecycle {
                subject: Subject::Process(99),
                before,
                after,
            },
        );
        queue(&mut r, 61, a);
        let job = start(&mut r, 115, a);
        assert!(finish(&mut r, 117, job, a));
    }
    for subject in [
        Subject::Process(10),
        Subject::Window {
            process: 10,
            window: 12,
        },
        Subject::Element(spot(1).target.id),
    ] {
        let far = spot(7).target.region;
        let (mut r, a) = warmed();
        r.notify(
            60,
            1,
            Change::Lifecycle {
                subject,
                before: Some(far),
                after: Some(far),
            },
        );
        queue(&mut r, 61, a);
        let mut moved = a;
        moved.target.region = far;
        moved.target.layout += 1;
        moved.target.scale_milli = 1500;
        let job = start(&mut r, 110, moved);
        assert!(finish(&mut r, 112, job, moved));
        assert_eq!(
            r.lookup(113, moved, || Some(moved)),
            Lookup::Ready(GuiElementType::TextInput)
        );
        for (before, after) in [(None, Some(far)), (Some(far), None)] {
            let (mut r, a) = warmed();
            r.notify(
                60,
                1,
                Change::Lifecycle {
                    subject,
                    before,
                    after,
                },
            );
            assert!(r.entries.is_empty());
            assert!(r.next(115, Some(60), |_| Some(a)).is_none());
        }
    }
}

#[test]
fn geometry_is_half_open_and_display_local() {
    let a = spot(3).target.region;
    let b = a.bounds;
    for region in [
        Region { display: 1, ..a },
        Region {
            display: 0,
            bounds: DirtyRect {
                left: b.right,
                right: b.right + 10,
                ..b
            },
        },
        Region {
            display: 0,
            bounds: DirtyRect {
                left: 0,
                right: b.left,
                ..b
            },
        },
        Region {
            display: 0,
            bounds: DirtyRect {
                top: b.bottom,
                bottom: b.bottom + 1,
                ..b
            },
        },
        Region {
            display: 0,
            bounds: DirtyRect {
                top: 0,
                bottom: b.top,
                ..b
            },
        },
    ] {
        assert!(!region.touches(a));
        assert!(!a.touches(region));
    }
    for bounds in [
        DirtyRect {
            left: b.right - 1,
            ..b
        },
        DirtyRect {
            right: b.left + 1,
            ..b
        },
        DirtyRect {
            top: b.bottom - 1,
            ..b
        },
        DirtyRect {
            bottom: b.top + 1,
            ..b
        },
    ] {
        let region = Region { bounds, ..a };
        assert!(region.touches(a));
        assert!(a.touches(region));
    }
}

#[test]
fn separate_slots_and_displays_survive_precise_changes() {
    let outside = spot(2).target.region;
    let (mut r, a) = warmed();
    for (n, subject) in [
        Subject::Process(5),
        Subject::Window {
            process: 10,
            window: 5,
        },
        Subject::Window {
            process: 5,
            window: 12,
        },
        Subject::Element(spot(3).target.id),
    ]
    .into_iter()
    .enumerate()
    {
        r.notify(
            60,
            n as u64,
            Change::Lifecycle {
                subject,
                before: None,
                after: Some(outside),
            },
        );
        assert_eq!(
            r.lookup(60, a, || Some(a)),
            Lookup::Ready(GuiElementType::TextInput)
        );
    }
    r.notify(
        65,
        4,
        Change::Damage {
            display: 8,
            rects: &[a.target.region.bounds],
        },
    );
    assert_eq!(
        r.lookup(65, a, || Some(a)),
        Lookup::Ready(GuiElementType::TextInput)
    );
}

#[test]
fn gaps_reordering_and_unobservable_extents_forget_all_interest() {
    let empty = Change::Damage {
        display: 0,
        rects: &[],
    };
    for (first, next) in [(5, 3), (5, 7), (u64::MAX, 0)] {
        let (mut r, a) = warmed();
        r.notify(50, first, empty);
        r.notify(51, next, empty);
        assert!(r.entries.is_empty());
        queue(&mut r, 60, a);
    }
    let invalid = Region {
        display: 0,
        bounds: DirtyRect::default(),
    };
    let too_many = [spot(2).target.region.bounds; 65];
    for change in [
        Change::Unknown,
        Change::Lifecycle {
            subject: Subject::Process(5),
            before: None,
            after: None,
        },
        Change::Lifecycle {
            subject: Subject::Process(5),
            before: Some(invalid),
            after: None,
        },
        Change::Lifecycle {
            subject: Subject::Process(5),
            before: None,
            after: Some(invalid),
        },
        Change::Damage {
            display: 0,
            rects: &[invalid.bounds],
        },
        Change::Damage {
            display: 0,
            rects: &too_many,
        },
    ] {
        let (mut r, a) = warmed();
        r.notify(42, 1, change);
        assert!(r.entries.is_empty());
        queue(&mut r, 43, a);
    }
    let (mut r, a) = warmed();
    for seq in [5, 5, 6] {
        r.notify(
            50,
            seq,
            Change::Damage {
                display: 0,
                rects: &too_many[..64],
            },
        );
        assert_eq!(
            r.lookup(50, a, || Some(a)),
            Lookup::Ready(GuiElementType::TextInput)
        );
    }
}

#[test]
fn duplicates_coalesce_pressure_preempts_and_dropped_work_releases_the_slot() {
    let a = spot(1);
    let mut r = panel();
    queue(&mut r, 0, a);
    let change = Change::Damage {
        display: 0,
        rects: &[a.target.region.bounds],
    };
    for at in 1..=40 {
        r.notify(at, at / 2, change);
        assert!(r.next(at, Some(1), |_| panic!("during burst")).is_none());
    }
    assert_eq!(r.entries.len(), 1);
    assert!(r.next(64, Some(70), |_| panic!("not quiet")).is_none());
    assert!(r.next(65, Some(0), |_| panic!("no budget")).is_none());
    let first = start(&mut r, 65, a);
    r.notify(
        66,
        21,
        Change::Damage {
            display: 0,
            rects: &[spot(2).target.region.bounds],
        },
    );
    assert!(!first.cancelled());
    assert!(r.next(67, None, |_| panic!("under pressure")).is_none());
    assert!(first.cancelled());
    assert!(r.next(145, Some(5), |_| panic!("still running")).is_none());
    drop(first);
    let second = start(&mut r, 145, a);
    let b = spot(2);
    queue(&mut r, 146, b);
    assert!(second.cancelled());
    drop(second);
    assert!(r
        .next(224, Some(60), |_| panic!("frequency bound"))
        .is_none());
    let third = start(&mut r, 225, a);
    drop(r);
    assert!(third.cancelled());
}

#[test]
fn worker_and_completion_require_independent_live_observations() {
    let a = spot(1);
    let b = spot(2);
    let mut stale = a;
    stale.target.content += 1;
    for changed in [Some(b), None, Some(stale)] {
        let mut r = panel();
        queue(&mut r, 0, a);
        let job = start(&mut r, 25, a);
        assert!(job.run(26, || changed, |_, _| panic!("not live")).is_none());
        let job = start(&mut r, 105, a);
        let report = job
            .run(106, || Some(a), |_, _| Some(GuiElementType::Button))
            .unwrap();
        assert!(!r.finish(107, report, || changed));
        queue(&mut r, 108, a);
    }
    let mut r = panel();
    queue(&mut r, 0, a);
    let job = start(&mut r, 25, a);
    assert!(job.run(30, || Some(a), |_, _| None).is_none());
    let job = start(&mut r, 105, a);
    let report = job
        .run(106, || Some(a), |_, _| Some(GuiElementType::Button))
        .unwrap();
    let mut other = panel();
    queue(&mut other, 0, a);
    let other_job = start(&mut other, 105, a);
    assert!(!other.finish(107, report, || Some(a)));
    assert!(finish(&mut other, 108, other_job, a));
}

#[test]
fn authorization_changes_or_invalid_geometry_cannot_prepare_a_region() {
    let a = spot(1);
    let mut session = a;
    session.scope.session += 1;
    let mut policy = a;
    policy.scope.policy += 1;
    let mut bad_scale = a;
    bad_scale.target.scale_milli = 0;
    let mut bad_area = a;
    bad_area.target.region.bounds = DirtyRect::default();
    for invalid in [session, policy, bad_scale, bad_area] {
        let mut r = panel();
        assert_eq!(r.lookup(0, invalid, || Some(invalid)), Lookup::Hold);
        assert!(r.entries.is_empty());
        queue(&mut r, 1, a);
        assert!(r.next(26, Some(60), |_| Some(invalid)).is_none());
        assert!(r.entries.is_empty());
    }
    for denied in [None, Some(spot(9))] {
        let mut r = panel();
        queue(&mut r, 1, a);
        assert!(r.next(26, Some(60), |_| denied).is_none());
        assert!(r.entries.is_empty());
    }
    for changed in [policy, session] {
        let (mut cache, _) = warmed();
        cache.set_scope(Some(AUTH));
        assert_eq!(
            cache.lookup(50, a, || Some(a)),
            Lookup::Ready(GuiElementType::TextInput)
        );
        cache.set_scope(Some(changed.scope));
        assert!(cache.entries.is_empty());
        queue(&mut cache, 60, changed);
    }
}

#[test]
fn capacity_and_expiry_are_not_extended_by_hits() {
    let (mut r, a) = warmed();
    assert_eq!(
        r.lookup(1499, a, || Some(a)),
        Lookup::Ready(GuiElementType::TextInput)
    );
    queue(&mut r, 1500, a);
    let mut r = panel();
    for id in 1..=32 {
        assert_eq!(r.lookup(0, spot(id), || Some(spot(id))), Lookup::Miss);
    }
    assert_eq!(r.lookup(1, a, || Some(a)), Lookup::Miss);
    assert_eq!(r.lookup(1, spot(33), || Some(spot(33))), Lookup::Miss);
    assert_eq!(r.entries.len(), 32);
    assert!(r.entries.iter().any(|e| e.target == a.target));
    assert!(!r.entries.iter().any(|e| e.target == spot(2).target));
    let job = start(&mut r, 1499, spot(3));
    assert_eq!(job.0.deadline, 1500);
    r.notify(
        1500,
        1,
        Change::Damage {
            display: 1,
            rects: &[],
        },
    );
    assert!(job.cancelled());
    assert_eq!(r.entries.len(), 1);
}

#[test]
fn a_worker_is_cancelled_at_the_deadline_or_on_clock_regression() {
    let a = spot(1);
    let empty = Change::Damage {
        display: 0,
        rects: &[],
    };
    for (budget, deadline) in [(1, 26), (100, 105), (15, 40)] {
        let mut r = panel();
        queue(&mut r, 0, a);
        let job = r.next(25, Some(budget), |_| Some(a)).unwrap();
        r.notify(deadline - 1, 1, empty);
        assert!(!job.cancelled());
        r.notify(deadline, 2, empty);
        assert!(job.cancelled());
        assert!(job
            .run(deadline, || panic!("cancelled"), |_, _| panic!("expired"))
            .is_none());
    }
    for when in [24, 85] {
        let mut r = panel();
        queue(&mut r, 0, a);
        let job = start(&mut r, 25, a);
        assert!(job
            .run(when, || panic!("expired"), |_, _| panic!("expired"))
            .is_none());
    }
    let mut r = panel();
    queue(&mut r, 0, a);
    let job = start(&mut r, 25, a);
    let report = job
        .run(27, || Some(a), |_, _| Some(GuiElementType::Button))
        .unwrap();
    assert!(!r.finish(26, report, || Some(a)));
    let job = start(&mut r, 105, a);
    r.notify(104, 3, empty);
    assert!(job.cancelled());
    assert!(r.sequence.is_none());
    assert_eq!(r.lookup(106, a, || Some(a)), Lookup::Hold);
    assert!(r.next(200, Some(10), |_| panic!("denied")).is_none());
}

#[test]
fn revocation_during_revalidation_prevents_analysis() {
    let a = spot(1);
    let mut r = panel();
    queue(&mut r, 0, a);
    let job = start(&mut r, 25, a);
    assert!(job
        .run(
            26,
            || {
                r.set_scope(None);
                Some(a)
            },
            |_, _| panic!("revoked during lookup")
        )
        .is_none());
}

#[test]
fn sparse_interest_and_duplicate_timestamps_do_not_launch_a_worker() {
    let a = spot(1);
    let mut cache = panel();
    for at in [0, 1500, 3000] {
        assert_eq!(cache.lookup(at, a, || Some(a)), Lookup::Miss);
        assert_eq!(cache.lookup(at, a, || Some(a)), Lookup::Miss);
        assert!(cache.next(at + 25, Some(50), |_| Some(a)).is_none());
    }
    let b = spot(2);
    assert_eq!(cache.lookup(3030, b, || Some(b)), Lookup::Miss);
    let job = start(&mut cache, 3030, a);
    assert!(finish(&mut cache, 3035, job, a));
    assert!(cache.next(4500, Some(20), |_| Some(b)).is_none());
    cache.set_scope(None);
    cache.set_scope(Some(AUTH));
    assert_eq!(cache.lookup(4501, b, || Some(b)), Lookup::Miss);
    assert!(cache.next(4530, Some(20), |_| Some(b)).is_none());
}
