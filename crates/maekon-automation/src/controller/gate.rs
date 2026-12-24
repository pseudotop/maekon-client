use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::RwLock;

use super::wbs::ValidatedWbsExecution;
use crate::action_dispatcher::AutomationActionDispatcher;
use crate::audit::{AuditError, AuditLogger};
use crate::error::AutomationError;
use crate::policy::{AuditLevel, PolicyClient};
use crate::resolver;
use maekon_core::config::SandboxConfig;
use maekon_core::models::audit::AuditStatus;
use maekon_core::models::automation::wbs::{
    WbsAuditState, WbsDisposition, WbsExecutionView, WbsNativeOutcome, WbsReadbackState,
};
use maekon_core::models::automation::{
    AutomationAction, AutomationCommand, CommandOrigin, CommandResult,
};
use maekon_core::models::wbs_cell_apply::{WbsCellTargetError, WbsCellWriteOutcome};

pub(super) const GUI_SESSION_POLICY_TOKEN: &str = "gui-session";
pub(super) const INTENT_HINT_POLICY_TOKEN: &str = "intent-hint";
pub(super) const SCENE_ACTION_POLICY_TOKEN: &str = "scene-action";
pub(super) const WORKFLOW_STEP_POLICY_TOKEN: &str = "workflow-step";

const WBS_APPLY: &str = "wbs_assignee_cell_apply";
const WBS_APPLY_UNKNOWN: &str = "wbs_assignee_cell_apply_outcome_unknown";
const WBS_IO_TIMEOUT: Duration = Duration::from_secs(7);
/// Kept for the answer of a setter that began at the last allowed moment.
const WBS_ANSWER_TIME: Duration = Duration::from_secs(2);

// POLICY_TOKEN_VALIDATION_RESERVED_FOR_EXTERNAL_PRODUCERS:
// The signed `PolicyClient::validate_command` path is intentionally reserved for
// a future external AutomationCommand producer. Current production flows mint
// only in-process sentinel tokens and are gated by AutomationConfig confirmation,
// scene-action privacy policy, GUI execution tickets, and sandbox enforcement.
// Any new production caller that wants direct `execute_command` must first wire
// a signed-token issuance plan, signing-secret lifecycle, and command-scope tests.

#[derive(Clone)]
pub(super) struct CommandExecutionGate {
    policy_client: Arc<PolicyClient>,
    audit_logger: Arc<RwLock<AuditLogger>>,
    action_dispatcher: Arc<dyn AutomationActionDispatcher>,
    base_sandbox_config: SandboxConfig,
}

impl CommandExecutionGate {
    pub(super) fn new(
        policy_client: Arc<PolicyClient>,
        audit_logger: Arc<RwLock<AuditLogger>>,
        action_dispatcher: Arc<dyn AutomationActionDispatcher>,
        base_sandbox_config: SandboxConfig,
    ) -> Self {
        Self {
            policy_client,
            audit_logger,
            action_dispatcher,
            base_sandbox_config,
        }
    }

    pub(super) fn uses_internal_policy_token(policy_token: &str) -> bool {
        matches!(
            policy_token,
            GUI_SESSION_POLICY_TOKEN
                | INTENT_HINT_POLICY_TOKEN
                | SCENE_ACTION_POLICY_TOKEN
                | WORKFLOW_STEP_POLICY_TOKEN
        )
    }

    /// #6333 A20 / E42.14: a command may use the internal-token path ONLY when
    /// it was minted in-process (`Internal`) AND carries one of the four sentinel
    /// tokens. A deserialized/external command carrying a sentinel string is
    /// rejected here because deserialization always yields `CommandOrigin::External`.
    ///
    /// See `POLICY_TOKEN_VALIDATION_RESERVED_FOR_EXTERNAL_PRODUCERS` above: this
    /// split is deliberate until a production external policy-token issuer exists.
    pub(super) fn is_trusted_internal(origin: CommandOrigin, policy_token: &str) -> bool {
        origin == CommandOrigin::Internal && Self::uses_internal_policy_token(policy_token)
    }

