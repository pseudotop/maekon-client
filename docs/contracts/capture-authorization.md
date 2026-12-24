# Capture authorization at runtime

[한국어](capture-authorization.ko.md) · [Event OCR](ocr-context.md) · #12018

The launch path in `src-tauri/src/app_runtime_launch/capture_wiring.rs` passes the real configuration manager and pause state to `SharedCaptureServices`. The processor and the encrypted storage wrapper share a single `LiveCaptureAuthority` bound to the consent manager used by erasure. A permit cannot be renewed for previously acquired pixels. The pause epoch, effective consent record, configuration epoch, clock, battery veto and native permission remain revocable. A permit retains a keyed title comparison value. The scheduler and manual commands suppress collected titles when title collection is off.

## Paths and checks

| Entry point | Acquisition or read | Retention and publication |
| --- | --- | --- |
| Monitor preview | `monitor_phases::capture_ring_thumbnail_if_due` compares the active app, authorizes the original window, then calls `preview_authorized` | Recheck after the await. Push through `push_authorized`. Discard stale origins even after pause and resume between ticks. |
| Full, medium and thumbnail storage triggers | `monitor.rs` binds the tick permit. `helpers/capture.rs` uses `capture_authorized` for every importance level | Check after processing, inside file storage, on the metadata worker, before the event and before returning text or pixels. Guarded frames bypass legacy delta and thumbnail caches. |
| Pre-event and forced post-event | `flush_pre_event` drains only authorized entries. `capture_post_event` uses `thumbnail_authorized` | Historical retention checks the original grant for each entry. A switch to another allowed app need not erase valid history. The post-event frame must still match the live scene. |
| Detection overlay | `detection_helper::maybe_reanalyze_detection` checks the original scene and OCR consent. The latest-frame finder reads through `AuthorizedFrameStorage` | Recheck the consumer and original image before and after the read. Recheck the requesting scene before emitting. Restart has no authorized latest frame until a fresh write. |
| Manual screenshot and scene analysis | `commands/capture.rs` keeps the existing user-command gates and binds the observed focused window to the same processor | Guard image writes, metadata, OCR replies, and any extracted AX text under its own permission. There is no fallback to a primary monitor on an unknown focus. |
| Event OCR | `processor/context_ocr.rs` shares one authorized preview acquisition | Only transient local input reaches the recognizer. The [analysis contract](ocr-context.md) covers downstream sinks. |
| Chosen window for price guidance (#14442) | `purchase_quote_review/live/search.rs` lists `choosable_windows` only on request in `main` (omitting excluded windows and filtering titles per `window_title_collection` and PII level) and binds one chosen window through `authorize_window` (`WindowGuard`). Takes no pixels and does not require `full_text_extraction` | Recheck `CurrentScene` (live policy, permission epoch, same PID, and exclusion rules on the current title) before and after every table read, and `Retain` while switching windows when nothing is read. Revocation, PID change, a newly excluded title or a closed window ends the session and clears the outline. |

In `maekon-vision/src/capture.rs`, the acquisition worker resolves the authorized physical display ID. `capture_pixels_authorized` checks it immediately before and after the native read. A permission failure cannot fall through to the legacy acquisition or batch writer. Thumbnail data and change observations have no cross-tick authorization cache. A single tick may share an origin across consumers. Retention rechecks live policy without enumerating windows, while acquisition and current-scene checks perform fresh observations.

The CLI permission probes, explicitly launched diagnostics and history browsing use their existing contracts. They are outside the automatic monitor loop. Capture exclusion and OCR text sanitization do not guarantee redaction of every image. Storage already committed before revocation remains subject to the existing deletion and retention policy.

## Platform boundaries

| Platform | Information used | Limits |
| --- | --- | --- |
| Windows | Foreground HWND, visible non-minimized top-level windows, PID, process name, title and screen bounds | Hidden and minimized windows are skipped, and so are windows that DWM cloaks, such as those on another virtual desktop. A fully covered window may still cause conservative refusal. |
| macOS | Non-interactive recording preflight and on-screen CoreGraphics entries, frontmost normal layer, window number, owner and desktop points | Missing titles can occur on untitled windows. A different foreground AX title, owner or geometry prevents binding. Backing pixels and desktop points stay separate. |
| X11 | EWMH stacking list, viewable override-redirect windows, PID, process name, title and root coordinates | Requires a usable local X11 inventory. Unknown owners or races can deny an otherwise allowed capture. |
| Wayland and other unavailable desktops | No trusted full inventory | Refuse capture. XWayland alone cannot attest all visible windows. |

The runtime bounds metadata observation to one worker and one queued query, with a 750 ms deadline. Failure, ambiguous display geometry and missing identities cause denial. A late response cannot satisfy a later request. Native enumeration and pixel reads are separate OS calls. Changes that appear and disappear entirely between observations cannot be ruled out.

## Reproduction

Run the four-crate Linux library suite with the `webdriver` feature. Focus on `capture_native_policy_blocks_incomplete_or_shared_display_before_pixels_and_disk`, `late_denied_ring_marker_never_reaches_subsequent_flush`, `capture_authority`, `ring_pause` and `origin_storage_tests`. These exercise synthetic markers, real temporary storage, zero-pixel refusals, revocation, failed enumeration, foreground switches, and a second monitor with a negative origin. On Windows, `windows::tests` in `maekon-monitor` checks title, process name and cloaking reads against real Win32 windows. Native OS acceptance requires separate isolated desktop runs.
