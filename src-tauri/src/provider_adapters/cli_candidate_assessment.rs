//! Subscription-CLI candidate advisory runtime (#14261).
//!
//! Composes official Codex/Claude CLI authority re-observation, external privacy
//! and active-window checkpoints, bounded attempt reservations, durable before/after
//! audit records, and full approval-deadline enforcement with zero retries, zero
//! cross-provider or paid-API fallback, and zero cross-call output caching.

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

#[cfg(any(feature = "analysis", test))]
use async_trait::async_trait;
#[cfg(any(feature = "analysis", test))]
use maekon_core::config::AiAccessMode;
#[cfg(any(feature = "analysis", test))]
use maekon_core::models::candidate_assessment::candidate_cli::CliAccountMode;
use maekon_core::models::candidate_assessment::candidate_cli::{
    cli_reference_valid, CliCandidateAuthority,
};
#[cfg(feature = "analysis")]
use maekon_core::models::candidate_assessment::candidate_cli::{
    CliAssessmentAttempt, CliCandidateSurface, CliCostUncertainty, CliSendState,
    CLI_CANDIDATE_RUBRIC, CLI_CANDIDATE_SCHEMA,
};
#[cfg(feature = "analysis")]
use maekon_core::models::candidate_assessment::{
    AssessmentAttempt, AssessmentAuditPhase, AssessmentAuditRecord, AssessmentEvidence,
    AssessmentOutcome, AssessmentProvenance, AssessmentTransport, CandidateAssessmentResult,
    LocalAssessmentAttempt, LocalAssessmentChoice,
};
#[cfg(feature = "analysis")]
use maekon_core::models::candidate_decision::{digest_bytes, DecisionOption, DecisionText};
use maekon_core::models::candidate_decision::{CandidateDecisionRequest, DecisionUnavailable};
#[cfg(any(feature = "analysis", test))]
use maekon_core::models::candidate_decision_policy::CandidatePolicyDenial;
use maekon_core::models::candidate_decision_policy::CandidateTrigger;
#[cfg(feature = "analysis")]
use maekon_core::models::candidate_decision_policy::{
    CandidateDecisionPolicy, CandidatePolicyContext, CandidateProvider,
};
#[cfg(feature = "analysis")]
use maekon_core::ports::candidate_assessment::{
    CandidateAssessmentAuditPort, CandidateAssessmentPort, CandidateAttemptGuard,
    CliCandidateTransportPort,
};
use parking_lot::Mutex;
#[cfg(feature = "analysis")]
use uuid::Uuid;

#[cfg(any(feature = "analysis", test))]
use super::ExternalOcrPrivacyGuard;
use super::{LocalAssessmentApproval, LocalAssessmentControl, LocalAssessmentLease};

/// Trusted composition approval for one CLI candidate runtime. Deliberately not
/// deserializable from user config or IPC payloads and never reused across restarts.
#[derive(Clone)]
pub struct CliCandidateApproval {
    pub approval_reference: String,
    pub principal_namespace: String,
    pub policy_revision: String,
    pub trigger: CandidateTrigger,
    pub max_attempts: u32,
    pub expires_at: Instant,
    pub authority: CliCandidateAuthority,
}

impl CliCandidateApproval {
    pub fn validate(&self, now: Instant, wall: SystemTime) -> Result<(), DecisionUnavailable> {
        if [
            &self.approval_reference,
            &self.principal_namespace,
            &self.policy_revision,
        ]
        .into_iter()
        .any(|value| !cli_reference_valid(value))
            || self.max_attempts == 0
            || self.max_attempts > 1000
            || now >= self.expires_at
            || self.expires_at.duration_since(now) > Duration::from_secs(3600)
            || self.expires_at > self.authority.valid_until
        {
            return Err(DecisionUnavailable::ApprovalMissing);
        }
        self.authority.validate(now, wall)
    }
}

#[derive(Default)]
struct ControlState {
    approval: Option<CliCandidateApproval>,
    consent_revision: Option<String>,
}

/// Shared lifecycle handle: revocation and attempt exhaustion propagate across all
/// clones, and any account/model/binary/policy change requires a fresh runtime.
#[derive(Clone, Default)]
pub struct CliCandidateControl {
    state: Arc<Mutex<ControlState>>,
    lifecycle: LocalAssessmentControl,
}

pub struct CliCandidateLease {
    approval: CliCandidateApproval,
    lifecycle: LocalAssessmentLease,
}

impl CliCandidateLease {
    pub fn approval(&self) -> &CliCandidateApproval {
        &self.approval
    }
}

