//! One-time price-write approval plan, state machine, and redaction-safe audit
//! contracts bound to reviewed quote evidence, external cell identity, and
//! correction turn (#14443, MK-LIVE-02.1).
//!
//! Contract: `docs/contracts/price-write-approval.md`.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::models::gui::price_cell::Month;
use crate::models::purchase_quote_review::{QuantityUnit, MAX_EXACT_INTEGER};

pub const PRICE_WRITE_PROPOSAL_SCHEMA_VERSION: &str = "automation.gui.price_write_proposal.v1";
pub const PRICE_WRITE_TICKET_SCHEMA_VERSION: &str = "automation.gui.price_write_ticket.v1";
pub const PRICE_WRITE_EVENT_SCHEMA_VERSION: &str = "automation.gui.price_write_event.v1";

/// Default 30-second UI auto-deny deadline for the confirmation modal.
pub const DEFAULT_PRICE_WRITE_CONFIRM_UI_TTL_MS: u64 = 30_000;
/// Maximum permitted UI confirmation window.
pub const MAX_PRICE_WRITE_CONFIRM_UI_TTL_MS: u64 = 30_000;
/// Minimum permitted TTL for UI confirmation or execution tickets.
pub const MIN_PRICE_WRITE_TTL_MS: u64 = 1_000;
/// Default short-lived post-approval execution ticket TTL (distinct from UI window).
pub const DEFAULT_PRICE_WRITE_TICKET_TTL_MS: u64 = 15_000;
/// Maximum permitted post-approval execution ticket TTL.
pub const MAX_PRICE_WRITE_TICKET_TTL_MS: u64 = 60_000;

/// Serializable unit of measure bound into an immutable [`PriceWritePlan`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PriceUnit {
    #[serde(rename = "EA")]
    Each,
    #[serde(rename = "BOX")]
    Box,
}

impl PriceUnit {
    pub fn as_code(self) -> &'static str {
        match self {
            Self::Each => "EA",
            Self::Box => "BOX",
        }
    }
}

impl From<QuantityUnit> for PriceUnit {
    fn from(unit: QuantityUnit) -> Self {
        match unit {
            QuantityUnit::Each => Self::Each,
            QuantityUnit::Box => Self::Box,
        }
    }
}

impl From<PriceUnit> for QuantityUnit {
    fn from(unit: PriceUnit) -> Self {
        match unit {
            PriceUnit::Each => Self::Each,
            PriceUnit::Box => Self::Box,
        }
    }
}

/// Lifecycle states of a single-cell price-write proposal and its one-time ticket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PriceWriteProposalState {
    Proposed,
    Approved,
    Consumed,
    Revoked,
    Expired,
}

/// Distinguishes how a proposal or approval call was triggered so guidance views,
/// candidate highlights, spoken "yes" utterances, and generic automation modals
/// can never mint or approve a price-write ticket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PriceWriteTriggerOrigin {
    ExplicitUserAction,
    GuidanceDisplay,
    CandidateHighlight,
    VoiceUtterance,
    AutomationCommandModal,
}

/// Distinguishable rejection reasons handed off to the UI and MK-LIVE-02.2 consumer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PriceWriteRejectReason {
    NonExplicitTrigger,
    UnsupportedSchemaVersion,
    MalformedPayload,
    SecretUnavailable,
    UnauthorizedCapability,
    ProposalNotFound,
    InvalidStateTransition,
    ApprovalInProgress,
    UiConfirmationExpired,
    TicketExpired,
    EvidenceExpired,
    InvalidSignature,
    NonceReplayed,
    AlreadyConsumed,
    ProposalRevoked,
    NotApproved,
    PlanTampered,
    InvalidPlan,
    SessionMismatch,
    CorrectionTurnSuperseded,
    SourceHashChanged,
    WindowChanged,
    TargetFieldChanged,
    TargetVersionChanged,
    TargetNotEmpty,
    ItemMismatch,
    MonthMismatch,
    UnitOrCurrencyMismatch,
    PriceAmountMismatch,
    ExternalVerificationFailed,
    UserDenied,
    UserRequestedReselect,
}

/// Reviewed workbook evidence bound into [`PriceWritePlan`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriceWriteSourceBinding {
    pub attempt_id: String,
    pub source_id: String,
    pub case_id: String,
    pub request_revision: String,
    pub quote_revision: String,
    pub request_sha256: String,
    pub quote_sha256: String,
    pub source_expires_at_ms: i64,
}

