use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use super::*;
use crate::models::gui::price_cell::{Access, Area, Cell, Row};
use crate::ports::table_reader::{Reading, TableReadError};

struct FakeClock(Mutex<u64>);

impl FakeClock {
    fn new(start_ms: u64) -> Self {
        Self(Mutex::new(start_ms))
    }

    fn advance(&self, delta_ms: u64) {
        *self.0.lock().unwrap() += delta_ms;
    }
}

#[async_trait]
impl PriceWriteRereadClock for FakeClock {
    fn now_ms(&self) -> u64 {
        *self.0.lock().unwrap()
    }

    async fn sleep_ms(&self, duration_ms: u64) {
        self.advance(duration_ms);
    }
}

struct StubAuthority(Mutex<(String, u64, Option<PriceWriteReadStopReason>)>);

impl StubAuthority {
    fn allow(session_id: &str, generation: u64) -> Self {
        Self(Mutex::new((session_id.to_owned(), generation, None)))
    }

    fn stop_with(&self, reason: PriceWriteReadStopReason) {
        self.0.lock().unwrap().2 = Some(reason);
    }
}

impl PriceWriteReadAuthority for StubAuthority {
    fn check_read_allowed(
        &self,
        session_id: &str,
        generation: u64,
    ) -> Result<(), PriceWriteReadStopReason> {
        let g = self.0.lock().unwrap();
        if let Some(reason) = g.2 {
            return Err(reason);
        }
        if g.0 != session_id {
            return Err(PriceWriteReadStopReason::SessionEnded);
        }
        if g.1 != generation {
            return Err(PriceWriteReadStopReason::GenerationSuperseded);
        }
        Ok(())
    }
}

type ReadStep = Box<dyn FnOnce() -> Result<Reading, TableReadError> + Send>;

struct ScriptedTableReader {
    calls: AtomicUsize,
    last_window: Mutex<Option<u64>>,
    steps: Mutex<VecDeque<ReadStep>>,
}

impl ScriptedTableReader {
    fn from_results(results: Vec<Result<Scene, TableReadError>>) -> Self {
        let steps = results
            .into_iter()
            .map(|r| -> ReadStep {
                Box::new(move || {
                    r.map(|scene| Reading {
                        scene,
                        pointed: None,
                    })
                })
            })
            .collect();
        Self::with_closures(steps)
    }

    fn with_closures(steps: Vec<ReadStep>) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            last_window: Mutex::new(None),
            steps: Mutex::new(steps.into()),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn last_window(&self) -> Option<u64> {
        *self.last_window.lock().unwrap()
    }
}

#[async_trait]
impl TableReader for ScriptedTableReader {
    async fn read(
        &self,
        window: u64,
        _pointer: Option<(i32, i32)>,
        _wanted: &Wanted,
    ) -> Result<Reading, TableReadError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.last_window.lock().unwrap() = Some(window);
        self.steps
            .lock()
            .unwrap()
            .pop_front()
            .map_or(Err(TableReadError::Unavailable), |f| f())
    }
}

fn mk_cell(
    id: &str,
    text: &str,
    access: Access,
    (left, top, right, bottom): (i32, i32, i32, i32),
) -> Cell {
    Cell {
        id: id.to_owned(),
        text: text.to_owned(),
        access,
        area: Area {
            left,
            top,
            right,
            bottom,
        },
        visible: true,
    }
}

fn plain_cell(text: &str) -> Cell {
    mk_cell("", text, Access::ReadOnly, (0, 0, 100, 30))
}

fn editable_price_cell(id: &str, text: &str) -> Cell {
    mk_cell(id, text, Access::Editable, (200, 60, 320, 90))
}