impl CliCandidateControl {
    #[cfg(all(feature = "analysis", test))]
    pub(super) fn set_clock_observation_for_test(&self, wall: SystemTime) {
        self.lifecycle.set_clock_observation_for_test(wall);
    }

    pub fn approve(&self, approval: CliCandidateApproval) -> Result<(), DecisionUnavailable> {
        approval.validate(Instant::now(), SystemTime::now())?;
        let mut state = self.state.lock();
        self.lifecycle.approve(LocalAssessmentApproval {
            approval_reference: approval.approval_reference.clone(),
            principal_namespace: approval.principal_namespace.clone(),
            policy_revision: approval.policy_revision.clone(),
            configuration_revision: approval.authority.restrictions.version_reference.clone(),
            trigger: approval.trigger,
            max_attempts: approval.max_attempts,
            expires_at: approval.expires_at,
            model: None,
        })?;
        state.approval = Some(approval);
        Ok(())
    }

    pub fn bind(&self, request: &CandidateDecisionRequest) -> Result<(), DecisionUnavailable> {
        let _state = self.state.lock();
        self.lifecycle.bind(request)
    }

    pub fn revoke(&self) {
        let _state = self.state.lock();
        self.lifecycle.revoke();
    }

    pub fn lease(
        &self,
        request: &CandidateDecisionRequest,
    ) -> Result<CliCandidateLease, DecisionUnavailable> {
        let state = self.state.lock();
        let lifecycle = self.lifecycle.lease(request)?;
        let lease = CliCandidateLease {
            approval: state.approval.clone().ok_or(DecisionUnavailable::Off)?,
            lifecycle,
        };
        self.checkpoint_at(request, &lease, SystemTime::now())?;
        Ok(lease)
    }

    pub fn checkpoint(
        &self,
        request: &CandidateDecisionRequest,
        lease: &CliCandidateLease,
    ) -> Result<(), DecisionUnavailable> {
        let _state = self.state.lock();
        self.checkpoint_at(request, lease, SystemTime::now())
    }

    fn checkpoint_at(
        &self,
        request: &CandidateDecisionRequest,
        lease: &CliCandidateLease,
        wall: SystemTime,
    ) -> Result<(), DecisionUnavailable> {
        self.lifecycle.checkpoint(request, &lease.lifecycle)?;
        if wall >= lease.approval.authority.wall_valid_until {
            self.lifecycle.revoke();
            return Err(DecisionUnavailable::Expired);
        }
        Ok(())
    }

    pub fn pin_privacy(
        &self,
        request: &CandidateDecisionRequest,
        lease: &CliCandidateLease,
        revision: &str,
    ) -> Result<(), DecisionUnavailable> {
        let mut state = self.state.lock();
        self.checkpoint_at(request, lease, SystemTime::now())?;
        if !cli_reference_valid(revision)
            || state
                .consent_revision
                .as_ref()
                .is_some_and(|pinned| pinned != revision)
        {
            self.lifecycle.revoke();
            return Err(DecisionUnavailable::ConsentOrPolicyDenied);
        }
        state.consent_revision = Some(revision.to_owned());
        Ok(())
    }

    pub fn observe_authority(
        &self,
        request: &CandidateDecisionRequest,
        lease: &CliCandidateLease,
        current: &CliCandidateAuthority,
    ) -> Result<(), DecisionUnavailable> {
        let _state = self.state.lock();
        let now = Instant::now();
        let wall = SystemTime::now();
        self.checkpoint_at(request, lease, wall)?;
        current.validate(now, wall).inspect_err(|_| {
            self.lifecycle.revoke();
        })?;
        let expected = &lease.approval.authority;
        if current.surface != expected.surface
            || current.executable_reference != expected.executable_reference
            || current.pinned_model != expected.pinned_model
            || current.restrictions != expected.restrictions
        {
            self.lifecycle.revoke();
            return Err(DecisionUnavailable::Rejected);
        }
        Ok(())
    }

    pub fn reserve_attempt(
        &self,
        request: &CandidateDecisionRequest,
        lease: &CliCandidateLease,
    ) -> Result<(), DecisionUnavailable> {
        let _state = self.state.lock();
        self.checkpoint_at(request, lease, SystemTime::now())?;
        self.lifecycle.reserve_attempt(request, &lease.lifecycle)
    }
}

