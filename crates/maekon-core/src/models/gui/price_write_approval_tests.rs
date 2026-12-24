use chrono::Utc;
use serde_json::json;

use super::*;
use crate::models::gui::{GuiExecutionTicket, GUI_TICKET_SCHEMA_VERSION};

fn sample_plan() -> PriceWritePlan {
    PriceWritePlan {
        session_id: "live-session-1".into(),
        session_generation: 2,
        policy_version: 1,
        correction_turn: 3,
        session_expires_at_ms: 100_000,
        source: PriceWriteSourceBinding {
            attempt_id: "attempt-1".into(),
            source_id: "source-1".into(),
            case_id: "CASE-2026-12".into(),
            request_revision: "v2".into(),
            quote_revision: "v3".into(),
            request_sha256: "a".repeat(64),
            quote_sha256: "b".repeat(64),
            source_expires_at_ms: 90_000,
        },
        target: PriceWriteTargetBinding {
            window_id: "win-erp-1".into(),
            document_id: "doc-secret-url-token".into(),
            table_id: "tbl-quote".into(),
            row_id: "row-b208".into(),
            field_id: "col-dec-price".into(),
            column_heading: "확정 단가".into(),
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

#[test]
fn unit_conversion_and_plan_validation_enforce_every_field_boundary() {
    assert_eq!(PriceUnit::from(QuantityUnit::Each).as_code(), "EA");
    assert_eq!(PriceUnit::from(QuantityUnit::Box).as_code(), "BOX");
    assert_eq!(QuantityUnit::from(PriceUnit::Each), QuantityUnit::Each);
    assert_eq!(QuantityUnit::from(PriceUnit::Box), QuantityUnit::Box);

    let base = sample_plan();
    assert_eq!(base.validate(), Ok(()));

    let mut invalid_cases: Vec<PriceWritePlan> = Vec::new();
    let mut push_mut = |f: fn(&mut PriceWritePlan)| {
        let mut p = base.clone();
        f(&mut p);
        invalid_cases.push(p);
    };
    push_mut(|p| p.session_id = " ".into());
    push_mut(|p| p.session_generation = 0);
    push_mut(|p| p.policy_version = 0);
    push_mut(|p| p.source.attempt_id = "".into());
    push_mut(|p| p.source.source_id = "".into());
    push_mut(|p| p.source.case_id = "".into());
    push_mut(|p| p.source.request_revision = "".into());
    push_mut(|p| p.source.quote_revision = "".into());
    push_mut(|p| p.source.request_sha256 = "A".repeat(64));
    push_mut(|p| p.source.quote_sha256 = "b".repeat(63));
    push_mut(|p| p.target.window_id = "".into());
    push_mut(|p| p.target.document_id = "".into());
    push_mut(|p| p.target.table_id = "".into());
    push_mut(|p| p.target.row_id = "".into());
    push_mut(|p| p.target.field_id = "".into());
    push_mut(|p| p.target.column_heading = "".into());
    push_mut(|p| p.target.target_version = 0);
    push_mut(|p| p.target.require_empty_cell = false);
    push_mut(|p| p.value.item_code = "".into());
    push_mut(|p| p.value.month.year = 1999);
    push_mut(|p| p.value.month.year = 2100);
    push_mut(|p| p.value.month.month = 0);
    push_mut(|p| p.value.month.month = 13);
    push_mut(|p| p.value.currency = "USD".into());
    push_mut(|p| p.value.unit_price = 0);
    push_mut(|p| p.value.unit_price = MAX_EXACT_INTEGER + 1);

    for (idx, bad) in invalid_cases.iter().enumerate() {
        assert_eq!(
            bad.validate(),
            Err(PriceWriteRejectReason::InvalidPlan),
            "case {idx} must be rejected"
        );
    }

    // Valid inclusive boundaries for month, year, and MAX_EXACT_INTEGER.
    let mut min_valid = base.clone();
    min_valid.value.month = Month {
        year: 2000,
        month: 1,
    };
    min_valid.value.unit_price = 1;
    assert_eq!(min_valid.validate(), Ok(()));

    let mut max_valid = base;
    max_valid.value.month = Month {
        year: 2099,
        month: 12,
    };
    max_valid.value.unit_price = MAX_EXACT_INTEGER;
    assert_eq!(max_valid.validate(), Ok(()));
}

#[test]
fn shortest_evidence_lifetime_caps_both_ui_deadline_and_ticket_expiry() {
    let mut plan = sample_plan();
    plan.session_expires_at_ms = 120_000;
    plan.source.source_expires_at_ms = 95_000;
    assert_eq!(plan.shortest_evidence_expires_at_ms(), 95_000);

    // Normal window when 30s UI TTL fits before 95_000.
    assert_eq!(plan.effective_ui_expires_at_ms(50_000, None), 80_000);
    // Clamped to shortest evidence (95_000) when 70_000 + 30_000 = 100_000 > 95_000.
    assert_eq!(plan.effective_ui_expires_at_ms(70_000, None), 95_000);
    // Clamped at minimum 1_000 ms and maximum 30_000 ms.
    assert_eq!(plan.effective_ui_expires_at_ms(50_000, Some(100)), 51_000);
    assert_eq!(
        plan.effective_ui_expires_at_ms(50_000, Some(99_000)),
        80_000
    );

    // Ticket TTL defaults to 15_000 ms (distinct from 30_000 ms UI window), also capped by 95_000.
    assert_eq!(plan.effective_ticket_expires_at_ms(50_000, None), 65_000);
    assert_eq!(plan.effective_ticket_expires_at_ms(85_000, None), 95_000);
    assert_eq!(
        plan.effective_ticket_expires_at_ms(10_000, Some(90_000)),
        70_000
    );

    // If session expires earlier than source, session expiry wins.
    plan.session_expires_at_ms = 60_000;
    assert_eq!(plan.shortest_evidence_expires_at_ms(), 60_000);
    assert_eq!(plan.effective_ticket_expires_at_ms(50_000, None), 60_000);
}

#[test]
fn live_observation_comparison_distinguishes_every_single_field_drift() {
    let plan = sample_plan();
    let baseline = LivePriceWriteObservation::matching(&plan);
    assert_eq!(plan.matches_live_observation(&baseline), Ok(()));

    let check = |mutate: fn(&mut LivePriceWriteObservation), expected: PriceWriteRejectReason| {
        let mut obs = baseline.clone();
        mutate(&mut obs);
        assert_eq!(plan.matches_live_observation(&obs), Err(expected));
    };

    check(
        |o| o.session_id = "other-session".into(),
        PriceWriteRejectReason::SessionMismatch,
    );
    check(
        |o| o.session_generation = 99,
        PriceWriteRejectReason::SessionMismatch,
    );
    check(
        |o| o.policy_version = 2,
        PriceWriteRejectReason::SessionMismatch,
    );
    check(
        |o| o.correction_turn = 4,
        PriceWriteRejectReason::CorrectionTurnSuperseded,
    );
    check(
        |o| o.attempt_id = "attempt-2".into(),
        PriceWriteRejectReason::SourceHashChanged,
    );
    check(
        |o| o.source_id = "source-2".into(),
        PriceWriteRejectReason::SourceHashChanged,
    );
    check(
        |o| o.case_id = "CASE-OTHER".into(),
        PriceWriteRejectReason::SourceHashChanged,
    );
    check(
        |o| o.request_revision = "v9".into(),
        PriceWriteRejectReason::SourceHashChanged,
    );
    check(
        |o| o.quote_revision = "v4".into(),
        PriceWriteRejectReason::SourceHashChanged,
    );
    check(
        |o| o.request_sha256 = "c".repeat(64),
        PriceWriteRejectReason::SourceHashChanged,
    );
    check(
        |o| o.quote_sha256 = "d".repeat(64),
        PriceWriteRejectReason::SourceHashChanged,
    );
    check(
        |o| o.window_id = "win-2".into(),
        PriceWriteRejectReason::WindowChanged,
    );
    check(
        |o| o.document_id = "doc-2".into(),
        PriceWriteRejectReason::WindowChanged,
    );
    check(
        |o| o.table_id = "tbl-2".into(),
        PriceWriteRejectReason::TargetFieldChanged,
    );
    check(
        |o| o.row_id = "row-2".into(),
        PriceWriteRejectReason::TargetFieldChanged,
    );
    check(
        |o| o.field_id = "col-nov-price".into(),
        PriceWriteRejectReason::TargetFieldChanged,
    );
    check(
        |o| o.column_heading = "예정 단가".into(),
        PriceWriteRejectReason::TargetFieldChanged,
    );
    check(
        |o| o.target_version = 8,
        PriceWriteRejectReason::TargetVersionChanged,
    );
    check(
        |o| o.cell_is_strictly_empty = false,
        PriceWriteRejectReason::TargetNotEmpty,
    );
    check(
        |o| o.item_code = "B-209".into(),
        PriceWriteRejectReason::ItemMismatch,
    );
    check(
        |o| {
            o.month = Month {
                year: 2026,
                month: 11,
            }
        },
        PriceWriteRejectReason::MonthMismatch,
    );
    check(
        |o| o.unit = PriceUnit::Box,
        PriceWriteRejectReason::UnitOrCurrencyMismatch,
    );
    check(
        |o| o.currency = "USD".into(),
        PriceWriteRejectReason::UnitOrCurrencyMismatch,
    );
    check(
        |o| o.unit_price = 148_000,
        PriceWriteRejectReason::PriceAmountMismatch,
    );
}

#[test]
fn legacy_gui_ticket_missing_fields_and_debug_redaction_are_enforced() {
    let legacy = GuiExecutionTicket {
        schema_version: GUI_TICKET_SCHEMA_VERSION.to_string(),
        ticket_id: "tkt_legacy".into(),
        session_id: "live-session-1".into(),
        scene_id: "scene-1".into(),
        element_id: "col-dec-price".into(),
        action_hash: "e".repeat(64),
        focus_hash: "f".repeat(64),
        issued_at: Utc::now(),
        expires_at: Utc::now(),
        nonce: "legacy_nonce_secret".into(),
        signature: "legacy_sig_secret".into(),
    };
    let legacy_json = serde_json::to_value(&legacy).expect("serialize legacy GUI ticket");
    assert_eq!(
        parse_price_write_ticket_json(&legacy_json),
        Err(PriceWriteRejectReason::UnsupportedSchemaVersion)
    );

    // Missing schema_version or missing required plan field -> MalformedPayload.
    assert_eq!(
        parse_price_write_ticket_json(&json!({"ticket_id": "tkt_1"})),
        Err(PriceWriteRejectReason::MalformedPayload)
    );
    assert_eq!(
        parse_price_write_ticket_json(&json!({
            "schema_version": PRICE_WRITE_TICKET_SCHEMA_VERSION,
            "ticket_id": "tkt_1"
        })),
        Err(PriceWriteRejectReason::MalformedPayload)
    );
    assert_eq!(
        parse_price_write_ticket_json(&json!("not-an-object")),
        Err(PriceWriteRejectReason::MalformedPayload)
    );

    let plan = sample_plan();
    let ticket = PriceWriteApprovalTicket {
        schema_version: PRICE_WRITE_TICKET_SCHEMA_VERSION.into(),
        ticket_id: "tkt_01".into(),
        proposal_id: "prop-01".into(),
        plan: plan.clone(),
        issued_at_ms: 10_000,
        expires_at_ms: 25_000,
        nonce: "super_secret_nonce_value".into(),
        signature: "super_secret_hmac_signature".into(),
    };
    let valid_json = serde_json::to_value(&ticket).expect("serialize price-write ticket");
    assert_eq!(
        parse_price_write_ticket_json(&valid_json),
        Ok(ticket.clone())
    );

    // Debug output must never leak unit_price, item_code, document_id, hashes, nonce, or signature.
    let view = PriceWriteProposalView {
        schema_version: PRICE_WRITE_PROPOSAL_SCHEMA_VERSION.into(),
        proposal_id: "prop-01".into(),
        session_id: "live-session-1".into(),
        session_generation: 2,
        correction_turn: 3,
        state: PriceWriteProposalState::Proposed,
        quote_revision: "v3".into(),
        item_code: "B-208".into(),
        month: Month {
            year: 2026,
            month: 12,
        },
        column_heading: "확정 단가".into(),
        unit: PriceUnit::Each,
        currency: "KRW".into(),
        unit_price: 14_800,
        proposed_at_ms: 10_000,
        ui_expires_at_ms: 40_000,
        evidence_expires_at_ms: 90_000,
    };
    let debug_blob = format!(
        "{:?} {:?} {:?} {:?}",
        plan,
        view,
        ticket,
        PriceWriteConsumedApproval {
            proposal_id: "prop-01".into(),
            ticket_id: "tkt_01".into(),
            plan: plan.clone(),
            consumed_at_ms: 12_000,
        }
    );
    assert!(debug_blob.contains("prop-01"));
    for forbidden in [
        "14800",
        "B-208",
        "doc-secret-url-token",
        &plan.source.request_sha256,
        &plan.source.quote_sha256,
        "super_secret_nonce_value",
        "super_secret_hmac_signature",
    ] {
        assert!(
            !debug_blob.contains(forbidden),
            "Debug leaked sensitive token `{forbidden}`: {debug_blob}"
        );
    }
}

#[test]
fn canonical_signing_material_and_payload_bind_every_plan_and_ticket_field() {
    let base = sample_plan();
    let baseline_plan_sig = base.canonical_signing_material();
    assert!(baseline_plan_sig.starts_with("14:live-session-1;1:2;1:1;1:3;6:100000;"));
    assert!(baseline_plan_sig.contains("14:empty_required;"));

    let plan_mutations: &[fn(&mut PriceWritePlan)] = &[
        |p| p.session_id = "live-session-2".into(),
        |p| p.session_generation = 9,
        |p| p.policy_version = 2,
        |p| p.correction_turn = 4,
        |p| p.session_expires_at_ms = 100_001,
        |p| p.source.attempt_id = "attempt-2".into(),
        |p| p.source.source_id = "source-2".into(),
        |p| p.source.case_id = "CASE-OTHER".into(),
        |p| p.source.request_revision = "v9".into(),
        |p| p.source.quote_revision = "v9".into(),
        |p| p.source.request_sha256 = "c".repeat(64),
        |p| p.source.quote_sha256 = "d".repeat(64),
        |p| p.source.source_expires_at_ms = 90_001,
        |p| p.target.window_id = "win-erp-2".into(),
        |p| p.target.document_id = "doc-other".into(),
        |p| p.target.table_id = "tbl-other".into(),
        |p| p.target.row_id = "row-other".into(),
        |p| p.target.field_id = "col-other".into(),
        |p| p.target.column_heading = "예정 단가".into(),
        |p| p.target.target_version = 8,
        |p| p.target.require_empty_cell = false,
        |p| p.value.item_code = "B-209".into(),
        |p| p.value.month.year = 2027,
        |p| p.value.month.month = 11,
        |p| p.value.unit = PriceUnit::Box,
        |p| p.value.currency = "USD".into(),
        |p| p.value.unit_price = 14_801,
    ];
    for (idx, mutate) in plan_mutations.iter().enumerate() {
        let mut changed = base.clone();
        mutate(&mut changed);
        assert_ne!(
            changed.canonical_signing_material(),
            baseline_plan_sig,
            "plan field mutation {idx} must alter canonical_signing_material"
        );
    }

    let base_ticket = PriceWriteApprovalTicket {
        schema_version: PRICE_WRITE_TICKET_SCHEMA_VERSION.into(),
        ticket_id: "tkt_01".into(),
        proposal_id: "prop-01".into(),
        plan: base,
        issued_at_ms: 10_000,
        expires_at_ms: 25_000,
        nonce: "nonce-01".into(),
        signature: "ignored-in-payload".into(),
    };
    let baseline_payload = base_ticket.canonical_signing_payload();
    assert!(
        baseline_payload.starts_with("36:automation.gui.price_write_ticket.v1;6:tkt_01;7:prop-01;")
    );
    assert!(baseline_payload.ends_with(&baseline_plan_sig));

    let ticket_mutations: &[fn(&mut PriceWriteApprovalTicket)] = &[
        |t| t.schema_version = "automation.gui.price_write_ticket.v2".into(),
        |t| t.ticket_id = "tkt_02".into(),
        |t| t.proposal_id = "prop-02".into(),
        |t| t.issued_at_ms = 10_001,
        |t| t.expires_at_ms = 25_001,
        |t| t.nonce = "nonce-02".into(),
        |t| t.plan.value.unit_price = 19_900,
    ];
    for (idx, mutate) in ticket_mutations.iter().enumerate() {
        let mut changed = base_ticket.clone();
        mutate(&mut changed);
        assert_ne!(
            changed.canonical_signing_payload(),
            baseline_payload,
            "ticket field mutation {idx} must alter canonical_signing_payload"
        );
    }
}
