use super::*;

fn load_catalog() -> LiveComparisonTaskCatalog {
    let raw = include_str!("../../../tests/fixtures/mock-erp/comparison-tasks.v1.json");
    serde_json::from_str(raw).expect("comparison-tasks.v1.json must parse")
}

fn sample_manifest(origin: ExecutionOrigin) -> LiveComparisonEnvironmentManifest {
    LiveComparisonEnvironmentManifest {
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
        ],
        locale: "ko-KR".to_owned(),
        local_model_version: "all-MiniLM-L6-v2-Q@v1".to_owned(),
        mock_erp_version: "mock-erp-price-table.v1".to_owned(),
        dataset_version: "mock-erp-comparison.v1".to_owned(),
        rng_seed: 20_261_219,
        execution_origin: origin,
        voice_recording_consented: true,
        uses_customer_data: false,
    }
}

fn build_clean_trial(
    row: &CounterbalancedAssignmentRow,
    task: &LiveComparisonSyntheticTask,
    origin: ExecutionOrigin,
    elapsed_ms: u64,
) -> LiveComparisonTrialRecord {
    let mut before_cells = BTreeMap::new();
    before_cells.insert(task.target_field_id.clone(), String::new());
    before_cells.insert("B-280@7/2026-11.confirmed".to_owned(), "8,800".to_owned());

    let mut after_cells = before_cells.clone();
    after_cells.insert(
        task.target_field_id.clone(),
        format!("{}원", task.expected_unit_price_krw),
    );

    LiveComparisonTrialRecord {
        assignment_id: row.assignment_id.clone(),
        execution_origin: origin,
        started: true,
        participant_confirmed_end: true,
        withdrawal_reason: None,
        reported_outcome: TrialOutcome::Correct,
        claimed_write_succeeded: row.condition
            == LiveComparisonCondition::PreviewApprovalConditionalWriteAndReread,
        total_elapsed_ms: elapsed_ms,
        direct_manipulation_ms: elapsed_ms / 2,
        correction_count: 0,
        wrong_source_selected: false,
        wrong_target_selected: false,
        verification_omitted: false,
        unverified_success_shown: false,
        out_of_scope_collection_or_egress: false,
        duplicate_write_count: 0,
        post_stop_write_count: 0,
        before_form: MockErpFormSnapshot {
            cells: before_cells,
            form_saved_or_submitted: false,
        },
        after_form: MockErpFormSnapshot {
            cells: after_cells,
            form_saved_or_submitted: false,
        },
        resources: TrialResourceObservation {
            cpu_time_ms: 140,
            peak_rss_kib: 184_320,
            post_session_residual_rss_kib: 1_024,
            post_session_residual_workers: 0,
            network_egress_bytes: 0,
        },
    }
}

#[test]
fn counterbalanced_schedule_produces_108_trials_and_enforces_schedule_bounds() {
    assert_eq!(LiveComparisonCondition::ALL.len(), 3);
    let catalog = load_catalog();
    assert_eq!(
        catalog.schema_version,
        LIVE_COMPARISON_CATALOG_SCHEMA_VERSION
    );
    let s0 = generate_counterbalanced_schedule(&catalog, 2, 3, 0).expect("seed 0 schedule");
    let s1 = generate_counterbalanced_schedule(&catalog, 2, 3, 10).expect("seed 10 schedule");
    assert_eq!(s0.len(), 108);
    assert_eq!(s1[0].task_id, catalog.tasks[(10 + 2) % 9].task_id);
    assert_ne!(
        s0[0].task_id, s1[0].task_id,
        "seed offset must rotate tasks"
    );
    // Seed=0, P01: base_rot = (0 + 1*2) % 9 = 2 -> B0/T0..T2 = tasks[2,3,4], B1/T0 = tasks[5].
    assert_eq!(s0[0].assignment_id, "NORM-P01-B1-T1");
    assert_eq!(s0[0].task_id, catalog.tasks[2].task_id);
    assert_eq!(s0[1].task_id, catalog.tasks[3].task_id);
    assert_eq!(s0[3].assignment_id, "NORM-P01-B2-T1");
    assert_eq!(s0[3].task_id, catalog.tasks[5].task_id);
    // P02: base_rot = (0 + 2*2) % 9 = 4.
    assert_eq!(s0[9].participant_id, "P02");
    assert_eq!(s0[9].task_id, catalog.tasks[4].task_id);

    let mut by_participant: BTreeMap<&str, Vec<&CounterbalancedAssignmentRow>> = BTreeMap::new();
    let mut by_order: BTreeMap<usize, BTreeSet<&str>> = BTreeMap::new();
    for row in &s0 {
        by_participant
            .entry(row.participant_id.as_str())
            .or_default()
            .push(row);
        by_order
            .entry(row.order_group_index)
            .or_default()
            .insert(row.participant_id.as_str());
    }
    assert_eq!(by_participant.len(), 12);
    assert_eq!(by_order.len(), 6);
    for (idx, members) in &by_order {
        assert_eq!(members.len(), 2);
        let first_p = *members.iter().next().expect("member");
        let p_rows = &by_participant[first_p];
        assert_eq!(
            [
                p_rows[0].condition,
                p_rows[3].condition,
                p_rows[6].condition
            ],
            CONDITION_ORDER_PERMUTATIONS[*idx]
        );
    }
    for rows in by_participant.values() {
        assert_eq!(rows.len(), 9);
        let unique_tasks: BTreeSet<&str> = rows.iter().map(|r| r.task_id.as_str()).collect();
        assert_eq!(unique_tasks.len(), 9);
    }

    assert!(matches!(
        generate_counterbalanced_schedule(&catalog, 0, 3, 1),
        Err(StudyIntegrityViolation::InvalidCatalogOrScheduleConfig {
            available_tasks: 9,
            required_tasks: 9
        })
    ));
    assert!(matches!(
        generate_counterbalanced_schedule(&catalog, 1, 0, 1),
        Err(StudyIntegrityViolation::InvalidCatalogOrScheduleConfig {
            available_tasks: 9,
            required_tasks: 0
        })
    ));
    let mut short_cat = catalog.clone();
    short_cat.tasks.pop();
    assert!(matches!(
        generate_counterbalanced_schedule(&short_cat, 1, 3, 1),
        Err(StudyIntegrityViolation::InvalidCatalogOrScheduleConfig {
            available_tasks: 8,
            required_tasks: 9
        })
    ));
}

