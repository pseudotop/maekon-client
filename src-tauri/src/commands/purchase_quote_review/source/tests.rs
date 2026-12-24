use super::super::{fixtures, handle_request, refused_origin, selection, ReviewRequest};
use super::*;
use serde_json::json;

async fn request(access: &ReviewAccess, req: ReviewRequest) -> ReviewResponse {
    handle_request(access, req, |_, _| async { panic!("unexpected picker") }).await
}

#[test]
fn only_main_may_select_or_recheck_a_source_and_the_renderer_cannot_supply_evidence() {
    let id = Uuid::new_v4();
    for valid in [
        json!({"action":"select_for_guidance","attempt_id":id}),
        json!({"action":"choose_price","attempt_id":id,"row_index":0}),
        json!({"action":"recheck_price","attempt_id":id,"source_id":Uuid::new_v4()}),
        json!({"action":"guidance","command":{"action":"status","session_id":Uuid::new_v4()}}),
    ] {
        let req: ReviewRequest = serde_json::from_value(valid.clone()).unwrap();
        assert!(!refused_origin(&req, "main"));
        assert!(refused_origin(&req, "overlay"));
        for key in ["path", "unit_price", "quote_sha256", "cell", "item_code"] {
            let mut input = valid.clone();
            input[key] = json!("untrusted");
            let error = fixtures::rejection(input);
            assert!(error.contains(&format!("unknown field `{key}`")), "{error}");
        }
    }
    for value in [json!(-1), json!(0.5), json!("1"), json!(u64::MAX)] {
        let error =
            fixtures::rejection(json!({"action":"choose_price","attempt_id":id,"row_index":value}));
        assert!(error.contains("expected u32"), "{error}");
    }
}

#[test]
fn every_window_may_still_run_or_cancel_an_ordinary_review() {
    for action in ["select", "cancel"] {
        let req: ReviewRequest =
            serde_json::from_value(json!({"action":action,"attempt_id":Uuid::new_v4()})).unwrap();
        for label in ["main", "overlay"] {
            assert!(!refused_origin(&req, label), "{action} from {label}");
        }
    }
}

#[tokio::test]
async fn review_only_cannot_be_upgraded_by_replaying_an_attempt() {
    let access = ReviewAccess::default();
    let dir = tempfile::tempdir().unwrap();
    let mut files = fixtures::pair(dir.path()).into_iter();
    let attempt_id = Uuid::new_v4();
    let result = handle_request(
        &access,
        ReviewRequest::Select { attempt_id },
        |id, enabled| {
            let access = &access;
            async move { selection(&access.attempts, id, enabled, || Ok(files.next())) }
        },
    )
    .await;
    assert!(matches!(
        result,
        ReviewResponse::Reviewed {
            guidance_ms: None,
            ..
        }
    ));
    assert!(access.attempts.lock().unwrap().guidance.is_none());
    assert!(matches!(
        request(
            &access,
            ReviewRequest::ChoosePrice {
                attempt_id,
                row_index: 0
            }
        )
        .await,
        ReviewResponse::Superseded
    ));
}

#[tokio::test]
async fn opaque_choice_rechecks_only_the_active_pair_and_releases_paths_on_change() {
    let dir = tempfile::tempdir().unwrap();
    let access = ReviewAccess::default();
    let id = Uuid::new_v4();
    let source = fixtures::select(&access, id, dir.path()).await;
    let recheck = |attempt_id, source_id| ReviewRequest::RecheckPrice {
        attempt_id,
        source_id,
    };
    for other in [
        recheck(Uuid::new_v4(), source),
        recheck(id, Uuid::new_v4()),
        ReviewRequest::ChoosePrice {
            attempt_id: id,
            row_index: 0,
        },
    ] {
        assert!(matches!(
            request(&access, other).await,
            ReviewResponse::Superseded
        ));
    }
    let response = request(&access, recheck(id, source)).await;
    assert_eq!(
        serde_json::to_value(response).unwrap(),
        json!({"outcome":"price_ready","source_id":source,"row_index":0})
    );
    assert_eq!(access.with_current_source(id, source, |_| 42), Some(42));
    let files = Arc::downgrade(
        &access
            .attempts
            .lock()
            .unwrap()
            .guidance
            .as_ref()
            .unwrap()
            .files,
    );
    std::fs::write(dir.path().join("quote.xlsx"), b"new content").unwrap();
    assert!(matches!(
        request(&access, recheck(id, source)).await,
        ReviewResponse::Unverified {
            reason: ReviewFailure::SavedCopyChanged
        }
    ));
    assert!(files.upgrade().is_none());
    assert!(access.with_current_source(id, source, |_| ()).is_none());
    assert!(matches!(
        request(&access, recheck(id, source)).await,
        ReviewResponse::Superseded
    ));
}

