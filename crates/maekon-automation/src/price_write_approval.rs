//! Single-cell price-write proposal, external re-verification, and one-time
//! ticket consumption boundary (#14443, MK-LIVE-02.1).
//!
//! Enforces:
//! - Separation between read-only guidance/proposals and one-time write approval.
//! - Default-deny lifecycle: non-explicit triggers (guidance, highlight, voice "yes",
//!   generic automation command modal), Escape, close, and 30s UI timeout mint 0 tickets.
//! - Re-verification of external target identity even when the confirmation modal holds focus.
//! - Immediate invalidation on stop, correction-turn advance, new session, workbook hash
//!   change, or window drift — including arrivals while external verification is in flight.
//! - Atomic single-use consumption handoff for MK-LIVE-02.2 with zero real input here.

use std::collections::{BTreeMap, BTreeSet};
#[cfg(test)]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use async_trait::async_trait;
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use uuid::Uuid;
use zeroize::Zeroizing;

use maekon_core::models::gui::{
    parse_price_write_ticket_json, LivePriceWriteObservation, PriceWriteApprovalTicket,
    PriceWriteAuditEvent, PriceWriteConsumedApproval, PriceWritePlan, PriceWriteProposalState,
    PriceWriteProposalView, PriceWriteRejectReason, PriceWriteTriggerOrigin,
    PRICE_WRITE_EVENT_SCHEMA_VERSION, PRICE_WRITE_PROPOSAL_SCHEMA_VERSION,
    PRICE_WRITE_TICKET_SCHEMA_VERSION,
};

type HmacSha256 = Hmac<Sha256>;

/// Re-reads the external target window, row/field version, empty-cell state, and
/// reviewed workbook hashes during confirmation (even when the modal holds OS focus).
#[async_trait]
pub trait ExternalTargetVerifier: Send + Sync {
    async fn verify_external_target(
        &self,
        session_id: &str,
        proposal_id: &str,
    ) -> Result<(LivePriceWriteObservation, i64), PriceWriteRejectReason>;
}

struct SessionSlot {
    session_generation: u64,
    policy_version: u64,
    correction_turn: u64,
    capability_digest: [u8; 32],
    active: bool,
}

struct StoredProposal {
    proposal_id: String,
    session_id: String,
    plan: PriceWritePlan,
    state: PriceWriteProposalState,
    verifying: bool,
    proposed_at_ms: i64,
    ui_expires_at_ms: i64,
    ticket_id: Option<String>,
    ticket_expires_at_ms: Option<i64>,
}

impl StoredProposal {
    fn to_view(&self) -> PriceWriteProposalView {
        PriceWriteProposalView {
            schema_version: PRICE_WRITE_PROPOSAL_SCHEMA_VERSION.to_string(),
            proposal_id: self.proposal_id.clone(),
            session_id: self.session_id.clone(),
            session_generation: self.plan.session_generation,
            correction_turn: self.plan.correction_turn,
            state: self.state,
            quote_revision: self.plan.source.quote_revision.clone(),
            item_code: self.plan.value.item_code.clone(),
            month: self.plan.value.month,
            column_heading: self.plan.target.column_heading.clone(),
            unit: self.plan.value.unit,
            currency: self.plan.value.currency.clone(),
            unit_price: self.plan.value.unit_price,
            proposed_at_ms: self.proposed_at_ms,
            ui_expires_at_ms: self.ui_expires_at_ms,
            evidence_expires_at_ms: self.plan.shortest_evidence_expires_at_ms(),
        }
    }
}

#[derive(Default)]
struct RegistryState {
    sessions: BTreeMap<String, SessionSlot>,
    proposals: BTreeMap<String, StoredProposal>,
    used_nonces: BTreeSet<String>,
    events: Vec<PriceWriteAuditEvent>,
}

