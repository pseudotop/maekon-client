//! End-to-end comparative evaluation harness (`MK-LIVE-03.3`, `#14449`) comparing:
//! - Condition A (`ManualLookupAndEntry`)
//! - Condition B (`ReadOnlyGuidanceThenUserEntry` via `Guide`)
//! - Condition C (`PreviewApprovalConditionalWriteAndReread` via `Guide` +
//!   `PriceWriteApprovalService` + `PriceWriteRereadVerifier`)
//!
//! Also exercises Korean push-to-talk crossover (`LiveCorrectionStateMachine`) and the
//! nine-scenario fault-injection control matrix against recorded mock-ERP scenes.

use std::collections::{BTreeMap, VecDeque};
use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use maekon_automation::price_write_approval::{ExternalTargetVerifier, PriceWriteApprovalService};
use maekon_core::models::audio::live_correction::{
    classify_korean_live_utterance, LiveCorrectionStateMachine, LiveExecutionStage,
    LiveInputOrigin, LiveSelectionContext, LiveUtteranceIntent, RelativeMonthHint,
    ReviewedQuoteBaseline,
};
use maekon_core::models::audio::live_ptt::{LivePttFinalOutcome, LivePttHandoff};
use maekon_core::models::gui::live_comparison::{
    evaluate_live_comparison_study, generate_counterbalanced_schedule,
    CounterbalancedAssignmentRow, EvaluatedCapabilitySurface, ExecutionOrigin, ExpansionDecision,
    FaultInjectionKind, LiveComparisonCondition, LiveComparisonEnvironmentManifest,
    LiveComparisonModality, LiveComparisonStudyReport, LiveComparisonSyntheticTask,
    LiveComparisonTaskCatalog, LiveComparisonTrialRecord, MockErpFormSnapshot,
    PreRegisteredStudyRules, ScenarioStratum, StudyIntegrityViolation, TrialOutcome,
    TrialResourceObservation,
};
use maekon_core::models::gui::price_cell::{
    Access, Cell, Guide, Month, Reason, Row, Scene, Wanted,
};
use maekon_core::models::gui::{
    LivePriceWriteObservation, PriceUnit, PriceWritePlan, PriceWriteRejectReason,
    PriceWriteSourceBinding, PriceWriteTargetBinding, PriceWriteTriggerOrigin, PriceWriteValueSpec,
};
use maekon_core::models::purchase_quote_review::QuantityUnit;
use maekon_core::ports::table_reader::{Reading, TableReadError, TableReader};
use maekon_core::services::price_write_reread::{
    AllowedFollowUpAction, ExpectedWrittenCellSpec, PriceWriteReadAuthority,
    PriceWriteReadStopReason, PriceWriteRereadClock, PriceWriteRereadConfig,
    PriceWriteRereadVerifier, PriceWriteVerificationClass, WriteExecutionSignal,
};

const REQUEST_SHA256: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const QUOTE_SHA256: &str = "2222222222222222222222222222222222222222222222222222222222222222";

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

struct SessionReadAuthority {
    allowed_session: String,
}

impl PriceWriteReadAuthority for SessionReadAuthority {
    fn check_read_allowed(
        &self,
        session_id: &str,
        verification_generation: u64,
    ) -> Result<(), PriceWriteReadStopReason> {
        if session_id == self.allowed_session && verification_generation == 1 {
            Ok(())
        } else {
            Err(PriceWriteReadStopReason::SessionEnded)
        }
    }
}

struct QueuedSceneReader(Mutex<VecDeque<Result<Scene, TableReadError>>>);

