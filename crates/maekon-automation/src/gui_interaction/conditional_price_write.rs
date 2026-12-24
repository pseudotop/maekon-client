//! Single-cell conditional price-write execution coordinator with serialized
//! cancel-vs-commit ordering, lost-response indeterminate tracking, restart
//! persistence, and zero fallback to generic synthetic input (#14444, MK-LIVE-02.2).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use maekon_core::models::gui::PriceWriteRejectReason;
use maekon_core::ports::conditional_price_write::{
    ConditionalPriceWriteAuditEvent, ConditionalPriceWriteOutcome, ConditionalPriceWritePort,
    ConditionalPriceWriteReject, ConditionalPriceWriteRequest, ConditionalWriteClock,
    RuntimeWriteGateSnapshot, TrialSurfaceCompareAndSetCommand, TrialSurfaceMutationResult,
    UnverifiedWriteRecord, WholeKrwInputValue, CONDITIONAL_PRICE_WRITE_EVENT_SCHEMA_VERSION,
};

use super::mock_erp_surface::{MockErpInstanceGrant, TrialSurfaceEndpoint};

/// Supplies the live consent, session, workbook hash, focus, and turn state right before execution.
pub trait RuntimeWriteGateProvider: Send + Sync {
    fn snapshot_for_session(&self, session_id: &str) -> RuntimeWriteGateSnapshot;
}

/// Execution breakpoints used by deterministic fake-clock tests to reproduce
/// cancel-before-commit, cancel-after-commit, and overlapping request races.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionBreakpoint {
    BeforeSurfaceCommit,
    AfterSurfaceCommit,
}

#[async_trait]
pub trait ExecutionBreakpointHook: Send + Sync {
    async fn on_breakpoint(&self, point: ExecutionBreakpoint, request_id: &str, session_id: &str);
}

struct NoopBreakpointHook;

#[async_trait]
impl ExecutionBreakpointHook for NoopBreakpointHook {
    async fn on_breakpoint(
        &self,
        _point: ExecutionBreakpoint,
        _request_id: &str,
        _session_id: &str,
    ) {
    }
}

/// Restart-surviving journal port for indeterminate writes whose reply was lost.
pub trait UnverifiedWriteJournal: Send + Sync {
    fn load_records(&self) -> Vec<UnverifiedWriteRecord>;
    fn append_record(&self, record: UnverifiedWriteRecord);
}

/// In-memory journal shared across simulated app restarts in tests and trial runs.
#[derive(Default)]
pub struct InMemoryUnverifiedWriteJournal {
    records: Mutex<Vec<UnverifiedWriteRecord>>,
}

impl UnverifiedWriteJournal for InMemoryUnverifiedWriteJournal {
    fn load_records(&self) -> Vec<UnverifiedWriteRecord> {
        match self.records.lock() {
            Ok(g) => g.clone(),
            Err(p) => p.into_inner().clone(),
        }
    }

    fn append_record(&self, record: UnverifiedWriteRecord) {
        match self.records.lock() {
            Ok(mut g) => g.push(record),
            Err(p) => p.into_inner().push(record),
        }
    }
}

#[derive(Default)]
struct CoordinatorState {
    seen_request_ids: BTreeSet<String>,
    executed_proposals: BTreeSet<String>,
    stopped_sessions: BTreeSet<String>,
    session_commit_counts: BTreeMap<String, u64>,
    unverified_records: Vec<UnverifiedWriteRecord>,
    audit_events: Vec<ConditionalPriceWriteAuditEvent>,
}

/// Coordinates single-cell conditional price writes over a trusted trial surface
/// without ever synthesizing clicks, keystrokes, clipboard pastes, or Tab/Enter.
pub struct ConditionalPriceWriteCoordinator {
    clock: Arc<dyn ConditionalWriteClock>,
    gate_provider: Arc<dyn RuntimeWriteGateProvider>,
    surface: Arc<dyn TrialSurfaceEndpoint>,
    instance_grant: Option<MockErpInstanceGrant>,
    journal: Arc<dyn UnverifiedWriteJournal>,
    breakpoint_hook: Arc<dyn ExecutionBreakpointHook>,
    execution_serializer: tokio::sync::Mutex<()>,
    state: Mutex<CoordinatorState>,
}

impl ConditionalPriceWriteCoordinator {
    pub fn new(
        clock: Arc<dyn ConditionalWriteClock>,
        gate_provider: Arc<dyn RuntimeWriteGateProvider>,
        surface: Arc<dyn TrialSurfaceEndpoint>,
        instance_grant: Option<MockErpInstanceGrant>,
        journal: Arc<dyn UnverifiedWriteJournal>,
    ) -> Self {
        Self::with_breakpoint_hook(
            clock,
            gate_provider,
            surface,
            instance_grant,
            journal,
            Arc::new(NoopBreakpointHook),
        )
    }

