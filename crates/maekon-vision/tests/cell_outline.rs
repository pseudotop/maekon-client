//! The outline around one cell as Windows sees it (#14442).
//!
//! Every test runs on a desktop of its own, so nothing appears on the screen.
#![cfg(target_os = "windows")]

mod private_desktop;

use std::time::{Duration, Instant};

use maekon_core::models::gui::price_cell::Area;
use maekon_core::ports::cell_outline::{CellOutline, OutlineError, Place, LEASE};
use maekon_vision::accessibility::WindowsCellOutline;
use private_desktop::{frame, on_a_private_desktop, outlined, windows, Outcome};
use windows::core::w;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetActiveWindow, GetFocus, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, IsWindow, SetWindowPos, ShowWindow, WindowFromPoint,
    HWND_BOTTOM, HWND_NOTOPMOST, HWND_TOP, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SW_HIDE, SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE, WS_POPUP, WS_VISIBLE,
};

/// Stands for the application the cell belongs to. An edit window answers when Windows
/// asks what is at a point; a plain one would not.
struct Stand(HWND);

impl Stand {
    fn open() -> Outcome<Self> {
        // SAFETY: the strings are static and every handle is optional.
        let window = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("EDIT"),
                w!("stand"),
                WS_POPUP | WS_VISIBLE,
                100,
                100,
                400,
                300,
                None,
                None,
                None,
                None,
            )?
        };
        Ok(Self(window))
    }

    /// A cell of 120 x 30 pixels in this window.
    fn cell(&self, left: i32, top: i32) -> Place {
        Place {
            window: self.0 .0 as u64,
            area: Area {
                left,
                top,
                right: left + 120,
                bottom: top + 30,
            },
            dpi: 96,
        }
    }
}

impl Drop for Stand {
    fn drop(&mut self) {
        // SAFETY: the thread of the test made the window.
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

/// The cell at `left`, `top` with the frame around it.
fn around(left: i32, top: i32) -> Option<RECT> {
    Some(RECT {
        left: left - 4,
        top: top - 4,
        right: left + 124,
        bottom: top + 34,
    })
}

/// `these` in the order they lie on each other, the topmost first. Windows adds an input
/// indicator of its own to every desktop, which does not matter here.
fn order(these: &[HWND]) -> Vec<HWND> {
    let all = windows().into_iter().map(|(window, _)| window);
    all.filter(|window| these.contains(window)).collect()
}

#[test]
fn lies_around_the_cell_directly_above_its_window() {
    on_a_private_desktop(
        "lies_around_the_cell_directly_above_its_window",
        async || {
            let (outline, stand) = (WindowsCellOutline::new()?, Stand::open()?);
            outline.show(stand.cell(200, 150))?;
            assert_eq!(outlined(), around(200, 150));
            let frame = frame().ok_or("no frame")?;
            assert_eq!(order(&[frame, stand.0]), [frame, stand.0]);

            // Whatever covers the window covers the outline, also after the next look.
            let cover = Stand::open()?;
            outline.show(stand.cell(200, 150))?;
            let all = [cover.0, frame, stand.0];
            assert_eq!(order(&all), [cover.0, frame, stand.0]);

            // The outline follows a window that is put on top, for good or not, and one that
            // goes below all others.
            let (first, last) = ([frame, stand.0, cover.0], [cover.0, frame, stand.0]);
            for (place, expected) in [
                (HWND_TOPMOST, first),
                (HWND_NOTOPMOST, first),
                (HWND_BOTTOM, last),
                (HWND_TOP, first),
            ] {
                let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
                // SAFETY: plain call with a window of this test.
                unsafe { SetWindowPos(stand.0, Some(place), 0, 0, 0, 0, flags)? };
                outline.show(stand.cell(200, 150))?;
                assert_eq!(order(&all), expected, "{place:?}");
            }

            outline.show(stand.cell(300, 250))?;
            assert_eq!(outlined(), around(300, 250));
            outline.hide()?;
            assert_eq!(outlined(), None);
            Ok(())
        },
    )
    .unwrap();
}

#[test]
fn takes_no_click_and_no_focus() {
    on_a_private_desktop("takes_no_click_and_no_focus", async || {
        let (outline, stand) = (WindowsCellOutline::new()?, Stand::open()?);
        // SAFETY: plain calls with a window of this thread.
        unsafe { SetFocus(Some(stand.0))? };
        outline.show(stand.cell(200, 150))?;
        assert_eq!(outlined(), around(200, 150));
        // The middle of each side of the frame, its corners, and the cell.
        for x in [197, 260, 322] {
            for y in [147, 165, 182] {
                // SAFETY: plain query.
                let hit = unsafe { WindowFromPoint(POINT { x, y }) };
                assert_eq!(hit, stand.0, "{x}, {y}");
            }
        }
        // SAFETY: plain queries.
        assert_eq!(
            unsafe { (GetFocus(), GetActiveWindow()) },
            (stand.0, stand.0)
        );
        Ok(())
    })
    .unwrap();
}

#[test]
fn ends_by_itself_when_nobody_confirms_it() {
    on_a_private_desktop("ends_by_itself_when_nobody_confirms_it", async || {
        let (outline, stand) = (WindowsCellOutline::new()?, Stand::open()?);
        let start = Instant::now();
        while start.elapsed() < LEASE * 2 {
            outline.show(stand.cell(200, 150))?;
            std::thread::sleep(LEASE / 4);
            assert_eq!(outlined(), around(200, 150), "{:?}", start.elapsed());
        }
        std::thread::sleep(LEASE + Duration::from_millis(200));
        assert_eq!(outlined(), None);
        // The next look brings it back.
        outline.show(stand.cell(200, 150))?;
        assert_eq!(outlined(), around(200, 150));
        Ok(())
    })
    .unwrap();
}

#[test]
fn a_cell_that_cannot_be_outlined_has_no_outline() {
    on_a_private_desktop(
        "a_cell_that_cannot_be_outlined_has_no_outline",
        async || {
            let (outline, stand) = (WindowsCellOutline::new()?, Stand::open()?);
            let cell = stand.cell(200, 150);
            let flat = Place {
                area: Area {
                    bottom: 150,
                    ..cell.area
                },
                ..cell
            };
            outline.show(cell)?;
            assert_eq!(outline.show(flat), Err(OutlineError::Unavailable));
            assert_eq!(outlined(), None);
            for state in [SW_HIDE, SW_SHOWMINNOACTIVE] {
                // SAFETY: plain calls with a window of this test.
                let _ = unsafe { ShowWindow(stand.0, SW_SHOWNOACTIVATE) };
                outline.show(cell)?;
                let _ = unsafe { ShowWindow(stand.0, state) };
                assert_eq!(outline.show(cell), Err(OutlineError::Unavailable));
                assert_eq!(outlined(), None);
            }
            drop(stand);
            assert_eq!(outline.show(cell), Err(OutlineError::Unavailable));
            Ok(())
        },
    )
    .unwrap();
}

#[test]
fn leaves_with_its_owner() {
    on_a_private_desktop("leaves_with_its_owner", async || {
        let (outline, stand) = (WindowsCellOutline::new()?, Stand::open()?);
        outline.show(stand.cell(200, 150))?;
        let frame = frame().ok_or("no frame")?;
        drop(outline);
        let start = Instant::now();
        // SAFETY: plain query.
        while unsafe { IsWindow(Some(frame)) }.as_bool() {
            assert!(start.elapsed() < Duration::from_secs(5), "still there");
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    })
    .unwrap();
}
