//! Reads the tables of one window through UI Automation (#14442).
//!
//! One thread owns every COM object: an element found at one look is read again at the
//! next, and it must not outlive the apartment it belongs to. Dropping the reader ends the
//! thread and everything it read. How elements become rows, headings and cells is decided
//! in `table_shape.rs`, which the mutation gates measure on Linux.

use std::ffi::c_void;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use maekon_core::models::gui::price_cell::{Area, Pointed, Scene, Spot, Wanted};
use maekon_core::ports::table_reader::{Reading, TableReadError, TableReader};
use tokio::sync::oneshot;
use windows::core::{Interface, BSTR};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Ole::{
    SafeArrayDestroy, SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationCacheRequest,
    IUIAutomationCondition, IUIAutomationElement, IUIAutomationGridItemPattern,
    IUIAutomationGridPattern, IUIAutomationTableItemPattern, IUIAutomationValuePattern, TreeScope,
    TreeScope_Descendants, TreeScope_Element, TreeScope_Subtree, UIA_AriaRolePropertyId,
    UIA_AutomationIdPropertyId, UIA_BoundingRectanglePropertyId, UIA_ComboBoxControlTypeId,
    UIA_ControlTypePropertyId, UIA_DocumentControlTypeId, UIA_EditControlTypeId,
    UIA_GridColumnCountPropertyId, UIA_GridItemColumnPropertyId, UIA_GridItemColumnSpanPropertyId,
    UIA_GridItemPatternId, UIA_GridItemRowPropertyId, UIA_GridItemRowSpanPropertyId,
    UIA_GridPatternId, UIA_GridRowCountPropertyId, UIA_HeaderItemControlTypeId,
    UIA_IsOffscreenPropertyId, UIA_IsPasswordPropertyId, UIA_IsTablePatternAvailablePropertyId,
    UIA_NamePropertyId, UIA_RuntimeIdPropertyId, UIA_SpinnerControlTypeId,
    UIA_TableItemColumnHeaderItemsPropertyId, UIA_TableItemPatternId,
    UIA_ValueIsReadOnlyPropertyId, UIA_ValuePatternId, UIA_ValueValuePropertyId, UIA_PATTERN_ID,
    UIA_PROPERTY_ID,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, WindowFromPoint, GA_ROOT};

use super::super::table_shape::{probes, shape, Key, Kind, Node, Place, Shape, Value};
use super::com::ComGuard;

/// How long the result of a search stays good. In between, a look reads only the tables
/// that were found.
const SEARCH_AGAIN: Duration = Duration::from_secs(1);
/// The first pause when there was no table. A browser builds its tree only after the first
/// question, so the second answer is often better. The pause doubles with every miss.
const SEARCH_SOON: Duration = Duration::from_millis(100);
const MAX_TABLES: i32 = 32;
const MAX_CELLS: i32 = 4_000;
const MAX_ELEMENTS: usize = 20_000;
const MAX_DEPTH: usize = 48;
/// UI Automation gives up on an application that does not answer, the caller soon after.
const PROVIDER_TIMEOUT_MS: u32 = 1_000;
const ANSWER_TIMEOUT: Duration = Duration::from_secs(3);

type Answer = Result<Reading, TableReadError>;

struct Request {
    window: u64,
    pointer: Option<(i32, i32)>,
    wanted: Wanted,
    answer: oneshot::Sender<Answer>,
}

/// Holds nothing but the way to its thread.
pub struct WindowsTableReader {
    requests: mpsc::Sender<Request>,
}

impl WindowsTableReader {
    pub fn new() -> std::io::Result<Self> {
        let (requests, incoming) = mpsc::channel();
        std::thread::Builder::new()
            .name("maekon-table-reader".into())
            .spawn(move || serve(&incoming))?;
        Ok(Self { requests })
    }
}

#[async_trait]
impl TableReader for WindowsTableReader {
    async fn read(&self, window: u64, pointer: Option<(i32, i32)>, wanted: &Wanted) -> Answer {
        let (answer, waiting) = oneshot::channel();
        let request = Request {
            window,
            pointer,
            wanted: wanted.clone(),
            answer,
        };
        let sent = self.requests.send(request);
        sent.map_err(|_| TableReadError::Unavailable)?;
        match tokio::time::timeout(ANSWER_TIMEOUT, waiting).await {
            Ok(answer) => answer.unwrap_or(Err(TableReadError::Unavailable)),
            Err(_) => Err(TableReadError::TimedOut),
        }
    }
}