    pub fn with_breakpoint_hook(
        clock: Arc<dyn ConditionalWriteClock>,
        gate_provider: Arc<dyn RuntimeWriteGateProvider>,
        surface: Arc<dyn TrialSurfaceEndpoint>,
        instance_grant: Option<MockErpInstanceGrant>,
        journal: Arc<dyn UnverifiedWriteJournal>,
        breakpoint_hook: Arc<dyn ExecutionBreakpointHook>,
    ) -> Self {
        // Restore any unverified writes from prior runs without auto-retrying or auto-clearing!
        let restored = journal.load_records();
        let seen_from_journal: BTreeSet<String> =
            restored.iter().map(|r| r.request_id.clone()).collect();
        let proposals_from_journal: BTreeSet<String> =
            restored.iter().map(|r| r.proposal_id.clone()).collect();
        let state = CoordinatorState {
            seen_request_ids: seen_from_journal,
            executed_proposals: proposals_from_journal,
            unverified_records: restored,
            ..CoordinatorState::default()
        };
        Self {
            clock,
            gate_provider,
            surface,
            instance_grant,
            journal,
            breakpoint_hook,
            execution_serializer: tokio::sync::Mutex::new(()),
            state: Mutex::new(state),
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, CoordinatorState> {
        match self.state.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_audit(
        guard: &mut CoordinatorState,
        request_id: &str,
        proposal_id: &str,
        session_id: &str,
        event_type: &str,
        committed_writes: u8,
        requires_verification: bool,
        reject_reason: Option<ConditionalPriceWriteReject>,
        emitted_at_ms: i64,
    ) {
        guard.audit_events.push(ConditionalPriceWriteAuditEvent {
            schema_version: CONDITIONAL_PRICE_WRITE_EVENT_SCHEMA_VERSION.to_string(),
            request_id: request_id.to_string(),
            proposal_id: proposal_id.to_string(),
            session_id: session_id.to_string(),
            event_type: event_type.to_string(),
            committed_writes,
            requires_verification,
            reject_reason,
            emitted_at_ms,
        });
    }

    pub fn audit_events(&self) -> Vec<ConditionalPriceWriteAuditEvent> {
        self.lock_state().audit_events.clone()
    }

    pub fn session_committed_writes(&self, session_id: &str) -> u64 {
        self.lock_state()
            .session_commit_counts
            .get(session_id)
            .copied()
            .unwrap_or(0)
    }
}

#[async_trait]
impl ConditionalPriceWritePort for ConditionalPriceWriteCoordinator {
    async fn execute_conditional_write(
        &self,
        request: ConditionalPriceWriteRequest,
    ) -> ConditionalPriceWriteOutcome {
        // Serialize overlapping requests against cancel/commit ordering.
        let _exec_guard = self.execution_serializer.lock().await;

        let plan = &request.consumed_approval.plan;
        let session_id = plan.session_id.clone();
        let proposal_id = request.consumed_approval.proposal_id.clone();
        let request_id = request.request_id.clone();
        let now_ms = self.clock.now_ms();

        // 1. Idempotency, stop state, one-time proposal guard, and unverified-target block.
        {
            let mut guard = self.lock_state();
            if request_id.trim().is_empty() || !guard.seen_request_ids.insert(request_id.clone()) {
                let reason = ConditionalPriceWriteReject::DuplicateRequestId;
                Self::emit_audit(
                    &mut guard,
                    &request_id,
                    &proposal_id,
                    &session_id,
                    "conditional_price_write.rejected",
                    0,
                    false,
                    Some(reason),
                    now_ms,
                );
                return ConditionalPriceWriteOutcome::RejectedZeroWrites { request_id, reason };
            }
            if guard.stopped_sessions.contains(&session_id) {
                Self::emit_audit(
                    &mut guard,
                    &request_id,
                    &proposal_id,
                    &session_id,
                    "conditional_price_write.cancelled_before_write",
                    0,
                    false,
                    None,
                    now_ms,
                );
                return ConditionalPriceWriteOutcome::CancelledBeforeWrite {
                    request_id,
                    proposal_id,
                };
            }
            let has_unverified_on_target = guard.unverified_records.iter().any(|rec| {
                rec.table_id == plan.target.table_id
                    && rec.row_id == plan.target.row_id
                    && rec.field_id == plan.target.field_id
            });
            if has_unverified_on_target {
                let reason = ConditionalPriceWriteReject::PendingUnverifiedOutcomeExists;
                Self::emit_audit(
                    &mut guard,
                    &request_id,
                    &proposal_id,
                    &session_id,
                    "conditional_price_write.rejected",
                    0,
                    true,
                    Some(reason),
                    now_ms,
                );
                return ConditionalPriceWriteOutcome::RejectedZeroWrites { request_id, reason };
            }
            if !guard.executed_proposals.insert(proposal_id.clone()) {
                let reason = ConditionalPriceWriteReject::ApprovalRejected(
                    PriceWriteRejectReason::AlreadyConsumed,
                );
                Self::emit_audit(
                    &mut guard,
                    &request_id,
                    &proposal_id,
                    &session_id,
                    "conditional_price_write.rejected",
                    0,
                    false,
                    Some(reason),
                    now_ms,
                );
                return ConditionalPriceWriteOutcome::RejectedZeroWrites { request_id, reason };
            }
        }

        // 2. Refresh runtime consent, session, workbook hashes, focus, turn, and TTL.
        let gate_snapshot = self.gate_provider.snapshot_for_session(&session_id);
        if let Err(reason) = gate_snapshot.verify_against_plan(plan, now_ms) {
            let mut guard = self.lock_state();
            if let ConditionalPriceWriteReject::UnsupportedSurface(unsup) = reason {
                Self::emit_audit(
                    &mut guard,
                    &request_id,
                    &proposal_id,
                    &session_id,
                    "conditional_price_write.fallback_to_guidance",
                    0,
                    false,
                    Some(reason),
                    now_ms,
                );
                return ConditionalPriceWriteOutcome::FallbackToGuidance {
                    request_id,
                    reason: unsup,
                };
            }
            Self::emit_audit(
                &mut guard,
                &request_id,
                &proposal_id,
                &session_id,
                "conditional_price_write.rejected",
                0,
                false,
                Some(reason),
                now_ms,
            );
            return ConditionalPriceWriteOutcome::RejectedZeroWrites { request_id, reason };
        }

        // 3. Verify trusted trial surface support before building any mutation command.
        if let Err(unsup) = self.surface.preflight_support(&request.surface_instance_id) {
            let mut guard = self.lock_state();
            Self::emit_audit(
                &mut guard,
                &request_id,
                &proposal_id,
                &session_id,
                "conditional_price_write.fallback_to_guidance",
                0,
                false,
                Some(ConditionalPriceWriteReject::UnsupportedSurface(unsup)),
                now_ms,
            );
            return ConditionalPriceWriteOutcome::FallbackToGuidance {
                request_id,
                reason: unsup,
            };
        }

        let Some(grant) = self.instance_grant.as_ref() else {
            let unsup =
                maekon_core::ports::conditional_price_write::UnsupportedSurfaceReason::UntrustedSurfaceInstance;
            let mut guard = self.lock_state();
            Self::emit_audit(
                &mut guard,
                &request_id,
                &proposal_id,
                &session_id,
                "conditional_price_write.fallback_to_guidance",
                0,
                false,
                Some(ConditionalPriceWriteReject::UnsupportedSurface(unsup)),
                now_ms,
            );
            return ConditionalPriceWriteOutcome::FallbackToGuidance {
                request_id,
                reason: unsup,
            };
        };

        let input_value = match WholeKrwInputValue::try_from_plan(plan) {
            Ok(v) => v,
            Err(reason) => {
                let mut guard = self.lock_state();
                Self::emit_audit(
                    &mut guard,
                    &request_id,
                    &proposal_id,
                    &session_id,
                    "conditional_price_write.rejected",
                    0,
                    false,
                    Some(reason),
                    now_ms,
                );
                return ConditionalPriceWriteOutcome::RejectedZeroWrites { request_id, reason };
            }
        };

        // 4. Pre-commit breakpoint: if Escape / Stop arrives before commit, abort with 0 writes.
        self.breakpoint_hook
            .on_breakpoint(
                ExecutionBreakpoint::BeforeSurfaceCommit,
                &request_id,
                &session_id,
            )
            .await;
        {
            let mut guard = self.lock_state();
            if guard.stopped_sessions.contains(&session_id) {
                Self::emit_audit(
                    &mut guard,
                    &request_id,
                    &proposal_id,
                    &session_id,
                    "conditional_price_write.cancelled_before_write",
                    0,
                    false,
                    None,
                    self.clock.now_ms(),
                );
                return ConditionalPriceWriteOutcome::CancelledBeforeWrite {
                    request_id,
                    proposal_id,
                };
            }
        }

        // 5. Authenticate and dispatch single compare-and-set mutation to the trial surface.
        let mut cmd = TrialSurfaceCompareAndSetCommand {
            request_id: request_id.clone(),
            surface_instance_id: request.surface_instance_id.clone(),
            window_id: plan.target.window_id.clone(),
            document_id: plan.target.document_id.clone(),
            table_id: plan.target.table_id.clone(),
            row_id: plan.target.row_id.clone(),
            field_id: plan.target.field_id.clone(),
            column_heading: plan.target.column_heading.clone(),
            expected_target_version: plan.target.target_version,
            item_code: plan.value.item_code.clone(),
            month: plan.value.month,
            unit: plan.value.unit,
            currency: plan.value.currency.clone(),
            input_value,
            auth_tag_hex: String::new(),
        };
        if let Err(reason) = grant.authenticate_command(&mut cmd) {
            let mut guard = self.lock_state();
            Self::emit_audit(
                &mut guard,
                &request_id,
                &proposal_id,
                &session_id,
                "conditional_price_write.rejected",
                0,
                false,
                Some(reason),
                self.clock.now_ms(),
            );
            return ConditionalPriceWriteOutcome::RejectedZeroWrites { request_id, reason };
        }

        let surface_result = self.surface.apply_compare_and_set(cmd).await;

        // 6. Post-commit breakpoint: Escape / Stop arriving here cannot undo an already-committed
        //    write, blocks any further writes, and marks completion for MK-LIVE-02.3 re-read.
        self.breakpoint_hook
            .on_breakpoint(
                ExecutionBreakpoint::AfterSurfaceCommit,
                &request_id,
                &session_id,
            )
            .await;

        let finished_at_ms = self.clock.now_ms();
        let mut guard = self.lock_state();
        match surface_result {
            TrialSurfaceMutationResult::Committed { new_target_version } => {
                let entry = guard
                    .session_commit_counts
                    .entry(session_id.clone())
                    .or_insert(0);
                *entry = entry.saturating_add(1);
                let stopped_after_commit = guard.stopped_sessions.contains(&session_id);
                Self::emit_audit(
                    &mut guard,
                    &request_id,
                    &proposal_id,
                    &session_id,
                    "conditional_price_write.committed_once",
                    1,
                    stopped_after_commit,
                    None,
                    finished_at_ms,
                );
                ConditionalPriceWriteOutcome::CommittedOnce {
                    request_id,
                    proposal_id,
                    new_target_version,
                    requires_reread_confirmation: stopped_after_commit,
                }
            }
            TrialSurfaceMutationResult::Rejected { reason } => {
                if let ConditionalPriceWriteReject::UnsupportedSurface(unsup) = reason {
                    Self::emit_audit(
                        &mut guard,
                        &request_id,
                        &proposal_id,
                        &session_id,
                        "conditional_price_write.fallback_to_guidance",
                        0,
                        false,
                        Some(reason),
                        finished_at_ms,
                    );
                    ConditionalPriceWriteOutcome::FallbackToGuidance {
                        request_id,
                        reason: unsup,
                    }
                } else {
                    Self::emit_audit(
                        &mut guard,
                        &request_id,
                        &proposal_id,
                        &session_id,
                        "conditional_price_write.rejected",
                        0,
                        false,
                        Some(reason),
                        finished_at_ms,
                    );
                    ConditionalPriceWriteOutcome::RejectedZeroWrites { request_id, reason }
                }
            }
            TrialSurfaceMutationResult::ResponseLost => {
                let record = UnverifiedWriteRecord {
                    request_id: request_id.clone(),
                    proposal_id: proposal_id.clone(),
                    session_id: session_id.clone(),
                    surface_instance_id: request.surface_instance_id,
                    table_id: plan.target.table_id.clone(),
                    row_id: plan.target.row_id.clone(),
                    field_id: plan.target.field_id.clone(),
                    recorded_at_ms: finished_at_ms,
                };
                self.journal.append_record(record.clone());
                guard.unverified_records.push(record);
                Self::emit_audit(
                    &mut guard,
                    &request_id,
                    &proposal_id,
                    &session_id,
                    "conditional_price_write.indeterminate",
                    0,
                    true,
                    None,
                    finished_at_ms,
                );
                ConditionalPriceWriteOutcome::IndeterminateNeedsVerification {
                    request_id,
                    proposal_id,
                }
            }
        }
    }

    fn request_stop(&self, session_id: &str) -> bool {
        if session_id.trim().is_empty() {
            return false;
        }
        self.lock_state()
            .stopped_sessions
            .insert(session_id.to_string())
    }

    fn unverified_writes(&self) -> Vec<UnverifiedWriteRecord> {
        self.lock_state().unverified_records.clone()
    }
}

#[cfg(test)]
#[path = "conditional_price_write_tests.rs"]
mod tests;
