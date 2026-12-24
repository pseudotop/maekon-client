[English](./price-write-verification.md) | [한국어](./price-write-verification.ko.md)

# Independent Post-Write Cell Verification Contract (`MK-LIVE-02.3`, `#14445`)

Defines how Maekon independently re-reads an external target cell after a conditional single-cell write attempt (`#14444`, `MK-LIVE-02.2`), classifies the observed state without trusting the write API response, and separates automated target-value match from explicit human confirmation.

## Independent Re-Read Boundary

1. **Zero Reuse of Write Response or Preview**:
   - `PriceWriteRereadVerifier` (`maekon-core/src/services/price_write_reread.rs`) never reuses the write API reply, original intent, or frontend preview string as evidence of what landed in the cell.
   - All observations come through `TableReader::read` on a fresh post-write `Scene` (`scene != baseline_scene`) only while `PriceWriteReadAuthority::check_read_allowed` confirms active consent, active session, open target window, and matching verification generation.
   - Trial surface ground-truth counters are reserved strictly as test oracles.
2. **KRW Integer Notation Rule (`parse_allowed_krw_integer`)**:
   - Within a verified target context (matching document, table ID/version, row ID/version, field ID/version, item code, month, unit, currency, editable access, and full on-screen visibility), `14800`, `14,800`, and `14,800원` compare as the integer `14800`.
   - Partial numbers (`1480`), leading zeros (`014800`), malformed comma groups (`14,80`), decimals (`14800.0`), values appearing on another row (`B-280`), mismatched unit/month/version, or stale pre-write scenes never count as success.

## Outcome States, User Copy, and Permitted Follow-Up Actions

Maekon never offers the 5-second suggestion undo control on external form writes (`rewrite_attempts == 0`, `auto_rollback_attempts == 0`, `submit_attempts == 0`).

| State (`PriceWriteVerificationClass`) | English UI announcement (`role="status"`) | Korean UI announcement (`role="status"`) | Permitted follow-up actions |
|---|---|---|---|
| `unchanged` (`write_not_attempted`) | `No external change was attempted. The target cell was left untouched.` | `외부 칸 변경이 실행되지 않았으며 기존 상태가 그대로 유지되었습니다.` | `Start over` |
| `unchanged` (`still_empty_after_reported_write`) | `Write reported completion, but independent re-read still observed an empty cell. Not counted as completed.` | `쓰기 응답 뒤에도 실제 칸이 여전히 빈칸으로 관측되었습니다. 업무 완료로 세지 않습니다.` | `Inspect target`, `Start over` |
| `pending_observation` | `Independently re-reading the target cell (attempt N of 3)…` | `대상 칸을 독립적으로 다시 읽는 중입니다 (N/3회)…` | *(awaiting bounded read)* |
| `matched_target_confirmed` (`user_confirmed = false`) | `Target cell matches the reviewed quote value. Confirm the result in the external window to complete this step.` | `새 장면에서 대상 칸과 금액 일치가 확인되었습니다. 외부 창을 직접 확인한 뒤 결과 확인을 눌러 완료하세요.` | `Confirm result` |
| `matched_target_confirmed` (`user_confirmed = true`) | `Target match and your manual confirmation have both been recorded.` | `대상 일치 검증과 사용자 최종 확인이 별도 사건으로 기록되었습니다.` | *(completed; external form remains unsaved)* |
| `value_or_context_mismatch` | `Observed cell value or context does not match the approved quote (<reason>). Automatic retry and rollback are disabled.` | `관측된 값 또는 행·단위·버전이 승인한 원본과 일치하지 않습니다 (<reason>). 자동 재입력과 자동 원복은 수행하지 않습니다.` | `Inspect target`, `Start over` |
| `indeterminate_needs_manual_check` | `The value may have been entered. Check the cell directly.` | `입력됐을 수 있습니다. 해당 칸을 확인하세요` | `Inspect target`, `Start over` |

If the user edits the target cell again or closes the window immediately after a write (`superseded_by_user_action == true`), stale verification results are suppressed rather than overwriting the user's newer state.

## Bounded Polling and Immediate Stop

- Default bounds: **`ceiling_ms = 2_000` (2 seconds)**, **`max_attempts = 3` reads**, `retry_interval_ms = 250`.
- Consent revocation, session termination, user stop, user post-write edit, or window close aborts polling immediately before any further `TableReader::read` begins and discards any in-flight stale read on completion.

## Reconstructible Reporting Denominators and Minimal Logging

`PriceWriteFunnelMetrics` tracks five monotonic denominators plus per-stage drop reasons so every rate's denominator is reconstructible (`denominators_reconstructible() == true`):

1. `approved_count = write_attempted_count + sum(pre_write_drops)`
2. `write_attempted_count = reread_observable_count + sum(unobservable_drops)`
3. `reread_observable_count = target_value_matched_count + sum(observable_non_match_drops)`
4. `user_confirmed_count + sum(unconfirmed_match_drops) <= target_value_matched_count`

`PriceWriteVerificationAuditRecord` (`automation.gui.price_write_reread_event.v1`) records **only** `ephemeral_task_id`, `stage`, fixed `reason_code`, `elapsed_ms`, and `read_attempts` — never workbook text, cell values, capability tokens, audio transcripts, or screenshots.
