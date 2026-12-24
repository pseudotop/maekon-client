use super::*;
use maekon_core::error::CoreError;
use maekon_core::ports::vision::{capture_denied, CaptureGuard};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc,
};

struct Guard(u32, Arc<AtomicBool>);
impl CaptureGuard for Guard {
    fn display_id(&self) -> Option<u32> {
        Some(self.0)
    }
    fn check(&self, _: CaptureAccess) -> Result<(), CoreError> {
        if self.1.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err(capture_denied("synthetic revocation"))
        }
    }
}

/// The same display, whose scene and text access can end separately.
#[derive(Default)]
struct Window {
    retention_lost: AtomicBool,
    scene_lost: AtomicBool,
    text_lost: AtomicBool,
}
impl Window {
    fn permit(self: &Arc<Self>) -> CapturePermit {
        CapturePermit::new(self.clone())
    }
    fn lose(&self, access: CaptureAccess) {
        match access {
            CaptureAccess::Retain => self.retention_lost.store(true, Ordering::SeqCst),
            CaptureAccess::CurrentScene => self.scene_lost.store(true, Ordering::SeqCst),
            CaptureAccess::Ocr => self.text_lost.store(true, Ordering::SeqCst),
            other => unreachable!("{other:?}"),
        }
    }
}
impl CaptureGuard for Window {
    fn display_id(&self) -> Option<u32> {
        Some(7)
    }
    fn check(&self, access: CaptureAccess) -> Result<(), CoreError> {
        let lost = match access {
            CaptureAccess::Retain => &self.retention_lost,
            CaptureAccess::CurrentScene => &self.scene_lost,
            CaptureAccess::Ocr => &self.text_lost,
            other => unreachable!("{other:?}"),
        };
        if lost.load(Ordering::SeqCst) {
            return Err(capture_denied("synthetic window closed"));
        }
        Ok(())
    }
}

fn preview(
    at: Instant,
    version: u64,
    calls: &Arc<AtomicUsize>,
    text: Option<&str>,
) -> ContextOcrSample {
    let mut signature = vec![7; 2048];
    // Alternate a small edited cell and a scrolled page, with no title input.
    signature[1024] = version;
    signature[..512].fill(version / 2);
    let counter = calls.clone();
    let output = text.map(str::to_string);
    ContextOcrSample {
        signature,
        sampled_at: at,
        reader: Box::pin(async move {
            counter.fetch_add(1, Ordering::SeqCst);
            output
                .map(Some)
                .ok_or_else(|| capture_denied("synthetic OCR failure"))
        }),
    }
}

#[tokio::test]
async fn static_hundred_ticks_only_initial_and_age_refresh() {
    let mut state = ContextOcr::new();
    let origin = CapturePermit::new(Arc::new(Guard(7, Arc::new(AtomicBool::new(true)))));
    let calls = Arc::new(AtomicUsize::new(0));
    let mut starts = Vec::new();
    let mut ages = Vec::new();
    for tick in 0..100 {
        let now = state.start + Duration::from_secs(tick);
        let sample = preview(now, 0, &calls, Some("가격 price"));
        if state
            .refresh_with_clock(sample, &origin, || {}, || true, || now)
            .await
            .is_some()
        {
            starts.push(tick);
        }
        ages.push(tick - starts.last().unwrap());
    }
    ages.sort_unstable();
    assert_eq!(starts, vec![0, 30, 60, 90]);
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    assert_eq!((ages[49], ages[94], ages[99]), (13, 28, 29));
}