fn mock_erp_scene(b208_text: &str, b280_text: &str, row_ver: u64, unit_text: &str) -> Scene {
    Scene {
        document: "mock-erp://monthly-prices".to_owned(),
        dpi: 96,
        tables: vec![Table {
            id: "monthly-prices@3".to_owned(),
            name: "Monthly purchase prices".to_owned(),
            columns: vec![
                vec!["Item code".to_owned()],
                vec!["Unit".to_owned()],
                vec!["Dec 2026".to_owned(), "Confirmed unit price".to_owned()],
            ],
            rows: vec![
                Row {
                    id: format!("B-208@{row_ver}"),
                    cells: vec![
                        plain_cell("B-208"),
                        plain_cell(unit_text),
                        editable_price_cell(
                            &format!("B-208@{row_ver}/2026-12.confirmed"),
                            b208_text,
                        ),
                    ],
                },
                Row {
                    id: "B-280@7".to_owned(),
                    cells: vec![
                        plain_cell("B-280"),
                        plain_cell("KRW/EA"),
                        editable_price_cell("B-280@7/2026-12.confirmed", b280_text),
                    ],
                },
            ],
        }],
    }
}

fn sample_expected(baseline_scene: Option<Scene>) -> ExpectedWrittenCellSpec {
    ExpectedWrittenCellSpec {
        ephemeral_task_id: "task-14445-1".to_owned(),
        session_id: "sess-14445".to_owned(),
        verification_generation: 3,
        window_handle: 4242,
        document: "mock-erp://monthly-prices".to_owned(),
        table_id: "monthly-prices@3".to_owned(),
        row_id: "B-208@7".to_owned(),
        field_id: "B-208@7/2026-12.confirmed".to_owned(),
        allowed_target_versions: vec![7, 8],
        item_code: "B-208".to_owned(),
        month: Month {
            year: 2026,
            month: 12,
        },
        unit: QuantityUnit::Each,
        currency: "KRW".to_owned(),
        expected_unit_price_krw: 14_800,
        baseline_scene,
    }
}

fn mk_verifier(
    results: Vec<Result<Scene, TableReadError>>,
    start_ms: u64,
) -> (PriceWriteRereadVerifier, Arc<ScriptedTableReader>) {
    let reader = Arc::new(ScriptedTableReader::from_results(results));
    let v = PriceWriteRereadVerifier::new(
        reader.clone(),
        Arc::new(StubAuthority::allow("sess-14445", 3)),
        Arc::new(FakeClock::new(start_ms)),
        PriceWriteRereadConfig::default(),
    );
    (v, reader)
}

async fn run_scenes(
    results: Vec<Result<Scene, TableReadError>>,
    signal: WriteExecutionSignal,
    expected: &ExpectedWrittenCellSpec,
) -> PriceWriteVerificationResult {
    mk_verifier(results, 0)
        .0
        .verify_after_write(signal, expected)
        .await
}

#[test]
fn allowed_krw_integer_parser_enforces_strict_grouping_and_rejects_ambiguous_formats() {
    assert_eq!(
        PriceWriteRereadConfig::default(),
        PriceWriteRereadConfig {
            max_attempts: 3,
            ceiling_ms: 2_000,
            retry_interval_ms: 250
        }
    );
    for (raw, want) in [
        ("", None),
        ("0", Some(0)),
        ("0원", Some(0)),
        ("0 원", Some(0)),
        ("14800", Some(14_800)),
        ("14,800", Some(14_800)),
        ("14,800원", Some(14_800)),
        ("14,800 원", Some(14_800)),
        ("123,456", Some(123_456)),
        ("1,234,567", Some(1_234_567)),
    ] {
        assert_eq!(parse_allowed_krw_integer(raw), Ok(want), "raw={raw:?}");
    }
    let bad_samples = " |\t| 14800|14800 |원| 원|14,800  원|014800|01,480|14,80|14,8000|1480,000|,800|14,80a|1480a|14800.0|-14800|$14,800|14,800 USD|약 14,800";
    for invalid in bad_samples.split('|') {
        assert_eq!(
            parse_allowed_krw_integer(invalid),
            Err(InvalidKrwIntegerFormat)
        );
    }
}

