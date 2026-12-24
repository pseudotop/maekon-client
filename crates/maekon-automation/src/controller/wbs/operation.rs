//! Confirmed choices, their single-use tickets and the recorded outcome of the
//! one cell write each ticket allows. A ticket is consumed before dispatch and is
//! never reopened, so a repeated call can only read what was recorded.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::Utc;
use maekon_core::models::audit::AuditStatus;
use maekon_core::models::automation::wbs::*;
use maekon_core::models::wbs_assignment_candidates::{
    WbsAssignmentCandidate, WbsAssignmentCandidates, WbsCandidateError,
};
use maekon_core::models::wbs_cell_apply::{
    WbsCellApplyRequest, WbsCellTargetError, WbsCellTargetSnapshot, WbsCellWriteOutcome,
};
use maekon_core::ports::automation::wbs::WbsAutomationPort;
use tokio::runtime::Handle;

use super::execution::{
    bounded_read, native_read, RecommendationRuntime, SessionWork, WbsAutomationService, IO_TIMEOUT,
};
use super::{document_session_id, DocumentSessionState, WbsDocumentSessionAccess};

pub(super) const MAX_OPERATIONS: usize = 64;
const TICKET_LIFETIME: Duration = Duration::from_secs(30);

/// One confirmed choice. Retaining the access keeps its session record, so an
/// unproven outcome can still be authenticated and observed later.
pub(super) struct Operation {
    access: WbsDocumentSessionAccess,
    pub(super) ticket: WbsExecutionTicket,
    request: WbsCellApplyRequest,
    board: WbsAssignmentCandidates,
    candidate: WbsAssignmentCandidate,
    generation: u64,
    pub(super) until: Instant,
    view: WbsExecutionView,
}

impl Operation {
    fn is_unused(&self) -> bool {
        *self.view.disposition() == WbsDisposition::Ready
    }

    fn is_settled(&self) -> bool {
        *self.view.disposition() != WbsDisposition::InProgress
            && !is_unproven(*self.view.native_outcome())
    }
}

/// The adapter may have written, and nothing here can prove whether it did.
fn is_unproven(native: WbsNativeOutcome) -> bool {
    matches!(
        native,
        WbsNativeOutcome::OutcomeUnknown | WbsNativeOutcome::AlreadyAttempted
    )
}

impl DocumentSessionState {
    /// Forget settled operations of sessions that can no longer act, so finished
    /// sessions do not hold capacity. Nothing in a live session is evicted.
    pub(super) fn release_settled_operations(&mut self) {
        self.operations.retain(|_, operation| {
            !operation.is_settled() || operation.access.revalidate().is_ok()
        });
    }

    fn operation(
        &self,
        auth: &WbsSessionAuthorization,
        operation: &WbsIdentifier,
    ) -> Result<&Operation, WbsAutomationError> {
        self.operations
            .get(operation.as_str())
            .filter(|recorded| recorded.access.session_id() == auth.session_id())
            .ok_or(WbsAutomationError::OperationNotFound)
    }
}

/// Either the recorded view, or exclusive work that will replace it.
enum Admission<W> {
    Recorded(WbsExecutionView),
    Work(Box<W>),
}

/// One explicit choice whose proof matched the retained recommendation.
struct ConfirmationWork {
    session: SessionWork,
    operation: WbsIdentifier,
    request: WbsCellApplyRequest,
    board: WbsAssignmentCandidates,
    candidate: WbsAssignmentCandidate,
}

/// A verified, consumed ticket and the only input the gate accepts. Dropping it
/// before its outcome was recorded leaves that outcome unknown.
pub(in crate::controller) struct ValidatedWbsExecution {
    session: SessionWork,
    operation: WbsIdentifier,
    request: WbsCellApplyRequest,
    board: WbsAssignmentCandidates,
    deadline: Instant,
    recorded: bool,
}

/// Another look at the original cell of an operation with an unproven outcome.
struct ReadbackWork {
    session: SessionWork,
    request: WbsCellApplyRequest,
    view: WbsExecutionView,
}

#[async_trait]
impl WbsAutomationPort for WbsAutomationService {
    async fn offer_document_consent(&self) -> Result<WbsConsentOffer, WbsAutomationError> {
        WbsAutomationService::offer_document_consent(self).await
    }

