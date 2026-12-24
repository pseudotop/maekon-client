//! What repeated screen readings leave in memory, measured on the Mac that runs
//! the test (#12196).
//!
//! In a test binary of its own, so that no other test allocates meanwhile.
#![cfg(target_os = "macos")]

use std::ffi::{c_int, c_void};
use std::io::{stderr, Cursor, Write};
use std::ops::Range;

use image::{imageops, ImageFormat, ImageResult, Rgb, RgbImage};
use maekon_core::resource_budget::MACOS_TEXT_RECOGNITION_BYTES;
use maekon_vision::native_ocr::create_native_ocr;

const MIB: u64 = 1024 * 1024;

/// `struct rusage_info_v0` in `<sys/resource.h>`.
#[repr(C)]
#[derive(Default)]
struct RusageInfoV0 {
    uuid: [u8; 16],
    user_time: u64,
    system_time: u64,
    pkg_idle_wkups: u64,
    interrupt_wkups: u64,
    pageins: u64,
    wired_size: u64,
    resident_size: u64,
    phys_footprint: u64,
    proc_start_abstime: u64,
    proc_exit_abstime: u64,
}

/// `RUSAGE_INFO_V0`, which fills a [`RusageInfoV0`].
const RUSAGE_INFO_V0: c_int = 0;

extern "C" {
    fn proc_pid_rusage(pid: c_int, flavor: c_int, buffer: *mut c_void) -> c_int;
}

/// How much memory this process has now. `phys_footprint` is the number in
/// Activity Monitor, and `resident_size` is the RSS that the app budgets.
fn memory_in_use() -> RusageInfoV0 {
    let mut usage = RusageInfoV0::default();
    // SAFETY: `usage` is writable and has the layout that flavor 0 fills; the
    // call keeps no pointer to it.
    let status = unsafe {
        proc_pid_rusage(
            std::process::id() as c_int,
            RUSAGE_INFO_V0,
            std::ptr::from_mut(&mut usage).cast::<c_void>(),
        )
    };
    assert_eq!(status, 0, "macOS does not report this process's memory");
    usage
}

/// A screen-sized picture with a few blocks of text on it.
fn screen_with_text() -> ImageResult<Vec<u8>> {
    let text =
        image::load_from_memory(include_bytes!("fixtures/korean_screen_text.png"))?.to_rgb8();
    let mut screen = RgbImage::from_pixel(2560, 1440, Rgb([255, 255, 255]));
    for row in 0..6 {
        imageops::replace(&mut screen, &text, 100, 60 + row * 220);
    }
    let mut png = Cursor::new(Vec::new());
    screen.write_to(&mut png, ImageFormat::Png)?;
    Ok(png.into_inner())
}

/// The app reads the screen every few seconds for as long as it runs. A reading
/// must not leave its working memory behind, and what stays loaded must fit the
/// room that the app's memory budget keeps for it.
#[tokio::test]
async fn repeated_readings_stay_within_the_memory_budget() {
    let screen = screen_with_text().expect("a picture of a screen");
    let ocr = create_native_ocr().expect("macOS has a text reader");
    let (mut footprints, mut highest_rss) = (Vec::new(), 0);
    for reading in 1..=50 {
        let found = ocr
            .extract_elements(&screen, "png")
            .await
            .expect("Vision reads the screen");
        assert!(!found.is_empty(), "reading {reading} found no text");
        let usage = memory_in_use();
        footprints.push(usage.phys_footprint / MIB);
        highest_rss = usage.resident_size.max(highest_rss);
    }

    // The first ten load the models and fill the caches. After that the lowest
    // of ten counts, because one reading can hold what macOS is about to free.
    let lowest = |readings: Range<usize>| *footprints[readings].iter().min().expect("readings");
    let (early, late) = (lowest(10..20), lowest(40..50));
    let measured = format!(
        "footprint {early} MiB in readings 11-20 and {late} MiB in 41-50, highest RSS {} MiB",
        highest_rss / MIB
    );
    // Not `eprintln!`, which the test harness hides when the test passes.
    writeln!(stderr(), "{measured}").expect("the log takes the numbers");
    // 30 readings apart, so 2 MiB left behind by each of them fail here.
    assert!(late < early + 60, "readings pile up: {measured}");
    assert!(
        highest_rss <= MACOS_TEXT_RECOGNITION_BYTES,
        "text recognition does not fit the budget: {measured}"
    );
}