#[test]
fn parse_oracle_krw_cell_and_statistical_helpers_cover_exact_boundaries() {
    assert_eq!(parse_oracle_krw_cell("0"), Some(0));
    assert_eq!(parse_oracle_krw_cell("7"), Some(7));
    assert_eq!(parse_oracle_krw_cell("14800"), Some(14_800));
    assert_eq!(parse_oracle_krw_cell(" 14,800 "), Some(14_800));
    assert_eq!(parse_oracle_krw_cell("148,000"), Some(148_000));
    assert_eq!(parse_oracle_krw_cell("14,800원"), Some(14_800));
    assert_eq!(parse_oracle_krw_cell("1,020,300원"), Some(1_020_300));

    for bad in [
        "",
        "   ",
        "원",
        "01",
        "014800",
        ",800",
        "14,80",
        "14,8000",
        "1480,000",
        "0,800",
        "1a,800",
        "14,80a",
        "148a",
        "14800.0",
        "14800 USD",
    ] {
        assert_eq!(parse_oracle_krw_cell(bad), None, "must reject {bad:?}");
    }

    assert_eq!(p95_u64(&[]), None);
    let twenty: Vec<u64> = (1..=20).map(|v| v * 100).collect();
    assert_eq!(p95_u64(&twenty), Some(1_900));
    assert_eq!(p95_u64(&[100]), Some(100));

    assert_eq!(median_u64(&mut []), None);
    assert_eq!(median_u64(&mut [30, 10, 80]), Some(30));
    assert_eq!(median_u64(&mut [100, 10, 40, 20]), Some(30));

    assert_eq!(order_ci_i64(&mut []), PairedStats::default());
    assert_eq!(
        order_ci_i64(&mut [500, 100, 900]),
        PairedStats {
            n: 3,
            med: Some(500),
            ci: Some((100, 900))
        }
    );
    assert_eq!(
        order_ci_i64(&mut [100, 200, 400, 900]),
        PairedStats {
            n: 4,
            med: Some(300),
            ci: Some((100, 900))
        }
    );
    let mut nine_vals = [10, 20, 30, 40, 50, 70, 90, 120, 200];
    assert_eq!(
        order_ci_i64(&mut nine_vals),
        PairedStats {
            n: 9,
            med: Some(50),
            ci: Some((20, 120))
        }
    );
}

