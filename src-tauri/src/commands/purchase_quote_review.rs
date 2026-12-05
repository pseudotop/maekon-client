//! Local, picker-scoped document access. The renderer never supplies file paths.
use maekon_core::models::purchase_quote_review::{QuoteReview, ReviewFailure};
use maekon_storage::purchase_quote_review::{read_selected_workbook, review_workbooks};
use serde::{Deserialize, Serialize};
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
        true
    }
    fn cancel(&mut self, id: Uuid) -> bool {
        let active = self.active == Some(id);
        if active {
            self.active = None;
        }
        self.retire(id);
        active
    }
}
#[derive(Default)]
pub(crate) struct ReviewAccess(Arc<Mutex<Attempts>>);

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ReviewRequest {
    Select { attempt_id: Uuid },
    Cancel { attempt_id: Uuid },
}
#[derive(Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(crate) enum ReviewResponse {
    Cancelled,
    Superseded,
    Unverified { reason: ReviewFailure },
    Reviewed { review: Box<QuoteReview> },
}

fn live(access: &Mutex<Attempts>, id: Uuid) -> bool {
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
fn selection(
    access: &Mutex<Attempts>,
    id: Uuid,
    mut pick: impl FnMut() -> Result<Option<PathBuf>, ReviewFailure>,
) -> Result<ReviewResponse, ReviewFailure> {
    if !live(access, id) {
        return Ok(ReviewResponse::Superseded);
    }
    let Some(request) = pick()? else {
        return Ok(ReviewResponse::Cancelled);
    };
    if !live(access, id) {
        return Ok(ReviewResponse::Superseded);
    }
    let Some(quote) = pick()? else {
        return Ok(ReviewResponse::Cancelled);
    };
    if !live(access, id) {
        return Ok(ReviewResponse::Superseded);
    }
    let request_bytes = read_selected_workbook(&request, || live(access, id))?;
    if !live(access, id) {
        return Ok(ReviewResponse::Superseded);
    }
    let quote_bytes = read_selected_workbook(&quote, || live(access, id))?;
    if !live(access, id) {
        return Ok(ReviewResponse::Superseded);
    }
    let review = review_workbooks(&request_bytes, &quote_bytes)?;
    Ok(ReviewResponse::Reviewed {
        review: Box::new(review),
    })
}

#[tauri::command]
pub(crate) async fn review_purchase_quote(
    app: tauri::AppHandle,
    request: ReviewRequest,
) -> ReviewResponse {
    let access = Arc::clone(&app.state::<ReviewAccess>().inner().0);
    let job_access = Arc::clone(&access);
    handle_request(&access, request, |id| async move {
        tokio::task::spawn_blocking(move || selection(&job_access, id, || select_file(&app)))
            .await
            .unwrap_or(Err(ReviewFailure::Unreadable))
    })
    .await
}

async fn handle_request<F: std::future::Future<Output = Result<ReviewResponse, ReviewFailure>>>(
    access: &Mutex<Attempts>,
    request: ReviewRequest,
    select: impl FnOnce(Uuid) -> F,
) -> ReviewResponse {
    let id = match request {
        ReviewRequest::Cancel { attempt_id } => {
            return if access.lock().is_ok_and(|mut a| a.cancel(attempt_id)) {
                ReviewResponse::Cancelled
            } else {
                ReviewResponse::Superseded
            }
        }
        ReviewRequest::Select { attempt_id } => attempt_id,
    };
    if id.is_nil() {
        return ReviewResponse::Unverified {
            reason: ReviewFailure::InvalidRequest,
        };
    }
    if !access.lock().is_ok_and(|mut a| a.start(id)) {
        return ReviewResponse::Superseded;
    }
    let result = select(id).await;
    if !access.lock().is_ok_and(|mut a| a.cancel(id)) {
        return ReviewResponse::Superseded;
    }
    match result {
        Ok(review) => review,
        Err(reason) => ReviewResponse::Unverified { reason },
    }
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
            selection(&access, id, || panic!("retired selection opened a picker")),
            Ok(ReviewResponse::Superseded)
        ));
        assert!(access.lock().unwrap().start(id));
        assert!(matches!(
            selection(&access, id, || Ok(None)),
            Ok(ReviewResponse::Cancelled)
        ));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("empty.xlsx");
        std::fs::write(&path, []).unwrap();
        let mut picks = 0;
        let review = selection(&access, id, || {
            picks += 1;
            Ok(Some(path.clone()))
        });
        assert!(matches!(review, Err(ReviewFailure::MissingEvidence)));
        assert_eq!(picks, 2);
        let mut withdrawn = 0;
        let stale = selection(&access, id, || {
            withdrawn += 1;
            assert!(access.lock().unwrap().cancel(id));
            Ok(Some(path.clone()))
        });
        assert!(matches!(stale, Ok(ReviewResponse::Superseded)));
        assert_eq!(withdrawn, 1);
    }

    #[tokio::test]
    async fn command_reports_only_the_active_selection_and_preserves_the_read_failure() {
        let access = Mutex::new(Attempts::default());
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        let select = |id| ReviewRequest::Select { attempt_id: id };
        let cancel = |id| ReviewRequest::Cancel { attempt_id: id };
        let unused = |_| async { panic!("request must not start another file operation") };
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
        let result = handle_request(&access, select(b), |id| async move {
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
        assert!(!live(&access, b));
        let c = Uuid::from_u128(3);
        let result = handle_request(&access, select(c), |id| {
            let access = &access;
            async move {
                assert!(matches!(
                    handle_request(access, cancel(id), unused).await,
                    ReviewResponse::Cancelled
                ));
                Ok(ReviewResponse::Cancelled)
            }
        })
        .await;
        assert!(matches!(result, ReviewResponse::Superseded));
    }
}
