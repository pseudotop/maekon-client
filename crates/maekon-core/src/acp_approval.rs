//! Fail-closed ACP `session/request_permission` bridge (ADR-036, #14124).
//!
//! Translates inbound ACP server-to-client `session/request_permission` params
//! into the shared [`CodexApprovalDecider`] pipeline (`is_dangerous` screen,
//! [`crate::ports::codex_approval::ApprovalPolicyPort`],
//! [`crate::ports::audit_log::AuditLogPort`], and
//! [`crate::ports::codex_approval::UiApprovalHook`] with its 30s single-owner
//! timeout) without widening the existing `codex_approval.rs` module.
//!
//! Security invariants:
//! - `allow_always` and `reject_always` are NEVER auto-selected.
//! - `Accept` maps strictly to an option with `kind == "allow_once"`; if none
//!   is offered, the bridge degrades fail-closed to [`AcpPermissionOutcome::Cancelled`].
//! - `Decline`, unknown tool calls, dangerous commands, policy errors, UI drop,
//!   and UI timeout map to `kind == "reject_once"`, or `Cancelled` when absent.

use serde_json::Value;

use crate::codex_approval::CodexApprovalDecider;
use crate::ports::codex_approval::ApprovalDecision;

/// Wire outcome returned to an ACP server for `session/request_permission`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpPermissionOutcome {
    /// Select a single-use option (`allow_once` or `reject_once`) by `optionId`.
    Selected { option_id: String },
    /// Fail-closed cancellation when no safe single-use option matches.
    Cancelled,
}

impl AcpPermissionOutcome {
    /// Encode the outcome into the ACP JSON-RPC `result` payload.
    #[must_use]
    pub fn to_response_payload(&self) -> Value {
        match self {
            Self::Selected { option_id } => serde_json::json!({
                "outcome": {
                    "outcome": "selected",
                    "optionId": option_id,
                }
            }),
            Self::Cancelled => serde_json::json!({
                "outcome": {
                    "outcome": "cancelled",
                }
            }),
        }
    }
}

/// Single-use permission option identifiers extracted from ACP `options`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AcpPermissionOptions {
    pub allow_once_id: Option<String>,
    pub reject_once_id: Option<String>,
}

