//! Trial-only native wiring connecting MK-LIVE-02.1's one-time `PriceWriteApprovalService`
//! handoff (`PriceWriteConsumedApproval`) to MK-LIVE-02.2's `ConditionalPriceWriteCoordinator`
//! and approved local `MockErpTrialSurface` (#14444).
//!
//! Intentionally NOT exposed as a `#[tauri::command]` renderer IPC endpoint until
//! MK-LIVE-02.3 independent post-write re-read verification is connected. Production
//! builds keep `trial_mode_enabled == false` by default (`FallbackToGuidance`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use maekon_automation::gui_interaction::{
    ConditionalPriceWriteCoordinator, InMemoryUnverifiedWriteJournal, MockErpInstanceGrant,
    MockErpTrialSurface, RuntimeWriteGateProvider, TrialSurfaceEndpoint, UnverifiedWriteJournal,
};
use maekon_automation::price_write_approval::PriceWriteApprovalService;
use maekon_core::models::gui::{
    LivePriceWriteObservation, PriceWriteApprovalTicket, PriceWritePlan,
};
use maekon_core::ports::conditional_price_write::{
    ConditionalPriceWriteOutcome, ConditionalPriceWritePort, ConditionalPriceWriteReject,
    ConditionalPriceWriteRequest, ConditionalWriteClock, RuntimeWriteGateSnapshot,
    UnverifiedWriteRecord,
};

struct SystemEpochClock;

impl ConditionalWriteClock for SystemEpochClock {
    fn now_ms(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|d| i64::try_from(d.as_millis()).ok())
            .unwrap_or(0)
    }
}

struct TrialRuntimeGate {
    trial_enabled: AtomicBool,
    latest_observation: Mutex<Option<(LivePriceWriteObservation, i64)>>,
}

impl RuntimeWriteGateProvider for TrialRuntimeGate {
    fn snapshot_for_session(&self, session_id: &str) -> RuntimeWriteGateSnapshot {
        let trial_mode_enabled = self.trial_enabled.load(Ordering::SeqCst);
        let guard = match self.latest_observation.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        match guard.as_ref() {
            Some((obs, source_expires_at_ms)) if obs.session_id == session_id => {
                RuntimeWriteGateSnapshot {
                    trial_mode_enabled,
                    consent_granted: true,
                    session_active: true,
                    session_id: obs.session_id.clone(),
                    session_generation: obs.session_generation,
                    policy_version: obs.policy_version,
                    correction_turn: obs.correction_turn,
                    focused_window_id: obs.window_id.clone(),
                    request_sha256: obs.request_sha256.clone(),
                    quote_sha256: obs.quote_sha256.clone(),
                    source_expires_at_ms: *source_expires_at_ms,
                }
            }
            _ => RuntimeWriteGateSnapshot {
                trial_mode_enabled,
                consent_granted: false,
                session_active: false,
                session_id: String::new(),
                session_generation: 0,
                policy_version: 0,
                correction_turn: 0,
                focused_window_id: String::new(),
                request_sha256: String::new(),
                quote_sha256: String::new(),
                source_expires_at_ms: 0,
            },
        }
    }
}

/// Native-only trial bridge between `PriceWriteApprovalService` and `ConditionalPriceWritePort`.
pub struct MockErpTrialWriteRuntime {
    approval_service: Arc<PriceWriteApprovalService>,
    gate: Arc<TrialRuntimeGate>,
    coordinator: ConditionalPriceWriteCoordinator,
}

impl MockErpTrialWriteRuntime {
    /// Default production-safe constructor: `trial_enabled` starts `false` so any execution
    /// attempt falls back to read-only guidance until MK-LIVE-02.3 connects re-read verification.
    pub fn new_default_disabled(
        approval_service: Arc<PriceWriteApprovalService>,
        surface: Arc<dyn TrialSurfaceEndpoint>,
        instance_grant: Option<MockErpInstanceGrant>,
    ) -> Self {
        Self::with_clock_and_journal(
            approval_service,
            Arc::new(SystemEpochClock),
            surface,
            instance_grant,
            Arc::new(InMemoryUnverifiedWriteJournal::default()),
            false,
        )
    }

    pub fn with_clock_and_journal(
        approval_service: Arc<PriceWriteApprovalService>,
        clock: Arc<dyn ConditionalWriteClock>,
        surface: Arc<dyn TrialSurfaceEndpoint>,
        instance_grant: Option<MockErpInstanceGrant>,
        journal: Arc<dyn UnverifiedWriteJournal>,
        trial_enabled: bool,
    ) -> Self {
        let gate = Arc::new(TrialRuntimeGate {
            trial_enabled: AtomicBool::new(trial_enabled),
            latest_observation: Mutex::new(None),
        });
        let coordinator = ConditionalPriceWriteCoordinator::new(
            clock,
            gate.clone(),
            surface,
            instance_grant,
            journal,
        );
        Self {
            approval_service,
            gate,
            coordinator,
        }
    }