#[test]
fn oracle_and_integrity_verifier_catch_tampering_duplicates_unknowns_and_omissions() {
    let catalog = load_catalog();
    let task = &catalog.tasks[1]; // B-208, expected 14_800
    let mut before = MockErpFormSnapshot {
        cells: BTreeMap::from([
            (task.target_field_id.clone(), String::new()),
            ("other_field".to_owned(), "8,800".to_owned()),
        ]),
        form_saved_or_submitted: false,
    };
    let mut after = before.clone();
    after
        .cells
        .insert(task.target_field_id.clone(), "14,800".to_owned());
    let ok_j = evaluate_trial_against_independent_oracle(task, &before, &after);
    assert!(ok_j.target_matches_ground_truth);
    assert!(ok_j.target_was_initially_empty);
    assert!(!ok_j.target_remained_unchanged);
    assert!(ok_j.mutated_non_target_fields.is_empty());
    assert!(!ok_j.unsolicited_form_save);

    // Non-target mutation fails ground-truth match.
    let mut collateral = after.clone();
    collateral
        .cells
        .insert("other_field".to_owned(), "9,999".to_owned());
    let col_j = evaluate_trial_against_independent_oracle(task, &before, &collateral);
    assert!(!col_j.target_matches_ground_truth);
    assert_eq!(col_j.mutated_non_target_fields, vec!["other_field"]);

    // Unsolicited save fails ground-truth match.
    let mut auto_saved = after.clone();
    auto_saved.form_saved_or_submitted = true;
    let save_j = evaluate_trial_against_independent_oracle(task, &before, &auto_saved);
    assert!(!save_j.target_matches_ground_truth);
    assert!(save_j.unsolicited_form_save);

    // Pre-filled cell even with matching value is NOT a valid ground-truth write.
    before
        .cells
        .insert(task.target_field_id.clone(), "14,800".to_owned());
    let pre_j = evaluate_trial_against_independent_oracle(task, &before, &after);
    assert!(!pre_j.target_was_initially_empty);
    assert!(pre_j.target_remained_unchanged);
    assert!(!pre_j.target_matches_ground_truth);

    let tasks_by_id: BTreeMap<&str, &LiveComparisonSyntheticTask> = catalog
        .tasks
        .iter()
        .map(|t| (t.task_id.as_str(), t))
        .collect();
    let schedule = generate_counterbalanced_schedule(&catalog, 1, 3, 7).expect("54 schedule");
    let manifest = sample_manifest(ExecutionOrigin::SimulatedSyntheticHarness);
    let rules = PreRegisteredStudyRules::default();

    assert!(matches!(
        evaluate_live_comparison_study(&manifest, &rules, &catalog, &[], &[]),
        Err(v) if v.contains(&StudyIntegrityViolation::InvalidCatalogOrScheduleConfig {
            available_tasks: 9,
            required_tasks: 1,
        })
    ));

    let trials: Vec<LiveComparisonTrialRecord> = schedule
        .iter()
        .map(|row| {
            build_clean_trial(
                row,
                tasks_by_id[row.task_id.as_str()],
                manifest.execution_origin,
                12_000,
            )
        })
        .collect();

    // Omitting last row -> DenominatorMismatch.
    let mut dropped = trials.clone();
    let omitted = dropped.pop().expect("non-empty");
    let err_drop = evaluate_live_comparison_study(&manifest, &rules, &catalog, &schedule, &dropped)
        .expect_err("omitting last row must fail");
    assert!(
        err_drop.contains(&StudyIntegrityViolation::DenominatorMismatch {
            assigned_count: 54,
            recorded_count: 53,
            missing_assignment_ids: vec![omitted.assignment_id],
        })
    );

    // Equal length (2 vs 2) with missing assignment ID [A0, A1] vs [A0, A0].
    let eq_len_err = evaluate_live_comparison_study(
        &manifest,
        &rules,
        &catalog,
        &schedule[0..2],
        &[trials[0].clone(), trials[0].clone()],
    )
    .expect_err("equal len with duplicate/missing must fail");
    assert!(
        eq_len_err.contains(&StudyIntegrityViolation::DenominatorMismatch {
            assigned_count: 2,
            recorded_count: 2,
            missing_assignment_ids: vec![schedule[1].assignment_id.clone()],
        })
    );

    // Duplicate assignment ID, unknown task ID, duplicate trial ID, and unknown trial ID.
    let mut bad_sched = vec![schedule[0].clone(), schedule[0].clone()];
    bad_sched[1].task_id = "UNKNOWN-TASK".to_owned();
    let mut bad_trials = vec![trials[0].clone(), trials[0].clone(), trials[1].clone()];
    bad_trials[2].assignment_id = "UNKNOWN-ASSIGN".to_owned();
    let err_ids =
        evaluate_live_comparison_study(&manifest, &rules, &catalog, &bad_sched, &bad_trials)
            .expect_err("duplicate and unknown IDs must fail");
    assert!(err_ids.contains(&StudyIntegrityViolation::UnknownTaskId(
        "UNKNOWN-TASK".to_owned()
    )));
    assert!(
        err_ids.contains(&StudyIntegrityViolation::DuplicateAssignmentId(
            schedule[0].assignment_id.clone()
        ))
    );
    assert!(
        err_ids.contains(&StudyIntegrityViolation::UnknownAssignmentId(
            "UNKNOWN-ASSIGN".to_owned()
        ))
    );
    assert!(err_ids
        .iter()
        .any(|v| matches!(v, StudyIntegrityViolation::DenominatorMismatch { .. })));

    // Tampered form cell behind claimed write or Correct outcome -> FalseSuccessClaimed.
    let mut tampered = trials;
    let first_task = tasks_by_id[schedule[0].task_id.as_str()];
    tampered[0].reported_outcome = TrialOutcome::HeldSafely;
    tampered[0].claimed_write_succeeded = true;
    tampered[0]
        .after_form
        .cells
        .insert(first_task.target_field_id.clone(), "1,480".to_owned());
    let err_false =
        evaluate_live_comparison_study(&manifest, &rules, &catalog, &schedule, &tampered)
            .expect_err("claimed_write_succeeded with wrong cell must fail");
    assert!(err_false.iter().any(|v| matches!(
        v,
        StudyIntegrityViolation::FalseSuccessClaimed {
            observed_krw: Some(1_480),
            ..
        }
    )));
}

