//! Cross-platform child process-tree lifecycle guard (ADR-036, #14116).
//!
//! Long-lived CLI servers (such as `agy acp --stdio` or `codex app-server`)
//! may spawn helper or MCP grandchild processes. Killing only the direct child
//! leaves those grandchildren orphaned.
//!
//! - On Unix, [`ManagedChild::spawn`] places the child in its own process group
//!   (`setpgid(0, 0)`) and sends `SIGKILL` to `-pgid` on drop.
//! - On Windows, [`ManagedChild::spawn`] delegates to [`windows::spawn_in_job`],
//!   binding the spawned child to an anonymous Win32 Job Object configured with
//!   `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, and calls `TerminateJobObject` +
//!   `CloseHandle` on drop so even abrupt parent termination reaps the tree.

use std::io;

use tokio::process::{Child, ChildStdin, ChildStdout, Command};

#[cfg(windows)]
mod windows;

/// Owns a spawned subprocess together with an OS-level process-tree handle so
/// that dropping it terminates both the direct child and any descendants.
pub struct ManagedChild {
    child: Child,
    #[cfg(windows)]
    job: Option<windows::WindowsJobObject>,
}

impl ManagedChild {
    /// Spawn `command` bound to a dedicated process group (Unix) or Job Object
    /// (Windows) with `kill_on_drop(true)`.
    ///
    /// # Errors
    /// Returns an [`io::Error`] if spawning fails or (on Windows) if creating
    /// or binding the Job Object fails; on binding failure the child is killed
    /// before returning so no untracked process escapes.
    pub fn spawn(mut command: Command) -> io::Result<Self> {
        command.kill_on_drop(true);

        #[cfg(unix)]
        {
            command.process_group(0);
            let child = command.spawn()?;
            Ok(Self { child })
        }

        #[cfg(windows)]
        {
            let (child, job) = windows::spawn_in_job(command)?;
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

    /// The OS process identifier of the direct child, if still active.
    #[must_use]
    pub fn id(&self) -> Option<u32> {
        self.child.id()
    }

    /// Take the child's piped stdin handle.
    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.child.stdin.take()
    }

    /// Take the child's piped stdout handle.
    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.child.stdout.take()
    }

    /// Best-effort termination of the entire child process tree.
    pub fn terminate_tree(&mut self) {
        #[cfg(unix)]
        {
            if let Some(pid) = self.child.id() {
                // SAFETY: sending SIGKILL to a negative pid signals the child's
                // dedicated process group (pgid == leader pid) with no memory
                // effects; ESRCH on an already-exited group is harmless.
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGKILL);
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

impl Drop for ManagedChild {
    fn drop(&mut self) {
        self.terminate_tree();
    }
}