#[tokio::test]
async fn independent_write_signal_and_read_matrix_plus_echo_mutant_control() {
    let baseline = mock_erp_scene("", "", 7, "KRW/EA");
    let exp = sample_expected(Some(baseline.clone()));

    // 1. Write not attempted -> Unchanged with 0 reads.
    let (verifier0, reader0) = mk_verifier(vec![], 1_000);
    let res0 = verifier0
        .verify_after_write(
            WriteExecutionSignal::NotAttempted {
                reason: PreWriteDropReason::CancelledBeforeWrite,
            },
            &exp,
        )
        .await;
    assert_eq!(
        res0.classification,
        PriceWriteVerificationClass::Unchanged {
            reason: PriceWriteUnchangedReason::WriteNotAttempted(
                PreWriteDropReason::CancelledBeforeWrite
            ),
        }
    );
    assert_eq!(reader0.calls(), 0);
    assert!(!res0.unsaved_external_form);
    assert_eq!(
        res0.allowed_actions,
        vec![AllowedFollowUpAction::StartOverFromSource]
    );
    let m0 = verifier0.funnel_metrics();
    assert_eq!(
        m0.pre_write_drops
            .get(&PreWriteDropReason::CancelledBeforeWrite),
        Some(&1)
    );
    assert!(m0.denominators_reconstructible());

    // 2. Write reported success, actual cell shows truncated 1480 -> ValueOrContextMismatch + planted echo mutant control.
    let (verifier_trunc, reader_trunc) =
        mk_verifier(vec![Ok(mock_erp_scene("1480", "", 8, "KRW/EA")); 2], 2_000);
    let res_trunc = verifier_trunc
        .verify_after_write(WriteExecutionSignal::WriteReportedSuccess, &exp)
        .await;
    assert_eq!(
        res_trunc.classification,
        PriceWriteVerificationClass::ValueOrContextMismatch {
            reason: PriceWriteMismatchReason::NumericValueMismatch
        }
    );
    assert_eq!(reader_trunc.calls(), 1);
    assert_eq!(reader_trunc.last_window(), Some(4242));
    assert!(res_trunc.unsaved_external_form);
    assert_eq!(
        (
            res_trunc.rewrite_attempts,
            res_trunc.auto_rollback_attempts,
            res_trunc.submit_attempts
        ),
        (0, 0, 0)
    );
    assert_eq!(
        res_trunc.allowed_actions,
        vec![
            AllowedFollowUpAction::InspectTargetCell,
            AllowedFollowUpAction::StartOverFromSource
        ]
    );
    let mt = verifier_trunc.funnel_metrics();
    assert_eq!(
        (mt.reread_observable_count, mt.target_value_matched_count),
        (1, 0)
    );
    assert_eq!(
        mt.observable_non_match_drops
            .get(&ObservableDropReason::Mismatch(
                PriceWriteMismatchReason::NumericValueMismatch
            )),
        Some(&1)
    );
    assert!(mt.denominators_reconstructible());

    verifier_trunc.set_echo_requested_value_for_test(true);
    let echoed = verifier_trunc
        .verify_after_write(WriteExecutionSignal::WriteReportedSuccess, &exp)
        .await;
    assert_ne!(echoed.classification, res_trunc.classification);

    // 3. Still empty across all 3 reads -> Unchanged(StillEmptyAfterReportedWrite).
    let res_empty = run_scenes(
        vec![Ok(mock_erp_scene("", "", 8, "KRW/EA")); 3],
        WriteExecutionSignal::WriteReportedSuccess,
        &exp,
    )
    .await;
    assert_eq!(
        res_empty.classification,
        PriceWriteVerificationClass::Unchanged {
            reason: PriceWriteUnchangedReason::StillEmptyAfterReportedWrite
        }
    );
    assert_eq!((res_empty.read_attempts, res_empty.elapsed_ms), (3, 500));

    // 4. Delayed rendering: attempt 1 stale baseline, attempt 2 KRW won-suffixed 14,800 -> MatchedTargetConfirmed(false) + separate user confirmation.
    let (verifier_ok, _) = mk_verifier(
        vec![
            Ok(baseline.clone()),
            Ok(mock_erp_scene("14,800원", "", 8, "KRW/EA")),
        ],
        10_000,
    );
    let res_ok = verifier_ok
        .verify_after_write(WriteExecutionSignal::WriteReportedSuccess, &exp)
        .await;
    assert_eq!(
        res_ok.classification,
        PriceWriteVerificationClass::MatchedTargetConfirmed {
            user_confirmed: false
        }
    );
    assert_eq!((res_ok.read_attempts, res_ok.elapsed_ms), (2, 250));
    assert_eq!(
        res_ok.allowed_actions,
        vec![AllowedFollowUpAction::ConfirmObservedMatch]
    );
    assert_eq!(
        (
            verifier_ok.funnel_metrics().target_value_matched_count,
            verifier_ok.funnel_metrics().user_confirmed_count
        ),
        (1, 0)
    );

    assert!(!verifier_ok.confirm_observed_result("unknown-task", 3, "sess-14445"));
    assert!(!verifier_ok.confirm_observed_result("task-14445-1", 99, "sess-14445"));
    assert!(verifier_ok.confirm_observed_result("task-14445-1", 3, "sess-14445"));
    assert!(!verifier_ok.confirm_observed_result("task-14445-1", 3, "sess-14445"));
    assert!(!verifier_ok.record_unconfirmed_match_drop(
        "task-14445-1",
        3,
        UserConfirmationDropReason::DismissedOrStartedOver
    ));
    assert_eq!(verifier_ok.funnel_metrics().user_confirmed_count, 1);
    assert!(verifier_ok.funnel_metrics().denominators_reconstructible());
    let settled_audit = &verifier_ok.audit_records()[2];
    assert_eq!(
        (settled_audit.read_attempts, settled_audit.elapsed_ms),
        (2, 250)
    );

    // 5. Write reply lost + observed match vs write reply lost + timeout, plus late revoke guard.
    let (verifier_lost_ok, _) = mk_verifier(vec![Ok(mock_erp_scene("14800", "", 8, "KRW/EA"))], 0);
    let res_lost_ok = verifier_lost_ok
        .verify_after_write(WriteExecutionSignal::WriteReplyLostOrUncertain, &exp)
        .await;
    assert_eq!(
        res_lost_ok.classification,
        PriceWriteVerificationClass::MatchedTargetConfirmed {
            user_confirmed: false
        }
    );
    assert!(!verifier_lost_ok.record_unconfirmed_match_drop(
        "unknown",
        3,
        UserConfirmationDropReason::DismissedOrStartedOver
    ));
    assert!(!verifier_lost_ok.record_unconfirmed_match_drop(
        "task-14445-1",
        99,
        UserConfirmationDropReason::DismissedOrStartedOver
    ));
    assert!(verifier_lost_ok.record_unconfirmed_match_drop(
        "task-14445-1",
        3,
        UserConfirmationDropReason::DismissedOrStartedOver
    ));
    assert_eq!(
        verifier_lost_ok
            .funnel_metrics()
            .unconfirmed_match_drops
            .get(&UserConfirmationDropReason::DismissedOrStartedOver),
        Some(&1)
    );
    assert!(verifier_lost_ok
        .funnel_metrics()
        .denominators_reconstructible());

    let auth_late = Arc::new(StubAuthority::allow("sess-14445", 3));
    let reader_late = Arc::new(ScriptedTableReader::from_results(vec![Ok(mock_erp_scene(
        "14,800", "", 8, "KRW/EA",
    ))]));
    let verifier_late = PriceWriteRereadVerifier::new(
        reader_late,
        auth_late.clone(),
        Arc::new(FakeClock::new(0)),
        PriceWriteRereadConfig::default(),
    );
    let _ = verifier_late
        .verify_after_write(WriteExecutionSignal::WriteReportedSuccess, &exp)
        .await;
    auth_late.stop_with(PriceWriteReadStopReason::ConsentRevoked);
    assert!(!verifier_late.confirm_observed_result("task-14445-1", 3, "sess-14445"));

    let errs = vec![
        Err(TableReadError::TimedOut),
        Err(TableReadError::Unavailable),
        Err(TableReadError::TooLarge),
    ];
    let res_lost_timeout =
        run_scenes(errs, WriteExecutionSignal::WriteReplyLostOrUncertain, &exp).await;
    assert_eq!(
        res_lost_timeout.classification,
        PriceWriteVerificationClass::IndeterminateNeedsManualCheck {
            reason: PriceWriteIndeterminateReason::WriteReplyLostAndUnobservable,
            guidance_key: INDETERMINATE_CHECK_CELL_KEY,
        }
    );
    let res_lost_empty = run_scenes(
        vec![Ok(mock_erp_scene("", "", 8, "KRW/EA")); 3],
        WriteExecutionSignal::WriteReplyLostOrUncertain,
        &exp,
    )
    .await;
    assert_eq!(
        res_lost_empty.classification,
        res_lost_timeout.classification
    );
}

