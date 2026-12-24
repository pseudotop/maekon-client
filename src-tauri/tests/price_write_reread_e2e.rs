//! End-to-end post-write independent re-read verification matrix against recorded
//! Windows Edge mock ERP scenes (`scenes.v1.json`) for normal, mismatch, and lost-reply
//! outcomes (#14445, MK-LIVE-02.3).

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use maekon_core::models::gui::price_cell::{Month, Scene, Wanted};
use maekon_core::models::purchase_quote_review::QuantityUnit;
use maekon_core::ports::table_reader::{Reading, TableReadError, TableReader};
use maekon_core::services::price_write_reread::{
    AllowedFollowUpAction, ExpectedWrittenCellSpec, PreWriteDropReason, PriceWriteMismatchReason,
    PriceWriteReadAuthority, PriceWriteReadStopReason, PriceWriteRereadClock,
    PriceWriteRereadConfig, PriceWriteRereadVerifier, PriceWriteUnchangedReason,
    PriceWriteVerificationClass, UserConfirmationDropReason, WriteExecutionSignal,
    INDETERMINATE_CHECK_CELL_KEY,
};

struct DeterministicClock(Mutex<u64>);

#[async_trait]
impl PriceWriteRereadClock for DeterministicClock {
    fn now_ms(&self) -> u64 {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    async fn sleep_ms(&self, duration_ms: u64) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) += duration_ms;
    }
}

struct ActiveSessionAuthority;

impl PriceWriteReadAuthority for ActiveSessionAuthority {
    fn check_read_allowed(
        &self,
        session_id: &str,
        verification_generation: u64,
    ) -> Result<(), PriceWriteReadStopReason> {
        if session_id == "sess-installed-e2e" && verification_generation == 1 {
            Ok(())
        } else {
            Err(PriceWriteReadStopReason::SessionEnded)
        }
    }
}

struct QueuedSceneReader(Mutex<VecDeque<Result<Scene, TableReadError>>>);

impl QueuedSceneReader {
    fn push(&self, items: impl IntoIterator<Item = Result<Scene, TableReadError>>) {
        let mut g = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.clear();
        g.extend(items);
    }
}

#[async_trait]
impl TableReader for QueuedSceneReader {
    async fn read(
        &self,
        _window: u64,
        _pointer: Option<(i32, i32)>,
        _wanted: &Wanted,
    ) -> Result<Reading, TableReadError> {
        let next = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop_front();
        match next {
            Some(Ok(scene)) => Ok(Reading {
                scene,
                pointed: None,
            }),
            Some(Err(err)) => Err(err),
            None => Err(TableReadError::TimedOut),
        }
    }
}

fn load_recorded_scenes() -> Result<BTreeMap<String, Scene>, serde_json::Error> {
    let raw = include_str!("../../crates/maekon-core/tests/fixtures/mock-erp/scenes.v1.json");
    let mut map: BTreeMap<String, Scene> = serde_json::from_str(raw)?;
    for scene in map.values_mut() {
        scene.document = "mock-erp://price-table.v1.html".to_owned();
        scene.dpi = 96;
    }
    Ok(map)
}

fn mutate_field(
    scene: &Scene,
    row_base: &str,
    new_ver: u64,
    field_suffix: &str,
    value: &str,
) -> Scene {
    let mut out = scene.clone();
    for table in &mut out.tables {
        for row in &mut table.rows {
            if row.id.starts_with(&format!("{row_base}@")) {
                row.id = format!("{row_base}@{new_ver}");
                for cell in &mut row.cells {
                    if cell.id.ends_with(field_suffix) {
                        cell.id = format!("{row_base}@{new_ver}/{field_suffix}");
                        cell.text = value.to_owned();
                    }
                }
            }
        }
    }
    out
}

#[derive(Debug, PartialEq, Eq)]
struct InstalledBuildCaseRow {
    case_id: &'static str,
    classification: PriceWriteVerificationClass,
    read_attempts: u8,
    rewrite_attempts: u8,
    auto_rollback_attempts: u8,
    user_confirmed: bool,
}