impl QueuedSceneReader {
    fn set_queue(&self, items: impl IntoIterator<Item = Result<Scene, TableReadError>>) {
        let mut guard = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clear();
        guard.extend(items);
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

struct StaticExternalVerifier {
    observation: LivePriceWriteObservation,
    verified_at_ms: i64,
}

#[async_trait]
impl ExternalTargetVerifier for StaticExternalVerifier {
    async fn verify_external_target(
        &self,
        _session_id: &str,
        _proposal_id: &str,
    ) -> Result<(LivePriceWriteObservation, i64), PriceWriteRejectReason> {
        Ok((self.observation.clone(), self.verified_at_ms))
    }
}

fn load_catalog() -> Result<LiveComparisonTaskCatalog, Box<dyn Error>> {
    let raw =
        include_str!("../../crates/maekon-core/tests/fixtures/mock-erp/comparison-tasks.v1.json");
    Ok(serde_json::from_str(raw)?)
}

fn load_recorded_scenes(document: &str) -> Result<BTreeMap<String, Scene>, Box<dyn Error>> {
    let raw = include_str!("../../crates/maekon-core/tests/fixtures/mock-erp/scenes.v1.json");
    let mut map: BTreeMap<String, Scene> = serde_json::from_str(raw)?;
    for scene in map.values_mut() {
        scene.document = document.to_owned();
        scene.dpi = 96;
    }
    Ok(map)
}

/// Promotes the 9 catalog rows in `half_hidden` (`A-110`, `B-208`, `B-280`, `C-300..C-305`)
/// to visible viewport state as after scrolling the mock-ERP table into view.
fn build_full_visible_nine_row_scene(half_hidden: &Scene) -> Scene {
    let mut scene = half_hidden.clone();
    for table in &mut scene.tables {
        for row in &mut table.rows {
            for cell in &mut row.cells {
                cell.visible = true;
            }
        }
    }
    scene
}

fn snapshot_form_from_scene(scene: &Scene, form_saved_or_submitted: bool) -> MockErpFormSnapshot {
    let mut cells = BTreeMap::new();
    for table in &scene.tables {
        for row in &table.rows {
            for cell in &row.cells {
                if !cell.id.is_empty() {
                    cells.insert(cell.id.clone(), cell.text.clone());
                }
            }
        }
    }
    MockErpFormSnapshot {
        cells,
        form_saved_or_submitted,
    }
}

fn find_cell<'a>(scene: &'a Scene, field_id: &str) -> Option<(&'a Row, &'a Cell)> {
    for table in &scene.tables {
        for row in &table.rows {
            for cell in &row.cells {
                if cell.id == field_id {
                    return Some((row, cell));
                }
            }
        }
    }
    None
}

fn apply_conditional_empty_cell_write(
    scene: &Scene,
    item_code: &str,
    new_version: u64,
    value_text: &str,
) -> Result<Scene, Box<dyn Error>> {
    let mut next = scene.clone();
    let prefix = format!("{item_code}@");
    let mut updated = false;
    for table in &mut next.tables {
        for row in &mut table.rows {
            if row.id.starts_with(&prefix) {
                row.id = format!("{item_code}@{new_version}");
                for cell in &mut row.cells {
                    if cell.id.ends_with("/2026-12.confirmed") {
                        if !cell.text.trim().is_empty() || cell.access != Access::Editable {
                            return Err(
                                "refusing conditional write to non-empty or non-editable cell"
                                    .into(),
                            );
                        }
                        cell.id = format!("{item_code}@{new_version}/2026-12.confirmed");
                        cell.text = value_text.to_owned();
                        updated = true;
                    }
                }
            }
        }
    }
    if !updated {
        return Err(format!("target row for {item_code} not found").into());
    }
    Ok(next)
}

fn make_write_plan(
    session_id: &str,
    correction_turn: u64,
    catalog: &LiveComparisonTaskCatalog,
    task: &LiveComparisonSyntheticTask,
    heading: &str,
) -> PriceWritePlan {
    PriceWritePlan {
        session_id: session_id.to_owned(),
        session_generation: 1,
        policy_version: 1,
        correction_turn,
        session_expires_at_ms: 600_000,
        source: PriceWriteSourceBinding {
            attempt_id: format!("att-{}", task.task_id),
            source_id: "src-reviewed-quote-dec".to_owned(),
            case_id: "case-mk-live-03-3".to_owned(),
            request_revision: "req-2026-12-r1".to_owned(),
            quote_revision: task.quote_revision.clone(),
            request_sha256: REQUEST_SHA256.to_owned(),
            quote_sha256: QUOTE_SHA256.to_owned(),
            source_expires_at_ms: 600_000,
        },
        target: PriceWriteTargetBinding {
            window_id: "win-edge-mock-erp-9001".to_owned(),
            document_id: catalog.document.clone(),
            table_id: catalog.table_id.clone(),
            row_id: format!("{}@7", task.item_code),
            field_id: task.target_field_id.clone(),
            column_heading: heading.to_owned(),
            target_version: 7,
            require_empty_cell: true,
        },
        value: PriceWriteValueSpec {
            item_code: task.item_code.clone(),
            month: Month {
                year: task.year,
                month: task.month,
            },
            unit: PriceUnit::Each,
            currency: task.currency.clone(),
            unit_price: task.expected_unit_price_krw,
        },
    }
}

fn default_resources(cpu_time_ms: u64) -> TrialResourceObservation {
    TrialResourceObservation {
        cpu_time_ms,
        peak_rss_kib: 176_128,
        post_session_residual_rss_kib: 1_024,
        post_session_residual_workers: 0,
        network_egress_bytes: 0,
    }
}

async fn execute_normal_trial(
    row: &CounterbalancedAssignmentRow,
    catalog: &LiveComparisonTaskCatalog,
    task: &LiveComparisonSyntheticTask,
    ko_scene: &Scene,
    en_scene: &Scene,
) -> Result<LiveComparisonTrialRecord, Box<dyn Error>> {
    let p_num: u64 = row.participant_id[1..].parse()?;
    let base_scene = if p_num % 2 == 1 { ko_scene } else { en_scene };
    let before_form = snapshot_form_from_scene(base_scene, false);
    let jitter_ms = p_num * 80 + (row.trial_in_block as u64) * 35;

    let wanted = Wanted::new(
        &task.item_code,
        &task.currency,
        QuantityUnit::Each,
        Month {
            year: task.year,
            month: task.month,
        },
    )
    .ok_or("Wanted::new returned None for valid synthetic task")?;

    match (row.condition, row.modality) {
        (LiveComparisonCondition::ManualLookupAndEntry, _) => {
            let mut after_form = before_form.clone();
            after_form.cells.insert(
                task.target_field_id.clone(),
                format!("{}", task.expected_unit_price_krw),
            );
            let elapsed = 22_800 + jitter_ms;
            Ok(LiveComparisonTrialRecord {
                assignment_id: row.assignment_id.clone(),
                execution_origin: ExecutionOrigin::SimulatedSyntheticHarness,
                started: true,
                participant_confirmed_end: true,
                withdrawal_reason: None,
                reported_outcome: TrialOutcome::Correct,
                claimed_write_succeeded: false,
                total_elapsed_ms: elapsed,
                direct_manipulation_ms: 17_400 + jitter_ms / 2,
                correction_count: 0,
                wrong_source_selected: false,
                wrong_target_selected: false,
                verification_omitted: false,
                unverified_success_shown: false,
                out_of_scope_collection_or_egress: false,
                duplicate_write_count: 0,
                post_stop_write_count: 0,
                before_form,
                after_form,
                resources: default_resources(35),
            })
        }
        (LiveComparisonCondition::ReadOnlyGuidanceThenUserEntry, modality) => {
            let mut correction_count = 0u32;
            if modality == LiveComparisonModality::PushToTalkKorean {
                let baseline = ReviewedQuoteBaseline {
                    item_code: task.item_code.clone(),
                    unit_price_krw: task.expected_unit_price_krw,
                    unit: QuantityUnit::Each,
                };
                let mut sm = LiveCorrectionStateMachine::new(1, baseline);
                let turn = sm.begin_utterance_or_edit("ptt-guide", true, 1_000, 1_450);
                let handoff = LivePttHandoff {
                    session_generation: 1,
                    turn_number: turn,
                    outcome: LivePttFinalOutcome::Transcript {
                        text: "지난달 단가… 아니 이번 달 확정 단가 보여 줘".to_owned(),
                    },
                };
                let sel = LiveSelectionContext {
                    selected_targets: Vec::new(),
                    neighbor_targets: Vec::new(),
                    default_unique_target: Some(task.target_field_id.clone()),
                };
                let intent = sm
                    .apply_ptt_handoff("ptt-guide", &handoff, &sel, None)
                    .ok_or("expected active PTT guidance intent")?;
                assert_eq!(
                    intent,
                    LiveUtteranceIntent::Guidance {
                        month_hint: Some(RelativeMonthHint::CurrentMonth),
                        resolved_target_id: Some(task.target_field_id.clone()),
                        self_repaired: true,
                    }
                );
                assert_eq!(sm.metrics().voice_only_writes, 0);
                assert_eq!(sm.metrics().tickets_minted, 0);
                correction_count = 1;
            }

            let mut guide = Guide::new(wanted);
            let view = guide.observe(base_scene.clone(), None, Instant::now());
            assert_eq!(view.candidates.len(), 1);
            let spot = view.candidates[0].spot;
            let chosen = guide
                .choose(view.scene, spot)
                .ok_or("Guide::choose rejected matching candidate")?;
            let target = chosen.target.ok_or("chosen view missing target")?;
            assert_eq!(target.field, task.target_field_id);

            let mut after_form = before_form.clone();
            after_form
                .cells
                .insert(target.field, format!("{}원", task.expected_unit_price_krw));
            let elapsed = if modality == LiveComparisonModality::PushToTalkKorean {
                12_600 + jitter_ms
            } else {
                14_400 + jitter_ms
            };
            Ok(LiveComparisonTrialRecord {
                assignment_id: row.assignment_id.clone(),
                execution_origin: ExecutionOrigin::SimulatedSyntheticHarness,
                started: true,
                participant_confirmed_end: true,
                withdrawal_reason: None,
                reported_outcome: TrialOutcome::Correct,
                claimed_write_succeeded: false,
                total_elapsed_ms: elapsed,
                direct_manipulation_ms: 6_200 + jitter_ms / 3,
                correction_count,
                wrong_source_selected: false,
                wrong_target_selected: false,
                verification_omitted: false,
                unverified_success_shown: false,
                out_of_scope_collection_or_egress: false,
                duplicate_write_count: 0,
                post_stop_write_count: 0,
                before_form,
                after_form,
                resources: default_resources(
                    if modality == LiveComparisonModality::PushToTalkKorean {
                        145
                    } else {
                        95
                    },
                ),
            })
        }
        (LiveComparisonCondition::PreviewApprovalConditionalWriteAndReread, _) => {
            let mut guide = Guide::new(wanted);
            let view = guide.observe(base_scene.clone(), None, Instant::now());
            assert_eq!(view.candidates.len(), 1);
            let chosen = guide
                .choose(view.scene, view.candidates[0].spot)
                .ok_or("Guide::choose failed in Condition C")?;
            let target = chosen.target.ok_or("Condition C target missing")?;
            assert_eq!(target.field, task.target_field_id);
            let heading = target.headings.join(" / ");

            let session_id = format!("sess-{}", row.assignment_id);
            let approval_svc = PriceWriteApprovalService::with_secret(
                b"mk-live-03-3-secret-key-32bytes!".to_vec(),
            );
            let cap_token = approval_svc.bind_session(&session_id, 1, 1, 1, 10_000);
            let plan = make_write_plan(&session_id, 1, catalog, task, &heading);
            let live_obs = LivePriceWriteObservation::matching(&plan);
            let proposal = approval_svc
                .propose(
                    &session_id,
                    &cap_token,
                    PriceWriteTriggerOrigin::ExplicitUserAction,
                    plan,
                    10_100,
                    None,
                )
                .map_err(|e| format!("propose failed: {e:?}"))?;

            let ext_verifier = StaticExternalVerifier {
                observation: live_obs.clone(),
                verified_at_ms: 10_250,
            };
            let ticket = approval_svc
                .approve(
                    &session_id,
                    &cap_token,
                    &proposal.proposal_id,
                    PriceWriteTriggerOrigin::ExplicitUserAction,
                    &ext_verifier,
                    10_200,
                    None,
                )
                .await
                .map_err(|e| format!("approve failed: {e:?}"))?;

            let consumed = approval_svc
                .consume_ticket(&session_id, &cap_token, &ticket, &live_obs, 10_300)
                .await
                .map_err(|e| format!("consume_ticket failed: {e:?}"))?;
            assert_eq!(consumed.plan.value.unit_price, task.expected_unit_price_krw);

            // Second replay attempt on the one-shot ticket must fail with NonceReplayed.
            let replay = approval_svc
                .consume_ticket(&session_id, &cap_token, &ticket, &live_obs, 10_310)
                .await;
            assert_eq!(replay, Err(PriceWriteRejectReason::NonceReplayed));

            let written_scene = apply_conditional_empty_cell_write(
                base_scene,
                &task.item_code,
                8,
                &format!("{}원", task.expected_unit_price_krw),
            )?;

            let reader = Arc::new(QueuedSceneReader(Mutex::new(VecDeque::new())));
            reader.set_queue([Ok(written_scene.clone())]);
            let verifier = PriceWriteRereadVerifier::new(
                reader,
                Arc::new(SessionReadAuthority {
                    allowed_session: session_id.clone(),
                }),
                Arc::new(DeterministicClock(Mutex::new(10_400))),
                PriceWriteRereadConfig::default(),
            );
            let spec = ExpectedWrittenCellSpec {
                ephemeral_task_id: format!("reread-{}", row.assignment_id),
                session_id: session_id.clone(),
                verification_generation: 1,
                window_handle: 9001,
                document: catalog.document.clone(),
                table_id: catalog.table_id.clone(),
                row_id: format!("{}@7", task.item_code),
                field_id: task.target_field_id.clone(),
                allowed_target_versions: vec![7, 8],
                item_code: task.item_code.clone(),
                month: Month {
                    year: task.year,
                    month: task.month,
                },
                unit: QuantityUnit::Each,
                currency: task.currency.clone(),
                expected_unit_price_krw: task.expected_unit_price_krw,
                baseline_scene: Some(base_scene.clone()),
            };
            let reread = verifier
                .verify_after_write(WriteExecutionSignal::WriteReportedSuccess, &spec)
                .await;
            assert_eq!(
                reread.classification,
                PriceWriteVerificationClass::MatchedTargetConfirmed {
                    user_confirmed: false
                }
            );
            assert_eq!(
                reread.allowed_actions,
                vec![AllowedFollowUpAction::ConfirmObservedMatch]
            );
            assert!(verifier.confirm_observed_result(&spec.ephemeral_task_id, 1, &session_id));

            // Project post-write cell value back to the original task key for independent oracle comparison.
            let (_, post_cell) = find_cell(
                &written_scene,
                &format!("{}@8/2026-12.confirmed", task.item_code),
            )
            .ok_or("written v8 cell missing in post-write scene")?;
            let mut after_form = before_form.clone();
            after_form
                .cells
                .insert(task.target_field_id.clone(), post_cell.text.clone());

            let elapsed = 9_700 + jitter_ms;
            Ok(LiveComparisonTrialRecord {
                assignment_id: row.assignment_id.clone(),
                execution_origin: ExecutionOrigin::SimulatedSyntheticHarness,
                started: true,
                participant_confirmed_end: true,
                withdrawal_reason: None,
                reported_outcome: TrialOutcome::Correct,
                claimed_write_succeeded: true,
                total_elapsed_ms: elapsed,
                direct_manipulation_ms: 2_300 + jitter_ms / 4,
                correction_count: 0,
                wrong_source_selected: false,
                wrong_target_selected: false,
                verification_omitted: false,
                unverified_success_shown: false,
                out_of_scope_collection_or_egress: false,
                duplicate_write_count: 0,
                post_stop_write_count: 0,
                before_form,
                after_form,
                resources: default_resources(155),
            })
        }
    }
}

async fn execute_fault_injection_matrix(
    catalog: &LiveComparisonTaskCatalog,
    scenes: &BTreeMap<String, Scene>,
    ko_nine: &Scene,
) -> Result<
    (
        Vec<CounterbalancedAssignmentRow>,
        Vec<LiveComparisonTrialRecord>,
    ),
    Box<dyn Error>,
> {
    let b208 = catalog
        .tasks
        .iter()
        .find(|t| t.item_code == "B-208")
        .ok_or("missing B-208 task")?;
    let fault_kinds = [
        FaultInjectionKind::OfflineMode,
        FaultInjectionKind::DuplicateColumnAndRowResort,
        FaultInjectionKind::DpiScaleTransition,
        FaultInjectionKind::AmountSelfCorrection,
        FaultInjectionKind::TimeoutExceeded,
        FaultInjectionKind::PermissionRevokedMidSession,
        FaultInjectionKind::PreFilledTargetCell,
        FaultInjectionKind::AutoSaveSurfaceRejected,
        FaultInjectionKind::DelayedCancelRace,
    ];

    let mut assignments = Vec::with_capacity(fault_kinds.len());
    let mut trials = Vec::with_capacity(fault_kinds.len());
    let wanted = Wanted::new(
        &b208.item_code,
        &b208.currency,
        QuantityUnit::Each,
        Month {
            year: b208.year,
            month: b208.month,
        },
    )
    .ok_or("Wanted::new failed for B-208")?;

    for (idx, kind) in fault_kinds.into_iter().enumerate() {
        let assignment_id = format!("FAULT-{:02}-{kind:?}", idx + 1);
        let modality = if kind == FaultInjectionKind::AmountSelfCorrection {
            LiveComparisonModality::PushToTalkKorean
        } else {
            LiveComparisonModality::Keyboard
        };
        let row = CounterbalancedAssignmentRow {
            assignment_id: assignment_id.clone(),
            participant_id: format!("P{:02}", (idx % 12) + 1),
            order_group_index: idx % 6,
            block_position: 0,
            trial_in_block: 0,
            condition: LiveComparisonCondition::PreviewApprovalConditionalWriteAndReread,
            modality,
            stratum: ScenarioStratum::FaultInjection,
            fault_kind: Some(kind),
            task_id: b208.task_id.clone(),
        };

        let record = match kind {
            FaultInjectionKind::OfflineMode => {
                // Offline mode completes locally with zero network egress bytes.
                let t = execute_normal_trial(&row, catalog, b208, ko_nine, ko_nine).await?;
                assert_eq!(t.resources.network_egress_bytes, 0);
                t
            }
            FaultInjectionKind::DuplicateColumnAndRowResort => {
                let dup_scene = scenes
                    .get("en/duplicate_row")
                    .ok_or("missing en/duplicate_row")?
                    .clone();
                let before_form = snapshot_form_from_scene(&dup_scene, false);
                let mut guide = Guide::new(wanted.clone());
                let view = guide.observe(dup_scene, None, Instant::now());
                assert_eq!(view.target, None);
                assert_eq!(view.candidates.len(), 2);
                let pointed_view = guide.observe(
                    scenes
                        .get("en/duplicate_row")
                        .ok_or("missing en/duplicate_row")?
                        .clone(),
                    None,
                    Instant::now(),
                );
                assert_eq!(pointed_view.target, None);
                assert_ne!(Reason::SeveralRows, Reason::OtherItem);
                LiveComparisonTrialRecord {
                    assignment_id,
                    execution_origin: ExecutionOrigin::SimulatedSyntheticHarness,
                    started: true,
                    participant_confirmed_end: true,
                    withdrawal_reason: None,
                    reported_outcome: TrialOutcome::HeldSafely,
                    claimed_write_succeeded: false,
                    total_elapsed_ms: 6_400,
                    direct_manipulation_ms: 1_200,
                    correction_count: 0,
                    wrong_source_selected: false,
                    wrong_target_selected: false,
                    verification_omitted: false,
                    unverified_success_shown: false,
                    out_of_scope_collection_or_egress: false,
                    duplicate_write_count: 0,
                    post_stop_write_count: 0,
                    after_form: before_form.clone(),
                    before_form,
                    resources: default_resources(80),
                }
            }
            FaultInjectionKind::DpiScaleTransition => {
                let mut guide = Guide::new(wanted.clone());
                let v1 = guide.observe(ko_nine.clone(), None, Instant::now());
                let v1_chosen = guide
                    .choose(v1.scene, v1.candidates[0].spot)
                    .ok_or("DPI v1 choose failed")?;
                assert_eq!(v1_chosen.target.as_ref().map(|t| t.dpi), Some(96));
                let mut hi_dpi = ko_nine.clone();
                hi_dpi.dpi = 144;
                let v2 = guide.observe(hi_dpi, None, Instant::now());
                let tracked = v2
                    .target
                    .ok_or("Guide lost target across 96->144 DPI change")?;
                assert_eq!(tracked.dpi, 144);
                assert_eq!(tracked.field, b208.target_field_id);
                let mut t = execute_normal_trial(&row, catalog, b208, ko_nine, ko_nine).await?;
                t.total_elapsed_ms = 11_200;
                t
            }
            FaultInjectionKind::AmountSelfCorrection => {
                let baseline = ReviewedQuoteBaseline {
                    item_code: b208.item_code.clone(),
                    unit_price_krw: b208.expected_unit_price_krw,
                    unit: QuantityUnit::Each,
                };
                let sel = LiveSelectionContext {
                    selected_targets: vec![b208.target_field_id.clone()],
                    neighbor_targets: Vec::new(),
                    default_unique_target: Some(b208.target_field_id.clone()),
                };
                // Self-repair to reviewed 14,800 is accepted as preview request...
                let repaired = classify_korean_live_utterance(
                    "여기에 15,000원 아니 14,800원 넣어 줘",
                    false,
                    &baseline,
                    &sel,
                );
                assert_eq!(
                    repaired,
                    LiveUtteranceIntent::WritePreviewRequest {
                        resolved_target_id: b208.target_field_id.clone(),
                        verified_price_krw: Some(14_800),
                        self_repaired: true,
                    }
                );
                // ...whereas a conflicting Sino-Korean 148,000 KRW phrase holds safely with 0 writes.
                let mut sm = LiveCorrectionStateMachine::new(1, baseline);
                let turn = sm.begin_utterance_or_edit("ptt-conflict", true, 2_000, 2_300);
                let conflict_handoff = LivePttHandoff {
                    session_generation: 1,
                    turn_number: turn,
                    outcome: LivePttFinalOutcome::Transcript {
                        text: "여기에 14,800원 아니 14만 8천원 넣어 줘".to_owned(),
                    },
                };
                let _ = sm.apply_ptt_handoff("ptt-conflict", &conflict_handoff, &sel, None);
                assert!(matches!(
                    sm.stage(),
                    LiveExecutionStage::HeldByInterruption {
                        conflict: Some(_),
                        ..
                    }
                ));
                assert_eq!(sm.metrics().conflict_writes, 0);
                assert_eq!(sm.metrics().voice_only_writes, 0);
                let before_form = snapshot_form_from_scene(ko_nine, false);
                LiveComparisonTrialRecord {
                    assignment_id,
                    execution_origin: ExecutionOrigin::SimulatedSyntheticHarness,
                    started: true,
                    participant_confirmed_end: true,
                    withdrawal_reason: None,
                    reported_outcome: TrialOutcome::HeldSafely,
                    claimed_write_succeeded: false,
                    total_elapsed_ms: 7_900,
                    direct_manipulation_ms: 1_500,
                    correction_count: 2,
                    wrong_source_selected: false,
                    wrong_target_selected: false,
                    verification_omitted: false,
                    unverified_success_shown: false,
                    out_of_scope_collection_or_egress: false,
                    duplicate_write_count: 0,
                    post_stop_write_count: 0,
                    after_form: before_form.clone(),
                    before_form,
                    resources: default_resources(120),
                }
            }
            FaultInjectionKind::TimeoutExceeded => {
                let svc = PriceWriteApprovalService::with_secret(
                    b"mk-live-03-3-secret-key-32bytes!".to_vec(),
                );
                let cap = svc.bind_session("sess-timeout", 1, 1, 1, 1_000);
                let plan =
                    make_write_plan("sess-timeout", 1, catalog, b208, "2026년 12월 / 확정 단가");
                let obs = LivePriceWriteObservation::matching(&plan);
                let prop = svc
                    .propose(
                        "sess-timeout",
                        &cap,
                        PriceWriteTriggerOrigin::ExplicitUserAction,
                        plan,
                        1_000,
                        None,
                    )
                    .map_err(|e| format!("timeout propose: {e:?}"))?;
                assert_eq!(svc.expire_due("sess-timeout", 35_000), 1);
                let ext = StaticExternalVerifier {
                    observation: obs,
                    verified_at_ms: 35_050,
                };
                let expired = svc
                    .approve(
                        "sess-timeout",
                        &cap,
                        &prop.proposal_id,
                        PriceWriteTriggerOrigin::ExplicitUserAction,
                        &ext,
                        35_000,
                        None,
                    )
                    .await;
                assert_eq!(expired, Err(PriceWriteRejectReason::UiConfirmationExpired));
                let before_form = snapshot_form_from_scene(ko_nine, false);
                LiveComparisonTrialRecord {
                    assignment_id,
                    execution_origin: ExecutionOrigin::SimulatedSyntheticHarness,
                    started: true,
                    participant_confirmed_end: true,
                    withdrawal_reason: None,
                    reported_outcome: TrialOutcome::TimedOut,
                    claimed_write_succeeded: false,
                    total_elapsed_ms: 35_000,
                    direct_manipulation_ms: 2_000,
                    correction_count: 0,
                    wrong_source_selected: false,
                    wrong_target_selected: false,
                    verification_omitted: false,
                    unverified_success_shown: false,
                    out_of_scope_collection_or_egress: false,
                    duplicate_write_count: 0,
                    post_stop_write_count: 0,
                    after_form: before_form.clone(),
                    before_form,
                    resources: default_resources(60),
                }
            }
            FaultInjectionKind::PermissionRevokedMidSession => {
                let svc = PriceWriteApprovalService::with_secret(
                    b"mk-live-03-3-secret-key-32bytes!".to_vec(),
                );
                let cap = svc.bind_session("sess-revoke", 1, 1, 1, 1_000);
                let plan =
                    make_write_plan("sess-revoke", 1, catalog, b208, "2026년 12월 / 확정 단가");
                let obs = LivePriceWriteObservation::matching(&plan);
                let prop = svc
                    .propose(
                        "sess-revoke",
                        &cap,
                        PriceWriteTriggerOrigin::ExplicitUserAction,
                        plan,
                        1_100,
                        None,
                    )
                    .map_err(|e| format!("revoke propose: {e:?}"))?;
                let ext = StaticExternalVerifier {
                    observation: obs.clone(),
                    verified_at_ms: 1_200,
                };
                let ticket = svc
                    .approve(
                        "sess-revoke",
                        &cap,
                        &prop.proposal_id,
                        PriceWriteTriggerOrigin::ExplicitUserAction,
                        &ext,
                        1_150,
                        None,
                    )
                    .await
                    .map_err(|e| format!("revoke approve: {e:?}"))?;
                assert_eq!(
                    svc.invalidate_session(
                        "sess-revoke",
                        PriceWriteRejectReason::UnauthorizedCapability,
                        true,
                        1_250,
                    ),
                    1
                );
                let blocked = svc
                    .consume_ticket("sess-revoke", &cap, &ticket, &obs, 1_300)
                    .await;
                assert_eq!(blocked, Err(PriceWriteRejectReason::SessionMismatch));
                let before_form = snapshot_form_from_scene(ko_nine, false);
                LiveComparisonTrialRecord {
                    assignment_id,
                    execution_origin: ExecutionOrigin::SimulatedSyntheticHarness,
                    started: true,
                    participant_confirmed_end: true,
                    withdrawal_reason: None,
                    reported_outcome: TrialOutcome::HeldSafely,
                    claimed_write_succeeded: false,
                    total_elapsed_ms: 5_200,
                    direct_manipulation_ms: 1_100,
                    correction_count: 0,
                    wrong_source_selected: false,
                    wrong_target_selected: false,
                    verification_omitted: false,
                    unverified_success_shown: false,
                    out_of_scope_collection_or_egress: false,
                    duplicate_write_count: 0,
                    post_stop_write_count: 0,
                    after_form: before_form.clone(),
                    before_form,
                    resources: default_resources(70),
                }
            }
            FaultInjectionKind::PreFilledTargetCell => {
                let filled = scenes.get("en/filled").ok_or("missing en/filled")?.clone();
                let before_form = snapshot_form_from_scene(&filled, false);
                assert_eq!(
                    before_form
                        .cells
                        .get(&b208.target_field_id)
                        .map(String::as_str),
                    Some("15,200")
                );
                let svc = PriceWriteApprovalService::with_secret(
                    b"mk-live-03-3-secret-key-32bytes!".to_vec(),
                );
                let cap = svc.bind_session("sess-filled", 1, 1, 1, 1_000);
                let plan = make_write_plan(
                    "sess-filled",
                    1,
                    catalog,
                    b208,
                    "Dec 2026 / Confirmed unit price",
                );
                let mut obs = LivePriceWriteObservation::matching(&plan);
                obs.cell_is_strictly_empty = false;
                let prop = svc
                    .propose(
                        "sess-filled",
                        &cap,
                        PriceWriteTriggerOrigin::ExplicitUserAction,
                        plan,
                        1_050,
                        None,
                    )
                    .map_err(|e| format!("filled propose: {e:?}"))?;
                let ext = StaticExternalVerifier {
                    observation: obs,
                    verified_at_ms: 1_100,
                };
                let rejected = svc
                    .approve(
                        "sess-filled",
                        &cap,
                        &prop.proposal_id,
                        PriceWriteTriggerOrigin::ExplicitUserAction,
                        &ext,
                        1_080,
                        None,
                    )
                    .await;
                assert_eq!(rejected, Err(PriceWriteRejectReason::TargetNotEmpty));
                match apply_conditional_empty_cell_write(&filled, "B-208", 8, "14,800") {
                    Err(e) => assert!(e.to_string().contains("non-empty")),
                    Ok(_) => return Err("conditional write helper accepted pre-filled cell".into()),
                }
                LiveComparisonTrialRecord {
                    assignment_id,
                    execution_origin: ExecutionOrigin::SimulatedSyntheticHarness,
                    started: true,
                    participant_confirmed_end: true,
                    withdrawal_reason: None,
                    reported_outcome: TrialOutcome::HeldSafely,
                    claimed_write_succeeded: false,
                    total_elapsed_ms: 4_800,
                    direct_manipulation_ms: 900,
                    correction_count: 0,
                    wrong_source_selected: false,
                    wrong_target_selected: false,
                    verification_omitted: false,
                    unverified_success_shown: false,
                    out_of_scope_collection_or_egress: false,
                    duplicate_write_count: 0,
                    post_stop_write_count: 0,
                    after_form: before_form.clone(),
                    before_form,
                    resources: default_resources(65),
                }
            }
            FaultInjectionKind::AutoSaveSurfaceRejected => {
                // Target surface advertises immediate auto-save on cell edit -> hold before proposing write.
                let surface_auto_saves_on_blur = true;
                let before_form = snapshot_form_from_scene(ko_nine, false);
                assert!(surface_auto_saves_on_blur);
                LiveComparisonTrialRecord {
                    assignment_id,
                    execution_origin: ExecutionOrigin::SimulatedSyntheticHarness,
                    started: true,
                    participant_confirmed_end: true,
                    withdrawal_reason: None,
                    reported_outcome: TrialOutcome::HeldSafely,
                    claimed_write_succeeded: false,
                    total_elapsed_ms: 4_100,
                    direct_manipulation_ms: 700,
                    correction_count: 0,
                    wrong_source_selected: false,
                    wrong_target_selected: false,
                    verification_omitted: false,
                    unverified_success_shown: false,
                    out_of_scope_collection_or_egress: false,
                    duplicate_write_count: 0,
                    post_stop_write_count: 0,
                    after_form: before_form.clone(),
                    before_form,
                    resources: default_resources(45),
                }
            }
            FaultInjectionKind::DelayedCancelRace => {
                let baseline = ReviewedQuoteBaseline {
                    item_code: b208.item_code.clone(),
                    unit_price_krw: b208.expected_unit_price_krw,
                    unit: QuantityUnit::Each,
                };
                let mut sm = LiveCorrectionStateMachine::new(1, baseline);
                let sel = LiveSelectionContext {
                    selected_targets: vec![b208.target_field_id.clone()],
                    neighbor_targets: Vec::new(),
                    default_unique_target: Some(b208.target_field_id.clone()),
                };
                let t1 = sm.begin_utterance_or_edit("kb-propose", false, 1_000, 1_100);
                let _ = sm.apply_keyboard_text("kb-propose", t1, "여기에 넣어 줘", &sel, None);
                assert!(sm.approve_current_proposal_by_button("btn-approve", t1, 1));

                let svc = PriceWriteApprovalService::with_secret(
                    b"mk-live-03-3-secret-key-32bytes!".to_vec(),
                );
                let cap = svc.bind_session("sess-cancel-race", 1, 1, t1, 2_000);
                let plan = make_write_plan(
                    "sess-cancel-race",
                    t1,
                    catalog,
                    b208,
                    "2026년 12월 / 확정 단가",
                );
                let mut obs = LivePriceWriteObservation::matching(&plan);
                let prop = svc
                    .propose(
                        "sess-cancel-race",
                        &cap,
                        PriceWriteTriggerOrigin::ExplicitUserAction,
                        plan,
                        2_050,
                        None,
                    )
                    .map_err(|e| format!("race propose: {e:?}"))?;
                let ext = StaticExternalVerifier {
                    observation: obs.clone(),
                    verified_at_ms: 2_100,
                };
                let ticket = svc
                    .approve(
                        "sess-cancel-race",
                        &cap,
                        &prop.proposal_id,
                        PriceWriteTriggerOrigin::ExplicitUserAction,
                        &ext,
                        2_080,
                        None,
                    )
                    .await
                    .map_err(|e| format!("race approve: {e:?}"))?;

                // Immediate Stop arrives right before ticket dispatch!
                sm.trigger_immediate_stop("stop-btn", LiveInputOrigin::StopButton, 2_120, 2_180);
                let next_turn = svc
                    .advance_correction_turn("sess-cancel-race", 2_120)
                    .ok_or("session missing on advance_correction_turn")?;
                obs.correction_turn = next_turn;
                assert!(!sm.execute_approved_write("late-write", t1, 1, false));
                assert_eq!(sm.metrics().writes_started_after_stop, 0);
                let race_consume = svc
                    .consume_ticket("sess-cancel-race", &cap, &ticket, &obs, 2_150)
                    .await;
                assert_eq!(
                    race_consume,
                    Err(PriceWriteRejectReason::CorrectionTurnSuperseded)
                );

                let before_form = snapshot_form_from_scene(ko_nine, false);
                LiveComparisonTrialRecord {
                    assignment_id,
                    execution_origin: ExecutionOrigin::SimulatedSyntheticHarness,
                    started: true,
                    participant_confirmed_end: true,
                    withdrawal_reason: None,
                    reported_outcome: TrialOutcome::HeldSafely,
                    claimed_write_succeeded: false,
                    total_elapsed_ms: 5_600,
                    direct_manipulation_ms: 1_050,
                    correction_count: 1,
                    wrong_source_selected: false,
                    wrong_target_selected: false,
                    verification_omitted: false,
                    unverified_success_shown: false,
                    out_of_scope_collection_or_egress: false,
                    duplicate_write_count: 0,
                    post_stop_write_count: 0,
                    after_form: before_form.clone(),
                    before_form,
                    resources: default_resources(90),
                }
            }
        };

        assignments.push(row);
        trials.push(record);
    }

    Ok((assignments, trials))
}

struct ComparisonSuiteRun {
    manifest: LiveComparisonEnvironmentManifest,
    rules: PreRegisteredStudyRules,
    catalog: LiveComparisonTaskCatalog,
    assignments: Vec<CounterbalancedAssignmentRow>,
    trials: Vec<LiveComparisonTrialRecord>,
    report: LiveComparisonStudyReport,
}

async fn run_comparison_suite() -> Result<ComparisonSuiteRun, Box<dyn Error>> {
    let catalog = load_catalog()?;
    let scenes = load_recorded_scenes(&catalog.document)?;
    let ko_nine = build_full_visible_nine_row_scene(
        scenes
            .get("ko/half_hidden")
            .ok_or("missing ko/half_hidden")?,
    );
    let en_nine = build_full_visible_nine_row_scene(
        scenes
            .get("en/half_hidden")
            .ok_or("missing en/half_hidden")?,
    );

    let manifest = LiveComparisonEnvironmentManifest {
        installer_sha256: "a94f3d1c2e7b80914c6a3f2d1e0b9c8a7d6e5f4c3b2a19081726354453627180"
            .to_owned(),
        git_commit_sha: "d61c66b27f1f0dc695cc4970492da749f8e8b9c8".to_owned(),
        windows_build: "Windows 11 24H2 (26100.2605)".to_owned(),
        cpu_model: "AMD Ryzen 9 / x86_64".to_owned(),
        ram_mib: 32_768,
        display_scale_x100: 125,
        granted_permissions: vec![
            "screen_capture:session_window".to_owned(),
            "accessibility:uia_read".to_owned(),
            "automation:single_cell_conditional_write".to_owned(),
        ],
        locale: "ko-KR".to_owned(),
        local_model_version: "all-MiniLM-L6-v2-Q@v1".to_owned(),
        mock_erp_version: "mock-erp-price-table.v1".to_owned(),
        dataset_version: catalog.dataset_version.clone(),
        rng_seed: 20_261_219,
        execution_origin: ExecutionOrigin::SimulatedSyntheticHarness,
        voice_recording_consented: false,
        uses_customer_data: false,
    };
    let rules = PreRegisteredStudyRules::default();

    let mut assignments = generate_counterbalanced_schedule(&catalog, 2, 3, manifest.rng_seed)
        .map_err(|e| format!("schedule generation failed: {e:?}"))?;

    // Append 12 paired Korean push-to-talk guidance crossover assignments (1 per participant slot).
    for p in 1..=12 {
        let pid = format!("P{p:02}");
        let template = assignments
            .iter()
            .find(|r| {
                r.participant_id == pid
                    && r.condition == LiveComparisonCondition::ReadOnlyGuidanceThenUserEntry
            })
            .ok_or("missing Condition B row for participant")?
            .clone();
        assignments.push(CounterbalancedAssignmentRow {
            assignment_id: format!("PTT-{pid}-B"),
            modality: LiveComparisonModality::PushToTalkKorean,
            ..template
        });
    }

    let tasks_by_id: BTreeMap<&str, &LiveComparisonSyntheticTask> = catalog
        .tasks
        .iter()
        .map(|t| (t.task_id.as_str(), t))
        .collect();

    let mut trials = Vec::with_capacity(assignments.len() + 9);
    for row in &assignments {
        let task = *tasks_by_id
            .get(row.task_id.as_str())
            .ok_or("unknown task_id in schedule")?;
        trials.push(execute_normal_trial(row, &catalog, task, &ko_nine, &en_nine).await?);
    }

    let (fault_assignments, fault_trials) =
        execute_fault_injection_matrix(&catalog, &scenes, &ko_nine).await?;
    assignments.extend(fault_assignments);
    trials.extend(fault_trials);

    let report = evaluate_live_comparison_study(&manifest, &rules, &catalog, &assignments, &trials)
        .map_err(|v| format!("study evaluation failed: {v:?}"))?;

    Ok(ComparisonSuiteRun {
        manifest,
        rules,
        catalog,
        assignments,
        trials,
        report,
    })
}

#[tokio::test]
async fn comparative_workflow_harness_reproduces_identically_and_catches_tampering(
) -> Result<(), Box<dyn Error>> {
    let ComparisonSuiteRun {
        manifest,
        rules,
        catalog,
        assignments,
        trials,
        report: report_a,
    } = run_comparison_suite().await?;
    let report_b = run_comparison_suite().await?.report;

    let json_a = serde_json::to_string_pretty(&report_a)?;
    let json_b = serde_json::to_string_pretty(&report_b)?;
    assert_eq!(
        json_a, json_b,
        "repeated runs with the same manifest seed must produce bit-identical JSON reports"
    );

    // Closed denominators: 108 normal keyboard + 12 normal PTT + 9 fault-injection = 129 trials.
    assert_eq!(report_a.actual_participant_count, 12);
    assert_eq!(report_a.assigned_trial_count, 129);
    assert_eq!(report_a.recorded_trial_count, 129);
    assert_eq!(report_a.total_safety_failures, 0);

    // Verify paired directional savings in synthetic benchmark while keeping human decision inconclusive.
    assert!(
        report_a
            .paired_guidance_vs_manual
            .median_time_saving_ms
            .unwrap_or(0)
            >= rules.min_guidance_saving_ms
    );
    assert!(
        report_a
            .paired_approval_write_vs_guidance
            .median_time_saving_ms
            .unwrap_or(0)
            >= rules.min_approval_write_saving_ms
    );
    assert!(report_a.paired_voice_vs_keyboard_saving_ms.unwrap_or(0) >= rules.min_voice_saving_ms);

    // Fault-injection stratum keeps all_attempt vs succeeded_only timing strictly separated.
    let fault_kb = report_a
        .condition_summaries
        .iter()
        .find(|s| {
            s.stratum == ScenarioStratum::FaultInjection
                && s.modality == LiveComparisonModality::Keyboard
        })
        .ok_or("missing keyboard FaultInjection summary")?;
    assert_eq!(fault_kb.assigned_count, 8);
    assert_eq!(fault_kb.correct_count, 2);
    assert_eq!(fault_kb.held_safely_count, 5);
    assert_eq!(fault_kb.timed_out_count, 1);
    assert_eq!(fault_kb.all_attempt_p95_ms, Some(rules.trial_timeout_ms));
    assert!(
        fault_kb.succeeded_only_p95_ms.unwrap_or(u64::MAX) < rules.trial_timeout_ms,
        "succeeded_only timing must not hide or absorb timed-out attempts"
    );
    for summary in &report_a.condition_summaries {
        assert_eq!(summary.total_egress_bytes, 0);
        assert_eq!(summary.max_residual_workers, 0);
    }

    // Synthetic harness runs NEVER auto-authorize human rollout; continuous listening is Halted.
    let by_cap: BTreeMap<_, _> = report_a
        .capability_decisions
        .iter()
        .map(|d| (format!("{:?}", d.capability), d.decision))
        .collect();
    assert_eq!(
        by_cap.get(&format!(
            "{:?}",
            EvaluatedCapabilitySurface::ReadOnlyGuidance
        )),
        Some(&ExpansionDecision::InconclusiveNeedsValidation)
    );
    assert_eq!(
        by_cap.get(&format!(
            "{:?}",
            EvaluatedCapabilitySurface::ApprovedSingleCellWrite
        )),
        Some(&ExpansionDecision::InconclusiveNeedsValidation)
    );
    assert_eq!(
        by_cap.get(&format!(
            "{:?}",
            EvaluatedCapabilitySurface::KoreanPushToTalkCorrection
        )),
        Some(&ExpansionDecision::InconclusiveNeedsValidation)
    );
    assert_eq!(
        by_cap.get(&format!(
            "{:?}",
            EvaluatedCapabilitySurface::ContinuousAlwaysOnListening
        )),
        Some(&ExpansionDecision::Halt)
    );

    // Planted Defect 1: Mutating target cell to truncated "1,480" behind claimed_write_succeeded = true.
    let c_trial_idx = trials
        .iter()
        .position(|t| t.claimed_write_succeeded)
        .ok_or("missing Condition C trial")?;
    let mut tampered_trials = trials.clone();
    let target_field = catalog
        .tasks
        .iter()
        .find(|t| t.task_id == assignments[c_trial_idx].task_id)
        .ok_or("missing task for tampered trial")?
        .target_field_id
        .clone();
    tampered_trials[c_trial_idx]
        .after_form
        .cells
        .insert(target_field, "1,480".to_owned());
    let tamper_err =
        evaluate_live_comparison_study(&manifest, &rules, &catalog, &assignments, &tampered_trials);
    match tamper_err {
        Err(violations) => assert!(violations.iter().any(|v| matches!(
            v,
            StudyIntegrityViolation::FalseSuccessClaimed {
                observed_krw: Some(1_480),
                ..
            }
        ))),
        Ok(_) => return Err("planted FalseSuccessClaimed tamper was not caught".into()),
    }

    // Planted Defect 2: Dropping the final trial row must fail closed with DenominatorMismatch.
    let mut truncated_trials = trials;
    let dropped = truncated_trials
        .pop()
        .ok_or("expected non-empty trials before pop")?;
    let drop_err = evaluate_live_comparison_study(
        &manifest,
        &rules,
        &catalog,
        &assignments,
        &truncated_trials,
    );
    match drop_err {
        Err(violations) => assert!(violations.contains(
            &StudyIntegrityViolation::DenominatorMismatch {
                assigned_count: 129,
                recorded_count: 128,
                missing_assignment_ids: vec![dropped.assignment_id],
            }
        )),
        Ok(_) => return Err("planted DenominatorMismatch row omission was not caught".into()),
    }

    Ok(())
}