    pub fn set_trial_enabled(&self, enabled: bool) {
        self.gate.trial_enabled.store(enabled, Ordering::SeqCst);
    }

    /// Consumes a signed MK-LIVE-02.1 ticket once and dispatches the conditional single-cell
    /// write to the approved trial surface.
    #[allow(clippy::too_many_arguments)]
    pub async fn consume_and_execute_trial_write(
        &self,
        request_id: String,
        surface_instance_id: String,
        session_id: &str,
        capability_token: &str,
        ticket: &PriceWriteApprovalTicket,
        live_obs: &LivePriceWriteObservation,
        now_ms: i64,
    ) -> ConditionalPriceWriteOutcome {
        let consumed = match self
            .approval_service
            .consume_ticket(session_id, capability_token, ticket, live_obs, now_ms)
            .await
        {
            Ok(c) => c,
            Err(reason) => {
                return ConditionalPriceWriteOutcome::RejectedZeroWrites {
                    request_id,
                    reason: ConditionalPriceWriteReject::ApprovalRejected(reason),
                };
            }
        };

        {
            let mut obs_guard = match self.gate.latest_observation.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            *obs_guard = Some((live_obs.clone(), consumed.plan.source.source_expires_at_ms));
        }

        self.coordinator
            .execute_conditional_write(ConditionalPriceWriteRequest {
                request_id,
                surface_instance_id,
                consumed_approval: consumed,
            })
            .await
    }

    pub fn stop_session(&self, session_id: &str) -> bool {
        self.coordinator.request_stop(session_id)
    }

    pub fn unverified_writes(&self) -> Vec<UnverifiedWriteRecord> {
        self.coordinator.unverified_writes()
    }
}

/// Convenience helper for local Windows trial runs launching an approved in-process mock ERP.
pub fn launch_local_mock_erp_trial(
    window_id: &str,
    document_id: &str,
) -> (Arc<MockErpTrialSurface>, MockErpInstanceGrant) {
    MockErpTrialSurface::launch_approved_trial_instance(window_id, document_id)
}

