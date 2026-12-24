//! Suggestion → automation bridge: server-side run of the derived one-click
//! action (T4.1 #7917, ADR-027).
//!
//! The `#[tauri::command]` wrapper lives in `commands::automation` (the
//! overlay's only automation entry). This module holds the testable inner
//! logic: it re-derives the binding from the suggestion's OWN `(type, source)`
//! — the client never supplies a preset id — and routes execution through the
//! EXISTING `AutomationPort::run_workflow` gate chain. No new execution surface,
//! no gate change.

use std::sync::Arc;

use maekon_core::config::AutomationConfig;
use maekon_core::ports::automation::AutomationPort;
use maekon_storage::sqlite::SqliteStorage;

use crate::ipc_error::IpcError;
use crate::runtime_state::SuggestionRuntimeState;

use super::feedback::submit_suggestion_feedback_with_edit;
use super::helpers::suggestion_not_found;
use super::mapping::{derive_bound_preset, parse_suggestion_source, parse_suggestion_type};

/// Run the automation action bound to `suggestion_id`, or return a clean
/// `IpcError` explaining why it could not run.
///
/// Flow (each step fails closed, emitting NOTHING on any non-success path so the
/// now-load-bearing scorer signal is never polluted):
/// 1. Reserve the id (reserve-then-execute) — refuse a concurrent double-fire.
/// 2. Look up the live suggestion (manager queue, else storage) — mirrors the
///    `pending_suggestions_snapshot` duality.
/// 3. Re-derive the preset from ITS `(type, source)`; this refuses non-RuleBased
///    / network / LLM origins and disabled automation, and resolves the preset
///    in the live builtins+custom list.
/// 4. `run_workflow` — the full existing gate chain (`ensure_enabled` →
///    confirmation policy → sandbox → per-step audit + storage hash-chain).
/// 5. ONLY on `success`: record the accept feedback (queue→history + scorer +
///    #7913 tally + best-effort server notify) and durably mark `acted_at`.
#[cfg(test)]
pub(crate) async fn run_suggestion_action_inner(
    suggestion_state: &SuggestionRuntimeState,
    storage: &SqliteStorage,
    automation: &AutomationConfig,
    controller: &Arc<dyn AutomationPort>,
    suggestion_id: &str,
) -> Result<(), IpcError> {
    run_suggestion_action_with_edit(
        suggestion_state,
        storage,
        automation,
        controller,
        suggestion_id,
        None,
    )
    .await
}

pub(crate) async fn run_suggestion_action_with_edit(
    suggestion_state: &SuggestionRuntimeState,
    storage: &SqliteStorage,
    automation: &AutomationConfig,
    controller: &Arc<dyn AutomationPort>,
    suggestion_id: &str,
    edited_text: Option<&str>,
) -> Result<(), IpcError> {
    // (1) Reserve-then-execute. The guard releases on every exit path (drop).
    let Some(_reservation) = suggestion_state.try_reserve_action(suggestion_id) else {
        return Err(IpcError::new(
            "validation.invalid_arguments",
            format!("An action is already running for suggestion: {suggestion_id}"),
        ));
    };

    // (2) Resolve the suggestion's own (type, source) — never trust client data.
    let (suggestion_type, source) =
        lookup_suggestion_type_source(suggestion_state, storage, suggestion_id).await?;

    // (3) Re-derive the binding server-side (refuses non-RuleBased/network/LLM,
    //     disabled automation, and dangling preset ids — all via one predicate).
    let Some(preset) = derive_bound_preset(&suggestion_type, &source, automation) else {
        return Err(IpcError::new(
            "validation.invalid_arguments",
            format!("Suggestion has no runnable automation action: {suggestion_id}"),
        ));
    };

    // (4) Execute through the EXISTING gate chain. Block/UserDenied surface as a
    //     CoreError here; a step failure surfaces as Ok(success=false). Neither
    //     emits any feedback.
    let result = controller
        .run_workflow(&preset)
        .await
        .map_err(IpcError::from)?;
    if !result.success {
        return Err(IpcError::new("internal.generic", result.message));
    }

    // (5) Success only. Record the accept feedback via the SAME sink the IPC
    //     accept path uses (queue→history move + scorer + tally + server notify).
    submit_suggestion_feedback_with_edit(
        suggestion_state,
        storage,
        suggestion_id,
        "accept",
        None,
        edited_text,
    )
    .await?;

    // Durably mark acted_at. Best-effort: the manager path may hold a live-queue
    // suggestion that was never persisted (Ok(false)); the storage-fallback path
    // already marked it inside `submit_suggestion_feedback_to_runtime` (idempotent
    // re-mark here). Advisory, like the scorer tally write-through — never fail the
    // command after a successful run.
    if let Err(e) = storage.mark_unified_suggestion_acted(suggestion_id) {
        tracing::warn!(id = %suggestion_id, error = %e, "mark acted after run failed (advisory)");
    }

    Ok(())
}

