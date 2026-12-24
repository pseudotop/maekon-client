[English](./live-korean-correction.md) | [한국어](./live-korean-correction.ko.md)

# 한국어 지시 정정·끼어들기·중지 및 이전 차례 실행 차단 계약 (`MK-LIVE-03.2`, `#14448`)

사용자가 `"지난달… 아니, 이번 달"`, `"그거 말고 옆 칸"`, `"멈춰"`처럼 발화 도중이나 직후 지시를 고칠 때 늦게 도착한 전사·비동기 후보·이전 승인이 최신 의도를 덮어쓰지 못하게 막고, 키보드와 누르고 말하기를 단일 의도 처리기로 통합하는 계약입니다.

## 공통 한국어 의도 분류기 (`classify_korean_live_utterance`)

키보드 텍스트 입력과 누르고 말하기 최종 전사(`#14446` `LivePttHandoff`)는 모두 `maekon_core::models::audio::live_correction::classify_korean_live_utterance`로 전달됩니다.

| 분류 의도 | 입력 예시 | 실행 및 안전 경계 |
|---|---|---|
| `guidance` | `"지난달 단가… 아니 이번 달 확정 단가 보여 줘"` | `"아니"`·`"말고"` 앞 절을 폐기하고 마지막 정정 대상만 안내합니다(**티켓 0개, 쓰기 0회**). |
| `write_preview_request` | `"이거 넣어 줘"`, `"여기에 만 사천팔백 넣어 줘"` | `AwaitingApproval` 미리보기 개정만 생성하며 **모든 실제 입력은 별도 명시 버튼 승인으로만 제한**합니다(`voice_only_writes == 0`). |
| `target_correction` | `"옆 칸으로"`, `"그거 말고 옆 칸"` | 이전 제안·승인을 무효화하고 새 대상이 유일할 때만 새 제안 개정을 엽니다. |
| `ambiguous_target` | `"여기"`(선택 `!= 1`개), `"옆 칸"`(이웃 `0`개 또는 `>= 2`개) | 대기 실행을 보류하고 재지정 안내를 한 번만 표시합니다(**티켓 0개, 쓰기 0회**). |
| `source_conflict_hold` | `"14,800원 아니 148,000원"`, `"14만 8천"`, `"개당 말고 박스당"` | `"만 사천팔백"`과 `"14,800"`은 정수 `14,800`으로 비교하고, `"14만 8천"`(`148,000`)이나 `"박스당"`은 검산된 저장본과 충돌로 표시해 보류합니다. `"아니"` 뒤 숫자로 원본을 덮어쓰거나 단위를 변환·입력하지 않습니다(`conflict_writes == 0`). |
| `stop` | `"멈춰"`, `"중지"`, 중지 버튼, `Esc` | 음성 중지는 녹음이 활성일 때만 허용하며, 중지 버튼과 `Esc`는 음성 인식을 기다리지 않고 언제나 즉시 취소합니다. |
| `non_command` | `"그 사람이 넣어 달라고 했대"`, `"응"`, 기침, 무음, 끊긴 부분 전사 | 인용문·평서문·단순 맞장구·소음·부분 전사는 **티켓 발급 0회, 실행 0회**입니다(`non_command_false_actions == 0`). |

## 세대·차례·제안 개정 우선권과 4단계 중단 (`LiveCorrectionStateMachine`)

세션 세대(`session_generation`), 발화 차례(`utterance_turn`), 제안 개정(`proposal_revision`)을 엄격히 구분합니다.

1. **발화·정정 시작 즉시 보류**: 새로 누르거나 텍스트 정정을 시작하면(`begin_utterance_or_edit`) 즉시 `utterance_turn`을 올리고 대기 중이던 승인·실행을 `HeldByInterruption`으로 보류·무효화합니다. 새 발화가 무음·취소·비명령으로 끝나도 **이전 실행을 자동 재개하지 않습니다.**
2. **중단 중 4단계 구분**:
   - **계획 전(`pre_plan`)**: 읽기 전용 안내만 갱신하거나 즉시 정지합니다(쓰기 0회).
   - **승인 대기(`awaiting_approval`)**: 이전 제안을 폐기하고 늦게 도착한 이전 차례 후보를 버립니다.
   - **승인 후 변경 직전(`approved_pending_write`)**: 소비 직전 차례·중지 래치를 대조해 실행을 차단합니다(`writes_started_after_stop == 0`).
   - **이미 변경된 뒤(`post_write_committed` / `post_write_indeterminate`)**: 중지 시 이미 입력됐을 수 있는 불확실 상태(`PostWriteIndeterminate`)를 보존하고 자동 재개·자동 원복을 하지 않으며, 읽기 동의가 철회된 상태에서는 추가 관찰도 차단합니다(`can_observe_post_write_target == false`).

## 3종 매체 분리 검증, 지연 시간(p50·p95) 및 합성 재생표

- `evaluate_script_across_three_modalities`(`maekon-audio/src/korean_live_correction.rs`)가 동일한 한국어 합성 대본을 키보드 텍스트, 전사 완료 이벤트, 로컬 STT 합성 음성으로 각각 실행해 **음성 인식 오류(`stt_recognition_mismatch`)**와 **의도 해석 오류(`intent_interpretation_mismatch`)**를 분리합니다.
- `LiveCorrectionMetrics`는 정정 성공 수, 대상 모호성 보류 수, 비명령 오동작 수(`0`), 중지 이후 새 입력 수(`0`), 원본 충돌·음성 단독 입력 수(`0`)를 분모와 함께 집계하고, **발화 시작→보류** 및 **중지 인식→취소 전달** 지연 시간을 각각 **`p50`·`p95`**로 보고합니다.
- `SyntheticReplayRow`는 발화 ID, 도착 사건 순서(`sequence_no`), 전이 후 상태, 누적 티켓·쓰기 횟수를 실제 발생 순서 그대로 남기며 사후에 순서를 뒤집지 않습니다.
