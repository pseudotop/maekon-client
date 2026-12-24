[English](./price-cell-guidance.md) | [한국어](./price-cell-guidance.ko.md)

# Finding the cell for a unit price in another application

The user has confirmed a unit price in a reviewed quote and now has to type it into
another application (#14442). Maekon finds the cell that takes this price and describes
it. It only reads. It does not click, type, use the clipboard, issue a ticket or send
anything, and it never decides for the user when more than one cell would fit.

| Part | Where | State |
| --- | --- | --- |
| Judgement: which cell, and why not | `maekon-core/src/models/gui/price_cell.rs` | done, runs on every platform |
| Port: read the tables of one window | `maekon-core/src/ports/table_reader.rs` | done |
| Rules from accessibility elements to a table | `maekon-vision/src/accessibility/table_shape.rs` | done, runs on every platform |
| Windows reader (UI Automation) | `maekon-vision/src/accessibility/windows/table.rs` | done |
| One run: looks, chosen cell, outline | `maekon-core/src/services/price_guidance.rs` | done, runs on every platform |
| Port: outline one cell | `maekon-core/src/ports/cell_outline.rs` | done |
| Picture of the outline | `maekon-vision/src/accessibility/outline_shape.rs` | done, runs on every platform |
| Windows outline | `maekon-vision/src/accessibility/windows/outline.rs` | done |
| Window permission (`WindowGuard`) | `maekon-vision/src/capture_authority/window.rs` | done, runs on every platform |
| Where the user is (`FrontWindow`, `Whereabouts`) | `maekon-monitor/src/front_window.rs`, `src/windows.rs` | done; the rule runs on every platform, the facts come from Windows |
| Session, window list, search and follower | `src-tauri/src/commands/purchase_quote_review/live.rs`, `live/desktop.rs`, `live/search.rs` | done |
| Controls, comparison, keyboard list and texts | `maekon-web/frontend/src/pages/purchase-quote-review/PriceCellFinder.tsx`, `src/i18n/priceCell.ts` | done (en, ko, ja, es, zh-CN) |

## Permission and the chosen window

Reading the chosen window requires the existing live capture policy — screen capture
consent, the capture switch, privacy mode off, allowed hours and schedule, not paused, no
battery veto, and native OS permission — together with no exclusion rule for the window's
application or current title, and the user's explicit choice of that window.
`full_text_extraction` is not required: its consent text in the app covers sending
extracted text to an external AI provider, whereas price guidance keeps every read local
in memory and transmits nothing. Nothing is granted automatically.

- The list of open windows (`windows`) is built only on request while Maekon's main window
  is in front. Excluded windows are left out. Titles follow `window_title_collection` and
  the configured PII filter, and withheld titles appear as numbered untitled entries. Each
  list hands out fresh random IDs (`Uuid`), never native handles, and replaces the
  previous list.
- When the user picks a month and one listed window (`find`), Maekon authorizes that
  window, rechecks both saved quote workbooks once more before reading anything from the
  window, and then allows the session across Maekon's main window and that one chosen
  window (including dialogs owned by the chosen window).
- While the user switches between the two windows through the taskbar, Alt+Tab, or
  Maekon's own auxiliary windows, nothing is read and any shown view and outline are
  cleared. Staying in between for five seconds in a row ends the session (`ended`).
- Going to any other window, closing either window, a closed input desktop (such as the
  lock screen or a secure prompt), privacy mode, a changed PID, a title that matches an
  exclusion rule, or any withdrawn capture permission immediately stops the session
  (`blocked`), removes the outline, and revokes the price source.
- Choosing a cell — by resting the pointer or from the keyboard list — refreshes the
  60-second idle limit within the five-minute maximum lifetime. Passive looks do not.

## When a cell is offered

Every line must hold. Words are compared without spaces and in lower case; the item code
is compared as it is. A word above the column that is not known holds the guidance,
because it could change what the column means ("cancelled", "planned").

| Question | Reason when it does not hold |
| --- | --- |
| Does a heading name the confirmed unit price? A budget price does not count. | `other_column` |
| Is the row a line of its own, not a subtotal or total? | `subtotal` |
| Is the code in the item column exactly the wanted one? `B-280` is not `B-208`. | `other_item` |
| Is every other word above the column known? | `heading_unclear` |
| Do the headings give exactly one year and one month? | `month_unknown` |
| Is it the month the user chose? | `other_month` |
| Do the headings and the unit column give exactly one currency and one measure? | `unit_unknown` |
| Are they the currency and the measure of the quote? | `other_unit` |
| Can the user type there? | `password`, `read_only`, `merged` |
| Is the whole cell visible, with nothing on top of it? | `not_visible` |

For a whole window the reason is the one of the cell that came closest. `no_table` means
that the window has no table in its accessibility tree, for example only a picture of
one: text from OCR cannot be pointed at safely, so it is not used. `unreadable` means
that the window is gone or does not answer.

## Who chooses

1. **With the pointer.** The user rests the pointer on one cell for 500 ms. If it is the
   only match, it is outlined. On any other cell the user reads why it is not the one.
   A table that scrolls or sorts under a pointer that does not move chooses nothing.
2. **With the keyboard.** All matches are listed in reading order, and the user chooses
   one. This works only for the list that is shown now: a choice from an earlier list,
   or a cell that does not match, is refused whoever suggested it.

Two matching rows or columns (`several_rows`, `several_columns`) can only be settled in
the list, where the user has seen that there are several.

## When something changes

Any change of the tables, of the address or of the display scale starts a new scene with
a new number. Whatever was shown, listed or suggested for an earlier number is void.

The choice moves with its field, but only if exactly one cell in the new scene has the
same address, table, row id, cell id, headings and item code. Otherwise the choice is
dropped (`changed`) and the user points again. Position on the screen never counts. An
application without ids can still be followed while the item code is unique.

A window that cannot be read clears everything that was shown. Dropping the guide and
the reader drops everything they read. Logs may say how many tables there were and which
row and column was meant, never a text from the table. The address of the page stays in
the process, because it can contain a session token.

## The outline on the screen

- Two bands lie around the cell, each two logical pixels wide: dark inside, white outside.
  One of them stands out against any background. The cell itself stays free.
- The outline is a window of its own. Clicks pass through it, it never becomes active, and
  Alt+Tab does not list it. It lies directly above the window of the cell, so whatever
  covers that window covers the outline, too.
- It appears when the cell was at the same place in two looks in a row. While a table
  scrolls or a window is dragged, there is no outline instead of one that lags behind.
- When the cell is somewhere else, the old outline is removed before anything new is
  drawn. If that fails, the next look tries again.
- Every look confirms the outline. One that nobody confirms for a second removes itself,
  so none stays behind when a look hangs.
- When it cannot be drawn, the guidance says so (`failed`). The texts still say which cell
  is meant.

There is one look every 100 ms, after 30 ms while a cell waits for its outline, and after
a second when the window could not be read.

## What the Windows reader does

- It reads one window, the one it is given. The caller has checked that the user allowed
  this window and that no capture rule excludes it. It takes no picture.
- One thread owns all UI Automation objects. It searches for tables once a second, sooner
  while there are none, and reads only the tables it found in between.
- `visible` is checked on the screen: the centre of the cell and a point inside each
  corner must belong to that cell. Another window, a pop-up, a fixed heading or the edge
  of a scroll area makes the cell `not_visible`. When another window is on top at a
  point, that window is not asked anything.
- Coordinates are physical pixels on every monitor.
- The text of a password field is dropped before anything else sees it.
- It refuses windows that announce more than 32 tables or 4,000 cells. It gives up when
  the application leaves one question unanswered for a second, or a whole look takes
  three. Nothing is read while a debugger is attached to Maekon.

A browser builds its accessibility tree when the first client asks for it, and keeps it
up to date from then on. That costs the browser some time while the guidance runs.

## The mock ERP

`maekon-core/tests/fixtures/mock-erp/` holds three files that belong together.

| File | Content |
| --- | --- |
| `price-table.v1.html` | The page. Synthetic data, no network, saves nothing, counts every click, key, input, clipboard and submit event. `#variant=<name>&lang=ko\|en` selects a variant, `&do=<step>@<ms>` changes the page later. |
| `answers.v1.json` | Written by hand: for each variant the field a person would fill in, or none, and the expected offer or reason. |
| `scenes.v1.json` | What the Windows reader read from each variant in Edge, in both languages, without addresses, areas and scale. |

Ids carry versions: table `monthly-prices@3`, row `B-208@7`, field
`B-208@7/2026-12.confirmed`.

`maekon-core/tests/price_cell_answers.rs` runs on every platform. It points at every cell
of every recorded scene and counts four mistakes separately: the right field is missing
from the list, another field is offered, something is offered where the sheet says to
hold, and the reason is wrong. A second test feeds it guidance with known mistakes, so a
counter that never moves is noticed.

`maekon-vision/tests/mock_erp_live.rs` runs the reader against the page in a real Edge.
It is ignored by default, needs Windows and Edge, and takes about two minutes:

```powershell
cargo test -p maekon-vision --test mock_erp_live -- --ignored --nocapture
```

Edge starts on a private desktop with a temporary profile. Nothing appears on the screen
and no input is sent; the pointer positions are only arguments. The test for changes asks
the desktop every millisecond where the outline is, and compares each new one with the
place the page itself reports for the cell. With
`MAEKON_MOCK_ERP_RECORD=1` the test writes `scenes.v1.json` again.

`maekon-vision/tests/cell_outline.rs` runs with the other tests on Windows. It needs no
browser: plain windows on a private desktop show that the outline lies in the right place,
takes no click and no focus, ends without confirmation and ends with its owner.

## Measured

Edge 159 on Windows 11, one 1920×1080 monitor at 100 %, the page with 42 cells, one look
every 100 ms, 2026-12-17:

| What | Result |
| --- | --- |
| 24 variants × Korean and English × page scale 1 and 1.5 | 96 of 96 as in the answer sheet |
| Changes of the page (sort, zoom, cover, uncover) | 90, none missed |
| From a change until the old view is void | p50 68 ms, p95 147 ms, max 196 ms |
| From a change until the right new view | p50 180 ms, p95 286 ms, max 336 ms |
| From a change until the old outline is gone from the screen | 75, none missed; p50 76 ms, p95 151 ms, max 204 ms |
| From a change until the outline is around the new place | 75, none missed; p50 297 ms, p95 435 ms, max 476 ms |
| One look | p50 22 ms, p95 56 ms, max 108 ms |

The other 15 changes have no old outline (the cell was covered) or no new one (it is now).

With the check on the screen removed, the live tests fail on the covered cell, on the row
that is half under the fixed headings and on the covered window.

## Known limits

- Only Windows has a reader and an outline. On macOS and Linux nothing is offered.
- Only Edge was read. Other browsers and desktop applications are untested, and so are
  monitors with a real scale other than 100 %, several monitors, a real OS lock transition
  and the shell switcher window classes across other Windows builds.
- A grid that announces all its rows but keeps only some in the page counts with all of
  them and may be refused as too large.
- While a table changes all the time, for example because a clock runs in it, the list is
  outdated before the user can choose from it. The pointer still works.
- Headings must use one of the known Korean or English words for the confirmed price,
  the item, the unit and the month. Other words hold the guidance.
- A pop-up that covers only a part between the five checked points is not noticed.
