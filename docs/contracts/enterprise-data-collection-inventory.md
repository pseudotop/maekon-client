[English](./enterprise-data-collection-inventory.md) | [한국어](./enterprise-data-collection-inventory.ko.md)

# Enterprise Data Collection Inventory (Draft)

This document provides a code-verified reference table for IT administrators and employees evaluating what the Maekon desktop client collects, what it never collects, where and how long records are stored, and who can access them — with particular focus on the **Event-Only Managed Profile** (`managed.json` locking `"vision": { "capture_enabled": false }`, [ADR-037](../architecture/ADR-037-event-only-managed-capture-gate.md)).

## 1. Core Governance Invariants

1. **User Consent Is Top-Level Authority (`CONS-PC02`)**: Installing the client or deploying `managed.json` never starts data collection by itself. `managed.json` can disable a surface (`"disabled"` / `false`) or leave it eligible for employee consent (`"allowed_with_user_consent"`), never substitute for or override `ConsentManager`. While consent is `NotGranted`, `Expired`, `UpdateRequired`, or `Revoked`, every collector records **zero** pixels and **zero** events.
2. **Pause, Schedule, Exclusion, and Privacy Mode Vetoes**: Turning on `vision.privacy_mode`, pausing from the system tray/hotkey (`capture_paused`), leaving configured `schedule` active hours or `tracking_schedule` windows, or activating battery-saver pause immediately halts collection.
3. **Workplace Consultation Notice**: In workplaces with 30 or more regular employees, introducing employee PC activity logging software may fall under labor-management council consultation requirements depending on jurisdiction (for example, Korean labor-management council practice; deploying organizations must verify exact statutory text with legal/HR counsel before rollout).

---

## 2. Collection Inventory (IT & Employee Summary)

| Category | Collected When Consented | Never Collected | Event-Only Profile (`vision.capture_enabled=false`) | Consent Field (`ConsentPermissions`) | `managed.json` Lock |
|---|---|---|---|---|---|
| **Screen Pixels & Dashcam Thumbnails** | Event-triggered WebP frames and in-memory ring-buffer thumbnails of non-excluded displays/windows. While `privacy.pii_filter_level` is not `Off`, a frame keeps its full size only after its text was read and the PII on it was masked; every other picture is at most 80×45, too small to read | Excluded/sensitive apps; anything while paused or unconsented | **Not collected (0 frames, RAM buffer zeroized)** | `screen_capture` | `vision.capture_enabled` |
| **On-Screen OCR Text** | PII-masked text regions extracted from authorized frames | Unmasked PII at rest; excluded apps | **Not collected (0 OCR runs)** | `screen_capture` + `ocr_processing` | `vision.capture_enabled`, `features.external_ocr_llm` |
| **Accessibility Tree (Focused UI Element)** | Focused UI control role/label (and full text only when `full_text_extraction` is granted) | Excluded apps; password fields; argument-borne secrets (scrubbed) | **Not collected (0 AX reads)** | `screen_capture` (+ `full_text_extraction` for full text) | `vision.capture_enabled` |
| **Foreground App Switch** | Frontmost app name, transition timestamp, previous app name, window bounds, coarse activity level | Screen pixels or UI control text | **Collected** (only after employee consent) | `app_usage_analytics` (or `window_title_collection` / `screen_capture`) | `features.activity_events` |
| **Foreground Window Title** | PII-masked window title (`sanitize_title_with_level`) | Raw unmasked PII; title is redacted to `""` when `window_title_collection=false` | **Collected (PII-masked)** when `window_title_collection=true`; **`""`** otherwise | `window_title_collection` | `features.activity_events`, `privacy.pii_filter_level` / `min_pii_filter_level` |
| **Process Snapshot** | Top process names, PIDs, CPU %, memory usage, foreground flag, running duration | Command-line secrets, environment variables, process memory contents | **Collected** (only when `process_monitoring=true`) | `process_monitoring` | `features.activity_events` |
| **Input Activity Counts** | Per-interval aggregate counts: mouse clicks, scroll count, pointer distance, keystrokes/min, shortcut/correction counts | **Raw typed characters, words, chat messages, or passwords are never recorded** | **Collected (counts only)** when `input_activity=true` | `input_activity` (+ `activity_pattern_learning` for key-category cadence) | `features.activity_events` |
| **Clipboard Metadata** | Content type, character count, and PII-sanitized preview snippet | Raw unsanitized clipboard text; nothing unless explicitly opted in (default `false`) | **Collected** only when `clipboard_monitoring=true` | `clipboard_monitoring` | `features.activity_events`, `privacy.*` |
| **Monitored Folder File Changes** | Relative path (PII-sanitized), extension, and modification type inside user-configured `file_access.monitored_folders` | File contents; directories outside `monitored_folders`; excluded temp/log extensions | **Collected** only when `file_access.enabled=true` and `file_access_monitoring=true` | `file_access_monitoring` | `features.activity_events`, `privacy.*` |
| **Microphone / Voice Audio** | Opt-in push-to-talk or VAD speech-to-text when `audio.enabled=true` | Background audio when `audio.enabled=false` (default) or `microphone=false` | Governed independently by `audio.enabled` and `microphone` consent | `microphone` | `audio.cloud_stt_policy` |
| **Infrastructure Health Telemetry** | Client CPU/RAM/disk health metrics and optional crash reports | User screen content, window titles, clipboard, or files | Governed independently by `telemetry.*` and `telemetry` consent | `telemetry` | `telemetry.enabled`, `telemetry.crash_reports`, `features.telemetry` |

