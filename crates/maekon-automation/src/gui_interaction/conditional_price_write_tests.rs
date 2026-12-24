use std::sync::atomic::{AtomicI64, Ordering};

use tokio::sync::Notify;

#[path = "path_replay.rs"]
mod path_replay;

use super::*;
use crate::gui_interaction::mock_erp_surface::MockErpTrialSurface;
use maekon_core::models::gui::{
    price_cell::Month, PriceUnit, PriceWriteConsumedApproval, PriceWritePlan,
    PriceWriteSourceBinding, PriceWriteTargetBinding, PriceWriteValueSpec,
};
use maekon_core::ports::conditional_price_write::UnsupportedSurfaceReason;

struct FakeClock {
    now: AtomicI64,
}

impl FakeClock {
    fn new(initial_ms: i64) -> Arc<Self> {
        Arc::new(Self {
            now: AtomicI64::new(initial_ms),
        })
    }

    fn advance(&self, delta_ms: i64) {
        self.now.fetch_add(delta_ms, Ordering::SeqCst);
    }
}

impl ConditionalWriteClock for FakeClock {
    fn now_ms(&self) -> i64 {
        self.now.load(Ordering::SeqCst)
    }
}

struct MutableGateProvider {
    snapshot: Mutex<RuntimeWriteGateSnapshot>,
}

impl MutableGateProvider {
    fn for_plan(plan: &PriceWritePlan) -> Arc<Self> {
        Arc::new(Self {
            snapshot: Mutex::new(RuntimeWriteGateSnapshot::matching(plan)),
        })
    }
}

impl RuntimeWriteGateProvider for MutableGateProvider {
    fn snapshot_for_session(&self, _session_id: &str) -> RuntimeWriteGateSnapshot {
        self.snapshot.lock().expect("gate lock").clone()
    }
}

struct NotifyBreakpointHook {
    target_point: ExecutionBreakpoint,
    entered: Arc<Notify>,
    release: Arc<Notify>,
}

#[async_trait]
impl ExecutionBreakpointHook for NotifyBreakpointHook {
    async fn on_breakpoint(
        &self,
        point: ExecutionBreakpoint,
        _request_id: &str,
        _session_id: &str,
    ) {
        if point == self.target_point {
            self.entered.notify_one();
            self.release.notified().await;
        }
    }
}