fn serve(incoming: &mpsc::Receiver<Request>) {
    // SAFETY: the reserved argument is null and the flag is a documented COINIT value. The
    // guard is created only after success and declared before `eyes`, so every interface is
    // released before the apartment ends, on this same thread. The DPI call only changes
    // the coordinates this thread sees: physical pixels, whatever the process declared.
    let initialized = unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        windows_sys::Win32::System::Com::CoInitializeEx(
            std::ptr::null(),
            windows_sys::Win32::System::Com::COINIT_MULTITHREADED as u32,
        )
    };
    let _com = (initialized >= 0).then_some(ComGuard);
    // SAFETY: COM is initialized on this thread, or the first call fails and nothing is read.
    let mut eyes = unsafe { Eyes::open() };
    if let Err(error) = &eyes {
        tracing::warn!(%error, "UI Automation is unavailable; tables cannot be read");
    }
    while let Ok(request) = incoming.recv() {
        // Nobody waits for this one any more.
        if request.answer.is_closed() {
            continue;
        }
        let answer = match &mut eyes {
            // SAFETY: COM stays initialized on this thread while `_com` lives, and all
            // interfaces in `eyes` were created on it.
            Ok(eyes) => unsafe { eyes.look(&request) },
            Err(_) => Err(TableReadError::Unavailable),
        };
        let _ = request.answer.send(answer);
    }
}

struct Found {
    window: u64,
    at: Instant,
    good_for: Duration,
    document: String,
    tables: Vec<IUIAutomationElement>,
}

struct Eyes {
    uia: IUIAutomation,
    is_table: IUIAutomationCondition,
    /// What a search needs of each table: its size.
    size: IUIAutomationCacheRequest,
    /// What a look needs of each element in a table.
    content: IUIAutomationCacheRequest,
    /// What a hit test needs: which element it is.
    identity: IUIAutomationCacheRequest,
    /// What names a document.
    page: IUIAutomationCacheRequest,
    found: Option<Found>,
}

/// Every method is unsafe for the same reason: it calls COM interfaces, so it must run on
/// the thread that initialized COM and created them. Each interface comes from a checked
/// result and is released on drop.
impl Eyes {
    unsafe fn open() -> windows::core::Result<Self> {
        let uia: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
        let limits: IUIAutomation2 = uia.cast()?;
        limits.SetConnectionTimeout(PROVIDER_TIMEOUT_MS)?;
        limits.SetTransactionTimeout(PROVIDER_TIMEOUT_MS)?;
        let cache =
            |scope: TreeScope, patterns: &[UIA_PATTERN_ID], properties: &[UIA_PROPERTY_ID]| {
                let cache = uia.CreateCacheRequest()?;
                cache.SetTreeScope(scope)?;
                for pattern in patterns {
                    cache.AddPattern(*pattern)?;
                }
                for property in properties {
                    cache.AddProperty(*property)?;
                }
                windows::core::Result::Ok(cache)
            };
        let size = cache(
            TreeScope_Element,
            &[UIA_GridPatternId],
            &[UIA_GridRowCountPropertyId, UIA_GridColumnCountPropertyId],
        )?;
        let content = cache(
            TreeScope_Subtree,
            &[
                UIA_GridItemPatternId,
                UIA_TableItemPatternId,
                UIA_ValuePatternId,
            ],
            &[
                UIA_AriaRolePropertyId,
                UIA_AutomationIdPropertyId,
                UIA_BoundingRectanglePropertyId,
                UIA_ControlTypePropertyId,
                UIA_GridItemColumnPropertyId,
                UIA_GridItemColumnSpanPropertyId,
                UIA_GridItemRowPropertyId,
                UIA_GridItemRowSpanPropertyId,
                UIA_IsOffscreenPropertyId,
                UIA_IsPasswordPropertyId,
                UIA_NamePropertyId,
                UIA_RuntimeIdPropertyId,
                UIA_TableItemColumnHeaderItemsPropertyId,
                UIA_ValueIsReadOnlyPropertyId,
                UIA_ValueValuePropertyId,
            ],
        )?;
        let identity = cache(TreeScope_Element, &[], &[UIA_RuntimeIdPropertyId])?;
        let page = cache(
            TreeScope_Element,
            &[UIA_ValuePatternId],
            &[UIA_ControlTypePropertyId, UIA_ValueValuePropertyId],
        )?;
        let is_table =
            uia.CreatePropertyCondition(UIA_IsTablePatternAvailablePropertyId, &true.into())?;
        Ok(Self {
            uia,
            is_table,
            size,
            content,
            identity,
            page,
            found: None,
        })
    }