#[tokio::test]
async fn same_title_edit_scroll_and_canvas_refresh_without_storage_importance() {
    let mut state = ContextOcr::new();
    let origin = CapturePermit::new(Arc::new(Guard(7, Arc::new(AtomicBool::new(true)))));
    let calls = Arc::new(AtomicUsize::new(0));
    let edits = [1, 10, 15, 21, 31, 42, 55, 64, 72, 83, 91, 97];
    let mut version = 0;
    let mut recovered = Vec::new();
    let mut invalidations = Vec::new();
    for tick in 0..100 {
        let now = state.start + Duration::from_secs(tick);
        if edits.contains(&tick) {
            version += 1;
        }
        let expected = format!("단가 {version} KRW / EA");
        let sample = preview(now, version, &calls, Some(&expected));
        let text = state
            .refresh_with_clock(
                sample,
                &origin,
                || invalidations.push(tick),
                || true,
                || now,
            )
            .await;
        if let Some(text) = text {
            assert_eq!(text, expected);
            if version != 0 {
                recovered.push((version, tick));
            }
        }
    }
    assert_eq!(calls.load(Ordering::SeqCst), 13);
    assert_eq!(recovered.len(), edits.len());
    for (i, tick) in edits.iter().enumerate() {
        assert_eq!(recovered[i].0, i as u64 + 1);
        assert!(recovered[i].1 - tick <= 4);
        assert!(invalidations.contains(tick));
    }
    assert_eq!(recovered[0].1, 5);
}

#[tokio::test]
async fn failures_do_not_refresh_and_revocation_never_polls_the_reader() {
    let mut state = ContextOcr::new();
    let enabled = Arc::new(AtomicBool::new(true));
    let calls = Arc::new(AtomicUsize::new(0));
    let origin = CapturePermit::new(Arc::new(Guard(3, enabled.clone())));
    for (tick, text) in [
        (0, Some("old")),
        (5, None),
        (10, Some("  ")),
        (11, Some("too early")),
        (15, Some("current")),
    ] {
        let now = state.start + Duration::from_secs(tick);
        let sample = preview(now, u64::from(tick > 0), &calls, text);
        let result = state
            .refresh_with_clock(sample, &origin, || {}, || true, || now)
            .await;
        assert_eq!(
            result.as_deref(),
            match tick {
                0 => Some("old"),
                15 => Some("current"),
                _ => None,
            }
        );
        let success = state
            .state
            .assessment(tick * 1000)
            .unwrap()
            .last_success
            .unwrap();
        assert_eq!(success.sampled_at_ms, if tick == 15 { 15000 } else { 0 });
    }
    let moved = CapturePermit::new(Arc::new(Guard(7, enabled.clone())));
    let now = state.start + Duration::from_secs(20);
    let sample = preview(now, 1, &calls, Some("monitor two"));
    assert_eq!(
        state
            .refresh_with_clock(sample, &moved, || {}, || true, || now)
            .await
            .as_deref(),
        Some("monitor two")
    );
    enabled.store(false, Ordering::SeqCst);
    let sample = preview(now, 3, &calls, Some("denied"));
    assert_eq!(state.refresh(sample, &moved, || {}, || true).await, None);
    assert_eq!(calls.load(Ordering::SeqCst), 5);
    assert!(state.previous.is_none());
}

#[tokio::test]
async fn equal_pixels_are_read_again_after_the_earlier_window_lost_any_access() {
    for lost in [CaptureAccess::CurrentScene, CaptureAccess::Ocr] {
        let mut state = ContextOcr::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let (earlier, later) = (Arc::new(Window::default()), Arc::new(Window::default()));
        let mut seen = Vec::new();
        for (tick, window, text) in [
            (0, &earlier, "first window"),
            (5, &earlier, "unchanged"),
            (10, &later, "second window"),
        ] {
            if tick == 10 {
                earlier.lose(lost);
            }
            let now = state.start + Duration::from_secs(tick);
            let mut outdated = false;
            let text = state
                .refresh_with_clock(
                    preview(now, 0, &calls, Some(text)),
                    &window.permit(),
                    || outdated = true,
                    || true,
                    || now,
                )
                .await;
            seen.push((outdated, text));
        }
        assert_eq!(
            seen,
            [
                (true, Some("first window".to_owned())),
                (false, None),
                (true, Some("second window".to_owned())),
            ],
            "{lost:?}"
        );
    }
}