impl fmt::Debug for PriceWriteSourceBinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PriceWriteSourceBinding")
            .field("attempt_id", &self.attempt_id)
            .field("source_id", &self.source_id)
            .field("quote_revision", &self.quote_revision)
            .field("request_sha256", &"<redacted>")
            .field("quote_sha256", &"<redacted>")
            .field("source_expires_at_ms", &self.source_expires_at_ms)
            .finish()
    }
}

/// External target cell identity, version, and empty-cell precondition.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriceWriteTargetBinding {
    pub window_id: String,
    pub document_id: String,
    pub table_id: String,
    pub row_id: String,
    pub field_id: String,
    pub column_heading: String,
    pub target_version: u64,
    pub require_empty_cell: bool,
}

impl fmt::Debug for PriceWriteTargetBinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PriceWriteTargetBinding")
            .field("window_id", &self.window_id)
            .field("document_id", &"<redacted>")
            .field("table_id", &self.table_id)
            .field("row_id", &self.row_id)
            .field("field_id", &self.field_id)
            .field("target_version", &self.target_version)
            .field("require_empty_cell", &self.require_empty_cell)
            .finish()
    }
}

/// Item, period, unit, currency, and whole-number price bound into [`PriceWritePlan`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriceWriteValueSpec {
    pub item_code: String,
    pub month: Month,
    pub unit: PriceUnit,
    pub currency: String,
    pub unit_price: u64,
}

impl fmt::Debug for PriceWriteValueSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PriceWriteValueSpec")
            .field("item_code", &"<redacted>")
            .field("month", &self.month)
            .field("unit", &self.unit)
            .field("currency", &self.currency)
            .field("unit_price", &"<redacted>")
            .finish()
    }
}

/// Immutable authorization plan created exclusively by the trusted native runtime.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriceWritePlan {
    pub session_id: String,
    pub session_generation: u64,
    pub policy_version: u64,
    pub correction_turn: u64,
    pub session_expires_at_ms: i64,
    pub source: PriceWriteSourceBinding,
    pub target: PriceWriteTargetBinding,
    pub value: PriceWriteValueSpec,
}

impl fmt::Debug for PriceWritePlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PriceWritePlan")
            .field("session_id", &self.session_id)
            .field("session_generation", &self.session_generation)
            .field("policy_version", &self.policy_version)
            .field("correction_turn", &self.correction_turn)
            .field("session_expires_at_ms", &self.session_expires_at_ms)
            .field("source", &self.source)
            .field("target", &self.target)
            .field("value", &self.value)
            .finish()
    }
}

/// Live re-read of external target, source hashes, and session turn during confirmation
/// or execution consumption (even while the confirmation modal holds focus).
#[derive(Clone, PartialEq, Eq)]
pub struct LivePriceWriteObservation {
    pub session_id: String,
    pub session_generation: u64,
    pub policy_version: u64,
    pub correction_turn: u64,
    pub attempt_id: String,
    pub source_id: String,
    pub case_id: String,
    pub request_revision: String,
    pub quote_revision: String,
    pub request_sha256: String,
    pub quote_sha256: String,
    pub window_id: String,
    pub document_id: String,
    pub table_id: String,
    pub row_id: String,
    pub field_id: String,
    pub column_heading: String,
    pub target_version: u64,
    pub cell_is_strictly_empty: bool,
    pub item_code: String,
    pub month: Month,
    pub unit: PriceUnit,
    pub currency: String,
    pub unit_price: u64,
}

impl LivePriceWriteObservation {
    /// Builds a matching live observation from a valid plan (for baseline and differential tests).
    pub fn matching(plan: &PriceWritePlan) -> Self {
        Self {
            session_id: plan.session_id.clone(),
            session_generation: plan.session_generation,
            policy_version: plan.policy_version,
            correction_turn: plan.correction_turn,
            attempt_id: plan.source.attempt_id.clone(),
            source_id: plan.source.source_id.clone(),
            case_id: plan.source.case_id.clone(),
            request_revision: plan.source.request_revision.clone(),
            quote_revision: plan.source.quote_revision.clone(),
            request_sha256: plan.source.request_sha256.clone(),
            quote_sha256: plan.source.quote_sha256.clone(),
            window_id: plan.target.window_id.clone(),
            document_id: plan.target.document_id.clone(),
            table_id: plan.target.table_id.clone(),
            row_id: plan.target.row_id.clone(),
            field_id: plan.target.field_id.clone(),
            column_heading: plan.target.column_heading.clone(),
            target_version: plan.target.target_version,
            cell_is_strictly_empty: plan.target.require_empty_cell,
            item_code: plan.value.item_code.clone(),
            month: plan.value.month,
            unit: plan.value.unit,
            currency: plan.value.currency.clone(),
            unit_price: plan.value.unit_price,
        }
    }
}

