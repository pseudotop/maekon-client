//! Background worker thread kernel QoS isolation (`MK-SYSOPT-01.2`, #14406).
//!
//! Applies thread-scoped `IOPOL_UTILITY` disk I/O priority on macOS for
//! dedicated background analysis worker threads (e.g. clustering / heavy
//! `spawn_blocking` jobs), while explicitly refusing to modify the Tauri
//! main/UI thread.

/// Darwin `setiopolicy_np` I/O type for disk I/O (`IOPOL_TYPE_DISK`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const MACOS_IOPOL_TYPE_DISK: i32 = 0;

/// Darwin `setiopolicy_np` scope targeting ONLY the calling thread (`IOPOL_SCOPE_THREAD`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const MACOS_IOPOL_SCOPE_THREAD: i32 = 1;

/// Darwin `setiopolicy_np` utility policy for background work (`IOPOL_UTILITY`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const MACOS_IOPOL_UTILITY: i32 = 4;

/// Outcome of attempting to apply thread-scoped background disk I/O QoS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) enum WorkerQosOutcome {
    /// Kernel accepted `IOPOL_UTILITY` for this background worker thread.
    Applied,
    /// Guard blocked application because the caller is on the main/UI thread.
    SkippedMainThread,
    /// Current target OS does not expose Darwin `setiopolicy_np`.
    #[cfg(not(target_os = "macos"))]
    UnsupportedPlatform,
    /// Syscall returned a non-zero error code.
    Failed(i32),
}

/// Pure, `cfg`-free policy wrapper around `setiopolicy_np` so main-thread
/// protection and exact Darwin ABI constants are unit- and mutation-tested on
/// every platform.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn apply_background_disk_qos_with<F>(
    is_main_thread: bool,
    apply_fn: F,
) -> WorkerQosOutcome
where
    F: FnOnce(i32, i32, i32) -> i32,
{
    if is_main_thread {
        return WorkerQosOutcome::SkippedMainThread;
    }
    let rc = apply_fn(
        MACOS_IOPOL_TYPE_DISK,
        MACOS_IOPOL_SCOPE_THREAD,
        MACOS_IOPOL_UTILITY,
    );
    if rc == 0 {
        WorkerQosOutcome::Applied
    } else {
        WorkerQosOutcome::Failed(rc)
    }
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn setiopolicy_np(iotype: i32, scope: i32, policy: i32) -> i32;
    fn pthread_main_np() -> i32;
}

/// Applies thread-scoped `IOPOL_UTILITY` disk I/O QoS on macOS background
/// worker threads. Never modifies the Tauri main/UI thread.
#[cfg(target_os = "macos")]
#[mutants::skip]
pub(crate) fn apply_background_worker_disk_qos() -> WorkerQosOutcome {
    // SAFETY: `pthread_main_np` is a thread-safe Darwin libc function returning
    // non-zero on the process main thread and 0 on worker threads.
    let is_main = unsafe { pthread_main_np() != 0 };
    apply_background_disk_qos_with(is_main, |iotype, scope, policy| {
        // SAFETY: `IOPOL_SCOPE_THREAD` limits the disk I/O QoS change strictly
        // to the calling background worker thread.
        unsafe { setiopolicy_np(iotype, scope, policy) }
    })
}

/// Non-macOS fallback: Darwin `setiopolicy_np` is unavailable.
#[cfg(not(target_os = "macos"))]
pub(crate) fn apply_background_worker_disk_qos() -> WorkerQosOutcome {
    WorkerQosOutcome::UnsupportedPlatform
}

/// Offloads a blocking background analysis closure onto Tokio's blocking worker
/// pool after applying thread-scoped utility disk I/O QoS.
pub(crate) fn spawn_utility_blocking<F, R>(work: F) -> tokio::task::JoinHandle<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        let _ = apply_background_worker_disk_qos();
        work()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn main_thread_guard_refuses_to_invoke_iopolicy_setter() {
        let mut called = false;
        let outcome = apply_background_disk_qos_with(true, |_iotype, _scope, _policy| {
            called = true;
            0
        });
        assert_eq!(outcome, WorkerQosOutcome::SkippedMainThread);
        assert!(
            !called,
            "main/UI thread must never have its I/O policy mutated"
        );
    }

    #[test]
    fn background_worker_passes_exact_darwin_iopol_utility_constants() {
        let mut observed = None;
        let outcome = apply_background_disk_qos_with(false, |iotype, scope, policy| {
            observed = Some((iotype, scope, policy));
            0
        });
        assert_eq!(outcome, WorkerQosOutcome::Applied);
        assert_eq!(
            observed,
            Some((
                MACOS_IOPOL_TYPE_DISK,
                MACOS_IOPOL_SCOPE_THREAD,
                MACOS_IOPOL_UTILITY
            ))
        );
        assert_eq!(MACOS_IOPOL_TYPE_DISK, 0);
        assert_eq!(MACOS_IOPOL_SCOPE_THREAD, 1);
        assert_eq!(MACOS_IOPOL_UTILITY, 4);
    }

    #[test]
    fn non_zero_syscall_return_is_reported_as_failed() {
        let outcome = apply_background_disk_qos_with(false, |_iotype, _scope, _policy| -1);
        assert_eq!(outcome, WorkerQosOutcome::Failed(-1));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn non_macos_platform_reports_unsupported() {
        assert_eq!(
            apply_background_worker_disk_qos(),
            WorkerQosOutcome::UnsupportedPlatform
        );
    }

    #[tokio::test]
    async fn spawn_utility_blocking_executes_closure_on_worker_thread() {
        let caller_tid = std::thread::current().id();
        let (worker_tid, value) = spawn_utility_blocking(|| (std::thread::current().id(), 42u32))
            .await
            .expect("utility blocking task must complete");
        assert_eq!(value, 42);
        assert_ne!(
            worker_tid, caller_tid,
            "utility work must execute off the calling thread"
        );
    }
}
