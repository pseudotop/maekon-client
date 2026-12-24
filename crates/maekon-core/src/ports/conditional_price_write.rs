//! Minimal core port and state models for single-cell conditional price writes
//! on an approved local trial ERP surface (#14444, MK-LIVE-02.2).
//!
//! Contract: `docs/contracts/conditional-price-write.md`.
//! Measurement limit: atomic compare-and-set guarantees on a cooperative local
//! trial surface do not imply that arbitrary third-party ERPs provide the same
//! atomic empty-cell precondition check.

use std::fmt;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::models::gui::{
    price_cell::Month, PriceUnit, PriceWriteConsumedApproval, PriceWritePlan,
    PriceWriteRejectReason,
};
use crate::models::purchase_quote_review::MAX_EXACT_INTEGER;

pub const CONDITIONAL_PRICE_WRITE_EVENT_SCHEMA_VERSION: &str =
    "automation.gui.conditional_price_write_event.v1";

/// Deterministic clock port so expiration and stop/commit races are reproducible.
pub trait ConditionalWriteClock: Send + Sync {
    fn now_ms(&self) -> i64;
}

/// Classification of the current cell content observed at the surface right before
/// a conditional mutation. Only [`Self::StrictlyEmpty`] satisfies the empty-cell
/// precondition; `"0"`, whitespace-only strings, existing numbers, and hidden defaults
/// are all rejected without modifying the user's value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CellContentState {
    StrictlyEmpty,
    ZeroValue,
    WhitespaceOnly,
    HiddenDefault,
    FilledText { char_len: usize },
}

impl CellContentState {
    /// Classifies raw cell text and hidden-default metadata under the strict empty rule.
    pub fn classify(raw_text: &str, has_hidden_default: bool) -> Self {
        if has_hidden_default {
            return Self::HiddenDefault;
        }
        if raw_text.is_empty() {
            return Self::StrictlyEmpty;
        }
        if raw_text.trim().is_empty() {
            return Self::WhitespaceOnly;
        }
        if raw_text.trim() == "0" {
            return Self::ZeroValue;
        }
        Self::FilledText {
            char_len: raw_text.chars().count(),
        }
    }

    pub fn is_strictly_empty(&self) -> bool {
        matches!(self, Self::StrictlyEmpty)
    }
}

/// Explicit reason why a target window or form cannot accept a trial conditional write
/// and must fall back to read-only guidance with zero write attempts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnsupportedSurfaceReason {
    TrialFeatureDisabled,
    UntrustedSurfaceInstance,
    InstanceIdMismatch,
    UnsupportedGenericBrowser,
    AutoSaveEnabledOnSurface,
    SubmitCapableFormForbidden,
    ExternalNetworkSurfaceForbidden,
    ReadOnlyOrDisabledField,
    SurfaceDisconnected,
}

/// Distinguishable rejection reasons before or during a conditional write attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConditionalPriceWriteReject {
    UnsupportedSurface(UnsupportedSurfaceReason),
    ApprovalRejected(PriceWriteRejectReason),
    ConsentNotGranted,
    SessionInactiveOrMismatched,
    FocusLostOrWindowChanged,
    DuplicateRequestId,
    PendingUnverifiedOutcomeExists,
    InvalidIntegerRepresentation,
    TargetNotStrictlyEmpty,
    RowOrderOrIdentityChanged,
    TargetVersionConflict,
    SurfaceAuthenticationFailed,
}

/// Live runtime verification snapshot refreshed right before invoking the trial surface.
#[derive(Clone, PartialEq, Eq)]
pub struct RuntimeWriteGateSnapshot {
    pub trial_mode_enabled: bool,
    pub consent_granted: bool,
    pub session_active: bool,
    pub session_id: String,
    pub session_generation: u64,
    pub policy_version: u64,
    pub correction_turn: u64,
    pub focused_window_id: String,
    pub request_sha256: String,
    pub quote_sha256: String,
    pub source_expires_at_ms: i64,
}

