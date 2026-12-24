[English](./live-korean-correction.md) | [한국어](./live-korean-correction.ko.md)

# Korean Instruction Correction, Preemption, and Stale-Turn Blocking Contract (`MK-LIVE-03.2`, `#14448`)

Defines how Maekon processes mid-utterance Korean self-repairs (`"지난달… 아니, 이번 달"`, `"그거 말고 옆 칸"`, `"멈춰"`), unifies keyboard and push-to-talk intent interpretation, and blocks stale transcripts, async candidates, or superseded approvals from overwriting newer user intent.

## Unified Intent Pipeline (`classify_korean_live_utterance`)

Both keyboard text and finalized push-to-talk transcripts (`LivePttHandoff` from `#14446`) pass through `maekon_core::models::audio::live_correction::classify_korean_live_utterance`:

| Classified Intent | Trigger Examples | Side-Effect Boundary |
|---|---|---|
| `guidance` | `"지난달 단가… 아니 이번 달 확정 단가 보여 줘"` | Updates read-only guidance to the final post-repair clause only; **0 tickets, 0 writes**. |
| `write_preview_request` | `"이거 넣어 줘"`, `"여기에 만 사천팔백 넣어 줘"` | Proposes a new `AwaitingApproval` preview revision; **requires separate explicit button approval** (`voice_only_writes == 0`). |
| `target_correction` | `"옆 칸으로"`, `"그거 말고 옆 칸"` | Invalidates prior preview/approval and issues a new proposal revision only when the target is unique. |
| `ambiguous_target` | `"여기"` (`!= 1` selection), `"옆 칸"` (`0` or `>= 2` neighbors) | Holds pending execution and requests re-designation once; **0 tickets, 0 writes**. |
| `source_conflict_hold` | `"14,800원 아니 148,000원"`, `"14만 8천"`, `"개당 말고 박스당"` | Compares integer KRW (`만 사천팔백` == `14,800` vs `14만 8천` == `148,000`) and unit against the immutable reviewed quote baseline; holds on conflict without converting or overwriting source data (`conflict_writes == 0`). |
| `stop` | `"멈춰"`, `"중지"`, `Stop` button, `Escape` | Cancels pending work immediately; spoken stop applies only while recording was active, whereas `Stop` button and `Escape` bypass STT at all times. |
| `non_command` | `"그 사람이 넣어 달라고 했대"`, `"응"`, cough, silence, partial preview | Quoted/reported speech, declarative talk, affirmations, and partial previews mint **0 tickets** and execute **0 writes** (`non_command_false_actions == 0`). |

## Ordering, Preemption, and Four-Stage Interruption (`LiveCorrectionStateMachine`)

Each session separates **`session_generation`**, **`utterance_turn`**, and **`proposal_revision`**:

1. **Immediate Hold on Utterance/Edit Start**: Starting a new push-to-talk press or keyboard correction (`begin_utterance_or_edit`) increments `utterance_turn`, holds any `AwaitingApproval` or `ApprovedPendingWrite` stage (`HeldByInterruption`), invalidates prior approvals, and **never auto-resumes** even if the new utterance ends in silence, cancellation, or a non-command.
2. **Four Interruption Stages**:
   - `pre_plan`: Read-only guidance updates or stops cleanly with 0 writes.
   - `awaiting_approval`: Superseded immediately; late candidates from earlier turns are discarded.
   - `approved_pending_write`: Prior ticket/revision is invalidated before dispatch (`writes_started_after_stop == 0`).
   - `post_write_committed` / `post_write_indeterminate`: If a write may already have occurred before `Stop`, the uncertain post-write verification requirement is preserved without automatic retry, rollback, or resume, and additional target reads are blocked whenever read consent is withdrawn (`can_observe_post_write_target == false`).

## Three-Modality Diagnostics, Latency p50/p95, and Replay Evidence

- `evaluate_script_across_three_modalities` (`maekon-audio/src/korean_live_correction.rs`) runs identical Korean scripts over keyboard text, completed transcript events, and synthetic local-STT audio to separate `stt_recognition_mismatch` from `intent_interpretation_mismatch`.
- `LiveCorrectionMetrics` reports denominators for correction success, ambiguous holds, non-command false actions (`0`), post-stop new writes (`0`), source conflicts (`0` writes), voice-only writes (`0`), plus nearest-rank **`p50` / `p95` latencies** for `utterance_start_to_hold` and `stop_to_cancel`.
- `SyntheticReplayRow` appends chronological `sequence_no`, `utterance_id`, event order, stage after transition, and cumulative ticket/write counters without post-hoc reordering.