#[tokio::test]
async fn installed_mock_erp_scenes_verify_normal_mismatch_and_lost_reply_matrix_with_closed_denominators(
) -> Result<(), Box<dyn std::error::Error>> {
    let scenes = load_recorded_scenes()?;
    let ko_base = scenes.get("ko/base").ok_or("missing ko/base")?.clone();
    let en_base = scenes.get("en/base").ok_or("missing en/base")?.clone();
    let en_other_unit = scenes
        .get("en/other_unit")
        .ok_or("missing en/other_unit")?
        .clone();

    let reader = Arc::new(QueuedSceneReader(Mutex::new(VecDeque::new())));
    let clock = Arc::new(DeterministicClock(Mutex::new(10_000)));
    let verifier = PriceWriteRereadVerifier::new(
        reader.clone(),
        Arc::new(ActiveSessionAuthority),
        clock,
        PriceWriteRereadConfig::default(),
    );

    let spec = |task_id: &str, baseline: Scene| ExpectedWrittenCellSpec {
        ephemeral_task_id: task_id.to_owned(),
        session_id: "sess-installed-e2e".to_owned(),
        verification_generation: 1,
        window_handle: 9001,
        document: "mock-erp://price-table.v1.html".to_owned(),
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
        baseline_scene: Some(baseline),
    };

    let mut table_rows = Vec::new();

    // Case 1 (Normal KO delayed render + explicit user confirmation): stale baseline -> KRW won-suffixed 14,800.
    reader.push([
        Ok(ko_base.clone()),
        Ok(mutate_field(
            &ko_base,
            "B-208",
            8,
            "2026-12.confirmed",
            "14,800원",
        )),
    ]);
    let r1 = verifier
        .verify_after_write(
            WriteExecutionSignal::WriteReportedSuccess,
            &spec("e2e-normal-ko", ko_base.clone()),
        )
        .await;
    assert_eq!(
        r1.allowed_actions,
        vec![AllowedFollowUpAction::ConfirmObservedMatch]
    );
    let c1 = verifier.confirm_observed_result("e2e-normal-ko", 1, "sess-installed-e2e");
    table_rows.push(InstalledBuildCaseRow {
        case_id: "NORMAL-KO-CONFIRMED",
        classification: r1.classification,
        read_attempts: r1.read_attempts,
        rewrite_attempts: r1.rewrite_attempts,
        auto_rollback_attempts: r1.auto_rollback_attempts,
        user_confirmed: c1,
    });

    // Case 2 (Normal EN match dismissed without human confirmation): "14800".
    reader.push([Ok(mutate_field(
        &en_base,
        "B-208",
        8,
        "2026-12.confirmed",
        "14800",
    ))]);
    let r2 = verifier
        .verify_after_write(
            WriteExecutionSignal::WriteReportedSuccess,
            &spec("e2e-normal-en-unconfirmed", en_base.clone()),
        )
        .await;
    assert!(verifier.record_unconfirmed_match_drop(
        "e2e-normal-en-unconfirmed",
        1,
        UserConfirmationDropReason::DismissedOrStartedOver,
    ));
    table_rows.push(InstalledBuildCaseRow {
        case_id: "NORMAL-EN-DISMISSED",
        classification: r2.classification,
        read_attempts: r2.read_attempts,
        rewrite_attempts: r2.rewrite_attempts,
        auto_rollback_attempts: r2.auto_rollback_attempts,
        user_confirmed: false,
    });

    // Case 3 (Mismatch - truncated 1480 after reported write success).
    reader.push([Ok(mutate_field(
        &ko_base,
        "B-208",
        8,
        "2026-12.confirmed",
        "1480",
    ))]);
    let r3 = verifier
        .verify_after_write(
            WriteExecutionSignal::WriteReportedSuccess,
            &spec("e2e-mismatch-1480", ko_base.clone()),
        )
        .await;
    table_rows.push(InstalledBuildCaseRow {
        case_id: "MISMATCH-TRUNCATED-1480",
        classification: r3.classification,
        read_attempts: r3.read_attempts,
        rewrite_attempts: r3.rewrite_attempts,
        auto_rollback_attempts: r3.auto_rollback_attempts,
        user_confirmed: false,
    });

    // Case 4 (Mismatch - unit changed to KRW/BOX on target row).
    reader.push([Ok(mutate_field(
        &en_other_unit,
        "B-208",
        8,
        "2026-12.confirmed",
        "14,800",
    ))]);
    let r4 = verifier
        .verify_after_write(
            WriteExecutionSignal::WriteReportedSuccess,
            &spec("e2e-mismatch-unit", en_base.clone()),
        )
        .await;
    table_rows.push(InstalledBuildCaseRow {
        case_id: "MISMATCH-UNIT-BOX",
        classification: r4.classification,
        read_attempts: r4.read_attempts,
        rewrite_attempts: r4.rewrite_attempts,
        auto_rollback_attempts: r4.auto_rollback_attempts,
        user_confirmed: false,
    });

    // Case 5 (Still empty after reported write success).
    let empty_v8 = mutate_field(&ko_base, "B-208", 8, "2026-12.confirmed", "");
    reader.push([Ok(empty_v8.clone()), Ok(empty_v8.clone()), Ok(empty_v8)]);
    let r5 = verifier
        .verify_after_write(
            WriteExecutionSignal::WriteReportedSuccess,
            &spec("e2e-still-empty", ko_base.clone()),
        )
        .await;
    table_rows.push(InstalledBuildCaseRow {
        case_id: "UNCHANGED-STILL-EMPTY",
        classification: r5.classification,
        read_attempts: r5.read_attempts,
        rewrite_attempts: r5.rewrite_attempts,
        auto_rollback_attempts: r5.auto_rollback_attempts,
        user_confirmed: false,
    });

    // Case 6 (Write reply lost + re-read timeout -> IndeterminateNeedsManualCheck).
    reader.push([
        Err(TableReadError::TimedOut),
        Err(TableReadError::TimedOut),
        Err(TableReadError::TimedOut),
    ]);
    let r6 = verifier
        .verify_after_write(
            WriteExecutionSignal::WriteReplyLostOrUncertain,
            &spec("e2e-lost-reply", ko_base.clone()),
        )
        .await;
    table_rows.push(InstalledBuildCaseRow {
        case_id: "LOST-REPLY-INDETERMINATE",
        classification: r6.classification,
        read_attempts: r6.read_attempts,
        rewrite_attempts: r6.rewrite_attempts,
        auto_rollback_attempts: r6.auto_rollback_attempts,
        user_confirmed: false,
    });

    // Case 7 (Cancelled before write -> Unchanged with 0 reads).
    let r7 = verifier
        .verify_after_write(
            WriteExecutionSignal::NotAttempted {
                reason: PreWriteDropReason::CancelledBeforeWrite,
            },
            &spec("e2e-cancelled-prewrite", ko_base),
        )
        .await;
    table_rows.push(InstalledBuildCaseRow {
        case_id: "PREWRITE-CANCELLED",
        classification: r7.classification,
        read_attempts: r7.read_attempts,
        rewrite_attempts: r7.rewrite_attempts,
        auto_rollback_attempts: r7.auto_rollback_attempts,
        user_confirmed: false,
    });

    assert_eq!(
        table_rows,
        vec![
            InstalledBuildCaseRow {
                case_id: "NORMAL-KO-CONFIRMED",
                classification: PriceWriteVerificationClass::MatchedTargetConfirmed {
                    user_confirmed: false,
                },
                read_attempts: 2,
                rewrite_attempts: 0,
                auto_rollback_attempts: 0,
                user_confirmed: true,
            },
            InstalledBuildCaseRow {
                case_id: "NORMAL-EN-DISMISSED",
                classification: PriceWriteVerificationClass::MatchedTargetConfirmed {
                    user_confirmed: false,
                },
                read_attempts: 1,
                rewrite_attempts: 0,
                auto_rollback_attempts: 0,
                user_confirmed: false,
            },
            InstalledBuildCaseRow {
                case_id: "MISMATCH-TRUNCATED-1480",
                classification: PriceWriteVerificationClass::ValueOrContextMismatch {
                    reason: PriceWriteMismatchReason::NumericValueMismatch,
                },
                read_attempts: 1,
                rewrite_attempts: 0,
                auto_rollback_attempts: 0,
                user_confirmed: false,
            },
            InstalledBuildCaseRow {
                case_id: "MISMATCH-UNIT-BOX",
                classification: PriceWriteVerificationClass::ValueOrContextMismatch {
                    reason: PriceWriteMismatchReason::ContextOrUnitMismatch,
                },
                read_attempts: 1,
                rewrite_attempts: 0,
                auto_rollback_attempts: 0,
                user_confirmed: false,
            },
            InstalledBuildCaseRow {
                case_id: "UNCHANGED-STILL-EMPTY",
                classification: PriceWriteVerificationClass::Unchanged {
                    reason: PriceWriteUnchangedReason::StillEmptyAfterReportedWrite,
                },
                read_attempts: 3,
                rewrite_attempts: 0,
                auto_rollback_attempts: 0,
                user_confirmed: false,
            },
            InstalledBuildCaseRow {
                case_id: "LOST-REPLY-INDETERMINATE",
                classification: PriceWriteVerificationClass::IndeterminateNeedsManualCheck {
                    reason: maekon_core::services::price_write_reread::PriceWriteIndeterminateReason::WriteReplyLostAndUnobservable,
                    guidance_key: INDETERMINATE_CHECK_CELL_KEY,
                },
                read_attempts: 3,
                rewrite_attempts: 0,
                auto_rollback_attempts: 0,
                user_confirmed: false,
            },
            InstalledBuildCaseRow {
                case_id: "PREWRITE-CANCELLED",
                classification: PriceWriteVerificationClass::Unchanged {
                    reason: PriceWriteUnchangedReason::WriteNotAttempted(
                        PreWriteDropReason::CancelledBeforeWrite
                    ),
                },
                read_attempts: 0,
                rewrite_attempts: 0,
                auto_rollback_attempts: 0,
                user_confirmed: false,
            },
        ]
    );

    let metrics = verifier.funnel_metrics();
    assert_eq!(metrics.approved_count, 7);
    assert_eq!(metrics.write_attempted_count, 6);
    assert_eq!(metrics.reread_observable_count, 5);
    assert_eq!(metrics.target_value_matched_count, 2);
    assert_eq!(metrics.user_confirmed_count, 1);
    assert!(metrics.denominators_reconstructible());
    Ok(())
}