#[tokio::test]
async fn text_is_dropped_when_the_window_loses_any_access_during_the_read() {
    for lost in [
        CaptureAccess::Retain,
        CaptureAccess::CurrentScene,
        CaptureAccess::Ocr,
    ] {
        let mut state = ContextOcr::new();
        let window = Arc::new(Window::default());
        let closing = window.clone();
        let now = state.start;
        let sample = ContextOcrSample {
            signature: vec![7; 4],
            sampled_at: now,
            reader: Box::pin(async move {
                closing.lose(lost);
                Ok(Some("read too late".to_owned()))
            }),
        };
        let text = state
            .refresh_with_clock(sample, &window.permit(), || {}, || true, || now)
            .await;
        assert_eq!(text, None, "{lost:?}");
        assert!(state.previous.is_none(), "{lost:?}");
    }
}

async fn charge_read(state: &mut ContextOcr, window: &Arc<Window>, lag_ms: u64) {
    let at = state.start;
    let sample = preview(at, 0, &Arc::new(AtomicUsize::new(0)), Some("initial"));
    let now = at + Duration::from_millis(lag_ms);
    assert_eq!(
        state
            .refresh_with_clock(sample, &window.permit(), || {}, || true, || now)
            .await
            .as_deref(),
        Some("initial")
    );
}