    async fn open_session(
        &self,
        acceptance: WbsConsentAcceptance,
    ) -> Result<WbsSessionView, WbsAutomationError> {
        WbsAutomationService::open_session(self, acceptance).await
    }

    async fn recommend(
        &self,
        auth: WbsSessionAuthorization,
    ) -> Result<WbsRecommendationView, WbsAutomationError> {
        WbsAutomationService::recommend(self, auth).await
    }

    /// Exchange one explicit choice for a short-lived ticket. Nothing is written.
    async fn confirm_candidate(
        &self,
        auth: WbsSessionAuthorization,
        choice: WbsCandidateChoice,
    ) -> Result<WbsExecutionTicket, WbsAutomationError> {
        let handle = Handle::try_current().map_err(|_| WbsAutomationError::Unavailable)?;
        let work = self.runtime.reserve_choice(&auth, &choice)?;
        // Dropping the IPC future must not strand a prompt or half an audit trail.
        handle
            .spawn(work.run())
            .await
            .map_err(|_| WbsAutomationError::Unavailable)?
    }

    /// Consume a ticket at most once. A repeated call reads the recorded view.
    async fn execute(
        &self,
        auth: WbsSessionAuthorization,
        ticket: WbsExecutionTicket,
    ) -> Result<WbsExecutionView, WbsAutomationError> {
        let handle = Handle::try_current().map_err(|_| WbsAutomationError::Unavailable)?;
        let work = match self.runtime.begin_execution(&auth, &ticket)? {
            Admission::Recorded(view) => return Ok(view),
            Admission::Work(work) => work,
        };
        match handle.spawn(work.run()).await {
            Ok(view) => Ok(view),
            // A worker that stopped early recorded an unknown outcome on its way out.
            Err(_) => {
                let state = self.runtime.documents.runtime.state()?;
                let recorded = state.operation(&auth, ticket.operation_id())?;
                Ok(recorded.view.clone())
            }
        }
    }

    /// Report the recorded outcome, also after the session ended. Only an unproven
    /// outcome of a live session is observed again, and that never upgrades it.
    async fn read_execution(
        &self,
        auth: WbsSessionAuthorization,
        operation: WbsOperationRef,
    ) -> Result<WbsExecutionView, WbsAutomationError> {
        let handle = Handle::try_current().map_err(|_| WbsAutomationError::Unavailable)?;
        match self
            .runtime
            .begin_readback(&auth, operation.operation_id())?
        {
            Admission::Recorded(view) => Ok(view),
            Admission::Work(work) => handle
                .spawn(work.run())
                .await
                .map_err(|_| WbsAutomationError::Unavailable)?,
        }
    }

    /// Close the session and report its operations. An unused ticket is settled as
    /// cancelled; a write already dispatched keeps its worker and its record.
    async fn cancel_session(
        &self,
        auth: WbsSessionAuthorization,
    ) -> Result<WbsSessionCancellation, WbsAutomationError> {
        let rt = &self.runtime.documents.runtime;
        let mut state = rt.state()?;
        rt.authenticate(&state, &auth)?;
        let session = state
            .sessions
            .get_mut(auth.session_id().as_str())
            .ok_or(WbsAutomationError::InvalidCapability)?;
        session.cancelled.store(true, Ordering::Release);
        session.recommendation = None;
        let operations = state
            .operations
            .values_mut()
            .filter(|operation| operation.access.session_id() == auth.session_id())
            .map(|operation| {
                if operation.is_unused() {
                    operation.view = WbsExecutionView::new(
                        operation.view.operation_id().clone(),
                        WbsDisposition::CancelledBeforeStart,
                        WbsNativeOutcome::NotStarted,
                        WbsReadbackState::NotRead,
                        WbsAuditState::NotStarted,
                    );
                }
                operation.view.clone()
            })
            .collect();
        WbsSessionCancellation::new(auth.session_id().clone(), operations)
    }
}

