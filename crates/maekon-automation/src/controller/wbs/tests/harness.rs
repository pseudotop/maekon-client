//! One scripted cell, a controllable source and a selective audit sink behind the
//! same port the app uses.

use super::*;
use crate::audit::{AuditEntry, AuditLogger, AuditPersistError, AuditPersistence, AuditStatus};
use crate::controller::wbs::{WbsAutomationService, WbsDocumentSessions};
use maekon_core::config::{ConfirmationRequirement, PiiFilterLevel};
use maekon_core::ports::automation::wbs::WbsAutomationPort;
use maekon_core::ports::pii_sanitizer::PiiSanitizer;
use maekon_core::ports::wbs_assignment_candidates::WbsAssignmentCandidatesPort;
use maekon_core::ports::wbs_cell_target::WbsCellTargetPort;
use maekon_core::secret_redaction::redact_secrets_with_marker;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use tokio::time::timeout;

pub(super) type Facts = (
    WbsDisposition,
    WbsNativeOutcome,
    WbsReadbackState,
    WbsAuditState,
);
pub(super) const APPLIED: Facts = (
    WbsDisposition::AppliedVerified,
    WbsNativeOutcome::WrittenUnverified,
    WbsReadbackState::Matches,
    WbsAuditState::CompletionAccepted,
);
/// How closing a session settles a ticket that was never used.
pub(super) const CLOSED_UNUSED: Facts = (
    WbsDisposition::CancelledBeforeStart,
    WbsNativeOutcome::NotStarted,
    WbsReadbackState::NotRead,
    WbsAuditState::NotStarted,
);
pub(super) const AUTHORITY_CHANGES: [&str; 6] = [
    "closed", "erasure", "disabled", "sandbox", "blocked", "reloaded",
];
pub(super) const FIRST: usize = 0;
pub(super) const SECOND: usize = 1;
pub(super) const INELIGIBLE: usize = 2;
pub(super) const FORMULA: usize = 3;

pub(super) fn facts(view: &WbsExecutionView) -> Facts {
    (
        *view.disposition(),
        *view.native_outcome(),
        *view.readback(),
        *view.audit(),
    )
}

