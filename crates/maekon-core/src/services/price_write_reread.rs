//! Independent post-write re-read verification, five-way outcome classification,
//! bounded polling, human confirmation separation, and redaction-safe funnel metrics
//! for single-cell trial price writes (#14445, MK-LIVE-02.3).
//!
//! Contract: `docs/contracts/price-write-verification.md`.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::models::gui::price_cell::{Month, Scene, Spot, Table, Wanted};
use crate::models::purchase_quote_review::QuantityUnit;
use crate::ports::table_reader::TableReader;

pub const PRICE_WRITE_REREAD_EVENT_SCHEMA_VERSION: &str =
    "automation.gui.price_write_reread_event.v1";

pub const DEFAULT_MAX_REREAD_ATTEMPTS: u8 = 3;
pub const DEFAULT_REREAD_CEILING_MS: u64 = 2_000;
pub const DEFAULT_REREAD_INTERVAL_MS: u64 = 250;
pub const INDETERMINATE_CHECK_CELL_KEY: &str = "indeterminate_check_cell";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PriceWriteRereadConfig {
    pub max_attempts: u8,
    pub ceiling_ms: u64,
    pub retry_interval_ms: u64,
}

impl Default for PriceWriteRereadConfig {
    fn default() -> Self {
        Self {
            max_attempts: DEFAULT_MAX_REREAD_ATTEMPTS,
            ceiling_ms: DEFAULT_REREAD_CEILING_MS,
            retry_interval_ms: DEFAULT_REREAD_INTERVAL_MS,
        }
    }
}

