//! Outlines one cell with a window of its own (#14442).
//!
//! One thread owns that window: only the thread that made a window can remove it, and it
//! has to answer the messages Windows sends to every window. What the frame looks like is
//! decided in `outline_shape.rs`, which the mutation gates measure on Linux.

use std::ffi::c_void;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use maekon_core::ports::cell_outline::{CellOutline, OutlineError, Place, LEASE};
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, AC_SRC_ALPHA,
    AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, DIB_RGB_COLORS,
};
use windows::Win32::UI::HiDpi::{
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, GetWindow, GetWindowLongPtrW,
    IsIconic, IsWindowVisible, KillTimer, PeekMessageW, PostThreadMessageW, SetTimer, SetWindowPos,
    ShowWindow, UpdateLayeredWindow, GWL_EXSTYLE, GW_HWNDPREV, HWND_TOP, HWND_TOPMOST, MSG,
    PM_NOREMOVE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, ULW_ALPHA,
    WM_APP, WM_QUIT, WM_TIMER, WS_DISABLED, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use super::super::outline_shape::{picture, Picture};

/// The thread does nothing else, so a later answer means that the system is stuck.
const ANSWER_TIMEOUT: Duration = Duration::from_millis(300);
/// Tells the thread that there is an order.
const WAKE: u32 = WM_APP;
const LEASE_TIMER: usize = 1;

type Answer = Result<(), OutlineError>;

struct Order {
    /// Where the outline goes. `None` removes it.
    place: Option<Place>,
    /// Nobody waits for the answer after this.
    until: Instant,
    answer: mpsc::SyncSender<Answer>,
}

/// Holds nothing but the way to its thread. Dropping it ends the thread and the outline.
pub struct WindowsCellOutline {
    thread: u32,
    orders: mpsc::Sender<Order>,
}

impl WindowsCellOutline {
    pub fn new() -> std::io::Result<Self> {
        let (orders, incoming) = mpsc::channel();
        let (ready, started) = mpsc::channel();
        std::thread::Builder::new()
            .name("maekon-cell-outline".into())
            .spawn(move || serve(&incoming, &ready))?;
        let thread = started.recv().map_err(std::io::Error::other)?;
        Ok(Self { thread, orders })
    }

    fn order(&self, place: Option<Place>) -> Answer {
        let (answer, answered) = mpsc::sync_channel(1);
        let order = Order {
            place,
            until: Instant::now() + ANSWER_TIMEOUT,
            answer,
        };
        let sent = self.orders.send(order);
        sent.map_err(|_| OutlineError::Unavailable)?;
        // SAFETY: takes no pointers, and fails when the thread is gone.
        let woken = unsafe { PostThreadMessageW(self.thread, WAKE, WPARAM(0), LPARAM(0)) };
        woken.map_err(|_| OutlineError::Unavailable)?;
        match answered.recv_timeout(ANSWER_TIMEOUT) {
            Ok(answer) => answer,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(OutlineError::TimedOut),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(OutlineError::Unavailable),
        }
    }
}

impl CellOutline for WindowsCellOutline {
    fn show(&self, place: Place) -> Answer {
        self.order(Some(place))
    }

    fn hide(&self) -> Answer {
        self.order(None)
    }
}

impl Drop for WindowsCellOutline {
    fn drop(&mut self) {
        // SAFETY: as in `order`. The thread leaves its loop and removes its window.
        let _ = unsafe { PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0)) };
    }
}

fn serve(orders: &mpsc::Receiver<Order>, ready: &mpsc::Sender<u32>) {
    let mut message = MSG::default();
    let mut pen = Pen::default();
    // SAFETY: `message` is valid for every call that fills it, and `pen` stays on this
    // thread, which is what its methods ask for. The DPI call only changes the coordinates
    // this thread uses: physical pixels, whatever the process declared. The first look at
    // the queue creates it, so it exists before anyone can post to it.
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = PeekMessageW(&raw mut message, None, 0, 0, PM_NOREMOVE);
        let thread = windows_sys::Win32::System::Threading::GetCurrentThreadId();
        if ready.send(thread).is_err() {
            return;
        }
        // 0 is the end, -1 an error that would only repeat itself.
        while GetMessageW(&raw mut message, None, 0, 0).0 > 0 {
            match message.message {
                WAKE => orders.try_iter().for_each(|order| pen.obey(&order)),
                // Input methods run timers on this thread, too.
                WM_TIMER if pen.is_lease(&message) => pen.hide(),
                _ => {
                    DispatchMessageW(&raw const message);
                }
            }
        }
    }
}

/// The window, once it was needed, and the picture it shows.
#[derive(Default)]
struct Pen {
    frame: Option<HWND>,
    drawn: Option<Place>,
}

