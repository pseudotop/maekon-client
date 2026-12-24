use std::sync::atomic::Ordering;

use maekon_core::config::PiiFilterLevel;
use maekon_core::consent::ConsentPermissions;
use maekon_core::models::context::WindowBounds;
use maekon_core::ports::vision::{CaptureAccess, CaptureAuthority, CaptureWindow};

use crate::capture_authority::tests::{assert_denied, permissions, Harness};

const ERP: u64 = 2;

fn window(native_id: u64, app_name: &str, title: &str) -> CaptureWindow {
    CaptureWindow {
        native_id,
        pid: 1_000 + native_id as u32,
        app_name: app_name.into(),
        title: title.into(),
        bounds: WindowBounds {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
        },
    }
}

/// The wanted window lies behind another one.
fn harness() -> Harness {
    let h = Harness::new();
    *h.observer.windows.lock().unwrap() = vec![
        window(1, "Mail.exe", "Inbox of jane.doe@example.com"),
        window(ERP, "Browser.exe", "Monthly prices"),
    ];
    h.consent.grant_consent(consent(true), 30).unwrap();
    h
}

fn consent(titles: bool) -> ConsentPermissions {
    ConsentPermissions {
        window_title_collection: titles,
        ..permissions()
    }
}

fn exclude(h: &Harness, apps: &[&str], titles: &[&str]) {
    let owned = |list: &[&str]| list.iter().map(|entry| (*entry).to_owned()).collect();
    h.config
        .update_with(|config| {
            config.privacy.excluded_apps = owned(apps);
            config.privacy.excluded_title_patterns = owned(titles);
            Ok(())
        })
        .unwrap();
}

fn retitle(h: &Harness, title: &str) {
    h.observer.windows.lock().unwrap()[1].title = title.into();
}

fn offered(h: &Harness) -> Vec<(u64, String, String)> {
    let windows = h.authority.choosable_windows().unwrap();
    let entry = |window: CaptureWindow| (window.native_id, window.app_name, window.title);
    windows.into_iter().map(entry).collect()
}

#[test]
fn the_list_keeps_its_order_and_leaves_excluded_windows_out() {
    let h = harness();
    let ids = |h: &Harness| {
        offered(h)
            .into_iter()
            .map(|(id, ..)| id)
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&h), [1, ERP]);
    exclude(&h, &["Mail.exe"], &[]);
    assert_eq!(ids(&h), [ERP]);
    exclude(&h, &[], &["*prices*"]);
    assert_eq!(ids(&h), [1]);
    // A rule still applies when the title itself may not be shown.
    h.consent.grant_consent(consent(false), 30).unwrap();
    assert_eq!(ids(&h), [1]);
}

#[test]
fn titles_in_the_list_follow_the_consent_and_the_filter() {
    let h = harness();
    let first = |h: &Harness| offered(h).swap_remove(0);
    let level = |level| {
        h.config
            .update_with(|config| {
                config.privacy.pii_filter_level = level;
                Ok(())
            })
            .unwrap();
    };
    level(PiiFilterLevel::Off);
    assert_eq!(first(&h).2, "Inbox of jane.doe@example.com");
    level(PiiFilterLevel::Basic);
    assert_eq!(first(&h).2, "Inbox of [EMAIL]");
    h.consent.grant_consent(consent(false), 30).unwrap();
    assert_eq!(first(&h), (1, "Mail.exe".into(), String::new()));
}

#[test]
fn a_permit_covers_the_chosen_window_behind_others_but_no_pixels() {
    let h = harness();
    let permit = h.authority.authorize_window(ERP).unwrap();
    for _ in 0..2 {
        permit.check(CaptureAccess::CurrentScene).unwrap();
    }
    let seen = h.observer.observations.load(Ordering::SeqCst);
    permit.check(CaptureAccess::Retain).unwrap();
    for access in [
        CaptureAccess::Acquire { display_id: 7 },
        CaptureAccess::Ocr,
        CaptureAccess::FullText,
    ] {
        assert_denied(permit.check(access), "not covered by a window permit");
    }
    assert_eq!(h.observer.observations.load(Ordering::SeqCst), seen);
    assert_eq!(permit.display_id(), None);
    let bound = permit.config_snapshot().unwrap();
    assert!(bound.vision.capture_enabled);
}