fn consumed_approval(
    session_id: &str,
    proposal_id: &str,
    field_id: &str,
) -> PriceWriteConsumedApproval {
    let plan = PriceWritePlan {
        session_id: session_id.into(),
        session_generation: 1,
        policy_version: 1,
        correction_turn: 2,
        session_expires_at_ms: 100_000,
        source: PriceWriteSourceBinding {
            attempt_id: "att-1".into(),
            source_id: "src-1".into(),
            case_id: "CASE-101".into(),
            request_revision: "v2".into(),
            quote_revision: "v3".into(),
            request_sha256: "a".repeat(64),
            quote_sha256: "b".repeat(64),
            source_expires_at_ms: 90_000,
        },
        target: PriceWriteTargetBinding {
            window_id: "win-mock-erp".into(),
            document_id: "mock-erp://monthly-prices".into(),
            table_id: "monthly-prices@3".into(),
            row_id: "B-208@7".into(),
            field_id: field_id.into(),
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
    };
    PriceWriteConsumedApproval {
        proposal_id: proposal_id.into(),
        ticket_id: format!("tkt-{proposal_id}"),
        plan,
        consumed_at_ms: 5_000,
    }
}

async fn wait_notify(n: &Notify) {
    tokio::time::timeout(std::time::Duration::from_millis(500), n.notified())
        .await
        .expect("execution did not reach expected breakpoint");
}

#[tokio::test]
async fn cancel_before_commit_performs_zero_writes_and_cancel_after_commit_caps_overlapping_writes_at_one(
) {
    // 1. Escape / Stop arriving right BEFORE surface commit -> 0 writes, cell stays empty.
    let clock = FakeClock::new(10_000);
    let approval_pre = consumed_approval("sess-pre", "prop-pre-1", "B-208@7/2026-12.confirmed");
    let gate_pre = MutableGateProvider::for_plan(&approval_pre.plan);
    let (surf_pre, grant_pre) = MockErpTrialSurface::launch_approved_trial_instance(
        "win-mock-erp",
        "mock-erp://monthly-prices",
    );
    let journal_pre = Arc::new(InMemoryUnverifiedWriteJournal::default());
    let pre_entered = Arc::new(Notify::new());
    let pre_release = Arc::new(Notify::new());
    let coord_pre = Arc::new(ConditionalPriceWriteCoordinator::with_breakpoint_hook(
        clock.clone(),
        gate_pre,
        surf_pre.clone(),
        Some(grant_pre.clone()),
        journal_pre,
        Arc::new(NotifyBreakpointHook {
            target_point: ExecutionBreakpoint::BeforeSurfaceCommit,
            entered: Arc::clone(&pre_entered),
            release: Arc::clone(&pre_release),
        }),
    ));

    let c1 = Arc::clone(&coord_pre);
    let inst_pre = grant_pre.instance_id().to_string();
    let req1 = ConditionalPriceWriteRequest {
        request_id: "req-pre-1".into(),
        surface_instance_id: inst_pre.clone(),
        consumed_approval: approval_pre,
    };
    let h1 = tokio::spawn(async move { c1.execute_conditional_write(req1).await });
    wait_notify(&pre_entered).await;

    assert!(!coord_pre.request_stop("   "));
    assert!(coord_pre.request_stop("sess-pre"));
    assert!(!coord_pre.request_stop("sess-pre"));
    clock.advance(25);
    pre_release.notify_one();

    assert_eq!(
        h1.await.expect("join pre"),
        ConditionalPriceWriteOutcome::CancelledBeforeWrite {
            request_id: "req-pre-1".into(),
            proposal_id: "prop-pre-1".into(),
        }
    );
    assert_eq!(surf_pre.telemetry().write_committed_count, 0);
    assert_eq!(coord_pre.session_committed_writes("sess-pre"), 0);
    assert_eq!(
        surf_pre
            .read_cell("B-208@7", "B-208@7/2026-12.confirmed")
            .unwrap()
            .raw_text,
        ""
    );

    // 2. Escape / Stop arriving right AFTER surface commit + overlapping second request:
    //    first commits once (`requires_reread_confirmation == true`), overlapping request commits 0 (`<= 1` total).
    let approval_post_a =
        consumed_approval("sess-post", "prop-post-a", "B-208@7/2026-12.confirmed");
    let mut approval_post_b =
        consumed_approval("sess-post", "prop-post-b", "B-208@7/2026-11.confirmed");
    approval_post_b.plan.value.month = Month {
        year: 2026,
        month: 11,
    };
    let gate_post = MutableGateProvider::for_plan(&approval_post_a.plan);
    let (surf_post, grant_post) = MockErpTrialSurface::launch_approved_trial_instance(
        "win-mock-erp",
        "mock-erp://monthly-prices",
    );
    surf_post.user_edit_cell("B-208@7", "B-208@7/2026-11.confirmed", "", false);
    let post_entered = Arc::new(Notify::new());
    let post_release = Arc::new(Notify::new());
    let coord_post = Arc::new(ConditionalPriceWriteCoordinator::with_breakpoint_hook(
        FakeClock::new(20_000),
        gate_post,
        surf_post.clone(),
        Some(grant_post.clone()),
        Arc::new(InMemoryUnverifiedWriteJournal::default()),
        Arc::new(NotifyBreakpointHook {
            target_point: ExecutionBreakpoint::AfterSurfaceCommit,
            entered: Arc::clone(&post_entered),
            release: Arc::clone(&post_release),
        }),
    ));

    let inst_post = grant_post.instance_id().to_string();
    let ca = Arc::clone(&coord_post);
    let req_a = ConditionalPriceWriteRequest {
        request_id: "req-post-a".into(),
        surface_instance_id: inst_post.clone(),
        consumed_approval: approval_post_a,
    };
    let task_a = tokio::spawn(async move { ca.execute_conditional_write(req_a).await });
    wait_notify(&post_entered).await;

    // Launch an overlapping second request while request A is paused right after commit,
    // and trigger Escape / Stop before releasing A.
    let cb = Arc::clone(&coord_post);
    let req_b = ConditionalPriceWriteRequest {
        request_id: "req-post-b".into(),
        surface_instance_id: inst_post,
        consumed_approval: approval_post_b,
    };
    let task_b = tokio::spawn(async move { cb.execute_conditional_write(req_b).await });
    tokio::task::yield_now().await;
    assert!(coord_post.request_stop("sess-post"));
    post_release.notify_one();

    assert_eq!(
        task_a.await.expect("join a"),
        ConditionalPriceWriteOutcome::CommittedOnce {
            request_id: "req-post-a".into(),
            proposal_id: "prop-post-a".into(),
            new_target_version: 8,
            requires_reread_confirmation: true,
        }
    );
    assert_eq!(
        task_b.await.expect("join b"),
        ConditionalPriceWriteOutcome::CancelledBeforeWrite {
            request_id: "req-post-b".into(),
            proposal_id: "prop-post-b".into(),
        }
    );
    assert_eq!(surf_post.telemetry().write_committed_count, 1);
    assert_eq!(coord_post.session_committed_writes("sess-post"), 1);
}

#[tokio::test]
async fn lost_response_records_indeterminate_and_restart_performs_zero_auto_writes_or_clears() {
    let clock = FakeClock::new(30_000);
    let approval = consumed_approval("sess-lost", "prop-lost-1", "B-208@7/2026-12.confirmed");
    let gate = MutableGateProvider::for_plan(&approval.plan);
    let (surface, grant) = MockErpTrialSurface::launch_approved_trial_instance(
        "win-mock-erp",
        "mock-erp://monthly-prices",
    );
    let shared_journal = Arc::new(InMemoryUnverifiedWriteJournal::default());

    surface.drop_next_reply_after_commit();
    let coord_v1 = ConditionalPriceWriteCoordinator::new(
        clock.clone(),
        gate.clone(),
        surface.clone(),
        Some(grant.clone()),
        shared_journal.clone(),
    );

    let outcome = coord_v1
        .execute_conditional_write(ConditionalPriceWriteRequest {
            request_id: "req-lost-1".into(),
            surface_instance_id: grant.instance_id().to_string(),
            consumed_approval: approval.clone(),
        })
        .await;
    assert_eq!(
        outcome,
        ConditionalPriceWriteOutcome::IndeterminateNeedsVerification {
            request_id: "req-lost-1".into(),
            proposal_id: "prop-lost-1".into(),
        }
    );
    // Mutation landed once on the surface before reply dropped, and no auto-retry or clear happened.
    assert_eq!(surface.telemetry().write_committed_count, 1);
    assert_eq!(
        surface
            .read_cell("B-208@7", "B-208@7/2026-12.confirmed")
            .unwrap()
            .raw_text,
        "14800"
    );
    assert_eq!(coord_v1.unverified_writes().len(), 1);

    // Simulate application restart using the persisted journal:
    // 0 automatic writes, 0 automatic clears, unverified state remains visible to the user,
    // and both duplicate request ID replay and new writes to the unverified cell are blocked.
    clock.advance(5_000);
    let coord_after_restart = ConditionalPriceWriteCoordinator::new(
        clock.clone(),
        gate,
        surface.clone(),
        Some(grant.clone()),
        shared_journal,
    );
    assert_eq!(surface.telemetry().write_committed_count, 1);
    assert_eq!(
        surface
            .read_cell("B-208@7", "B-208@7/2026-12.confirmed")
            .unwrap()
            .raw_text,
        "14800"
    );
    let restored = coord_after_restart.unverified_writes();
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].request_id, "req-lost-1");
    assert_eq!(restored[0].field_id, "B-208@7/2026-12.confirmed");

    // Reusing the same request_id after restart -> DuplicateRequestId, 0 additional writes.
    assert_eq!(
        coord_after_restart
            .execute_conditional_write(ConditionalPriceWriteRequest {
                request_id: "req-lost-1".into(),
                surface_instance_id: grant.instance_id().to_string(),
                consumed_approval: approval,
            })
            .await,
        ConditionalPriceWriteOutcome::RejectedZeroWrites {
            request_id: "req-lost-1".into(),
            reason: ConditionalPriceWriteReject::DuplicateRequestId,
        }
    );

    // Attempting a fresh request against the same unverified cell before MK-LIVE-02.3 re-read -> blocked!
    let next_approval = consumed_approval("sess-lost", "prop-lost-2", "B-208@7/2026-12.confirmed");
    assert_eq!(
        coord_after_restart
            .execute_conditional_write(ConditionalPriceWriteRequest {
                request_id: "req-lost-2".into(),
                surface_instance_id: grant.instance_id().to_string(),
                consumed_approval: next_approval,
            })
            .await,
        ConditionalPriceWriteOutcome::RejectedZeroWrites {
            request_id: "req-lost-2".into(),
            reason: ConditionalPriceWriteReject::PendingUnverifiedOutcomeExists,
        }
    );

    // Distinct table_id, distinct row_id, or distinct field_id is NOT falsely classified as the
    // unverified cell (`table_id && row_id && field_id` conjunction specificity).
    let mut diff_table =
        consumed_approval("sess-lost", "prop-diff-tbl", "B-208@7/2026-12.confirmed");
    diff_table.plan.target.table_id = "other-table@3".into();
    let mut diff_row = consumed_approval("sess-lost", "prop-diff-row", "B-208@7/2026-12.confirmed");
    diff_row.plan.target.row_id = "B-280@7".into();
    let mut diff_field =
        consumed_approval("sess-lost", "prop-diff-fld", "B-208@7/2026-11.confirmed");
    diff_field.plan.value.month = Month {
        year: 2026,
        month: 11,
    };
    for (rid, appr) in [
        ("req-diff-tbl", diff_table),
        ("req-diff-row", diff_row),
        ("req-diff-fld", diff_field),
    ] {
        let out = coord_after_restart
            .execute_conditional_write(ConditionalPriceWriteRequest {
                request_id: rid.into(),
                surface_instance_id: grant.instance_id().to_string(),
                consumed_approval: appr,
            })
            .await;
        assert_ne!(
            out,
            ConditionalPriceWriteOutcome::RejectedZeroWrites {
                request_id: rid.into(),
                reason: ConditionalPriceWriteReject::PendingUnverifiedOutcomeExists,
            }
        );
    }
    assert_eq!(surface.telemetry().write_committed_count, 1);
}