/// Resolve `(SuggestionType, SuggestionSource)` for a live suggestion, mirroring
/// the `pending_suggestions_snapshot` duality: manager present ⇒ the live queue
/// is authoritative (a suggestion that has left the queue is no longer runnable);
/// manager absent ⇒ read from SQLite.
async fn lookup_suggestion_type_source(
    state: &SuggestionRuntimeState,
    storage: &SqliteStorage,
    suggestion_id: &str,
) -> Result<
    (
        maekon_core::models::suggestion::SuggestionType,
        maekon_core::models::suggestion::SuggestionSource,
    ),
    IpcError,
> {
    if let Some(mgr) = state.manager() {
        let found = {
            let queue = mgr.queue().lock().await;
            let found = queue
                .iter()
                .find(|s| s.suggestion_id == suggestion_id)
                .map(|s| (s.suggestion_type.clone(), s.source.clone()));
            found
        }; // queue lock dropped
        return found.ok_or_else(|| suggestion_not_found(suggestion_id));
    }

    // Storage fallback (no manager). A corrupt/unparseable row is treated as
    // "not found" rather than mis-mapped.
    let row = storage
        .list_suggestions(500)
        .map_err(IpcError::from)?
        .into_iter()
        .find(|row| row.suggestion_id == suggestion_id)
        .ok_or_else(|| suggestion_not_found(suggestion_id))?;
    let suggestion_type = parse_suggestion_type(&row.suggestion_type)
        .ok_or_else(|| suggestion_not_found(suggestion_id))?;
    let source =
        parse_suggestion_source(&row.source).ok_or_else(|| suggestion_not_found(suggestion_id))?;
    Ok((suggestion_type, source))
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use chrono::Utc;
    use maekon_core::error::{CoreError, GuiInteractionError};
    use maekon_core::models::automation::{
        AutomationCommand, CommandResult, ExecutionPolicyDto, GuiExecutionResult,
        PendingConfirmation, PlannedIntentResult, WorkflowResult,
    };
    use maekon_core::models::gui::{
        GuiConfirmRequest, GuiCreateSessionRequest, GuiCreateSessionResponse, GuiExecutionRequest,
        GuiExecutionTicket, GuiHighlightRequest, GuiInteractionSession, GuiSessionEvent,
    };
    use maekon_core::models::intent::{IntentCommand, IntentResult, WorkflowPreset};
    use maekon_core::models::suggestion::{Priority, Suggestion, SuggestionSource, SuggestionType};
    use maekon_core::models::ui_scene::UiScene;
    use tokio::sync::broadcast;

    struct StubAutomation(bool);

    #[async_trait]
    impl AutomationPort for StubAutomation {
        async fn run_workflow(&self, preset: &WorkflowPreset) -> Result<WorkflowResult, CoreError> {
            Ok(WorkflowResult {
                preset_id: preset.id.clone(),
                success: self.0,
                steps_executed: preset.steps.len(),
                total_steps: preset.steps.len(),
                total_elapsed_ms: 0,
                step_results: Vec::new(),
                message: if self.0 { "ok" } else { "step failed" }.to_string(),
            })
        }
        async fn execute_command(
            &self,
            _c: &AutomationCommand,
        ) -> Result<CommandResult, CoreError> {
            unimplemented!()
        }
        async fn execute_intent(&self, _c: &IntentCommand) -> Result<IntentResult, CoreError> {
            unimplemented!()
        }
        async fn execute_intent_hint(
            &self,
            _id: &str,
            _s: &str,
            _h: &str,
        ) -> Result<PlannedIntentResult, CoreError> {
            unimplemented!()
        }
        async fn analyze_scene(
            &self,
            _a: Option<&str>,
            _s: Option<&str>,
        ) -> Result<UiScene, CoreError> {
            unimplemented!()
        }
        async fn analyze_scene_from_image(
            &self,
            _d: Vec<u8>,
            _f: String,
            _a: Option<&str>,
            _s: Option<&str>,
        ) -> Result<UiScene, CoreError> {
            unimplemented!()
        }
        async fn gui_create_session(
            &self,
            _r: GuiCreateSessionRequest,
        ) -> Result<GuiCreateSessionResponse, GuiInteractionError> {
            unimplemented!()
        }
        async fn gui_get_session(
            &self,
            _s: &str,
            _t: &str,
        ) -> Result<GuiInteractionSession, GuiInteractionError> {
            unimplemented!()
        }
        async fn gui_highlight_session(
            &self,
            _s: &str,
            _t: &str,
            _r: GuiHighlightRequest,
        ) -> Result<GuiInteractionSession, GuiInteractionError> {
            unimplemented!()
        }
        async fn gui_confirm_candidate(
            &self,
            _s: &str,
            _t: &str,
            _r: GuiConfirmRequest,
        ) -> Result<GuiExecutionTicket, GuiInteractionError> {
            unimplemented!()
        }
        async fn gui_execute(
            &self,
            _s: &str,
            _t: &str,
            _r: GuiExecutionRequest,
        ) -> Result<GuiExecutionResult, GuiInteractionError> {
            unimplemented!()
        }
        async fn gui_cancel_session(
            &self,
            _s: &str,
            _t: &str,
        ) -> Result<GuiInteractionSession, GuiInteractionError> {
            unimplemented!()
        }
        async fn gui_subscribe_events(
            &self,
            _s: &str,
            _t: &str,
        ) -> Result<broadcast::Receiver<GuiSessionEvent>, GuiInteractionError> {
            unimplemented!()
        }
        async fn list_pending_confirmations(&self) -> Result<Vec<PendingConfirmation>, CoreError> {
            unimplemented!()
        }
        async fn submit_confirmation(&self, _c: &str, _n: &str, _a: bool) -> Result<(), CoreError> {
            unimplemented!()
        }
        async fn list_execution_policies(&self) -> Result<Vec<ExecutionPolicyDto>, CoreError> {
            unimplemented!()
        }
        async fn add_execution_policy(
            &self,
            _p: ExecutionPolicyDto,
        ) -> Result<ExecutionPolicyDto, CoreError> {
            unimplemented!()
        }
        async fn remove_execution_policy(&self, _id: &str) -> Result<bool, CoreError> {
            unimplemented!()
        }
    }

    #[tokio::test]
    async fn run_suggestion_action_with_edit_persists_refined_content_only_on_success() {
        let storage = SqliteStorage::open_in_memory(30).expect("storage");
        storage
            .save_rule_suggestion_sync(&Suggestion {
                suggestion_id: "focus-edit-1".to_string(),
                suggestion_type: SuggestionType::NeedFocusTime,
                content: "Original focus prompt".to_string(),
                priority: Priority::High,
                confidence_score: 0.9,
                relevance_score: 0.9,
                is_actionable: true,
                created_at: Utc::now(),
                expires_at: None,
                source: SuggestionSource::RuleBased,
                reasoning: None,
                context_scope: None,
            })
            .expect("save");
        let state = SuggestionRuntimeState::default();
        let automation = AutomationConfig {
            enabled: true,
            ..Default::default()
        };

        let failing: Arc<dyn AutomationPort> = Arc::new(StubAutomation(false));
        let err = run_suggestion_action_with_edit(
            &state,
            &storage,
            &automation,
            &failing,
            "focus-edit-1",
            Some("  Should not persist on failure  "),
        )
        .await
        .expect_err("failed workflow must not record accept");
        assert_eq!(err.code, "internal.generic");
        assert_eq!(
            storage.list_suggestions(10).expect("still pending")[0].content,
            "Original focus prompt"
        );

        let succeeding: Arc<dyn AutomationPort> = Arc::new(StubAutomation(true));
        run_suggestion_action_with_edit(
            &state,
            &storage,
            &automation,
            &succeeding,
            "focus-edit-1",
            Some("  Refined 45-minute deep work block  "),
        )
        .await
        .expect("successful workflow records refined accept");

        let recent = storage.list_recent_suggestions(10).expect("recent");
        assert_eq!(recent[0].content, "Refined 45-minute deep work block");
        assert!(recent[0].acted_at.is_some());
    }
}