impl RuntimeWriteGateSnapshot {
    /// Builds a matching runtime gate snapshot from a valid plan (for baseline and differential tests).
    pub fn matching(plan: &PriceWritePlan) -> Self {
        Self {
            trial_mode_enabled: true,
            consent_granted: true,
            session_active: true,
            session_id: plan.session_id.clone(),
            session_generation: plan.session_generation,
            policy_version: plan.policy_version,
            correction_turn: plan.correction_turn,
            focused_window_id: plan.target.window_id.clone(),
            request_sha256: plan.source.request_sha256.clone(),
            quote_sha256: plan.source.quote_sha256.clone(),
            source_expires_at_ms: plan.source.source_expires_at_ms,
        }
    }

    /// Validates runtime consent, session, workbook hashes, focus, turn, and expiration
    /// against the immutable consumed approval plan.
    pub fn verify_against_plan(
        &self,
        plan: &PriceWritePlan,
        now_ms: i64,
    ) -> Result<(), ConditionalPriceWriteReject> {
        if !self.trial_mode_enabled {
            return Err(ConditionalPriceWriteReject::UnsupportedSurface(
                UnsupportedSurfaceReason::TrialFeatureDisabled,
            ));
        }
        if !self.consent_granted {
            return Err(ConditionalPriceWriteReject::ConsentNotGranted);
        }
        if !self.session_active
            || self.session_id != plan.session_id
            || self.session_generation != plan.session_generation
            || self.policy_version != plan.policy_version
        {
            return Err(ConditionalPriceWriteReject::SessionInactiveOrMismatched);
        }
        if self.correction_turn != plan.correction_turn {
            return Err(ConditionalPriceWriteReject::ApprovalRejected(
                PriceWriteRejectReason::CorrectionTurnSuperseded,
            ));
        }
        if self.focused_window_id != plan.target.window_id {
            return Err(ConditionalPriceWriteReject::FocusLostOrWindowChanged);
        }
        if self.request_sha256 != plan.source.request_sha256
            || self.quote_sha256 != plan.source.quote_sha256
            || self.source_expires_at_ms != plan.source.source_expires_at_ms
        {
            return Err(ConditionalPriceWriteReject::ApprovalRejected(
                PriceWriteRejectReason::SourceHashChanged,
            ));
        }
        if now_ms >= plan.shortest_evidence_expires_at_ms() {
            return Err(ConditionalPriceWriteReject::ApprovalRejected(
                PriceWriteRejectReason::EvidenceExpired,
            ));
        }
        plan.validate()
            .map_err(ConditionalPriceWriteReject::ApprovalRejected)?;
        Ok(())
    }
}

/// Exact whole-number KRW wire payload separated from localized display formatting.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WholeKrwInputValue {
    unit_price_krw: u64,
    canonical_digits: String,
}

impl WholeKrwInputValue {
    /// Formats a validated positive whole-number KRW amount as plain ASCII digits
    /// without thousand separators, currency symbols, or unit suffixes.
    pub fn try_from_plan(plan: &PriceWritePlan) -> Result<Self, ConditionalPriceWriteReject> {
        if plan.value.currency != "KRW"
            || plan.value.unit_price == 0
            || plan.value.unit_price > MAX_EXACT_INTEGER
        {
            return Err(ConditionalPriceWriteReject::InvalidIntegerRepresentation);
        }
        Ok(Self {
            unit_price_krw: plan.value.unit_price,
            canonical_digits: plan.value.unit_price.to_string(),
        })
    }

    pub fn unit_price_krw(&self) -> u64 {
        self.unit_price_krw
    }

    pub fn canonical_digits(&self) -> &str {
        &self.canonical_digits
    }
}

impl fmt::Debug for WholeKrwInputValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WholeKrwInputValue")
            .field("unit_price_krw", &"<redacted>")
            .field("digit_len", &self.canonical_digits.len())
            .finish()
    }
}

/// Request envelope pairing a one-time consumed approval with a unique execution request ID
/// and the bound trial surface instance ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConditionalPriceWriteRequest {
    pub request_id: String,
    pub surface_instance_id: String,
    pub consumed_approval: PriceWriteConsumedApproval,
}