fn non_blank(value: &str) -> bool {
    !value.trim().is_empty()
}

fn is_lower_hex_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn push_len_prefixed(out: &mut String, field: &str) {
    use std::fmt::Write as _;
    let _ = write!(out, "{}:{};", field.len(), field);
}

impl PriceWritePlan {
    /// Shortest expiration timestamp across the owning live session and verified workbooks.
    pub fn shortest_evidence_expires_at_ms(&self) -> i64 {
        self.session_expires_at_ms
            .min(self.source.source_expires_at_ms)
    }

    /// Computes a clamped UI confirmation deadline bounded by shortest underlying evidence.
    pub fn effective_ui_expires_at_ms(&self, now_ms: i64, requested_ttl_ms: Option<u64>) -> i64 {
        let ttl = requested_ttl_ms
            .unwrap_or(DEFAULT_PRICE_WRITE_CONFIRM_UI_TTL_MS)
            .clamp(MIN_PRICE_WRITE_TTL_MS, MAX_PRICE_WRITE_CONFIRM_UI_TTL_MS)
            as i64;
        now_ms
            .saturating_add(ttl)
            .min(self.shortest_evidence_expires_at_ms())
    }

    /// Computes a clamped execution ticket deadline bounded by shortest underlying evidence.
    pub fn effective_ticket_expires_at_ms(
        &self,
        now_ms: i64,
        requested_ttl_ms: Option<u64>,
    ) -> i64 {
        let ttl = requested_ttl_ms
            .unwrap_or(DEFAULT_PRICE_WRITE_TICKET_TTL_MS)
            .clamp(MIN_PRICE_WRITE_TTL_MS, MAX_PRICE_WRITE_TICKET_TTL_MS) as i64;
        now_ms
            .saturating_add(ttl)
            .min(self.shortest_evidence_expires_at_ms())
    }

    /// Validates structural invariants on every bound field.
    pub fn validate(&self) -> Result<(), PriceWriteRejectReason> {
        if !non_blank(&self.session_id)
            || self.session_generation == 0
            || self.policy_version == 0
            || !non_blank(&self.source.attempt_id)
            || !non_blank(&self.source.source_id)
            || !non_blank(&self.source.case_id)
            || !non_blank(&self.source.request_revision)
            || !non_blank(&self.source.quote_revision)
            || !is_lower_hex_sha256(&self.source.request_sha256)
            || !is_lower_hex_sha256(&self.source.quote_sha256)
            || !non_blank(&self.target.window_id)
            || !non_blank(&self.target.document_id)
            || !non_blank(&self.target.table_id)
            || !non_blank(&self.target.row_id)
            || !non_blank(&self.target.field_id)
            || !non_blank(&self.target.column_heading)
            || self.target.target_version == 0
            || !self.target.require_empty_cell
            || !non_blank(&self.value.item_code)
            || !(2000..2100).contains(&self.value.month.year)
            || !(1..=12).contains(&self.value.month.month)
            || self.value.currency != "KRW"
            || self.value.unit_price == 0
            || self.value.unit_price > MAX_EXACT_INTEGER
        {
            return Err(PriceWriteRejectReason::InvalidPlan);
        }
        Ok(())
    }

