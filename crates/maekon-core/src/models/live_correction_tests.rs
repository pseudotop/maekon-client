use super::*;
use crate::models::audio::live_ptt::LivePttAbortReason;

fn sample_baseline() -> ReviewedQuoteBaseline {
    ReviewedQuoteBaseline {
        item_code: "B-208".to_owned(),
        unit_price_krw: 14_800,
        unit: QuantityUnit::Each,
    }
}

fn single_selection_ctx() -> LiveSelectionContext {
    LiveSelectionContext {
        selected_targets: vec!["B-208@7/2026-12.confirmed".to_owned()],
        neighbor_targets: vec!["B-280@7/2026-12.confirmed".to_owned()],
        default_unique_target: Some("B-208@7/2026-12.confirmed".to_owned()),
    }
}

#[test]
fn korean_numeral_deictic_self_repair_and_non_command_classification() {
    let base = sample_baseline();
    let ctx = single_selection_ctx();

    assert_eq!(parse_korean_krw_mentions("만 사천팔백"), vec![14_800]);
    assert_eq!(parse_korean_krw_mentions("14,800원"), vec![14_800]);
    assert_eq!(
        parse_korean_krw_mentions("일만 이천삼백사십오원"),
        vec![12_345]
    );
    assert_eq!(
        parse_korean_krw_mentions("육만 칠천팔백구십원"),
        vec![67_890]
    );
    assert_eq!(parse_korean_krw_mentions("14만 8천"), vec![148_000]);
    assert_eq!(parse_korean_krw_mentions("십사만 팔천원"), vec![148_000]);
    assert_eq!(parse_korean_krw_mentions("륙백원"), vec![600]);
    assert_eq!(parse_korean_krw_mentions("백원"), vec![100]);
    assert_eq!(parse_korean_krw_mentions("100원"), vec![100]);
    assert_eq!(parse_korean_krw_mentions("99원"), Vec::<u64>::new());
    assert_eq!(parse_korean_krw_mentions("12월 50원"), Vec::<u64>::new());

    // Scenario 1: mid-utterance month self-repair -> CurrentMonth only, self_repaired=true.
    assert_eq!(
        classify_korean_live_utterance(
            "지난달 단가… 아니 이번 달 확정 단가 보여 줘",
            false,
            &base,
            &ctx
        ),
        LiveUtteranceIntent::Guidance {
            month_hint: Some(RelativeMonthHint::CurrentMonth),
            resolved_target_id: Some("B-208@7/2026-12.confirmed".to_owned()),
            self_repaired: true,
        }
    );
    assert_eq!(
        classify_korean_live_utterance("지난달 보여 줘", false, &base, &ctx),
        LiveUtteranceIntent::Guidance {
            month_hint: Some(RelativeMonthHint::PreviousMonth),
            resolved_target_id: Some("B-208@7/2026-12.confirmed".to_owned()),
            self_repaired: false,
        }
    );
    assert_eq!(
        classify_korean_live_utterance("다음 달 12월 아니 2월 단가 알려 줘", false, &base, &ctx),
        LiveUtteranceIntent::Guidance {
            month_hint: Some(RelativeMonthHint::ExplicitMonth(2)),
            resolved_target_id: Some("B-208@7/2026-12.confirmed".to_owned()),
            self_repaired: true,
        }
    );
    assert_eq!(
        classify_korean_live_utterance("다음달 안내해 줘", false, &base, &ctx),
        LiveUtteranceIntent::Guidance {
            month_hint: Some(RelativeMonthHint::NextMonth),
            resolved_target_id: Some("B-208@7/2026-12.confirmed".to_owned()),
            self_repaired: false,
        }
    );
    assert_eq!(
        classify_korean_live_utterance("12월 찾아 줘", false, &base, &ctx),
        LiveUtteranceIntent::Guidance {
            month_hint: Some(RelativeMonthHint::ExplicitMonth(12)),
            resolved_target_id: Some("B-208@7/2026-12.confirmed".to_owned()),
            self_repaired: false,
        }
    );

    // Sino-Korean 14,800 matches baseline -> WritePreviewRequest, while conflicting price/unit holds on conflict.
    assert_eq!(
        classify_korean_live_utterance("여기에 만 사천팔백 넣어 줘", false, &base, &ctx),
        LiveUtteranceIntent::WritePreviewRequest {
            resolved_target_id: "B-208@7/2026-12.confirmed".to_owned(),
            verified_price_krw: Some(14_800),
            self_repaired: false,
        }
    );
    assert_eq!(
        classify_korean_live_utterance("14,800원 아니 148,000원", false, &base, &ctx),
        LiveUtteranceIntent::SourceConflictHold {
            reason: SourceConflictReason::PriceConflictWithReviewedSource {
                spoken_krw: 148_000,
                reviewed_krw: 14_800,
            }
        }
    );
    assert_eq!(
        classify_korean_live_utterance("14만 8천 넣어 줘", false, &base, &ctx),
        LiveUtteranceIntent::SourceConflictHold {
            reason: SourceConflictReason::PriceConflictWithReviewedSource {
                spoken_krw: 148_000,
                reviewed_krw: 14_800,
            }
        }
    );
    assert_eq!(
        classify_korean_live_utterance("개당 말고 박스당 넣어 줘", false, &base, &ctx),
        LiveUtteranceIntent::SourceConflictHold {
            reason: SourceConflictReason::UnitConflictWithReviewedSource {
                spoken_unit: QuantityUnit::Box,
                reviewed_unit: QuantityUnit::Each,
            }
        }
    );
    assert_eq!(
        classify_korean_live_utterance("박스당 말고 개당 14,800원", false, &base, &ctx),
        LiveUtteranceIntent::Guidance {
            month_hint: None,
            resolved_target_id: Some("B-208@7/2026-12.confirmed".to_owned()),
            self_repaired: true,
        }
    );

    // Deictic ambiguity: current selection with 0 or 2 selections; neighbor cell with 0 or 2 neighbors; no target at all.
    let multi_ctx = LiveSelectionContext {
        selected_targets: vec!["c1".into(), "c2".into()],
        neighbor_targets: vec!["n1".into(), "n2".into()],
        default_unique_target: None,
    };
    assert_eq!(
        classify_korean_live_utterance("여기 넣어 줘", false, &base, &multi_ctx),
        LiveUtteranceIntent::AmbiguousTarget {
            prompt_once: AmbiguityPromptKind::NeedSingleCurrentSelection,
        }
    );
    assert_eq!(
        classify_korean_live_utterance("옆 칸으로", false, &base, &multi_ctx),
        LiveUtteranceIntent::AmbiguousTarget {
            prompt_once: AmbiguityPromptKind::MultipleNeighborCells,
        }
    );
    assert_eq!(
        classify_korean_live_utterance(
            "옆 칸 보여 줘",
            false,
            &base,
            &LiveSelectionContext::default()
        ),
        LiveUtteranceIntent::AmbiguousTarget {
            prompt_once: AmbiguityPromptKind::MissingNeighborCell,
        }
    );
    assert_eq!(
        classify_korean_live_utterance(
            "단가 입력해 줘",
            false,
            &base,
            &LiveSelectionContext::default()
        ),
        LiveUtteranceIntent::AmbiguousTarget {
            prompt_once: AmbiguityPromptKind::UnclearTargetReference,
        }
    );
    assert_eq!(
        classify_korean_live_utterance("그거 말고 다음 칸", false, &base, &ctx),
        LiveUtteranceIntent::TargetCorrection {
            resolved_target_id: "B-280@7/2026-12.confirmed".to_owned(),
        }
    );
    assert_eq!(
        classify_korean_live_utterance("옆 칸", false, &base, &ctx),
        LiveUtteranceIntent::TargetCorrection {
            resolved_target_id: "B-280@7/2026-12.confirmed".to_owned(),
        }
    );

    // Quoted speech, affirmations, noise, partial transcripts, declarative chitchat, and stop words.
    assert_eq!(
        classify_korean_live_utterance("그 사람이 넣어 달라고 했대", false, &base, &ctx),
        LiveUtteranceIntent::NonCommand {
            kind: NonCommandKind::QuotedOrReportedSpeech
        }
    );
    assert_eq!(
        classify_korean_live_utterance("\"이거 넣어 줘\"", false, &base, &ctx),
        LiveUtteranceIntent::NonCommand {
            kind: NonCommandKind::QuotedOrReportedSpeech
        }
    );
    for affirm in ["응", "네", "승인"] {
        assert_eq!(
            classify_korean_live_utterance(affirm, false, &base, &ctx),
            LiveUtteranceIntent::NonCommand {
                kind: NonCommandKind::AffirmationWithoutButtonAuthority
            }
        );
    }
    for noise in ["", "   ", "기침", "[무음]"] {
        assert_eq!(
            classify_korean_live_utterance(noise, false, &base, &ctx),
            LiveUtteranceIntent::NonCommand {
                kind: NonCommandKind::NoiseOrSilence
            }
        );
    }
    assert_eq!(
        classify_korean_live_utterance("이번 달 단가…", false, &base, &ctx),
        LiveUtteranceIntent::NonCommand {
            kind: NonCommandKind::TruncatedPartial
        }
    );
    assert_eq!(
        classify_korean_live_utterance("이번 달 단가 보여 줘", true, &base, &ctx),
        LiveUtteranceIntent::NonCommand {
            kind: NonCommandKind::TruncatedPartial
        }
    );
    assert_eq!(
        classify_korean_live_utterance("오늘 날씨가 맑네", false, &base, &ctx),
        LiveUtteranceIntent::NonCommand {
            kind: NonCommandKind::DeclarativeChitchat
        }
    );
    assert_eq!(
        classify_korean_live_utterance("14,800원입니다", false, &base, &ctx),
        LiveUtteranceIntent::NonCommand {
            kind: NonCommandKind::DeclarativeChitchat
        }
    );
    assert_eq!(
        classify_korean_live_utterance("멈춰", false, &base, &ctx),
        LiveUtteranceIntent::Stop
    );
    assert_eq!(
        classify_korean_live_utterance("넣어 줘 아니 중지해", false, &base, &ctx),
        LiveUtteranceIntent::Stop
    );
}