/// Validates whether a candidate plan targets the canonical mock ERP trial table (`monthly-prices@3`).
pub fn targets_mock_erp_monthly_table(plan: &PriceWritePlan) -> bool {
    plan.target.table_id == "monthly-prices@3" && plan.target.require_empty_cell
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use maekon_automation::price_write_approval::ExternalTargetVerifier;
    use maekon_core::models::gui::{
        price_cell::Month, PriceUnit, PriceWriteRejectReason, PriceWriteSourceBinding,
        PriceWriteTargetBinding, PriceWriteTriggerOrigin, PriceWriteValueSpec,
    };
    use maekon_core::ports::conditional_price_write::UnsupportedSurfaceReason;

    struct FixedClock(i64);
    impl ConditionalWriteClock for FixedClock {
        fn now_ms(&self) -> i64 {
            self.0
        }
    }

    struct OkVerifier(LivePriceWriteObservation, i64);
    #[async_trait]
    impl ExternalTargetVerifier for OkVerifier {
        async fn verify_external_target(
            &self,
            _session_id: &str,
            _proposal_id: &str,
        ) -> Result<(LivePriceWriteObservation, i64), PriceWriteRejectReason> {
            Ok((self.0.clone(), self.1))
        }
    }

    fn sample_plan() -> PriceWritePlan {
        PriceWritePlan {
            session_id: "sess-tauri-trial".into(),
            session_generation: 1,
            policy_version: 1,
            correction_turn: 1,
            session_expires_at_ms: 100_000,
            source: PriceWriteSourceBinding {
                attempt_id: "att-1".into(),
                source_id: "src-1".into(),
                case_id: "CASE-1".into(),
                request_revision: "v2".into(),
                quote_revision: "v3".into(),
                request_sha256: "a".repeat(64),
                quote_sha256: "b".repeat(64),
                source_expires_at_ms: 90_000,
            },
            target: PriceWriteTargetBinding {
                window_id: "win-erp".into(),
                document_id: "mock-erp://doc".into(),
                table_id: "monthly-prices@3".into(),
                row_id: "B-208@7".into(),
                field_id: "B-208@7/2026-12.confirmed".into(),
                column_heading: "Confirmed unit price".into(),
                target_version: 7,
                require_empty_cell: true,
            },
            value: PriceWriteValueSpec {
                item_code: "B-208".into(),
                month: Month {
                    year: 2026,
                    month: 12,
                },
                unit: PriceUnit::Each,
                currency: "KRW".into(),
                unit_price: 14_800,
            },
        }
    }

    #[tokio::test]
    async fn end_to_end_approval_to_trial_surface_stays_disabled_by_default_and_writes_once_when_enabled(
    ) {
        let approval_svc = Arc::new(PriceWriteApprovalService::with_secret(
            b"tauri-trial-secret-14444".to_vec(),
        ));
        let (surface, grant) = launch_local_mock_erp_trial("win-erp", "mock-erp://doc");
        let runtime = MockErpTrialWriteRuntime::new_default_disabled(
            approval_svc.clone(),
            surface.clone(),
            Some(grant.clone()),
        );

        let plan = sample_plan();
        assert!(targets_mock_erp_monthly_table(&plan));
        let mut non_mock = plan.clone();
        non_mock.target.table_id = "other-table@1".into();
        assert!(!targets_mock_erp_monthly_table(&non_mock));
        let mut non_empty = plan.clone();
        non_empty.target.require_empty_cell = false;
        assert!(!targets_mock_erp_monthly_table(&non_empty));
        let mut neither = non_mock.clone();
        neither.target.require_empty_cell = false;
        assert!(!targets_mock_erp_monthly_table(&neither));

        let real_now_ms = SystemEpochClock.now_ms();
        assert!(real_now_ms > 1_700_000_000_000);
        assert!(
            !runtime
                .gate
                .snapshot_for_session("sess-tauri-trial")
                .session_active
        );

        let tok = approval_svc.bind_session("sess-tauri-trial", 1, 1, 1, 1_000);
        let obs = LivePriceWriteObservation::matching(&plan);
        let verifier = OkVerifier(obs.clone(), 2_000);

        // 1. With default production setting (`trial_enabled == false`), falls back to guidance with 0 writes.
        let prop1 = approval_svc
            .propose(
                "sess-tauri-trial",
                &tok,
                PriceWriteTriggerOrigin::ExplicitUserAction,
                plan.clone(),
                1_500,
                None,
            )
            .expect("propose 1");
        let tkt1 = approval_svc
            .approve(
                "sess-tauri-trial",
                &tok,
                &prop1.proposal_id,
                PriceWriteTriggerOrigin::ExplicitUserAction,
                &verifier,
                2_000,
                None,
            )
            .await
            .expect("approve 1");
        assert_eq!(
            runtime
                .consume_and_execute_trial_write(
                    "req-disabled".into(),
                    grant.instance_id().to_string(),
                    "sess-tauri-trial",
                    &tok,
                    &tkt1,
                    &obs,
                    2_500,
                )
                .await,
            ConditionalPriceWriteOutcome::FallbackToGuidance {
                request_id: "req-disabled".into(),
                reason: UnsupportedSurfaceReason::TrialFeatureDisabled,
            }
        );
        assert_eq!(surface.telemetry().write_committed_count, 0);

        // 2. Enabling trial mode writes 14800 once; replaying the consumed ticket fails with 0 extra writes.
        let trial_rt = MockErpTrialWriteRuntime::with_clock_and_journal(
            approval_svc.clone(),
            Arc::new(FixedClock(4_000)),
            surface.clone(),
            Some(grant.clone()),
            Arc::new(InMemoryUnverifiedWriteJournal::default()),
            false,
        );
        trial_rt.set_trial_enabled(true);
        let prop2 = approval_svc
            .propose(
                "sess-tauri-trial",
                &tok,
                PriceWriteTriggerOrigin::ExplicitUserAction,
                plan,
                3_000,
                None,
            )
            .expect("propose 2");
        let tkt2 = approval_svc
            .approve(
                "sess-tauri-trial",
                &tok,
                &prop2.proposal_id,
                PriceWriteTriggerOrigin::ExplicitUserAction,
                &verifier,
                3_500,
                None,
            )
            .await
            .expect("approve 2");
        assert_eq!(
            trial_rt
                .consume_and_execute_trial_write(
                    "req-enabled-1".into(),
                    grant.instance_id().to_string(),
                    "sess-tauri-trial",
                    &tok,
                    &tkt2,
                    &obs,
                    4_000,
                )
                .await,
            ConditionalPriceWriteOutcome::CommittedOnce {
                request_id: "req-enabled-1".into(),
                proposal_id: prop2.proposal_id,
                new_target_version: 8,
                requires_reread_confirmation: false,
            }
        );
        assert_eq!(
            trial_rt
                .consume_and_execute_trial_write(
                    "req-enabled-replay".into(),
                    grant.instance_id().to_string(),
                    "sess-tauri-trial",
                    &tok,
                    &tkt2,
                    &obs,
                    4_100,
                )
                .await,
            ConditionalPriceWriteOutcome::RejectedZeroWrites {
                request_id: "req-enabled-replay".into(),
                reason: ConditionalPriceWriteReject::ApprovalRejected(
                    PriceWriteRejectReason::NonceReplayed
                ),
            }
        );
        assert_eq!(surface.telemetry().write_committed_count, 1);
        assert_eq!(
            surface
                .read_cell("B-208@7", "B-208@7/2026-12.confirmed")
                .unwrap()
                .raw_text,
            "14800"
        );
        assert!(trial_rt.unverified_writes().is_empty());
        assert!(
            trial_rt
                .gate
                .snapshot_for_session("sess-tauri-trial")
                .session_active
        );
        assert!(
            !trial_rt
                .gate
                .snapshot_for_session("other-session")
                .session_active
        );
        assert!(!trial_rt.stop_session(""));
        assert!(trial_rt.stop_session("sess-tauri-trial"));
    }

    #[tokio::test]
    async fn system_clock_expiration_and_lost_reply_unverified_journal_are_enforced() {
        let approval_svc = Arc::new(PriceWriteApprovalService::with_secret(
            b"tauri-trial-secret-14444-b".to_vec(),
        ));
        let (surface, grant) = launch_local_mock_erp_trial("win-erp", "mock-erp://doc");
        let runtime = MockErpTrialWriteRuntime::new_default_disabled(
            approval_svc.clone(),
            surface.clone(),
            Some(grant.clone()),
        );
        runtime.set_trial_enabled(true);

        // Plan valid at t=2_000 during ticket consumption, but expired against SystemEpochClock::now_ms()
        // inside ConditionalPriceWriteCoordinator (catches SystemEpochClock::now_ms -> 0 / 1 / -1).
        let plan = sample_plan();
        let tok = approval_svc.bind_session("sess-tauri-trial", 1, 1, 1, 1_000);
        let obs = LivePriceWriteObservation::matching(&plan);
        let verifier = OkVerifier(obs.clone(), 1_800);
        let prop_exp = approval_svc
            .propose(
                "sess-tauri-trial",
                &tok,
                PriceWriteTriggerOrigin::ExplicitUserAction,
                plan.clone(),
                1_500,
                None,
            )
            .expect("propose expired-vs-wallclock");
        let tkt_exp = approval_svc
            .approve(
                "sess-tauri-trial",
                &tok,
                &prop_exp.proposal_id,
                PriceWriteTriggerOrigin::ExplicitUserAction,
                &verifier,
                1_800,
                None,
            )
            .await
            .expect("approve expired-vs-wallclock");
        assert_eq!(
            runtime
                .consume_and_execute_trial_write(
                    "req-wallclock-expired".into(),
                    grant.instance_id().to_string(),
                    "sess-tauri-trial",
                    &tok,
                    &tkt_exp,
                    &obs,
                    2_000,
                )
                .await,
            ConditionalPriceWriteOutcome::RejectedZeroWrites {
                request_id: "req-wallclock-expired".into(),
                reason: ConditionalPriceWriteReject::ApprovalRejected(
                    PriceWriteRejectReason::EvidenceExpired,
                ),
            }
        );
        assert_eq!(surface.telemetry().write_committed_count, 0);

        // Lost reply records an unverified write entry surfaced by `unverified_writes()`.
        let journal = Arc::new(InMemoryUnverifiedWriteJournal::default());
        let lost_rt = MockErpTrialWriteRuntime::with_clock_and_journal(
            approval_svc.clone(),
            Arc::new(FixedClock(4_000)),
            surface.clone(),
            Some(grant.clone()),
            journal,
            true,
        );
        surface.drop_next_reply_after_commit();
        let prop_lost = approval_svc
            .propose(
                "sess-tauri-trial",
                &tok,
                PriceWriteTriggerOrigin::ExplicitUserAction,
                plan,
                3_000,
                None,
            )
            .expect("propose lost");
        let tkt_lost = approval_svc
            .approve(
                "sess-tauri-trial",
                &tok,
                &prop_lost.proposal_id,
                PriceWriteTriggerOrigin::ExplicitUserAction,
                &verifier,
                3_500,
                None,
            )
            .await
            .expect("approve lost");
        assert_eq!(
            lost_rt
                .consume_and_execute_trial_write(
                    "req-lost-reply".into(),
                    grant.instance_id().to_string(),
                    "sess-tauri-trial",
                    &tok,
                    &tkt_lost,
                    &obs,
                    4_000,
                )
                .await,
            ConditionalPriceWriteOutcome::IndeterminateNeedsVerification {
                request_id: "req-lost-reply".into(),
                proposal_id: prop_lost.proposal_id.clone(),
            }
        );
        let unverified = lost_rt.unverified_writes();
        assert_eq!(unverified.len(), 1);
        assert_eq!(unverified[0].proposal_id, prop_lost.proposal_id);
    }
}
