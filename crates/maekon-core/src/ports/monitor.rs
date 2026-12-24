//! System and process monitoring ports — defines contracts for collecting
//! CPU/memory metrics, active window info, and user activity context.
//! Implemented by `SysInfoMonitor`, `ProcessTracker`, and `ActivityTracker`
//! in `maekon-monitor`.

use async_trait::async_trait;

pub use super::agent_fleet::AgentFleetTelemetryPort;
use crate::error::CoreError;
use crate::models::context::{ProcessInfo, UserContext, WindowInfo};
use crate::models::event::ProcessDetail;
use crate::models::system::{
    HostPressureSnapshot, PowerStatus, ProcessTreeFootprint, SystemMetrics,
};

/// Collects CPU, memory, disk, and network metrics.
///
/// # Errors
/// Returns `CoreError::Internal` (wire: `internal.generic`) on mutex lock
/// poisoning in the sysinfo state; platform API calls themselves are
/// infallible in the sysinfo crate.
#[async_trait]
pub trait SystemMonitor: Send + Sync {
    async fn collect_metrics(&self) -> Result<SystemMetrics, CoreError>;

    async fn current_power_status(&self) -> Result<PowerStatus, CoreError> {
        Ok(PowerStatus::default())
    }

    /// Collect host-level memory pressure, swap delta counters, and classified
    /// pressure regime. Default implementation returns a benign empty snapshot
    /// so mock implementations across the workspace remain backward-compatible.
    async fn collect_host_pressure(&self) -> Result<HostPressureSnapshot, CoreError> {
        Ok(Default::default())
    }
}

/// Active window detection and process enumeration.
///
/// # Errors
/// - `CoreError::PermissionDenied` (wire: `permission.permission_denied`) when
///   accessibility permission is missing (macOS) or AT-SPI2 is unavailable
///   (Linux). Platform check runs before any OS API call.
/// - `CoreError::Internal` (wire: `internal.generic`) on intra-process failure
///   (lock poisoning, tokio join error). Platform API errors (rare in practice)
///   also surface here.
#[async_trait]
pub trait ProcessMonitor: Send + Sync {
    async fn get_active_window(&self) -> Result<Option<WindowInfo>, CoreError>;

    async fn get_top_processes(&self, limit: usize) -> Result<Vec<ProcessInfo>, CoreError>;

    async fn get_detailed_processes(
        &self,
        foreground_pid: Option<u32>,
        top_n: usize,
    ) -> Result<Vec<ProcessDetail>, CoreError>;

    /// Collect bounded parent-child process-tree footprints rolled up to root
    /// application leaders. Default implementation returns an empty list so
    /// existing mock implementations remain backward-compatible.
    async fn get_process_tree_footprints(
        &self,
        _top_n: usize,
    ) -> Result<Vec<ProcessTreeFootprint>, CoreError> {
        Ok(vec![])
    }
}

/// Collects composite user activity context (active window + processes).
///
/// # Errors
/// Returns `CoreError::Internal` (wire: `internal.generic`) on intra-process
/// failure (lock poisoning). Does not surface OS permission errors
/// separately — missing permissions degrade gracefully to partial context.
#[async_trait]
pub trait ActivityMonitor: Send + Sync {
    async fn collect_context(&self) -> Result<UserContext, CoreError>;

    /// Collect only the lightweight context the monitor hot-path needs —
    /// active window, WITHOUT the (expensive) top-process enumeration (#6441
    /// F13). The 1 Hz monitor loop never reads [`UserContext::processes`], so
    /// walking the full process table every tick is wasted work. The default
    /// delegates to [`collect_context`](Self::collect_context) so
    /// non-hot-path impls need no change.
    ///
    /// Mouse activity (clicks/scroll/move/position) is NOT part of
    /// `UserContext` — a per-tick cursor-position poll used to live here but
    /// had zero consumers, so it was removed (#7652 HIGH-1). Real,
    /// continuously event-driven mouse activity is fed directly into
    /// `InputActivityCollector` by `maekon_monitor::mouse_hook`.
    async fn collect_active_context(&self) -> Result<UserContext, CoreError> {
        self.collect_context().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DefaultStubMonitor;

    #[async_trait]
    impl SystemMonitor for DefaultStubMonitor {
        async fn collect_metrics(&self) -> Result<SystemMetrics, CoreError> {
            Ok(SystemMetrics {
                timestamp: chrono::Utc::now(),
                cpu_usage: 0.0,
                memory_used: 0,
                memory_total: 0,
                disk_used: 0,
                disk_total: 0,
                network: None,
                typing_wpm: 0.0,
            })
        }
    }

    #[async_trait]
    impl ProcessMonitor for DefaultStubMonitor {
        async fn get_active_window(&self) -> Result<Option<WindowInfo>, CoreError> {
            Ok(None)
        }

        async fn get_top_processes(&self, _limit: usize) -> Result<Vec<ProcessInfo>, CoreError> {
            Ok(vec![])
        }

        async fn get_detailed_processes(
            &self,
            _foreground_pid: Option<u32>,
            _top_n: usize,
        ) -> Result<Vec<ProcessDetail>, CoreError> {
            Ok(vec![])
        }
    }

    #[tokio::test]
    async fn default_monitor_methods_return_benign_empty_values() {
        let monitor = DefaultStubMonitor;
        let pressure = monitor
            .collect_host_pressure()
            .await
            .expect("default collect_host_pressure returns Ok");
        assert_eq!(pressure, HostPressureSnapshot::default());

        let trees = monitor
            .get_process_tree_footprints(10)
            .await
            .expect("default get_process_tree_footprints returns Ok");
        assert!(
            trees.is_empty(),
            "default get_process_tree_footprints must return an empty vec"
        );
    }
}
