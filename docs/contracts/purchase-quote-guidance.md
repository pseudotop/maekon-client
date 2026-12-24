[English](./purchase-quote-guidance.md) | [한국어](./purchase-quote-guidance.ko.md)

# Read-only guidance for a quoted unit price

## Saved copies and row selection (#14441)

Pick the purchase request first and the supplier quote second. Only the last saved
contents of the two local XLSX workbooks are available. Unsaved Excel edits are excluded.

| Step | Native checks | Retention |
| --- | --- | --- |
| Ordinary review (`select`) | Read the two picker paths, then compare the documents. | Discard paths on return. Replaying the attempt cannot upgrade a review. |
| Separate opt-in (`select_for_guidance`) | Use the same comparison. Reject duplicate items, invalid numbers and untrusted formulas. Show a supplier total mismatch with the difference. | Keep paths and digests for a matching pair in native memory for up to five minutes after review. A native timer enforces the limit. |
| Choose a row (`choose_price`) | Accept an attempt ID and the zero-based index in the review. Reopen both files, check each SHA-256 and recompute the review. | Issue a random source ID for a unique item. A second row cannot replace a selected row. |
| Verify again (`recheck_price`) | Verify attempt, source ID, both digests, review and row evidence. | Keep the original deadline. Discard the choice and access on a changed, missing or unreadable file. |
| Cancel, replace, expire or stop | Check ownership before and during reads and again before publication. | Invalidate the selection. Late completion or cancellation cannot replace a newer source. |

The source binds the case, revisions and digests, item, quantity, unit, currency,
supplier unit price and actual quote sheet and price cell. The header and item row
determine the address. Budget price, extended amount and totals cannot supply it.
Amounts are whole won within the exact JavaScript integer range.

The existing `review_purchase_quote` IPC accepts a closed set of fields per request.
The renderer cannot choose a path, price, digest or cell. The initial review has
details for display. A successful selection returns only the source ID and row
index. Keep paths, workbook data and prices out of logs and analytics. Each check
describes the saved copies at that instant. Files remain editable between checks.

### Controls

- B-208 at 3 EA × 14,800 KRW gives 44,400 before tax, 4,440 VAT and 48,840
  gross. Moving the price column changes the new review from `견적!F8` to `견적!H8`.
- Change only the item name in either document while preserving filename, revision
  and amount. The original reference fails with `saved_copy_changed`. Disabling
  the digest comparison in an isolated build makes
  `saved_copy_change_in_either_document_invalidates_the_pair_even_with_identical_prices` fail.
- `guidance_requires_opt_in_and_never_changes_either_file` compares contents and
  modification times before and after ordinary and opted-in review. The command
  tests in `source/tests.rs` cover injected fields, replacement, expiry, cancellation
  and late completion.

## Read-only session (#14440)

Guidance starts off. Opting into file rechecks and selecting a row still leaves
guidance off until the user chooses **Start read-only guidance**. At start the only
eligible surface is the current Maekon review in the main window (`main`), and the
grant carries no screen, audio, external input, clipboard or transmission rights.
While the session is active, the user may explicitly choose a month and one listed
window of another application for unit-price cell guidance (#14442; see
[price-cell-guidance.md](./price-cell-guidance.md)). That extends the session to `main`
and that one chosen window (plus its owned dialogs), with up to five seconds in a row
while switching between them, under the live capture policy and exclusion rules for
that window. Both saved workbooks are rechecked once more before the chosen window is
read. Still no pixels are captured and no input, clipboard, ticket or external request
is issued. Existing background monitoring settings remain independent.

| Event | Core decision | Native and renderer responsibilities |
| --- | --- | --- |
| Off → row chosen | Source only | Show price, revision, supplier cell, scope, time limits and controls. |
| Decline or Esc before start | Remain off | Cancel the source and remove the card without a start command. |
| Start | Allow a single job under a valid policy, source and main window | Start the native clock, recheck both files, check policy and generation again before showing the active state. |
| Status poll or inline confirmation | Report time left | Keep the deadline. Announce state transitions and keep the ticking timer quiet. |
| Explicit recheck | Refresh idle time only if still valid | Recheck both files. Allow only one outstanding read. Delayed completion cannot renew consent. |
| Choose a window for cell guidance (#14442) | Bind one external window from `main`, then recheck both files | List allowed windows only on request in `main`. Authorize the chosen window, recheck both workbooks, and start the follower. Choosing a cell refreshes idle time within the five-minute cap; switching windows clears the view and allows up to five seconds. |
| Unknown policy, privacy mode, lock, revoked window permit or an unchosen window | Withhold and terminate | Reject at admission or publication (`blocked`). Remove any outline, discard the source and require new selection and consent. |
| Changed file, failed read, cancellation or replacement | End | Invalidate both handles. Explain when the user needs to pick the files again. |
| Stop, Esc, close, expiry, focus loss without a chosen window, or >5 s between windows | End | Invalidate the generation, signal cancellation, disarm the timer, stop any search and discard the source. While a chosen-window search runs, webview blur and `Focused(false)` yield to native window tracking; `pagehide`, Esc and Stop still end at once. |
| Late response or old stop | Discard | Ignore the old ID. If a pending start completes after dismissal, stop only the returned ID. |

The core compares supplied monotonic instants with the earlier of idle and
absolute expiry. The deadline itself is out of bounds. An older source can
shorten the session further. The trial defaults allow 60 seconds to read and
recheck an item and cap saved-file access at five minutes even with repeated
interaction. These are provisional limits without usage measurements. Review
`IDLE` and `MAX_LIFETIME` in `models/live_session.rs` together with response
bounds, renderer timers, localized copy and boundary tests when tuning them.
The IPC accepts neither a clock nor a policy override.

Tauri checks focus, visibility, minimization and current privacy settings.
On Windows keyboard focus sits in WebView2's child window and Tauri reports the
main window as unfocused, so the check compares the foreground window handle
instead. The webview handles blur, page exit and visibility loss separately.
OS lock transitions and screen reader speech require installed-client testing
on each supported platform.

### Synthetic test evidence

| Interval | Guidance commands | Display reads | Microphone | fetch | Clipboard writes |
| --- | --- | ---: | ---: | ---: | ---: |
| Positive controls on test doubles | None | 1 | 1 | 1 | 1 |
| Before start or on decline | None | 0 | 0 | 0 | 0 |
| Start → poll → explicit recheck | start → status → refresh | 0 | 0 | 0 | 0 |
| 61 seconds after stop | One stop, then none | 0 | 0 | 0 | 0 |

`QuoteGuidance.test.tsx` resets the webview counters after positive controls
and checks the entire native invocation sequence. These measurements cover
the component and mocked IPC. They do not measure system calls across the
installed app. Native tests use temporary XLSX files and a paused clock.
The core barrier test exercises start → pending read → stop → new selection
and start → discard old result → accept new result. Removing the generation
comparison alone in an isolated build makes that test fail.

```sh
cargo test -p maekon-core --lib live_session
cargo test -p maekon-core --lib price_cell
cargo test -p maekon-core --lib price_guidance
cargo test -p maekon-monitor --lib front_window
cargo test -p maekon-core -p maekon-storage --lib purchase_quote_review
cargo test -p maekon-app --features webdriver --lib purchase_quote_review
cargo test -p maekon-app --features webdriver --test ipc_command_contract
pnpm --dir crates/maekon-web/frontend exec vitest run purchaseQuoteReview PurchaseQuoteReviewPage QuoteGuidance PriceCellFinder priceCell
```