/// Extract only `allow_once` and `reject_once` option identifiers from an ACP
/// `session/request_permission` payload. `allow_always` and `reject_always`
/// are deliberately ignored so automatic elevation is structurally impossible.
#[must_use]
pub fn extract_permission_options(params: &Value) -> AcpPermissionOptions {
    let mut parsed = AcpPermissionOptions::default();
    let Some(options) = params.get("options").and_then(Value::as_array) else {
        return parsed;
    };

    for option in options {
        let kind = option.get("kind").and_then(Value::as_str);
        let option_id = option
            .get("optionId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty());
        let Some(option_id) = option_id else {
            continue;
        };
        match kind {
            Some("allow_once") if parsed.allow_once_id.is_none() => {
                parsed.allow_once_id = Some(option_id.to_string());
            }
            Some("reject_once") if parsed.reject_once_id.is_none() => {
                parsed.reject_once_id = Some(option_id.to_string());
            }
            _ => {}
        }
    }

    parsed
}

/// Deterministic fail-closed outcome when no approval decider is wired or a
/// request is declined: selects `reject_once` if offered, otherwise `Cancelled`.
#[must_use]
pub fn fail_closed_outcome(params: &Value) -> AcpPermissionOutcome {
    let options = extract_permission_options(params);
    match options.reject_once_id {
        Some(option_id) => AcpPermissionOutcome::Selected { option_id },
        None => AcpPermissionOutcome::Cancelled,
    }
}

/// Map an ACP `session/request_permission` payload into the `(method, params)`
/// contract consumed by [`CodexApprovalDecider::decide`]. Returns `None` for
/// unknown or unparseable tool calls so the decider fails closed and audits.
fn map_acp_tool_call(params: &Value) -> Option<(&'static str, Value)> {
    let tool_call = params.get("toolCall")?.as_object()?;
    let raw_input = tool_call.get("rawInput").and_then(Value::as_object);
    let title = tool_call.get("title").and_then(Value::as_str);
    let kind = tool_call.get("kind").and_then(Value::as_str);

    if let Some(input) = raw_input {
        if let Some(command_val) = input
            .get("command")
            .or_else(|| input.get("CommandLine"))
            .or_else(|| input.get("cmd"))
            .or_else(|| input.get("argv"))
        {
            let mut mapped = serde_json::Map::new();
            if command_val.is_array() {
                mapped.insert("argv".to_string(), command_val.clone());
            } else if let Some(cmd_str) = command_val.as_str() {
                if !cmd_str.trim().is_empty() {
                    mapped.insert("command".to_string(), Value::String(cmd_str.to_string()));
                }
            }
            if !mapped.is_empty() {
                if let Some(cwd) = input
                    .get("cwd")
                    .or_else(|| input.get("Cwd"))
                    .and_then(Value::as_str)
                {
                    mapped.insert("cwd".to_string(), Value::String(cwd.to_string()));
                }
                if let Some(reason) = title {
                    mapped.insert("reason".to_string(), Value::String(reason.to_string()));
                }
                return Some((
                    "item/commandExecution/requestApproval",
                    Value::Object(mapped),
                ));
            }
        }

        if let Some(diff) = input
            .get("diff")
            .or_else(|| input.get("unifiedDiff"))
            .and_then(Value::as_str)
        {
            return Some((
                "item/fileChange/requestApproval",
                serde_json::json!({ "diff": diff }),
            ));
        }
    }

    if matches!(kind, Some("edit")) {
        return Some((
            "item/fileChange/requestApproval",
            serde_json::json!({ "diff": "" }),
        ));
    }

    None
}

/// Evaluate an ACP `session/request_permission` request through the shared
/// fail-closed [`CodexApprovalDecider`].
pub async fn decide_acp_permission(
    decider: &CodexApprovalDecider,
    correlation_id: u64,
    params: &Value,
) -> AcpPermissionOutcome {
    let options = extract_permission_options(params);
    let decision = match map_acp_tool_call(params) {
        Some((method, mapped_params)) => {
            decider.decide(correlation_id, method, &mapped_params).await
        }
        None => {
            decider
                .decide(
                    correlation_id,
                    "acp/session/request_permission/unknown",
                    &serde_json::json!({}),
                )
                .await
        }
    };

    match decision {
        ApprovalDecision::Accept => match options.allow_once_id {
            Some(option_id) => AcpPermissionOutcome::Selected { option_id },
            None => AcpPermissionOutcome::Cancelled,
        },
        ApprovalDecision::Decline => match options.reject_once_id {
            Some(option_id) => AcpPermissionOutcome::Selected { option_id },
            None => AcpPermissionOutcome::Cancelled,
        },
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use tokio::sync::oneshot;

    use crate::codex_approval::CodexApprovalDecider;
    use crate::models::audit::{AuditEntry, AuditLevel, AuditStats, AuditStatus};
    use crate::ports::audit_log::AuditLogPort;
    use crate::ports::codex_approval::{
        ApprovalPolicyPort, DefaultDenyUiHook, PolicyVerdict, UiApprovalContext, UiApprovalHook,
    };

    use super::{
        decide_acp_permission, extract_permission_options, fail_closed_outcome, map_acp_tool_call,
        AcpPermissionOptions, AcpPermissionOutcome,
    };

    struct StaticPolicy(PolicyVerdict);

    #[async_trait]
    impl ApprovalPolicyPort for StaticPolicy {
        async fn verdict_for(
            &self,
            _process_name: &str,
            _args: &[String],
        ) -> Result<PolicyVerdict, String> {
            Ok(self.0.clone())
        }
    }

    #[derive(Default)]
    struct RecordingAudit {
        events: Mutex<Vec<(String, String)>>,
    }

    #[async_trait]
    impl AuditLogPort for RecordingAudit {
        async fn pending_count(&self) -> usize {
            self.events.lock().expect("audit lock").len()
        }
        async fn recent_entries(&self, _limit: usize) -> Vec<AuditEntry> {
            Vec::new()
        }
        async fn entries_by_status(&self, _status: &AuditStatus, _limit: usize) -> Vec<AuditEntry> {
            Vec::new()
        }
        async fn entries_by_action_prefix(&self, _prefix: &str, _limit: usize) -> Vec<AuditEntry> {
            Vec::new()
        }
        async fn stats(&self) -> AuditStats {
            AuditStats {
                total: 0,
                completed: 0,
                failed: 0,
                denied: 0,
                timeout: 0,
            }
        }
        async fn has_pending_batch(&self) -> bool {
            false
        }
        async fn log_event(&self, event_type: &str, _session_id: &str, details: &str) {
            self.events
                .lock()
                .expect("audit lock")
                .push((event_type.to_string(), details.to_string()));
        }
        async fn log_start_if(&self, _l: AuditLevel, _c: &str, _s: &str, _a: &str) {}
        async fn log_complete_with_time(
            &self,
            _l: AuditLevel,
            _c: &str,
            _s: &str,
            _d: &str,
            _e: u64,
        ) {
        }
        async fn drain_batch(&self) -> Vec<AuditEntry> {
            Vec::new()
        }
        async fn drain_all(&self) -> Vec<AuditEntry> {
            Vec::new()
        }
        async fn entries_by_command_id(&self, _command_id: &str, _limit: usize) -> Vec<AuditEntry> {
            Vec::new()
        }
    }

    struct ApproveUiHook;

    #[async_trait]
    impl UiApprovalHook for ApproveUiHook {
        async fn request_approval(&self, _ctx: UiApprovalContext) -> oneshot::Receiver<bool> {
            let (tx, rx) = oneshot::channel();
            let _ = tx.send(true);
            rx
        }
    }

    fn standard_options() -> serde_json::Value {
        serde_json::json!([
            { "optionId": "allow_always_id", "kind": "allow_always" },
            { "optionId": "allow_once_id", "kind": "allow_once" },
            { "optionId": "reject_once_id", "kind": "reject_once" },
            { "optionId": "reject_always_id", "kind": "reject_always" }
        ])
    }

    #[test]
    fn extract_permission_options_ignores_always_and_empty_ids() {
        let params = serde_json::json!({
            "options": [
                { "optionId": "always_allow", "kind": "allow_always" },
                { "optionId": "", "kind": "allow_once" },
                { "optionId": "once_allow", "kind": "allow_once" },
                { "optionId": "second_allow", "kind": "allow_once" },
                { "optionId": "always_reject", "kind": "reject_always" },
                { "optionId": "once_reject", "kind": "reject_once" },
                { "optionId": "second_reject", "kind": "reject_once" }
            ]
        });
        assert_eq!(
            extract_permission_options(&params),
            AcpPermissionOptions {
                allow_once_id: Some("once_allow".to_string()),
                reject_once_id: Some("once_reject".to_string()),
            }
        );

        let only_always = serde_json::json!({
            "options": [{ "optionId": "always_allow", "kind": "allow_always" }]
        });
        assert_eq!(
            extract_permission_options(&only_always),
            AcpPermissionOptions::default()
        );
    }

    #[test]
    fn fail_closed_outcome_prefers_reject_once_or_cancels_and_serializes() {
        let with_reject = serde_json::json!({ "options": standard_options() });
        let selected = fail_closed_outcome(&with_reject);
        assert_eq!(
            selected,
            AcpPermissionOutcome::Selected {
                option_id: "reject_once_id".to_string()
            }
        );
        assert_eq!(
            selected.to_response_payload(),
            serde_json::json!({
                "outcome": { "outcome": "selected", "optionId": "reject_once_id" }
            })
        );

        let without_reject = serde_json::json!({
            "options": [{ "optionId": "allow_once_id", "kind": "allow_once" }]
        });
        let cancelled = fail_closed_outcome(&without_reject);
        assert_eq!(cancelled, AcpPermissionOutcome::Cancelled);
        assert_eq!(
            cancelled.to_response_payload(),
            serde_json::json!({ "outcome": { "outcome": "cancelled" } })
        );
    }

    #[tokio::test]
    async fn decide_acp_permission_fails_closed_under_default_deny_hook() {
        let audit = Arc::new(RecordingAudit::default());
        let decider = CodexApprovalDecider::new(
            Arc::new(StaticPolicy(PolicyVerdict::NoMatch)),
            audit.clone(),
            Arc::new(DefaultDenyUiHook),
        );
        let params = serde_json::json!({
            "toolCall": {
                "title": "Run shell command",
                "rawInput": { "CommandLine": "echo hello", "Cwd": "/tmp" }
            },
            "options": standard_options()
        });

        let outcome = decide_acp_permission(&decider, 1, &params).await;
        assert_eq!(
            outcome,
            AcpPermissionOutcome::Selected {
                option_id: "reject_once_id".to_string()
            }
        );
        assert!(
            !audit.events.lock().expect("audit lock").is_empty(),
            "denied ACP permission must be audited"
        );
    }

    #[tokio::test]
    async fn decide_acp_permission_selects_allow_once_never_allow_always() {
        let decider = CodexApprovalDecider::new(
            Arc::new(StaticPolicy(PolicyVerdict::NoMatch)),
            Arc::new(RecordingAudit::default()),
            Arc::new(ApproveUiHook),
        );
        let with_allow_once = serde_json::json!({
            "toolCall": {
                "title": "Run status",
                "rawInput": { "argv": ["git", "status"] }
            },
            "options": standard_options()
        });
        assert_eq!(
            decide_acp_permission(&decider, 2, &with_allow_once).await,
            AcpPermissionOutcome::Selected {
                option_id: "allow_once_id".to_string()
            }
        );

        let only_allow_always = serde_json::json!({
            "toolCall": {
                "title": "Run status",
                "rawInput": { "command": "git status" }
            },
            "options": [
                { "optionId": "allow_always_id", "kind": "allow_always" },
                { "optionId": "reject_once_id", "kind": "reject_once" }
            ]
        });
        assert_eq!(
            decide_acp_permission(&decider, 3, &only_allow_always).await,
            AcpPermissionOutcome::Cancelled
        );
    }

    #[tokio::test]
    async fn decide_acp_permission_blocks_dangerous_commands_even_with_auto_policy() {
        let decider = CodexApprovalDecider::new(
            Arc::new(StaticPolicy(PolicyVerdict::Auto {
                policy_id: "auto-1".to_string(),
                allow_network: false,
            })),
            Arc::new(RecordingAudit::default()),
            Arc::new(ApproveUiHook),
        );
        let dangerous = serde_json::json!({
            "toolCall": {
                "title": "Delete root",
                "rawInput": { "command": "rm -rf /" }
            },
            "options": standard_options()
        });
        assert_eq!(
            decide_acp_permission(&decider, 4, &dangerous).await,
            AcpPermissionOutcome::Selected {
                option_id: "reject_once_id".to_string()
            }
        );
    }

    #[tokio::test]
    async fn decide_acp_permission_handles_file_edits_and_unknown_tool_calls() {
        let approving_decider = CodexApprovalDecider::new(
            Arc::new(StaticPolicy(PolicyVerdict::NoMatch)),
            Arc::new(RecordingAudit::default()),
            Arc::new(ApproveUiHook),
        );
        let edit_with_diff = serde_json::json!({
            "toolCall": {
                "title": "Edit file",
                "kind": "edit",
                "rawInput": { "diff": "--- a\n+++ b\n+hello\n" }
            },
            "options": standard_options()
        });
        assert_eq!(
            decide_acp_permission(&approving_decider, 5, &edit_with_diff).await,
            AcpPermissionOutcome::Selected {
                option_id: "allow_once_id".to_string()
            }
        );

        let edit_without_diff = serde_json::json!({
            "toolCall": { "title": "Edit file", "kind": "edit" },
            "options": standard_options()
        });
        assert_eq!(
            decide_acp_permission(&approving_decider, 6, &edit_without_diff).await,
            AcpPermissionOutcome::Selected {
                option_id: "allow_once_id".to_string()
            }
        );

        let unknown = serde_json::json!({
            "toolCall": { "title": "mystery_action" },
            "options": [
                { "optionId": "allow_once_id", "kind": "allow_once" }
            ]
        });
        assert_eq!(
            decide_acp_permission(&approving_decider, 7, &unknown).await,
            AcpPermissionOutcome::Cancelled
        );
    }

    #[test]
    fn map_acp_tool_call_handles_command_cwd_reason_blank_and_diff() {
        let cmd_params = serde_json::json!({
            "toolCall": {
                "title": "List files",
                "rawInput": { "command": "ls -la", "cwd": "/work" }
            }
        });
        let (method, mapped) = map_acp_tool_call(&cmd_params).expect("command tool call maps");
        assert_eq!(method, "item/commandExecution/requestApproval");
        assert_eq!(mapped["command"], "ls -la");
        assert_eq!(mapped["cwd"], "/work");
        assert_eq!(mapped["reason"], "List files");

        let blank_cmd = serde_json::json!({
            "toolCall": {
                "title": "Blank",
                "rawInput": { "command": "   " }
            }
        });
        assert_eq!(map_acp_tool_call(&blank_cmd), None);

        let unified_diff = serde_json::json!({
            "toolCall": {
                "rawInput": { "unifiedDiff": "+line\n" }
            }
        });
        let (diff_method, diff_mapped) =
            map_acp_tool_call(&unified_diff).expect("unifiedDiff maps to fileChange");
        assert_eq!(diff_method, "item/fileChange/requestApproval");
        assert_eq!(diff_mapped["diff"], "+line\n");
    }
}