/// A point where the next caller stops until the test lets it go.
pub(super) struct Hold {
    armed: AtomicBool,
    entered: Semaphore,
    release: Semaphore,
}
impl Hold {
    fn new() -> Self {
        Self {
            armed: AtomicBool::new(false),
            entered: Semaphore::new(0),
            release: Semaphore::new(0),
        }
    }
    pub(super) fn arm(&self) {
        self.armed.store(true, Ordering::SeqCst);
    }
    pub(super) async fn entered(&self) -> TestResult {
        timeout(Duration::from_secs(2), self.entered.acquire())
            .await??
            .forget();
        Ok(())
    }
    pub(super) fn release(&self) {
        self.release.add_permits(1);
    }
    async fn pass(&self) {
        if self.armed.swap(false, Ordering::SeqCst) {
            self.entered.add_permits(1);
            self.release
                .acquire()
                .await
                .expect("The hold stays open")
                .forget();
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Read {
    Value,
    OtherCell,
    Fails,
}

pub(super) struct Cell {
    target: WbsCellTargetSnapshot,
    pub(super) value: Mutex<String>,
    /// Whether the setter changes the cell, and what the adapter then reports.
    pub(super) script: Mutex<(bool, Result<WbsCellWriteOutcome, WbsCellTargetError>)>,
    pub(super) read: Mutex<Read>,
    pub(super) panics: AtomicBool,
    pub(super) dispatches: AtomicUsize,
    pub(super) reads: AtomicUsize,
    pub(super) deadline: Mutex<Option<Instant>>,
    pub(super) validating: Hold,
    pub(super) applying: Hold,
    pub(super) reading: Hold,
}
impl Cell {
    fn now(&self) -> Result<WbsCellTargetSnapshot, WbsCellTargetError> {
        WbsCellTargetSnapshot::new(
            self.target.binding().clone(),
            self.target.identity().clone(),
            self.value.lock().expect("cell").clone(),
            None,
        )
    }
}
#[async_trait::async_trait]
impl WbsCellTargetPort for Cell {
    async fn capture_selection(&self) -> Result<WbsCellTargetSnapshot, WbsCellTargetError> {
        self.now()
    }
    async fn validate_bound_cell(
        &self,
        target: &WbsCellTargetSnapshot,
    ) -> Result<(), WbsCellTargetError> {
        self.validating.pass().await;
        target.ensure_unchanged(&self.now()?)
    }
    async fn read_bound_cell(
        &self,
        target: &WbsCellTargetSnapshot,
    ) -> Result<WbsBoundCellReadback, WbsCellTargetError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.reading.pass().await;
        let binding = match *self.read.lock().expect("read script") {
            Read::Fails => return Err(WbsCellTargetError::Unavailable),
            Read::OtherCell => WbsCellBinding::new("other-binding".into(), 1)?,
            Read::Value => target.binding().clone(),
        };
        let value = self.value.lock().expect("cell").clone();
        WbsBoundCellReadback::new(binding, target.identity().clone(), value)
    }
    async fn apply_bound_cell(
        &self,
        request: &WbsCellApplyRequest,
        deadline: Instant,
    ) -> Result<WbsCellWriteOutcome, WbsCellTargetError> {
        self.dispatches.fetch_add(1, Ordering::SeqCst);
        *self.deadline.lock().expect("deadline") = Some(deadline);
        assert!(request.target() == &self.target || self.dispatches.load(Ordering::SeqCst) > 1);
        assert!(!self.panics.load(Ordering::SeqCst), "Scripted adapter stop");
        let (writes, answer) = *self.script.lock().expect("write script");
        if writes {
            *self.value.lock().expect("cell") = request.assignee_text().into();
        }
        self.applying.pass().await;
        answer
    }
}

pub(super) struct Source {
    template: WbsAssignmentCandidates,
    pub(super) changed: AtomicBool,
    pub(super) empty: AtomicBool,
    pub(super) checks: AtomicUsize,
    pub(super) checking: Hold,
}
#[async_trait::async_trait]
impl WbsAssignmentCandidatesPort for Source {
    async fn recommend_assignees(
        &self,
        query: &WbsCandidateQuery,
    ) -> Result<WbsAssignmentCandidates, WbsCandidateError> {
        let source = self
            .template
            .source()
            .ok_or(WbsCandidateError::InvalidResponse)?;
        let first = &self.template.candidates()[0];
        let candidates = [
            ("Synthetic assignee", true),
            ("Second assignee", true),
            ("Busy assignee", false),
            ("=1+1", true),
        ]
        .into_iter()
        .zip(1..)
        .map(|((name, eligible), rank)| {
            WbsAssignmentCandidate::new(
                WbsCandidateIdentity::new(
                    format!("candidate-{rank}"),
                    "c".repeat(64),
                    format!("user-{rank}"),
                )?,
                name.into(),
                rank,
                eligible,
                first.rank_reason().into(),
                first.source_snapshot().clone(),
                first.algorithm().clone(),
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
        let provenance = self.template.provenance().clone();
        if self.empty.load(Ordering::SeqCst) {
            return Ok(WbsAssignmentCandidates::empty(query.clone(), provenance));
        }
        match source.clone() {
            WbsCandidateSource::ServerBoard(source) => {
                WbsAssignmentCandidates::ready(query.clone(), source, provenance, candidates)
            }
            WbsCandidateSource::LocalDocumentRoster(source) => {
                WbsAssignmentCandidates::ready_local(query.clone(), source, provenance, candidates)
            }
        }
    }
    async fn revalidate_assignees(
        &self,
        original: &WbsAssignmentCandidates,
    ) -> Result<(), WbsCandidateError> {
        self.checks.fetch_add(1, Ordering::SeqCst);
        self.checking.pass().await;
        if self.changed.load(Ordering::SeqCst)
            || self.recommend_assignees(original.query()).await? != *original
        {
            return Err(WbsCandidateError::Stale);
        }
        Ok(())
    }
}

pub(super) type Refuse = fn(&AuditEntry) -> bool;

#[derive(Default)]
pub(super) struct Sink {
    pub(super) entries: Mutex<Vec<AuditEntry>>,
    pub(super) refuse: Mutex<Option<Refuse>>,
}
impl AuditPersistence for Sink {
    fn persist(&self, _: &AuditEntry) {
        panic!("WBS operations must use checked persistence")
    }
    fn persist_checked(&self, entry: &AuditEntry) -> Result<(), AuditPersistError> {
        if self
            .refuse
            .lock()
            .expect("refusal")
            .is_some_and(|refuse| refuse(entry))
        {
            return Err(AuditPersistError::ChannelFull);
        }
        self.entries.lock().expect("entries").push(entry.clone());
        Ok(())
    }
}

/// The app's audit masks every detail that looks like a key before keeping it.
struct KeyMask;
impl PiiSanitizer for KeyMask {
    fn sanitize_text(&self, text: &str, _: PiiFilterLevel) -> String {
        redact_secrets_with_marker(text, "[API_KEY]")
    }
}

pub(super) struct Harness {
    pub(super) authority: AuthorityFixture,
    pub(super) consent: Arc<ConsentProbe>,
    pub(super) documents: WbsDocumentSessions,
    pub(super) service: WbsAutomationService,
    pub(super) port: Arc<dyn WbsAutomationPort>,
    pub(super) cell: Arc<Cell>,
    pub(super) source: Arc<Source>,
    pub(super) sink: Arc<Sink>,
}
impl Harness {
    pub(super) async fn new(local: bool) -> TestResult<Self> {
        let consent = Arc::new(ConsentProbe::valid()?);
        let authority = authority_fixture(consent.clone(), "", local)?;
        let documents = WbsDocumentSessions::new(
            authority.controller.clone(),
            authority.config.clone(),
            consent.clone(),
            authority.scope.clone(),
            Zeroizing::new(vec![9; 32]),
        )?;
        Self::around(authority, documents, consent, local).await
    }

    pub(super) async fn around(
        authority: AuthorityFixture,
        documents: WbsDocumentSessions,
        consent: Arc<ConsentProbe>,
        local: bool,
    ) -> TestResult<Self> {
        let original = fixture(local, "")?;
        let sink = Arc::new(Sink::default());
        *authority.controller.audit_logger.write().await = AuditLogger::new(1024, 16)
            .with_persistence(sink.clone())
            .with_pii_sanitizer(Arc::new(KeyMask));
        let cell = Arc::new(Cell {
            value: Mutex::new(original.target.before_value().into()),
            target: original.target,
            script: Mutex::new((true, Ok(WbsCellWriteOutcome::WrittenUnverified))),
            read: Mutex::new(Read::Value),
            panics: AtomicBool::new(false),
            dispatches: AtomicUsize::new(0),
            reads: AtomicUsize::new(0),
            deadline: Mutex::new(None),
            validating: Hold::new(),
            applying: Hold::new(),
            reading: Hold::new(),
        });
        let source = Arc::new(Source {
            template: original.board,
            changed: AtomicBool::new(false),
            empty: AtomicBool::new(false),
            checks: AtomicUsize::new(0),
            checking: Hold::new(),
        });
        let service = WbsAutomationService::new(documents.clone(), cell.clone(), source.clone());
        Ok(Self {
            authority,
            consent,
            documents,
            port: Arc::new(service.clone()),
            service,
            cell,
            source,
            sink,
        })
    }

    pub(super) async fn session(&self) -> TestResult<WbsSessionAuthorization> {
        let offer = self.port.offer_document_consent().await?;
        let view = self.port.open_session(accept_offer(&offer)).await?;
        Ok(view.authorization().clone())
    }

    pub(super) async fn choice(
        &self,
        auth: &WbsSessionAuthorization,
        index: usize,
    ) -> TestResult<WbsCandidateChoice> {
        let view = self.port.recommend(auth.clone()).await?;
        let card = &view.candidates()[index];
        Ok(WbsCandidateChoice::new(
            view.query_generation(),
            card.candidate_id().clone(),
            card.candidate_proof().clone(),
        ))
    }

    pub(super) async fn ticket(&self) -> TestResult<(WbsSessionAuthorization, WbsExecutionTicket)> {
        let auth = self.session().await?;
        let choice = self.choice(&auth, SECOND).await?;
        let ticket = self.port.confirm_candidate(auth.clone(), choice).await?;
        Ok((auth, ticket))
    }

    /// End one live authority and name the refusal it must cause from then on.
    pub(super) async fn end_authority(
        &self,
        auth: &WbsSessionAuthorization,
        change: &str,
    ) -> TestResult<WbsAutomationError> {
        let mut config = (*self.authority.config.snapshot()).clone();
        let refusal = match change {
            "closed" => {
                self.port.cancel_session(auth.clone()).await?;
                return Ok(WbsAutomationError::Expired);
            }
            "erasure" => {
                self.consent.deletion.store(true, Ordering::SeqCst);
                return Ok(WbsAutomationError::ConsentRequired);
            }
            "disabled" => {
                config.automation.enabled = false;
                WbsAutomationError::AutomationDisabled
            }
            "sandbox" => {
                config.automation.sandbox.enabled = true;
                WbsAutomationError::SandboxUnsupported
            }
            "blocked" => {
                config.automation.confirmation_policy = ConfirmationRequirement::Block;
                WbsAutomationError::PolicyBlocked
            }
            // The same values again are still another configuration.
            _ => WbsAutomationError::ConfigurationChanged,
        };
        self.authority.config.update(config)?;
        Ok(refusal)
    }

    /// Run one ticket in its own task, as an IPC call would.
    pub(super) fn start(
        &self,
        auth: &WbsSessionAuthorization,
        ticket: &WbsExecutionTicket,
    ) -> JoinHandle<Result<WbsExecutionView, WbsAutomationError>> {
        let (port, auth, ticket) = (self.port.clone(), auth.clone(), ticket.clone());
        tokio::spawn(async move { port.execute(auth, ticket).await })
    }

    pub(super) async fn read(
        &self,
        auth: &WbsSessionAuthorization,
        ticket: &WbsExecutionTicket,
    ) -> Result<WbsExecutionView, WbsAutomationError> {
        let operation = WbsOperationRef::new(ticket.operation_id().clone());
        self.port.read_execution(auth.clone(), operation).await
    }

    pub(super) fn dispatches(&self) -> usize {
        self.cell.dispatches.load(Ordering::SeqCst)
    }

    pub(super) fn value(&self) -> String {
        self.cell.value.lock().expect("cell").clone()
    }

    /// Accepted entries of the cell write, or of the scoped reads around it.
    pub(super) fn audited(&self, action: &str) -> Vec<(String, AuditStatus)> {
        let entries = self.sink.entries.lock().expect("entries");
        entries
            .iter()
            .filter(|entry| entry.action_type.starts_with(action))
            .map(|entry| (entry.action_type.clone(), entry.status.clone()))
            .collect()
    }

    /// What the audit kept about its latest entry.
    pub(super) fn last_details(&self) -> Option<String> {
        let entries = self.sink.entries.lock().expect("entries");
        entries.last().and_then(|entry| entry.details.clone())
    }

    pub(super) fn recorded_operations(&self) -> TestResult<usize> {
        Ok(self.documents.runtime.state()?.operations.len())
    }
}