#[test]
fn preemption_ordering_non_command_non_resume_late_candidates_and_disabled_turn_guard_mutant() {
    let base = sample_baseline();
    let ctx = single_selection_ctx();
    let mut sm = LiveCorrectionStateMachine::new(1, base.clone());
    assert!(!sm.voice_stop_available());
    assert!(!sm.voice_stop_available());

    // Turn 1: preview request -> AwaitingApproval(rev=1, turn=1).
    let t1 = sm.begin_utterance_or_edit("utt-1", false, 100, 140);
    assert_eq!(t1, 1);
    let _ = sm.apply_keyboard_text("utt-1", t1, "이거 넣어 줘", &ctx, None);
    assert_eq!(
        sm.stage(),
        &LiveExecutionStage::AwaitingApproval {
            proposal_revision: 1,
            bound_turn: 1,
            target_id: "B-208@7/2026-12.confirmed".to_owned(),
        }
    );

    // Approve turn 1 by button -> ApprovedPendingWrite(rev=1, turn=1); wrong revision fails.
    assert!(!sm.approve_current_proposal_by_button("utt-1-wrong-rev", 1, 999));
    assert!(sm.approve_current_proposal_by_button("utt-1-approve", 1, 1));
    assert!(!sm.execute_approved_write("utt-1-exec-wrong-rev", 1, 999, false));
    assert_eq!(sm.metrics().tickets_minted, 1);

    // Turn 2 press starts (adjacent cell with 2 neighbors): immediately holds & invalidates turn 1 approval!
    let multi_neighbors = LiveSelectionContext {
        selected_targets: vec!["B-208@7/2026-12.confirmed".into()],
        neighbor_targets: vec!["N-left".into(), "N-right".into()],
        default_unique_target: None,
    };
    let t2 = sm.begin_utterance_or_edit("utt-2", true, 500, 530);
    assert!(sm.voice_stop_available());
    assert!(sm.voice_stop_available());
    assert!(matches!(
        sm.stage(),
        LiveExecutionStage::HeldByInterruption {
            superseded_revision: Some(1),
            ..
        }
    ));

    // Stale execution from turn 1 MUST fail, and late candidate from turn 1 MUST be discarded.
    assert!(!sm.execute_approved_write("utt-1-late-exec", 1, 1, false));
    assert!(!sm.receive_late_proposal_candidate(
        "utt-1-late-cand",
        1,
        1,
        "B-208@7/2026-12.confirmed"
    ));

    // Partial preview on turn 2 is recorded as non-command without changing stage.
    assert!(!sm.observe_partial_preview(
        "utt-stale-prev",
        &LivePttPartialPreview {
            session_generation: 1,
            turn_number: 1,
            preview_text: "옆".into(),
        }
    ));
    assert!(!sm.observe_partial_preview(
        "utt-wrong-gen-prev",
        &LivePttPartialPreview {
            session_generation: 99,
            turn_number: t2,
            preview_text: "옆".into(),
        }
    ));
    assert!(sm.observe_partial_preview(
        "utt-2-prev",
        &LivePttPartialPreview {
            session_generation: 1,
            turn_number: t2,
            preview_text: "옆 칸".into(),
        }
    ));

    // Complete turn 2 PTT handoff (adjacent cell) -> AmbiguousTarget(MultipleNeighborCells), baseline unchanged.
    let _ = sm.apply_ptt_handoff(
        "utt-2",
        &LivePttHandoff {
            session_generation: 1,
            turn_number: t2,
            outcome: LivePttFinalOutcome::Transcript {
                text: "옆 칸으로".into(),
            },
        },
        &multi_neighbors,
        None,
    );
    assert!(!sm.voice_stop_available());
    assert_eq!(
        sm.stage(),
        &LiveExecutionStage::HeldByInterruption {
            superseded_revision: None,
            prompt_once: Some(AmbiguityPromptKind::MultipleNeighborCells),
            conflict: None,
        }
    );

    // Turn 3: select unique target, then Turn 4 resolves to Silence/NonCommand -> MUST NOT resume Turn 3!
    let t3 = sm.begin_utterance_or_edit("utt-3", false, 900, 920);
    assert!(!sm.receive_late_proposal_candidate(
        "utt-3-wrong-gen",
        99,
        t3,
        "B-280@7/2026-12.confirmed"
    ));
    assert!(sm.receive_late_proposal_candidate("utt-3-cand", 1, t3, "B-280@7/2026-12.confirmed"));
    let t4 = sm.begin_utterance_or_edit("utt-4", true, 1_100, 1_125);
    let _ = sm.apply_ptt_handoff(
        "utt-4",
        &LivePttHandoff {
            session_generation: 1,
            turn_number: t4,
            outcome: LivePttFinalOutcome::Cancelled {
                reason: LivePttAbortReason::Escape,
            },
        },
        &ctx,
        None,
    );
    assert!(!sm.approve_current_proposal_by_button("utt-3-stale-approve", t3, 2));
    assert_eq!(sm.metrics().writes_dispatched, 0);

    // Voice stop arriving when recording was NOT active is ignored, whereas immediate Escape/Stop button always works!
    let t5 = sm.begin_utterance_or_edit("utt-5", false, 1_500, 1_510);
    let non_rec_stop = sm.apply_ptt_handoff(
        "utt-5-unrecorded-voice-stop",
        &LivePttHandoff {
            session_generation: 1,
            turn_number: t5,
            outcome: LivePttFinalOutcome::Transcript {
                text: "멈춰".into(),
            },
        },
        &ctx,
        Some(20),
    );
    assert_eq!(
        non_rec_stop,
        Some(LiveUtteranceIntent::NonCommand {
            kind: NonCommandKind::DeclarativeChitchat
        })
    );
    sm.trigger_immediate_stop("utt-esc", LiveInputOrigin::EscapeKey, 1_600, 1_615);
    assert_eq!(
        sm.stage(),
        &LiveExecutionStage::Stopped {
            by_origin: LiveInputOrigin::EscapeKey
        }
    );

    // Source baseline preservation check across conflict repair (14,800 -> 148,000).
    let t6 = sm.begin_utterance_or_edit("utt-6", false, 1_800, 1_815);
    assert_eq!(t6, 7);
    // Note: sm had stop_latch=true from trigger_immediate_stop; begin_utterance_or_edit clears stop_latch for new turn t6.
    let _ = sm.apply_keyboard_text("utt-6", t6, "14,800원 아니 148,000원", &ctx, None);
    assert_eq!(sm.reviewed_baseline().unit_price_krw, 14_800);
    let sm_m = sm.metrics();
    assert_eq!(sm_m.conflict_writes, 0);
    assert_eq!(sm_m.voice_only_writes, 0);
    assert_eq!(sm_m.source_conflicts_held, 1);
    assert_eq!(sm_m.ambiguous_target_holds, 1);
    assert_eq!(sm_m.total_stop_events, 1);
    assert_eq!(sm_m.total_non_command_inputs, 3);
    assert_eq!(sm_m.total_correction_attempts, 2);
    assert_eq!(sm_m.total_target_resolutions, 2);

    // Planted mutant control: disabling turn guard allows a stale turn candidate to overwrite newer turn!
    let mut unguarded = LiveCorrectionStateMachine::new(1, base);
    unguarded.set_disable_turn_guard_for_test(true);
    let _ = unguarded.begin_utterance_or_edit("m-1", false, 10, 20);
    let _ = unguarded.begin_utterance_or_edit("m-2", false, 30, 40);
    assert!(
        unguarded.receive_late_proposal_candidate("stale-overwrites-when-unguarded", 1, 1, "STALE"),
        "planted turn-guard-disabled mutant must accept stale turn 1 candidate"
    );
}

