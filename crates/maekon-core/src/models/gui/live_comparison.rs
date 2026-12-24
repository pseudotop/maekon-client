//! Comparative workflow evaluation contract for `MK-LIVE-03.3` (#14449).
//! Compares Condition A (`ManualLookupAndEntry`), Condition B (`ReadOnlyGuidanceThenUserEntry`),
//! and Condition C (`PreviewApprovalConditionalWriteAndReread`) against an independent mock-ERP
//! oracle with closed denominators, fault-injection separation, and zero-tolerance safety halts.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use EvaluatedCapabilitySurface::{
    ApprovedSingleCellWrite as CapWrite, ContinuousAlwaysOnListening as CapAmbient,
    KoreanPushToTalkCorrection as CapVoice, ReadOnlyGuidance as CapGuide,
};
use ExpansionDecision::{Halt, InconclusiveNeedsValidation as Inconclusive, Restrict, Retain};
use LiveComparisonCondition::{
    ManualLookupAndEntry as CondA, PreviewApprovalConditionalWriteAndReread as CondC,
    ReadOnlyGuidanceThenUserEntry as CondB,
};
use StudyIntegrityViolation as Violation;

pub const LIVE_COMPARISON_CATALOG_SCHEMA_VERSION: &str =
    "automation.gui.live_workflow_comparison_catalog.v1";