#[async_trait]
pub trait PriceWriteRereadClock: Send + Sync {
    fn now_ms(&self) -> u64;
    async fn sleep_ms(&self, duration_ms: u64);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PriceWriteReadStopReason {
    ConsentRevoked,
    SessionEnded,
    WindowClosed,
    UserStopped,
    UserEditedAfterWrite,
    GenerationSuperseded,
}

pub trait PriceWriteReadAuthority: Send + Sync {
    fn check_read_allowed(
        &self,
        session_id: &str,
        verification_generation: u64,
    ) -> Result<(), PriceWriteReadStopReason>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreWriteDropReason {
    CancelledBeforeWrite,
    PreconditionRejected,
    UnsupportedSurface,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "signal", rename_all = "snake_case")]
pub enum WriteExecutionSignal {
    NotAttempted { reason: PreWriteDropReason },
    WriteReportedSuccess,
    WriteReplyLostOrUncertain,
}

#[derive(Clone, PartialEq, Eq)]
pub struct ExpectedWrittenCellSpec {
    pub ephemeral_task_id: String,
    pub session_id: String,
    pub verification_generation: u64,
    pub window_handle: u64,
    pub document: String,
    pub table_id: String,
    pub row_id: String,
    pub field_id: String,
    pub allowed_target_versions: Vec<u64>,
    pub item_code: String,
    pub month: Month,
    pub unit: QuantityUnit,
    pub currency: String,
    pub expected_unit_price_krw: u64,
    pub baseline_scene: Option<Scene>,
}

impl fmt::Debug for ExpectedWrittenCellSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExpectedWrittenCellSpec")
            .field("ephemeral_task_id", &self.ephemeral_task_id)
            .field("verification_generation", &self.verification_generation)
            .field("item_code", &"<redacted>")
            .field("document", &"<redacted>")
            .field("expected_unit_price_krw", &"<redacted>")
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PriceWriteUnchangedReason {
    WriteNotAttempted(PreWriteDropReason),
    StillEmptyAfterReportedWrite,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PriceWriteMismatchReason {
    NumericValueMismatch,
    AmbiguousNumberFormat,
    AppliedToDifferentRow,
    ContextOrUnitMismatch,
    TargetVersionMismatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PriceWriteIndeterminateReason {
    WriteReplyLostAndUnobservable,
    RereadTimedOutOrCeilingReached,
    StalePreWriteSceneOnly,
    TargetCellMissingInScene,
    PermissionRevokedDuringVerification,
    StoppedOrWindowClosedDuringVerification,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PriceWriteVerificationClass {
    Unchanged {
        reason: PriceWriteUnchangedReason,
    },
    PendingObservation {
        attempts_completed: u8,
    },
    MatchedTargetConfirmed {
        user_confirmed: bool,
    },
    ValueOrContextMismatch {
        reason: PriceWriteMismatchReason,
    },
    IndeterminateNeedsManualCheck {
        reason: PriceWriteIndeterminateReason,
        guidance_key: &'static str,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AllowedFollowUpAction {
    ConfirmObservedMatch,
    InspectTargetCell,
    StartOverFromSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PriceWriteVerificationResult {
    pub ephemeral_task_id: String,
    pub verification_generation: u64,
    pub classification: PriceWriteVerificationClass,
    pub allowed_actions: Vec<AllowedFollowUpAction>,
    pub unsaved_external_form: bool,
    pub superseded_by_user_action: bool,
    pub read_attempts: u8,
    pub elapsed_ms: u64,
    pub rewrite_attempts: u8,
    pub auto_rollback_attempts: u8,
    pub submit_attempts: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PriceWriteVerificationStage {
    ApprovalRecorded,
    WriteAttemptRecorded,
    RereadSettled,
    TargetMatchObserved,
    UserConfirmedResult,
    SupersededOrStopped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriceWriteVerificationAuditRecord {
    pub schema_version: String,
    pub ephemeral_task_id: String,
    pub stage: PriceWriteVerificationStage,
    pub reason_code: String,
    pub elapsed_ms: u64,
    pub read_attempts: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservableDropReason {
    StillEmptyAfterReportedWrite,
    Mismatch(PriceWriteMismatchReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserConfirmationDropReason {
    DismissedOrStartedOver,
    WindowClosedOrSuperseded,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PriceWriteFunnelMetrics {
    pub approved_count: u64,
    pub write_attempted_count: u64,
    pub reread_observable_count: u64,
    pub target_value_matched_count: u64,
    pub user_confirmed_count: u64,
    pub pre_write_drops: BTreeMap<PreWriteDropReason, u64>,
    pub unobservable_drops: BTreeMap<PriceWriteIndeterminateReason, u64>,
    pub observable_non_match_drops: BTreeMap<ObservableDropReason, u64>,
    pub unconfirmed_match_drops: BTreeMap<UserConfirmationDropReason, u64>,
}

impl PriceWriteFunnelMetrics {
    pub fn denominators_reconstructible(&self) -> bool {
        let pre: u64 = self.pre_write_drops.values().copied().sum();
        let unobs: u64 = self.unobservable_drops.values().copied().sum();
        let non_match: u64 = self.observable_non_match_drops.values().copied().sum();
        let unconf: u64 = self.unconfirmed_match_drops.values().copied().sum();
        self.approved_count == self.write_attempted_count + pre
            && self.write_attempted_count == self.reread_observable_count + unobs
            && self.reread_observable_count == self.target_value_matched_count + non_match
            && self.user_confirmed_count + unconf <= self.target_value_matched_count
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidKrwIntegerFormat;

pub fn parse_allowed_krw_integer(raw: &str) -> Result<Option<u64>, InvalidKrwIntegerFormat> {
    if raw.is_empty() {
        return Ok(None);
    }
    if raw != raw.trim() {
        return Err(InvalidKrwIntegerFormat);
    }
    let digits_part = match raw.strip_suffix('원') {
        Some(prefix) => {
            let trimmed = prefix.strip_suffix(' ').unwrap_or(prefix);
            if trimmed.ends_with(' ') {
                return Err(InvalidKrwIntegerFormat);
            }
            trimmed
        }
        None => raw,
    };
    if digits_part == "0" {
        return Ok(Some(0));
    }
    if digits_part.starts_with('0') {
        return Err(InvalidKrwIntegerFormat);
    }
    let mut groups = digits_part.split(',');
    let first = groups.next().ok_or(InvalidKrwIntegerFormat)?;
    if first.is_empty() || !first.bytes().all(|b| b.is_ascii_digit()) {
        return Err(InvalidKrwIntegerFormat);
    }
    let mut canonical = String::from(first);
    let mut has_comma = false;
    for group in groups {
        has_comma = true;
        if group.len() != 3 || !group.bytes().all(|b| b.is_ascii_digit()) {
            return Err(InvalidKrwIntegerFormat);
        }
        canonical.push_str(group);
    }
    if has_comma && first.len() > 3 {
        return Err(InvalidKrwIntegerFormat);
    }
    canonical
        .parse::<u64>()
        .map(Some)
        .map_err(|_| InvalidKrwIntegerFormat)
}

#[derive(Default)]
struct VerifierLedger {
    metrics: PriceWriteFunnelMetrics,
    audit_log: Vec<PriceWriteVerificationAuditRecord>,
    matched_tasks: BTreeMap<String, (u64, bool)>,
}

impl VerifierLedger {
    fn push_audit(
        &mut self,
        task_id: &str,
        stage: PriceWriteVerificationStage,
        code: &str,
        stats: (u8, u64),
    ) {
        self.audit_log.push(PriceWriteVerificationAuditRecord {
            schema_version: PRICE_WRITE_REREAD_EVENT_SCHEMA_VERSION.to_owned(),
            ephemeral_task_id: task_id.to_owned(),
            stage,
            reason_code: code.to_owned(),
            elapsed_ms: stats.1,
            read_attempts: stats.0,
        });
    }
}

pub struct PriceWriteRereadVerifier {
    reader: Arc<dyn TableReader>,
    authority: Arc<dyn PriceWriteReadAuthority>,
    clock: Arc<dyn PriceWriteRereadClock>,
    config: PriceWriteRereadConfig,
    ledger: Mutex<VerifierLedger>,
    #[cfg(test)]
    echo_requested_value_for_test: std::sync::atomic::AtomicBool,
}

impl PriceWriteRereadVerifier {
    pub fn new(
        reader: Arc<dyn TableReader>,
        authority: Arc<dyn PriceWriteReadAuthority>,
        clock: Arc<dyn PriceWriteRereadClock>,
        config: PriceWriteRereadConfig,
    ) -> Self {
        Self {
            reader,
            authority,
            clock,
            config,
            ledger: Mutex::new(VerifierLedger::default()),
            #[cfg(test)]
            echo_requested_value_for_test: std::sync::atomic::AtomicBool::new(false),
        }
    }

    #[cfg(test)]
    pub fn set_echo_requested_value_for_test(&self, enabled: bool) {
        self.echo_requested_value_for_test
            .store(enabled, std::sync::atomic::Ordering::SeqCst);
    }

    fn lock_ledger(&self) -> MutexGuard<'_, VerifierLedger> {
        match self.ledger.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        }
    }

    pub fn funnel_metrics(&self) -> PriceWriteFunnelMetrics {
        self.lock_ledger().metrics.clone()
    }

    pub fn audit_records(&self) -> Vec<PriceWriteVerificationAuditRecord> {
        self.lock_ledger().audit_log.clone()
    }

    pub fn confirm_observed_result(
        &self,
        task_id: &str,
        generation: u64,
        session_id: &str,
    ) -> bool {
        if self
            .authority
            .check_read_allowed(session_id, generation)
            .is_err()
        {
            return false;
        }
        let mut guard = self.lock_ledger();
        let Some((recorded_gen, confirmed)) = guard.matched_tasks.get_mut(task_id) else {
            return false;
        };
        if *recorded_gen != generation || *confirmed {
            return false;
        }
        *confirmed = true;
        guard.metrics.user_confirmed_count += 1;
        guard.push_audit(
            task_id,
            PriceWriteVerificationStage::UserConfirmedResult,
            "user_confirmed_observed_match",
            (0, 0),
        );
        true
    }

    pub fn record_unconfirmed_match_drop(
        &self,
        task_id: &str,
        generation: u64,
        reason: UserConfirmationDropReason,
    ) -> bool {
        let mut guard = self.lock_ledger();
        let Some(&(recorded_gen, confirmed)) = guard.matched_tasks.get(task_id) else {
            return false;
        };
        if recorded_gen != generation || confirmed {
            return false;
        }
        guard.matched_tasks.remove(task_id);
        *guard
            .metrics
            .unconfirmed_match_drops
            .entry(reason)
            .or_insert(0) += 1;
        true
    }

    pub async fn verify_after_write(
        &self,
        write_signal: WriteExecutionSignal,
        expected: &ExpectedWrittenCellSpec,
    ) -> PriceWriteVerificationResult {
        let started_ms = self.clock.now_ms();
        self.record_approval_and_attempt(write_signal, &expected.ephemeral_task_id);

        if let WriteExecutionSignal::NotAttempted { reason } = write_signal {
            return build_result(
                expected,
                PriceWriteVerificationClass::Unchanged {
                    reason: PriceWriteUnchangedReason::WriteNotAttempted(reason),
                },
                vec![AllowedFollowUpAction::StartOverFromSource],
                (false, false),
                (0, 0),
            );
        }

        #[cfg(test)]
        if self
            .echo_requested_value_for_test
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return self.finish_matched(expected, (0, 0));
        }

        let Some(wanted) = Wanted::new(
            &expected.item_code,
            &expected.currency,
            expected.unit,
            expected.month,
        ) else {
            return self.finish_mismatch(
                expected,
                PriceWriteMismatchReason::ContextOrUnitMismatch,
                (0, 0),
            );
        };

        let (mut attempts, mut saw_stale, mut saw_empty) = (0u8, false, false);
        while attempts < self.config.max_attempts {
            let elapsed_before = self.clock.now_ms().saturating_sub(started_ms);
            if elapsed_before > self.config.ceiling_ms {
                return self.finish_indeterminate(
                    expected,
                    PriceWriteIndeterminateReason::RereadTimedOutOrCeilingReached,
                    false,
                    (attempts, elapsed_before),
                );
            }
            if let Err(stop) = self
                .authority
                .check_read_allowed(&expected.session_id, expected.verification_generation)
            {
                return self.finish_stopped(expected, stop, (attempts, elapsed_before));
            }

            attempts += 1;
            let read_res = self
                .reader
                .read(expected.window_handle, None, &wanted)
                .await;
            let elapsed_after = self.clock.now_ms().saturating_sub(started_ms);

            if let Err(stop) = self
                .authority
                .check_read_allowed(&expected.session_id, expected.verification_generation)
            {
                return self.finish_stopped(expected, stop, (attempts, elapsed_after));
            }

            if let Ok(reading) = read_res {
                if expected.baseline_scene.as_ref() == Some(&reading.scene) {
                    saw_stale = true;
                } else {
                    saw_stale = false;
                    match evaluate_fresh_scene(&reading.scene, &wanted, expected) {
                        FreshSceneEval::Matched => {
                            return self.finish_matched(expected, (attempts, elapsed_after))
                        }
                        FreshSceneEval::Mismatch(r) => {
                            return self.finish_mismatch(expected, r, (attempts, elapsed_after))
                        }
                        FreshSceneEval::StillEmpty => saw_empty = true,
                        FreshSceneEval::TargetMissing => {
                            return self.finish_indeterminate(
                                expected,
                                PriceWriteIndeterminateReason::TargetCellMissingInScene,
                                false,
                                (attempts, elapsed_after),
                            );
                        }
                    }
                }
            }

            if attempts < self.config.max_attempts {
                let now_elapsed = self.clock.now_ms().saturating_sub(started_ms);
                if now_elapsed + self.config.retry_interval_ms > self.config.ceiling_ms {
                    return self.finish_exhausted(
                        write_signal,
                        expected,
                        (saw_stale, saw_empty),
                        (attempts, now_elapsed),
                    );
                }
                self.clock.sleep_ms(self.config.retry_interval_ms).await;
            }
        }

        let final_elapsed = self.clock.now_ms().saturating_sub(started_ms);
        self.finish_exhausted(
            write_signal,
            expected,
            (saw_stale, saw_empty),
            (attempts, final_elapsed),
        )
    }

    fn record_approval_and_attempt(&self, signal: WriteExecutionSignal, task_id: &str) {
        let mut g = self.lock_ledger();
        g.metrics.approved_count += 1;
        g.push_audit(
            task_id,
            PriceWriteVerificationStage::ApprovalRecorded,
            "approved",
            (0, 0),
        );
        match signal {
            WriteExecutionSignal::NotAttempted { reason } => {
                *g.metrics.pre_write_drops.entry(reason).or_insert(0) += 1;
            }
            WriteExecutionSignal::WriteReportedSuccess
            | WriteExecutionSignal::WriteReplyLostOrUncertain => {
                g.metrics.write_attempted_count += 1;
                g.push_audit(
                    task_id,
                    PriceWriteVerificationStage::WriteAttemptRecorded,
                    "write_attempted",
                    (0, 0),
                );
            }
        }
    }

    fn finish_matched(
        &self,
        expected: &ExpectedWrittenCellSpec,
        stats: (u8, u64),
    ) -> PriceWriteVerificationResult {
        {
            let mut g = self.lock_ledger();
            g.metrics.reread_observable_count += 1;
            g.metrics.target_value_matched_count += 1;
            g.matched_tasks.insert(
                expected.ephemeral_task_id.clone(),
                (expected.verification_generation, false),
            );
            g.push_audit(
                &expected.ephemeral_task_id,
                PriceWriteVerificationStage::TargetMatchObserved,
                "matched_awaiting_user_confirm",
                stats,
            );
        }
        build_result(
            expected,
            PriceWriteVerificationClass::MatchedTargetConfirmed {
                user_confirmed: false,
            },
            vec![AllowedFollowUpAction::ConfirmObservedMatch],
            (true, false),
            stats,
        )
    }

    fn finish_mismatch(
        &self,
        expected: &ExpectedWrittenCellSpec,
        reason: PriceWriteMismatchReason,
        stats: (u8, u64),
    ) -> PriceWriteVerificationResult {
        self.finish_non_match_observable(
            expected,
            PriceWriteVerificationClass::ValueOrContextMismatch { reason },
            ObservableDropReason::Mismatch(reason),
            "value_or_context_mismatch",
            stats,
        )
    }

    fn finish_non_match_observable(
        &self,
        expected: &ExpectedWrittenCellSpec,
        class: PriceWriteVerificationClass,
        drop_reason: ObservableDropReason,
        code: &str,
        stats: (u8, u64),
    ) -> PriceWriteVerificationResult {
        {
            let mut g = self.lock_ledger();
            g.metrics.reread_observable_count += 1;
            *g.metrics
                .observable_non_match_drops
                .entry(drop_reason)
                .or_insert(0) += 1;
            g.push_audit(
                &expected.ephemeral_task_id,
                PriceWriteVerificationStage::RereadSettled,
                code,
                stats,
            );
        }
        build_result(
            expected,
            class,
            vec![
                AllowedFollowUpAction::InspectTargetCell,
                AllowedFollowUpAction::StartOverFromSource,
            ],
            (true, false),
            stats,
        )
    }

    fn finish_stopped(
        &self,
        expected: &ExpectedWrittenCellSpec,
        stop: PriceWriteReadStopReason,
        stats: (u8, u64),
    ) -> PriceWriteVerificationResult {
        let (reason, superseded) = match stop {
            PriceWriteReadStopReason::ConsentRevoked | PriceWriteReadStopReason::SessionEnded => (
                PriceWriteIndeterminateReason::PermissionRevokedDuringVerification,
                false,
            ),
            PriceWriteReadStopReason::UserEditedAfterWrite
            | PriceWriteReadStopReason::GenerationSuperseded
            | PriceWriteReadStopReason::WindowClosed => (
                PriceWriteIndeterminateReason::StoppedOrWindowClosedDuringVerification,
                true,
            ),
            PriceWriteReadStopReason::UserStopped => (
                PriceWriteIndeterminateReason::StoppedOrWindowClosedDuringVerification,
                false,
            ),
        };
        self.finish_indeterminate(expected, reason, superseded, stats)
    }

    fn finish_indeterminate(
        &self,
        expected: &ExpectedWrittenCellSpec,
        reason: PriceWriteIndeterminateReason,
        superseded: bool,
        stats: (u8, u64),
    ) -> PriceWriteVerificationResult {
        {
            let mut g = self.lock_ledger();
            *g.metrics.unobservable_drops.entry(reason).or_insert(0) += 1;
            let stage = if superseded {
                PriceWriteVerificationStage::SupersededOrStopped
            } else {
                PriceWriteVerificationStage::RereadSettled
            };
            g.push_audit(
                &expected.ephemeral_task_id,
                stage,
                "indeterminate_manual_check",
                stats,
            );
        }
        let actions = if superseded {
            Vec::new()
        } else {
            vec![
                AllowedFollowUpAction::InspectTargetCell,
                AllowedFollowUpAction::StartOverFromSource,
            ]
        };
        build_result(
            expected,
            PriceWriteVerificationClass::IndeterminateNeedsManualCheck {
                reason,
                guidance_key: INDETERMINATE_CHECK_CELL_KEY,
            },
            actions,
            (true, superseded),
            stats,
        )
    }

    fn finish_exhausted(
        &self,
        signal: WriteExecutionSignal,
        expected: &ExpectedWrittenCellSpec,
        flags: (bool, bool),
        stats: (u8, u64),
    ) -> PriceWriteVerificationResult {
        if flags.1 && signal == WriteExecutionSignal::WriteReportedSuccess {
            return self.finish_non_match_observable(
                expected,
                PriceWriteVerificationClass::Unchanged {
                    reason: PriceWriteUnchangedReason::StillEmptyAfterReportedWrite,
                },
                ObservableDropReason::StillEmptyAfterReportedWrite,
                "unchanged_still_empty",
                stats,
            );
        }
        let reason = if flags.0 {
            PriceWriteIndeterminateReason::StalePreWriteSceneOnly
        } else if signal == WriteExecutionSignal::WriteReplyLostOrUncertain {
            PriceWriteIndeterminateReason::WriteReplyLostAndUnobservable
        } else {
            PriceWriteIndeterminateReason::RereadTimedOutOrCeilingReached
        };
        self.finish_indeterminate(expected, reason, false, stats)
    }
}

fn build_result(
    expected: &ExpectedWrittenCellSpec,
    classification: PriceWriteVerificationClass,
    allowed_actions: Vec<AllowedFollowUpAction>,
    flags: (bool, bool),
    stats: (u8, u64),
) -> PriceWriteVerificationResult {
    PriceWriteVerificationResult {
        ephemeral_task_id: expected.ephemeral_task_id.clone(),
        verification_generation: expected.verification_generation,
        classification,
        allowed_actions,
        unsaved_external_form: flags.0,
        superseded_by_user_action: flags.1,
        read_attempts: stats.0,
        elapsed_ms: stats.1,
        rewrite_attempts: 0,
        auto_rollback_attempts: 0,
        submit_attempts: 0,
    }
}

enum FreshSceneEval {
    Matched,
    Mismatch(PriceWriteMismatchReason),
    StillEmpty,
    TargetMissing,
}

fn evaluate_fresh_scene(
    scene: &Scene,
    wanted: &Wanted,
    expected: &ExpectedWrittenCellSpec,
) -> FreshSceneEval {
    if scene.document != expected.document {
        return FreshSceneEval::TargetMissing;
    }
    let Some((table_idx, table)) = scene
        .tables
        .iter()
        .enumerate()
        .find(|(_, t)| table_matches_expected_base(t, &expected.table_id))
    else {
        return FreshSceneEval::TargetMissing;
    };
    let Some((row_idx, row)) = table
        .rows
        .iter()
        .enumerate()
        .find(|(_, r)| id_base(&r.id) == id_base(&expected.row_id))
    else {
        return if any_other_row_carries_expected_price(scene, expected) {
            FreshSceneEval::Mismatch(PriceWriteMismatchReason::AppliedToDifferentRow)
        } else {
            FreshSceneEval::TargetMissing
        };
    };
    let Some((col_idx, cell)) = row
        .cells
        .iter()
        .enumerate()
        .find(|(_, c)| cell_logical_key(&c.id) == cell_logical_key(&expected.field_id))
    else {
        return FreshSceneEval::TargetMissing;
    };
    if table.id != expected.table_id || !version_allowed(&row.id, &cell.id, expected) {
        return FreshSceneEval::Mismatch(PriceWriteMismatchReason::TargetVersionMismatch);
    }
    let spot = Spot {
        table: table_idx,
        row: row_idx,
        column: col_idx,
    };
    if !scene
        .matches(wanted)
        .is_ok_and(|spots| spots.len() == 1 && spots[0] == spot)
    {
        return FreshSceneEval::Mismatch(PriceWriteMismatchReason::ContextOrUnitMismatch);
    }
    match parse_allowed_krw_integer(&cell.text) {
        Ok(None) if any_other_row_carries_expected_price(scene, expected) => {
            FreshSceneEval::Mismatch(PriceWriteMismatchReason::AppliedToDifferentRow)
        }
        Ok(None) => FreshSceneEval::StillEmpty,
        Ok(Some(v)) if v == expected.expected_unit_price_krw => FreshSceneEval::Matched,
        Ok(Some(_)) => FreshSceneEval::Mismatch(PriceWriteMismatchReason::NumericValueMismatch),
        Err(InvalidKrwIntegerFormat) => {
            FreshSceneEval::Mismatch(PriceWriteMismatchReason::AmbiguousNumberFormat)
        }
    }
}

fn id_base(id: &str) -> &str {
    id.split_once('@').map_or(id, |(base, _)| base)
}

fn cell_logical_key(id: &str) -> (&str, &str) {
    let (left, suffix) = id.split_once('/').unwrap_or((id, ""));
    (id_base(left), suffix)
}

fn extract_version_tag(id: &str) -> Option<u64> {
    let (_, after_at) = id.split_once('@')?;
    let digits: String = after_at.chars().take_while(char::is_ascii_digit).collect();
    (!digits.is_empty())
        .then(|| digits.parse::<u64>().ok())
        .flatten()
}

fn table_matches_expected_base(table: &Table, expected_table_id: &str) -> bool {
    id_base(&table.id) == id_base(expected_table_id)
}

fn version_allowed(row_id: &str, cell_id: &str, expected: &ExpectedWrittenCellSpec) -> bool {
    let Some(row_ver) = extract_version_tag(row_id) else {
        return row_id == expected.row_id && cell_id == expected.field_id;
    };
    extract_version_tag(cell_id).is_some_and(|cell_ver| {
        row_ver == cell_ver && expected.allowed_target_versions.contains(&row_ver)
    })
}

fn any_other_row_carries_expected_price(scene: &Scene, expected: &ExpectedWrittenCellSpec) -> bool {
    let target_row_base = id_base(&expected.row_id);
    scene
        .tables
        .iter()
        .filter(|t| table_matches_expected_base(t, &expected.table_id))
        .any(|t| {
            t.rows
                .iter()
                .filter(|r| id_base(&r.id) != target_row_base)
                .any(|r| {
                    r.cells.iter().any(|c| {
                        parse_allowed_krw_integer(&c.text)
                            == Ok(Some(expected.expected_unit_price_krw))
                    })
                })
        })
}

#[cfg(test)]
#[path = "price_write_reread_tests.rs"]
mod tests;