/// Every method is unsafe for the same reason: it works with a window, so it must run on
/// the thread that made it.
impl Pen {
    unsafe fn obey(&mut self, order: &Order) {
        let answer = match order.place {
            // Drawing this now could put the outline around a cell that has moved on.
            Some(_) if Instant::now() >= order.until => Err(OutlineError::TimedOut),
            Some(place) => self.show(place).ok_or(OutlineError::Unavailable),
            None => Ok(()),
        };
        if order.place.is_none() || answer.is_err() {
            self.hide();
        }
        let _ = order.answer.try_send(answer);
    }

    unsafe fn show(&mut self, place: Place) -> Option<()> {
        let target = HWND(place.window as usize as *mut c_void);
        if !IsWindowVisible(target).as_bool() || IsIconic(target).as_bool() {
            return None;
        }
        let frame = self.frame()?;
        if self.drawn != Some(place) {
            self.drawn = None;
            draw(frame, &picture(place.area, place.dpi)?).ok()?;
            self.drawn = Some(place);
        }
        raise(frame, target)?;
        let lease = u32::try_from(LEASE.as_millis()).ok()?;
        (SetTimer(Some(frame), LEASE_TIMER, lease, None) != 0).then_some(())
    }

    fn is_lease(&self, message: &MSG) -> bool {
        self.frame == Some(message.hwnd) && message.wParam == WPARAM(LEASE_TIMER)
    }

    unsafe fn hide(&mut self) {
        if let Some(frame) = self.frame {
            let _ = KillTimer(Some(frame), LEASE_TIMER);
            let _ = ShowWindow(frame, SW_HIDE);
        }
    }

    unsafe fn frame(&mut self) -> Option<HWND> {
        if self.frame.is_none() {
            // Clicks pass through, it cannot become active, and Alt+Tab does not list it.
            let style = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
            let frame = CreateWindowExW(
                style,
                w!("STATIC"),
                w!(""),
                WS_POPUP | WS_DISABLED,
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                None,
            );
            self.frame = frame.ok();
        }
        self.frame
    }
}

impl Drop for Pen {
    fn drop(&mut self) {
        if let Some(frame) = self.frame {
            // SAFETY: `serve` keeps the pen on the thread that made the window.
            let _ = unsafe { DestroyWindow(frame) };
        }
    }
}

/// Shows `frame` directly above `target`, so that whatever covers the window of the cell
/// covers both.
///
/// # Safety
/// `frame` is a window of this thread. `target` may be any handle.
unsafe fn raise(frame: HWND, target: HWND) -> Option<()> {
    let mut above = GetWindow(target, GW_HWNDPREV);
    if above == Ok(frame) {
        above = GetWindow(frame, GW_HWNDPREV);
    }
    let top = if is_topmost(target) {
        HWND_TOPMOST
    } else {
        HWND_TOP
    };
    // The window above can belong to the system, which keeps some in a layer that ours
    // cannot enter. Then the target is the first window of its own layer.
    for after in [above.unwrap_or(top), top] {
        if next_above(target) != Some(frame) {
            let flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW;
            let _ = SetWindowPos(frame, Some(after), 0, 0, 0, 0, flags);
        }
    }
    (next_above(target) == Some(frame)).then_some(())
}

/// The next window above `window` that can be seen. Input methods keep hidden ones between.
///
/// # Safety
/// Takes any handle; every query fails for a window that is gone.
unsafe fn next_above(window: HWND) -> Option<HWND> {
    let mut next = window;
    // The order can change during the walk, and then it would never end.
    for _ in 0..1_000 {
        next = GetWindow(next, GW_HWNDPREV).ok()?;
        if IsWindowVisible(next).as_bool() {
            return Some(next);
        }
    }
    None
}

/// # Safety
/// As for [`next_above`].
unsafe fn is_topmost(window: HWND) -> bool {
    let style = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32;
    style & WS_EX_TOPMOST.0 != 0
}

/// Gives the window its place, size and content in one step.
///
/// # Safety
/// `frame` is a layered window of this thread.
unsafe fn draw(frame: HWND, picture: &Picture) -> windows::core::Result<()> {
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: picture.width,
            // Negative: the first row is the top one.
            biHeight: -picture.height,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    let bitmap = CreateDIBSection(
        None,
        &raw const info,
        DIB_RGB_COLORS,
        &raw mut bits,
        None,
        0,
    )?;
    // The section has room for width x height pixels, which is the length of `pixels`.
    std::ptr::copy_nonoverlapping(picture.pixels.as_ptr(), bits.cast(), picture.pixels.len());
    let memory = CreateCompatibleDC(None);
    let before = SelectObject(memory, bitmap.into());
    let place = POINT {
        x: picture.left,
        y: picture.top,
    };
    let size = SIZE {
        cx: picture.width,
        cy: picture.height,
    };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: u8::MAX,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let drawn = UpdateLayeredWindow(
        frame,
        None,
        Some(&raw const place),
        Some(&raw const size),
        Some(memory),
        Some(&POINT::default()),
        COLORREF(0),
        Some(&raw const blend),
        ULW_ALPHA,
    );
    SelectObject(memory, before);
    let _ = DeleteDC(memory);
    let _ = DeleteObject(bitmap.into());
    drawn
}