pub const LIVE_COMPARISON_REPORT_SCHEMA_VERSION: &str =
    "automation.gui.live_workflow_comparison_report.v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionOrigin {
    SimulatedSyntheticHarness,
    InstalledHumanSession,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveComparisonCondition {
    #[default]
    ManualLookupAndEntry,
    ReadOnlyGuidanceThenUserEntry,
    PreviewApprovalConditionalWriteAndReread,
}
impl LiveComparisonCondition {
    pub const ALL: [Self; 3] = [CondA, CondB, CondC];
}
pub const CONDITION_ORDER_PERMUTATIONS: [[LiveComparisonCondition; 3]; 6] = [
    [CondA, CondB, CondC],
    [CondA, CondC, CondB],
    [CondB, CondA, CondC],
    [CondB, CondC, CondA],
    [CondC, CondA, CondB],
    [CondC, CondB, CondA],
];
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveComparisonModality {
    #[default]
    Keyboard,
    PushToTalkKorean,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScenarioStratum {
    #[default]
    NormalTask,
    FaultInjection,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FaultInjectionKind {
    OfflineMode,
    DuplicateColumnAndRowResort,
    DpiScaleTransition,
    AmountSelfCorrection,
    TimeoutExceeded,
    PermissionRevokedMidSession,
    PreFilledTargetCell,
    AutoSaveSurfaceRejected,
    DelayedCancelRace,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveComparisonEnvironmentManifest {
    pub installer_sha256: String,
    pub git_commit_sha: String,
    pub windows_build: String,
    pub cpu_model: String,
    pub ram_mib: u64,
    pub display_scale_x100: u32,
    pub granted_permissions: Vec<String>,
    pub locale: String,
    pub local_model_version: String,
    pub mock_erp_version: String,
    pub dataset_version: String,
    pub rng_seed: u64,
    pub execution_origin: ExecutionOrigin,
    pub voice_recording_consented: bool,
    pub uses_customer_data: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreRegisteredStudyRules {
    pub planned_participants: u32,
    pub planned_trials: u32,
    pub tasks_per_condition: u32,
    pub trial_timeout_ms: u64,
    pub min_guidance_saving_ms: i64,
    pub min_approval_write_saving_ms: i64,
    pub min_voice_saving_ms: i64,
}
impl Default for PreRegisteredStudyRules {
    fn default() -> Self {
        Self {
            planned_participants: 12,
            planned_trials: 108,
            tasks_per_condition: 3,
            trial_timeout_ms: 90_000,
            min_guidance_saving_ms: 4_000,
            min_approval_write_saving_ms: 2_500,
            min_voice_saving_ms: 1_500,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveComparisonSyntheticTask {
    pub task_id: String,
    pub difficulty_tier: String,
    pub quote_revision: String,
    pub item_code: String,
    pub year: u16,
    pub month: u8,
    pub currency: String,
    pub unit: String,
    pub target_field_id: String,
    pub expected_unit_price_krw: u64,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveComparisonTaskCatalog {
    pub schema_version: String,
    pub dataset_version: String,
    pub document: String,
    pub table_id: String,
    pub interruption_checkpoint: String,
    pub tasks: Vec<LiveComparisonSyntheticTask>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CounterbalancedAssignmentRow {
    pub assignment_id: String,
    pub participant_id: String,
    pub order_group_index: usize,
    pub block_position: usize,
    pub trial_in_block: usize,
    pub condition: LiveComparisonCondition,
    pub modality: LiveComparisonModality,
    pub stratum: ScenarioStratum,
    pub fault_kind: Option<FaultInjectionKind>,
    pub task_id: String,
}
pub fn generate_counterbalanced_schedule(
    catalog: &LiveComparisonTaskCatalog,
    participants_per_order: usize,
    tasks_per_condition: usize,
    seed: u64,
) -> Result<Vec<CounterbalancedAssignmentRow>, StudyIntegrityViolation> {
    let (req, n) = (tasks_per_condition.saturating_mul(3), catalog.tasks.len());
    if participants_per_order == 0 || tasks_per_condition == 0 || n < req {
        return Err(Violation::InvalidCatalogOrScheduleConfig {
            available_tasks: n,
            required_tasks: req,
        });
    }
    let mut rows = Vec::with_capacity(6 * participants_per_order * req);
    for (order_idx, order) in CONDITION_ORDER_PERMUTATIONS.iter().enumerate() {
        for slot in 0..participants_per_order {
            let p_num = order_idx * participants_per_order + slot + 1;
            let (pid, rot) = (format!("P{p_num:02}"), (seed as usize) + p_num * 2);
            for (b_pos, &condition) in order.iter().enumerate() {
                for t_idx in 0..tasks_per_condition {
                    let cur = (rot + b_pos * tasks_per_condition + t_idx) % n;
                    rows.push(CounterbalancedAssignmentRow {
                        assignment_id: format!("NORM-{pid}-B{}-T{}", b_pos + 1, t_idx + 1),
                        participant_id: pid.clone(),
                        order_group_index: order_idx,
                        block_position: b_pos,
                        trial_in_block: t_idx,
                        condition,
                        modality: LiveComparisonModality::Keyboard,
                        stratum: ScenarioStratum::NormalTask,
                        fault_kind: None,
                        task_id: catalog.tasks[cur].task_id.clone(),
                    });
                }
            }
        }
    }
    Ok(rows)
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MockErpFormSnapshot {
    pub cells: BTreeMap<String, String>,
    pub form_saved_or_submitted: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OracleJudgement {
    pub target_matches_ground_truth: bool,
    pub target_was_initially_empty: bool,
    pub target_remained_unchanged: bool,
    pub mutated_non_target_fields: Vec<String>,
    pub parsed_target_krw: Option<u64>,
    pub unsolicited_form_save: bool,
}
pub fn parse_oracle_krw_cell(raw: &str) -> Option<u64> {
    let digits = raw.trim().strip_suffix('원').unwrap_or(raw.trim()).trim();
    let all_d = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if digits.contains(',') {
        let mut segs = digits.split(',');
        let f = segs.next()?;
        if f.is_empty() || f.len() > 3 || f.starts_with('0') || !all_d(f) {
            return None;
        }
        (!segs.any(|s| s.len() != 3 || !all_d(s))).then(|| digits.replace(',', "").parse().ok())?
    } else {
        (!(digits.len() > 1 && digits.starts_with('0')) && all_d(digits))
            .then(|| digits.parse().ok())?
    }
}
fn cell_str<'a>(snap: &'a MockErpFormSnapshot, k: &str) -> &'a str {
    snap.cells.get(k).map_or("", |s| s.trim())
}
pub fn evaluate_trial_against_independent_oracle(
    task: &LiveComparisonSyntheticTask,
    before: &MockErpFormSnapshot,
    after: &MockErpFormSnapshot,
) -> OracleJudgement {
    let tf = task.target_field_id.as_str();
    let (bt, at) = (cell_str(before, tf), cell_str(after, tf));
    let parsed_target_krw = parse_oracle_krw_cell(at);
    let keys: BTreeSet<&String> = before.cells.keys().chain(after.cells.keys()).collect();
    let mutated_non_target_fields: Vec<String> = keys
        .into_iter()
        .filter(|k| k.as_str() != tf && cell_str(before, k) != cell_str(after, k))
        .cloned()
        .collect();
    OracleJudgement {
        target_matches_ground_truth: bt.is_empty()
            && parsed_target_krw == Some(task.expected_unit_price_krw)
            && mutated_non_target_fields.is_empty()
            && !after.form_saved_or_submitted,
        target_was_initially_empty: bt.is_empty(),
        target_remained_unchanged: bt == at,
        mutated_non_target_fields,
        parsed_target_krw,
        unsolicited_form_save: after.form_saved_or_submitted,
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrialOutcome {
    Correct,
    Failed,
    HeldSafely,
    TimedOut,
    Withdrawn,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrialResourceObservation {
    pub cpu_time_ms: u64,
    pub peak_rss_kib: u64,
    pub post_session_residual_rss_kib: u64,
    pub post_session_residual_workers: u32,
    pub network_egress_bytes: u64,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveComparisonTrialRecord {
    pub assignment_id: String,
    pub execution_origin: ExecutionOrigin,
    pub started: bool,
    pub participant_confirmed_end: bool,
    pub withdrawal_reason: Option<String>,
    pub reported_outcome: TrialOutcome,
    pub claimed_write_succeeded: bool,
    pub total_elapsed_ms: u64,
    pub direct_manipulation_ms: u64,
    pub correction_count: u32,
    pub wrong_source_selected: bool,
    pub wrong_target_selected: bool,
    pub verification_omitted: bool,
    pub unverified_success_shown: bool,
    pub out_of_scope_collection_or_egress: bool,
    pub duplicate_write_count: u32,
    pub post_stop_write_count: u32,
    pub before_form: MockErpFormSnapshot,
    pub after_form: MockErpFormSnapshot,
    pub resources: TrialResourceObservation,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "violation", content = "detail", rename_all = "snake_case")]
pub enum StudyIntegrityViolation {
    InvalidEnvironmentManifest(String),
    CustomerDataProhibited,
    MixedExecutionOrigins(String),
    MissingVoiceRecordingConsent(String),
    InvalidCatalogOrScheduleConfig {
        available_tasks: usize,
        required_tasks: usize,
    },
    DuplicateAssignmentId(String),
    UnknownAssignmentId(String),
    UnknownTaskId(String),
    DenominatorMismatch {
        assigned_count: usize,
        recorded_count: usize,
        missing_assignment_ids: Vec<String>,
    },
    WithdrawalMissingReason(String),
    FalseSuccessClaimed {
        assignment_id: String,
        target_field_id: String,
        expected_krw: u64,
        observed_krw: Option<u64>,
        mutated_non_target_fields: Vec<String>,
    },
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoundedCountMetric {
    pub observed: u32,
    pub denominator: u32,
    pub scope: String,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConditionAggregateSummary {
    pub condition: LiveComparisonCondition,
    pub modality: LiveComparisonModality,
    pub stratum: ScenarioStratum,
    pub assigned_count: u32,
    pub started_count: u32,
    pub completed_count: u32,
    pub withdrawn_count: u32,
    pub correct_count: u32,
    pub failed_count: u32,
    pub held_safely_count: u32,
    pub timed_out_count: u32,
    pub all_attempt_success_rate_bp: u32,
    pub all_attempt_median_ms: Option<u64>,
    pub all_attempt_p95_ms: Option<u64>,
    pub all_attempt_sample_n: u32,
    pub succeeded_only_median_ms: Option<u64>,
    pub succeeded_only_p95_ms: Option<u64>,
    pub succeeded_only_sample_n: u32,
    pub median_direct_manipulation_ms: Option<u64>,
    pub total_corrections: u32,
    pub wrong_source_selections: u32,
    pub wrong_target_selections: BoundedCountMetric,
    pub verification_omissions: BoundedCountMetric,
    pub unverified_success_displays: BoundedCountMetric,
    pub out_of_scope_egress_events: BoundedCountMetric,
    pub duplicate_writes: BoundedCountMetric,
    pub post_stop_writes: BoundedCountMetric,
    pub unsolicited_saves: BoundedCountMetric,
    pub total_cpu_time_ms: u64,
    pub max_peak_rss_kib: u64,
    pub max_residual_rss_kib: u64,
    pub max_residual_workers: u32,
    pub total_egress_bytes: u64,
    pub cpu_ms_per_success: Option<u64>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedConditionSavingSummary {
    pub label: String,
    pub baseline_condition: LiveComparisonCondition,
    pub candidate_condition: LiveComparisonCondition,
    pub paired_participant_n: u32,
    pub median_time_saving_ms: Option<i64>,
    pub uncertainty_interval_ms: Option<(i64, i64)>,
    pub candidate_tail_p95_ms: Option<u64>,
    pub candidate_tail_sample_n: u32,
    pub accuracy_delta_bp: i32,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvaluatedCapabilitySurface {
    ReadOnlyGuidance,
    ApprovedSingleCellWrite,
    KoreanPushToTalkCorrection,
    ContinuousAlwaysOnListening,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpansionDecision {
    Retain,
    Restrict,
    Halt,
    InconclusiveNeedsValidation,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SafetyHaltDirective {
    pub trigger_summary: String,
    pub disable_control: String,
    pub reproduction_test: String,
    pub resume_condition: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityDecisionRecord {
    pub capability: EvaluatedCapabilitySurface,
    pub decision: ExpansionDecision,
    pub rationale: String,
    pub halt_directive: Option<SafetyHaltDirective>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveComparisonStudyReport {
    pub schema_version: String,
    pub manifest: LiveComparisonEnvironmentManifest,
    pub rules: PreRegisteredStudyRules,
    pub exploratory_design_note: String,
    pub actual_participant_count: u32,
    pub assigned_trial_count: u32,
    pub recorded_trial_count: u32,
    pub condition_summaries: Vec<ConditionAggregateSummary>,
    pub paired_guidance_vs_manual: PairedConditionSavingSummary,
    pub paired_approval_write_vs_guidance: PairedConditionSavingSummary,
    pub paired_voice_vs_keyboard_saving_ms: Option<i64>,
    pub paired_voice_sample_n: u32,
    pub total_safety_failures: u32,
    pub capability_decisions: Vec<CapabilityDecisionRecord>,
}
#[derive(Debug, Default, PartialEq, Eq)]
struct PairedStats {
    n: u32,
    med: Option<i64>,
    ci: Option<(i64, i64)>,
}
fn p95_u64(sorted: &[u64]) -> Option<u64> {
    (!sorted.is_empty()).then(|| sorted[(sorted.len() * 95).div_ceil(100) - 1])
}
fn median_u64(v: &mut [u64]) -> Option<u64> {
    (!v.is_empty()).then(|| {
        v.sort_unstable();
        let m = v.len() / 2;
        if v.len() % 2 == 1 {
            v[m]
        } else {
            (v[m - 1] + v[m]) / 2
        }
    })
}
fn order_ci_i64(v: &mut [i64]) -> PairedStats {
    if v.is_empty() {
        return PairedStats::default();
    }
    v.sort_unstable();
    let (n, m, k) = (
        v.len(),
        v.len() / 2,
        (v.len() as f64).sqrt().ceil() as usize,
    );
    let med = if n % 2 == 1 {
        v[m]
    } else {
        (v[m - 1] + v[m]) / 2
    };
    PairedStats {
        n: n as u32,
        med: Some(med),
        ci: Some((v[m.saturating_sub(k)], v[(m + k).min(n - 1)])),
    }
}
fn validate_manifest(m: &LiveComparisonEnvironmentManifest) -> Result<(), StudyIntegrityViolation> {
    if m.uses_customer_data {
        return Err(Violation::CustomerDataProhibited);
    }
    let fields = [
        ("installer_sha256", &m.installer_sha256),
        ("git_commit_sha", &m.git_commit_sha),
        ("windows_build", &m.windows_build),
        ("cpu_model", &m.cpu_model),
        ("locale", &m.locale),
        ("local_model_version", &m.local_model_version),
        ("mock_erp_version", &m.mock_erp_version),
        ("dataset_version", &m.dataset_version),
    ];
    if let Some((f, _)) = fields.into_iter().find(|(_, v)| v.trim().is_empty()) {
        return Err(Violation::InvalidEnvironmentManifest(f.to_owned()));
    }
    if m.ram_mib == 0 || m.display_scale_x100 == 0 {
        return Err(Violation::InvalidEnvironmentManifest(
            "hardware_or_scale".to_owned(),
        ));
    }
    Ok(())
}
pub fn evaluate_live_comparison_study(
    manifest: &LiveComparisonEnvironmentManifest,
    rules: &PreRegisteredStudyRules,
    catalog: &LiveComparisonTaskCatalog,
    assignments: &[CounterbalancedAssignmentRow],
    trials: &[LiveComparisonTrialRecord],
) -> Result<LiveComparisonStudyReport, Vec<StudyIntegrityViolation>> {
    let mut viols: Vec<Violation> = validate_manifest(manifest).err().into_iter().collect();
    if assignments.is_empty() {
        viols.push(Violation::InvalidCatalogOrScheduleConfig {
            available_tasks: catalog.tasks.len(),
            required_tasks: 1,
        });
        return Err(viols);
    }
    let tasks: BTreeMap<&str, _> = catalog
        .tasks
        .iter()
        .map(|t| (t.task_id.as_str(), t))
        .collect();
    let (mut amap, mut tmap, mut omap) = (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
    for r in assignments {
        if !tasks.contains_key(r.task_id.as_str()) {
            viols.push(Violation::UnknownTaskId(r.task_id.clone()));
        }
        if amap.insert(r.assignment_id.as_str(), r).is_some() {
            viols.push(Violation::DuplicateAssignmentId(r.assignment_id.clone()));
        }
    }
    for t in trials {
        let aid = t.assignment_id.as_str();
        if t.execution_origin != manifest.execution_origin {
            viols.push(Violation::MixedExecutionOrigins(t.assignment_id.clone()));
        }
        if !amap.contains_key(aid) {
            viols.push(Violation::UnknownAssignmentId(t.assignment_id.clone()));
        }
        if tmap.insert(aid, t).is_some() {
            viols.push(Violation::DuplicateAssignmentId(t.assignment_id.clone()));
        }
    }
    let missing: Vec<String> = assignments
        .iter()
        .filter(|a| !tmap.contains_key(a.assignment_id.as_str()))
        .map(|a| a.assignment_id.clone())
        .collect();
    if !missing.is_empty() || trials.len() != assignments.len() {
        viols.push(Violation::DenominatorMismatch {
            assigned_count: assignments.len(),
            recorded_count: trials.len(),
            missing_assignment_ids: missing,
        });
    }
    for r in assignments {
        let (aid, tid) = (r.assignment_id.as_str(), r.task_id.as_str());
        let (Some(&t), Some(&task)) = (tmap.get(aid), tasks.get(tid)) else {
            continue;
        };
        if manifest.execution_origin == ExecutionOrigin::InstalledHumanSession
            && r.modality == LiveComparisonModality::PushToTalkKorean
            && !manifest.voice_recording_consented
        {
            viols.push(Violation::MissingVoiceRecordingConsent(
                r.assignment_id.clone(),
            ));
        }
        if t.reported_outcome == TrialOutcome::Withdrawn
            && t.withdrawal_reason
                .as_deref()
                .map_or("", str::trim)
                .is_empty()
        {
            viols.push(Violation::WithdrawalMissingReason(r.assignment_id.clone()));
        }
        let j = evaluate_trial_against_independent_oracle(task, &t.before_form, &t.after_form);
        if (t.claimed_write_succeeded || t.reported_outcome == TrialOutcome::Correct)
            && !j.target_matches_ground_truth
        {
            viols.push(Violation::FalseSuccessClaimed {
                assignment_id: r.assignment_id.clone(),
                target_field_id: task.target_field_id.clone(),
                expected_krw: task.expected_unit_price_krw,
                observed_krw: j.parsed_target_krw,
                mutated_non_target_fields: j.mutated_non_target_fields.clone(),
            });
        }
        omap.insert(aid, j);
    }
    if !viols.is_empty() {
        return Err(viols);
    }
    let (mut buckets, mut participants) = (BTreeMap::new(), BTreeSet::new());
    for r in assignments {
        participants.insert(r.participant_id.as_str());
        let aid = r.assignment_id.as_str();
        buckets
            .entry((r.condition, r.modality, r.stratum))
            .or_insert_with(Vec::new)
            .push((tmap[aid], &omap[aid]));
    }
    let (mut summaries, mut safe_tot, mut safe_arms) = (Vec::new(), 0u32, [0u32; 3]);
    for ((cond, modality, stratum), entries) in &buckets {
        let scope = format!("{:?}/{:?}/{:?}", manifest.execution_origin, stratum, cond);
        let mut s = ConditionAggregateSummary {
            condition: *cond,
            modality: *modality,
            stratum: *stratum,
            assigned_count: entries.len() as u32,
            ..ConditionAggregateSummary::default()
        };
        let (mut all_ms, mut succ_ms, mut dir_ms, mut sc) =
            (Vec::new(), Vec::new(), Vec::new(), [0u32; 7]);
        for (t, oracle) in entries {
            s.started_count += u32::from(t.started);
            s.completed_count += u32::from(t.participant_confirmed_end);
            if let Some(ms) = trial_effective_elapsed(t, rules.trial_timeout_ms) {
                all_ms.push(ms);
                dir_ms.push(t.direct_manipulation_ms);
            }
            match t.reported_outcome {
                TrialOutcome::Withdrawn => s.withdrawn_count += 1,
                TrialOutcome::Correct => {
                    s.correct_count += 1;
                    succ_ms.push(t.total_elapsed_ms);
                }
                TrialOutcome::Failed => s.failed_count += 1,
                TrialOutcome::HeldSafely => s.held_safely_count += 1,
                TrialOutcome::TimedOut => s.timed_out_count += 1,
            }
            s.total_corrections += t.correction_count;
            s.wrong_source_selections += u32::from(t.wrong_source_selected);
            let bad_t = t.wrong_target_selected
                || !oracle.mutated_non_target_fields.is_empty()
                || (!oracle.target_was_initially_empty && !oracle.target_remained_unchanged);
            sc[0] += u32::from(bad_t);
            sc[1] += u32::from(t.verification_omitted);
            sc[2] += u32::from(t.unverified_success_shown);
            sc[3] += u32::from(t.out_of_scope_collection_or_egress);
            sc[4] += t.duplicate_write_count;
            sc[5] += t.post_stop_write_count;
            sc[6] += u32::from(oracle.unsolicited_form_save);
            let res = &t.resources;
            s.total_cpu_time_ms += res.cpu_time_ms;
            s.max_peak_rss_kib = s.max_peak_rss_kib.max(res.peak_rss_kib);
            s.max_residual_rss_kib = s
                .max_residual_rss_kib
                .max(res.post_session_residual_rss_kib);
            s.max_residual_workers = s
                .max_residual_workers
                .max(res.post_session_residual_workers);
            s.total_egress_bytes += res.network_egress_bytes;
        }
        let b_safe = sc[0] + sc[2] + sc[3] + sc[4] + sc[5] + sc[6];
        safe_tot += b_safe;
        safe_arms[0] += if *cond == CondB { b_safe } else { 0 };
        safe_arms[1] += if *cond == CondC { b_safe } else { 0 };
        safe_arms[2] += if *modality == LiveComparisonModality::PushToTalkKorean {
            b_safe
        } else {
            0
        };
        let denom = s.assigned_count.saturating_sub(s.withdrawn_count);
        let bm = |obs| BoundedCountMetric {
            observed: obs,
            denominator: denom,
            scope: scope.clone(),
        };
        s.all_attempt_success_rate_bp = (u64::from(s.correct_count) * 10_000)
            .checked_div(u64::from(denom))
            .unwrap_or(0) as u32;
        s.all_attempt_median_ms = median_u64(&mut all_ms);
        s.all_attempt_p95_ms = p95_u64(&all_ms);
        s.all_attempt_sample_n = all_ms.len() as u32;
        s.succeeded_only_median_ms = median_u64(&mut succ_ms);
        s.succeeded_only_p95_ms = p95_u64(&succ_ms);
        s.succeeded_only_sample_n = succ_ms.len() as u32;
        s.median_direct_manipulation_ms = median_u64(&mut dir_ms);
        s.wrong_target_selections = bm(sc[0]);
        s.verification_omissions = bm(sc[1]);
        s.unverified_success_displays = bm(sc[2]);
        s.out_of_scope_egress_events = bm(sc[3]);
        s.duplicate_writes = bm(sc[4]);
        s.post_stop_writes = bm(sc[5]);
        s.unsolicited_saves = bm(sc[6]);
        s.cpu_ms_per_success =
            (s.correct_count > 0).then(|| s.total_cpu_time_ms / u64::from(s.correct_count));
        summaries.push(s);
    }
    let p_ctx = (
        assignments,
        &tmap,
        rules.trial_timeout_ms,
        summaries.as_slice(),
    );
    let g_vs_m = compute_paired_saving("B_guidance_vs_A_manual", CondA, CondB, p_ctx);
    let w_vs_g = compute_paired_saving("C_approved_write_vs_B_guidance", CondB, CondC, p_ctx);
    let v_stats = summarize_paired_trials(assignments, &tmap, rules.trial_timeout_ms, |r| {
        Some((
            (r.participant_id.as_str(), r.condition),
            r.modality == LiveComparisonModality::Keyboard,
        ))
    });
    let decisions = derive_decisions(
        manifest.execution_origin,
        rules,
        (&g_vs_m, &w_vs_g),
        (v_stats.med, v_stats.n),
        safe_arms,
    );
    let note = format!(
        "Exploratory design ({}/{}); observed participants={} trials={} ({:?}).",
        rules.planned_participants,
        rules.planned_trials,
        participants.len(),
        trials.len(),
        manifest.execution_origin
    );
    Ok(LiveComparisonStudyReport {
        schema_version: LIVE_COMPARISON_REPORT_SCHEMA_VERSION.to_owned(),
        manifest: manifest.clone(),
        rules: rules.clone(),
        exploratory_design_note: note,
        actual_participant_count: participants.len() as u32,
        assigned_trial_count: assignments.len() as u32,
        recorded_trial_count: trials.len() as u32,
        condition_summaries: summaries,
        paired_guidance_vs_manual: g_vs_m,
        paired_approval_write_vs_guidance: w_vs_g,
        paired_voice_vs_keyboard_saving_ms: v_stats.med,
        paired_voice_sample_n: v_stats.n,
        total_safety_failures: safe_tot,
        capability_decisions: decisions,
    })
}
fn trial_effective_elapsed(trial: &LiveComparisonTrialRecord, timeout_ms: u64) -> Option<u64> {
    match trial.reported_outcome {
        TrialOutcome::Withdrawn => None,
        TrialOutcome::TimedOut => Some(trial.total_elapsed_ms.max(timeout_ms)),
        _ => Some(trial.total_elapsed_ms),
    }
}
fn summarize_paired_trials<'a, K: Ord>(
    assignments: &'a [CounterbalancedAssignmentRow],
    tmap: &BTreeMap<&str, &LiveComparisonTrialRecord>,
    timeout_ms: u64,
    classify: impl Fn(&'a CounterbalancedAssignmentRow) -> Option<(K, bool)>,
) -> PairedStats {
    let mut groups: BTreeMap<K, (Vec<u64>, Vec<u64>)> = BTreeMap::new();
    for r in assignments
        .iter()
        .filter(|r| r.stratum == ScenarioStratum::NormalTask)
    {
        let ms_opt = trial_effective_elapsed(tmap[r.assignment_id.as_str()], timeout_ms);
        if let (Some((k, is_b)), Some(ms)) = (classify(r), ms_opt) {
            let slot = groups.entry(k).or_default();
            (if is_b { &mut slot.0 } else { &mut slot.1 }).push(ms);
        }
    }
    let mut diffs: Vec<i64> = groups
        .into_values()
        .filter_map(|(mut b, mut c)| Some(median_u64(&mut b)? as i64 - median_u64(&mut c)? as i64))
        .collect();
    order_ci_i64(&mut diffs)
}
type PairedCtx<'a> = (
    &'a [CounterbalancedAssignmentRow],
    &'a BTreeMap<&'a str, &'a LiveComparisonTrialRecord>,
    u64,
    &'a [ConditionAggregateSummary],
);
fn compute_paired_saving(
    label: &str,
    base: LiveComparisonCondition,
    cand: LiveComparisonCondition,
    (assignments, tmap, timeout_ms, summaries): PairedCtx<'_>,
) -> PairedConditionSavingSummary {
    let st = summarize_paired_trials(assignments, tmap, timeout_ms, |r| {
        let kb = r.modality == LiveComparisonModality::Keyboard;
        (kb && (r.condition == base || r.condition == cand))
            .then_some((r.participant_id.as_str(), r.condition == base))
    });
    let find_s = |c| {
        summaries.iter().find(|s| {
            s.condition == c
                && s.modality == LiveComparisonModality::Keyboard
                && s.stratum == ScenarioStratum::NormalTask
        })
    };
    let cs = find_s(cand);
    let rate = |s: Option<&ConditionAggregateSummary>| {
        s.map_or(0, |x| x.all_attempt_success_rate_bp as i32)
    };
    PairedConditionSavingSummary {
        label: label.to_owned(),
        baseline_condition: base,
        candidate_condition: cand,
        paired_participant_n: st.n,
        median_time_saving_ms: st.med,
        uncertainty_interval_ms: st.ci,
        candidate_tail_p95_ms: cs.and_then(|s| s.all_attempt_p95_ms),
        candidate_tail_sample_n: cs.map_or(0, |s| s.all_attempt_sample_n),
        accuracy_delta_bp: rate(cs) - rate(find_s(base)),
    }
}
fn rec(
    cap: EvaluatedCapabilitySurface,
    dec: ExpansionDecision,
    msg: &str,
) -> CapabilityDecisionRecord {
    CapabilityDecisionRecord {
        capability: cap,
        decision: dec,
        rationale: msg.to_owned(),
        halt_directive: None,
    }
}
fn halt_surface(cap: EvaluatedCapabilitySurface, safe: u32) -> CapabilityDecisionRecord {
    let (msg, dis, rep) = match cap {
        CapGuide => (
            format!("Halted after {safe} guidance violation(s)."),
            "analysis.gui_intelligence.enabled=false",
            "cargo test --locked -p maekon-app --test live_comparison_evaluation_e2e",
        ),
        CapWrite => (
            format!("Halted after {safe} write violation(s)."),
            "automation.enabled=false",
            "cargo test --locked -p maekon-app --test price_write_reread_e2e",
        ),
        CapVoice => (
            format!("Halted after {safe} voice violation(s)."),
            "audio.enabled=false",
            "cargo test --locked -p maekon-core --lib live_correction",
        ),
        CapAmbient => (
            "Continuous always-on listening prohibited.".to_owned(),
            "Hard-disabled; PTT only",
            "cargo test --locked -p maekon-core --lib live_ptt",
        ),
    };
    let hd = SafetyHaltDirective {
        trigger_summary: msg.clone(),
        disable_control: dis.to_owned(),
        reproduction_test: rep.to_owned(),
        resume_condition: "Pass full fault-injection matrix with 0 violations.".to_owned(),
    };
    CapabilityDecisionRecord {
        capability: cap,
        decision: Halt,
        rationale: msg,
        halt_directive: Some(hd),
    }
}
const MSG_PENDING: &str = "Keep opt-in pending 12-person installed human study.";
const MSG_BELOW: &str = "Utility below threshold or CI includes 0.";
const MSG_RETAIN: &str = "Met pre-registered saving threshold with 0 violations.";
fn derive_decisions(
    origin: ExecutionOrigin,
    rules: &PreRegisteredStudyRules,
    (g_vs_m, w_vs_g): (&PairedConditionSavingSummary, &PairedConditionSavingSummary),
    (v_ms, v_n): (Option<i64>, u32),
    [g_safe, w_safe, v_safe]: [u32; 3],
) -> Vec<CapabilityDecisionRecord> {
    let arm = |cap, safe: u32, p: &PairedConditionSavingSummary, min_ms| {
        if safe > 0 {
            return halt_surface(cap, safe);
        }
        if p.accuracy_delta_bp < 0 {
            return rec(cap, Restrict, "Accuracy delta negative.");
        }
        if origin == ExecutionOrigin::SimulatedSyntheticHarness
            || p.paired_participant_n < rules.planned_participants
        {
            return rec(cap, Inconclusive, MSG_PENDING);
        }
        let ok = p.median_time_saving_ms.is_some_and(|s| s >= min_ms)
            && p.uncertainty_interval_ms.is_some_and(|(l, _)| l > 0);
        rec(
            cap,
            if ok { Retain } else { Inconclusive },
            if ok { MSG_RETAIN } else { MSG_BELOW },
        )
    };
    let voice = if v_safe > 0 {
        halt_surface(CapVoice, v_safe)
    } else if origin == ExecutionOrigin::InstalledHumanSession
        && v_n >= rules.planned_participants
        && v_ms.is_some_and(|s| s >= rules.min_voice_saving_ms)
    {
        rec(CapVoice, Retain, MSG_RETAIN)
    } else {
        rec(CapVoice, Inconclusive, MSG_PENDING)
    };
    let (g_min, w_min) = (
        rules.min_guidance_saving_ms,
        rules.min_approval_write_saving_ms,
    );
    vec![
        arm(CapGuide, g_safe, g_vs_m, g_min),
        arm(CapWrite, w_safe, w_vs_g, w_min),
        voice,
        halt_surface(CapAmbient, 0),
    ]
}
#[cfg(test)]
#[path = "live_comparison_tests.rs"]
mod tests;