    /// Deterministic length-prefixed canonical payload covering every immutable plan field.
    pub fn canonical_signing_material(&self) -> String {
        let mut out = String::with_capacity(512);
        push_len_prefixed(&mut out, &self.session_id);
        push_len_prefixed(&mut out, &self.session_generation.to_string());
        push_len_prefixed(&mut out, &self.policy_version.to_string());
        push_len_prefixed(&mut out, &self.correction_turn.to_string());
        push_len_prefixed(&mut out, &self.session_expires_at_ms.to_string());
        push_len_prefixed(&mut out, &self.source.attempt_id);
        push_len_prefixed(&mut out, &self.source.source_id);
        push_len_prefixed(&mut out, &self.source.case_id);
        push_len_prefixed(&mut out, &self.source.request_revision);
        push_len_prefixed(&mut out, &self.source.quote_revision);
        push_len_prefixed(&mut out, &self.source.request_sha256);
        push_len_prefixed(&mut out, &self.source.quote_sha256);
        push_len_prefixed(&mut out, &self.source.source_expires_at_ms.to_string());
        push_len_prefixed(&mut out, &self.target.window_id);
        push_len_prefixed(&mut out, &self.target.document_id);
        push_len_prefixed(&mut out, &self.target.table_id);
        push_len_prefixed(&mut out, &self.target.row_id);
        push_len_prefixed(&mut out, &self.target.field_id);
        push_len_prefixed(&mut out, &self.target.column_heading);
        push_len_prefixed(&mut out, &self.target.target_version.to_string());
        push_len_prefixed(
            &mut out,
            if self.target.require_empty_cell {
                "empty_required"
            } else {
                "any"
            },
        );
        push_len_prefixed(&mut out, &self.value.item_code);
        push_len_prefixed(&mut out, &self.value.month.year.to_string());
        push_len_prefixed(&mut out, &self.value.month.month.to_string());
        push_len_prefixed(&mut out, self.value.unit.as_code());
        push_len_prefixed(&mut out, &self.value.currency);
        push_len_prefixed(&mut out, &self.value.unit_price.to_string());
        out
    }

    /// Compares every bound field against a fresh external & source observation,
    /// returning a specific rejection reason on any drift.
    pub fn matches_live_observation(
        &self,
        obs: &LivePriceWriteObservation,
    ) -> Result<(), PriceWriteRejectReason> {
        if obs.session_id != self.session_id
            || obs.session_generation != self.session_generation
            || obs.policy_version != self.policy_version
        {
            return Err(PriceWriteRejectReason::SessionMismatch);
        }
        if obs.correction_turn != self.correction_turn {
            return Err(PriceWriteRejectReason::CorrectionTurnSuperseded);
        }
        if obs.attempt_id != self.source.attempt_id
            || obs.source_id != self.source.source_id
            || obs.case_id != self.source.case_id
            || obs.request_revision != self.source.request_revision
            || obs.quote_revision != self.source.quote_revision
            || obs.request_sha256 != self.source.request_sha256
            || obs.quote_sha256 != self.source.quote_sha256
        {
            return Err(PriceWriteRejectReason::SourceHashChanged);
        }
        if obs.window_id != self.target.window_id || obs.document_id != self.target.document_id {
            return Err(PriceWriteRejectReason::WindowChanged);
        }
        if obs.table_id != self.target.table_id
            || obs.row_id != self.target.row_id
            || obs.field_id != self.target.field_id
            || obs.column_heading != self.target.column_heading
        {
            return Err(PriceWriteRejectReason::TargetFieldChanged);
        }
        if obs.target_version != self.target.target_version {
            return Err(PriceWriteRejectReason::TargetVersionChanged);
        }
        if !self.target.require_empty_cell || !obs.cell_is_strictly_empty {
            return Err(PriceWriteRejectReason::TargetNotEmpty);
        }
        if obs.item_code != self.value.item_code {
            return Err(PriceWriteRejectReason::ItemMismatch);
        }
        if obs.month != self.value.month {
            return Err(PriceWriteRejectReason::MonthMismatch);
        }
        if obs.unit != self.value.unit || obs.currency != self.value.currency {
            return Err(PriceWriteRejectReason::UnitOrCurrencyMismatch);
        }
        if obs.unit_price != self.value.unit_price {
            return Err(PriceWriteRejectReason::PriceAmountMismatch);
        }
        Ok(())
    }
}

/// Read-only proposal summary projected to the confirmation modal.
/// The renderer receives only `proposal_id` + display fields and cannot supply a plan.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriceWriteProposalView {
    pub schema_version: String,
    pub proposal_id: String,
    pub session_id: String,
    pub session_generation: u64,
    pub correction_turn: u64,
    pub state: PriceWriteProposalState,
    pub quote_revision: String,
    pub item_code: String,
    pub month: Month,
    pub column_heading: String,
    pub unit: PriceUnit,
    pub currency: String,
    pub unit_price: u64,
    pub proposed_at_ms: i64,
    pub ui_expires_at_ms: i64,
    pub evidence_expires_at_ms: i64,
}

