use tokio::sync::Notify;

use super::*;
use maekon_core::models::gui::{
    PriceWritePlan, PriceWriteSourceBinding, PriceWriteTargetBinding, PriceWriteValueSpec,
};
use maekon_core::ports::conditional_price_write::WholeKrwInputValue;

fn plan_for(window_id: &str, document_id: &str) -> PriceWritePlan {
    PriceWritePlan {
        session_id: "sess-mock-1".into(),
        session_generation: 1,
        policy_version: 1,
        correction_turn: 1,
        session_expires_at_ms: 120_000,
        source: PriceWriteSourceBinding {
            attempt_id: "att-1".into(),
            source_id: "src-1".into(),
            case_id: "CASE-1".into(),
            request_revision: "v2".into(),
            quote_revision: "v3".into(),
            request_sha256: "1".repeat(64),
            quote_sha256: "2".repeat(64),
            source_expires_at_ms: 100_000,
        },
        target: PriceWriteTargetBinding {
            window_id: window_id.into(),
            document_id: document_id.into(),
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

fn signed_cmd(
    req_id: &str,
    grant: &MockErpInstanceGrant,
    plan: &PriceWritePlan,
) -> TrialSurfaceCompareAndSetCommand {
    let mut cmd = TrialSurfaceCompareAndSetCommand {
        request_id: req_id.into(),
        surface_instance_id: grant.instance_id().to_string(),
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
        input_value: WholeKrwInputValue::try_from_plan(plan).expect("whole krw"),
        auth_tag_hex: String::new(),
    };
    grant.authenticate_command(&mut cmd).expect("sign command");
    cmd
}

#[tokio::test]
async fn approved_b208_december_write_mutates_only_target_cell_once_preserving_neighbors_and_zero_side_effects(
) {
    let (surface, grant) =
        MockErpTrialSurface::launch_approved_trial_instance("win-erp", "mock-erp://doc");
    let plan = plan_for("win-erp", "mock-erp://doc");

    let before_nov_confirmed = surface
        .read_cell("B-208@7", "B-208@7/2026-11.confirmed")
        .expect("nov confirmed");
    let before_dec_budget = surface
        .read_cell("B-208@7", "B-208@7/2026-12.budget")
        .expect("dec budget");
    let before_neighbor_row = surface
        .read_cell("B-280@7", "B-280@7/2026-12.confirmed")
        .expect("neighbor B-280");

    let res = surface
        .apply_compare_and_set(signed_cmd("req-1", &grant, &plan))
        .await;
    assert_eq!(
        res,
        TrialSurfaceMutationResult::Committed {
            new_target_version: 8
        }
    );

    let updated = surface
        .read_cell("B-208@7", "B-208@7/2026-12.confirmed")
        .expect("updated B-208 dec");
    assert_eq!(surface.instance_id(), grant.instance_id());
    assert!(!surface.instance_id().is_empty());
    assert_eq!(updated.raw_text, "14800");
    assert_eq!(updated.version, 8);

    // Adjacent cells, periods, row IDs, and independent save/submit/egress/clipboard counters stay untouched.
    assert_eq!(
        surface.read_cell("B-208@7", "B-208@7/2026-11.confirmed"),
        Some(before_nov_confirmed)
    );
    assert_eq!(
        surface.read_cell("B-208@7", "B-208@7/2026-12.budget"),
        Some(before_dec_budget)
    );
    assert_eq!(
        surface.read_cell("B-280@7", "B-280@7/2026-12.confirmed"),
        Some(before_neighbor_row)
    );
    assert_eq!(
        surface.telemetry(),
        MockErpSurfaceTelemetry {
            write_committed_count: 1,
            auto_save_count: 0,
            submit_count: 0,
            external_egress_count: 0,
            clipboard_touch_count: 0,
            synthetic_input_count: 0,
        }
    );
}

#[tokio::test]
async fn spoofed_pages_other_instances_generic_browsers_autosave_and_readonly_fields_perform_zero_writes(
) {
    let (approved, grant_a) =
        MockErpTrialSurface::launch_approved_trial_instance("win-erp", "mock-erp://doc");
    let (other_inst, _grant_b) =
        MockErpTrialSurface::launch_approved_trial_instance("win-erp", "mock-erp://doc");
    let plan = plan_for("win-erp", "mock-erp://doc");

    // 1. Spoofed web page imitating Mock ERP title, URL, and DOM IDs without trusted grant.
    let spoofed = MockErpTrialSurface::spoofed_untrusted_page(
        grant_a.instance_id(),
        "win-erp",
        "mock-erp://doc",
    );
    assert_eq!(
        spoofed.preflight_support(grant_a.instance_id()),
        Err(UnsupportedSurfaceReason::UntrustedSurfaceInstance)
    );
    assert_eq!(
        spoofed
            .apply_compare_and_set(signed_cmd("req-spoof", &grant_a, &plan))
            .await,
        TrialSurfaceMutationResult::Rejected {
            reason: ConditionalPriceWriteReject::UnsupportedSurface(
                UnsupportedSurfaceReason::UntrustedSurfaceInstance
            )
        }
    );
    assert_eq!(spoofed.telemetry().write_committed_count, 0);

    // 2. Different instance of the same surface name -> InstanceIdMismatch, 0 writes.
    assert_eq!(
        other_inst.preflight_support(grant_a.instance_id()),
        Err(UnsupportedSurfaceReason::InstanceIdMismatch)
    );
    assert_eq!(
        other_inst
            .apply_compare_and_set(signed_cmd("req-other", &grant_a, &plan))
            .await,
        TrialSurfaceMutationResult::Rejected {
            reason: ConditionalPriceWriteReject::UnsupportedSurface(
                UnsupportedSurfaceReason::InstanceIdMismatch
            )
        }
    );
    assert_eq!(other_inst.telemetry().write_committed_count, 0);

    // 3. Generic browser, auto-save form, submit-capable form, external network surface, disconnected.
    for (gb, autosave, submit, net, expected) in [
        (
            true,
            false,
            false,
            false,
            UnsupportedSurfaceReason::UnsupportedGenericBrowser,
        ),
        (
            false,
            true,
            false,
            false,
            UnsupportedSurfaceReason::AutoSaveEnabledOnSurface,
        ),
        (
            false,
            false,
            true,
            false,
            UnsupportedSurfaceReason::SubmitCapableFormForbidden,
        ),
        (
            false,
            false,
            false,
            true,
            UnsupportedSurfaceReason::ExternalNetworkSurfaceForbidden,
        ),
    ] {
        let (surf, gr) = MockErpTrialSurface::unsupported_surface_variant(
            "win-erp",
            "mock-erp://doc",
            gb,
            autosave,
            submit,
            net,
        );
        assert_eq!(surf.preflight_support(gr.instance_id()), Err(expected));
        assert_eq!(
            surf.apply_compare_and_set(signed_cmd("req-unsup", &gr, &plan))
                .await,
            TrialSurfaceMutationResult::Rejected {
                reason: ConditionalPriceWriteReject::UnsupportedSurface(expected)
            }
        );
        assert_eq!(surf.telemetry().write_committed_count, 0);
    }

    approved.set_disconnected(true);
    assert_eq!(
        approved.preflight_support(grant_a.instance_id()),
        Err(UnsupportedSurfaceReason::SurfaceDisconnected)
    );
    approved.set_disconnected(false);

    // 4. Read-only target field (e.g. budget column or locked confirmed cell) -> ReadOnlyOrDisabledField, 0 writes.
    approved.set_cell_read_only("B-208@7", "B-208@7/2026-12.confirmed", true);
    assert_eq!(
        approved
            .apply_compare_and_set(signed_cmd("req-ro", &grant_a, &plan))
            .await,
        TrialSurfaceMutationResult::Rejected {
            reason: ConditionalPriceWriteReject::UnsupportedSurface(
                UnsupportedSurfaceReason::ReadOnlyOrDisabledField
            )
        }
    );
    assert_eq!(approved.telemetry().write_committed_count, 0);

    // 5. Forged or malformed HMAC tag fails authentication with 0 writes.
    approved.set_cell_read_only("B-208@7", "B-208@7/2026-12.confirmed", false);
    let mut bad_auth = signed_cmd("req-bad-hmac", &grant_a, &plan);
    bad_auth.auth_tag_hex = "00".repeat(32);
    assert_eq!(
        approved.apply_compare_and_set(bad_auth.clone()).await,
        TrialSurfaceMutationResult::Rejected {
            reason: ConditionalPriceWriteReject::SurfaceAuthenticationFailed
        }
    );
    bad_auth.auth_tag_hex = "short".into();
    assert_eq!(
        approved.apply_compare_and_set(bad_auth).await,
        TrialSurfaceMutationResult::Rejected {
            reason: ConditionalPriceWriteReject::SurfaceAuthenticationFailed
        }
    );
    assert_eq!(approved.telemetry().write_committed_count, 0);
}

#[tokio::test]
async fn user_zero_whitespace_hidden_default_row_reversal_and_split_check_write_mutant_are_caught()
{
    let plan = plan_for("win-erp", "mock-erp://doc");

    // 1. User types "0" right after confirmation (either with version bump or same version):
    //    both preserve the user's "0" with 0 writes.
    for (bump, expected) in [
        (true, ConditionalPriceWriteReject::TargetVersionConflict),
        (false, ConditionalPriceWriteReject::TargetNotStrictlyEmpty),
    ] {
        let (surf, grant) =
            MockErpTrialSurface::launch_approved_trial_instance("win-erp", "mock-erp://doc");
        surf.user_edit_cell("B-208@7", "B-208@7/2026-12.confirmed", "0", bump);
        assert_eq!(
            surf.apply_compare_and_set(signed_cmd("req-zero", &grant, &plan))
                .await,
            TrialSurfaceMutationResult::Rejected { reason: expected }
        );
        assert_eq!(
            surf.read_cell("B-208@7", "B-208@7/2026-12.confirmed")
                .unwrap()
                .raw_text,
            "0"
        );
        assert_eq!(surf.telemetry().write_committed_count, 0);
    }

    // 2. Whitespace string (" ") and hidden default are rejected as TargetNotStrictlyEmpty.
    let (ws_surf, ws_grant) =
        MockErpTrialSurface::launch_approved_trial_instance("win-erp", "mock-erp://doc");
    ws_surf.user_edit_cell("B-208@7", "B-208@7/2026-12.confirmed", "   ", false);
    assert_eq!(
        ws_surf
            .apply_compare_and_set(signed_cmd("req-ws", &ws_grant, &plan))
            .await,
        TrialSurfaceMutationResult::Rejected {
            reason: ConditionalPriceWriteReject::TargetNotStrictlyEmpty
        }
    );
    assert_eq!(
        ws_surf
            .read_cell("B-208@7", "B-208@7/2026-12.confirmed")
            .unwrap()
            .raw_text,
        "   "
    );

    let (hd_surf, hd_grant) =
        MockErpTrialSurface::launch_approved_trial_instance("win-erp", "mock-erp://doc");
    hd_surf.set_cell_hidden_default("B-208@7", "B-208@7/2026-12.confirmed", true);
    assert_eq!(
        hd_surf
            .apply_compare_and_set(signed_cmd("req-hd", &hd_grant, &plan))
            .await,
        TrialSurfaceMutationResult::Rejected {
            reason: ConditionalPriceWriteReject::TargetNotStrictlyEmpty
        }
    );

    // 3. Table row order reversal (`STEPS.reverse()`) or single-field identity drift rejects with 0 writes.
    let (rev_surf, rev_grant) =
        MockErpTrialSurface::launch_approved_trial_instance("win-erp", "mock-erp://doc");
    rev_surf.reverse_rows();
    assert_eq!(
        rev_surf
            .apply_compare_and_set(signed_cmd("req-rev", &rev_grant, &plan))
            .await,
        TrialSurfaceMutationResult::Rejected {
            reason: ConditionalPriceWriteReject::RowOrderOrIdentityChanged
        }
    );
    assert_eq!(rev_surf.telemetry().write_committed_count, 0);

    for (mutate_plan, expected) in [
        (
            (|p: &mut PriceWritePlan| p.target.window_id = "win-other".into())
                as fn(&mut PriceWritePlan),
            ConditionalPriceWriteReject::FocusLostOrWindowChanged,
        ),
        (
            |p| p.target.document_id = "mock-erp://other".into(),
            ConditionalPriceWriteReject::FocusLostOrWindowChanged,
        ),
        (
            |p| p.target.table_id = "monthly-prices@4".into(),
            ConditionalPriceWriteReject::RowOrderOrIdentityChanged,
        ),
        (
            |p| p.target.row_id = "UNKNOWN@7".into(),
            ConditionalPriceWriteReject::RowOrderOrIdentityChanged,
        ),
        (
            |p| p.value.item_code = "B-280".into(),
            ConditionalPriceWriteReject::RowOrderOrIdentityChanged,
        ),
        (
            |p| p.value.unit = PriceUnit::Box,
            ConditionalPriceWriteReject::RowOrderOrIdentityChanged,
        ),
        (
            |p| p.target.field_id = "B-208@7/missing".into(),
            ConditionalPriceWriteReject::RowOrderOrIdentityChanged,
        ),
        (
            |p| p.target.column_heading = "Budget unit price".into(),
            ConditionalPriceWriteReject::RowOrderOrIdentityChanged,
        ),
        (
            |p| {
                p.value.month = Month {
                    year: 2026,
                    month: 11,
                }
            },
            ConditionalPriceWriteReject::RowOrderOrIdentityChanged,
        ),
    ] {
        let (s, g) =
            MockErpTrialSurface::launch_approved_trial_instance("win-erp", "mock-erp://doc");
        let mut drifted = plan.clone();
        mutate_plan(&mut drifted);
        assert_eq!(
            s.apply_compare_and_set(signed_cmd("req-drift", &g, &drifted))
                .await,
            TrialSurfaceMutationResult::Rejected { reason: expected }
        );
        assert_eq!(s.telemetry().write_committed_count, 0);
    }

    // 4. Positive planted-mutation control: separating condition check from mutation allows a
    //    concurrent user "0" edit in the gap to be overwritten instead of preserved!
    let (split_surf, split_grant) =
        MockErpTrialSurface::launch_approved_trial_instance("win-erp", "mock-erp://doc");
    let gap_entered = Arc::new(Notify::new());
    let gap_release = Arc::new(Notify::new());
    split_surf
        .enable_split_check_and_write_for_test(Arc::clone(&gap_entered), Arc::clone(&gap_release));
    let cmd_split = signed_cmd("req-split", &split_grant, &plan);
    let surf_task = Arc::clone(&split_surf);
    let handle = tokio::spawn(async move { surf_task.apply_compare_and_set(cmd_split).await });

    tokio::time::timeout(
        std::time::Duration::from_millis(500),
        gap_entered.notified(),
    )
    .await
    .expect("split variant entered gap");
    split_surf.user_edit_cell("B-208@7", "B-208@7/2026-12.confirmed", "0", true);
    gap_release.notify_one();

    let leaked = handle.await.expect("join split task");
    assert!(matches!(
        leaked,
        TrialSurfaceMutationResult::Committed { .. }
    ));
    assert_eq!(
        split_surf
            .read_cell("B-208@7", "B-208@7/2026-12.confirmed")
            .unwrap()
            .raw_text,
        "14800",
        "planted non-atomic split variant clobbered the user's concurrent '0' input"
    );
}
