//! Process-global host-pressure & self-budget backpressure runtime state
//! (`MK-SYSOPT-01.2`, #14406).
//!
//! Composition-root wrapper around [`HostPressureBackpressureMachine`] (which
//! lives in `maekon-core::capture_gate::host_pressure` as `cfg`-free domain
//! logic). Mirrors `BATTERY_SAVER_ACTIVE` in `scheduler/schedule.rs` so all
//! scheduler loops, `subprocess_provider` admission gates, and the local
//! `get_resource_usage_snapshot` diagnostics command observe one coherent
//! backpressure state without threading extra locks through `AppState`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use maekon_core::capture_gate::host_pressure::{
    BackpressureCadence, BackpressureConfig, BackpressureObservation, BackpressureStateKind,
    HostPressureBackpressureMachine, SelfBudgetSignal,
};
use maekon_core::models::system::{HostPressureRegime, HostPressureSnapshot};
use parking_lot::Mutex;

/// Snapshot of scheduler host-pressure and backpressure state exposed to the
/// local `get_resource_usage_snapshot` diagnostics command (ADR-016: local only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct HostBackpressureDiagnostics {
    pub host_pressure_regime: HostPressureRegime,
    pub backpressure_state: BackpressureStateKind,
    pub recovery_hysteresis_remaining_ticks: u32,
    pub deferred_heavy_tasks: u64,
}

/// Thread-safe holder for [`HostPressureBackpressureMachine`] and deferred-task
/// counters. Constructible directly in unit tests for isolated verification.
pub(crate) struct HostBackpressureState {
    machine: Mutex<HostPressureBackpressureMachine>,
    deferred_heavy_tasks: AtomicU64,
}

impl HostBackpressureState {
    #[must_use]
    pub(crate) fn new(config: BackpressureConfig) -> Self {
        Self {
            machine: Mutex::new(HostPressureBackpressureMachine::new(config)),
            deferred_heavy_tasks: AtomicU64::new(0),
        }
    }

    pub(crate) fn observe(
        &self,
        snapshot: &HostPressureSnapshot,
        self_budget: SelfBudgetSignal,
    ) -> BackpressureObservation {
        self.machine.lock().observe(snapshot, self_budget)
    }

    #[must_use]
    pub(crate) fn current_cadence(&self) -> BackpressureCadence {
        self.machine.lock().current_cadence()
    }

    #[must_use]
    pub(crate) fn allows_heavy_work(&self) -> bool {
        self.current_cadence().allows_heavy_work()
    }

    pub(crate) fn record_deferred_heavy_task(&self) -> u64 {
        self.deferred_heavy_tasks.fetch_add(1, Ordering::Relaxed) + 1
    }

    #[must_use]
    pub(crate) fn diagnostics_snapshot(&self) -> HostBackpressureDiagnostics {
        let (host_pressure_regime, backpressure_state, recovery_hysteresis_remaining_ticks) = {
            let guard = self.machine.lock();
            (
                guard.last_regime(),
                guard.current_cadence().kind(),
                guard.recovery_ticks_remaining(),
            )
        };
        HostBackpressureDiagnostics {
            host_pressure_regime,
            backpressure_state,
            recovery_hysteresis_remaining_ticks,
            deferred_heavy_tasks: self.deferred_heavy_tasks.load(Ordering::Relaxed),
        }
    }
}

static GLOBAL_HOST_BACKPRESSURE: OnceLock<HostBackpressureState> = OnceLock::new();

