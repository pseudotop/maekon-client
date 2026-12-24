use super::*;
use crate::models::gui::{PriceWriteSourceBinding, PriceWriteTargetBinding, PriceWriteValueSpec};

fn sample_plan() -> PriceWritePlan {
    PriceWritePlan {
        session_id: "live-session-1".into(),
        session_generation: 2,
        policy_version: 1,
        correction_turn: 4,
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
            window_id: "win-mock-erp-1".into(),
            document_id: "mock-erp://monthly-prices".into(),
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

#[test]
fn cell_content_classification_treats_zero_whitespace_and_hidden_defaults_as_non_empty() {
    let empty = CellContentState::classify("", false);
    assert_eq!(empty, CellContentState::StrictlyEmpty);
    assert!(empty.is_strictly_empty());

    for (raw, hidden, expected) in [
        ("", true, CellContentState::HiddenDefault),
        ("14800", true, CellContentState::HiddenDefault),
        (" ", false, CellContentState::WhitespaceOnly),
        ("\t\n ", false, CellContentState::WhitespaceOnly),
        ("0", false, CellContentState::ZeroValue),
        (" 0 ", false, CellContentState::ZeroValue),
        (
            "15,200",
            false,
            CellContentState::FilledText { char_len: 6 },
        ),
    ] {
        let classified = CellContentState::classify(raw, hidden);
        assert_eq!(classified, expected);
        assert!(!classified.is_strictly_empty());
    }
}

#[test]
fn runtime_write_gate_snapshot_verifies_every_single_gate_condition_and_expiry_boundary() {
    let plan = sample_plan();
    let base = RuntimeWriteGateSnapshot::matching(&plan);
    assert_eq!(base.verify_against_plan(&plan, 89_999), Ok(()));
    assert_eq!(
        base.verify_against_plan(&plan, 90_000),
        Err(ConditionalPriceWriteReject::ApprovalRejected(
            PriceWriteRejectReason::EvidenceExpired
        ))
    );

    type GateMut = (
        fn(&mut RuntimeWriteGateSnapshot),
        ConditionalPriceWriteReject,
    );
    let cases: &[GateMut] = &[
        (
            |g| g.trial_mode_enabled = false,
            ConditionalPriceWriteReject::UnsupportedSurface(
                UnsupportedSurfaceReason::TrialFeatureDisabled,
            ),
        ),
        (
            |g| g.consent_granted = false,
            ConditionalPriceWriteReject::ConsentNotGranted,
        ),
        (
            |g| g.session_active = false,
            ConditionalPriceWriteReject::SessionInactiveOrMismatched,
        ),
        (
            |g| g.session_id = "other-session".into(),
            ConditionalPriceWriteReject::SessionInactiveOrMismatched,
        ),
        (
            |g| g.session_generation = 3,
            ConditionalPriceWriteReject::SessionInactiveOrMismatched,
        ),
        (
            |g| g.policy_version = 9,
            ConditionalPriceWriteReject::SessionInactiveOrMismatched,
        ),
        (
            |g| g.correction_turn = 5,
            ConditionalPriceWriteReject::ApprovalRejected(
                PriceWriteRejectReason::CorrectionTurnSuperseded,
            ),
        ),
        (
            |g| g.focused_window_id = "win-other".into(),
            ConditionalPriceWriteReject::FocusLostOrWindowChanged,
        ),
        (
            |g| g.request_sha256 = "c".repeat(64),
            ConditionalPriceWriteReject::ApprovalRejected(
                PriceWriteRejectReason::SourceHashChanged,
            ),
        ),
        (
            |g| g.quote_sha256 = "d".repeat(64),
            ConditionalPriceWriteReject::ApprovalRejected(
                PriceWriteRejectReason::SourceHashChanged,
            ),
        ),
        (
            |g| g.source_expires_at_ms = 90_001,
            ConditionalPriceWriteReject::ApprovalRejected(
                PriceWriteRejectReason::SourceHashChanged,
            ),
        ),
    ];

    for (idx, (mutate, expected)) in cases.iter().enumerate() {
        let mut altered = base.clone();
        mutate(&mut altered);
        assert_eq!(
            altered.verify_against_plan(&plan, 50_000),
            Err(*expected),
            "gate case {idx} must fail with {expected:?}"
        );
    }

    let mut invalid_plan = plan;
    invalid_plan.target.require_empty_cell = false;
    let matching_invalid = RuntimeWriteGateSnapshot::matching(&invalid_plan);
    assert_eq!(
        matching_invalid.verify_against_plan(&invalid_plan, 50_000),
        Err(ConditionalPriceWriteReject::ApprovalRejected(
            PriceWriteRejectReason::InvalidPlan
        ))
    );
}

#[test]
fn whole_krw_input_separates_plain_integer_digits_from_display_and_redacts_debug() {
    let plan = sample_plan();
    let val = WholeKrwInputValue::try_from_plan(&plan).expect("valid KRW integer");
    assert_eq!(val.unit_price_krw(), 14_800);
    assert_eq!(val.canonical_digits(), "14800");
    assert!(!val.canonical_digits().contains(','));
    assert!(
        !format!("{val:?}").contains("14800"),
        "Debug output must redact exact price digits"
    );

    let mut min_plan = plan.clone();
    min_plan.value.unit_price = 1;
    assert_eq!(
        WholeKrwInputValue::try_from_plan(&min_plan)
            .expect("min 1 KRW")
            .canonical_digits(),
        "1"
    );

    let mut max_plan = plan.clone();
    max_plan.value.unit_price = MAX_EXACT_INTEGER;
    assert_eq!(
        WholeKrwInputValue::try_from_plan(&max_plan)
            .expect("max exact integer")
            .unit_price_krw(),
        MAX_EXACT_INTEGER
    );

    for mutate in [
        |p: &mut PriceWritePlan| p.value.currency = "USD".into(),
        |p: &mut PriceWritePlan| p.value.unit_price = 0,
        |p: &mut PriceWritePlan| p.value.unit_price = MAX_EXACT_INTEGER + 1,
    ] {
        let mut bad = plan.clone();
        mutate(&mut bad);
        assert_eq!(
            WholeKrwInputValue::try_from_plan(&bad),
            Err(ConditionalPriceWriteReject::InvalidIntegerRepresentation)
        );
    }
}

#[test]
fn compare_and_set_command_canonical_auth_material_binds_every_field() {
    let plan = sample_plan();
    let base = TrialSurfaceCompareAndSetCommand {
        request_id: "req-01".into(),
        surface_instance_id: "inst-01".into(),
        window_id: plan.target.window_id.clone(),
        document_id: plan.target.document_id.clone(),
        table_id: plan.target.table_id.clone(),
        row_id: plan.target.row_id.clone(),
        field_id: plan.target.field_id.clone(),
        column_heading: plan.target.column_heading.clone(),
        expected_target_version: plan.target.target_version,
        item_code: plan.value.item_code.clone(),
        month: plan.value.month,
        unit: plan.value.unit,
        currency: plan.value.currency.clone(),
        input_value: WholeKrwInputValue::try_from_plan(&plan).expect("input"),
        auth_tag_hex: "ignored-in-material".into(),
    };
    let baseline = base.canonical_auth_material();
    assert!(baseline.starts_with("6:req-01;7:inst-01;14:win-mock-erp-1;"));
    assert!(baseline.ends_with("2:EA;3:KRW;5:14800;"));

    let mutators: &[fn(&mut TrialSurfaceCompareAndSetCommand)] = &[
        |c| c.request_id = "req-02".into(),
        |c| c.surface_instance_id = "inst-02".into(),
        |c| c.window_id = "win-2".into(),
        |c| c.document_id = "doc-2".into(),
        |c| c.table_id = "monthly-prices@4".into(),
        |c| c.row_id = "B-208@8".into(),
        |c| c.field_id = "B-208@7/2026-11.confirmed".into(),
        |c| c.column_heading = "Budget unit price".into(),
        |c| c.expected_target_version = 8,
        |c| c.item_code = "B-280".into(),
        |c| c.month.year = 2027,
        |c| c.month.month = 11,
        |c| c.unit = PriceUnit::Box,
        |c| c.currency = "USD".into(),
        |c| {
            let mut p2 = sample_plan();
            p2.value.unit_price = 15_000;
            c.input_value = WholeKrwInputValue::try_from_plan(&p2).expect("p2");
        },
    ];
    for (idx, mutate) in mutators.iter().enumerate() {
        let mut altered = base.clone();
        mutate(&mut altered);
        assert_ne!(
            altered.canonical_auth_material(),
            baseline,
            "CAS auth field {idx} must alter canonical_auth_material"
        );
    }
}
