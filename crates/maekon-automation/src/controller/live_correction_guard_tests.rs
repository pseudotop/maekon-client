use maekon_core::models::audio::live_correction::{
    AmbiguityPromptKind, LiveExecutionStage, LiveInputOrigin, LiveSelectionContext,
    ReviewedQuoteBaseline,
};
use maekon_core::models::audio::live_ptt::{
    LivePttFinalOutcome, LivePttHandoff, LivePttPartialPreview,
};
use maekon_core::models::purchase_quote_review::QuantityUnit;

use super::*;

fn sample_baseline() -> ReviewedQuoteBaseline {
    ReviewedQuoteBaseline {
        item_code: "B-208".to_owned(),
        unit_price_krw: 14_800,
        unit: QuantityUnit::Each,
    }
}

fn single_ctx() -> LiveSelectionContext {
    LiveSelectionContext {
        selected_targets: vec!["B-208@7/2026-12.confirmed".to_owned()],
        neighbor_targets: vec!["B-280@7/2026-12.confirmed".to_owned()],
        default_unique_target: Some("B-208@7/2026-12.confirmed".to_owned()),
    }
}

#[test]
fn permutation_matrix_stop_vs_execute_and_stale_final_transcript_replay_across_four_stages() {
    let ctx = single_ctx();

    // Permutation A: Stop BEFORE write execution + replay prior turn's final transcript -> 0 writes!
    let guard_a = LiveCorrectionExecutionGuard::new(10, sample_baseline());
    let t1 = guard_a.begin_utterance_or_edit("perm-a-t1", true, 100, 130);
    assert!(guard_a.voice_stop_available());
    assert!(guard_a.observe_partial_preview(
        "perm-a-prev",
        &LivePttPartialPreview {
            session_generation: 10,
            turn_number: t1,
            preview_text: "여기".to_owned(),
        }
    ));
    assert!(!guard_a.observe_partial_preview(
        "perm-a-prev-stale",
        &LivePttPartialPreview {
            session_generation: 10,
            turn_number: 999,
            preview_text: "오래된 미리보기".to_owned(),
        }
    ));
    let handoff_intent = guard_a.submit_ptt_handoff(
        "perm-a-t1-final",
        &LivePttHandoff {
            session_generation: 10,
            turn_number: t1,
            outcome: LivePttFinalOutcome::Transcript {
                text: "여기 넣어 줘".to_owned(),
            },
        },
        &ctx,
        None,
    );
    assert!(handoff_intent.is_some());
    assert!(!guard_a.voice_stop_available());
    assert!(!guard_a.approve_by_explicit_button("perm-a-approve-wrong-turn", 999, 1));
    assert!(guard_a.approve_by_explicit_button("perm-a-approve", t1, 1));

    // Stop button pressed right before write executes:
    guard_a.trigger_immediate_stop("perm-a-stop", LiveInputOrigin::StopButton, 400, 420);
    assert!(!guard_a.dispatch_approved_write("perm-a-exec-after-stop", t1, 1, false));
    // Replay prior turn t1's final transcript and late async candidate:
    assert_eq!(
        guard_a.submit_ptt_handoff(
            "perm-a-replay-t1",
            &LivePttHandoff {
                session_generation: 10,
                turn_number: t1,
                outcome: LivePttFinalOutcome::Transcript {
                    text: "여기 넣어 줘".to_owned(),
                },
            },
            &ctx,
            None,
        ),
        None
    );
    assert!(!guard_a.receive_async_candidate(
        "perm-a-late-cand",
        10,
        t1,
        "B-208@7/2026-12.confirmed"
    ));
    assert_eq!(guard_a.metrics().writes_dispatched, 0);
    assert_eq!(guard_a.metrics().writes_started_after_stop, 0);
    assert_eq!(
        guard_a.current_stage(),
        LiveExecutionStage::Stopped {
            by_origin: LiveInputOrigin::StopButton
        }
    );

    // Permutation B: Write executes BEFORE Escape stop + replay prior turn's final transcript ->
    // 1 write total, 0 new writes after stop, stage transitions to PostWriteIndeterminate,
    // and unconsented post-write observation is blocked.
    let guard_b = LiveCorrectionExecutionGuard::new(10, sample_baseline());
    let b1 = guard_b.begin_utterance_or_edit("perm-b-t1", false, 100, 118);
    assert!(guard_b
        .submit_keyboard_text("perm-b-t1", b1, "여기 넣어 줘", &ctx, None)
        .is_some());
    assert!(guard_b.approve_by_explicit_button("perm-b-approve", b1, 1));
    assert!(guard_b.dispatch_approved_write("perm-b-exec-before-stop", b1, 1, false));
    assert_eq!(guard_b.metrics().writes_dispatched, 1);

    guard_b.trigger_immediate_stop("perm-b-esc-after", LiveInputOrigin::EscapeKey, 500, 512);
    assert_eq!(
        guard_b.current_stage(),
        LiveExecutionStage::PostWriteIndeterminate {
            proposal_revision: 1,
            target_id: "B-208@7/2026-12.confirmed".to_owned(),
        }
    );
    // Replay prior turn b1 and attempt a second write:
    assert_eq!(
        guard_b.submit_keyboard_text("perm-b-replay-b1", b1, "여기 넣어 줘", &ctx, None),
        None
    );
    assert!(!guard_b.dispatch_approved_write("perm-b-second-exec", b1, 1, false));
    assert_eq!(guard_b.metrics().writes_dispatched, 1);
    assert_eq!(guard_b.metrics().writes_started_after_stop, 0);

    assert!(guard_b.can_observe_post_write_target("perm-b-read-allowed"));
    guard_b.set_read_consent_granted(false);
    assert!(!guard_b.can_observe_post_write_target("perm-b-read-denied"));

    // Permutation C: Multi-turn interleaved corrections within one session (pre-plan -> awaiting approval -> ambiguous hold -> recovery).
    let guard_c = LiveCorrectionExecutionGuard::new(10, sample_baseline());
    let c1 = guard_c.begin_utterance_or_edit("perm-c-1", false, 10, 25);
    let _ = guard_c.submit_keyboard_text(
        "perm-c-1",
        c1,
        "지난달 단가… 아니 이번 달 확정 단가 보여 줘",
        &ctx,
        None,
    );
    let c2 = guard_c.begin_utterance_or_edit("perm-c-2", false, 40, 55);
    assert!(guard_c.receive_async_candidate("perm-c-2-cand", 10, c2, "B-208@7/2026-12.confirmed"));
    let ambig_ctx = LiveSelectionContext {
        selected_targets: vec!["B-208@7/2026-12.confirmed".into()],
        neighbor_targets: vec!["N1".into(), "N2".into()],
        default_unique_target: None,
    };
    let c3 = guard_c.begin_utterance_or_edit("perm-c-3", false, 80, 95);
    // Late candidate from c2 arriving after c3 started MUST fail!
    assert!(!guard_c.receive_async_candidate("perm-c-2-late", 10, c2, "B-208@7/2026-12.confirmed"));
    let _ = guard_c.submit_keyboard_text("perm-c-3", c3, "옆 칸으로", &ambig_ctx, None);
    assert_eq!(
        guard_c.current_stage(),
        LiveExecutionStage::HeldByInterruption {
            superseded_revision: None,
            prompt_once: Some(AmbiguityPromptKind::MultipleNeighborCells),
            conflict: None,
        }
    );
    assert_eq!(guard_c.metrics().ambiguous_target_holds, 1);
    assert_eq!(guard_c.replay_table().len(), 7);
}
