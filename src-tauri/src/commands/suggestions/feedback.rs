//! Suggestion feedback submission and explain-payload lookup.
//!
//! ADR-013 split from `suggestions/helpers.rs`.

use maekon_core::models::suggestion::FeedbackTallyRecord;
use maekon_core::ports::feedback_scorer_store::FeedbackScorerStore;
use maekon_storage::sqlite::SqliteStorage;
use tauri::command;

use crate::ipc_error::IpcError;
use crate::runtime_state::{AppState, SuggestionRuntimeState};

use super::helpers::{enqueue_feedback_retry, feedback_type_for_action, suggestion_not_found};

/// #7913 T2.1c: write-through a FeedbackScorer tally so the learned relevance
/// signal survives restart. Best-effort — the tally has already been applied to
/// the in-RAM scorer, and this state is advisory (it only nudges local
/// relevance), so a persist failure is logged, never surfaced to the user.
fn persist_feedback_tally(storage: &SqliteStorage, record: Option<FeedbackTallyRecord>) {
    if let Some(record) = record {
        if let Err(e) = storage.upsert_feedback_tally(&record) {
            tracing::warn!(error = %e, "feedback scorer tally persist failed (advisory)");
        }
    }
}

fn normalize_edited_text(edited_text: Option<&str>) -> Option<String> {
    edited_text
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
pub(crate) async fn submit_suggestion_feedback_to_runtime(
    state: &SuggestionRuntimeState,
    storage: &SqliteStorage,
    suggestion_id: &str,
    action: &str,
    snooze_minutes: Option<u32>,
) -> Result<(), IpcError> {
    submit_suggestion_feedback_with_edit(
        state,
        storage,
        suggestion_id,
        action,
        snooze_minutes,
        None,
    )
    .await
}

async fn undo_suggestion_feedback_in_runtime(
    state: &SuggestionRuntimeState,
    storage: &SqliteStorage,
    suggestion_id: &str,
) -> Result<(), IpcError> {
    let Some(mgr) = state.manager() else {
        let changed = storage
            .restore_unified_suggestion_pending(suggestion_id)
            .map_err(IpcError::from)?;
        return if changed {
            Ok(())
        } else {
            Err(suggestion_not_found(suggestion_id))
        };
    };

    let from_deferred = mgr.deferred().lock().await.cancel(suggestion_id);
    let from_history = mgr.history().lock().await.remove(suggestion_id);
    mgr.retry_queue().lock().await.drop_exhausted(suggestion_id);
    let _ = storage.delete_pending_feedback(suggestion_id);

    let db_restored = storage
        .restore_unified_suggestion_pending(suggestion_id)
        .map_err(IpcError::from)?;

    let restored_suggestion = from_deferred
        .or_else(|| from_history.map(|entry| entry.suggestion))
        .or_else(|| {
            if !db_restored {
                return None;
            }
            storage
                .list_suggestions(500)
                .ok()?
                .into_iter()
                .find(|row| row.suggestion_id == suggestion_id)
                .and_then(|row| row.try_into_suggestion())
        });

    let Some(suggestion) = restored_suggestion else {
        return Err(suggestion_not_found(suggestion_id));
    };

    let remaining_count = {
        let mut queue = mgr.queue().lock().await;
        let _ = queue.push(suggestion);
        queue.len()
    };

    if let Some(overlay) = state.overlay() {
        overlay.emit_suggestions_changed(remaining_count);
    }

    Ok(())
}

pub(crate) async fn submit_suggestion_feedback_with_edit(
    state: &SuggestionRuntimeState,
    storage: &SqliteStorage,
    suggestion_id: &str,
    action: &str,
    snooze_minutes: Option<u32>,
    edited_text: Option<&str>,
) -> Result<(), IpcError> {
    if action == "undo" {
        return undo_suggestion_feedback_in_runtime(state, storage, suggestion_id).await;
    }

    let normalized_edit = normalize_edited_text(edited_text);
    let feedback_type = feedback_type_for_action(action)?;

    let Some(mgr) = state.manager() else {
        return submit_storage_suggestion_feedback(
            storage,
            suggestion_id,
            action,
            snooze_minutes,
            normalized_edit.as_deref(),
        );
    };

    // #7600: attach the live regime_id (from the shared cross-loop snapshot)
    // so RegimeClassifier can attribute this reaction to the regime the user
    // was actually in when they acted, not just an aggregate counter.
    let regime_id = state.current_regime_id();

    // Write the local lifecycle transition before updating the in-memory queue.
    // The live manager is rebuilt from SQLite on restart, so removing an item
    // from RAM alone would resurrect accepted/rejected suggestions. A missing
    // row is allowed for ephemeral manager-only suggestions, while an actual
    // storage error fails closed and leaves the queue untouched.
    match action {
        "accept" => {
            if let Some(ref text) = normalized_edit {
                storage
                    .update_unified_suggestion_content(suggestion_id, text)
                    .map_err(IpcError::from)?;
            }
            storage
                .mark_unified_suggestion_acted(suggestion_id)
                .map_err(IpcError::from)?;
        }
        "reject" => {
            storage
                .dismiss_unified_suggestion(suggestion_id)
                .map_err(IpcError::from)?;
        }
        "defer" => {
            if let Some(ref text) = normalized_edit {
                storage
                    .update_unified_suggestion_content(suggestion_id, text)
                    .map_err(IpcError::from)?;
            }
        }
        _ => unreachable!("action was validated by feedback_type_for_action"),
    }

    // Send feedback to server (best-effort — enqueue for retry on failure)
    match action {
        "accept" => {
            if let Err(_e) = mgr
                .feedback()
                .accept(suggestion_id, normalized_edit.clone(), regime_id)
                .await
            {
                enqueue_feedback_retry(
                    &mgr,
                    suggestion_id,
                    feedback_type.clone(),
                    normalized_edit.clone(),
                )
                .await;
            }
        }
        "reject" => {
            if let Err(_e) = mgr.feedback().reject(suggestion_id, None, regime_id).await {
                enqueue_feedback_retry(&mgr, suggestion_id, feedback_type.clone(), None).await;
            }
        }
        "defer" => {
            // Server notification is best-effort; local state changes always proceed.
            if let Err(_e) = mgr.feedback().defer(suggestion_id, None, regime_id).await {
                enqueue_feedback_retry(&mgr, suggestion_id, feedback_type.clone(), None).await;
            }

            let (removed, scorer_data) = {
                let mut queue = mgr.queue().lock().await;
                let scorer_data = queue
                    .iter()
                    .find(|s| s.suggestion_id == suggestion_id)
                    .map(|s| (s.suggestion_type.clone(), s.source.clone()));
                let removed = queue.remove_by_id(suggestion_id);
                (removed, scorer_data)
            }; // queue lock dropped
            if let Some((stype, source)) = scorer_data {
                let tally = {
                    let mut scorer = mgr.scorer().lock().await;
                    scorer.record(stype.clone(), source.clone(), &feedback_type);
                    scorer.tally_record(&stype, &source)
                };
                // #7913 T2.1c: persist the updated tally (write-through).
                persist_feedback_tally(storage, tally);
            }

            if let Some(mut suggestion) = removed {
                if let Some(ref text) = normalized_edit {
                    suggestion.content = text.clone();
                }
                let duration_mins = snooze_minutes.unwrap_or(120);
                let duration = chrono::Duration::minutes(duration_mins as i64);
                let deferred_ok = mgr
                    .deferred()
                    .lock()
                    .await
                    .defer(suggestion.clone(), duration);
                if deferred_ok {
                    let mut history = mgr.history().lock().await;
                    history.add(suggestion);
                    history.record_feedback(suggestion_id, feedback_type);
                } else {
                    // review4 re-verify: the deferred set is full and this snooze
                    // would resurface later than every kept entry, so defer()
                    // rejected it. The suggestion was already removed from the queue
                    // above — do NOT silently drop it (the user would get Ok for a
                    // snooze that vanished). Restore it to the active queue so it
                    // stays actionable.
                    tracing::warn!(
                        id = %suggestion_id,
                        "deferred set full — snooze rejected; restoring suggestion to the active queue"
                    );
                    let _ = mgr.queue().lock().await.push(suggestion);
                }
            }

            let count = mgr.queue().lock().await.len();
            if let Some(overlay) = state.overlay() {
                overlay.emit_suggestions_changed(count);
            }
            return Ok(());
        }
        _ => unreachable!("action was validated by feedback_type_for_action"),
    }

    // Move accepted/rejected suggestion from queue to history.
    // Acquire queue lock once to both remove the item and get the remaining count,
    // avoiding a redundant second lock acquisition.
    let (removed, remaining_count) = {
        let mut queue = mgr.queue().lock().await;
        let removed = queue.remove_by_id(suggestion_id);
        let count = queue.len();
        (removed, count)
    }; // queue lock dropped here

    if let Some(mut suggestion) = removed {
        if let Some(ref text) = normalized_edit {
            suggestion.content = text.clone();
        }
        let tally = {
            let mut scorer = mgr.scorer().lock().await;
            scorer.record(
                suggestion.suggestion_type.clone(),
                suggestion.source.clone(),
                &feedback_type,
            );
            scorer.tally_record(&suggestion.suggestion_type, &suggestion.source)
        };
        // #7913 T2.1c: persist the updated tally (write-through).
        persist_feedback_tally(storage, tally);
        {
            let mut history = mgr.history().lock().await;
            history.add(suggestion);
            history.record_feedback(suggestion_id, feedback_type);
        }
    }

    // Notify overlay that suggestions changed (item removed from queue)
    if let Some(overlay) = state.overlay() {
        overlay.emit_suggestions_changed(remaining_count);
    }

    Ok(())
}

// `submit_suggestion_feedback_with_edit` is mutation-tested directly; this Tauri
// IPC shim only unwraps `tauri::State` handles from a live app runtime.
#[mutants::skip]
#[command]
pub async fn submit_suggestion_feedback(
    state: tauri::State<'_, SuggestionRuntimeState>,
    app_state: tauri::State<'_, AppState>,
    suggestion_id: String,
    action: String,
    snooze_minutes: Option<u32>,
    edited_text: Option<String>,
) -> Result<(), IpcError> {
    submit_suggestion_feedback_with_edit(
        &state,
        &app_state.storage,
        &suggestion_id,
        &action,
        snooze_minutes,
        edited_text.as_deref(),
    )
    .await
}

fn submit_storage_suggestion_feedback(
    storage: &SqliteStorage,
    suggestion_id: &str,
    action: &str,
    snooze_minutes: Option<u32>,
    edited_text: Option<&str>,
) -> Result<(), IpcError> {
    match action {
        "accept" => {
            if let Some(text) = edited_text {
                storage
                    .update_unified_suggestion_content(suggestion_id, text)
                    .map_err(IpcError::from)?;
            }
            let changed = storage
                .mark_unified_suggestion_acted(suggestion_id)
                .map_err(IpcError::from)?;
            if changed {
                Ok(())
            } else {
                Err(suggestion_not_found(suggestion_id))
            }
        }
        "reject" => {
            let changed = storage
                .dismiss_unified_suggestion(suggestion_id)
                .map_err(IpcError::from)?;
            if changed {
                Ok(())
            } else {
                Err(suggestion_not_found(suggestion_id))
            }
        }
        "defer" => {
            let row = storage
                .list_suggestions(500)
                .map_err(IpcError::from)?
                .into_iter()
                .find(|row| row.suggestion_id == suggestion_id)
                .ok_or_else(|| suggestion_not_found(suggestion_id))?;
            let mut suggestion = row.try_into_suggestion().ok_or_else(|| {
                IpcError::new(
                    "validation.invalid_arguments",
                    format!("Suggestion cannot be deferred from storage: {suggestion_id}"),
                )
            })?;
            if let Some(text) = edited_text {
                suggestion.content = text.to_string();
            }
            let duration_mins = snooze_minutes.unwrap_or(120);
            let resurface_at =
                (chrono::Utc::now() + chrono::Duration::minutes(duration_mins as i64)).to_rfc3339();
            storage
                .save_suggestion_with_state(&suggestion, "deferred", Some(&resurface_at))
                .map_err(IpcError::from)
        }
        _ => Err(IpcError::new(
            "validation.invalid_arguments",
            format!("Unknown action: {action}. Use accept/reject/defer/undo"),
        )),
    }
}

pub(crate) async fn find_suggestion_explain_payload(
    state: &SuggestionRuntimeState,
    storage: &SqliteStorage,
    suggestion_id: &str,
) -> Result<(String, Option<String>), IpcError> {
    if let Some(suggestion_mgr) = state.manager() {
        // Find suggestion from queue or history.
        // Two-phase lookup: check queue first, then fall back to history.
        let from_queue = {
            let queue = suggestion_mgr.queue().lock().await;
            let found = queue
                .iter()
                .find(|s| s.suggestion_id == suggestion_id)
                .map(|s| (s.content.clone(), s.reasoning.clone()));
            found
        }; // queue lock dropped

        if let Some(pair) = from_queue {
            return Ok(pair);
        }

        let history = suggestion_mgr.history().lock().await;
        if let Some(entry) = history
            .recent(100)
            .into_iter()
            .find(|entry| entry.suggestion.suggestion_id == suggestion_id)
        {
            return Ok((
                entry.suggestion.content.clone(),
                entry.suggestion.reasoning.clone(),
            ));
        }
    }

    storage
        .list_suggestions(500)
        .map_err(IpcError::from)?
        .into_iter()
        .find(|row| row.suggestion_id == suggestion_id)
        .map(|row| (row.content, row.reasoning))
        .ok_or_else(|| suggestion_not_found(suggestion_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use maekon_core::models::suggestion::{Priority, Suggestion, SuggestionSource, SuggestionType};
    use std::sync::Arc;

    fn make_suggestion(id: &str, body: &str) -> Suggestion {
        Suggestion {
            suggestion_id: id.to_string(),
            suggestion_type: SuggestionType::WorkGuidance,
            content: body.to_string(),
            priority: Priority::Medium,
            confidence_score: 0.9,
            relevance_score: 0.85,
            is_actionable: true,
            created_at: Utc::now(),
            expires_at: None,
            source: SuggestionSource::LlmLocal,
            reasoning: Some("Active spreadsheet context".to_string()),
            context_scope: None,
        }
    }

    #[cfg(feature = "local-suggestions")]
    fn make_live_state(storage: Arc<SqliteStorage>) -> SuggestionRuntimeState {
        use maekon_suggestion::deferred::DeferredManager;
        use maekon_suggestion::feedback::FeedbackSender;
        use maekon_suggestion::feedback_retry::FeedbackRetryQueue;
        use maekon_suggestion::history::SuggestionHistory;
        use maekon_suggestion::queue::SuggestionQueue;
        use maekon_suggestion::scorer::FeedbackScorer;
        use tokio::sync::Mutex;

        let queue = Arc::new(Mutex::new(SuggestionQueue::new(50)));
        let api: Arc<dyn maekon_core::ports::api_client::ApiClient> =
            Arc::new(crate::local_api_client::LocalApiClient);
        let feedback = Arc::new(FeedbackSender::new_with_sink(api, None));
        let manager = Arc::new(crate::suggestion_manager::SuggestionManager::new(
            queue,
            Arc::new(Mutex::new(SuggestionHistory::new(100))),
            feedback,
            Arc::new(Mutex::new(FeedbackScorer::new())),
            Arc::new(Mutex::new(DeferredManager::new(50))),
            Arc::new(Mutex::new(FeedbackRetryQueue::new(100, 5))),
            storage,
        ));
        SuggestionRuntimeState::new(Some(manager), None)
    }

    #[cfg(feature = "local-suggestions")]
    #[tokio::test]
    async fn undo_restores_accepted_and_deferred_suggestions_in_live_manager_and_sqlite() {
        use crate::commands::suggestions::queries::{
            pending_suggestions_snapshot, suggestion_history_snapshot,
        };
        use maekon_core::config::AutomationConfig;

        let storage = Arc::new(SqliteStorage::open_in_memory(30).expect("storage"));
        let state = make_live_state(storage.clone());
        let mgr = state.manager().expect("manager");

        let s_accept = make_suggestion("undo-accept-1", "Summarize variance columns");
        let s_defer = make_suggestion("undo-defer-1", "Draft stakeholder email");
        storage
            .save_rule_suggestion_sync(&s_accept)
            .expect("persist accept suggestion");
        storage
            .save_rule_suggestion_sync(&s_defer)
            .expect("persist defer suggestion");
        assert!(mgr.queue().lock().await.push(s_accept));
        assert!(mgr.queue().lock().await.push(s_defer));

        // 1. Accept with refined inline draft -> removed from active queue, content persisted
        submit_suggestion_feedback_with_edit(
            &state,
            &storage,
            "undo-accept-1",
            "accept",
            None,
            Some("Refined variance summary for Q4"),
        )
        .await
        .expect("accept with edit");

        let pending_after_accept =
            pending_suggestions_snapshot(&state, &storage, &AutomationConfig::default())
                .await
                .expect("pending after accept");
        assert_eq!(pending_after_accept.len(), 1);
        assert_eq!(pending_after_accept[0].id, "undo-defer-1");

        let history_after_accept = suggestion_history_snapshot(&state, &storage, Some(10))
            .await
            .expect("history after accept");
        assert_eq!(
            history_after_accept[0].suggestion.body,
            "Refined variance summary for Q4"
        );

        // 2. Real Undo on accepted suggestion -> restored to active queue AND SQLite pending
        submit_suggestion_feedback_with_edit(&state, &storage, "undo-accept-1", "undo", None, None)
            .await
            .expect("undo accepted suggestion");

        let pending_after_undo =
            pending_suggestions_snapshot(&state, &storage, &AutomationConfig::default())
                .await
                .expect("pending after undo");
        assert_eq!(pending_after_undo.len(), 2);
        let restored = pending_after_undo
            .iter()
            .find(|item| item.id == "undo-accept-1")
            .expect("restored suggestion in active queue");
        assert_eq!(restored.body, "Refined variance summary for Q4");
        assert!(
            storage
                .list_suggestions(10)
                .expect("sqlite pending")
                .iter()
                .any(|row| row.suggestion_id == "undo-accept-1"
                    && row.content == "Refined variance summary for Q4"),
            "SQLite acted_at must be cleared back to pending with refined content"
        );

        // 3. Defer (snooze 30m) WITH edited draft and Undo -> cancelled from DeferredManager and restored with edited text
        submit_suggestion_feedback_with_edit(
            &state,
            &storage,
            "undo-defer-1",
            "defer",
            Some(30),
            Some("  Refined stakeholder email  "),
        )
        .await
        .expect("defer suggestion");
        assert_eq!(mgr.deferred().lock().await.pending_count(), 1);

        submit_suggestion_feedback_with_edit(&state, &storage, "undo-defer-1", "undo", None, None)
            .await
            .expect("undo deferred suggestion");
        assert_eq!(mgr.deferred().lock().await.pending_count(), 0);
        assert_eq!(mgr.queue().lock().await.len(), 2);
        let restored_defer =
            pending_suggestions_snapshot(&state, &storage, &AutomationConfig::default())
                .await
                .expect("pending after defer undo");
        assert_eq!(
            restored_defer
                .iter()
                .find(|item| item.id == "undo-defer-1")
                .expect("restored defer")
                .body,
            "Refined stakeholder email"
        );
        assert_eq!(
            storage
                .list_suggestions(10)
                .expect("sqlite after defer undo")
                .iter()
                .find(|row| row.suggestion_id == "undo-defer-1")
                .expect("sqlite defer row")
                .content,
            "Refined stakeholder email"
        );

        // 4. Whitespace-only edit preserves existing content, and pending feedback retries are cleared on undo
        submit_suggestion_feedback_with_edit(
            &state,
            &storage,
            "undo-accept-1",
            "accept",
            None,
            Some("   \t\n  "),
        )
        .await
        .expect("accept with blank edit");
        let _ = mgr.retry_queue().lock().await.enqueue(
            maekon_suggestion::feedback_retry::PendingFeedback {
                suggestion_id: "undo-accept-1".to_string(),
                feedback_type: maekon_core::models::suggestion::FeedbackType::Accepted,
                comment: None,
                attempts: 0,
                next_retry_at: Utc::now(),
            },
        );
        storage
            .save_pending_feedback(
                &maekon_core::models::storage_records::PendingFeedbackRecord {
                    id: None,
                    suggestion_id: "undo-accept-1".to_string(),
                    feedback_type: "accepted".to_string(),
                    comment: None,
                    attempts: 0,
                    next_retry_at: Utc::now().to_rfc3339(),
                    created_at: String::new(),
                },
            )
            .expect("save pending feedback");

        submit_suggestion_feedback_with_edit(&state, &storage, "undo-accept-1", "undo", None, None)
            .await
            .expect("undo clears retry queue");
        assert_eq!(mgr.retry_queue().lock().await.pending_count(), 0);
        assert!(storage
            .list_pending_feedbacks(10)
            .expect("pending feedbacks")
            .is_empty());
        assert_eq!(
            pending_suggestions_snapshot(&state, &storage, &AutomationConfig::default())
                .await
                .expect("pending after blank-edit undo")
                .iter()
                .find(|item| item.id == "undo-accept-1")
                .expect("undo-accept-1")
                .body,
            "Refined variance summary for Q4"
        );

        // 5. DB-only Undo when manager history/deferred do not hold the pre-restart row
        storage
            .save_rule_suggestion_sync(&make_suggestion(
                "db-only-undo-1",
                "Persisted before restart",
            ))
            .expect("save db-only");
        storage
            .mark_unified_suggestion_acted("db-only-undo-1")
            .expect("mark db-only acted");
        submit_suggestion_feedback_with_edit(
            &state,
            &storage,
            "db-only-undo-1",
            "undo",
            None,
            None,
        )
        .await
        .expect("db-only undo into live queue");
        assert!(
            pending_suggestions_snapshot(&state, &storage, &AutomationConfig::default())
                .await
                .expect("pending after db-only undo")
                .iter()
                .any(|item| item.id == "db-only-undo-1" && item.body == "Persisted before restart")
        );

        // 6. Falsification: Undo on unknown suggestion fails closed with not_found
        let err = submit_suggestion_feedback_with_edit(
            &state,
            &storage,
            "nonexistent-suggestion-id",
            "undo",
            None,
            None,
        )
        .await
        .expect_err("unknown undo must fail closed");
        assert_eq!(err.code, "not_found.resource_missing");
    }

    #[tokio::test]
    async fn storage_fallback_supports_edited_accept_defer_and_real_undo() {
        let storage = Arc::new(SqliteStorage::open_in_memory(30).expect("storage"));
        let state = SuggestionRuntimeState::default();
        storage
            .save_rule_suggestion_sync(&make_suggestion("storage-undo-1", "Original draft"))
            .expect("save suggestion");

        submit_suggestion_feedback_with_edit(
            &state,
            &storage,
            "storage-undo-1",
            "accept",
            None,
            Some("Edited storage draft"),
        )
        .await
        .expect("storage accept with edit");

        assert!(storage
            .list_suggestions(10)
            .expect("list after accept")
            .is_empty());

        submit_suggestion_feedback_with_edit(
            &state,
            &storage,
            "storage-undo-1",
            "undo",
            None,
            None,
        )
        .await
        .expect("storage undo");

        let rows = storage.list_suggestions(10).expect("list after undo");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].content, "Edited storage draft");

        submit_suggestion_feedback_with_edit(
            &state,
            &storage,
            "storage-undo-1",
            "defer",
            Some(45),
            Some("Edited deferred storage draft"),
        )
        .await
        .expect("storage defer with edit");
        assert!(storage
            .list_suggestions(10)
            .expect("list after defer")
            .is_empty());

        submit_suggestion_feedback_with_edit(
            &state,
            &storage,
            "storage-undo-1",
            "undo",
            None,
            None,
        )
        .await
        .expect("storage undo after defer");
        let rows_after_defer = storage.list_suggestions(10).expect("list after defer undo");
        assert_eq!(rows_after_defer.len(), 1);
        assert_eq!(rows_after_defer[0].content, "Edited deferred storage draft");

        let err = submit_suggestion_feedback_with_edit(
            &state,
            &storage,
            "missing-storage-id",
            "undo",
            None,
            None,
        )
        .await
        .expect_err("storage undo on missing row must fail closed");
        assert_eq!(err.code, "not_found.resource_missing");
    }
}