impl fmt::Debug for PriceWriteProposalView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PriceWriteProposalView")
            .field("proposal_id", &self.proposal_id)
            .field("session_id", &self.session_id)
            .field("state", &self.state)
            .field("correction_turn", &self.correction_turn)
            .field("item_code", &"<redacted>")
            .field("unit_price", &"<redacted>")
            .field("ui_expires_at_ms", &self.ui_expires_at_ms)
            .finish()
    }
}

/// Signed one-time ticket bound to a single [`PriceWritePlan`].
/// Strictly distinct from `automation.gui.ticket.v1` ([`super::GuiExecutionTicket`]).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriceWriteApprovalTicket {
    pub schema_version: String,
    pub ticket_id: String,
    pub proposal_id: String,
    pub plan: PriceWritePlan,
    pub issued_at_ms: i64,
    pub expires_at_ms: i64,
    pub nonce: String,
    pub signature: String,
}

impl fmt::Debug for PriceWriteApprovalTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PriceWriteApprovalTicket")
            .field("schema_version", &self.schema_version)
            .field("ticket_id", &self.ticket_id)
            .field("proposal_id", &self.proposal_id)
            .field("issued_at_ms", &self.issued_at_ms)
            .field("expires_at_ms", &self.expires_at_ms)
            .field("nonce", &"<redacted>")
            .field("signature", &"<redacted>")
            .finish()
    }
}

impl PriceWriteApprovalTicket {
    /// Domain-separated canonical signing string covering ticket metadata and every plan field.
    pub fn canonical_signing_payload(&self) -> String {
        let mut out = String::with_capacity(640);
        push_len_prefixed(&mut out, &self.schema_version);
        push_len_prefixed(&mut out, &self.ticket_id);
        push_len_prefixed(&mut out, &self.proposal_id);
        push_len_prefixed(&mut out, &self.issued_at_ms.to_string());
        push_len_prefixed(&mut out, &self.expires_at_ms.to_string());
        push_len_prefixed(&mut out, &self.nonce);
        out.push_str(&self.plan.canonical_signing_material());
        out
    }
}

/// Strict wire parser that distinguishes legacy `automation.gui.ticket.v1` or unknown
/// schema versions from missing/malformed fields before any cryptographic check.
pub fn parse_price_write_ticket_json(
    value: &serde_json::Value,
) -> Result<PriceWriteApprovalTicket, PriceWriteRejectReason> {
    let Some(obj) = value.as_object() else {
        return Err(PriceWriteRejectReason::MalformedPayload);
    };
    let Some(version) = obj
        .get("schema_version")
        .and_then(serde_json::Value::as_str)
    else {
        return Err(PriceWriteRejectReason::MalformedPayload);
    };
    if version != PRICE_WRITE_TICKET_SCHEMA_VERSION {
        return Err(PriceWriteRejectReason::UnsupportedSchemaVersion);
    }
    serde_json::from_value::<PriceWriteApprovalTicket>(value.clone())
        .map_err(|_| PriceWriteRejectReason::MalformedPayload)
}

/// Handoff artifact produced once when a [`PriceWriteApprovalTicket`] is atomically consumed.
/// MK-LIVE-02.2 consumes this verified plan; MK-LIVE-02.1 performs zero real input.
#[derive(Clone, PartialEq, Eq)]
pub struct PriceWriteConsumedApproval {
    pub proposal_id: String,
    pub ticket_id: String,
    pub plan: PriceWritePlan,
    pub consumed_at_ms: i64,
}

impl fmt::Debug for PriceWriteConsumedApproval {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PriceWriteConsumedApproval")
            .field("proposal_id", &self.proposal_id)
            .field("ticket_id", &self.ticket_id)
            .field("session_id", &self.plan.session_id)
            .field("consumed_at_ms", &self.consumed_at_ms)
            .finish()
    }
}

/// Redaction-safe lifecycle event: excludes raw text, prices, hashes, nonces,
/// signatures, and capability tokens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriceWriteAuditEvent {
    pub schema_version: String,
    pub proposal_id: String,
    pub session_id: String,
    pub session_generation: u64,
    pub correction_turn: u64,
    pub state: PriceWriteProposalState,
    pub event_type: String,
    pub reason: Option<PriceWriteRejectReason>,
    pub emitted_at_ms: i64,
}

#[cfg(test)]
#[path = "price_write_approval_tests.rs"]
mod tests;