pub(crate) fn global_host_backpressure() -> &'static HostBackpressureState {
    GLOBAL_HOST_BACKPRESSURE
        .get_or_init(|| HostBackpressureState::new(BackpressureConfig::default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_tracks_pressure_transitions_and_deferred_counters() {
        let state = HostBackpressureState::new(BackpressureConfig {
            confirm_recovery_ticks: 2,
            ..Default::default()
        });
        assert!(state.allows_heavy_work());
        assert_eq!(
            state.diagnostics_snapshot(),
            HostBackpressureDiagnostics {
                host_pressure_regime: HostPressureRegime::Normal,
                backpressure_state: BackpressureStateKind::FullCadence,
                recovery_hysteresis_remaining_ticks: 0,
                deferred_heavy_tasks: 0,
            }
        );

        let critical = HostPressureSnapshot {
            regime: HostPressureRegime::Critical,
            swapout_delta: 4,
            ..Default::default()
        };
        let obs = state.observe(&critical, SelfBudgetSignal::default());
        assert_eq!(obs.cadence, BackpressureCadence::DeferHeavyKeepMetadata);
        assert!(!state.allows_heavy_work());
        assert_eq!(state.record_deferred_heavy_task(), 1);
        assert_eq!(state.record_deferred_heavy_task(), 2);

        let diag = state.diagnostics_snapshot();
        assert_eq!(diag.host_pressure_regime, HostPressureRegime::Critical);
        assert_eq!(
            diag.backpressure_state,
            BackpressureStateKind::DeferHeavyKeepMetadata
        );
        assert_eq!(diag.recovery_hysteresis_remaining_ticks, 2);
        assert_eq!(diag.deferred_heavy_tasks, 2);

        // Two healthy ticks restore full cadence.
        let normal = HostPressureSnapshot::default();
        state.observe(&normal, SelfBudgetSignal::default());
        assert!(!state.allows_heavy_work());
        state.observe(&normal, SelfBudgetSignal::default());
        assert!(state.allows_heavy_work());
        assert_eq!(
            state
                .diagnostics_snapshot()
                .recovery_hysteresis_remaining_ticks,
            0
        );
    }

    #[test]
    fn resource_usage_diagnostics_flattens_base_and_supports_serde_default() {
        use crate::commands::system::{
            assemble_resource_usage_diagnostics, ResourceUsageDiagnosticsSnapshot,
        };
        use crate::memory_profiler::ResourceUsageSample;
        use crate::subprocess_provider::admission::SubprocessDiagnosticsSnapshot;

        let measured = assemble_resource_usage_diagnostics(
            "2026-12-14T11:30:00Z".to_string(),
            Some(ResourceUsageSample {
                rss_bytes: 64 * 1024 * 1024,
                cpu_percent: 1.25,
            }),
            HostBackpressureDiagnostics {
                host_pressure_regime: HostPressureRegime::Critical,
                backpressure_state: BackpressureStateKind::DeferHeavyKeepMetadata,
                recovery_hysteresis_remaining_ticks: 3,
                deferred_heavy_tasks: 5,
            },
            SubprocessDiagnosticsSnapshot {
                active_subprocesses: 1,
                deferred_subprocesses: 2,
            },
        );
        assert!(measured.base.measured);
        assert!(measured.base.rss_within_budget);
        assert!(measured.base.cpu_within_budget);
        assert_eq!(measured.host_pressure_regime, HostPressureRegime::Critical);
        assert_eq!(
            measured.backpressure_state,
            BackpressureStateKind::DeferHeavyKeepMetadata
        );
        assert_eq!(measured.recovery_hysteresis_remaining_ticks, 3);
        assert_eq!(measured.deferred_heavy_tasks, 5);
        assert_eq!(measured.active_subprocesses, 1);
        assert_eq!(measured.deferred_subprocesses, 2);

        // Verify flattened JSON wire compatibility with legacy ResourceUsageSnapshotDto.
        let value = serde_json::to_value(&measured).expect("serialize diagnostics");
        assert_eq!(value["generated_at"], "2026-12-14T11:30:00Z");
        assert_eq!(value["measured"], true);
        assert_eq!(value["host_pressure_regime"], "critical");
        assert_eq!(value["backpressure_state"], "defer_heavy_keep_metadata");
        assert_eq!(value["recovery_hysteresis_remaining_ticks"], 3);
        assert_eq!(value["deferred_heavy_tasks"], 5);
        assert_eq!(value["active_subprocesses"], 1);
        assert_eq!(value["deferred_subprocesses"], 2);

        // Backwards compatibility: payload missing new fields deserializes via #[serde(default)].
        let legacy_json = serde_json::json!({
            "generated_at": "2026-12-14T11:30:00Z",
            "rss_bytes": 1024,
            "cpu_percent": 0.5,
            "rss_budget_bytes": 209715200,
            "cpu_budget_percent": 200.0,
            "rss_within_budget": true,
            "cpu_within_budget": true,
            "measured": true
        });
        let parsed: ResourceUsageDiagnosticsSnapshot =
            serde_json::from_value(legacy_json).expect("legacy JSON must deserialize");
        assert_eq!(parsed.host_pressure_regime, HostPressureRegime::Normal);
        assert_eq!(
            parsed.backpressure_state,
            BackpressureStateKind::FullCadence
        );
        assert_eq!(parsed.recovery_hysteresis_remaining_ticks, 0);
        assert_eq!(parsed.deferred_heavy_tasks, 0);
        assert_eq!(parsed.active_subprocesses, 0);
        assert_eq!(parsed.deferred_subprocesses, 0);

        // Unmeasured (None) branch reports measured=false and does not emit false breaches.
        let unmeasured = assemble_resource_usage_diagnostics(
            "2026-12-14T11:30:00Z".to_string(),
            None,
            HostBackpressureDiagnostics::default(),
            SubprocessDiagnosticsSnapshot::default(),
        );
        assert!(!unmeasured.base.measured);
        assert_eq!(unmeasured.base.rss_bytes, 0);
        assert!(unmeasured.base.rss_within_budget);
        assert!(unmeasured.base.cpu_within_budget);
    }

    #[tokio::test]
    async fn live_get_resource_usage_snapshot_reflects_backpressure_state() {
        use crate::subprocess_provider::admission::{
            SubprocessAdmissionGate, SubprocessWorkloadClass,
        };

        let local_bp = HostBackpressureState::new(BackpressureConfig::default());
        let local_gate = SubprocessAdmissionGate::new(2);
        assert!(local_bp.allows_heavy_work());

        let _permit = local_gate
            .try_acquire(
                SubprocessWorkloadClass::Interactive,
                BackpressureCadence::FullCadence,
            )
            .expect("interactive subprocess permit");

        local_bp.observe(
            &HostPressureSnapshot {
                regime: HostPressureRegime::Critical,
                swapout_delta: 2,
                ..Default::default()
            },
            SelfBudgetSignal::default(),
        );
        assert!(!local_bp.allows_heavy_work());
        let first_deferred = local_bp.record_deferred_heavy_task();
        let second_deferred = local_bp.record_deferred_heavy_task();
        assert_eq!(first_deferred, 1);
        assert_eq!(second_deferred, 2);

        let snap =
            crate::commands::system::get_resource_usage_snapshot_from(&local_bp, &local_gate)
                .await
                .expect("get_resource_usage_snapshot_from must succeed");
        assert_eq!(snap.host_pressure_regime, HostPressureRegime::Critical);
        assert_eq!(
            snap.backpressure_state,
            BackpressureStateKind::DeferHeavyKeepMetadata
        );
        assert_eq!(snap.recovery_hysteresis_remaining_ticks, 3);
        assert_eq!(
            snap.deferred_heavy_tasks, second_deferred,
            "live diagnostics must reflect recorded deferred heavy tasks"
        );
        assert_eq!(
            snap.active_subprocesses, 1,
            "live diagnostics must reflect active subprocess permit"
        );

        // Read-only smoke check on the public IPC entrypoint without mutating globals.
        let global_snap = crate::commands::system::get_resource_usage_snapshot()
            .await
            .expect("get_resource_usage_snapshot must succeed");
        assert!(!global_snap.base.generated_at.is_empty());
    }
}