impl RecommendationRuntime {
    fn reserve_choice(
        self: &Arc<Self>,
        auth: &WbsSessionAuthorization,
        choice: &WbsCandidateChoice,
    ) -> Result<ConfirmationWork, WbsAutomationError> {
        let rt = &self.documents.runtime;
        let mut state = rt.state()?;
        let session = rt.authenticate(&state, auth)?;
        let access = session.access();
        access.revalidate()?;
        session.ensure_idle()?;
        let generation = session.generation;
        let recommendation = session
            .recommendation
            .as_ref()
            .filter(|_| generation == choice.query_generation().value())
            .ok_or(WbsAutomationError::StaleCandidate)?;
        let (target, board) = (&recommendation.target, &recommendation.board);
        let candidate = board
            .source_reference()
            .ok_or(WbsCandidateError::NoCandidates)
            .and_then(|source| board.select(board.query(), source, choice.candidate_id().as_str()))
            .map_err(|_| WbsAutomationError::StaleCandidate)?;
        rt.signer
            .verify_candidate(auth, target, board, candidate, choice.candidate_proof())?;
        let operation = document_session_id()?;
        // A formula-like name is refused here, before another read or a prompt.
        let request = WbsCellApplyRequest::new(
            operation.as_str().into(),
            target.clone(),
            candidate.display_name().into(),
        )
        .map_err(|_| WbsAutomationError::InvalidInput)?;
        let (board, candidate) = (board.clone(), candidate.clone());
        state
            .sessions
            .get_mut(auth.session_id().as_str())
            .ok_or(WbsAutomationError::InvalidCapability)?
            .busy = true;
        Ok(ConfirmationWork {
            session: SessionWork {
                runtime: self.clone(),
                access,
                generation,
            },
            operation,
            request,
            board,
            candidate,
        })
    }

    /// Verify a ticket against its ledger entry and consume it under one lock.
    fn begin_execution(
        self: &Arc<Self>,
        auth: &WbsSessionAuthorization,
        ticket: &WbsExecutionTicket,
    ) -> Result<Admission<ValidatedWbsExecution>, WbsAutomationError> {
        let rt = &self.documents.runtime;
        let mut state = rt.state()?;
        let session = rt.authenticate(&state, auth)?;
        rt.signer.verify_execution_ticket(auth, ticket)?;
        let operation = state.operation(auth, ticket.operation_id())?;
        if operation.ticket != *ticket {
            return Err(WbsAutomationError::InvalidProof);
        }
        if !operation.is_unused() {
            return Ok(Admission::Recorded(operation.view.clone()));
        }
        operation.access.revalidate()?;
        session.ensure_idle()?;
        if operation.generation != session.generation {
            return Err(WbsAutomationError::StaleCandidate);
        }
        let payload = rt.signer.native_payload(
            auth,
            &rt.scope,
            &operation.request,
            &operation.board,
            &operation.candidate,
        )?;
        if payload != *ticket.payload_digest() {
            return Err(WbsAutomationError::InvalidProof);
        }
        // The signed expiry and the monotonic limit both bound the write.
        let remaining = (*ticket.expires_at() - Utc::now())
            .to_std()
            .map_err(|_| WbsAutomationError::Expired)?;
        let now = Instant::now();
        let deadline = operation.until.min(now + remaining);
        if now >= deadline {
            return Err(WbsAutomationError::Expired);
        }
        let access = operation.access.clone();
        let (request, board) = (operation.request.clone(), operation.board.clone());
        let generation = operation.generation;
        let view = WbsExecutionView::new(
            ticket.operation_id().clone(),
            WbsDisposition::InProgress,
            WbsNativeOutcome::NotStarted,
            WbsReadbackState::NotRead,
            WbsAuditState::NotStarted,
        );
        let state = &mut *state;
        let (Some(session), Some(operation)) = (
            state.sessions.get_mut(auth.session_id().as_str()),
            state.operations.get_mut(ticket.operation_id().as_str()),
        ) else {
            return Err(WbsAutomationError::OperationNotFound);
        };
        session.busy = true;
        operation.view = view;
        Ok(Admission::Work(Box::new(ValidatedWbsExecution {
            session: SessionWork {
                runtime: self.clone(),
                access,
                generation,
            },
            operation: ticket.operation_id().clone(),
            request,
            board,
            deadline,
            recorded: false,
        })))
    }

