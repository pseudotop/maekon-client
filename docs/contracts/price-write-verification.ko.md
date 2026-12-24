[English](./price-write-verification.md) | [한국어](./price-write-verification.ko.md)

# 변경된 단가 칸 독립 재조회 및 결과 분류 계약 (`MK-LIVE-02.3`, `#14445`)

조건부 단일 빈칸 단가 입력(`#14444`, `MK-LIVE-02.2`) 직후, 쓰기 API의 성공 응답을 신뢰하지 않고 외부 대상 칸을 독립적으로 다시 읽어 결과를 5가지 상태로 분류하며 대상 일치와 사용자의 최종 확인을 분리하는 계약입니다.

## 독립 읽기 경계

1. **쓰기 응답·의도·미리보기 재사용 금지**:
   - `PriceWriteRereadVerifier`(`maekon-core/src/services/price_write_reread.rs`)는 쓰기 응답, 원래 요청 의도, 프런트엔드 미리보기 문자열을 검증 근거로 재사용하지 않습니다.
   - 읽기 권한(`PriceWriteReadAuthority::check_read_allowed` — 동의·활성 세션·열린 대상 창·검증 세대)이 유효한 동안에만 `TableReader::read`로 이전 기준 장면과 구별되는 새 장면(`scene != baseline_scene`)에서 문서·표 ID/버전·행 ID/버전·필드 ID/버전·품목·월·단위·통화·편집 가능 여부·온전한 가시성·실제 셀 값을 읽습니다.
   - 시험 표면 내부의 정답 카운터는 테스트 오라클로만 사용합니다.
2. **허용된 KRW 정수 표기 비교 (`parse_allowed_krw_integer`)**:
   - 동일한 대상 문맥에서 `14800`, `14,800`, `14,800원`만 같은 원화 정수 `14800`으로 비교합니다.
   - 잘린 숫자(`1480`), 선행 0(`014800`), 잘못된 자릿수 구분(`14,80`), 소수점(`14800.0`), 다른 행(`B-280`)에 적힌 값, 다른 단위·월·버전, 이전 장면 재도착은 절대 성공으로 처리하지 않습니다.

## 결과 상태별 문구와 허용되는 후속 동작

외부 앱 칸에 대해서는 추천 UI의 5초 되돌리기를 절대 표시하지 않으며, 실패·취소·불일치에서 자동 재입력(`rewrite_attempts == 0`), 자동 원복(`auto_rollback_attempts == 0`), 저장·제출(`submit_attempts == 0`)을 수행하지 않습니다.

| 상태 (`PriceWriteVerificationClass`) | 한국어 접근성 상태 안내 (`role="status"`) | 영어 접근성 상태 안내 (`role="status"`) | 허용되는 후속 동작 |
|---|---|---|---|
| `unchanged` (`write_not_attempted`) | `외부 칸 변경이 실행되지 않았으며 기존 상태가 그대로 유지되었습니다.` | `No external change was attempted. The target cell was left untouched.` | `새로 시작` (`Start over`) |
| `unchanged` (`still_empty_after_reported_write`) | `쓰기 응답 뒤에도 실제 칸이 여전히 빈칸으로 관측되었습니다. 업무 완료로 세지 않습니다.` | `Write reported completion, but independent re-read still observed an empty cell. Not counted as completed.` | `대상 확인` (`Inspect target`), `새로 시작` (`Start over`) |
| `pending_observation` | `대상 칸을 독립적으로 다시 읽는 중입니다 (N/3회)…` | `Independently re-reading the target cell (attempt N of 3)…` | *(제한 시간 내 재조회 대기)* |
| `matched_target_confirmed` (`user_confirmed = false`) | `새 장면에서 대상 칸과 금액 일치가 확인되었습니다. 외부 창을 직접 확인한 뒤 결과 확인을 눌러 완료하세요.` | `Target cell matches the reviewed quote value. Confirm the result in the external window to complete this step.` | `결과 확인` (`Confirm result`) |
| `matched_target_confirmed` (`user_confirmed = true`) | `대상 일치 검증과 사용자 최종 확인이 별도 사건으로 기록되었습니다.` | `Target match and your manual confirmation have both been recorded.` | *(완료; 외부 화면 미저장 안내 유지)* |
| `value_or_context_mismatch` | `관측된 값 또는 행·단위·버전이 승인한 원본과 일치하지 않습니다 (<사유>). 자동 재입력과 자동 원복은 수행하지 않습니다.` | `Observed cell value or context does not match the approved quote (<reason>). Automatic retry and rollback are disabled.` | `대상 확인` (`Inspect target`), `새로 시작` (`Start over`) |
| `indeterminate_needs_manual_check` | `입력됐을 수 있습니다. 해당 칸을 확인하세요` | `The value may have been entered. Check the cell directly.` | `대상 확인` (`Inspect target`), `새로 시작` (`Start over`) |

쓰기 직후 사용자가 칸을 다시 수정하거나 창을 닫으면(`superseded_by_user_action == true`) 과거 검증 결과를 새 상태로 표시하거나 사용자 변경을 덮어쓰지 않습니다.

## 시간 상한과 즉시 중단 경계

- 고정 기본값: **대기 상한 2초(`ceiling_ms = 2_000`) 이내 최대 3회 읽기(`max_attempts = 3`)**, 재조회 간격 `250ms`.
- 권한 철회, 세션 종료, 사용자 중지, 사용자 추가 편집, 창 닫기가 발생하면 다음 읽기를 시작하지 않고 즉시 멈추며 진행 중이던 오래된 읽기 결과도 폐기합니다.

## 보고 지표 분모 복원 및 최소 기록

`PriceWriteFunnelMetrics`는 5개 보고 지표와 단계별 누락 사유를 함께 기록해 항상 분모를 복원할 수 있습니다(`denominators_reconstructible() == true`).

1. `approved_count = write_attempted_count + sum(pre_write_drops)` (승인 건수 → 실제 변경 시도 수)
2. `write_attempted_count = reread_observable_count + sum(unobservable_drops)` (실제 변경 시도 수 → 조회 가능 수)
3. `reread_observable_count = target_value_matched_count + sum(observable_non_match_drops)` (조회 가능 수 → 같은 대상·값 일치 수)
4. `user_confirmed_count + sum(unconfirmed_match_drops) <= target_value_matched_count` (같은 대상·값 일치 수 → 사용자 확인 수)

`PriceWriteVerificationAuditRecord`(`automation.gui.price_write_reread_event.v1`)에는 세션 내 임시 작업 ID(`ephemeral_task_id`), 단계(`stage`), 고정 결과 사유 코드(`reason_code`), 소요 시간(`elapsed_ms`), 시도 횟수(`read_attempts`)만 남기며 검산 원문, 셀 값, 토큰, 음성, 이미지는 절대 기록하지 않습니다.
