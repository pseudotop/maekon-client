//! Provider-neutral advisory and local inference boundaries.

use async_trait::async_trait;

use crate::error::CoreError;
use crate::models::candidate_assessment::{
    candidate_cli::{
        CliCandidateAuthority, CliCandidateSurface, CliDecodedAnswer, CliTransportFailure,
    },
    AssessmentAuditRecord, CandidateAssessmentResult, LocalAssessmentAnswer, LocalModelApproval,
};
use crate::models::candidate_decision::{
    BackendFailure, CandidateDecisionRequest, DecisionText, DecisionUnavailable,
};
use std::time::Instant;

#[async_trait]
pub trait CandidateAssessmentPort: Send + Sync {
    async fn assess(&self, request: &CandidateDecisionRequest) -> CandidateAssessmentResult;
}

/// Implemented by trusted composition. Transports recheck between their awaits;
/// an adapter never turns a successful policy check into a reusable egress token.
#[async_trait]
pub trait CandidateAttemptGuard: Send + Sync {
    async fn checkpoint(&self) -> Result<(), DecisionUnavailable>;
}

/// Local model transport only. No automatic pull, fallback or account discovery.
#[async_trait]
pub trait LocalCandidateModelPort: Send + Sync {
    async fn infer(
        &self,
        text: &DecisionText,
        approval: &LocalModelApproval,
        guard: &dyn CandidateAttemptGuard,
    ) -> Result<LocalAssessmentAnswer, BackendFailure>;
}

/// Success means a durable commit, not an in-memory enqueue.
#[async_trait]
pub trait CandidateAssessmentAuditPort: Send + Sync {
    async fn record_assessment(&self, entry: AssessmentAuditRecord) -> Result<(), CoreError>;
}

/// Official subscription-CLI candidate transport. Never extracts credentials,
/// retries internally, or falls back across providers or paid API routes.
#[async_trait]
pub trait CliCandidateTransportPort: Send + Sync {
    async fn observe_authority(
        &self,
        surface: CliCandidateSurface,
    ) -> Result<CliCandidateAuthority, DecisionUnavailable>;

    async fn invoke_candidate(
        &self,
        text: &DecisionText,
        authority: &CliCandidateAuthority,
        deadline: Instant,
        guard: &dyn CandidateAttemptGuard,
    ) -> Result<CliDecodedAnswer, CliTransportFailure>;
}
