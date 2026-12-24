use super::*;

fn supplied<T: Default + Clone>(bytes: u32, result: u32) -> WinResult<Vec<T>> {
    metadata(bytes, |offered, _, used| {
        assert_eq!(offered, bytes);
        // SAFETY: metadata provides a writable count for this call only.
        unsafe { *used = result };
        Ok(())
    })
}

#[test]
fn dirty_and_move_buffers_require_whole_records_within_the_offer() {
    use windows::Win32::Graphics::Dxgi::DXGI_ERROR_ACCESS_LOST;

    let dirty = std::mem::size_of::<RECT>() as u32;
    let moved = std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>() as u32;
    let total = dirty + moved;
    assert_eq!(supplied::<RECT>(total, dirty).unwrap().len(), 1);
    assert_eq!(
        supplied::<DXGI_OUTDUPL_MOVE_RECT>(total, moved)
            .unwrap()
            .len(),
        1
    );
    assert!(supplied::<RECT>(total, 0).unwrap().is_empty());
    assert_eq!(
        supplied::<RECT>(total, dirty - 1).unwrap_err().code(),
        E_FAIL
    );
    assert_eq!(
        supplied::<DXGI_OUTDUPL_MOVE_RECT>(total, moved * 2)
            .unwrap_err()
            .code(),
        E_FAIL
    );
    assert_eq!(
        metadata::<RECT>(total, |_, _, _| Err(DXGI_ERROR_ACCESS_LOST.into()))
            .unwrap_err()
            .code(),
        DXGI_ERROR_ACCESS_LOST
    );
    assert_eq!(
        metadata::<RECT>(u32::MAX, |_, _, _| panic!("oversized buffer reached API"))
            .unwrap_err()
            .code(),
        E_FAIL
    );
}

#[test]
fn frame_metadata_skips_zero_budget_and_enforces_combined_byte_limit() {
    let moved = std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>() as u32;
    let dirty = std::mem::size_of::<RECT>() as u32;
    assert_eq!(moved, 24);
    assert_eq!(dirty, 16);
    let total = moved + dirty;

    let mut move_calls = 0usize;
    let mut dirty_calls = 0usize;
    let (moves, rects) = frame_metadata(
        0,
        |_, _, _| {
            move_calls += 1;
            Ok(())
        },
        |_, _, _| {
            dirty_calls += 1;
            Ok(())
        },
    )
    .expect("zero byte budget succeeds without calling readers");
    assert_eq!(move_calls, 0);
    assert_eq!(dirty_calls, 0);
    assert!(moves.is_empty());
    assert!(rects.is_empty());

    let (moves, rects) = frame_metadata(
        total,
        |offered, _, used| {
            assert_eq!(offered, total);
            // SAFETY: metadata provides a writable count for this call only.
            unsafe { *used = moved };
            Ok(())
        },
        |offered, _, used| {
            assert_eq!(offered, total);
            // SAFETY: metadata provides a writable count for this call only.
            unsafe { *used = dirty };
            Ok(())
        },
    )
    .expect("combined 24B moves + 16B dirty fits inside 40B budget");
    assert_eq!((moves.len(), rects.len()), (1, 1));

    // Each individual call fits in 40B (24B <= 40B and 32B <= 40B),
    // but their combined 56B exceeds the 40B frame budget.
    let error = frame_metadata(
        total,
        |offered, _, used| {
            assert_eq!(offered, total);
            // SAFETY: metadata provides a writable count for this call only.
            unsafe { *used = moved };
            Ok(())
        },
        |offered, _, used| {
            assert_eq!(offered, total);
            // SAFETY: metadata provides a writable count for this call only.
            unsafe { *used = dirty * 2 };
            Ok(())
        },
    )
    .expect_err("combined 56B exceeds 40B frame budget");
    assert_eq!(error.code(), E_FAIL);
}

// A hidden window owned by this test thread. No desktop duplication, global
// listener, foreground activation, screenshot or input is involved.
struct Hidden(HWND);

impl Drop for Hidden {
    fn drop(&mut self) {
        // SAFETY: this test thread created and still owns the window.
        let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(self.0) };
    }
}

fn poll_layout(timeout: Duration) -> bool {
    let start = Instant::now();
    loop {
        pump_window_events();
        if LAYOUT_CHANGED.replace(false) {
            return true;
        }
        if start.elapsed() >= timeout {
            return false;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn hidden_window_reports_layout_only_while_its_scoped_hook_is_active() -> WinResult<()> {
    use windows::core::w;
    use windows::Win32::UI::Accessibility::NotifyWinEvent;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, GetWindowThreadProcessId, CHILDID_SELF, EVENT_OBJECT_LOCATIONCHANGE,
        OBJID_CLIENT, OBJID_WINDOW, WS_CHILD, WS_POPUP,
    };
    // SAFETY: the predefined static class and empty title are valid. The
    // window is never shown and is destroyed by Hidden on the same thread.
    let window = Hidden(unsafe {
        CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!(""),
            WS_POPUP,
            0,
            0,
            12,
            10,
            None,
            None,
            None,
            None,
        )?
    });
    // SAFETY: `window.0` is a live hidden window on this thread. Declaring
    // `child` after `window` ensures `child` is destroyed before `window` on
    // scope exit.
    let child = Hidden(unsafe {
        CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!(""),
            WS_CHILD,
            0,
            0,
            6,
            4,
            Some(window.0),
            None,
            None,
            None,
        )?
    });
    let mut process = 0;
    // SAFETY: the handle is live and process points to a writable local.
    let thread = unsafe { GetWindowThreadProcessId(window.0, Some(&mut process)) };
    assert_eq!(process, std::process::id());
    assert_ne!(thread, 0);
    let mut child_process = 0;
    // SAFETY: the child handle is live and child_process points to a writable local.
    let child_thread = unsafe { GetWindowThreadProcessId(child.0, Some(&mut child_process)) };
    assert_eq!(child_process, process);
    assert_eq!(child_thread, thread);
    // SAFETY: `child.0` is a live child of `window.0`.
    let child_root = unsafe { GetAncestor(child.0, GA_ROOT) };
    assert_eq!(child_root, window.0);
    assert_ne!(child.0, window.0);

    // Drain any residual messages on this test thread before installing hooks.
    pump_window_events();
    LAYOUT_CHANGED.set(false);
    let hooks = WindowEventHooks::install_for(process, thread).expect("test thread hooks");
    let signal = |hwnd, object| {
        // SAFETY: send a synthetic accessibility notification for our own window.
        unsafe {
            NotifyWinEvent(
                EVENT_OBJECT_LOCATIONCHANGE,
                hwnd,
                object,
                CHILDID_SELF as i32,
            )
        };
    };
    signal(child.0, OBJID_WINDOW.0);
    assert!(
        !poll_layout(Duration::from_millis(40)),
        "child window event must be filtered out by the top-level ancestor check"
    );
    signal(window.0, OBJID_CLIENT.0);
    assert!(
        !poll_layout(Duration::from_millis(40)),
        "client-object event must not trigger a window layout change"
    );
    signal(window.0, OBJID_WINDOW.0);
    assert!(
        poll_layout(Duration::from_secs(2)),
        "top-level window location change must be delivered while hook is active"
    );
    drop(hooks);
    signal(window.0, OBJID_WINDOW.0);
    assert!(
        !poll_layout(Duration::from_millis(40)),
        "window event after dropping hooks must not be delivered"
    );
    Ok(())
}
