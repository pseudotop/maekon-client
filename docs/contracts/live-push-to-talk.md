# Live guidance push-to-talk and local transcription

[한국어](live-push-to-talk.ko.md) · #14446 (MK-LIVE-03.1)

During an active local guidance session, the user can hold a push-to-talk button or hold Space/Enter to speak a short Korean or English utterance while pointing at a field. This slice implements the domain turn machine (`maekon-core::models::audio::live_ptt`), the immediate-cancel capture port extension (`AudioCapturePort::cancel_capture`), the local-only utterance controller (`maekon-audio::live_ptt::LivePttController`), and the bilingual push-to-talk UI surface (`LivePushToTalk.tsx`). Semantic command parsing and execution remain out of scope (MK-LIVE-03.2 / MK-LIVE-02).

## Lifecycle and invariants

| Stage or trigger | Device and buffer behavior | Recognition and handoff behavior |
| --- | --- | --- |
| Before session activation or before explicit voice consent | `open_calls = 0`, `read_calls = 0`; microphone stays closed | Rejects with `session_inactive` or `consent_required`; text input and pointer stay active. |
| Missing local model or cloud/fallback STT configured | `open_calls = 0`; zero background model downloads and zero network requests | Rejects with `model_not_installed` (counted separately) or `cloud_fallback_forbidden`; fallback text input remains usable. |
| Hold press (pointer primary button or Space/Enter `repeat = false`) | Opens default microphone input (`AudioCapturePort::start`), records start timestamp, sets `active_streams = 1` | Allocates monotonic `(session_generation, turn_number)`; OS key repeats (`repeat = true`) are ignored idempotently while competing second-source presses return `busy`. |
| Normal release (`<= 15 s`) | Closes microphone FIRST (`AudioCapturePort::stop`), records `release_to_device_close` latency, sets `active_streams = 0` | Re-verifies live consent/focus/device/pause/15 s gate; wipes PCM without calling STT if any gate closed; otherwise runs local `SttProvider` once and emits at most one `LivePttHandoff` (`transcript`, `silence`, or `recognition_error`). |
| Escape, pointer cancel, missing key-up, focus loss, device unplug, sleep, consent revocation, 15 s ceiling, or view teardown | Immediately calls `AudioCapturePort::cancel_capture`, resets mode to idle, drops stream, and zeroizes buffered PCM (`active_streams = 0`) | Marks the turn cancelled without auto-resume and drops any in-flight or late recognition output (`None`). |

## Privacy, storage, and handoff boundaries

- System audio loopback and non-microphone input sources are never opened.
- `LivePttController` accepts only providers passing `is_strictly_local_stt_provider` (rejecting `"cloud"` and `"fallback"` names at press time and again before `transcribe`).
- Partial previews (`LivePttPartialPreview`) are display-only and carry no execution or handoff type.
- Zero WAV/PCM recordings, zero `TranscriptStoragePort` rows, and zero raw analytics events are written (`external_egress_attempts = 0`, `persisted_recordings = 0`).
- `LivePttTelemetrySnapshot` reports `open_calls`, `read_calls`, `close_calls`, `cancel_calls`, `active_streams`, `active_transcriptions`, `model_not_installed_rejections`, and nearest-rank `p50_us` / `p95_us` plus `failed_attempts` denominators for both `release_to_device_close` and `utterance_end_to_final_transcript`.

## Native IPC and guidance UI wiring

- `review_purchase_quote` (`action: "voice"`, `src-tauri/src/commands/purchase_quote_review/voice.rs`) accepts requests exclusively from `REVIEW_WINDOW` and rejects auxiliary or tracking-panel origins.
- Both `open` and `release` re-verify the active quote session ID, both selected XLSX file digests, foreground window and privacy-mode policy, and `AudioRuntimeState` pause, consent, and strictly local STT configuration.
- Whenever a guidance session stops, expires, loses its allowed window, or detects a modified workbook, `Runtime::clear()` invokes `VoiceSessions::on_session_ended()` to close any open stream immediately; an independent 40 ms native watchdog also aborts active capture on pause toggles, permission revocation, device loss, or the 15 s ceiling without renderer involvement.
- `QuoteGuidance` (`GuidedQuoteReviewPage.tsx`) mounts `LivePushToTalk` with `createLiveVoiceTransport` (`src/api/liveVoice.ts`) only while a guidance session is active, emitting zero voice IPC calls until the user explicitly consents and holds push-to-talk.