#[tokio::test]
async fn duplicate_ids_untrusted_fallback_runtime_gates_and_audit_redaction_are_enforced() {
    let clock = FakeClock::new(15_000);
    let approval = consumed_approval("sess-1", "prop-1", "B-208@7/2026-12.confirmed");
    let gate = MutableGateProvider::for_plan(&approval.plan);
    let (surface, grant) = MockErpTrialSurface::launch_approved_trial_instance(
        "win-mock-erp",
        "mock-erp://monthly-prices",
    );

    // 1. Coordinator without trusted instance grant falls back to guidance with 0 writes.
    let untrusted_coord = ConditionalPriceWriteCoordinator::new(
        clock.clone(),
        gate.clone(),
        surface.clone(),
        None,
        Arc::new(InMemoryUnverifiedWriteJournal::default()),
    );
    assert_eq!(
        untrusted_coord
            .execute_conditional_write(ConditionalPriceWriteRequest {
                request_id: "req-no-grant".into(),
                surface_instance_id: grant.instance_id().to_string(),
                consumed_approval: approval.clone(),
            })
            .await,
        ConditionalPriceWriteOutcome::FallbackToGuidance {
            request_id: "req-no-grant".into(),
            reason: UnsupportedSurfaceReason::UntrustedSurfaceInstance,
        }
    );
    assert_eq!(surface.telemetry().write_committed_count, 0);

    // 2. Trial feature disabled falls back to guidance; consent withdrawal rejects with 0 writes.
    let coord = ConditionalPriceWriteCoordinator::new(
        clock.clone(),
        gate.clone(),
        surface.clone(),
        Some(grant.clone()),
        Arc::new(InMemoryUnverifiedWriteJournal::default()),
    );
    gate.snapshot.lock().unwrap().trial_mode_enabled = false;
    assert_eq!(
        coord
            .execute_conditional_write(ConditionalPriceWriteRequest {
                request_id: "req-trial-off".into(),
                surface_instance_id: grant.instance_id().to_string(),
                consumed_approval: consumed_approval(
                    "sess-1",
                    "prop-trial-off",
                    "B-208@7/2026-12.confirmed"
                ),
            })
            .await,
        ConditionalPriceWriteOutcome::FallbackToGuidance {
            request_id: "req-trial-off".into(),
            reason: UnsupportedSurfaceReason::TrialFeatureDisabled,
        }
    );
    gate.snapshot.lock().unwrap().trial_mode_enabled = true;
    gate.snapshot.lock().unwrap().consent_granted = false;
    assert_eq!(
        coord
            .execute_conditional_write(ConditionalPriceWriteRequest {
                request_id: "req-no-consent".into(),
                surface_instance_id: grant.instance_id().to_string(),
                consumed_approval: consumed_approval(
                    "sess-1",
                    "prop-no-consent",
                    "B-208@7/2026-12.confirmed"
                ),
            })
            .await,
        ConditionalPriceWriteOutcome::RejectedZeroWrites {
            request_id: "req-no-consent".into(),
            reason: ConditionalPriceWriteReject::ConsentNotGranted,
        }
    );
    gate.snapshot.lock().unwrap().consent_granted = true;

    // 3. Wrong surface instance ID falls back to guidance; blank request_id rejects.
    assert_eq!(
        coord
            .execute_conditional_write(ConditionalPriceWriteRequest {
                request_id: "   ".into(),
                surface_instance_id: grant.instance_id().to_string(),
                consumed_approval: approval.clone(),
            })
            .await,
        ConditionalPriceWriteOutcome::RejectedZeroWrites {
            request_id: "   ".into(),
            reason: ConditionalPriceWriteReject::DuplicateRequestId,
        }
    );
    assert_eq!(
        coord
            .execute_conditional_write(ConditionalPriceWriteRequest {
                request_id: "req-wrong-inst".into(),
                surface_instance_id: "other-instance".into(),
                consumed_approval: consumed_approval(
                    "sess-1",
                    "prop-wrong-inst",
                    "B-208@7/2026-12.confirmed"
                ),
            })
            .await,
        ConditionalPriceWriteOutcome::FallbackToGuidance {
            request_id: "req-wrong-inst".into(),
            reason: UnsupportedSurfaceReason::InstanceIdMismatch,
        }
    );
    assert_eq!(surface.telemetry().write_committed_count, 0);

    // 4. Clean single commit succeeds once; replaying the same proposal_id with a new request_id
    //    is rejected as AlreadyConsumed with 0 extra writes.
    assert_eq!(
        coord
            .execute_conditional_write(ConditionalPriceWriteRequest {
                request_id: "req-good-1".into(),
                surface_instance_id: grant.instance_id().to_string(),
                consumed_approval: approval.clone(),
            })
            .await,
        ConditionalPriceWriteOutcome::CommittedOnce {
            request_id: "req-good-1".into(),
            proposal_id: "prop-1".into(),
            new_target_version: 8,
            requires_reread_confirmation: false,
        }
    );
    assert_eq!(
        coord
            .execute_conditional_write(ConditionalPriceWriteRequest {
                request_id: "req-replay-prop".into(),
                surface_instance_id: grant.instance_id().to_string(),
                consumed_approval: approval.clone(),
            })
            .await,
        ConditionalPriceWriteOutcome::RejectedZeroWrites {
            request_id: "req-replay-prop".into(),
            reason: ConditionalPriceWriteReject::ApprovalRejected(
                PriceWriteRejectReason::AlreadyConsumed
            ),
        }
    );
    assert_eq!(surface.telemetry().write_committed_count, 1);

    // 5. Audit stream records events and leaks zero prices, item codes, URLs, or hashes.
    let events = coord.audit_events();
    assert!(events
        .iter()
        .any(|e| e.event_type == "conditional_price_write.committed_once"));
    let blob = serde_json::to_string(&events).expect("serialize events");
    for forbidden in [
        "14800",
        "B-208",
        "mock-erp://monthly-prices",
        &approval.plan.source.request_sha256,
        &approval.plan.source.quote_sha256,
    ] {
        assert!(
            !blob.contains(forbidden),
            "audit events leaked `{forbidden}`: {blob}"
        );
    }
}