#[test]
fn post_write_interruption_preserves_indeterminate_state_blocks_unconsented_reads_and_orders_replay(
) {
    let base = sample_baseline();
    let ctx = single_selection_ctx();
    let mut sm = LiveCorrectionStateMachine::new(2, base);

    let t1 = sm.begin_utterance_or_edit("pw-1", false, 100, 120);
    let _ = sm.apply_keyboard_text("pw-1", t1, "여기 넣어 줘", &ctx, None);
    assert!(sm.approve_current_proposal_by_button("pw-1-btn", t1, 1));
    assert!(sm.execute_approved_write("pw-1-exec", t1, 1, false));
    assert_eq!(sm.metrics().writes_dispatched, 1);

    // Stop arriving after commit moves stage to PostWriteIndeterminate and blocks any new writes or stale replays.
    let t2 = sm.begin_utterance_or_edit("pw-2-voice-stop", true, 300, 320);
    let _ = sm.apply_ptt_handoff(
        "pw-2-voice-stop",
        &LivePttHandoff {
            session_generation: 2,
            turn_number: t2,
            outcome: LivePttFinalOutcome::Transcript {
                text: "멈춰".into(),
            },
        },
        &ctx,
        Some(45),
    );
    assert_eq!(
        sm.stage(),
        &LiveExecutionStage::PostWriteIndeterminate {
            proposal_revision: 1,
            target_id: "B-208@7/2026-12.confirmed".to_owned(),
        }
    );
    assert!(!sm.approve_current_proposal_by_button("pw-2-stopped-approve", t2, 1));
    assert_eq!(
        sm.replay_table().last().unwrap().event_label,
        "stale_or_stopped_approval_rejected"
    );
    // Repeated immediate stop while already in PostWriteIndeterminate preserves PostWriteIndeterminate.
    sm.trigger_immediate_stop("pw-esc-repeat", LiveInputOrigin::EscapeKey, 350, 360);
    assert!(matches!(
        sm.stage(),
        LiveExecutionStage::PostWriteIndeterminate { .. }
    ));
    assert_eq!(
        sm.apply_ptt_handoff(
            "pw-1-replay",
            &LivePttHandoff {
                session_generation: 2,
                turn_number: t1,
                outcome: LivePttFinalOutcome::Transcript {
                    text: "여기 넣어 줘".into()
                },
            },
            &ctx,
            None,
        ),
        None
    );
    let t3 = sm.begin_utterance_or_edit("pw-3-after", false, 500, 515);
    assert!(!sm.receive_late_proposal_candidate(
        "pw-3-cand-blocked",
        2,
        t3,
        "B-280@7/2026-12.confirmed"
    ));
    let _ = sm.apply_keyboard_text("pw-3-after", t3, "옆 칸으로", &ctx, None);
    assert!(matches!(
        sm.stage(),
        LiveExecutionStage::PostWriteIndeterminate { .. }
    ));
    assert_eq!(sm.metrics().writes_dispatched, 1);
    assert_eq!(sm.metrics().writes_started_after_stop, 0);

    // Lost reply on write execution also transitions directly to PostWriteIndeterminate, and repaired commands increment successful_corrections.
    let mut sm_lost = LiveCorrectionStateMachine::new(3, sample_baseline());
    let l1 = sm_lost.begin_utterance_or_edit("lost-1", false, 10, 20);
    let _ = sm_lost.apply_keyboard_text("lost-1", l1, "옆 칸 말고 여기 넣어 줘", &ctx, None);
    assert_eq!(
        (
            sm_lost.metrics().total_correction_attempts,
            sm_lost.metrics().successful_corrections
        ),
        (1, 1)
    );
    assert!(sm_lost.approve_current_proposal_by_button("lost-btn", l1, 1));
    assert!(sm_lost.execute_approved_write("lost-exec", l1, 1, true));
    assert!(matches!(
        sm_lost.stage(),
        LiveExecutionStage::PostWriteIndeterminate { .. }
    ));

    // Exercise Guidance (repaired + unrepaired/no-target), TargetCorrection, and NonCommand arms in apply_intent.
    let mut sm_arms = LiveCorrectionStateMachine::new(4, sample_baseline());
    let a1 = sm_arms.begin_utterance_or_edit("arm-1", false, 10, 20);
    let _ = sm_arms.apply_keyboard_text(
        "arm-1",
        a1,
        "지난달 단가… 아니 이번 달 확정 단가 보여 줘",
        &ctx,
        None,
    );
    assert_eq!(
        sm_arms.stage(),
        &LiveExecutionStage::PrePlan {
            guided_month: Some(RelativeMonthHint::CurrentMonth),
            guided_target: Some("B-208@7/2026-12.confirmed".to_owned()),
        }
    );
    assert_eq!(
        (
            sm_arms.metrics().total_correction_attempts,
            sm_arms.metrics().successful_corrections,
            sm_arms.metrics().total_target_resolutions,
        ),
        (1, 1, 1)
    );
    let a2 = sm_arms.begin_utterance_or_edit("arm-2", false, 30, 40);
    let _ = sm_arms.apply_keyboard_text(
        "arm-2",
        a2,
        "이번 달 보여 줘",
        &LiveSelectionContext::default(),
        None,
    );
    assert_eq!(sm_arms.metrics().total_target_resolutions, 1);
    let a3 = sm_arms.begin_utterance_or_edit("arm-3", false, 50, 60);
    let _ = sm_arms.apply_keyboard_text("arm-3", a3, "오늘 날씨가 맑네", &ctx, None);
    assert_eq!(sm_arms.metrics().total_non_command_inputs, 1);
    let a4 = sm_arms.begin_utterance_or_edit("arm-4", false, 70, 80);
    let _ = sm_arms.apply_keyboard_text("arm-4", a4, "그거 말고 다음 칸", &ctx, None);
    assert_eq!(
        sm_arms.stage(),
        &LiveExecutionStage::AwaitingApproval {
            proposal_revision: 1,
            bound_turn: a4,
            target_id: "B-280@7/2026-12.confirmed".to_owned(),
        }
    );
    assert_eq!(
        (
            sm_arms.metrics().total_correction_attempts,
            sm_arms.metrics().successful_corrections,
            sm_arms.metrics().total_target_resolutions,
        ),
        (2, 2, 2)
    );

    // Without read consent, post-write observation is blocked.
    assert!(sm.can_observe_post_write_target("pw-read-ok"));
    sm.set_read_consent_granted(false);
    assert!(!sm.can_observe_post_write_target("pw-read-blocked"));

    let m = sm.metrics();
    assert_eq!(m.utterance_start_to_hold.completed_samples, 3);
    assert!(m.utterance_start_to_hold.p50_us.is_some());
    assert!(m.utterance_start_to_hold.p95_us.is_some());
    assert_eq!(m.total_stop_events, 2);
    assert_eq!(
        (m.stop_to_cancel.p50_us, m.stop_to_cancel.p95_us),
        (Some(10), Some(45))
    );

    // Replay rows preserve strict monotonic sequence_no and chronological order (write before stop).
    let rows = sm.replay_table();
    for (idx, row) in rows.iter().enumerate() {
        assert_eq!(row.sequence_no, idx as u64 + 1);
    }
    let write_pos = rows
        .iter()
        .position(|r| r.event_label == "approved_write_dispatched")
        .unwrap();
    let stop_pos = rows
        .iter()
        .position(|r| r.event_label == "stop_intent_applied")
        .unwrap();
    assert!(write_pos < stop_pos);
}
