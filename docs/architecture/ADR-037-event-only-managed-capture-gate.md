[English](./ADR-037-event-only-managed-capture-gate.md) | [한국어](./ADR-037-event-only-managed-capture-gate.ko.md)

# ADR-037: Separation of Screen Capture and Activity Event Gates

**Status**: Accepted
**Date**: 2026-12-19
**Scope**: `maekon-core::capture_gate`, `maekon-core::config::managed`, `src-tauri/src/scheduler`, `docs/contracts/managed.schema.json`
**Supersedes**: none
**Related**: ADR-015, ADR-021, ADR-026, ADR-032
**Implementation**: `crates/maekon-core/src/capture_gate/activity_events.rs`, `crates/maekon-core/src/config/managed.rs`, `src-tauri/src/scheduler/loops/monitor.rs`, `src-tauri/src/scheduler/loops/monitor_phases.rs`, `src-tauri/src/scheduler/loops/events.rs`

---

## Context

Enterprise deployments often require an "event-only" operating profile where screen pixel capture, OCR, dashcam thumbnails, and accessibility tree text extraction are administratively disabled via `managed.json` (`"vision": { "capture_enabled": false }`), while lightweight activity metadata events (foreground app/window switches, process snapshots, aggregated input counts, clipboard metadata, and configured file-access metadata) remain available to employees who grant consent.

Prior to this decision, `capture_permitted_now` coupled every activity loop (`monitor.rs`, `events.rs`, `system.rs`) to `cfg.vision.capture_enabled && consent.screen_capture`:

1. Locking `vision.capture_enabled = false` in `managed.json` closed `capture_permitted_now` and caused `monitor.rs` and `events.rs` to skip every tick, recording zero app/window switch or background snapshot events.
2. Employees who declined `consent.screen_capture` could not record foreground app-switch or process/input events even when they explicitly granted `app_usage_analytics`, `window_title_collection`, `process_monitoring`, or `input_activity`.
3. Top-level user consent (`CONS-PC02`, ADR-021/ADR-026) prohibits `managed.json` from turning any collection surface on without valid user consent; any separation between screen pixels and activity events must preserve `CONS-PC02` and forbid permission borrowing across unrelated consent tiers (ADR-032).

## Decision

### 1. Split collection gates into Screen Content Plane and Activity Event Plane

Both planes share the common privacy, schedule, pause, and battery-saver veto envelope (`!cfg.vision.privacy_mode && should_run_now_with_time && tracking_schedule_allows_capture && !capture_paused && !(pause_on_battery_saver && battery_saver_active)`), but evaluate independent config and consent terms:

```rust
// Plane 1 — Screen pixels, ring thumbnails, OCR, accessibility tree, visual GUI pipeline:
// capture_permitted_now:
//     cfg.vision.capture_enabled && consent.screen_capture && common_envelope

// Plane 2a — Foreground app/window switch metadata (Event::Window, Event::Context):
// foreground_activity_permitted_now:
//     cfg.monitor.activity_events_enabled
//     && (consent.screen_capture || consent.app_usage_analytics || consent.window_title_collection)
//     && common_envelope

// Plane 2b — Background event snapshot & aggregation envelope (events.rs, system.rs):
// activity_events_permitted_now:
//     cfg.monitor.activity_events_enabled
//     && has_any_activity_event_consent(consent)
//     && common_envelope
```

**Rationale**: Decoupling `cfg.monitor.activity_events_enabled` (default `true`) from `cfg.vision.capture_enabled` lets an enterprise lock `vision.capture_enabled = false` while keeping activity metadata events operational when consented. Keeping `consent.screen_capture` inside `has_foreground_activity_consent` preserves backward compatibility for existing Tier-1 profiles while allowing pixel-free profiles (`screen_capture = false`, `app_usage_analytics = true`). Own-field gates (`consent.window_title_collection`, `consent.process_monitoring`, `consent.input_activity`, `consent.clipboard_monitoring`, `consent.file_access_monitoring`) remain enforced at each collector so no sibling permission is borrowed.

### 2. Enforce zero-pixel / zero-AX invariants in the monitor loop when screen capture is closed

In `src-tauri/src/scheduler/loops/monitor.rs` (`MonitorTickPermission`):

- When `screen_content_permitted` is `false` (including when `vision.capture_enabled = false` is locked), the monitor loop does not probe OS screen-recording permissions (`observe_os_capture_permission`), immediately clears and zeroizes any buffered ring thumbnails, RGBA frames, OCR regions, focused accessibility element strings, and GUI pipeline state (`discard_closed_capture_cache`), skips `AccessibilityExtractor::extract_focused_element`, skips ring/trigger/post frame capture and OCR, and skips `gui_pipeline::run_gui_tick`.
- If `foreground_events_permitted` is `true`, the tick proceeds strictly in event-only mode: `collect_active_context` records `Event::Window` and `Event::Context` (with `redact_window_title` and `sanitize_title_with_level` PII masking).

**Rationale**: Treating accessibility tree text extraction and GUI element summaries as part of the screen-content plane guarantees that "screen capture off" means zero UI content or pixels are read or retained in RAM or disk.

### 3. Preserve `CONS-PC02` top-authority consent and add `features.activity_events` pin in `managed.json`

`ManagedFeaturePins` adds `features.activity_events` (`"disabled" | "allowed_with_user_consent"`):

- `"disabled"` clamps `cfg.monitor.activity_events_enabled = false`, shutting down all activity event loops fleet-wide.
- `"allowed_with_user_consent"` (or omitting the pin) leaves `cfg.monitor.activity_events_enabled` under local user control and never grants or substitutes for `ConsentManager` (`CONS-PC02`). A fresh, expired, or revoked consent record produces zero pixels and zero events regardless of `managed.json`.

## Consequences

### Positive

- Enterprise administrators can deploy `{"vision": {"capture_enabled": false}}` and verifiably guarantee zero screen pixels, zero OCR, and zero accessibility tree reads while retaining consented app/window switch and activity metadata events.
- `CONS-PC02` top-authority user consent and per-field consent isolation remain intact across all collectors.
- OS screen-recording permission prompts/banners are suppressed on event-only deployments.

### Negative

- Two composite gate families (`capture_permitted_now` vs `foreground_activity_permitted_now` / `activity_events_permitted_now`) must be kept aligned on shared schedule/pause/privacy-mode terms; mitigated by sharing `capture_permitted_now_inner`.

### Neutral

- Existing consumer installations with default config (`vision.capture_enabled = true`, `monitor.activity_events_enabled = true`) experience no behavioral change.

## Alternatives Considered

**A. Keep a single coupled `capture_permitted_now` gate and only document that disabling screen capture stops all events.** Rejected because it prevents legitimate pixel-free enterprise deployments where employees and administrators specifically want app/window transition metadata without screen capture.

**B. Allow `managed.json` to force activity event collection on without user consent.** Rejected because it violates `CONS-PC02` (ADR-021/ADR-026), which establishes valid user consent as the unconditional top-level authority on every client collection path.

## Related Docs

- `docs/guides/enterprise-deployment.md` — managed policy lock reference and event-only deployment configuration
- `docs/contracts/enterprise-data-collection-inventory.md` — code-verified IT/employee collection inventory
- `docs/contracts/managed.schema.json` — published JSON Schema for `managed.json`
- `docs/architecture/ADR-021-config-consent-core-placement.md` — core placement of config and consent gates
