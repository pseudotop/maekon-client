# OCR freshness and analysis delivery

[한국어](ocr-context.ko.md) · [Capture authorization](capture-authorization.md) · #12020

## Sampling policy

The monitor enables context OCR only for an eligible, active tick with capture and OCR enabled, an analyzer, enabled analysis, screen capture consent, OCR processing consent and activity pattern learning consent. Title collection is independent. An excluded scene, pause, missing authority, erasure or power veto prevents use. The new path accepts in-process local OCR only. It does not select a remote fallback, request consent or add a model. Linux without a configured local engine can still take an authorized preview but cannot supply event OCR.

A preview uses the same original pixels as its thumbnail. The vision adapter fingerprints 32 × 32 physical luminance tiles before resizing. A 1% change is a page-level change. Any smaller nonzero tile change also counts as a region of interest, so a single edited cell can trigger a refresh. Dimensions are part of the signature. This deliberately favors small text changes over avoiding updates from blinking cursors. Equal-luminance color changes can be missed. Fingerprints are keyed for the current process and held in memory only. No extra screenshot, disk write, stored-frame importance adjustment, or persistent text cache is needed.

The default preview cadence is 5 seconds. `OcrPolicy::event_context` requires 5 seconds between attempts, including failures, and refreshes at 30 seconds from the sample time. The minimum prevents rapid edits or retries from starting OCR every tick. Six default observation intervals bound reuse on static content. The actual interval also depends on the configured capture throttle and available monitor ticks. A changed observation supersedes in-flight analysis before waiting for OCR. A sample from an old window, display or policy is discarded. The reader has a 4-second await budget. A blocked native call may finish later and cannot publish its late output. Empty text, failure, expiry and unavailable OCR never advance success or resurrect old text.

Preview preparation can take longer on one display than the next. A newer sample may therefore arrive before another OCR attempt is allowed even when the captures are five seconds apart. The monitor keeps only the latest unpolled reader in memory and retries on a regular tick that skips the preview. A new capture replaces it. A denied tick, pause, loss of eligibility or window change clears it. Each retry checks the original analysis grant, retention, foreground scene and OCR permissions again. The capture timestamp and permit remain bound to the text. Retrying takes no screenshot and cannot authorize a storage write.

## Ownership from acquisition through publication

| Stage | Identity and time | Authorization and limit |
| --- | --- | --- |
| Preview | Original display, foreground binding, tile fingerprint and monotonic acquisition time | [Capture checks](capture-authorization.md) before and after acquisition. No sample if the local engine is unavailable. |
| OCR | `ContextOcr` and `OcrContextState` own the scope, input revision and request generation | Recheck OCR authority around the local reader. Only accepted nonempty source-sanitized text is offered. The existing high-importance image masking path is independent. |
| Event analysis | The same app and title can submit new OCR. A fresh worker generation carries the original capture through `on_significant_event_with_original_capture_outcome` into `CurrentActivity.ocr_hint`. | One running job and at most one latest pending job. Replacement drops the prior future. Expire at the earlier of 15 seconds after submission and 30 seconds after acquisition. Shutdown invalidates and aborts the job. Existing analyzer throttle still applies, 120 seconds by default. A refresh does not guarantee a suggestion or a provider call. |
| Periodic analysis | Accessibility and event history, with a separate activity-pattern hash. No OCR hint is supplied. | Keep the configured interval (300 seconds by default) and shared analyzer throttle. Bind analysis settings, consent identity and pause epoch. Recheck before resuming analysis or publishing. A periodic suggestion does not attest a current screen. |
| Storage, review queue, overlay and toast | The producer's original guard travels with the result | Recheck on storage and notification polls, after contention on the scorer and queue, and before callbacks. A settings snapshot replacement conservatively invalidates pending inference even if unrelated. A later rejection does not roll back earlier committed effects. |

The event path supplies visual text for an editor or canvas even when no accessibility text exists. Periodic analysis continues to use its existing AX and history inputs. Its separate scope prevents a stale screen snippet from being relabeled as a fresh observation. The detection overlay and analyzer scheduling slots do not determine OCR freshness.

## Synthetic evidence

| Deterministic one-second samples | Reader calls | Result |
| --- | --- | --- |
| Unchanged, 100 ticks | 4 | Initial at 0 and age refresh at 30, 60 and 90. Sample age p50 13 s, p95 28 s, maximum 29 s. |
| 12 persistent edits or scrolls, 100 ticks | 13 | Initial plus all 12 edits, 0 missed, observed delay 0–4 s after the synthetic change. |
| Changes ignored in the negative control | 4 | The expected 13 calls fail. Removing the preview OCR branch also fails the original-pixel test. |

These are scheduler fixtures with a fake local reader. They do not measure recognition accuracy, live device latency or the frequency of suggestions. The native adapter uses full-resolution source pixels for text, with no coordinates emitted by the context-only branch. The existing region path retains HiDPI coordinate conversion. See `context_ocr_tests.rs`, `processor/tests.rs` and `helpers/analysis/worker.rs` for sample, revocation, prompt, cancellation and publication checks.