/// Authenticated compare-and-set command sent across the local trial surface boundary.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrialSurfaceCompareAndSetCommand {
    pub request_id: String,
    pub surface_instance_id: String,
    pub window_id: String,
    pub document_id: String,
    pub table_id: String,
    pub row_id: String,
    pub field_id: String,
    pub column_heading: String,
    pub expected_target_version: u64,
    pub item_code: String,
    pub month: Month,
    pub unit: PriceUnit,
    pub currency: String,
    pub input_value: WholeKrwInputValue,
    pub auth_tag_hex: String,
}

impl TrialSurfaceCompareAndSetCommand {
    /// Length-prefixed canonical material authenticated by the per-instance HMAC secret.
    pub fn canonical_auth_material(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::with_capacity(384);
        let mut push = |field: &str| {
            let _ = write!(out, "{}:{};", field.len(), field);
        };
        push(&self.request_id);
        push(&self.surface_instance_id);
        push(&self.window_id);
        push(&self.document_id);
        push(&self.table_id);
        push(&self.row_id);
        push(&self.field_id);
        push(&self.column_heading);
        push(&self.expected_target_version.to_string());
        push(&self.item_code);
        push(&self.month.year.to_string());
        push(&self.month.month.to_string());
        push(self.unit.as_code());
        push(&self.currency);
        push(self.input_value.canonical_digits());
        out
    }
}

/// Result returned by a cooperative local trial surface adapter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum TrialSurfaceMutationResult {
    Committed { new_target_version: u64 },
    Rejected { reason: ConditionalPriceWriteReject },
    ResponseLost,
}

/// High-level outcome of a single-cell conditional price write execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ConditionalPriceWriteOutcome {
    /// Single empty target cell was updated once; `requires_reread_confirmation` is set
    /// when a stop signal arrived after commit so MK-LIVE-02.3 re-reads before declaring final state.
    CommittedOnce {
        request_id: String,
        proposal_id: String,
        new_target_version: u64,
        requires_reread_confirmation: bool,
    },
    /// Unsupported or spoofed surface: zero write attempts, caller stays in read-only guidance.
    FallbackToGuidance {
        request_id: String,
        reason: UnsupportedSurfaceReason,
    },
    /// Cancelled before the surface committed: zero writes occurred.
    CancelledBeforeWrite {
        request_id: String,
        proposal_id: String,
    },
    /// Precondition, version, duplicate request ID, or runtime gate rejected with zero writes.
    RejectedZeroWrites {
        request_id: String,
        reason: ConditionalPriceWriteReject,
    },
    /// Surface reply was lost after invocation; zero auto-retries and zero auto-clears occur.
    /// User and MK-LIVE-02.3 must re-read to confirm whether the mutation landed.
    IndeterminateNeedsVerification {
        request_id: String,
        proposal_id: String,
    },
}

/// Persistent / restart-surviving marker for an indeterminate write whose reply was lost,
/// ensuring restarts never auto-retry or auto-clear an unconfirmed field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnverifiedWriteRecord {
    pub request_id: String,
    pub proposal_id: String,
    pub session_id: String,
    pub surface_instance_id: String,
    pub table_id: String,
    pub row_id: String,
    pub field_id: String,
    pub recorded_at_ms: i64,
}

/// Redaction-safe audit event emitted for every conditional write outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConditionalPriceWriteAuditEvent {
    pub schema_version: String,
    pub request_id: String,
    pub proposal_id: String,
    pub session_id: String,
    pub event_type: String,
    pub committed_writes: u8,
    pub requires_verification: bool,
    pub reject_reason: Option<ConditionalPriceWriteReject>,
    pub emitted_at_ms: i64,
}

/// Core port for single-cell conditional price writes against an approved trial surface.
#[async_trait]
pub trait ConditionalPriceWritePort: Send + Sync {
    async fn execute_conditional_write(
        &self,
        request: ConditionalPriceWriteRequest,
    ) -> ConditionalPriceWriteOutcome;

    fn request_stop(&self, session_id: &str) -> bool;

    fn unverified_writes(&self) -> Vec<UnverifiedWriteRecord>;
}

#[cfg(test)]
#[path = "conditional_price_write_tests.rs"]
mod tests;