#[tokio::test]
async fn faster_next_preview_retries_on_a_skipped_tick_with_original_capture_time() {
    let mut state = ContextOcr::new();
    let window = Arc::new(Window::default());
    let calls = Arc::new(AtomicUsize::new(0));
    charge_read(&mut state, &window, 2300).await;
    let at = state.start;
    let captured = at + Duration::from_millis(5200);
    let sample = preview(captured, 1, &calls, Some("단가 1100"));
    let mut obsolete = false;
    let text = state
        .refresh_with_clock(
            sample,
            &window.permit(),
            || obsolete = true,
            || true,
            || at + Duration::from_millis(5800),
        )
        .await;
    assert!(obsolete);
    assert!(text.is_none());
    assert!(state
        .resume_with_clock(|| at + Duration::from_millis(7299))
        .await
        .is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    let due = at + Duration::from_millis(7300);
    let (original, origin, text) = state.resume_with_clock(|| due).await.unwrap();
    assert_eq!(original, captured);
    assert_eq!(origin.display_id(), Some(7));
    assert_eq!(text, "단가 1100");
    assert_eq!(
        state
            .state
            .assessment(7300)
            .unwrap()
            .last_success
            .unwrap()
            .sampled_at_ms,
        5200
    );
    assert!(state
        .resume_with_clock(|| due + Duration::from_secs(5))
        .await
        .is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    window.lose(CaptureAccess::Ocr);
    assert!(matches!(
        origin.check(CaptureAccess::Ocr),
        Err(CoreError::PermissionDenied { message, .. }) if message.contains("synthetic window closed")
    ));
}

#[tokio::test]
async fn regular_tick_dispatches_the_due_reader_once_without_a_new_capture() {
    let mut state = ContextOcr::new();
    // Supply a past capture sequence so the production clock can retry without a sleep.
    state.start = Instant::now() - Duration::from_secs(8);
    let window = Arc::new(Window::default());
    let calls = Arc::new(AtomicUsize::new(0));
    charge_read(&mut state, &window, 0).await;
    let captured = state.start + Duration::from_secs(1);
    let sample = preview(captured, 1, &calls, Some("latest"));
    assert!(state
        .refresh_with_clock(sample, &window.permit(), || {}, || true, || captured)
        .await
        .is_none());
    let (original, _, text) = state.resume().await.expect("the original reader is due");
    assert_eq!((original, text.as_str()), (captured, "latest"));
    assert!(state.resume().await.is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn only_the_newest_unpolled_sample_can_run_and_discard_preserves_the_budget() {
    let mut state = ContextOcr::new();
    let window = Arc::new(Window::default());
    let calls = Arc::new(AtomicUsize::new(0));
    charge_read(&mut state, &window, 0).await;
    let at = state.start;
    for (tick, text) in [(1, "discarded"), (2, "obsolete"), (4, "latest")] {
        let captured = at + Duration::from_secs(tick);
        let sample = preview(captured, tick, &calls, Some(text));
        assert!(state
            .refresh_with_clock(sample, &window.permit(), || {}, || true, || captured)
            .await
            .is_none());
        if tick == 1 {
            state.discard();
            assert!(state.pending.is_none());
        }
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let (captured, _, text) = state
        .resume_with_clock(|| at + Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(captured, at + Duration::from_secs(4));
    assert_eq!(text, "latest");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn lost_capture_or_analysis_authority_drops_the_waiting_reader_even_before_due() {
    for lost in [
        Some(CaptureAccess::Retain),
        Some(CaptureAccess::CurrentScene),
        Some(CaptureAccess::Ocr),
        None,
    ] {
        let mut state = ContextOcr::new();
        let window = Arc::new(Window::default());
        let calls = Arc::new(AtomicUsize::new(0));
        let allowed = Arc::new(AtomicBool::new(true));
        let grant = allowed.clone();
        charge_read(&mut state, &window, 0).await;
        let at = state.start;
        let now = at + Duration::from_secs(1);
        let sample = preview(now, 1, &calls, Some("private"));
        assert!(state
            .refresh_with_clock(
                sample,
                &window.permit(),
                || {},
                move || grant.load(Ordering::SeqCst),
                || now
            )
            .await
            .is_none());
        assert!(state.pending.is_some());
        if let Some(access) = lost {
            window.lose(access);
        } else {
            allowed.store(false, Ordering::SeqCst);
        }
        assert!(state.resume_with_clock(|| now).await.is_none());
        assert!(state.previous.is_none());
        assert!(state.pending.is_none());
        allowed.store(true, Ordering::SeqCst);
        assert!(state
            .resume_with_clock(|| at + Duration::from_secs(5))
            .await
            .is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn analysis_revoked_inside_a_deferred_read_suppresses_text_and_still_charges() {
    let mut state = ContextOcr::new();
    let window = Arc::new(Window::default());
    let allowed = Arc::new(AtomicBool::new(true));
    let grant = allowed.clone();
    let revoke = allowed.clone();
    charge_read(&mut state, &window, 0).await;
    let at = state.start;
    let now = at + Duration::from_secs(1);
    let sample = ContextOcrSample {
        signature: vec![1; 2048],
        sampled_at: now,
        reader: Box::pin(async move {
            revoke.store(false, Ordering::SeqCst);
            Ok(Some("private".to_owned()))
        }),
    };
    assert!(state
        .refresh_with_clock(
            sample,
            &window.permit(),
            || {},
            move || grant.load(Ordering::SeqCst),
            || now
        )
        .await
        .is_none());
    assert!(state
        .resume_with_clock(|| at + Duration::from_secs(5))
        .await
        .is_none());
    assert!(!allowed.load(Ordering::SeqCst));
    assert!(state.previous.is_none());
    let calls = Arc::new(AtomicUsize::new(0));
    let next = at + Duration::from_secs(6);
    let sample = preview(next, 2, &calls, Some("new grant"));
    assert!(state
        .refresh_with_clock(sample, &window.permit(), || {}, || true, || next)
        .await
        .is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let (_, _, text) = state
        .resume_with_clock(|| at + Duration::from_secs(10))
        .await
        .unwrap();
    assert_eq!(text, "new grant");
}

#[tokio::test]
async fn expired_reader_and_denied_replacement_cannot_resurface() {
    for reject_new in [false, true] {
        let mut state = ContextOcr::new();
        let window = Arc::new(Window::default());
        let calls = Arc::new(AtomicUsize::new(0));
        charge_read(&mut state, &window, 0).await;
        let now = state.start + Duration::from_secs(1);
        let sample = preview(now, 1, &calls, Some("obsolete"));
        assert!(state
            .refresh_with_clock(sample, &window.permit(), || {}, || true, || now)
            .await
            .is_none());
        assert!(state.pending.is_some());
        let age = if reject_new {
            let other = Arc::new(Window::default());
            other.lose(CaptureAccess::Ocr);
            let sample = preview(now, 2, &calls, Some("rejected"));
            assert!(state
                .refresh_with_clock(sample, &other.permit(), || {}, || true, || now)
                .await
                .is_none());
            4
        } else {
            30
        };
        assert!(state
            .resume_with_clock(|| now + Duration::from_secs(age))
            .await
            .is_none());
        assert!(state.pending.is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}