    unsafe fn look(&mut self, request: &Request) -> Answer {
        // Same rule as the focused-element extractor: no text while a debugger is attached.
        if windows_sys::Win32::System::Diagnostics::Debug::IsDebuggerPresent() != 0 {
            return Err(TableReadError::Unavailable);
        }
        let window = HWND(request.window as usize as *mut c_void);
        let mut pause = SEARCH_SOON;
        let known = self
            .found
            .take()
            .filter(|found| found.window == request.window);
        if let Some(missed) = known.as_ref().filter(|found| found.tables.is_empty()) {
            pause = SEARCH_AGAIN.min(missed.good_for * 2);
        }
        let known = known.filter(|found| found.at.elapsed() < found.good_for);
        // A table the page replaced since the search no longer answers; search again then.
        let again = known.and_then(|found| Some((self.shapes(&found.tables).ok()?, found)));
        let (shapes, found) = match again {
            Some(read) => read,
            None => {
                let mut found = self.search(window, request.window)?;
                if found.tables.is_empty() {
                    found.good_for = pause;
                }
                (self.shapes(&found.tables)?, found)
            }
        };
        let mut scene = Scene {
            document: found.document.clone(),
            dpi: GetDpiForWindow(window),
            tables: shapes.iter().map(|shape| shape.table.clone()).collect(),
        };
        self.found = Some(found);
        for spot in scene.matches(&request.wanted).unwrap_or_default() {
            let cell = &mut scene.tables[spot.table].rows[spot.row].cells[spot.column];
            cell.visible =
                cell.visible && self.exposed(window, cell.area, &shapes[spot.table], spot);
        }
        let pointed = request.pointer.and_then(|(x, y)| {
            let key = self.under(window, x, y)?;
            let place = |(table, shape): (usize, &Shape)| {
                let (row, column) = shape.find(&key)?;
                Some(Spot { table, row, column })
            };
            // A table inside a cell of another one comes later, and the pointer means it.
            let spot = shapes.iter().enumerate().rev().find_map(place)?;
            Some(Pointed { x, y, spot })
        });
        Ok(Reading { scene, pointed })
    }

    unsafe fn search(&self, window: HWND, handle: u64) -> Result<Found, TableReadError> {
        let at = Instant::now();
        let list = self.uia.ElementFromHandle(window).and_then(|root| {
            root.FindAllBuildCache(TreeScope_Descendants, &self.is_table, &self.size)
        });
        let list = list.map_err(gone)?;
        let count = list.Length().map_err(gone)?;
        if count > MAX_TABLES {
            return Err(TableReadError::TooLarge);
        }
        let (mut tables, mut cells) = (Vec::new(), 0_i32);
        for at in 0..count {
            let table = list.GetElement(at).map_err(gone)?;
            let grid: IUIAutomationGridPattern =
                table.GetCachedPatternAs(UIA_GridPatternId).map_err(gone)?;
            let rows = grid.CachedRowCount().map_err(gone)?;
            let columns = grid.CachedColumnCount().map_err(gone)?;
            cells = cells.saturating_add(rows.saturating_mul(columns));
            tables.push(table);
        }
        if cells > MAX_CELLS {
            return Err(TableReadError::TooLarge);
        }
        let document = tables.first().map(|table| self.document(table));
        Ok(Found {
            window: handle,
            at,
            good_for: SEARCH_AGAIN,
            document: document.unwrap_or_default(),
            tables,
        })
    }

    /// The address of the page around `table`, or nothing outside a browser.
    unsafe fn document(&self, table: &IUIAutomationElement) -> String {
        let Ok(walker) = self.uia.ControlViewWalker() else {
            return String::new();
        };
        let mut element = table.clone();
        for _ in 0..MAX_DEPTH {
            let Ok(parent) = walker.GetParentElementBuildCache(&element, &self.page) else {
                break;
            };
            if parent.CachedControlType() == Ok(UIA_DocumentControlTypeId) {
                let value =
                    parent.GetCachedPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId);
                return text(value.and_then(|value| value.CachedValue()));
            }
            element = parent;
        }
        String::new()
    }

    unsafe fn shapes(&self, tables: &[IUIAutomationElement]) -> Result<Vec<Shape>, TableReadError> {
        let mut left = MAX_ELEMENTS;
        let mut shapes = Vec::with_capacity(tables.len());
        for table in tables {
            let table = table.BuildUpdatedCache(&self.content).map_err(gone)?;
            shapes.push(shape(&node(&table, MAX_DEPTH, &mut left)?));
        }
        Ok(shapes)
    }

    /// Whether every checked point of the cell shows the cell, not a window, a popup or a
    /// fixed heading above it, and not the edge of a scroll area.
    unsafe fn exposed(&self, window: HWND, area: Area, shape: &Shape, spot: Spot) -> bool {
        probes(area).is_some_and(|points| {
            points.iter().all(|&(x, y)| {
                let key = self.under(window, x, y);
                key.and_then(|key| shape.find(&key)) == Some((spot.row, spot.column))
            })
        })
    }

    /// The element at a point, if nothing but `window` is on top there.
    unsafe fn under(&self, window: HWND, x: i32, y: i32) -> Option<Key> {
        let point = POINT { x, y };
        if GetAncestor(WindowFromPoint(point), GA_ROOT) != window {
            return None;
        }
        let element = self.uia.ElementFromPointBuildCache(point, &self.identity);
        key(&element.ok()?)
    }
}