---

## 3. Storage Location, Retention, and Erasure

| Store | What Lives There | Default & Managed Retention | Immediate Erasure |
|---|---|---|---|
| **Local SQLite database** (`maekon.db`) | `events` (`Window`, `Context`, `Process`, `Input`, `Clipboard`, `FileAccess`), `process_snapshots`, local digests, egress audit ledger | `storage.retention_days` (default `30` days); lockable via `managed.json` `storage.retention_days` or `storage.min_retention_days` / `max_retention_days` | `withdraw_consent()` (`ConsentManager` + erasure barrier) wipes local personal-data tables immediately |
| **Local frame directory** (`frames/`) | Encrypted/WebP captured frames (only when `vision.capture_enabled=true` and `consent.screen_capture=true`) | Periodic retention sweep (`enforce_frame_retention`) + `storage.max_storage_mb` disk budget (`100..=10000` MiB) | **0 files written** when `vision.capture_enabled=false`; wiped immediately on `withdraw_consent()` |
| **In-memory capture caches** | `CaptureRingBuffer`, `last_frame_rgba`, `last_ocr_regions`, `last_focused_element` | Transient per-session RAM only | Dropped and `zeroize`d within one monitor tick (`<= 1 s`) whenever screen capture closes (`discard_closed_capture_cache`) |

---

## 4. Access & Visibility ("Who Sees What")

1. **Local-First Default (`monitor.upload_enabled = false`, `sync.enabled = false`)**: Out of the box, collected events stay on the employee's own machine and are visible only through the local desktop app / loopback dashboard authenticated by the local session token.
2. **Optional Enterprise Server Upload**: Events leave the device toward an enterprise ONESHIM server only when:
   - `monitor.upload_enabled = true` and a server endpoint is configured,
   - User consent remains `Valid`,
   - On-device PII filtering (`privacy.pii_filter_level`, e.g. `"Strict"` locked via `managed.json`) and `PlatformEgressPolicy` approve each event, and
   - Every upload or block decision is recorded in the local egress audit ledger (`record_event_egress`).
3. **Cross-Device Sync & External AI Egress**: Disabled when `managed.json` sets `"features": { "sync": "disabled", "external_ocr_llm": "disabled" }` and `"provider_surfaces": { "enforce": true, "allowlist": [] }`.
4. **Server-Side Access Control Boundary**: Per-user server viewing permissions, team aggregation thresholds, and server-side pseudonymization are enforced by the server governance layer rather than local `managed.json` and must be disclosed separately by the deploying organization alongside this client inventory.

---

## 5. Source-Code Verification Record

Every row in Sections 2–4 was verified directly against the client source tree:

| Surface / Rule | Source Path | Verified Symbol / Mechanism |
|---|---|---|
| Screen content composite gate | `crates/maekon-core/src/capture_gate.rs` | `capture_permitted_now[_with_power]` requires `cfg.vision.capture_enabled && consent.screen_capture` |
| Activity event composite gates | `crates/maekon-core/src/capture_gate/activity_events.rs` | `foreground_activity_permitted_now[_with_power]`, `activity_events_permitted_now[_with_power]`, `has_foreground_activity_consent`, `has_any_activity_event_consent` |
| Managed policy clamp & `CONS-PC02` | `crates/maekon-core/src/config/managed.rs` | `ManagedVision::capture_enabled`, `ManagedFeaturePins::activity_events`, `ManagedStorage`, `ManagedConfig::apply` |
| Consent validity & fail-closed gate | `crates/maekon-core/src/consent.rs`, `crates/maekon-core/src/ports/consent_manager.rs` | `ConsentPermissions`, `ConsentManager::effective_permissions`, `ConsentGate::permissions_snapshot` |
| Monitor tick event-only vs pixel/AX split | `src-tauri/src/scheduler/loops/monitor.rs`, `src-tauri/src/scheduler/loops/monitor_phases.rs` | `MonitorTickPermission`, `discard_closed_capture_cache` (`zeroize`), `redact_window_title`, `sanitize_title_with_level`, `Event::Window`, `Event::Context` |
| Process, input, clipboard, file snapshots | `src-tauri/src/scheduler/loops/events.rs` | `event_snapshot_tick_permitted`, own-field checks (`consent.process_monitoring`, `consent.input_activity`, `consent.clipboard_monitoring`, `consent.file_access_monitoring`), `VisionPiiSanitizer` |
| Input counts without raw keystrokes | `crates/maekon-core/src/models/event.rs` | `InputActivityEvent` (`MouseActivity`, `KeyboardActivity` counters only; no text buffer field exists) |
| Process/digest background aggregation | `src-tauri/src/scheduler/loops/system.rs` | `collection_permitted` (`activity_events_permitted_now`), `metrics_collection_permitted` (`may_upload_telemetry`) |