#[tokio::test]
async fn session_cancellation_stops_rechecks_before_and_during_read() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = tempfile::tempdir().unwrap();
    let access = ReviewAccess::default();
    let id = Uuid::new_v4();
    let source = fixtures::select(&access, id, dir.path()).await;
    assert!(matches!(
        access
            .check_price_while(id, PriceCheck::Recheck(source), || false)
            .await,
        ReviewResponse::Superseded
    ));
    assert!(access.with_current_source(id, source, |_| ()).is_some());

    // Admit the command, then withdraw before the worker opens either path.
    let current = AtomicBool::new(true);
    assert!(matches!(
        access
            .check_price_while(id, PriceCheck::Recheck(source), move || {
                current.swap(false, Ordering::AcqRel)
            })
            .await,
        ReviewResponse::Unverified {
            reason: ReviewFailure::InvalidRequest
        }
    ));
    assert!(access.with_current_source(id, source, |_| ()).is_none());
    assert!(access.attempts.lock().unwrap().guidance.is_none());
}

#[tokio::test]
async fn only_the_running_check_publishes_and_only_the_chosen_price() {
    let files_of = |access: &ReviewAccess| {
        let state = access.attempts.lock().unwrap();
        Arc::clone(&state.guidance.as_ref().unwrap().files)
    };
    let dir = tempfile::tempdir().unwrap();
    let other = ReviewAccess::default();
    fixtures::select(&other, Uuid::new_v4(), dir.path()).await;
    let foreign = files_of(&other);
    for (running, own_files, row, price_change, outcome) in [
        (true, true, 0, 0, "price_ready"),
        (false, true, 0, 0, "superseded"),
        (true, false, 0, 0, "superseded"),
        (true, true, 1, 0, "unverified"),
        (true, true, 0, 1, "unverified"),
    ] {
        let access = ReviewAccess::default();
        let id = Uuid::new_v4();
        let source = fixtures::select(&access, id, dir.path()).await;
        let files = files_of(&access);
        let mut price = files.recheck(0, || true).unwrap();
        price.unit_price += price_change;
        let mut state = access.attempts.lock().unwrap();
        if running {
            state.begin_check(id, PriceCheck::Recheck(source)).unwrap();
        }
        let finished = if own_files { &files } else { &foreign };
        let response = state.finish_check(id, finished, row, Ok(price));
        assert_eq!(serde_json::to_value(response).unwrap()["outcome"], outcome);
        // Only a different price ends the attempt and releases its files.
        assert_eq!(state.guidance.is_none(), outcome == "unverified");
    }
}

#[tokio::test]
async fn stale_completion_cancel_expiry_and_session_end_never_restore_a_selection() {
    let dir = tempfile::tempdir().unwrap();
    let access = ReviewAccess::default();
    let a = Uuid::new_v4();
    let source = fixtures::select(&access, a, dir.path()).await;
    let (row, files) = access
        .attempts
        .lock()
        .unwrap()
        .begin_check(a, PriceCheck::Recheck(source))
        .unwrap();
    let result = files.recheck(row as usize, || true);
    let b = Uuid::new_v4();
    let replacement = fixtures::select(&access, b, dir.path()).await;
    access.forget_source(a, source);
    access.forget_source(b, source);
    assert!(matches!(
        access
            .attempts
            .lock()
            .unwrap()
            .finish_check(a, &files, row, result),
        ReviewResponse::Superseded
    ));
    assert!(access.with_current_source(b, replacement, |_| ()).is_some());
    {
        let mut state = access.attempts.lock().unwrap();
        let end = state.guidance.as_ref().unwrap().expires;
        state.expire(b, end - Duration::from_nanos(1));
        assert!(state.guidance.is_some());
        state.expire(b, end);
        assert!(state.guidance.is_none());
    }
    assert!(access.with_current_source(b, replacement, |_| ()).is_none());
    let c = Uuid::new_v4();
    let selected = fixtures::select(&access, c, dir.path()).await;
    access.forget_source(c, selected);
    assert!(access.attempts.lock().unwrap().guidance.is_none());
    let d = Uuid::new_v4();
    fixtures::select(&access, d, dir.path()).await;
    assert!(matches!(
        request(&access, ReviewRequest::Cancel { attempt_id: d }).await,
        ReviewResponse::Cancelled
    ));
    assert!(access.attempts.lock().unwrap().guidance.is_none());
}