fn gone(error: windows::core::Error) -> TableReadError {
    tracing::debug!(
        code = error.code().0,
        "a UI Automation call failed while reading tables"
    );
    TableReadError::Unavailable
}

fn text(value: windows::core::Result<BSTR>) -> String {
    value.map(|value| value.to_string()).unwrap_or_default()
}

/// Copies one element and everything below it out of the cache.
///
/// # Safety
/// `element` carries the `content` cache, and the call runs on the thread that made it.
unsafe fn node(
    element: &IUIAutomationElement,
    depth: usize,
    left: &mut usize,
) -> Result<Node, TableReadError> {
    let deeper = depth.checked_sub(1).ok_or(TableReadError::TooLarge)?;
    *left = left.checked_sub(1).ok_or(TableReadError::TooLarge)?;
    let password = !element
        .CachedIsPassword()
        .is_ok_and(|password| !password.as_bool());
    let value = element
        .GetCachedPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
        .ok()
        .filter(|_| !password)
        .map(|value| Value {
            read_only: !value.CachedIsReadOnly().is_ok_and(|fixed| !fixed.as_bool()),
            text: text(value.CachedValue()),
        });
    let control = element.CachedControlType().map_err(gone)?;
    let fields = [
        UIA_EditControlTypeId,
        UIA_ComboBoxControlTypeId,
        UIA_SpinnerControlTypeId,
    ];
    let heading =
        control == UIA_HeaderItemControlTypeId || text(element.CachedAriaRole()) == "columnheader";
    let kind = if heading {
        Kind::ColumnHeading
    } else if fields.contains(&control) || value.as_ref().is_some_and(|value| !value.read_only) {
        Kind::Field
    } else {
        Kind::Other
    };
    let area = element.CachedBoundingRectangle().unwrap_or_default();
    let mut children = Vec::new();
    if let Ok(list) = element.GetCachedChildren() {
        for at in 0..list.Length().map_err(gone)? {
            let child = list.GetElement(at).map_err(gone)?;
            children.push(node(&child, deeper, left)?);
        }
    }
    Ok(Node {
        key: key(element).ok_or(TableReadError::Unavailable)?,
        kind,
        id: text(element.CachedAutomationId()),
        name: if password {
            String::new()
        } else {
            text(element.CachedName())
        },
        area: Area {
            left: area.left,
            top: area.top,
            right: area.right,
            bottom: area.bottom,
        },
        offscreen: !element
            .CachedIsOffscreen()
            .is_ok_and(|away| !away.as_bool()),
        password,
        place: place(element),
        value,
        headings: headings(element).unwrap_or_default(),
        children,
    })
}

/// # Safety
/// As for [`node`].
unsafe fn place(element: &IUIAutomationElement) -> Option<Place> {
    let item: IUIAutomationGridItemPattern =
        element.GetCachedPatternAs(UIA_GridItemPatternId).ok()?;
    Some(Place {
        row: item.CachedRow().ok()?,
        column: item.CachedColumn().ok()?,
        rows: item.CachedRowSpan().ok()?,
        columns: item.CachedColumnSpan().ok()?,
    })
}

/// # Safety
/// As for [`node`].
unsafe fn headings(element: &IUIAutomationElement) -> Option<Vec<Key>> {
    let item: IUIAutomationTableItemPattern =
        element.GetCachedPatternAs(UIA_TableItemPatternId).ok()?;
    let list = item.GetCachedColumnHeaderItems().ok()?;
    let length = list.Length().ok()?;
    // A heading without a key stays in the path as one that cannot be read.
    let one = |at| list.GetElement(at).ok().and_then(|heading| key(&heading));
    Some((0..length).map(|at| one(at).unwrap_or_default()).collect())
}

/// # Safety
/// As for [`node`]; the element needs only its runtime id in the cache.
unsafe fn key(element: &IUIAutomationElement) -> Option<Key> {
    let array = element
        .GetRuntimeId()
        .ok()
        .filter(|array| !array.is_null())?;
    let read = || {
        let (first, last) = (SafeArrayGetLBound(array, 1)?, SafeArrayGetUBound(array, 1)?);
        let mut parts = Vec::new();
        for at in first..=last {
            let mut part = 0_i32;
            SafeArrayGetElement(array, &raw const at, (&raw mut part).cast())?;
            parts.push(part);
        }
        windows::core::Result::Ok(parts)
    };
    let key = read().ok();
    // The caller of GetRuntimeId owns the array.
    let _ = SafeArrayDestroy(array);
    key
}