    fn begin_readback(
        self: &Arc<Self>,
        auth: &WbsSessionAuthorization,
        operation: &WbsIdentifier,
    ) -> Result<Admission<ReadbackWork>, WbsAutomationError> {
        let rt = &self.documents.runtime;
        let mut state = rt.state()?;
        let session = rt.authenticate(&state, auth)?;
        let recorded = state.operation(auth, operation)?;
        if session.busy
            || !is_unproven(*recorded.view.native_outcome())
            || recorded.access.revalidate().is_err()
        {
            return Ok(Admission::Recorded(recorded.view.clone()));
        }
        let (access, generation) = (recorded.access.clone(), session.generation);
        let (request, view) = (recorded.request.clone(), recorded.view.clone());
        state
            .sessions
            .get_mut(auth.session_id().as_str())
            .ok_or(WbsAutomationError::InvalidCapability)?
            .busy = true;
        Ok(Admission::Work(Box::new(ReadbackWork {
            session: SessionWork {
                runtime: self.clone(),
                access,
                generation,
            },
            request,
            view,
        })))
    }

    /// Compare the original source, then the original cell, with what the user saw.
    async fn recheck(
        &self,
        access: &WbsDocumentSessionAccess,
        board: &WbsAssignmentCandidates,
        target: &WbsCellTargetSnapshot,
        until: Instant,
    ) -> Result<(), WbsAutomationError> {
        access.revalidate()?;
        bounded_read(
            until.min(Instant::now() + IO_TIMEOUT),
            WbsAutomationError::StaleCandidate,
            self.candidates.revalidate_assignees(board),
        )
        .await?;
        access.revalidate()?;
        native_read(
            until.min(Instant::now() + IO_TIMEOUT),
            self.target.validate_bound_cell(target),
        )
        .await?;
        access.revalidate()
    }

    /// Read the original cell again, wherever the selection is now. Only a finished
    /// comparison of that same cell counts as a match or a mismatch.
    async fn observe(
        &self,
        access: &WbsDocumentSessionAccess,
        request: &WbsCellApplyRequest,
    ) -> WbsReadbackState {
        if access.revalidate().is_err() {
            return WbsReadbackState::NotRead;
        }
        let cell = native_read(
            access.pin.until.min(Instant::now() + IO_TIMEOUT),
            self.target.read_bound_cell(request.target()),
        )
        .await;
        if access.revalidate().is_err() {
            return WbsReadbackState::Unavailable;
        }
        match cell.map(|cell| cell.verify_request(request)) {
            Ok(Ok(())) => WbsReadbackState::Matches,
            Ok(Err(WbsCellTargetError::ReadbackMismatch)) => WbsReadbackState::Mismatch,
            _ => WbsReadbackState::Unavailable,
        }
    }

    /// Keep the latest view. After an unproven outcome the session accepts no new
    /// work, because another write could hide what happened to the first one.
    fn record(&self, view: &WbsExecutionView) {
        let Ok(mut state) = self.documents.runtime.state() else {
            return;
        };
        let state = &mut *state;
        if let Some(operation) = state.operations.get_mut(view.operation_id().as_str()) {
            operation.view = view.clone();
            let session = operation.access.session_id().as_str();
            if let Some(session) = state.sessions.get_mut(session) {
                session.unknown |= is_unproven(*view.native_outcome());
            }
        }
    }
}

impl ConfirmationWork {
    async fn run(self) -> Result<WbsExecutionTicket, WbsAutomationError> {
        let (rt, access) = (&self.session.runtime, &self.session.access);
        rt.audit(access, &self.operation, AuditStatus::Started)
            .await?;
        let checked = self.check().await;
        let status = match checked {
            Ok(()) => AuditStatus::Completed,
            // Nobody approved: a decision about the write, not a defect in it.
            Err(WbsAutomationError::ConfirmationDenied) => AuditStatus::Denied,
            Err(_) => AuditStatus::Failed,
        };
        rt.audit(access, &self.operation, status).await?;
        checked?;
        self.issue()
    }

    async fn check(&self) -> Result<(), WbsAutomationError> {
        let (rt, access) = (&self.session.runtime, &self.session.access);
        let (board, target) = (&self.board, self.request.target());
        rt.recheck(access, board, target, access.pin.until).await?;
        if access.requires_confirmation() {
            access.confirm_cell_apply(&self.operation).await?;
            // The source or the cell may have changed while the user was deciding.
            rt.recheck(access, board, target, access.pin.until).await?;
        }
        Ok(())
    }