    pub(super) async fn resolve_for_command(
        &self,
        cmd: &AutomationCommand,
    ) -> (SandboxConfig, AuditLevel) {
        if Self::is_trusted_internal(cmd.origin, &cmd.policy_token) {
            return (
                resolver::enforceable_strict_config(
                    &self.base_sandbox_config,
                    &self.action_dispatcher.sandbox_capabilities(),
                ),
                AuditLevel::Basic,
            );
        }

        match self
            .policy_client
            .get_policy_for_token(&cmd.policy_token)
            .await
        {
            Some(policy) => {
                let config = resolver::resolve_sandbox_config(&policy, &self.base_sandbox_config);
                (config, policy.audit_level)
            }
            None => {
                let config = resolver::default_strict_config(&self.base_sandbox_config);
                (config, AuditLevel::Basic)
            }
        }
    }

    pub(super) async fn effective_timeout_ms(&self, cmd: &AutomationCommand) -> Option<u64> {
        let (resolved_config, _) = self.resolve_for_command(cmd).await;
        cmd.timeout_ms.or(if resolved_config.max_cpu_time_ms > 0 {
            Some(resolved_config.max_cpu_time_ms)
        } else {
            None
        })
    }

    pub(super) async fn execute(
        &self,
        cmd: &AutomationCommand,
    ) -> Result<CommandResult, AutomationError> {
        if !Self::is_trusted_internal(cmd.origin, &cmd.policy_token)
            && !self.policy_client.validate_command(cmd).await?
        {
            let mut logger = self.audit_logger.write().await;
            logger.log_denied(
                &cmd.command_id,
                &cmd.session_id,
                &audit_action_label(&cmd.action),
            );
            return Ok(CommandResult::Denied);
        }

        let (resolved_config, audit_level) = self.resolve_for_command(cmd).await;
        if let Err(reason) = resolver::validate_sandbox_config_permission_profile_v2_runtime_support(
            &resolved_config,
        ) {
            let message = format!("permission profile v2 runtime unsupported: {reason}");
            let mut logger = self.audit_logger.write().await;
            logger.log_failed(&cmd.command_id, &cmd.session_id, &message);
            return Ok(CommandResult::Failed(message));
        }

        {
            let mut logger = self.audit_logger.write().await;
            // #8045 C2: at AuditLevel::Full the audit trail is a hard precondition.
            // If the start entry cannot be durably recorded (bounded buffer at
            // capacity or persistence back-pressure), DENY the command fail-closed
            // rather than execute it unaudited. Levels below Full record
            // best-effort and never return Err here.
            if let Err(e) = logger.try_log_start_if(
                audit_level,
                &cmd.command_id,
                &cmd.session_id,
                &audit_action_label(&cmd.action),
            ) {
                drop(logger);
                tracing::warn!(
                    command_id = %cmd.command_id,
                    error = %e,
                    "audit start failed at Full level; denying command fail-closed"
                );
                return Ok(CommandResult::Denied);
            }
        }

        let timeout_ms = cmd.timeout_ms.or(if resolved_config.max_cpu_time_ms > 0 {
            Some(resolved_config.max_cpu_time_ms)
        } else {
            None
        });

        let start = Instant::now();

        let result = if let Some(timeout) = timeout_ms {
            let duration = std::time::Duration::from_millis(timeout);
            match tokio::time::timeout(
                duration,
                self.action_dispatcher
                    .dispatch(&cmd.action, &resolved_config),
            )
            .await
            {
                Ok(result) => result,
                Err(_elapsed) => {
                    let mut logger = self.audit_logger.write().await;
                    logger.log_timeout(&cmd.command_id, &cmd.session_id, timeout);
                    return Ok(CommandResult::Timeout);
                }
            }
        } else {
            self.action_dispatcher
                .dispatch(&cmd.action, &resolved_config)
                .await
        };

        let elapsed_ms = start.elapsed().as_millis() as u64;

        {
            let mut logger = self.audit_logger.write().await;
            // Record the REAL outcome status, not a hardcoded Completed (review4 A1).
            // Failed dispatches — including sandbox containment failures — must be
            // durably audited as Failed so entries_by_status/stats and the hash
            // chain do not misreport them as Completed.
            let (action_type, status) = match &result {
                CommandResult::Success => ("complete", AuditStatus::Completed),
                CommandResult::Failed(_) => ("failed", AuditStatus::Failed),
                CommandResult::Denied => ("denied", AuditStatus::Denied),
                CommandResult::Timeout => ("timeout", AuditStatus::Timeout),
            };
            logger.log_with_status_and_time(
                audit_level,
                &cmd.command_id,
                &cmd.session_id,
                action_type,
                status,
                &format!("{result:?}"),
                elapsed_ms,
            );
        }

        Ok(result)
    }
}