#[cfg(feature = "analysis")]
pub(super) struct CliCandidateAssessment {
    policy: CandidateDecisionPolicy,
    mode: AiAccessMode,
    privacy: ExternalOcrPrivacyGuard,
    audit: Arc<dyn CandidateAssessmentAuditPort>,
    transport: Arc<dyn CliCandidateTransportPort>,
    control: CliCandidateControl,
}

#[cfg(feature = "analysis")]
impl CliCandidateAssessment {
    pub(super) fn new(
        policy: CandidateDecisionPolicy,
        mode: AiAccessMode,
        privacy: ExternalOcrPrivacyGuard,
        audit: Arc<dyn CandidateAssessmentAuditPort>,
        transport: Arc<dyn CliCandidateTransportPort>,
    ) -> (Self, CliCandidateControl) {
        let control = CliCandidateControl::default();
        (
            Self {
                policy,
                mode,
                privacy,
                audit,
                transport,
                control: control.clone(),
            },
            control,
        )
    }

    fn surface(&self) -> Result<CliCandidateSurface, DecisionUnavailable> {
        match self.policy.provider {
            None => Err(DecisionUnavailable::Off),
            Some(CandidateProvider::CodexCli) => Ok(CliCandidateSurface::CodexCli),
            Some(CandidateProvider::ClaudeCli) => Ok(CliCandidateSurface::ClaudeCli),
            Some(_) => Err(DecisionUnavailable::Rejected),
        }
    }

    fn prepare_text(
        &self,
        request: &CandidateDecisionRequest,
    ) -> Result<DecisionText, DecisionUnavailable> {
        let sanitize = |text: &str| self.privacy.sanitize_candidate_text(text);
        let snapshot = request.snapshot();
        let text = DecisionText {
            goal: sanitize(&snapshot.goal),
            candidates: snapshot
                .candidates
                .iter()
                .enumerate()
                .map(|(index, candidate)| {
                    let element = &candidate.element;
                    DecisionOption {
                        id: format!("c{index}"),
                        text: sanitize(&element.label),
                        role: element.role.as_deref().map(sanitize),
                        intent: element.intent.as_deref().map(sanitize),
                        state: element.state.as_deref().map(sanitize),
                    }
                })
                .collect(),
        };
        text.validate()?;
        Ok(text)
    }

