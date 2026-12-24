[English](./price-write-approval.md) | [한국어](./price-write-approval.ko.md)

# One-Time Price-Write Approval Contract (MK-LIVE-02.1, #14443)

Defines the authorization boundary separating read-only quote guidance (`#14442`) from a single conditional price-cell write (`#14444`, MK-LIVE-02.2).

## Schema versions and compatibility

- Proposal view payload: `automation.gui.price_write_proposal.v1`
- Execution ticket payload: `automation.gui.price_write_ticket.v1`
- Audit event payload: `automation.gui.price_write_event.v1`

Version separation is strictly two-way:

1. A generic GUI V2 ticket (`automation.gui.ticket.v1`, `GuiExecutionTicket`) MUST NOT open the price-write consumption path; `parse_price_write_ticket_json` and `PriceWriteApprovalService::consume_ticket` reject it with `unsupported_schema_version`.
2. A price-write ticket (`automation.gui.price_write_ticket.v1`) MUST NOT be accepted by `GuiInteractionService::prepare_execution`; `prepare_execution` rejects non-`automation.gui.ticket.v1` tickets with `GuiInteractionError::TicketInvalid`.
3. Generic automation command modal responses (`confirm_automation_command`) carry zero authority here (`non_explicit_trigger`).

## Bound immutable plan (`PriceWritePlan`)

Only the trusted native runtime constructs `PriceWritePlan`. The renderer passes only `proposal_id` and explicit user decisions (`deny`, `reselect`, `approve`). Each plan binds:

- **Session & policy**: `session_id`, `session_generation`, `policy_version`, `session_expires_at_ms`.
- **Reviewed quote evidence**: `attempt_id`, `source_id`, `case_id`, `request_revision`, `quote_revision`, `request_sha256`, `quote_sha256`, `source_expires_at_ms`.
- **External target & empty precondition**: `window_id`, `document_id`, `table_id`, `row_id`, `field_id`, `column_heading`, `target_version`, `require_empty_cell = true`.
- **Value specification**: `item_code`, `month` (`year`, `month`), `unit` (`EA` | `BOX`), `currency` (`KRW`), `unit_price` (`1..=2^53-1`).
- **Correction turn**: `correction_turn` (`u64`).

Every field is length-prefixed into the domain-separated HMAC-SHA256 signature alongside `schema_version`, `ticket_id`, `proposal_id`, `issued_at_ms`, `expires_at_ms`, and `nonce`.

## State machine and transition actors

```text
Proposed ──► Approved ──► Consumed
   │            │
   ├────────────┼──► Revoked
   └────────────┴──► Expired
```

| State | Meaning | Permitted transition & actor |
|---|---|---|
| `proposed` | Before/after preview open; zero execution tickets exist | User explicit `approve` (after external target re-read) → `approved`; user `deny`/`reselect`/Escape/close or runtime stop/correction/file/window change → `revoked`; 30s UI deadline or evidence expiry → `expired` |
| `approved` | One-time signed ticket issued | Trusted execution consumer (`consume_ticket`) → `consumed` (at most once); user/runtime stop, correction turn bump, file/window change → `revoked`; ticket TTL or evidence expiry → `expired` |
| `consumed` | Terminal single-use handoff completed | Terminal — replays fail with `nonce_replayed` / `already_consumed` |
| `revoked` | Terminal cancellation or invalidation | Terminal — late verification or execution fails with `proposal_revoked` / `correction_turn_superseded` |
| `expired` | Terminal timeout | Terminal — execution fails with `ui_confirmation_expired` / `ticket_expired` / `evidence_expired` |

## Shortest-lifetime rule and UI vs ticket expiry

- `shortest_evidence_expires_at_ms = min(session_expires_at_ms, source_expires_at_ms)`.
- **UI confirmation deadline**: `min(proposed_at_ms + 30_000, shortest_evidence_expires_at_ms)`. Non-response auto-denies with `ui_confirmation_expired` and issues 0 tickets.
- **Post-approval ticket deadline**: `min(verified_at_ms + ticket_ttl_ms, shortest_evidence_expires_at_ms)` (default `15_000 ms`).

## Default-deny, focus re-read, and privacy invariants

- Guidance display, candidate highlight, spoken `"yes"` voice utterances, Escape, dialog close, and 30s non-response issue **0 tickets**. Initial dialog focus is always **Deny**.
- When the confirmation dialog holds OS focus, `approve` still re-reads external target identity (`ExternalTargetVerifier`) and re-acquires the session lock afterwards so any correction, cancel, or file/window drift arriving mid-check aborts ticket issuance.
- `Debug` implementations and `PriceWriteAuditEvent` redact `unit_price`, `item_code`, `document_id`, workbook SHA-256 digests, capability tokens, nonces, and HMAC signatures.
- MK-LIVE-02.1 dispatches **0 real input actions** (`real_input_dispatched_count == 0`) and hands `PriceWriteConsumedApproval` + typed `PriceWriteRejectReason` to MK-LIVE-02.2 (`#14444`).
