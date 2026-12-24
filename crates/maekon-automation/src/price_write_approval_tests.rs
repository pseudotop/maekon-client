use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use chrono::Utc;
use serde_json::json;
use tokio::sync::{Barrier, Notify};

use super::*;
use maekon_core::models::gui::price_cell::Month;
use maekon_core::models::gui::{
    GuiExecutionTicket, PriceUnit, PriceWriteSourceBinding, PriceWriteTargetBinding,
    PriceWriteValueSpec, GUI_TICKET_SCHEMA_VERSION,
};

fn make_plan(session_id: &str, turn: u64) -> PriceWritePlan {
    PriceWritePlan {
        session_id: session_id.into(),
        session_generation: 1,
        policy_version: 1,
        correction_turn: turn,
        session_expires_at_ms: 120_000,
        source: PriceWriteSourceBinding {
            attempt_id: "att-1".into(),
            source_id: "src-1".into(),
            case_id: "CASE-101".into(),
            request_revision: "v3".into(),
            quote_revision: "v3".into(),
            request_sha256: "1".repeat(64),
            quote_sha256: "2".repeat(64),
            source_expires_at_ms: 110_000,
        },
        target: PriceWriteTargetBinding {
            window_id: "win-erp".into(),
            document_id: "erp://doc/secret-session".into(),
            table_id: "tbl-1".into(),
            row_id: "row-b208".into(),
            field_id: "cell-dec-price".into(),
            column_heading: "확정 단가".into(),
            target_version: 5,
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

struct StaticVerifier {
    obs: Mutex<Result<(LivePriceWriteObservation, i64), PriceWriteRejectReason>>,
    calls: AtomicUsize,
}

impl StaticVerifier {
    fn ok(plan: &PriceWritePlan, at_ms: i64) -> Self {
        Self {
            obs: Mutex::new(Ok((LivePriceWriteObservation::matching(plan), at_ms))),
            calls: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl ExternalTargetVerifier for StaticVerifier {
    async fn verify_external_target(
        &self,
        _session_id: &str,
        _proposal_id: &str,
    ) -> Result<(LivePriceWriteObservation, i64), PriceWriteRejectReason> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.obs.lock().unwrap().clone()
    }
}

struct BarrierVerifier {
    entered: Arc<Notify>,
    release: Arc<Notify>,
    reply: (LivePriceWriteObservation, i64),
}

#[async_trait]
impl ExternalTargetVerifier for BarrierVerifier {
    async fn verify_external_target(
        &self,
        _session_id: &str,
        _proposal_id: &str,
    ) -> Result<(LivePriceWriteObservation, i64), PriceWriteRejectReason> {
        self.entered.notify_one();
        self.release.notified().await;
        Ok(self.reply.clone())
    }
}

async fn wait_entered(notify: &Notify) {
    tokio::time::timeout(std::time::Duration::from_millis(500), notify.notified())
        .await
        .expect("approve exited before reaching external target verifier");
}

fn propose_ok(
    svc: &PriceWriteApprovalService,
    session_id: &str,
    token: &str,
    plan: PriceWritePlan,
    now_ms: i64,
) -> PriceWriteProposalView {
    svc.propose(
        session_id,
        token,
        PriceWriteTriggerOrigin::ExplicitUserAction,
        plan,
        now_ms,
        None,
    )
    .expect("explicit propose succeeds")
}

async fn approve_ok(
    svc: &PriceWriteApprovalService,
    session_id: &str,
    token: &str,
    proposal_id: &str,
    verifier: &dyn ExternalTargetVerifier,
    now_ms: i64,
    ttl_ms: Option<u64>,
) -> PriceWriteApprovalTicket {
    svc.approve(
        session_id,
        token,
        proposal_id,
        PriceWriteTriggerOrigin::ExplicitUserAction,
        verifier,
        now_ms,
        ttl_ms,
    )
    .await
    .expect("explicit approve succeeds")
}

#[tokio::test]
async fn non_explicit_triggers_escape_deny_reselect_and_30s_timeout_issue_zero_tickets() {
    let svc = PriceWriteApprovalService::with_secret(b"test-hmac-secret-key-14443".to_vec());
    let token = svc.bind_session("sess-1", 1, 1, 1, 1_000);
    let plan = make_plan("sess-1", 1);
    let verifier = StaticVerifier::ok(&plan, 2_000);

    // 1. Guidance, candidate highlight, spoken "yes" voice utterance, and generic automation
    //    command modal triggers cannot propose or approve.
    for non_explicit in [
        PriceWriteTriggerOrigin::GuidanceDisplay,
        PriceWriteTriggerOrigin::CandidateHighlight,
        PriceWriteTriggerOrigin::VoiceUtterance,
        PriceWriteTriggerOrigin::AutomationCommandModal,
    ] {
        assert_eq!(
            svc.propose("sess-1", &token, non_explicit, plan.clone(), 1_500, None),
            Err(PriceWriteRejectReason::NonExplicitTrigger)
        );
    }

    let view = propose_ok(&svc, "sess-1", &token, plan.clone(), 1_500);
    assert_eq!(view.state, PriceWriteProposalState::Proposed);
    assert_eq!(view.ui_expires_at_ms, 31_500);

    for non_explicit in [
        PriceWriteTriggerOrigin::GuidanceDisplay,
        PriceWriteTriggerOrigin::CandidateHighlight,
        PriceWriteTriggerOrigin::VoiceUtterance,
        PriceWriteTriggerOrigin::AutomationCommandModal,
    ] {
        assert_eq!(
            svc.approve(
                "sess-1",
                &token,
                &view.proposal_id,
                non_explicit,
                &verifier,
                2_000,
                None,
            )
            .await,
            Err(PriceWriteRejectReason::NonExplicitTrigger)
        );
    }
    assert_eq!(verifier.calls.load(Ordering::SeqCst), 0);

    // 2. Escape / window close -> explicit Deny revokes proposal with 0 tickets.
    assert_eq!(
        svc.deny_or_reselect("sess-1", &token, &view.proposal_id, false, 2_100),
        Ok(PriceWriteProposalState::Revoked)
    );
    assert_eq!(
        svc.approve(
            "sess-1",
            &token,
            &view.proposal_id,
            PriceWriteTriggerOrigin::ExplicitUserAction,
            &verifier,
            2_200,
            None,
        )
        .await,
        Err(PriceWriteRejectReason::ProposalRevoked)
    );

    // 3. Reselect revokes current proposal cleanly.
    let view2 = propose_ok(&svc, "sess-1", &token, plan.clone(), 3_000);
    assert_eq!(
        svc.deny_or_reselect("sess-1", &token, &view2.proposal_id, true, 3_100),
        Ok(PriceWriteProposalState::Revoked)
    );
    assert_eq!(
        svc.deny_or_reselect("sess-1", &token, &view2.proposal_id, false, 3_200),
        Err(PriceWriteRejectReason::InvalidStateTransition)
    );

    // 4. 30-second UI non-response expires proposal without issuing a ticket.
    let view3 = propose_ok(&svc, "sess-1", &token, plan.clone(), 5_000);
    assert_eq!(svc.expire_due("sess-1", 34_999), 0);
    assert_eq!(svc.expire_due("sess-1", 35_000), 1);
    assert_eq!(
        svc.proposal_state(&view3.proposal_id),
        Some(PriceWriteProposalState::Expired)
    );
    assert_eq!(
        svc.approve(
            "sess-1",
            &token,
            &view3.proposal_id,
            PriceWriteTriggerOrigin::ExplicitUserAction,
            &verifier,
            35_001,
            None,
        )
        .await,
        Err(PriceWriteRejectReason::UiConfirmationExpired)
    );
    assert_eq!(svc.trial_consumed_count(), 0);
    assert_eq!(svc.real_input_dispatched_count(), 0);
}

#[tokio::test]
async fn concurrent_double_consume_allows_at_most_one_and_planted_unlocked_variant_fails() {
    let svc = Arc::new(PriceWriteApprovalService::with_secret(
        b"test-hmac-secret-key-14443".to_vec(),
    ));
    let token = svc.bind_session("sess-race", 1, 1, 1, 1_000);
    let plan = make_plan("sess-race", 1);
    let verifier = StaticVerifier::ok(&plan, 2_000);

    let view = propose_ok(&svc, "sess-race", &token, plan.clone(), 1_500);
    let ticket = approve_ok(
        &svc,
        "sess-race",
        &token,
        &view.proposal_id,
        &verifier,
        2_000,
        None,
    )
    .await;
    assert_eq!(verifier.calls.load(Ordering::SeqCst), 1);

    // Deterministic barrier aligns two concurrent consume_ticket callers at the exact boundary.
    let barrier = Arc::new(Barrier::new(2));
    let obs = LivePriceWriteObservation::matching(&plan);

    let (svc_a, tok_a, tkt_a, obs_a, bar_a) = (
        Arc::clone(&svc),
        token.clone(),
        ticket.clone(),
        obs.clone(),
        Arc::clone(&barrier),
    );
    let (svc_b, tok_b, tkt_b, obs_b, bar_b) = (
        Arc::clone(&svc),
        token.clone(),
        ticket.clone(),
        obs.clone(),
        Arc::clone(&barrier),
    );

    let a = tokio::spawn(async move {
        bar_a.wait().await;
        svc_a
            .consume_ticket("sess-race", &tok_a, &tkt_a, &obs_a, 3_000)
            .await
    });
    let b = tokio::spawn(async move {
        bar_b.wait().await;
        svc_b
            .consume_ticket("sess-race", &tok_b, &tkt_b, &obs_b, 3_000)
            .await
    });

    let res_a = a.await.expect("task a");
    let res_b = b.await.expect("task b");
    let successes = [&res_a, &res_b]
        .into_iter()
        .filter_map(|r| r.as_ref().ok())
        .count();
    assert_eq!(
        successes, 1,
        "exactly one concurrent caller may consume a one-time ticket"
    );
    let rejection = match (&res_a, &res_b) {
        (Ok(_), Err(reason)) | (Err(reason), Ok(_)) => *reason,
        other => panic!("expected one Ok and one Err, got {other:?}"),
    };
    assert!(matches!(
        rejection,
        PriceWriteRejectReason::NonceReplayed | PriceWriteRejectReason::AlreadyConsumed
    ));
    assert_eq!(svc.trial_consumed_count(), 1);
    assert_eq!(svc.real_input_dispatched_count(), 0);

    // Replaying or re-submitting after consumption never succeeds.
    assert_eq!(
        svc.consume_ticket("sess-race", &token, &ticket, &obs, 3_100)
            .await,
        Err(PriceWriteRejectReason::NonceReplayed)
    );
    assert_eq!(svc.trial_consumed_count(), 1);

    // Positive planted-mutation control: removing the atomic consume lock allows both
    // synchronized callers to observe `Approved` and double-consume (count == 2 != 1).
    let broken = Arc::new(PriceWriteApprovalService::with_secret(
        b"test-hmac-secret-key-14443".to_vec(),
    ));
    broken
        .omit_atomic_consume_lock_for_test
        .store(true, Ordering::SeqCst);
    let race_gate = Arc::new(Barrier::new(2));
    *broken.unlocked_consume_barrier_for_test.lock().unwrap() = Some(Arc::clone(&race_gate));
    let b_tok = broken.bind_session("sess-broken", 1, 1, 1, 1_000);
    let b_plan = make_plan("sess-broken", 1);
    let b_ver = StaticVerifier::ok(&b_plan, 2_000);
    let b_view = propose_ok(&broken, "sess-broken", &b_tok, b_plan.clone(), 1_500);
    let b_tkt = approve_ok(
        &broken,
        "sess-broken",
        &b_tok,
        &b_view.proposal_id,
        &b_ver,
        2_000,
        None,
    )
    .await;
    let b_obs = LivePriceWriteObservation::matching(&b_plan);
    let (br1, bt1, bk1, bo1) = (
        Arc::clone(&broken),
        b_tok.clone(),
        b_tkt.clone(),
        b_obs.clone(),
    );
    let (br2, bt2, bk2, bo2) = (Arc::clone(&broken), b_tok, b_tkt, b_obs);
    let (r1, r2) = tokio::join!(
        tokio::spawn(async move {
            br1.consume_ticket("sess-broken", &bt1, &bk1, &bo1, 3_000)
                .await
        }),
        tokio::spawn(async move {
            br2.consume_ticket("sess-broken", &bt2, &bk2, &bo2, 3_000)
                .await
        }),
    );
    assert_eq!(
        r1.expect("r1").expect("first consume").proposal_id,
        b_view.proposal_id
    );
    assert_eq!(
        r2.expect("r2").expect("second consume").proposal_id,
        b_view.proposal_id
    );
    assert_eq!(broken.trial_consumed_count(), 2);
}

#[tokio::test]
async fn correction_cancel_or_revocation_during_external_verification_blocks_late_approval() {
    // 1. Correction turn arriving while external target verification is parked on a Notify
    //    must block ticket issuance even when the external target check later returns Ok.
    let svc = Arc::new(PriceWriteApprovalService::with_secret(
        b"test-hmac-secret-key-14443".to_vec(),
    ));
    let token = svc.bind_session("sess-verify", 1, 1, 1, 1_000);
    let plan = make_plan("sess-verify", 1);
    let view = propose_ok(&svc, "sess-verify", &token, plan.clone(), 1_500);

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let verifier = Arc::new(BarrierVerifier {
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
        reply: (LivePriceWriteObservation::matching(&plan), 2_500),
    });

    let svc_task = Arc::clone(&svc);
    let tok_task = token.clone();
    let pid_task = view.proposal_id.clone();
    let ver_task = Arc::clone(&verifier);
    let inflight = tokio::spawn(async move {
        svc_task
            .approve(
                "sess-verify",
                &tok_task,
                &pid_task,
                PriceWriteTriggerOrigin::ExplicitUserAction,
                ver_task.as_ref(),
                2_000,
                None,
            )
            .await
    });

    wait_entered(&entered).await;

    // Duplicate concurrent approve while in flight is rejected with ApprovalInProgress.
    let static_ver = StaticVerifier::ok(&plan, 2_100);
    assert_eq!(
        svc.approve(
            "sess-verify",
            &token,
            &view.proposal_id,
            PriceWriteTriggerOrigin::ExplicitUserAction,
            &static_ver,
            2_100,
            None,
        )
        .await,
        Err(PriceWriteRejectReason::ApprovalInProgress)
    );

    // User speaks/types a correction while verification is parked -> turn advances 1 -> 2.
    assert_eq!(svc.advance_correction_turn("sess-verify", 2_200), Some(2));
    release.notify_one();

    assert_eq!(
        inflight.await.expect("inflight approve"),
        Err(PriceWriteRejectReason::CorrectionTurnSuperseded)
    );
    assert_eq!(
        svc.proposal_state(&view.proposal_id),
        Some(PriceWriteProposalState::Revoked)
    );

    // 2. Cancel / file-change revocation arriving during verification also blocks late success.
    let plan_t2 = make_plan("sess-verify", 2);
    let view_t2 = propose_ok(&svc, "sess-verify", &token, plan_t2.clone(), 3_000);
    let entered2 = Arc::new(Notify::new());
    let release2 = Arc::new(Notify::new());
    let verifier2 = Arc::new(BarrierVerifier {
        entered: Arc::clone(&entered2),
        release: Arc::clone(&release2),
        reply: (LivePriceWriteObservation::matching(&plan_t2), 3_500),
    });
    let svc_t2 = Arc::clone(&svc);
    let tok_t2 = token.clone();
    let pid_t2 = view_t2.proposal_id.clone();
    let ver_t2 = Arc::clone(&verifier2);
    let inflight2 = tokio::spawn(async move {
        svc_t2
            .approve(
                "sess-verify",
                &tok_t2,
                &pid_t2,
                PriceWriteTriggerOrigin::ExplicitUserAction,
                ver_t2.as_ref(),
                3_100,
                None,
            )
            .await
    });
    wait_entered(&entered2).await;
    assert_eq!(
        svc.invalidate_session(
            "sess-verify",
            PriceWriteRejectReason::SourceHashChanged,
            false,
            3_200
        ),
        1
    );
    release2.notify_one();
    assert_eq!(
        inflight2.await.expect("inflight2"),
        Err(PriceWriteRejectReason::ProposalRevoked)
    );

    // 3. Positive planted-mutation control: omitting the post-verify turn/revocation recheck
    //    wrongly resurrects an already-superseded proposal into an Approved ticket.
    let broken = Arc::new(PriceWriteApprovalService::with_secret(
        b"test-hmac-secret-key-14443".to_vec(),
    ));
    broken
        .omit_post_verify_recheck_for_test
        .store(true, Ordering::SeqCst);
    let b_tok = broken.bind_session("sess-b", 1, 1, 1, 1_000);
    let b_plan = make_plan("sess-b", 1);
    let b_view = propose_ok(&broken, "sess-b", &b_tok, b_plan.clone(), 1_500);
    let b_ent = Arc::new(Notify::new());
    let b_rel = Arc::new(Notify::new());
    let b_ver = Arc::new(BarrierVerifier {
        entered: Arc::clone(&b_ent),
        release: Arc::clone(&b_rel),
        reply: (LivePriceWriteObservation::matching(&b_plan), 2_500),
    });
    let br_task = Arc::clone(&broken);
    let bt_task = b_tok.clone();
    let bp_task = b_view.proposal_id.clone();
    let bv_task = Arc::clone(&b_ver);
    let b_inflight = tokio::spawn(async move {
        br_task
            .approve(
                "sess-b",
                &bt_task,
                &bp_task,
                PriceWriteTriggerOrigin::ExplicitUserAction,
                bv_task.as_ref(),
                2_000,
                None,
            )
            .await
    });
    wait_entered(&b_ent).await;
    assert_eq!(broken.advance_correction_turn("sess-b", 2_200), Some(2));
    b_rel.notify_one();
    let leaked = b_inflight
        .await
        .expect("broken inflight")
        .expect("planted mutation without post-verify recheck leaks an approved ticket");
    assert_eq!(leaked.proposal_id, b_view.proposal_id);
}

#[tokio::test]
async fn single_field_drift_cross_session_legacy_tickets_expiry_and_audit_redaction_hold() {
    let no_secret = PriceWriteApprovalService::without_secret();
    let ns_tok = no_secret.bind_session("sess-ns", 1, 1, 1, 1_000);
    assert_eq!(
        no_secret.propose(
            "sess-ns",
            &ns_tok,
            PriceWriteTriggerOrigin::ExplicitUserAction,
            make_plan("sess-ns", 1),
            1_500,
            None,
        ),
        Err(PriceWriteRejectReason::SecretUnavailable)
    );

    // Made per run: a literal key passed to `sign_payload` below reads to CodeQL
    // as a hard-coded credential (#8685).
    let secret = uuid::Uuid::new_v4().as_bytes().to_vec();
    let svc = PriceWriteApprovalService::with_secret(secret.clone());
    let tok1 = svc.bind_session("sess-1", 1, 1, 1, 1_000);
    let tok2 = svc.bind_session("sess-2", 1, 1, 1, 1_000);
    let plan = make_plan("sess-1", 1);
    let verifier = StaticVerifier::ok(&plan, 2_000);

    // Invalid capability tokens fail closed.
    assert_eq!(
        svc.propose(
            "sess-1",
            " ",
            PriceWriteTriggerOrigin::ExplicitUserAction,
            plan.clone(),
            1_500,
            None,
        ),
        Err(PriceWriteRejectReason::UnauthorizedCapability)
    );
    assert_eq!(
        svc.propose(
            "sess-1",
            &tok2,
            PriceWriteTriggerOrigin::ExplicitUserAction,
            plan.clone(),
            1_500,
            None,
        ),
        Err(PriceWriteRejectReason::UnauthorizedCapability)
    );

    assert_eq!(decode_hex(""), None);
    assert_eq!(decode_hex("abc"), None);
    assert_eq!(decode_hex("한a"), None);
    assert_eq!(decode_hex("zz"), None);
    assert_eq!(decode_hex("0a1f"), Some(vec![0x0a, 0x1f]));

    let mut wrong_id = plan.clone();
    wrong_id.session_id = "sess-2".into();
    let mut wrong_gen = plan.clone();
    wrong_gen.session_generation = 2;
    let mut wrong_pol = plan.clone();
    wrong_pol.policy_version = 2;
    for mismatched in [wrong_id, wrong_gen, wrong_pol] {
        assert_eq!(
            svc.propose(
                "sess-1",
                &tok1,
                PriceWriteTriggerOrigin::ExplicitUserAction,
                mismatched,
                1_500,
                None,
            ),
            Err(PriceWriteRejectReason::SessionMismatch)
        );
    }

    // Re-binding a session with bumped generation or policy_version causes approve & consume
    // to reject prior proposals/tickets with SessionMismatch specifically.
    for (sess, next_gen, next_pol) in [("sess-gen", 2, 1), ("sess-pol", 1, 2)] {
        let t_init = svc.bind_session(sess, 1, 1, 1, 1_000);
        let p_init = make_plan(sess, 1);
        let v_prop = propose_ok(&svc, sess, &t_init, p_init.clone(), 1_100);
        let t_rebound = svc.bind_session(sess, next_gen, next_pol, 1, 1_200);
        let v_ver = StaticVerifier::ok(&p_init, 1_300);
        assert_eq!(
            svc.approve(
                sess,
                &t_rebound,
                &v_prop.proposal_id,
                PriceWriteTriggerOrigin::ExplicitUserAction,
                &v_ver,
                1_300,
                None,
            )
            .await,
            Err(PriceWriteRejectReason::SessionMismatch)
        );

        let t_c1 = svc.bind_session(sess, 1, 1, 1, 2_000);
        let v_c = propose_ok(&svc, sess, &t_c1, p_init.clone(), 2_100);
        let tkt_c = approve_ok(&svc, sess, &t_c1, &v_c.proposal_id, &v_ver, 2_200, None).await;
        let t_c2 = svc.bind_session(sess, next_gen, next_pol, 1, 2_300);
        let obs_c = LivePriceWriteObservation::matching(&p_init);
        assert_eq!(
            svc.consume_ticket(sess, &t_c2, &tkt_c, &obs_c, 2_400).await,
            Err(PriceWriteRejectReason::SessionMismatch)
        );
    }

    let view = propose_ok(&svc, "sess-1", &tok1, plan.clone(), 1_500);
    let ticket = approve_ok(
        &svc,
        "sess-1",
        &tok1,
        &view.proposal_id,
        &verifier,
        2_000,
        Some(10_000),
    )
    .await;
    assert_eq!(ticket.expires_at_ms, 12_000);

    let base_obs = LivePriceWriteObservation::matching(&plan);

    // Passing valid ticket to another session is rejected without consuming the original ticket.
    let mut obs_sess2 = base_obs.clone();
    obs_sess2.session_id = "sess-2".into();
    assert_eq!(
        svc.consume_ticket("sess-2", &tok2, &ticket, &obs_sess2, 3_000)
            .await,
        Err(PriceWriteRejectReason::SessionMismatch)
    );

    // Single-field mutations on live target/source observation each fail without burning nonce.
    type ObservationMutation = (fn(&mut LivePriceWriteObservation), PriceWriteRejectReason);
    let mutations: &[ObservationMutation] = &[
        (
            |o| o.quote_sha256 = "9".repeat(64),
            PriceWriteRejectReason::SourceHashChanged,
        ),
        (
            |o| o.field_id = "cell-other".into(),
            PriceWriteRejectReason::TargetFieldChanged,
        ),
        (
            |o| o.item_code = "B-999".into(),
            PriceWriteRejectReason::ItemMismatch,
        ),
        (
            |o| {
                o.month = Month {
                    year: 2026,
                    month: 11,
                }
            },
            PriceWriteRejectReason::MonthMismatch,
        ),
        (
            |o| o.unit_price = 15_000,
            PriceWriteRejectReason::PriceAmountMismatch,
        ),
        (
            |o| o.unit = PriceUnit::Box,
            PriceWriteRejectReason::UnitOrCurrencyMismatch,
        ),
        (
            |o| o.target_version = 6,
            PriceWriteRejectReason::TargetVersionChanged,
        ),
        (
            |o| o.cell_is_strictly_empty = false,
            PriceWriteRejectReason::TargetNotEmpty,
        ),
    ];
    for (mutate, expected) in mutations {
        let mut drifted = base_obs.clone();
        mutate(&mut drifted);
        assert_eq!(
            svc.consume_ticket("sess-1", &tok1, &ticket, &drifted, 3_000)
                .await,
            Err(*expected)
        );
    }

    // Tampered signature, legacy GUI V2 ticket JSON, and missing fields all fail closed.
    let mut bad_sig = ticket.clone();
    bad_sig.signature = "00".repeat(32);
    assert_eq!(
        svc.consume_ticket("sess-1", &tok1, &bad_sig, &base_obs, 3_000)
            .await,
        Err(PriceWriteRejectReason::InvalidSignature)
    );
    let mut odd_sig = ticket.clone();
    odd_sig.signature = "abc".into();
    assert_eq!(
        svc.consume_ticket("sess-1", &tok1, &odd_sig, &base_obs, 3_000)
            .await,
        Err(PriceWriteRejectReason::InvalidSignature)
    );

    let legacy = GuiExecutionTicket {
        schema_version: GUI_TICKET_SCHEMA_VERSION.into(),
        ticket_id: "tkt_legacy".into(),
        session_id: "sess-1".into(),
        scene_id: "sc-1".into(),
        element_id: "el-1".into(),
        action_hash: "a".repeat(64),
        focus_hash: "b".repeat(64),
        issued_at: Utc::now(),
        expires_at: Utc::now(),
        nonce: "n1".into(),
        signature: "s1".into(),
    };
    assert_eq!(
        svc.consume_ticket_json(
            "sess-1",
            &tok1,
            &serde_json::to_value(&legacy).unwrap(),
            &base_obs,
            3_000,
        )
        .await,
        Err(PriceWriteRejectReason::UnsupportedSchemaVersion)
    );
    assert_eq!(
        svc.consume_ticket_json(
            "sess-1",
            &tok1,
            &json!({"schema_version": PRICE_WRITE_TICKET_SCHEMA_VERSION}),
            &base_obs,
            3_000,
        )
        .await,
        Err(PriceWriteRejectReason::MalformedPayload)
    );

    // Exact ticket expiry boundary (expires_at_ms == 12_000) rejects at 12_000;
    // fresh ticket succeeds at 11_999.
    assert_eq!(
        svc.consume_ticket("sess-1", &tok1, &ticket, &base_obs, 12_000)
            .await,
        Err(PriceWriteRejectReason::TicketExpired)
    );

    // Mint a second ticket and verify shortest-evidence expiry wins over ticket TTL.
    let mut short_ev_plan = make_plan("sess-1", 1);
    short_ev_plan.source.source_expires_at_ms = 25_000;
    let short_ver = StaticVerifier::ok(&short_ev_plan, 20_000);
    let view_short = propose_ok(&svc, "sess-1", &tok1, short_ev_plan.clone(), 19_000);
    let tkt_short = approve_ok(
        &svc,
        "sess-1",
        &tok1,
        &view_short.proposal_id,
        &short_ver,
        20_000,
        Some(15_000),
    )
    .await;
    assert_eq!(tkt_short.expires_at_ms, 25_000);
    let short_obs = LivePriceWriteObservation::matching(&short_ev_plan);
    let consumed = svc
        .consume_ticket("sess-1", &tok1, &tkt_short, &short_obs, 24_999)
        .await
        .expect("consume 1ms before shortest evidence expiry");
    assert_eq!(consumed.ticket_id, tkt_short.ticket_id);

    // Defense-in-depth PlanTampered checks even if a re-signed ticket alters plan, ticket_id, or expires_at_ms.
    let mut forged_plan = ticket.clone();
    forged_plan.plan.value.unit_price = 14_801;
    let mut forged_id = ticket.clone();
    forged_id.ticket_id = "tkt_forged".into();
    let mut forged_exp = ticket.clone();
    forged_exp.expires_at_ms += 1;
    for mut forged in [forged_plan, forged_id, forged_exp] {
        forged.signature = sign_payload(&secret, &forged.canonical_signing_payload())
            .expect("re-sign forged ticket");
        assert_eq!(
            svc.consume_ticket("sess-1", &tok1, &forged, &base_obs, 3_000)
                .await,
            Err(PriceWriteRejectReason::PlanTampered)
        );
    }

    // Approved ticket background expiration (`expire_due`) distinguishes TicketExpired vs EvidenceExpired.
    let exp_tok = svc.bind_session("sess-exp", 1, 1, 1, 1_000);
    let exp_plan = make_plan("sess-exp", 1);
    let exp_ver = StaticVerifier::ok(&exp_plan, 2_000);
    let exp_view = propose_ok(&svc, "sess-exp", &exp_tok, exp_plan.clone(), 1_500);
    let _ = approve_ok(
        &svc,
        "sess-exp",
        &exp_tok,
        &exp_view.proposal_id,
        &exp_ver,
        2_000,
        Some(5_000),
    )
    .await;
    assert_eq!(svc.expire_due("sess-exp", 6_999), 0);
    assert_eq!(svc.expire_due("sess-exp", 7_000), 1);
    assert_eq!(
        svc.audit_events().last().and_then(|e| e.reason),
        Some(PriceWriteRejectReason::TicketExpired)
    );

    let mut ev_plan = make_plan("sess-exp", 1);
    ev_plan.source.source_expires_at_ms = 20_000;
    let ev_ver = StaticVerifier::ok(&ev_plan, 10_000);
    let ev_view = propose_ok(&svc, "sess-exp", &exp_tok, ev_plan, 9_500);
    let _ = approve_ok(
        &svc,
        "sess-exp",
        &exp_tok,
        &ev_view.proposal_id,
        &ev_ver,
        10_000,
        Some(15_000),
    )
    .await;
    assert_eq!(svc.expire_due("sess-exp", 19_999), 0);
    assert_eq!(svc.expire_due("sess-exp", 20_000), 1);
    assert_eq!(
        svc.audit_events().last().and_then(|e| e.reason),
        Some(PriceWriteRejectReason::EvidenceExpired)
    );

    // Audit event stream must record lifecycle transitions and contain zero raw secrets/prices/hashes.
    let events = svc.audit_events();
    assert!(events
        .iter()
        .any(|e| e.event_type == "price_write.consumed"));
    let events_json = serde_json::to_string(&events).expect("serialize audit events");
    for forbidden in [
        "14800",
        "B-208",
        "erp://doc/secret-session",
        &tok1,
        &tok2,
        &ticket.signature,
        &ticket.nonce,
        &plan.source.request_sha256,
        &plan.source.quote_sha256,
    ] {
        assert!(
            !events_json.contains(forbidden),
            "audit events leaked `{forbidden}`: {events_json}"
        );
    }
}
