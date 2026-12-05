//! Win32 Job Object backend for [`super::ManagedChild`] (ADR-036, #14116).
//!
//! Compiled only on Windows (`#[cfg(windows)]` in `process_tree/mod.rs`) and
//! exercised natively by `crates/maekon-network/tests/acp_transport_integration.rs`
//! on Windows hosts.

use std::io;

use tokio::process::{Child, Command};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

/// Owns an anonymous Win32 Job Object handle configured with
/// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
pub(super) struct WindowsJobObject(HANDLE);

// SAFETY: A Win32 Job Object HANDLE is a process-wide kernel object handle;
// moving or sharing ownership across Tokio worker threads is safe because it
// is closed at most once on Drop or `terminate_and_close`.
unsafe impl Send for WindowsJobObject {}

// SAFETY: See `Send` impl above; mutation is gated behind `&mut self` or owned
// consumption in `terminate_and_close`.
unsafe impl Sync for WindowsJobObject {}

/// Spawn `command` with `CREATE_NO_WINDOW` and bind it to a fresh kill-on-close
/// Job Object. If assignment fails, kills the direct child before returning so
/// no untracked subprocess escapes.
pub(super) fn spawn_in_job(mut command: Command) -> io::Result<(Child, WindowsJobObject)> {
    let job = WindowsJobObject::new_kill_on_close()?;
    command.creation_flags(CREATE_NO_WINDOW);
    let mut child = command.spawn()?;
    let Some(raw_handle) = child.raw_handle() else {
        let _ = child.start_kill();
        return Err(io::Error::other(
            "spawned Windows child has no OS handle for Job Object assignment",
        ));
    };
    if let Err(err) = job.assign_process(raw_handle) {
        let _ = child.start_kill();
        return Err(err);
    }
    Ok((child, job))
}

impl WindowsJobObject {
    fn new_kill_on_close() -> io::Result<Self> {
        use std::mem::{size_of, zeroed};
        use std::ptr::null;

        // SAFETY: Passing null security attributes and null name creates an
        // unnamed Job Object owned by this process.
        let handle = unsafe { CreateJobObjectW(null(), null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = Self(handle);

        // SAFETY: POD Win32 struct zero-initialization before setting flags.
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

        // SAFETY: `job.0` is a valid Job Object handle and `info` is valid for
        // `size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>()` bytes.
        let ok = unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }

        Ok(job)
    }

    fn assign_process(&self, raw_process_handle: *mut std::ffi::c_void) -> io::Result<()> {
        // SAFETY: `self.0` is an open Job Object handle and `raw_process_handle`
        // is a valid process handle owned by the live `tokio::process::Child`.
        let ok = unsafe { AssignProcessToJobObject(self.0, raw_process_handle) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) fn terminate_and_close(self) {
        // SAFETY: Terminates all processes still in the job with exit code 1
        // before `Drop` closes the Job Object handle.
        unsafe {
            TerminateJobObject(self.0, 1);
        }
        drop(self);
    }
}

impl Drop for WindowsJobObject {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is closed exactly once when dropped.
            unsafe {
                CloseHandle(self.0);
            }
            self.0 = std::ptr::null_mut();
        }
    }
}