const fn mismatch(reason: PriceWriteMismatchReason) -> PriceWriteVerificationClass {
    PriceWriteVerificationClass::ValueOrContextMismatch { reason }
}

const fn indet(reason: PriceWriteIndeterminateReason) -> PriceWriteVerificationClass {
    PriceWriteVerificationClass::IndeterminateNeedsManualCheck {
        reason,
        guidance_key: INDETERMINATE_CHECK_CELL_KEY,
    }
}

async fn run_one(scene: Scene, expected: &ExpectedWrittenCellSpec) -> PriceWriteVerificationClass {
    run_scenes(
        vec![Ok(scene)],
        WriteExecutionSignal::WriteReportedSuccess,
        expected,
    )
    .await
    .classification
}

#[tokio::test]
async fn detects_wrong_row_stale_scene_version_drift_context_mismatch_and_missing_targets() {
    let baseline = mock_erp_scene("", "", 7, "KRW/EA");
    let exp = sample_expected(Some(baseline.clone()));
    let exp_no_base = sample_expected(None);

    // 14800 on B-280 while B-208 is empty or missing -> AppliedToDifferentRow.
    assert_eq!(
        run_one(mock_erp_scene("", "14,800", 7, "KRW/EA"), &exp).await,
        mismatch(PriceWriteMismatchReason::AppliedToDifferentRow)
    );
    let mut row_gone_other = mock_erp_scene("", "14800", 7, "KRW/EA");
    row_gone_other.tables[0].rows.remove(0);
    assert_eq!(
        run_one(row_gone_other, &exp_no_base).await,
        mismatch(PriceWriteMismatchReason::AppliedToDifferentRow)
    );

    // Missing target row/table/doc/cell with no other row in target table holding 14800 -> TargetCellMissingInScene.
    let mut row_gone_none = mock_erp_scene("", "", 7, "KRW/EA");
    row_gone_none.tables[0].rows.remove(0);
    let mut unrelated_tbl = row_gone_none.clone();
    unrelated_tbl.tables.insert(
        0,
        Table {
            id: "summary@1".to_owned(),
            name: "Summary".to_owned(),
            columns: vec![vec!["Price".to_owned()]],
            rows: vec![Row {
                id: "S-1@1".to_owned(),
                cells: vec![plain_cell("14800")],
            }],
        },
    );
    let mut wrong_doc = mock_erp_scene("14800", "", 8, "KRW/EA");
    wrong_doc.document = "mock-erp://other-doc".to_owned();
    let mut no_tables = mock_erp_scene("14800", "", 8, "KRW/EA");
    no_tables.tables.clear();
    let mut missing_cell = mock_erp_scene("14800", "", 8, "KRW/EA");
    missing_cell.tables[0].rows[0].cells[2].id = "OTHER@8/2026-12.confirmed".to_owned();
    let mut budget_suffix = mock_erp_scene("14800", "", 8, "KRW/EA");
    budget_suffix.tables[0].rows[0].cells[2].id = "B-208@8/2026-12.budget".to_owned();

    for scene in [
        row_gone_none,
        unrelated_tbl,
        wrong_doc,
        no_tables,
        missing_cell,
        budget_suffix,
    ] {
        assert_eq!(
            run_one(scene, &exp_no_base).await,
            indet(PriceWriteIndeterminateReason::TargetCellMissingInScene)
        );
    }

    // Stale baseline across all 3 reads -> StalePreWriteSceneOnly.
    let res_stale = run_scenes(
        vec![Ok(baseline); 3],
        WriteExecutionSignal::WriteReportedSuccess,
        &exp,
    )
    .await;
    assert_eq!(
        res_stale.classification,
        indet(PriceWriteIndeterminateReason::StalePreWriteSceneOnly)
    );

    // Version mismatches.
    let bad_row_ver = mock_erp_scene("14800", "", 9, "KRW/EA");
    let mut bad_table_ver = mock_erp_scene("14800", "", 8, "KRW/EA");
    bad_table_ver.tables[0].id = "monthly-prices@4".to_owned();
    let mut split_ver = mock_erp_scene("14800", "", 8, "KRW/EA");
    split_ver.tables[0].rows[0].cells[2].id = "B-208@7/2026-12.confirmed".to_owned();
    let mut missing_cell_ver = mock_erp_scene("14800", "", 8, "KRW/EA");
    missing_cell_ver.tables[0].rows[0].cells[2].id = "B-208@/2026-12.confirmed".to_owned();
    let mut stripped_row_ver = mock_erp_scene("14800", "", 8, "KRW/EA");
    stripped_row_ver.tables[0].rows[0].id = "B-208".to_owned();

    for scene in [
        bad_row_ver,
        bad_table_ver,
        split_ver,
        missing_cell_ver,
        stripped_row_ver,
    ] {
        assert_eq!(
            run_one(scene, &exp_no_base).await,
            mismatch(PriceWriteMismatchReason::TargetVersionMismatch)
        );
    }

    // Unversioned exact IDs pass.
    let mut unver_exp = sample_expected(None);
    unver_exp.row_id = "B-208".to_owned();
    unver_exp.field_id = "B-208/2026-12.confirmed".to_owned();
    let mut unver_scene = mock_erp_scene("14800", "", 8, "KRW/EA");
    unver_scene.tables[0].rows[0].id = "B-208".to_owned();
    unver_scene.tables[0].rows[0].cells[2].id = "B-208/2026-12.confirmed".to_owned();
    let mut unver_bad_cell = unver_scene.clone();
    unver_bad_cell.tables[0].rows[0].cells[2].id = "B-208@8/2026-12.confirmed".to_owned();
    assert_eq!(
        run_one(unver_bad_cell, &unver_exp).await,
        mismatch(PriceWriteMismatchReason::TargetVersionMismatch)
    );
    assert_eq!(
        run_one(unver_scene, &unver_exp).await,
        PriceWriteVerificationClass::MatchedTargetConfirmed {
            user_confirmed: false
        }
    );

    // Context, access, visibility, duplicate-row, blank-item, and ambiguous-format mismatches.
    let wrong_unit = mock_erp_scene("14800", "", 8, "KRW/BOX");
    let mut readonly_cell = mock_erp_scene("14800", "", 8, "KRW/EA");
    readonly_cell.tables[0].rows[0].cells[2].access = Access::ReadOnly;
    let mut hidden_cell = mock_erp_scene("14800", "", 8, "KRW/EA");
    hidden_cell.tables[0].rows[0].cells[2].visible = false;
    let mut duplicate_b208 = mock_erp_scene("14800", "", 8, "KRW/EA");
    duplicate_b208.tables[0].rows[1].cells[0].text = "B-208".to_owned();
    let mut swapped_spot = duplicate_b208.clone();
    swapped_spot.tables[0].rows[0].cells[0].text = "OTHER".to_owned();

    for scene in [
        wrong_unit,
        readonly_cell,
        hidden_cell,
        duplicate_b208,
        swapped_spot,
    ] {
        assert_eq!(
            run_one(scene, &exp_no_base).await,
            mismatch(PriceWriteMismatchReason::ContextOrUnitMismatch)
        );
    }

    let mut blank_item = sample_expected(None);
    blank_item.item_code = "   ".to_owned();
    assert_eq!(
        run_scenes(
            vec![],
            WriteExecutionSignal::WriteReportedSuccess,
            &blank_item
        )
        .await
        .classification,
        mismatch(PriceWriteMismatchReason::ContextOrUnitMismatch)
    );
    assert_eq!(
        run_one(mock_erp_scene("14,80", "", 8, "KRW/EA"), &exp_no_base).await,
        mismatch(PriceWriteMismatchReason::AmbiguousNumberFormat)
    );
}

