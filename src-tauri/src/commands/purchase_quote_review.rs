//! Local, picker-scoped document access. The renderer never supplies file paths.
//! A regular review closes both paths as soon as comparison finishes. A separate
//! opt-in keeps a matching pair for at most five minutes. Choosing a row reopens
//! both files and publishes a native ID. Cancel, replacement, timeout, failed
//! recheck or a session ending invalidates that ID and releases the picker paths.
#[cfg(test)]
mod fixtures;
mod live;
pub mod mock_erp_price_write;
mod source;
pub(crate) mod voice;

use maekon_core::models::{
    live_session::REVIEW_WINDOW,
    purchase_quote_review::{QuoteReview, ReviewFailure},
};
use maekon_storage::purchase_quote_review::CheckedWorkbooks;
use serde::{Deserialize, Serialize};
use source::{Guidance, PriceCheck};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tauri::Manager;
use tauri_plugin_dialog::DialogExt;
use uuid::Uuid;

#[derive(Default)]
struct Attempts {
    active: Option<Uuid>,
    retired: VecDeque<Uuid>,
    guidance: Option<Guidance>,
}
impl Attempts {
    fn retire(&mut self, id: Uuid) {
        if !self.retired.contains(&id) {
            if self.retired.len() == 64 {
                self.retired.pop_front();
            }
            self.retired.push_back(id);
        }
    }
    fn start(&mut self, id: Uuid) -> bool {
        if self.active == Some(id) || self.retired.contains(&id) {
            return false;
        }
        if let Some(previous) = self.active.replace(id) {
            self.retire(previous);
        }
        self.guidance = None;
        true
    }
    fn cancel(&mut self, id: Uuid) -> bool {
        let active = self.active == Some(id);
        if active {
            self.active = None;
            self.guidance = None;
        }
        self.retire(id);
        active
    }
}
#[derive(Clone, Default)]
pub(crate) struct ReviewAccess {
    attempts: Arc<Mutex<Attempts>>,
    sessions: live::Sessions,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ReviewRequest {
    Select { attempt_id: Uuid },
    SelectForGuidance { attempt_id: Uuid },
    ChoosePrice { attempt_id: Uuid, row_index: u32 },
    RecheckPrice { attempt_id: Uuid, source_id: Uuid },
    Guidance { command: live::Command },
    Voice { command: voice::Command },
    Cancel { attempt_id: Uuid },
}
#[derive(Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(crate) enum ReviewResponse {
    Cancelled,
    Superseded,
    Unverified {
        reason: ReviewFailure,
    },
    Reviewed {
        review: Box<QuoteReview>,
        #[serde(skip_serializing_if = "Option::is_none")]
        guidance_ms: Option<u64>,
    },
    PriceReady {
        source_id: Uuid,
        row_index: u32,
    },
    Guidance {
        session: live::Reply,
    },
    Voice {
        voice: voice::Reply,
    },
}

fn current(access: &Mutex<Attempts>, id: Uuid) -> bool {
    access.lock().is_ok_and(|g| g.active == Some(id))
}
fn select_file(app: &tauri::AppHandle) -> Result<Option<PathBuf>, ReviewFailure> {
    let picked = app
        .dialog()
        .file()
        .add_filter("XLSX", &["xlsx"])
        .blocking_pick_file();
    picked
        .map(|p| p.into_path().map_err(|_| ReviewFailure::UnsupportedFormat))
        .transpose()
}
type Picked = (ReviewResponse, Option<CheckedWorkbooks>);

