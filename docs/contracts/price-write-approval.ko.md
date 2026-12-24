[English](./price-write-approval.md) | [한국어](./price-write-approval.ko.md)

# 단가 한 칸 입력 일회용 승인 계약 (MK-LIVE-02.1, #14443)

읽기 전용 견적 단가 안내(`#14442`)와 단일 빈칸 조건부 입력(`#14444`, MK-LIVE-02.2) 사이의 일회용 승인·권한 결속 경계를 정의합니다.

## 스키마 버전 및 호환성

- 제안 표시 페이로드: `automation.gui.price_write_proposal.v1`
- 일회용 실행 티켓 페이로드: `automation.gui.price_write_ticket.v1`
- 감사 이벤트 페이로드: `automation.gui.price_write_event.v1`

버전 분리는 양방향으로 강제됩니다.

1. 일반 GUI V2 티켓(`automation.gui.ticket.v1`, `GuiExecutionTicket`)은 단가 입력 소비 경로를 열 수 없으며 `unsupported_schema_version`으로 즉시 거부됩니다.
2. 단가 입력 전용 티켓(`automation.gui.price_write_ticket.v1`) 역시 일반 `GuiInteractionService::prepare_execution`에서 `GuiInteractionError::TicketInvalid`로 거부됩니다.
3. 일반 자동화 명령 확인 모달(`confirm_automation_command`) 응답은 이 경로의 실행 권한으로 해석되지 않습니다(`non_explicit_trigger`).

## 변경 불가 승인 계획 (`PriceWritePlan`)

`PriceWritePlan`은 신뢰하는 네이티브 런타임만 생성하며, 렌더러는 `proposal_id`와 명시적 사용자 결정(`거절`, `다시 선택`, `승인`)만 전달합니다. 계획에는 다음 항목이 불변으로 묶입니다.

- **세션·정책 세대**: `session_id`, `session_generation`, `policy_version`, `session_expires_at_ms`
- **검산 원본 및 최신성**: `attempt_id`, `source_id`, `case_id`, `request_revision`, `quote_revision`, `request_sha256`, `quote_sha256`, `source_expires_at_ms`
- **외부 대상 신원·버전 및 빈칸 조건**: `window_id`, `document_id`, `table_id`, `row_id`, `field_id`, `column_heading`, `target_version`, `require_empty_cell = true`
- **품목·월·단위·통화·정수 단가**: `item_code`, `month`(`year`, `month`), `unit`(`EA` | `BOX`), `currency`(`KRW`), `unit_price`(`1..=2^53-1`)
- **정정 차례**: `correction_turn`(`u64`)

모든 필드는 길이 접두 정규 문자열로 직렬화되어 `schema_version`, `ticket_id`, `proposal_id`, `issued_at_ms`, `expires_at_ms`, `nonce`와 함께 도메인 분리 HMAC-SHA256으로 서명됩니다.

## 상태 머신과 전이 가능 주체

```text
Proposed(제안) ──► Approved(승인) ──► Consumed(단일 소비)
      │                  │
      ├──────────────────┼──► Revoked(폐기)
      └──────────────────┴──► Expired(만료)
```

| 상태 | 의미 | 허용 전이 및 주체 |
|---|---|---|
| `proposed` | 변경 전후 미리보기 제시 상태, 발급된 실행 티켓 0개 | 사용자의 명시적 `승인` + 외부 대상 재검증 통과 → `approved` / 사용자의 `거절`·`다시 선택`·Esc·창 닫기 또는 런타임 중지·정정·파일 교체·창 변경 → `revoked` / 30초 UI 응답 제한 또는 근거 만료 → `expired` |
| `approved` | 일회용 서명 티켓 발급 상태 | 신뢰하는 실행 소비기(`consume_ticket`) 원자적 단일 소비 → `consumed` / 사용자·런타임 중지, 정정 차례 증가, 파일·창 변경 → `revoked` / 티켓 TTL 또는 근거 만료 → `expired` |
| `consumed` | 단일 소비 인계 완료 (종단) | 종단 상태 — 재전송·동시 이중 소비는 `nonce_replayed` / `already_consumed`로 거부 |
| `revoked` | 취소·철회·정정으로 폐기 (종단) | 종단 상태 — 늦은 검증 완료나 실행 시도는 `proposal_revoked` / `correction_turn_superseded`로 거부 |
| `expired` | 시간 만료 (종단) | 종단 상태 — `ui_confirmation_expired` / `ticket_expired` / `evidence_expired`로 거부 |

## 최단 수명 결속 및 UI 제한 시간·티켓 만료 분리

- `shortest_evidence_expires_at_ms = min(session_expires_at_ms, source_expires_at_ms)`로 더 짧은 근거 수명이 항상 상한이 됩니다.
- **UI 확인 제한 시간**: `min(proposed_at_ms + 30_000, shortest_evidence_expires_at_ms)`. 30초 무응답은 `ui_confirmation_expired`로 자동 거절되며 티켓을 발급하지 않습니다.
- **승인 후 티켓 만료**: `min(verified_at_ms + ticket_ttl_ms, shortest_evidence_expires_at_ms)`(기본 `15_000ms`)로 UI 확인 시간과 별도로 적용됩니다.

## 기본 거절·외부 재검증·민감정보 비노출 불변식

- 안내 표시, 후보 강조, `"예"` 같은 음성 발화, Esc, 창 닫기, 30초 무응답에서는 유효한 승인 티켓이 **0개**이며 확인 창의 첫 초점은 항상 **거절** 버튼입니다.
- 확인 창 자체에 OS 초점이 있는 동안에도 `approve`는 `ExternalTargetVerifier`로 외부 대상 신원·버전·빈칸 여부와 원본 해시를 다시 읽고, 비동기 검증 직후 잠금을 다시 잡아 그사이 도착한 정정·취소·철회가 상태를 승인으로 되돌리지 못하게 막습니다.
- `Debug` 출력과 `PriceWriteAuditEvent`에는 원문 텍스트, 단가(`unit_price`), 품목 코드, 문서 식별자, 원본 해시, capability 토큰, nonce, HMAC 서명이 남지 않습니다.
- MK-LIVE-02.1에서는 실제 입력이 발생하지 않으며(`real_input_dispatched_count == 0`), 검증된 `PriceWriteConsumedApproval`과 구별 가능한 `PriceWriteRejectReason`을 MK-LIVE-02.2(`#14444`) 실행기에 인계합니다.