impl RegistryState {
    fn record_transition(
        &mut self,
        proposal_id: &str,
        state: PriceWriteProposalState,
        event_type: &str,
        reason: Option<PriceWriteRejectReason>,
        emitted_at_ms: i64,
    ) -> bool {
        let Some(entry) = self.proposals.get_mut(proposal_id) else {
            return false;
        };
        entry.state = state;
        entry.verifying = false;
        let session_id = entry.session_id.clone();
        let (gen, turn) = (entry.plan.session_generation, entry.plan.correction_turn);
        self.events.push(PriceWriteAuditEvent {
            schema_version: PRICE_WRITE_EVENT_SCHEMA_VERSION.to_string(),
            proposal_id: proposal_id.to_string(),
            session_id,
            session_generation: gen,
            correction_turn: turn,
            state,
            event_type: event_type.to_string(),
            reason,
            emitted_at_ms,
        });
        true
    }

    fn revoke_open_for_session(
        &mut self,
        session_id: &str,
        reason: PriceWriteRejectReason,
        now_ms: i64,
    ) -> usize {
        let targets: Vec<String> = self
            .proposals
            .values()
            .filter(|p| {
                p.session_id == session_id
                    && matches!(
                        p.state,
                        PriceWriteProposalState::Proposed | PriceWriteProposalState::Approved
                    )
            })
            .map(|p| p.proposal_id.clone())
            .collect();
        targets
            .into_iter()
            .filter(|pid| {
                self.record_transition(
                    pid,
                    PriceWriteProposalState::Revoked,
                    "price_write.revoked",
                    Some(reason),
                    now_ms,
                )
            })
            .count()
    }
}