#[tokio::test]
async fn enforces_exact_latency_ceiling_max_reads_immediate_stop_and_redaction_canaries() {
    let exp = sample_expected(None);

    // 1. Pre-revoked consent / user stop / window close performs 0 reads.
    use PriceWriteIndeterminateReason::{
        PermissionRevokedDuringVerification as PermRevoked,
        StoppedOrWindowClosedDuringVerification as StoppedClosed,
    };
    use PriceWriteReadStopReason as Stop;
    for (stop_reason, expected_indet, expected_superseded) in [
        (Stop::ConsentRevoked, PermRevoked, false),
        (Stop::SessionEnded, PermRevoked, false),
        (Stop::UserStopped, StoppedClosed, false),
        (Stop::WindowClosed, StoppedClosed, true),
        (Stop::GenerationSuperseded, StoppedClosed, true),
    ] {
        let reader = Arc::new(ScriptedTableReader::from_results(vec![Ok(mock_erp_scene(
            "14800", "", 8, "KRW/EA",
        ))]));
        let auth = Arc::new(StubAuthority::allow("sess-14445", 3));
        auth.stop_with(stop_reason);
        let res = PriceWriteRereadVerifier::new(
            reader.clone(),
            auth,
            Arc::new(FakeClock::new(0)),
            PriceWriteRereadConfig::default(),
        )
        .verify_after_write(WriteExecutionSignal::WriteReportedSuccess, &exp)
        .await;
        assert_eq!(reader.calls(), 0);
        assert_eq!(res.superseded_by_user_action, expected_superseded);
        assert_eq!(
            res.allowed_actions.len(),
            if expected_superseded { 0 } else { 2 }
        );
        assert_eq!(
            res.classification,
            PriceWriteVerificationClass::IndeterminateNeedsManualCheck {
                reason: expected_indet,
                guidance_key: INDETERMINATE_CHECK_CELL_KEY
            }
        );
    }

    // 2. User edits cell while read 1 is in flight -> discards stale observation immediately.
    let auth_mid = Arc::new(StubAuthority::allow("sess-14445", 3));
    let auth_mid_c = auth_mid.clone();
    let reader_mid = Arc::new(ScriptedTableReader::with_closures(vec![Box::new(
        move || {
            auth_mid_c.stop_with(PriceWriteReadStopReason::UserEditedAfterWrite);
            Ok(Reading {
                scene: mock_erp_scene("14800", "", 8, "KRW/EA"),
                pointed: None,
            })
        },
    )]));
    let verifier_mid = PriceWriteRereadVerifier::new(
        reader_mid.clone(),
        auth_mid,
        Arc::new(FakeClock::new(100)),
        PriceWriteRereadConfig::default(),
    );
    let res_mid = verifier_mid
        .verify_after_write(WriteExecutionSignal::WriteReportedSuccess, &exp)
        .await;
    assert_eq!(reader_mid.calls(), 1);
    assert!(res_mid.superseded_by_user_action);
    assert!(res_mid.allowed_actions.is_empty());
    assert_eq!(
        verifier_mid.audit_records().last().unwrap().stage,
        PriceWriteVerificationStage::SupersededOrStopped
    );
    assert_eq!(
        verifier_mid
            .funnel_metrics()
            .unobservable_drops
            .get(&StoppedClosed),
        Some(&1)
    );
    assert!(verifier_mid.funnel_metrics().denominators_reconstructible());

    // 3. Exact ceiling boundaries (1750 + 250 == 2000 proceeds; 1751 + 250 == 2001 stops; top-of-loop > 200 stops).
    let tight = PriceWriteRereadConfig {
        max_attempts: 3,
        ceiling_ms: 200,
        retry_interval_ms: 0,
    };
    for (adv_ms, cfg, want_calls, want_matched) in [
        (1_750, PriceWriteRereadConfig::default(), 2, true),
        (1_751, PriceWriteRereadConfig::default(), 1, false),
        (200, tight, 2, true),
        (201, tight, 1, false),
    ] {
        let clk = Arc::new(FakeClock::new(10));
        let clk_c = clk.clone();
        let rdr = Arc::new(ScriptedTableReader::with_closures(vec![
            Box::new(move || {
                clk_c.advance(adv_ms);
                Err(TableReadError::TimedOut)
            }),
            Box::new(|| {
                Ok(Reading {
                    scene: mock_erp_scene("14,800", "", 8, "KRW/EA"),
                    pointed: None,
                })
            }),
        ]));
        let out = PriceWriteRereadVerifier::new(
            rdr.clone(),
            Arc::new(StubAuthority::allow("sess-14445", 3)),
            clk,
            cfg,
        )
        .verify_after_write(WriteExecutionSignal::WriteReportedSuccess, &exp)
        .await;
        assert_eq!(rdr.calls(), want_calls);
        if want_matched {
            assert_eq!(
                out.classification,
                PriceWriteVerificationClass::MatchedTargetConfirmed {
                    user_confirmed: false
                }
            );
        } else {
            assert_eq!(out.elapsed_ms, adv_ms);
            assert_eq!(
                out.classification,
                PriceWriteVerificationClass::IndeterminateNeedsManualCheck {
                    reason: PriceWriteIndeterminateReason::RereadTimedOutOrCeilingReached,
                    guidance_key: INDETERMINATE_CHECK_CELL_KEY,
                }
            );
        }
    }

    // 4. Denominator invariant positive + negative controls and synthetic secret canary redaction checks.
    let mut full = PriceWriteFunnelMetrics {
        approved_count: 14,
        write_attempted_count: 11,
        reread_observable_count: 8,
        target_value_matched_count: 5,
        user_confirmed_count: 2,
        ..Default::default()
    };
    full.pre_write_drops
        .insert(PreWriteDropReason::CancelledBeforeWrite, 3);
    full.unobservable_drops.insert(
        PriceWriteIndeterminateReason::RereadTimedOutOrCeilingReached,
        3,
    );
    full.observable_non_match_drops
        .insert(ObservableDropReason::StillEmptyAfterReportedWrite, 3);
    full.unconfirmed_match_drops
        .insert(UserConfirmationDropReason::DismissedOrStartedOver, 3);
    assert!(full.denominators_reconstructible());
    for mutate in [
        |m: &mut PriceWriteFunnelMetrics| m.approved_count += 1,
        |m: &mut PriceWriteFunnelMetrics| {
            m.approved_count += 1;
            m.write_attempted_count += 1;
        },
        |m: &mut PriceWriteFunnelMetrics| {
            m.approved_count += 1;
            m.write_attempted_count += 1;
            m.reread_observable_count += 1;
        },
        |m: &mut PriceWriteFunnelMetrics| m.user_confirmed_count = 3,
    ] {
        let mut broken = full.clone();
        mutate(&mut broken);
        assert!(!broken.denominators_reconstructible());
    }

    let mut canary_spec = sample_expected(None);
    canary_spec.document = "https://erp.example/table?tok=CANARY_TOKEN_9911".to_owned();
    canary_spec.item_code = "CANARY_ITEM_7788".to_owned();
    canary_spec.expected_unit_price_krw = 98_765;
    let mut canary_scene = mock_erp_scene("98,765", "CANARY_CELL_SECRET", 8, "KRW/EA");
    canary_scene.document.clone_from(&canary_spec.document);
    canary_scene.tables[0].rows[0].cells[0].text = "CANARY_ITEM_7788".to_owned();

    let (canary_v, _) = mk_verifier(vec![Ok(canary_scene)], 0);
    let canary_res = canary_v
        .verify_after_write(WriteExecutionSignal::WriteReportedSuccess, &canary_spec)
        .await;
    let blobs = [
        format!("{canary_spec:?}"),
        serde_json::to_string(&canary_v.audit_records()).unwrap(),
        serde_json::to_string(&canary_v.funnel_metrics()).unwrap(),
        serde_json::to_string(&canary_res).unwrap(),
    ];
    assert!(blobs[0].contains("task-14445-1") && blobs[0].contains("<redacted>"));
    for leak in [
        "CANARY_TOKEN_9911",
        "CANARY_ITEM_7788",
        "CANARY_CELL_SECRET",
        "98765",
        "98,765",
    ] {
        assert!(!blobs.iter().any(|b| b.contains(leak)), "leaked {leak}");
    }
}