/// The typed path beside the generic one: one consumed WBS ticket, one literal
/// cell update. It takes no command, changes no sandbox profile and builds no GUI
/// action, so nothing but a validated ticket can reach the native setter.
impl CommandExecutionGate {
    pub(super) async fn execute_wbs(&self, input: &ValidatedWbsExecution) -> WbsExecutionView {
        let started = Instant::now();
        let view = |disposition, native, readback, audit| {
            WbsExecutionView::new(
                input.operation_id().clone(),
                disposition,
                native,
                readback,
                audit,
            )
        };
        // Full audit is a hard precondition, so a refused start writes nothing.
        let accepted = self.record_wbs(|audit| {
            audit.try_log_start_if(
                AuditLevel::Full,
                input.operation_id().as_str(),
                input.session_id().as_str(),
                WBS_APPLY,
            )
        });
        if !accepted.await {
            return view(
                WbsDisposition::Denied,
                WbsNativeOutcome::NotStarted,
                WbsReadbackState::NotRead,
                WbsAuditState::NotStarted,
            );
        }
        // Waiting for the audit may have outlived the ticket or the consent.
        let native = match input.recheck().await {
            Ok(()) => dispatch_wbs(input).await,
            Err(_) => WbsNativeOutcome::NotStarted,
        };
        let readback = match native {
            WbsNativeOutcome::WrittenUnverified
            | WbsNativeOutcome::AlreadyAttempted
            | WbsNativeOutcome::OutcomeUnknown => input.read_back().await,
            WbsNativeOutcome::NotStarted
            | WbsNativeOutcome::CancelledBeforeStart
            | WbsNativeOutcome::Rejected => WbsReadbackState::NotRead,
        };
        let (disposition, action, status) = match (native, readback) {
            (WbsNativeOutcome::WrittenUnverified, WbsReadbackState::Matches) => (
                WbsDisposition::AppliedVerified,
                WBS_APPLY,
                AuditStatus::Completed,
            ),
            (WbsNativeOutcome::WrittenUnverified, _) => (
                WbsDisposition::ReadbackMismatch,
                WBS_APPLY,
                AuditStatus::Failed,
            ),
            (WbsNativeOutcome::CancelledBeforeStart, _) => (
                WbsDisposition::CancelledBeforeStart,
                WBS_APPLY,
                AuditStatus::Failed,
            ),
            (WbsNativeOutcome::NotStarted | WbsNativeOutcome::Rejected, _) => {
                (WbsDisposition::Denied, WBS_APPLY, AuditStatus::Denied)
            }
            (WbsNativeOutcome::AlreadyAttempted, _) => (
                WbsDisposition::AlreadyAttempted,
                WBS_APPLY_UNKNOWN,
                AuditStatus::Timeout,
            ),
            (WbsNativeOutcome::OutcomeUnknown, _) => (
                WbsDisposition::OutcomeUnknown,
                WBS_APPLY_UNKNOWN,
                AuditStatus::Timeout,
            ),
        };
        let completed = self.record_wbs(|audit| {
            audit.try_log_with_status_and_time(
                AuditLevel::Full,
                input.operation_id().as_str(),
                input.session_id().as_str(),
                action,
                status,
                // The audit masks `name=Value` as a possible key, so keep them apart.
                &format!("native: {native:?}, readback: {readback:?}"),
                started.elapsed().as_millis() as u64,
            )
        });
        // A lost terminal entry cannot undo the write, but it is not a success.
        if completed.await {
            view(
                disposition,
                native,
                readback,
                WbsAuditState::CompletionAccepted,
            )
        } else {
            view(
                WbsDisposition::AuditCompletionFailed,
                native,
                readback,
                WbsAuditState::CompletionRejected,
            )
        }
    }