fn sha256_bytes(input: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(input);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn decode_hex(input: &str) -> Option<Vec<u8>> {
    let bytes = input.as_bytes();
    if bytes.is_empty() || !input.is_ascii() || !bytes.len().is_multiple_of(2) {
        return None;
    }
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect()
}

fn sign_payload(secret: &[u8], payload: &str) -> Result<String, PriceWriteRejectReason> {
    if secret.is_empty() {
        return Err(PriceWriteRejectReason::SecretUnavailable);
    }
    let mut mac = HmacSha256::new_from_slice(secret)
        .map_err(|_| PriceWriteRejectReason::SecretUnavailable)?;
    mac.update(payload.as_bytes());
    Ok(encode_hex(&mac.finalize().into_bytes()))
}

fn verify_payload_signature(
    secret: &[u8],
    payload: &str,
    signature_hex: &str,
) -> Result<(), PriceWriteRejectReason> {
    if secret.is_empty() {
        return Err(PriceWriteRejectReason::SecretUnavailable);
    }
    let sig_bytes = decode_hex(signature_hex).ok_or(PriceWriteRejectReason::InvalidSignature)?;
    let mut mac = HmacSha256::new_from_slice(secret)
        .map_err(|_| PriceWriteRejectReason::SecretUnavailable)?;
    mac.update(payload.as_bytes());
    mac.verify_slice(&sig_bytes)
        .map_err(|_| PriceWriteRejectReason::InvalidSignature)
}

/// Trusted native coordinator for single-cell price-write proposals and one-time tickets.
pub struct PriceWriteApprovalService {
    hmac_secret: Option<Zeroizing<Vec<u8>>>,
    state: Mutex<RegistryState>,
    trial_consumed_count: AtomicU64,
    real_input_dispatched_count: AtomicU64,
    #[cfg(test)]
    omit_post_verify_recheck_for_test: AtomicBool,
    #[cfg(test)]
    omit_atomic_consume_lock_for_test: AtomicBool,
    #[cfg(test)]
    unlocked_consume_barrier_for_test: Mutex<Option<std::sync::Arc<tokio::sync::Barrier>>>,
}

impl PriceWriteApprovalService {
    pub fn with_secret(secret: Vec<u8>) -> Self {
        let hmac_secret = (!secret.is_empty()).then(|| Zeroizing::new(secret));
        Self {
            hmac_secret,
            state: Mutex::new(RegistryState::default()),
            trial_consumed_count: AtomicU64::new(0),
            real_input_dispatched_count: AtomicU64::new(0),
            #[cfg(test)]
            omit_post_verify_recheck_for_test: AtomicBool::new(false),
            #[cfg(test)]
            omit_atomic_consume_lock_for_test: AtomicBool::new(false),
            #[cfg(test)]
            unlocked_consume_barrier_for_test: Mutex::new(None),
        }
    }

    pub fn without_secret() -> Self {
        Self::with_secret(Vec::new())
    }

    fn require_secret(&self) -> Result<&[u8], PriceWriteRejectReason> {
        self.hmac_secret
            .as_deref()
            .map(Vec::as_slice)
            .filter(|s| !s.is_empty())
            .ok_or(PriceWriteRejectReason::SecretUnavailable)
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, RegistryState> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Registers or replaces a guidance session binding, revoking any prior open proposals
    /// and returning a fresh session-scoped capability token.
    pub fn bind_session(
        &self,
        session_id: &str,
        session_generation: u64,
        policy_version: u64,
        correction_turn: u64,
        now_ms: i64,
    ) -> String {
        let raw_token = encode_hex(&sha256_bytes(Uuid::new_v4().as_bytes()));
        let digest = sha256_bytes(raw_token.as_bytes());
        let mut guard = self.lock_state();
        guard.revoke_open_for_session(session_id, PriceWriteRejectReason::SessionMismatch, now_ms);
        guard.sessions.insert(
            session_id.to_string(),
            SessionSlot {
                session_generation,
                policy_version,
                correction_turn,
                capability_digest: digest,
                active: true,
            },
        );
        raw_token
    }

    /// Advances the session's correction turn and immediately invalidates all pending
    /// proposals and unconsumed tickets for that session.
    pub fn advance_correction_turn(&self, session_id: &str, now_ms: i64) -> Option<u64> {
        let mut guard = self.lock_state();
        let next_turn = {
            let slot = guard.sessions.get_mut(session_id)?;
            slot.correction_turn = slot.correction_turn.saturating_add(1);
            slot.correction_turn
        };
        guard.revoke_open_for_session(
            session_id,
            PriceWriteRejectReason::CorrectionTurnSuperseded,
            now_ms,
        );
        Some(next_turn)
    }

    /// Revokes all open proposals and unconsumed tickets when the session stops,
    /// saved XLSX copies change, or the external window changes.
    pub fn invalidate_session(
        &self,
        session_id: &str,
        reason: PriceWriteRejectReason,
        close_session: bool,
        now_ms: i64,
    ) -> usize {
        let mut guard = self.lock_state();
        if close_session {
            if let Some(slot) = guard.sessions.get_mut(session_id) {
                slot.active = false;
            }
        }
        guard.revoke_open_for_session(session_id, reason, now_ms)
    }

    fn verify_capability_locked(
        guard: &RegistryState,
        session_id: &str,
        capability_token: &str,
    ) -> Result<(u64, u64, u64), PriceWriteRejectReason> {
        if capability_token.trim().is_empty() {
            return Err(PriceWriteRejectReason::UnauthorizedCapability);
        }
        let Some(slot) = guard.sessions.get(session_id) else {
            return Err(PriceWriteRejectReason::SessionMismatch);
        };
        if !slot.active {
            return Err(PriceWriteRejectReason::SessionMismatch);
        }
        let provided = sha256_bytes(capability_token.as_bytes());
        if provided.ct_eq(&slot.capability_digest).unwrap_u8() != 1 {
            return Err(PriceWriteRejectReason::UnauthorizedCapability);
        }
        Ok((
            slot.session_generation,
            slot.policy_version,
            slot.correction_turn,
        ))
    }

    /// Creates a `Proposed` preview entry without minting any execution ticket.
    pub fn propose(
        &self,
        session_id: &str,
        capability_token: &str,
        trigger: PriceWriteTriggerOrigin,
        plan: PriceWritePlan,
        now_ms: i64,
        requested_ui_ttl_ms: Option<u64>,
    ) -> Result<PriceWriteProposalView, PriceWriteRejectReason> {
        if trigger != PriceWriteTriggerOrigin::ExplicitUserAction {
            return Err(PriceWriteRejectReason::NonExplicitTrigger);
        }
        let _ = self.require_secret()?;
        plan.validate()?;

        let mut guard = self.lock_state();
        let (gen, policy_ver, turn) =
            Self::verify_capability_locked(&guard, session_id, capability_token)?;
        if plan.session_id != session_id
            || plan.session_generation != gen
            || plan.policy_version != policy_ver
        {
            return Err(PriceWriteRejectReason::SessionMismatch);
        }
        if plan.correction_turn != turn {
            return Err(PriceWriteRejectReason::CorrectionTurnSuperseded);
        }
        if now_ms >= plan.shortest_evidence_expires_at_ms() {
            return Err(PriceWriteRejectReason::EvidenceExpired);
        }
        let ui_expires_at_ms = plan.effective_ui_expires_at_ms(now_ms, requested_ui_ttl_ms);
        if ui_expires_at_ms <= now_ms {
            return Err(PriceWriteRejectReason::EvidenceExpired);
        }

        // Supersede any prior open proposal/ticket in this session before storing the new one.
        guard.revoke_open_for_session(
            session_id,
            PriceWriteRejectReason::UserRequestedReselect,
            now_ms,
        );

        let proposal_id = Uuid::new_v4().to_string();
        let stored = StoredProposal {
            proposal_id: proposal_id.clone(),
            session_id: session_id.to_string(),
            plan,
            state: PriceWriteProposalState::Proposed,
            verifying: false,
            proposed_at_ms: now_ms,
            ui_expires_at_ms,
            ticket_id: None,
            ticket_expires_at_ms: None,
        };
        let view = stored.to_view();
        guard.proposals.insert(proposal_id.clone(), stored);
        guard.record_transition(
            &proposal_id,
            PriceWriteProposalState::Proposed,
            "price_write.proposed",
            None,
            now_ms,
        );
        Ok(view)
    }

    /// Explicitly denies or requests re-selection on an open proposal/ticket.
    pub fn deny_or_reselect(
        &self,
        session_id: &str,
        capability_token: &str,
        proposal_id: &str,
        reselect: bool,
        now_ms: i64,
    ) -> Result<PriceWriteProposalState, PriceWriteRejectReason> {
        let mut guard = self.lock_state();
        let _ = Self::verify_capability_locked(&guard, session_id, capability_token)?;
        let reason = if reselect {
            PriceWriteRejectReason::UserRequestedReselect
        } else {
            PriceWriteRejectReason::UserDenied
        };
        {
            let Some(entry) = guard.proposals.get(proposal_id) else {
                return Err(PriceWriteRejectReason::ProposalNotFound);
            };
            if entry.session_id != session_id {
                return Err(PriceWriteRejectReason::SessionMismatch);
            }
            if !matches!(
                entry.state,
                PriceWriteProposalState::Proposed | PriceWriteProposalState::Approved
            ) {
                return Err(PriceWriteRejectReason::InvalidStateTransition);
            }
        }
        guard.record_transition(
            proposal_id,
            PriceWriteProposalState::Revoked,
            if reselect {
                "price_write.reselect"
            } else {
                "price_write.denied"
            },
            Some(reason),
            now_ms,
        );
        Ok(PriceWriteProposalState::Revoked)
    }

    /// Transitions proposals past their 30s UI confirmation window or tickets past their
    /// ticket/evidence lifetime into `Expired`.
    pub fn expire_due(&self, session_id: &str, now_ms: i64) -> usize {
        let mut guard = self.lock_state();
        let due: Vec<(String, PriceWriteRejectReason)> = guard
            .proposals
            .values()
            .filter_map(|p| {
                if p.session_id != session_id {
                    return None;
                }
                let evidence_exp = p.plan.shortest_evidence_expires_at_ms();
                match p.state {
                    PriceWriteProposalState::Proposed => {
                        if now_ms >= evidence_exp {
                            Some((
                                p.proposal_id.clone(),
                                PriceWriteRejectReason::EvidenceExpired,
                            ))
                        } else if now_ms >= p.ui_expires_at_ms {
                            Some((
                                p.proposal_id.clone(),
                                PriceWriteRejectReason::UiConfirmationExpired,
                            ))
                        } else {
                            None
                        }
                    }
                    PriceWriteProposalState::Approved => {
                        let ticket_exp = p.ticket_expires_at_ms.unwrap_or(evidence_exp);
                        if now_ms >= evidence_exp {
                            Some((
                                p.proposal_id.clone(),
                                PriceWriteRejectReason::EvidenceExpired,
                            ))
                        } else if now_ms >= ticket_exp {
                            Some((p.proposal_id.clone(), PriceWriteRejectReason::TicketExpired))
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            })
            .collect();

        due.into_iter()
            .filter(|(pid, reason)| {
                guard.record_transition(
                    pid,
                    PriceWriteProposalState::Expired,
                    "price_write.expired",
                    Some(*reason),
                    now_ms,
                )
            })
            .count()
    }

    fn validate_proposed_for_approval(
        guard: &mut RegistryState,
        session_id: &str,
        capability_token: &str,
        proposal_id: &str,
        at_ms: i64,
        mark_verifying: bool,
    ) -> Result<PriceWritePlan, PriceWriteRejectReason> {
        let (gen, policy_ver, turn) =
            Self::verify_capability_locked(guard, session_id, capability_token)?;
        let Some(entry) = guard.proposals.get_mut(proposal_id) else {
            return Err(PriceWriteRejectReason::ProposalNotFound);
        };
        if entry.session_id != session_id
            || entry.plan.session_generation != gen
            || entry.plan.policy_version != policy_ver
        {
            return Err(PriceWriteRejectReason::SessionMismatch);
        }
        if entry.plan.correction_turn != turn {
            entry.state = PriceWriteProposalState::Revoked;
            return Err(PriceWriteRejectReason::CorrectionTurnSuperseded);
        }
        match entry.state {
            PriceWriteProposalState::Proposed => {}
            PriceWriteProposalState::Revoked => {
                return Err(PriceWriteRejectReason::ProposalRevoked)
            }
            PriceWriteProposalState::Consumed => {
                return Err(PriceWriteRejectReason::AlreadyConsumed)
            }
            PriceWriteProposalState::Expired => {
                return Err(PriceWriteRejectReason::UiConfirmationExpired);
            }
            PriceWriteProposalState::Approved => {
                return Err(PriceWriteRejectReason::InvalidStateTransition);
            }
        }
        if mark_verifying && entry.verifying {
            return Err(PriceWriteRejectReason::ApprovalInProgress);
        }
        if at_ms >= entry.plan.shortest_evidence_expires_at_ms() {
            entry.state = PriceWriteProposalState::Expired;
            return Err(PriceWriteRejectReason::EvidenceExpired);
        }
        if at_ms >= entry.ui_expires_at_ms {
            entry.state = PriceWriteProposalState::Expired;
            return Err(PriceWriteRejectReason::UiConfirmationExpired);
        }
        if mark_verifying {
            entry.verifying = true;
        }
        Ok(entry.plan.clone())
    }

    /// Re-verifies the external target and issues a one-time signed ticket only when
    /// approved explicitly before UI/evidence expiry and without concurrent correction/revocation.
    #[allow(clippy::too_many_arguments)]
    pub async fn approve(
        &self,
        session_id: &str,
        capability_token: &str,
        proposal_id: &str,
        trigger: PriceWriteTriggerOrigin,
        verifier: &dyn ExternalTargetVerifier,
        now_ms: i64,
        requested_ticket_ttl_ms: Option<u64>,
    ) -> Result<PriceWriteApprovalTicket, PriceWriteRejectReason> {
        if trigger != PriceWriteTriggerOrigin::ExplicitUserAction {
            return Err(PriceWriteRejectReason::NonExplicitTrigger);
        }
        let secret = self.require_secret()?.to_vec();

        let expected_plan = {
            let mut guard = self.lock_state();
            Self::validate_proposed_for_approval(
                &mut guard,
                session_id,
                capability_token,
                proposal_id,
                now_ms,
                true,
            )?
        };

        let verified = verifier
            .verify_external_target(session_id, proposal_id)
            .await;
        let (live_obs, verified_at_ms) = match verified {
            Ok(pair) => pair,
            Err(reason) => {
                let mut guard = self.lock_state();
                if let Some(entry) = guard.proposals.get_mut(proposal_id) {
                    entry.verifying = false;
                }
                return Err(reason);
            }
        };

        let mut guard = self.lock_state();
        if let Some(entry) = guard.proposals.get_mut(proposal_id) {
            entry.verifying = false;
        }
        expected_plan.matches_live_observation(&live_obs)?;

        #[cfg(test)]
        let skip_post_verify = self
            .omit_post_verify_recheck_for_test
            .load(Ordering::SeqCst);
        #[cfg(not(test))]
        let skip_post_verify = false;

        if !skip_post_verify {
            let _ = Self::validate_proposed_for_approval(
                &mut guard,
                session_id,
                capability_token,
                proposal_id,
                verified_at_ms,
                false,
            )?;
        }

        let ticket_expires_at_ms =
            expected_plan.effective_ticket_expires_at_ms(verified_at_ms, requested_ticket_ttl_ms);
        if ticket_expires_at_ms <= verified_at_ms {
            if let Some(entry) = guard.proposals.get_mut(proposal_id) {
                entry.state = PriceWriteProposalState::Expired;
            }
            return Err(PriceWriteRejectReason::EvidenceExpired);
        }

        let ticket_id = maekon_core::generate_id("tkt");
        let nonce = Uuid::new_v4().simple().to_string();
        let mut ticket = PriceWriteApprovalTicket {
            schema_version: PRICE_WRITE_TICKET_SCHEMA_VERSION.to_string(),
            ticket_id: ticket_id.clone(),
            proposal_id: proposal_id.to_string(),
            plan: expected_plan.clone(),
            issued_at_ms: verified_at_ms,
            expires_at_ms: ticket_expires_at_ms,
            nonce,
            signature: String::new(),
        };
        ticket.signature = sign_payload(&secret, &ticket.canonical_signing_payload())?;

        if let Some(entry) = guard.proposals.get_mut(proposal_id) {
            entry.ticket_id = Some(ticket_id);
            entry.ticket_expires_at_ms = Some(ticket_expires_at_ms);
        }
        guard.record_transition(
            proposal_id,
            PriceWriteProposalState::Approved,
            "price_write.approved",
            None,
            verified_at_ms,
        );
        Ok(ticket)
    }

    /// Parses untrusted JSON wire ticket input and delegates to [`Self::consume_ticket`].
    /// Rejects legacy `automation.gui.ticket.v1` and missing-field payloads cleanly.
    pub async fn consume_ticket_json(
        &self,
        session_id: &str,
        capability_token: &str,
        raw_ticket: &serde_json::Value,
        live_obs: &LivePriceWriteObservation,
        now_ms: i64,
    ) -> Result<PriceWriteConsumedApproval, PriceWriteRejectReason> {
        let parsed = parse_price_write_ticket_json(raw_ticket)?;
        self.consume_ticket(session_id, capability_token, &parsed, live_obs, now_ms)
            .await
    }

    /// Atomically verifies and consumes a [`PriceWriteApprovalTicket`] at most once.
    /// Produces the handoff approval for MK-LIVE-02.2 while dispatching zero real input.
    pub async fn consume_ticket(
        &self,
        session_id: &str,
        capability_token: &str,
        ticket: &PriceWriteApprovalTicket,
        live_obs: &LivePriceWriteObservation,
        now_ms: i64,
    ) -> Result<PriceWriteConsumedApproval, PriceWriteRejectReason> {
        if ticket.schema_version != PRICE_WRITE_TICKET_SCHEMA_VERSION {
            return Err(PriceWriteRejectReason::UnsupportedSchemaVersion);
        }
        let secret = self.require_secret()?;
        verify_payload_signature(
            secret,
            &ticket.canonical_signing_payload(),
            &ticket.signature,
        )?;
        ticket.plan.validate()?;

        #[cfg(test)]
        if self
            .omit_atomic_consume_lock_for_test
            .load(Ordering::SeqCst)
        {
            {
                let guard = self.lock_state();
                let _ = Self::verify_capability_locked(&guard, session_id, capability_token)?;
                let entry = guard
                    .proposals
                    .get(&ticket.proposal_id)
                    .ok_or(PriceWriteRejectReason::ProposalNotFound)?;
                if entry.state != PriceWriteProposalState::Approved {
                    return Err(PriceWriteRejectReason::AlreadyConsumed);
                }
            }
            let barrier = self
                .unlocked_consume_barrier_for_test
                .lock()
                .unwrap()
                .clone();
            if let Some(barrier) = barrier {
                barrier.wait().await;
            }
            let mut guard = self.lock_state();
            if let Some(entry) = guard.proposals.get_mut(&ticket.proposal_id) {
                entry.state = PriceWriteProposalState::Consumed;
            }
            guard.used_nonces.insert(ticket.nonce.clone());
            self.trial_consumed_count.fetch_add(1, Ordering::SeqCst);
            return Ok(PriceWriteConsumedApproval {
                proposal_id: ticket.proposal_id.clone(),
                ticket_id: ticket.ticket_id.clone(),
                plan: ticket.plan.clone(),
                consumed_at_ms: now_ms,
            });
        }

        let mut guard = self.lock_state();
        let (gen, policy_ver, turn) =
            Self::verify_capability_locked(&guard, session_id, capability_token)?;
        if ticket.plan.session_id != session_id
            || ticket.plan.session_generation != gen
            || ticket.plan.policy_version != policy_ver
        {
            return Err(PriceWriteRejectReason::SessionMismatch);
        }
        if ticket.plan.correction_turn != turn {
            return Err(PriceWriteRejectReason::CorrectionTurnSuperseded);
        }
        if guard.used_nonces.contains(&ticket.nonce) {
            return Err(PriceWriteRejectReason::NonceReplayed);
        }

        let (stored_plan, stored_state, stored_ticket_id, stored_ticket_exp, stored_session) = {
            let Some(entry) = guard.proposals.get(&ticket.proposal_id) else {
                return Err(PriceWriteRejectReason::ProposalNotFound);
            };
            (
                entry.plan.clone(),
                entry.state,
                entry.ticket_id.clone(),
                entry.ticket_expires_at_ms,
                entry.session_id.clone(),
            )
        };

        if stored_session != session_id {
            return Err(PriceWriteRejectReason::SessionMismatch);
        }
        if stored_plan != ticket.plan
            || stored_ticket_id.as_deref() != Some(ticket.ticket_id.as_str())
            || stored_ticket_exp != Some(ticket.expires_at_ms)
        {
            return Err(PriceWriteRejectReason::PlanTampered);
        }

        match stored_state {
            PriceWriteProposalState::Approved => {}
            PriceWriteProposalState::Consumed => {
                return Err(PriceWriteRejectReason::AlreadyConsumed);
            }
            PriceWriteProposalState::Revoked => {
                return Err(PriceWriteRejectReason::ProposalRevoked);
            }
            PriceWriteProposalState::Proposed => {
                return Err(PriceWriteRejectReason::NotApproved);
            }
            PriceWriteProposalState::Expired => {
                return Err(PriceWriteRejectReason::TicketExpired);
            }
        }

        let expires_reason = if now_ms >= stored_plan.shortest_evidence_expires_at_ms() {
            Some(PriceWriteRejectReason::EvidenceExpired)
        } else if now_ms >= ticket.expires_at_ms {
            Some(PriceWriteRejectReason::TicketExpired)
        } else {
            None
        };
        if let Some(reason) = expires_reason {
            guard.record_transition(
                &ticket.proposal_id,
                PriceWriteProposalState::Expired,
                "price_write.expired",
                Some(reason),
                now_ms,
            );
            return Err(reason);
        }

        stored_plan.matches_live_observation(live_obs)?;

        guard.used_nonces.insert(ticket.nonce.clone());
        guard.record_transition(
            &ticket.proposal_id,
            PriceWriteProposalState::Consumed,
            "price_write.consumed",
            None,
            now_ms,
        );
        self.trial_consumed_count.fetch_add(1, Ordering::SeqCst);

        Ok(PriceWriteConsumedApproval {
            proposal_id: ticket.proposal_id.clone(),
            ticket_id: ticket.ticket_id.clone(),
            plan: stored_plan,
            consumed_at_ms: now_ms,
        })
    }

    pub fn proposal_state(&self, proposal_id: &str) -> Option<PriceWriteProposalState> {
        self.lock_state()
            .proposals
            .get(proposal_id)
            .map(|p| p.state)
    }

    pub fn audit_events(&self) -> Vec<PriceWriteAuditEvent> {
        self.lock_state().events.clone()
    }

    pub fn trial_consumed_count(&self) -> u64 {
        self.trial_consumed_count.load(Ordering::SeqCst)
    }

    /// Always 0 in MK-LIVE-02.1; real conditional write belongs exclusively to MK-LIVE-02.2.
    pub fn real_input_dispatched_count(&self) -> u64 {
        self.real_input_dispatched_count.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
#[path = "price_write_approval_tests.rs"]
mod tests;
