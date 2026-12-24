//! Runs a test on a desktop of its own, so that its windows never reach the screen.

use std::error::Error;
use std::future::Future;
use std::os::windows::io::AsRawHandle;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use windows::core::{BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GENERIC_ALL, HANDLE, HWND, LPARAM, RECT, WAIT_OBJECT_0,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, CreateDesktopW, DESKTOP_CONTROL_FLAGS,
};
use windows::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, ResumeThread, WaitForSingleObject, CREATE_SUSPENDED,
    CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowRect, GetWindowTextW, IsWindowVisible,
};

pub type Outcome<T> = Result<T, Box<dyn Error>>;

/// Set only in the second process: a folder that the first one removes afterwards.
pub const SCRATCH: &str = "MAEKON_TEST_SCRATCH";

/// The windows of this desktop and their titles, the topmost first.
pub fn windows() -> Vec<(HWND, String)> {
    unsafe extern "system" fn each(window: HWND, found: LPARAM) -> BOOL {
        // SAFETY: `found` is the vector below, alive and not shared during the call.
        let found = unsafe { &mut *(found.0 as *mut Vec<(HWND, String)>) };
        let mut title = [0; 64];
        // SAFETY: the buffer is valid for its whole length.
        let length = unsafe { GetWindowTextW(window, &mut title) } as usize;
        found.push((window, String::from_utf16_lossy(&title[..length])));
        true.into()
    }
    let mut found = Vec::new();
    // SAFETY: `each` uses the pointer only until EnumWindows returns.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&raw mut found as isize)) };
    found
}

/// The window of the outline, shown or not: the only top-level one of its class here.
pub fn frame() -> Option<HWND> {
    windows()
        .into_iter()
        .map(|(window, _)| window)
        .find(|window| {
            let mut class = [0; 16];
            // SAFETY: the buffer is valid for its whole length.
            let length = unsafe { GetClassNameW(*window, &mut class) } as usize;
            String::from_utf16_lossy(&class[..length]) == "Static"
        })
}

/// Where the outline can be seen now, including its own width.
pub fn outlined() -> Option<RECT> {
    let (frame, mut area) = (frame()?, RECT::default());
    // SAFETY: plain queries, and `area` is valid for the second one.
    let known = unsafe {
        IsWindowVisible(frame)
            .ok()
            .and(GetWindowRect(frame, &mut area))
    };
    known.is_ok().then_some(area)
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// Runs `body` in a second process whose desktop is private: windows belong to the desktop
/// of their process, and a thread cannot change that. The job ends that process and
/// whatever it started, however the test ends.
pub fn on_a_private_desktop<F: Future<Output = Outcome<()>>>(
    test: &str,
    body: impl FnOnce() -> F,
) -> Outcome<()> {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    if std::env::var_os(SCRATCH).is_some() {
        // SAFETY: first COM call of this thread; it stays initialized until the process ends.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()?;
        return runtime.block_on(body());
    }
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    let (exe, scratch) = (std::env::current_exe()?, tempfile::tempdir()?);
    let mut command = wide(&format!(
        "\"{}\" --include-ignored --exact {test} --nocapture",
        exe.display()
    ));
    let mut name = wide(&format!("maekon-test-{}", std::process::id()));
    let inner = (SCRATCH.to_owned(), scratch.path().display().to_string());
    let variables = std::env::vars().chain([inner]);
    let mut environment: Vec<u16> = variables
        .flat_map(|(name, value)| wide(&format!("{name}={value}")))
        .collect();
    environment.push(0);
    // SAFETY: every pointer refers to a buffer or structure that outlives the call it is
    // passed to, and every handle is closed once, after its last use.
    let (ended, code) = unsafe {
        let desktop = CreateDesktopW(
            PCWSTR(name.as_ptr()),
            PCWSTR::null(),
            None,
            DESKTOP_CONTROL_FLAGS(0),
            GENERIC_ALL.0,
            None,
        )?;
        let job = CreateJobObjectW(None, PCWSTR::null())?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )?;
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(name.as_mut_ptr()),
            dwFlags: STARTF_USESTDHANDLES,
            hStdOutput: HANDLE(std::io::stdout().as_raw_handle()),
            hStdError: HANDLE(std::io::stderr().as_raw_handle()),
            ..Default::default()
        };
        let mut process = PROCESS_INFORMATION::default();
        CreateProcessW(
            PCWSTR::null(),
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            true,
            CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT,
            Some(environment.as_ptr().cast()),
            PCWSTR::null(),
            &raw const startup,
            &raw mut process,
        )?;
        let in_job = AssignProcessToJobObject(job, process.hProcess);
        ResumeThread(process.hThread);
        let ended = WaitForSingleObject(process.hProcess, 15 * 60 * 1_000);
        let mut code = u32::MAX;
        let exit = GetExitCodeProcess(process.hProcess, &raw mut code);
        CloseHandle(process.hThread)?;
        CloseHandle(process.hProcess)?;
        CloseHandle(job)?;
        CloseDesktop(desktop)?;
        in_job.and(exit)?;
        (ended, code)
    };
    // The files of an ended process are released a moment later.
    for _ in 0..50 {
        if std::fs::remove_dir_all(scratch.path()).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!((ended, code), (WAIT_OBJECT_0, 0), "see the output above");
    Ok(())
}