#[test]
fn an_excluded_window_is_refused_before_and_during_the_look() {
    let h = harness();
    let permit = h.authority.authorize_window(ERP).unwrap();
    retitle(&h, "Staff list");
    permit.check(CaptureAccess::CurrentScene).unwrap();

    exclude(&h, &[], &["*staff*"]);
    assert_denied(
        permit.check(CaptureAccess::CurrentScene),
        "capture policy changed",
    );
    assert_denied(h.authority.authorize_window(ERP), "chosen window excluded");
    retitle(&h, "Monthly prices");
    let permit = h.authority.authorize_window(ERP).unwrap();
    // The same window shows another page while it is being read.
    retitle(&h, "Staff list");
    assert_denied(
        permit.check(CaptureAccess::CurrentScene),
        "chosen window excluded",
    );

    exclude(&h, &["Browser.exe"], &[]);
    assert_denied(h.authority.authorize_window(ERP), "chosen window excluded");
}

#[test]
fn a_window_that_is_gone_or_belongs_to_another_process_is_refused() {
    let h = harness();
    assert_denied(h.authority.authorize_window(9), "chosen window unavailable");
    let permit = h.authority.authorize_window(ERP).unwrap();
    // A closed window's handle can return with another process.
    h.observer.windows.lock().unwrap()[1].pid += 1;
    assert_denied(
        permit.check(CaptureAccess::CurrentScene),
        "chosen window unavailable",
    );
    h.observer.windows.lock().unwrap().truncate(1);
    assert_denied(
        permit.check(CaptureAccess::CurrentScene),
        "chosen window unavailable",
    );
    h.observer.windows.lock().unwrap().clear();
    assert_denied(h.authority.authorize_window(1), "window list unavailable");
    assert_denied(h.authority.choosable_windows(), "window list unavailable");
}

#[test]
fn a_withdrawn_permission_ends_every_access_and_asks_for_no_window() {
    type Revoke = fn(&Harness);
    let revoke: [(&str, Revoke); 4] = [
        ("capture consent unavailable", |h| {
            h.consent.revoke_consent().unwrap();
        }),
        ("capture paused", |h| {
            assert!(h.authority.toggle_pause().unwrap());
        }),
        ("capture policy changed", |h| {
            h.config
                .update_with(|config| {
                    config.vision.privacy_mode = true;
                    Ok(())
                })
                .unwrap();
        }),
        ("native capture permission unavailable", |h| {
            h.observer.permitted.store(false, Ordering::SeqCst);
        }),
    ];
    for (reason, revoke) in revoke {
        let h = harness();
        let permit = h.authority.authorize_window(ERP).unwrap();
        let seen = h.observer.observations.load(Ordering::SeqCst);
        revoke(&h);
        for access in [CaptureAccess::Retain, CaptureAccess::CurrentScene] {
            assert_denied(permit.check(access), reason);
        }
        // A new grant starts with the present policy, whose refusal has its own words.
        let reason = reason.replace("policy changed", "policy disallows access");
        assert_denied(h.authority.authorize_window(ERP), &reason);
        assert_denied(h.authority.choosable_windows(), &reason);
        assert_eq!(h.observer.observations.load(Ordering::SeqCst), seen);
    }
}

#[test]
fn a_permission_that_returns_does_not_revive_the_permit() {
    let h = harness();
    let permit = h.authority.authorize_window(ERP).unwrap();
    h.observer.permitted.store(false, Ordering::SeqCst);
    assert_denied(
        h.authority.choosable_windows(),
        "native capture permission unavailable",
    );
    h.observer.permitted.store(true, Ordering::SeqCst);
    assert_denied(
        permit.check(CaptureAccess::Retain),
        "native capture permission changed",
    );
    h.authority.authorize_window(ERP).unwrap();
}

#[test]
fn a_change_while_the_windows_are_asked_is_noticed() {
    let h = harness();
    let pause_twice = |h: &Harness| {
        let authority = h.authority.clone();
        *h.observer.on_observe.lock().unwrap() = Some(Box::new(move || {
            authority.toggle_pause().unwrap();
            authority.toggle_pause().unwrap();
        }));
    };
    let permit = h.authority.authorize_window(ERP).unwrap();
    pause_twice(&h);
    assert_denied(
        permit.check(CaptureAccess::CurrentScene),
        "capture pause epoch changed",
    );
    pause_twice(&h);
    assert_denied(
        h.authority.choosable_windows(),
        "capture pause epoch changed",
    );
    pause_twice(&h);
    assert_denied(
        h.authority.authorize_window(ERP),
        "capture pause epoch changed",
    );
    h.authority.authorize_window(ERP).unwrap();
}