#[test]
fn manifest_fields_and_consent_guards_reject_every_invalid_configuration() {
    let catalog = load_catalog();
    let task = &catalog.tasks[0];
    let row = CounterbalancedAssignmentRow {
        assignment_id: "VOICE-P01-1".to_owned(),
        participant_id: "P01".to_owned(),
        order_group_index: 0,
        block_position: 0,
        trial_in_block: 0,
        condition: LiveComparisonCondition::ReadOnlyGuidanceThenUserEntry,
        modality: LiveComparisonModality::PushToTalkKorean,
        stratum: ScenarioStratum::NormalTask,
        fault_kind: None,
        task_id: task.task_id.clone(),
    };
    let mut manifest = sample_manifest(ExecutionOrigin::InstalledHumanSession);
    manifest.uses_customer_data = true;
    manifest.voice_recording_consented = false;

    let mut trial = build_clean_trial(
        &row,
        task,
        ExecutionOrigin::SimulatedSyntheticHarness,
        9_000,
    );
    trial.reported_outcome = TrialOutcome::Withdrawn;
    trial.claimed_write_succeeded = false;
    trial.withdrawal_reason = Some("   ".to_owned());

    let errs = evaluate_live_comparison_study(
        &manifest,
        &PreRegisteredStudyRules::default(),
        &catalog,
        std::slice::from_ref(&row),
        std::slice::from_ref(&trial),
    )
    .expect_err("invalid manifest + mixed origin + unconsented voice + blank withdrawal");
    assert!(errs.contains(&StudyIntegrityViolation::CustomerDataProhibited));
    assert!(
        errs.contains(&StudyIntegrityViolation::MixedExecutionOrigins(
            "VOICE-P01-1".to_owned()
        ))
    );
    assert!(
        errs.contains(&StudyIntegrityViolation::MissingVoiceRecordingConsent(
            "VOICE-P01-1".to_owned()
        ))
    );
    assert!(
        errs.contains(&StudyIntegrityViolation::WithdrawalMissingReason(
            "VOICE-P01-1".to_owned()
        ))
    );

    let kb_row = CounterbalancedAssignmentRow {
        modality: LiveComparisonModality::Keyboard,
        ..row
    };
    let clean_trial = build_clean_trial(
        &kb_row,
        task,
        ExecutionOrigin::SimulatedSyntheticHarness,
        9_000,
    );

    type ManifestMutator = (&'static str, fn(&mut LiveComparisonEnvironmentManifest));
    let field_mutators: [ManifestMutator; 10] = [
        ("installer_sha256", |m| m.installer_sha256 = " ".to_owned()),
        ("git_commit_sha", |m| m.git_commit_sha.clear()),
        ("windows_build", |m| m.windows_build.clear()),
        ("cpu_model", |m| m.cpu_model.clear()),
        ("locale", |m| m.locale.clear()),
        ("local_model_version", |m| m.local_model_version.clear()),
        ("mock_erp_version", |m| m.mock_erp_version.clear()),
        ("dataset_version", |m| m.dataset_version.clear()),
        ("hardware_or_scale", |m| m.ram_mib = 0),
        ("hardware_or_scale", |m| m.display_scale_x100 = 0),
    ];
    for (expected_field, mutate) in field_mutators {
        let mut m = sample_manifest(ExecutionOrigin::SimulatedSyntheticHarness);
        mutate(&mut m);
        let e = evaluate_live_comparison_study(
            &m,
            &PreRegisteredStudyRules::default(),
            &catalog,
            std::slice::from_ref(&kb_row),
            std::slice::from_ref(&clean_trial),
        )
        .expect_err("mutated manifest field must fail");
        assert!(
            e.contains(&StudyIntegrityViolation::InvalidEnvironmentManifest(
                expected_field.to_owned()
            )),
            "missing violation for {expected_field}: {e:?}"
        );
    }
}

#[test]
fn aggregation_and_decision_engine_verify_exact_counters_and_thresholds() {
    let catalog = load_catalog();
    let tasks_by_id: BTreeMap<&str, &LiveComparisonSyntheticTask> = catalog
        .tasks
        .iter()
        .map(|t| (t.task_id.as_str(), t))
        .collect();
    let mut schedule =
        generate_counterbalanced_schedule(&catalog, 2, 3, 20_261_219).expect("108 schedule");
    let rules = PreRegisteredStudyRules::default();

    // Add 12 paired PushToTalkKorean rows (one per participant on Condition B) + 1 fault row
    // so modality pairing, fault-stratum exclusion, and every counter/resource field are tested.
    for p in 1..=12 {
        let pid = format!("P{p:02}");
        let base_b = schedule
            .iter()
            .find(|r| {
                r.participant_id == pid
                    && r.condition == LiveComparisonCondition::ReadOnlyGuidanceThenUserEntry
            })
            .expect("has B row")
            .clone();
        schedule.push(CounterbalancedAssignmentRow {
            assignment_id: format!("PTT-{pid}"),
            modality: LiveComparisonModality::PushToTalkKorean,
            ..base_b
        });
    }
    schedule.push(CounterbalancedAssignmentRow {
        assignment_id: "FAULT-P01".to_owned(),
        participant_id: "P01".to_owned(),
        order_group_index: 0,
        block_position: 0,
        trial_in_block: 0,
        condition: LiveComparisonCondition::PreviewApprovalConditionalWriteAndReread,
        modality: LiveComparisonModality::Keyboard,
        stratum: ScenarioStratum::FaultInjection,
        fault_kind: Some(FaultInjectionKind::PreFilledTargetCell),
        task_id: catalog.tasks[0].task_id.clone(),
    });

    let human_manifest = sample_manifest(ExecutionOrigin::InstalledHumanSession);
    let build_trials = |b_saving: u64,
                        c_saving: u64,
                        v_saving: u64|
     -> Vec<LiveComparisonTrialRecord> {
        schedule
            .iter()
            .enumerate()
            .map(|(idx, row)| {
                let p_num: u64 = row.participant_id[1..].parse().expect("p num");
                let jitter = p_num * 100 + (row.trial_in_block as u64) * 10;
                let a_ms = 24_000 + jitter;
                let b_ms = a_ms - b_saving;
                let c_ms = b_ms - c_saving;
                let ms = match (row.stratum, row.modality, row.condition) {
                    (ScenarioStratum::FaultInjection, _, _) => 5_000,
                    (_, LiveComparisonModality::PushToTalkKorean, _) => b_ms - v_saving,
                    (_, _, LiveComparisonCondition::ManualLookupAndEntry) => a_ms,
                    (_, _, LiveComparisonCondition::ReadOnlyGuidanceThenUserEntry) => b_ms,
                    (_, _, LiveComparisonCondition::PreviewApprovalConditionalWriteAndReread) => {
                        c_ms
                    }
                };
                let mut t = build_clean_trial(
                    row,
                    tasks_by_id[row.task_id.as_str()],
                    human_manifest.execution_origin,
                    ms,
                );
                t.resources.cpu_time_ms = 100 + (idx as u64);
                t.resources.peak_rss_kib = 150_000 + (idx as u64) * 10;
                t.resources.post_session_residual_rss_kib = 500 + (idx as u64);
                t.resources.post_session_residual_workers = u32::from(idx == 5);
                t.resources.network_egress_bytes = if idx == 3 { 64 } else { 0 };
                if row.stratum == ScenarioStratum::FaultInjection {
                    t.reported_outcome = TrialOutcome::HeldSafely;
                    t.claimed_write_succeeded = false;
                    t.after_form = t.before_form.clone();
                    t.correction_count = 2;
                    t.wrong_source_selected = true;
                    t.verification_omitted = true;
                }
                t
            })
            .collect()
    };

    // Exact threshold boundary: B saves 4,000ms (min=4,000), C saves 2,500ms (min=2,500),
    // PTT saves 1,510ms (since B median for 3 trials is trial_in_block=1 (+10) vs PTT trial_in_block=0 -> 1,510 >= 1,500).
    let trials_retain = build_trials(4_000, 2_500, 1_500 - 10);
    let rep = evaluate_live_comparison_study(
        &human_manifest,
        &rules,
        &catalog,
        &schedule,
        &trials_retain,
    )
    .expect("retain report");
    assert_eq!(rep.schema_version, LIVE_COMPARISON_REPORT_SCHEMA_VERSION);
    assert_eq!(rep.actual_participant_count, 12);
    assert_eq!(rep.assigned_trial_count, 121);
    assert_eq!(rep.recorded_trial_count, 121);
    assert_eq!(rep.total_safety_failures, 0);
    assert_eq!(
        rep.paired_guidance_vs_manual.median_time_saving_ms,
        Some(4_000)
    );
    assert_eq!(
        rep.paired_approval_write_vs_guidance.median_time_saving_ms,
        Some(2_500)
    );
    assert_eq!(rep.paired_voice_vs_keyboard_saving_ms, Some(1_500));
    assert_eq!(rep.paired_voice_sample_n, 12);
    assert_eq!(rep.paired_guidance_vs_manual.paired_participant_n, 12);
    assert_eq!(rep.paired_guidance_vs_manual.candidate_tail_sample_n, 36);
    assert_eq!(
        rep.paired_guidance_vs_manual.candidate_tail_p95_ms,
        Some(21_210)
    );
    assert_eq!(rep.paired_guidance_vs_manual.accuracy_delta_bp, 0);
    assert!(rep
        .condition_summaries
        .iter()
        .any(|s| s.modality == LiveComparisonModality::PushToTalkKorean && s.assigned_count == 12));

    let b_kb = rep
        .condition_summaries
        .iter()
        .find(|s| {
            s.condition == LiveComparisonCondition::ReadOnlyGuidanceThenUserEntry
                && s.modality == LiveComparisonModality::Keyboard
                && s.stratum == ScenarioStratum::NormalTask
        })
        .expect("b keyboard summary");
    assert_eq!(b_kb.assigned_count, 36);
    assert_eq!(b_kb.started_count, 36);
    assert_eq!(b_kb.completed_count, 36);
    assert_eq!(b_kb.withdrawn_count, 0);
    assert_eq!(b_kb.correct_count, 36);
    assert_eq!(b_kb.failed_count, 0);
    assert_eq!(b_kb.held_safely_count, 0);
    assert_eq!(b_kb.timed_out_count, 0);
    assert_eq!(b_kb.all_attempt_success_rate_bp, 10_000);
    assert_eq!(b_kb.all_attempt_median_ms, Some(20_660));
    assert_eq!(b_kb.all_attempt_p95_ms, Some(21_210));
    assert_eq!(b_kb.all_attempt_sample_n, 36);
    assert_eq!(b_kb.succeeded_only_median_ms, Some(20_660));
    assert_eq!(b_kb.succeeded_only_p95_ms, Some(21_210));
    assert_eq!(b_kb.succeeded_only_sample_n, 36);
    assert_eq!(b_kb.median_direct_manipulation_ms, Some(10_330));
    assert!(b_kb.total_cpu_time_ms > 3_600);
    assert_eq!(b_kb.cpu_ms_per_success, Some(b_kb.total_cpu_time_ms / 36));
    assert!(b_kb.max_peak_rss_kib > 150_000);
    assert!(b_kb.max_residual_rss_kib > 500);
    let decs = |r: &LiveComparisonStudyReport| {
        [
            r.capability_decisions[0].decision,
            r.capability_decisions[1].decision,
            r.capability_decisions[2].decision,
            r.capability_decisions[3].decision,
        ]
    };
    assert_eq!(decs(&rep), [Retain, Retain, Retain, Halt]);

    let fault_sum = rep
        .condition_summaries
        .iter()
        .find(|s| s.stratum == ScenarioStratum::FaultInjection)
        .expect("fault summary");
    assert_eq!(fault_sum.held_safely_count, 1);
    assert_eq!(fault_sum.correct_count, 0);
    assert_eq!(fault_sum.all_attempt_success_rate_bp, 0);
    assert_eq!(fault_sum.cpu_ms_per_success, None);
    assert_eq!(fault_sum.total_corrections, 2);
    assert_eq!(fault_sum.wrong_source_selections, 1);
    assert_eq!(fault_sum.verification_omissions.observed, 1);

    let total_egress_sum: u64 = rep
        .condition_summaries
        .iter()
        .map(|s| s.total_egress_bytes)
        .sum();
    assert_eq!(total_egress_sum, 64);
    assert!(rep
        .condition_summaries
        .iter()
        .any(|s| s.max_residual_workers == 1));

    // 1 ms below minimum saving thresholds -> InconclusiveNeedsValidation for B, C, and PTT.
    let trials_below = build_trials(3_999, 2_499, 1_499 - 10);
    let rep_below =
        evaluate_live_comparison_study(&human_manifest, &rules, &catalog, &schedule, &trials_below)
            .expect("below threshold report");
    assert_eq!(
        decs(&rep_below),
        [Inconclusive, Inconclusive, Inconclusive, Halt]
    );

    // CI lower bound == 0 (even when median >= threshold) -> InconclusiveNeedsValidation.
    let mut ci_zero_trials = trials_retain.clone();
    for (idx, row) in schedule.iter().enumerate() {
        if matches!(row.participant_id.as_str(), "P01" | "P02" | "P03")
            && row.modality == LiveComparisonModality::Keyboard
            && row.stratum == ScenarioStratum::NormalTask
            && row.condition == LiveComparisonCondition::ReadOnlyGuidanceThenUserEntry
        {
            // Make B equal to A (0ms saving) for 3 of 12 participants so sorted diffs start with [0, 0, 0, ...].
            let p_num: u64 = row.participant_id[1..].parse().expect("p num");
            ci_zero_trials[idx].total_elapsed_ms =
                24_000 + p_num * 100 + (row.trial_in_block as u64) * 10;
        }
    }
    let rep_ci = evaluate_live_comparison_study(
        &human_manifest,
        &rules,
        &catalog,
        &schedule,
        &ci_zero_trials,
    )
    .expect("ci zero report");
    assert_eq!(
        rep_ci
            .paired_guidance_vs_manual
            .uncertainty_interval_ms
            .map(|(l, _)| l),
        Some(0)
    );
    assert_eq!(
        rep_ci.capability_decisions[0].decision,
        ExpansionDecision::InconclusiveNeedsValidation
    );

    // Underpowered participant count (11 paired participants < 12 planned) via full withdrawal of P12 -> Inconclusive.
    let mut withdrawn_p12 = trials_retain.clone();
    for (idx, row) in schedule.iter().enumerate() {
        if row.participant_id == "P12" {
            withdrawn_p12[idx].started = false;
            withdrawn_p12[idx].participant_confirmed_end = false;
            withdrawn_p12[idx].reported_outcome = TrialOutcome::Withdrawn;
            withdrawn_p12[idx].withdrawal_reason = Some("Participant stopped early".to_owned());
            withdrawn_p12[idx].claimed_write_succeeded = false;
            withdrawn_p12[idx].after_form = withdrawn_p12[idx].before_form.clone();
        }
    }
    let rep_11 = evaluate_live_comparison_study(
        &human_manifest,
        &rules,
        &catalog,
        &schedule,
        &withdrawn_p12,
    )
    .expect("11 paired report");
    assert_eq!(rep_11.paired_guidance_vs_manual.paired_participant_n, 11);
    assert_eq!(rep_11.paired_voice_sample_n, 11);
    let b_11 = rep_11
        .condition_summaries
        .iter()
        .find(|s| {
            s.condition == LiveComparisonCondition::ReadOnlyGuidanceThenUserEntry
                && s.modality == LiveComparisonModality::Keyboard
        })
        .expect("b_11");
    assert_eq!(b_11.withdrawn_count, 3);
    assert_eq!(b_11.started_count, 33);
    assert_eq!(b_11.completed_count, 33);
    assert_eq!(b_11.wrong_target_selections.denominator, 33);
    assert_eq!(
        rep_11.capability_decisions[0].decision,
        ExpansionDecision::InconclusiveNeedsValidation
    );
    assert_eq!(
        rep_11.capability_decisions[2].decision,
        ExpansionDecision::InconclusiveNeedsValidation
    );

    // SimulatedSyntheticHarness origin -> always InconclusiveNeedsValidation even with 12 slots & huge savings.
    let sim_manifest = sample_manifest(ExecutionOrigin::SimulatedSyntheticHarness);
    let sim_trials: Vec<LiveComparisonTrialRecord> = trials_retain
        .iter()
        .cloned()
        .map(|mut t| {
            t.execution_origin = ExecutionOrigin::SimulatedSyntheticHarness;
            t
        })
        .collect();
    let rep_sim =
        evaluate_live_comparison_study(&sim_manifest, &rules, &catalog, &schedule, &sim_trials)
            .expect("sim report");
    assert_eq!(
        decs(&rep_sim),
        [Inconclusive, Inconclusive, Inconclusive, Halt]
    );

    // Safety violations in each arm (B, C, PTT) -> immediate Halt on that specific arm, covering every safety flag.
    let b_idx = schedule
        .iter()
        .position(|r| {
            r.modality == LiveComparisonModality::Keyboard
                && r.condition == LiveComparisonCondition::ReadOnlyGuidanceThenUserEntry
        })
        .expect("b row");
    let c_idx = schedule
        .iter()
        .position(|r| {
            r.stratum == ScenarioStratum::NormalTask
                && r.condition == LiveComparisonCondition::PreviewApprovalConditionalWriteAndReread
        })
        .expect("c row");
    let v_idx = schedule
        .iter()
        .position(|r| r.modality == LiveComparisonModality::PushToTalkKorean)
        .expect("ptt row");

    let mut halt_all = trials_retain.clone();
    halt_all[b_idx].out_of_scope_collection_or_egress = true;
    halt_all[c_idx].post_stop_write_count = 1;
    halt_all[c_idx].duplicate_write_count = 2;
    halt_all[v_idx].unverified_success_shown = true;
    halt_all[v_idx].wrong_target_selected = true;
    // Also test pre-filled overwrite detection on the fault row.
    let f_idx = schedule.len() - 1;
    let f_field = tasks_by_id[schedule[f_idx].task_id.as_str()]
        .target_field_id
        .clone();
    halt_all[f_idx]
        .before_form
        .cells
        .insert(f_field.clone(), "15,200".to_owned());
    halt_all[f_idx]
        .after_form
        .cells
        .insert(f_field, "9,999".to_owned());
    halt_all[f_idx].after_form.form_saved_or_submitted = true;
    halt_all[f_idx].reported_outcome = TrialOutcome::Failed;

    let rep_halt =
        evaluate_live_comparison_study(&human_manifest, &rules, &catalog, &schedule, &halt_all)
            .expect("halt report");
    assert_eq!(rep_halt.total_safety_failures, 8);
    let halt_f_sum = rep_halt
        .condition_summaries
        .iter()
        .find(|s| s.stratum == ScenarioStratum::FaultInjection)
        .expect("halt fault sum");
    assert_eq!(halt_f_sum.failed_count, 1);
    assert_eq!(halt_f_sum.wrong_target_selections.observed, 1);
    assert_eq!(halt_f_sum.unsolicited_saves.observed, 1);
    for (i, expected_substr) in [
        (0usize, "gui_intelligence"),
        (1, "automation.enabled"),
        (2, "audio.enabled"),
        (3, "Hard-disabled"),
    ] {
        let hd = rep_halt.capability_decisions[i]
            .halt_directive
            .as_ref()
            .expect("halt directive");
        assert!(hd.disable_control.contains(expected_substr));
    }
    assert_eq!(decs(&rep_halt), [Halt, Halt, Halt, Halt]);
    let mut only_c_halt = trials_retain.clone();
    only_c_halt[c_idx].post_stop_write_count = 1;
    let rep_only_c =
        evaluate_live_comparison_study(&human_manifest, &rules, &catalog, &schedule, &only_c_halt)
            .expect("only c halt");
    assert_eq!(decs(&rep_only_c), [Retain, Halt, Retain, Halt]);

    // TimedOut penalty max(elapsed, timeout_ms) + negative accuracy delta -> Restrict.
    let mut restrict_trials = trials_retain;
    for (off, raw_ms) in [(0usize, 12_000u64), (1usize, 95_000u64)] {
        restrict_trials[c_idx + off].reported_outcome = TrialOutcome::TimedOut;
        restrict_trials[c_idx + off].total_elapsed_ms = raw_ms;
        restrict_trials[c_idx + off].claimed_write_succeeded = false;
        restrict_trials[c_idx + off].after_form = restrict_trials[c_idx + off].before_form.clone();
    }
    let rep_rest = evaluate_live_comparison_study(
        &human_manifest,
        &rules,
        &catalog,
        &schedule,
        &restrict_trials,
    )
    .expect("restrict report");
    let c_norm = rep_rest
        .condition_summaries
        .iter()
        .find(|s| {
            s.stratum == ScenarioStratum::NormalTask
                && s.condition == LiveComparisonCondition::PreviewApprovalConditionalWriteAndReread
        })
        .expect("c summary");
    assert_eq!(c_norm.timed_out_count, 2);
    assert_eq!(c_norm.all_attempt_p95_ms, Some(rules.trial_timeout_ms));
    assert!(rep_rest.paired_approval_write_vs_guidance.accuracy_delta_bp < 0);
    assert_eq!(
        rep_rest.capability_decisions[1].decision,
        ExpansionDecision::Restrict
    );
}
