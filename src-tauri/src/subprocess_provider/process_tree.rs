//! Descendant process-tree containment for one-shot AI CLI subprocesses
//! (`MK-SYSOPT-01.2`, #14406).
//!
//! External CLIs (`codex`, `claude`, `gemini`) may spawn grandchild helper
//! processes. Killing only the direct child PID can leave grandchildren alive
//! as orphans after timeout or cancellation.
//!
//! - On Unix (`#[cfg(unix)]`), [`spawn_contained_command`] places the child in
//!   its own process group (`process_group(0)`) so `pgid == leader_pid`, and
//!   [`ContainedChild::terminate_tree`] sends `SIGKILL` to `-pgid` before
//!   falling back to `start_kill()`.
//! - On Windows (`#[cfg(windows)]`), [`spawn_contained_command`] binds the
//!   spawned child to an anonymous Job Object configured with
//!   `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` and terminates the entire job before
//!   closing the handle.

use std::io;

use tokio::process::{Child, Command};

#[cfg(unix)]
const UNIX_SIGKILL: i32 = 9;

#[cfg(unix)]
unsafe extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

/// Converts a positive child PID into the negative process-group target
/// argument (`-pgid`) expected by POSIX `kill(2)`. Returns `None` for invalid
/// or out-of-range PIDs (`0` or `> i32::MAX`) so we never signal our own group.
#[cfg(any(unix, test))]
#[must_use]
pub(crate) fn unix_negative_pgid(pid: u32) -> Option<i32> {
    let signed = i32::try_from(pid).ok()?;
    if signed <= 0 {
        return None;
    }
    signed.checked_neg()
}

/// Owns a spawned [`tokio::process::Child`] together with OS-level process-tree
/// containment metadata so timeout, cancellation, or drop reaps both the direct
/// child and any descendant helper processes.
pub(crate) struct ContainedChild {
    child: Child,
    #[cfg(unix)]
    own_process_group: bool,
    #[cfg(windows)]
    job: Option<windows_job::WindowsJobObject>,
}

impl ContainedChild {
    /// Spawns `command` inside an isolated process group (Unix) or kill-on-close
    /// Job Object (Windows) with `kill_on_drop(true)`.
    pub(crate) fn spawn(mut command: Command) -> io::Result<Self> {
        command.kill_on_drop(true);

        #[cfg(unix)]
        {
            command.process_group(0);
            let child = command.spawn()?;
            Ok(Self {
                child,
                own_process_group: true,
            })
        }

        #[cfg(windows)]
        {
            let (child, job) = windows_job::spawn_in_job(command)?;
            Ok(Self {
                child,
                job: Some(job),
            })
        }

        #[cfg(not(any(unix, windows)))]
        {
            let child = command.spawn()?;
            Ok(Self { child })
        }
    }

    /// Wraps an already-spawned [`Child`] without assuming it owns a dedicated
    /// process group or Job Object (backwards-compatible shim for callers that
    /// pass a bare `Child` to `write_prompt_and_collect_output`).
    pub(crate) fn from_existing(child: Child) -> Self {
        Self {
            child,
            #[cfg(unix)]
            own_process_group: false,
            #[cfg(windows)]
            job: None,
        }
    }

    /// Mutable access to the underlying `tokio::process::Child`.
    pub(crate) fn child_mut(&mut self) -> &mut Child {
        &mut self.child
    }

    /// OS PID of the direct child while still active.
    #[cfg(all(test, target_os = "linux"))]
    #[must_use]
    pub(crate) fn id(&self) -> Option<u32> {
        self.child.id()
    }

    /// Best-effort termination of the entire child process tree.
    pub(crate) fn terminate_tree(&mut self) {
        #[cfg(unix)]
        {
            if self.own_process_group {
                if let Some(neg_pgid) = self.child.id().and_then(unix_negative_pgid) {
                    // SAFETY: `neg_pgid` is strictly negative (`-leader_pid`),
                    // targeting only the child's dedicated process group; ESRCH
                    // on an already-exited group is harmless.
                    unsafe {
                        let _ = kill(neg_pgid, UNIX_SIGKILL);
                    }
                }
            }
            let _ = self.child.start_kill();
        }

        #[cfg(windows)]
        {
            if let Some(job) = self.job.take() {
                job.terminate_and_close();
            }
            let _ = self.child.start_kill();
        }

        #[cfg(not(any(unix, windows)))]
        {
            let _ = self.child.start_kill();
        }
    }
}

impl Drop for ContainedChild {
    fn drop(&mut self) {
        self.terminate_tree();
    }
}

/// Convenience helper used by subprocess providers to spawn a contained CLI child.
pub(crate) fn spawn_contained_command(command: Command) -> io::Result<ContainedChild> {
    ContainedChild::spawn(command)
}

#[cfg(windows)]
mod windows_job {
    use std::io;

    use tokio::process::{Child, Command};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    pub(super) struct WindowsJobObject(HANDLE);

    // SAFETY: A Win32 Job Object HANDLE is a process-wide kernel object handle
    // closed at most once on `terminate_and_close` or `Drop`.
    unsafe impl Send for WindowsJobObject {}

    // SAFETY: Mutation requires `&mut self` or owned consumption.
    unsafe impl Sync for WindowsJobObject {}

    #[mutants::skip]
    #[allow(dead_code)]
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
        #[mutants::skip]
        #[allow(dead_code)]
        fn new_kill_on_close() -> io::Result<Self> {
            use std::mem::{size_of, zeroed};
            use std::ptr::null;

            // SAFETY: Null security attributes and null name create an unnamed Job Object.
            let handle = unsafe { CreateJobObjectW(null(), null()) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            let job = Self(handle);

            // SAFETY: POD Win32 struct zero-initialization before setting flags.
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

            // SAFETY: `job.0` is an open Job Object handle and `info` is valid.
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

        #[mutants::skip]
        #[allow(dead_code)]
        fn assign_process(&self, raw_process_handle: *mut std::ffi::c_void) -> io::Result<()> {
            // SAFETY: `self.0` is an open Job Object handle and `raw_process_handle`
            // belongs to the live `tokio::process::Child`.
            let ok = unsafe { AssignProcessToJobObject(self.0, raw_process_handle) };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        #[mutants::skip]
        #[allow(dead_code)]
        pub(super) fn terminate_and_close(self) {
            // SAFETY: Terminates all processes in the job before Drop closes the handle.
            unsafe {
                TerminateJobObject(self.0, 1);
            }
            drop(self);
        }
    }

    impl Drop for WindowsJobObject {
        #[mutants::skip]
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_negative_pgid_validates_bounds() {
        assert_eq!(unix_negative_pgid(0), None);
        assert_eq!(unix_negative_pgid(1), Some(-1));
        assert_eq!(unix_negative_pgid(4242), Some(-4242));
        assert_eq!(unix_negative_pgid(i32::MAX as u32), Some(-i32::MAX));
        assert_eq!(unix_negative_pgid((i32::MAX as u32) + 1), None);
        assert_eq!(unix_negative_pgid(u32::MAX), None);
    }
}