    /// Sign the ticket and record its operation, or do neither.
    fn issue(self) -> Result<WbsExecutionTicket, WbsAutomationError> {
        let access = &self.session.access;
        let rt = &self.session.runtime.documents.runtime;
        let auth = access.view().authorization();
        let payload = rt.signer.native_payload(
            auth,
            &rt.scope,
            &self.request,
            &self.board,
            &self.candidate,
        )?;
        let until = access.pin.until.min(Instant::now() + TICKET_LIFETIME);
        let expires_at = access.pin.expires_at().min(Utc::now() + TICKET_LIFETIME);
        let ticket =
            rt.signer
                .execution_ticket(auth, self.operation.clone(), payload, expires_at)?;
        let mut state = rt.state()?;
        access.revalidate()?;
        state.release_settled_operations();
        if state.operations.len() >= MAX_OPERATIONS {
            return Err(WbsAutomationError::CapacityExceeded);
        }
        state.operations.insert(
            self.operation.as_str().into(),
            Operation {
                access: access.clone(),
                ticket: ticket.clone(),
                request: self.request.clone(),
                board: self.board.clone(),
                candidate: self.candidate.clone(),
                generation: self.session.generation,
                until,
                view: WbsExecutionView::new(
                    self.operation.clone(),
                    WbsDisposition::Ready,
                    WbsNativeOutcome::NotStarted,
                    WbsReadbackState::NotRead,
                    WbsAuditState::NotStarted,
                ),
            },
        );
        Ok(ticket)
    }
}

impl ValidatedWbsExecution {
    pub(in crate::controller) fn operation_id(&self) -> &WbsIdentifier {
        &self.operation
    }

    pub(in crate::controller) fn session_id(&self) -> &WbsIdentifier {
        self.session.access.session_id()
    }

    /// Whether the session may still act. The ticket's own deadline is separate:
    /// it limits when the setter may start, not how long its result may take.
    pub(in crate::controller) fn revalidate(&self) -> Result<(), WbsAutomationError> {
        self.session.access.revalidate()
    }

    pub(in crate::controller) async fn recheck(&self) -> Result<(), WbsAutomationError> {
        self.session
            .runtime
            .recheck(
                &self.session.access,
                &self.board,
                self.request.target(),
                self.deadline,
            )
            .await
    }

    /// Only the gate may call this, and only once per ticket. The setter may begin
    /// until the ticket ends or `latest`, whichever comes first.
    pub(in crate::controller) async fn apply(
        &self,
        latest: Instant,
    ) -> Result<WbsCellWriteOutcome, WbsCellTargetError> {
        self.session
            .runtime
            .target
            .apply_bound_cell(&self.request, self.deadline.min(latest))
            .await
    }

    pub(in crate::controller) async fn read_back(&self) -> WbsReadbackState {
        self.session
            .runtime
            .observe(&self.session.access, &self.request)
            .await
    }

    async fn run(mut self) -> WbsExecutionView {
        let runtime = self.session.runtime.clone();
        let gate = runtime
            .documents
            .runtime
            .controller
            .command_execution_gate();
        let view = gate.execute_wbs(&self).await;
        runtime.record(&view);
        self.recorded = true;
        view
    }
}

impl Drop for ValidatedWbsExecution {
    fn drop(&mut self) {
        if !self.recorded {
            self.session.runtime.record(&WbsExecutionView::new(
                self.operation.clone(),
                WbsDisposition::OutcomeUnknown,
                WbsNativeOutcome::OutcomeUnknown,
                WbsReadbackState::Unavailable,
                WbsAuditState::CompletionRejected,
            ));
        }
    }
}

impl ReadbackWork {
    async fn run(self) -> Result<WbsExecutionView, WbsAutomationError> {
        let (rt, access) = (&self.session.runtime, &self.session.access);
        let operation = self.view.operation_id();
        rt.audit(access, operation, AuditStatus::Started).await?;
        let readback = rt.observe(access, &self.request).await;
        let status = match readback {
            WbsReadbackState::Matches | WbsReadbackState::Mismatch => AuditStatus::Completed,
            WbsReadbackState::NotRead | WbsReadbackState::Unavailable => AuditStatus::Failed,
        };
        rt.audit(access, operation, status).await?;
        // Matching text is not evidence that the original setter completed.
        let view = WbsExecutionView::new(
            operation.clone(),
            *self.view.disposition(),
            *self.view.native_outcome(),
            readback,
            *self.view.audit(),
        );
        rt.record(&view);
        Ok(view)
    }
}
