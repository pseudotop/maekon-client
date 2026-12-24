# Conditional Single-Cell Price Write Contract (`MK-LIVE-02.2`, `#14444`)

## Purpose

Defines the trial execution boundary that consumes a one-time [`PriceWriteConsumedApproval`](./price-write-approval.md) (`#14443`, `MK-LIVE-02.1`) and conditionally writes an exact whole-number KRW unit price into a single strictly empty cell of an approved local mock ERP instance (`monthly-prices@3`).

Generic `GuiActionType::TypeText` sequentially clicks coordinates and synthesizes keystrokes (`InputDriver`), which cannot guarantee that focus stayed on the target cell or that the cell remained empty at the instant of mutation. This contract restricts first-stage execution to a cooperative local trial surface that checks preconditions and mutates in one indivisible step.

## Trusted Trial Surface vs. Unsupported Surfaces

1. **Per-Instance Cryptographic Handshake**:
   - Only a local mock ERP trial instance launched or attached by the trusted native runtime receives a per-instance `instance_id` and 32-byte HMAC-SHA256 capability (`MockErpInstanceGrant`).
   - An arbitrary web page that imitates the window title (`Mock ERP - monthly purchase prices`), URL (`price-table.v1.html`), and DOM IDs (`B-208@7/2026-12.confirmed`) lacks the per-instance grant and is rejected as `UntrustedSurfaceInstance` (`FallbackToGuidance`, **0 write attempts**).
2. **Explicit Unsupported Reasons (`UnsupportedSurfaceReason`)**:
   - `TrialFeatureDisabled`: Production default before `MK-LIVE-02.3` post-write re-read verification is wired.
   - `UntrustedSurfaceInstance` / `InstanceIdMismatch`: Spoofed DOM/title/URL or a different instance of the same surface name.
   - `UnsupportedGenericBrowser`: Generic browser tab without an approved trial surface grant.
   - `AutoSaveEnabledOnSurface` / `SubmitCapableFormForbidden` / `ExternalNetworkSurfaceForbidden`: Any surface with auto-save, form submission, or network egress enabled is refused.
   - `ReadOnlyOrDisabledField` / `SurfaceDisconnected`: Read-only budget/locked cells or closed windows perform **0 writes**.
3. **Independent Surface Telemetry (`MockErpSurfaceTelemetry`)**:
   - The mock ERP surface independently counts `write_committed_count`, `auto_save_count`, `submit_count`, `external_egress_count`, `clipboard_touch_count`, and `synthetic_input_count`. All non-write counters remain `0`.

## Atomic Empty-Cell Precondition and Integer Representation

- **Runtime Re-validation (`RuntimeWriteGateSnapshot`)**: Immediately before dispatch, the coordinator re-verifies trial mode, user consent, active session/generation/policy version, correction turn, target window focus, reviewed XLSX SHA-256 digests, and shortest evidence expiration.
- **Strict Empty-Cell Rule (`CellContentState`)**: Only `""` with `has_hidden_default == false` is `StrictlyEmpty`. `"0"`, whitespace (`" "`, `"\t"`), filled values, and hidden defaults are rejected as `TargetNotStrictlyEmpty`, preserving the user's value untouched.
- **Display vs. Stored Value Separation (`WholeKrwInputValue`)**: Display strings (`14,800원/EA`) are separated from the canonical input representation (`14800`, plain ASCII integer digits in `1..=MAX_EXACT_INTEGER`).
- **Zero Synthetic Input Fallback**: The coordinator never falls back to `InputDriver` coordinate clicks, keyboard typing, clipboard paste, or `Tab`/`Enter`.

## Cancel-vs-Commit Serialization, Lost Replies, and Restart Safety

- **Cancel Before Commit**: `Escape` / `request_stop` arriving before surface commit aborts execution with `CancelledBeforeWrite` (**0 writes**).
- **Cancel After Commit & Overlapping Requests**: Requests per session are serialized; if `Escape` / `request_stop` arrives immediately after surface commit while another request overlaps, total writes are capped at **`<= 1`**, the committed outcome sets `requires_reread_confirmation = true` for `MK-LIVE-02.3`, and all subsequent/overlapping requests perform **0 writes**.
- **Lost Reply & Restart Persistence**: If the surface reply drops after invocation (`ResponseLost`), the coordinator records an `UnverifiedWriteRecord` (`IndeterminateNeedsVerification`) in `UnverifiedWriteJournal`, performs **0 automatic retries and 0 automatic clears**, and preserves the `PendingUnverifiedOutcomeExists` guard across restarts.

## Measurement Limits

Successful atomic compare-and-set execution on a cooperative local trial form does **not** prove that arbitrary third-party ERP applications provide atomic empty-cell verification or versioned field mutation guarantees. Production exposure stays disabled (`trial_mode_enabled = false`) until `MK-LIVE-02.3` independent post-write re-read verification and `MK-LIVE-03.3` installed-build evaluation complete.