    async fn evaluate(
        &self,
        request: &CandidateDecisionRequest,
        result: &mut CandidateAssessmentResult,
    ) -> Result<(), DecisionUnavailable> {
        let surface = self.surface()?;
        let lease = self.control.lease(request)?;
        let approval = lease.approval().clone();
        if approval.authority.surface != surface {
            self.control.revoke();
            return Err(DecisionUnavailable::Rejected);
        }

        let effective_deadline = request
            .binding()
            .deadline
            .min(approval.expires_at)
            .min(approval.authority.valid_until);

        let live_authority = self.transport.observe_authority(surface).await?;
        let now = Instant::now();
        self.policy
            .check_eligibility(
                live_authority.provider_observation(),
                CandidatePolicyContext {
                    access_mode: self.mode,
                    trigger: approval.trigger,
                    permitted: true,
                },
                now,
            )
            .map_err(|denial| map_policy_denial(denial, live_authority.account_mode))?;
        self.control
            .observe_authority(request, &lease, &live_authority)?;

        let revision = self.privacy.candidate_consent_revision()?;
        self.control.pin_privacy(request, &lease, &revision)?;

        let context = Evaluation {
            runtime: self,
            request,
            lease: &lease,
            revision: &revision,
        };
        context.checkpoint().await?;

        let text = self.prepare_text(request)?;
        let state_bytes =
            serde_json::to_vec(&text).map_err(|_| DecisionUnavailable::InvalidInput)?;
        let state_hash = digest_bytes(&state_bytes);
        result.sanitized_state_hash = Some(state_hash.clone());
        let namespace = digest_bytes(
            &serde_json::to_vec(&(
                CLI_CANDIDATE_SCHEMA,
                surface.provider(),
                request.binding().digest.as_str(),
                &revision,
                &text,
                &approval.approval_reference,
                &approval.principal_namespace,
                &approval.policy_revision,
                &approval.authority.executable_reference,
                &approval.authority.pinned_model,
                &approval.authority.restrictions.version_reference,
                &approval.authority.restrictions.executable_sha256,
            ))
            .map_err(|_| DecisionUnavailable::InvalidInput)?,
        );

        context.checkpoint().await?;
        self.control.reserve_attempt(request, &lease)?;

        let mut attempt = CliAssessmentAttempt {
            id: Uuid::new_v4(),
            surface,
            request_hash: Some(state_hash),
            send_state: CliSendState::Pending,
            elapsed_ms: 0,
            observed_model: None,
            usage: None,
            cost_uncertainty: CliCostUncertainty::UnknownUsageAndQuota,
            failure: None,
        };
        result
            .attempts
            .push(AssessmentAttempt::Cli(attempt.clone()));

        self.record_before(&context, &namespace, surface, result, &attempt)
            .await?;

        let started = Instant::now();
        let invoke_outcome = tokio::time::timeout_at(
            effective_deadline.into(),
            self.transport.invoke_candidate(
                &text,
                &approval.authority,
                effective_deadline,
                &context,
            ),
        )
        .await;

        let decision = match invoke_outcome {
            Ok(Ok(answer)) => {
                attempt.send_state = CliSendState::Spawned;
                attempt.observed_model = answer.observed_model.clone();
                attempt.usage = answer.usage;
                attempt.cost_uncertainty = if answer.usage.is_some() {
                    CliCostUncertainty::SubscriptionQuotaUnobserved
                } else {
                    CliCostUncertainty::UnknownUsageAndQuota
                };
                if answer
                    .observed_model
                    .as_deref()
                    .is_some_and(|model| model != approval.authority.pinned_model)
                {
                    Err(DecisionUnavailable::InvalidResponse)
                } else {
                    match self.transport.observe_authority(surface).await {
                        Ok(after_authority) => self
                            .control
                            .observe_authority(request, &lease, &after_authority)
                            .and_then(|()| {
                                result.provenance = Some(AssessmentProvenance {
                                    provider: surface.provider(),
                                    transport: AssessmentTransport::OfficialCli,
                                    inference_provider: surface.inference_provider().to_owned(),
                                    requested_model: Some(approval.authority.pinned_model.clone()),
                                    observed_model: answer.observed_model,
                                    model_revision: Some(
                                        approval.authority.restrictions.executable_sha256.clone(),
                                    ),
                                    rubric_revision: CLI_CANDIDATE_RUBRIC.to_owned(),
                                });
                                result.evidence = AssessmentEvidence::ModelReported;
                                map_choice(request, &text, answer.choice)
                            }),
                        Err(reason) => {
                            self.control.revoke();
                            Err(reason)
                        }
                    }
                }
            }
            Ok(Err(failure)) => {
                if let Some(hash) = failure.request_hash {
                    attempt.request_hash = Some(hash);
                }
                attempt.usage = failure.usage;
                attempt.send_state = if failure.attempted {
                    CliSendState::Spawned
                } else {
                    CliSendState::NotSpawned
                };
                attempt.cost_uncertainty = match (failure.attempted, failure.usage) {
                    (false, _) => CliCostUncertainty::NotSpawned,
                    (true, Some(_)) => CliCostUncertainty::SubscriptionQuotaUnobserved,
                    (true, None) => CliCostUncertainty::UnknownUsageAndQuota,
                };
                Err(failure.reason)
            }
            Err(_) => {
                attempt.send_state = CliSendState::Spawned;
                attempt.cost_uncertainty = CliCostUncertainty::UnknownUsageAndQuota;
                Err(DecisionUnavailable::Timeout)
            }
        };

        attempt.elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        attempt.failure = decision.as_ref().err().copied();
        result.attempts[0] = AssessmentAttempt::Cli(attempt.clone());

        // Always persist observed attempt metadata and quota/usage uncertainty,
        // even when authority or consent changed during execution.
        self.audit
            .record_assessment(audit_record(
                &namespace,
                surface.provider(),
                result,
                AssessmentAuditPhase::AfterAttempt,
                Some(attempt.to_audit_attempt()),
            ))
            .await
            .map_err(|_| DecisionUnavailable::AuditUnavailable)?;

        let outcome = decision?;
        context.checkpoint().await?;
        result.outcome = outcome;
        Ok(())
    }

    async fn record_before(
        &self,
        context: &Evaluation<'_>,
        namespace: &str,
        surface: CliCandidateSurface,
        result: &CandidateAssessmentResult,
        attempt: &CliAssessmentAttempt,
    ) -> Result<(), DecisionUnavailable> {
        context.checkpoint().await?;
        self.audit
            .record_assessment(audit_record(
                namespace,
                surface.provider(),
                result,
                AssessmentAuditPhase::BeforeAttempt,
                Some(attempt.to_audit_attempt()),
            ))
            .await
            .map_err(|_| DecisionUnavailable::AuditUnavailable)?;
        context.checkpoint().await
    }
}