    /// Whether a durable sink accepted the entry within the bound.
    async fn record_wbs(
        &self,
        entry: impl FnOnce(&mut AuditLogger) -> Result<(), AuditError>,
    ) -> bool {
        match tokio::time::timeout(WBS_IO_TIMEOUT, self.audit_logger.write()).await {
            Ok(mut audit) => audit.has_persistence() && entry(&mut audit).is_ok(),
            Err(_) => false,
        }
    }
}

/// Call the adapter once and wait for its answer. A wait that ends early does not
/// prove that the queued native setter stopped, so it is unknown, never a refusal.
/// The setter must begin early enough to answer within the wait, so a write still
/// queued at its end comes too late. When the session ends sooner, dropping the call
/// is all the adapter sees, and it has to withdraw the queued write by itself.
async fn dispatch_wbs(input: &ValidatedWbsExecution) -> WbsNativeOutcome {
    let end = Instant::now() + WBS_IO_TIMEOUT;
    let apply = input.apply(end - WBS_ANSWER_TIME);
    tokio::pin!(apply);
    let limit = tokio::time::sleep_until(end.into());
    tokio::pin!(limit);
    let mut checks = tokio::time::interval(Duration::from_millis(50));
    let result = loop {
        tokio::select! {
            biased;
            result = &mut apply => break result,
            _ = &mut limit => return WbsNativeOutcome::OutcomeUnknown,
            _ = checks.tick() => if input.revalidate().is_err() {
                return WbsNativeOutcome::OutcomeUnknown;
            },
        }
    };
    match result {
        Ok(WbsCellWriteOutcome::WrittenUnverified) => WbsNativeOutcome::WrittenUnverified,
        Ok(WbsCellWriteOutcome::AlreadyAttempted) => WbsNativeOutcome::AlreadyAttempted,
        Err(WbsCellTargetError::CancelledBeforeStart) => WbsNativeOutcome::CancelledBeforeStart,
        // The adapter lost track of a call that may have reached the cell.
        Err(
            WbsCellTargetError::OutcomeUnknown
            | WbsCellTargetError::Unavailable
            | WbsCellTargetError::ReadbackMismatch,
        ) => WbsNativeOutcome::OutcomeUnknown,
        // The port allows these only when the setter did not change the cell.
        Err(
            WbsCellTargetError::Unsupported
            | WbsCellTargetError::InvalidInput
            | WbsCellTargetError::StaleTarget
            | WbsCellTargetError::ReadOnly
            | WbsCellTargetError::Protected
            | WbsCellTargetError::UnsupportedSelection
            | WbsCellTargetError::FormulaCell
            | WbsCellTargetError::WriteFailed,
        ) => WbsNativeOutcome::Rejected,
    }
}

pub(super) fn audit_action_label(action: &AutomationAction) -> String {
    match action {
        AutomationAction::MouseMove { x, y } => format!("MouseMove {{ x={x}, y={y} }}"),
        AutomationAction::MouseClick { button, x, y } => {
            format!("MouseClick {{ button={button}, x={x}, y={y} }}")
        }
        AutomationAction::KeyType { text } => {
            format!("KeyType {{ text_len={} }}", text.chars().count())
        }
        AutomationAction::KeyPress { key } => format!("KeyPress {{ key={key} }}"),
        AutomationAction::KeyRelease { key } => format!("KeyRelease {{ key={key} }}"),
        AutomationAction::Hotkey { keys } => format!("Hotkey {{ keys={} }}", keys.join("+")),
    }
}

#[cfg(test)]
mod a20_tests {
    use super::CommandExecutionGate;
    use maekon_core::models::automation::CommandOrigin;

    #[test]
    fn is_trusted_internal_requires_both_internal_origin_and_sentinel_token() {
        // #6333 A20: bypass eligibility = Internal origin AND a sentinel token.
        // internal token + Internal origin → trusted
        assert!(CommandExecutionGate::is_trusted_internal(
            CommandOrigin::Internal,
            "gui-session"
        ));
        // internal token string but External origin (e.g. deserialized) → NOT trusted
        assert!(!CommandExecutionGate::is_trusted_internal(
            CommandOrigin::External,
            "gui-session"
        ));
        // external token + Internal origin → not a sentinel, so not internal anyway
        assert!(!CommandExecutionGate::is_trusted_internal(
            CommandOrigin::Internal,
            "test-pol:nonce"
        ));
    }
}