fn selection(
    access: &Mutex<Attempts>,
    id: Uuid,
    allow_guidance: bool,
    mut pick: impl FnMut() -> Result<Option<PathBuf>, ReviewFailure>,
) -> Result<Picked, ReviewFailure> {
    if !current(access, id) {
        return Ok((ReviewResponse::Superseded, None));
    }
    let Some(request) = pick()? else {
        return Ok((ReviewResponse::Cancelled, None));
    };
    if !current(access, id) {
        return Ok((ReviewResponse::Superseded, None));
    }
    let Some(quote) = pick()? else {
        return Ok((ReviewResponse::Cancelled, None));
    };
    let (review, files) =
        CheckedWorkbooks::review(request, quote, allow_guidance, || current(access, id))?;
    Ok((
        ReviewResponse::Reviewed {
            review: Box::new(review),
            guidance_ms: files.as_ref().map(|_| source::GUIDANCE_MS),
        },
        files,
    ))
}

#[tauri::command]
pub(crate) async fn review_purchase_quote(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    request: ReviewRequest,
) -> ReviewResponse {
    let access = app.state::<ReviewAccess>().inner().clone();
    if refused_origin(&request, window.label()) {
        return ReviewResponse::Unverified {
            reason: ReviewFailure::InvalidRequest,
        };
    }
    if let ReviewRequest::Guidance { command } = request {
        return ReviewResponse::Guidance {
            session: live::handle(&window, &access, command).await,
        };
    }
    if let ReviewRequest::Voice { command } = request {
        return ReviewResponse::Voice {
            voice: voice::handle(&app, &window, &access, command).await,
        };
    }
    let job_access = Arc::clone(&access.attempts);
    handle_request(&access, request, |id, guidance| async move {
        tokio::task::spawn_blocking(move || {
            selection(&job_access, id, guidance, || select_file(&app))
        })
        .await
        .unwrap_or(Err(ReviewFailure::Unreadable))
    })
    .await
}

/// Only the main window may reach a kept file, a price or a session.
fn refused_origin(request: &ReviewRequest, label: &str) -> bool {
    label != REVIEW_WINDOW
        && !matches!(
            request,
            ReviewRequest::Select { .. } | ReviewRequest::Cancel { .. }
        )
}