#[cfg(feature = "analysis")]
struct Evaluation<'a> {
    runtime: &'a CliCandidateAssessment,
    request: &'a CandidateDecisionRequest,
    lease: &'a CliCandidateLease,
    revision: &'a str,
}

#[cfg(feature = "analysis")]
impl Evaluation<'_> {
    fn check_sync(&self) -> Result<(), DecisionUnavailable> {
        self.runtime.control.checkpoint(self.request, self.lease)?;
        if self.runtime.privacy.candidate_consent_revision()? != self.revision {
            return Err(DecisionUnavailable::ConsentOrPolicyDenied);
        }
        Ok(())
    }
}

#[cfg(feature = "analysis")]
#[async_trait]
impl CandidateAttemptGuard for Evaluation<'_> {
    async fn checkpoint(&self) -> Result<(), DecisionUnavailable> {
        self.check_sync()?;
        let (_revision, window) = self.runtime.privacy.candidate_authority().await?;
        self.check_sync()?;
        if window != self.request.binding().window_digest {
            return Err(DecisionUnavailable::Stale);
        }
        Ok(())
    }
}

#[cfg(feature = "analysis")]
#[async_trait]
impl CandidateAssessmentPort for CliCandidateAssessment {
    async fn assess(&self, request: &CandidateDecisionRequest) -> CandidateAssessmentResult {
        let mut result =
            CandidateAssessmentResult::unavailable(request.binding(), DecisionUnavailable::Off);
        let outcome = tokio::time::timeout_at(
            request.binding().deadline.into(),
            self.evaluate(request, &mut result),
        )
        .await;
        let failure = match outcome {
            Ok(Ok(())) => None,
            Ok(Err(reason)) => Some(reason),
            Err(_) => Some(DecisionUnavailable::Timeout),
        };
        if let Some(reason) = failure {
            result.outcome = AssessmentOutcome::Unavailable(reason);
            result.provenance = None;
            result.evidence = AssessmentEvidence::NotObserved;
            if let Some(AssessmentAttempt::Cli(attempt)) = result.attempts.last_mut() {
                if attempt.failure.is_none() {
                    attempt.failure = Some(reason);
                }
            }
        }
        result
    }
}

#[cfg(any(feature = "analysis", test))]
fn map_policy_denial(
    denial: CandidatePolicyDenial,
    account_mode: CliAccountMode,
) -> DecisionUnavailable {
    match denial {
        CandidatePolicyDenial::AccessModeMismatch => DecisionUnavailable::LocalOnly,
        CandidatePolicyDenial::AuthenticationUnverified
            if account_mode == CliAccountMode::Unauthenticated =>
        {
            DecisionUnavailable::Unauthorized
        }
        _ => DecisionUnavailable::Rejected,
    }
}

#[cfg(feature = "analysis")]
fn audit_record(
    namespace: &str,
    provider: CandidateProvider,
    result: &CandidateAssessmentResult,
    phase: AssessmentAuditPhase,
    attempt: Option<LocalAssessmentAttempt>,
) -> AssessmentAuditRecord {
    AssessmentAuditRecord {
        id: Uuid::new_v4(),
        decision_id: result.decision_id,
        attempt_id: attempt.as_ref().map(|entry| entry.id),
        phase,
        namespace_hash: namespace.to_owned(),
        provider,
        transport: AssessmentTransport::OfficialCli,
        schema_revision: CLI_CANDIDATE_SCHEMA,
        attempt,
        cache_source: result.cache_source,
    }
}

#[cfg(feature = "analysis")]
fn map_choice(
    request: &CandidateDecisionRequest,
    text: &DecisionText,
    choice: LocalAssessmentChoice,
) -> Result<AssessmentOutcome, DecisionUnavailable> {
    match choice {
        LocalAssessmentChoice::Selected(id) => {
            let index = text
                .candidates
                .iter()
                .position(|candidate| candidate.id == id)
                .ok_or(DecisionUnavailable::InvalidResponse)?;
            let candidate = request
                .snapshot()
                .candidates
                .get(index)
                .ok_or(DecisionUnavailable::Stale)?;
            Ok(AssessmentOutcome::Selected {
                candidate_id: candidate.element.element_id.clone(),
            })
        }
        LocalAssessmentChoice::None => Ok(AssessmentOutcome::None),
        LocalAssessmentChoice::Delegate => Ok(AssessmentOutcome::Delegate),
    }
}

#[cfg(test)]
#[path = "cli_candidate_assessment_tests.rs"]
mod tests;