async fn handle_request<F: std::future::Future<Output = Result<Picked, ReviewFailure>>>(
    access: &ReviewAccess,
    request: ReviewRequest,
    select: impl FnOnce(Uuid, bool) -> F,
) -> ReviewResponse {
    let (id, allow_guidance) = match request {
        ReviewRequest::Guidance { .. } | ReviewRequest::Voice { .. } => {
            return ReviewResponse::Unverified {
                reason: ReviewFailure::InvalidRequest,
            }
        }
        ReviewRequest::ChoosePrice {
            attempt_id,
            row_index,
        } => {
            return access
                .check_price(attempt_id, PriceCheck::Choose(row_index))
                .await
        }
        ReviewRequest::RecheckPrice {
            attempt_id,
            source_id,
        } => {
            return access
                .check_price(attempt_id, PriceCheck::Recheck(source_id))
                .await
        }
        ReviewRequest::Cancel { attempt_id } => {
            return if access
                .attempts
                .lock()
                .is_ok_and(|mut a| a.cancel(attempt_id))
            {
                ReviewResponse::Cancelled
            } else {
                ReviewResponse::Superseded
            }
        }
        ReviewRequest::Select { attempt_id } => (attempt_id, false),
        ReviewRequest::SelectForGuidance { attempt_id } => (attempt_id, true),
    };
    if id.is_nil() {
        return ReviewResponse::Unverified {
            reason: ReviewFailure::InvalidRequest,
        };
    }
    if !access.attempts.lock().is_ok_and(|mut a| a.start(id)) {
        return ReviewResponse::Superseded;
    }
    let result = select(id, allow_guidance).await;
    let Ok(mut state) = access.attempts.lock() else {
        return ReviewResponse::Superseded;
    };
    if state.active != Some(id) {
        return ReviewResponse::Superseded;
    }
    let (response, files) =
        result.unwrap_or_else(|reason| (ReviewResponse::Unverified { reason }, None));
    if let Some(pair) = files.filter(|_| allow_guidance) {
        state.guidance = Some(Guidance::new(
            id,
            pair,
            Arc::downgrade(&access.attempts),
            access.sessions.clone(),
        ));
    } else {
        state.cancel(id);
    }
    drop(state);
    response
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn late_cancel_and_completion_cannot_reinstate_an_old_selection() {
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        let c = Uuid::from_u128(3);
        let mut state = Attempts::default();
        assert!(state.start(a));
        assert!(state.start(b));
        assert!(!state.cancel(a));
        assert_eq!(state.active, Some(b));
        assert!(!state.start(a));
        assert!(state.cancel(b));
        assert!(!state.start(b));
        assert!(!state.cancel(c));
        assert!(!state.start(c));
    }

    #[test]
    fn retired_attempts_keep_the_newest_64_distinct_ids() {
        let mut state = Attempts::default();
        for value in 1..=64 {
            state.retire(Uuid::from_u128(value));
        }
        state.retire(Uuid::from_u128(1));
        assert_eq!(state.retired.len(), 64);
        state.retire(Uuid::from_u128(65));
        assert_eq!(state.retired.len(), 64);
        assert_eq!(state.retired.front(), Some(&Uuid::from_u128(2)));
        assert!(!state.start(Uuid::from_u128(64)));
        assert!(state.start(Uuid::from_u128(1)));
    }

    #[test]
    fn the_picker_checks_the_active_selection_before_reading_both_files() {
        let id = Uuid::from_u128(1);
        let access = Mutex::new(Attempts::default());
        assert!(matches!(
            selection(&access, id, false, || panic!(
                "retired selection opened a picker"
            )),
            Ok((ReviewResponse::Superseded, None))
        ));
        assert!(access.lock().unwrap().start(id));
        assert!(matches!(
            selection(&access, id, false, || Ok(None)),
            Ok((ReviewResponse::Cancelled, None))
        ));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("empty.xlsx");
        std::fs::write(&path, []).unwrap();
        let mut picks = 0;
        let review = selection(&access, id, false, || {
            picks += 1;
            Ok(Some(path.clone()))
        });
        assert!(matches!(review, Err(ReviewFailure::MissingEvidence)));
        assert_eq!(picks, 2);
        let mut withdrawn = 0;
        let stale = selection(&access, id, false, || {
            withdrawn += 1;
            assert!(access.lock().unwrap().cancel(id));
            Ok(Some(path.clone()))
        });
        assert!(matches!(stale, Ok((ReviewResponse::Superseded, None))));
        assert_eq!(withdrawn, 1);
    }

    #[tokio::test]
    async fn command_reports_only_the_active_selection_and_preserves_the_read_failure() {
        let access = ReviewAccess::default();
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        let select = |id| ReviewRequest::Select { attempt_id: id };
        let cancel = |id| ReviewRequest::Cancel { attempt_id: id };
        let unused = |_, _| async { panic!("request must not start another file operation") };
        assert!(matches!(
            handle_request(&access, select(Uuid::nil()), unused).await,
            ReviewResponse::Unverified {
                reason: ReviewFailure::InvalidRequest
            }
        ));
        assert!(matches!(
            handle_request(&access, cancel(a), unused).await,
            ReviewResponse::Superseded
        ));
        assert!(matches!(
            handle_request(&access, select(a), unused).await,
            ReviewResponse::Superseded
        ));
        let result = handle_request(&access, select(b), |id, _| async move {
            assert_eq!(id, b);
            Err(ReviewFailure::UnsupportedFormat)
        })
        .await;
        assert!(matches!(
            result,
            ReviewResponse::Unverified {
                reason: ReviewFailure::UnsupportedFormat
            }
        ));
        assert!(!current(&access.attempts, b));
        let c = Uuid::from_u128(3);
        let result = handle_request(&access, select(c), |id, _| {
            let access = &access;
            async move {
                assert!(matches!(
                    handle_request(access, cancel(id), unused).await,
                    ReviewResponse::Cancelled
                ));
                Ok((ReviewResponse::Cancelled, None))
            }
        })
        .await;
        assert!(matches!(result, ReviewResponse::Superseded));
    }
}
