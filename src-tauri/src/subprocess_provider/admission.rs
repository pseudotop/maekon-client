//! Bounded concurrency semaphore and host-pressure admission budget for
//! external AI CLI subprocesses (`MK-SYSOPT-01.2`, #14406).
//!
//! Prevents non-interactive background OCR/analysis subprocess bursts from
//! stampeding while the host is under memory or swap pressure, while exposing
//! local-only active and deferred counters for `get_resource_usage_snapshot`
//! (ADR-016).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use maekon_core::capture_gate::host_pressure::BackpressureCadence;
use maekon_core::error::CoreError;
use maekon_core::error_codes::ServiceCode;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Default upper bound on concurrent one-shot AI CLI subprocesses.
pub(crate) const DEFAULT_MAX_SUBPROCESS_CONCURRENCY: usize = 2;

/// Classification of a one-shot CLI subprocess invocation for admission control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SubprocessWorkloadClass {
    /// User-triggered interactive intent invocation.
    Interactive,
    /// Non-interactive background Vision OCR subprocess.
    BackgroundOcr,
    /// Non-interactive background analysis / summarization subprocess.
    BackgroundAnalysis,
}

impl SubprocessWorkloadClass {
    #[must_use]
    pub(crate) const fn is_background(self) -> bool {
        matches!(self, Self::BackgroundOcr | Self::BackgroundAnalysis)
    }
}

/// Reason a subprocess invocation was rejected by the admission gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SubprocessDeferReason {
    /// Host is in `DeferHeavyKeepMetadata` (`Critical` / `swapout_delta > 0` / self RSS cap).
    HostPressureCritical,
    /// Active subprocess count reached the effective concurrency budget.
    ConcurrencyBudgetExhausted,
}

/// Pure admission decision produced by [`evaluate_subprocess_admission`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SubprocessAdmissionDecision {
    Admit,
    Defer(SubprocessDeferReason),
}

/// Pure, `cfg`-free policy deciding whether a subprocess invocation may start
/// given its workload class, the active [`BackpressureCadence`], and the
/// current concurrency utilization.
#[must_use]
pub(crate) fn evaluate_subprocess_admission(
    workload: SubprocessWorkloadClass,
    cadence: BackpressureCadence,
    active_count: usize,
    max_concurrency: usize,
) -> SubprocessAdmissionDecision {
    let max_concurrency = max_concurrency.max(1);
    if workload.is_background() {
        if !cadence.allows_heavy_work() {
            return SubprocessAdmissionDecision::Defer(SubprocessDeferReason::HostPressureCritical);
        }
        let effective_limit = max_concurrency.min(cadence.max_heavy_workers() as usize);
        if active_count >= effective_limit {
            return SubprocessAdmissionDecision::Defer(
                SubprocessDeferReason::ConcurrencyBudgetExhausted,
            );
        }
        return SubprocessAdmissionDecision::Admit;
    }

    if active_count >= max_concurrency {
        SubprocessAdmissionDecision::Defer(SubprocessDeferReason::ConcurrencyBudgetExhausted)
    } else {
        SubprocessAdmissionDecision::Admit
    }
}

/// Local diagnostics snapshot of subprocess admission activity (ADR-016).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct SubprocessDiagnosticsSnapshot {
    pub active_subprocesses: u64,
    pub deferred_subprocesses: u64,
}

/// RAII permit holding one subprocess concurrency slot and tracking the live
/// `active_subprocesses` counter.
pub(crate) struct SubprocessAdmissionPermit {
    _permit: OwnedSemaphorePermit,
    active_counter: Arc<AtomicU64>,
}

impl Drop for SubprocessAdmissionPermit {
    fn drop(&mut self) {
        self.active_counter.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Runtime concurrency semaphore + host-pressure admission gate.
pub(crate) struct SubprocessAdmissionGate {
    max_concurrency: usize,
    semaphore: Arc<Semaphore>,
    active_subprocesses: Arc<AtomicU64>,
    deferred_subprocesses: AtomicU64,
}

impl SubprocessAdmissionGate {
    #[must_use]
    pub(crate) fn new(max_concurrency: usize) -> Self {
        let cap = max_concurrency.max(1);
        Self {
            max_concurrency: cap,
            semaphore: Arc::new(Semaphore::new(cap)),
            active_subprocesses: Arc::new(AtomicU64::new(0)),
            deferred_subprocesses: AtomicU64::new(0),
        }
    }

    /// Acquires an admission permit for a subprocess invocation.
    ///
    /// - Background work under `DeferHeavyKeepMetadata` (`Critical` host
    ///   pressure or self-RSS breach) is deferred immediately without waiting.
    /// - Background work under `ConservingCadence` sheds excess concurrency
    ///   immediately once the reduced heavy-worker cap is reached.
    /// - Under `FullCadence` (or for `Interactive` work), overlapping requests
    ///   wait up to `wait_budget` on the bounded semaphore so concurrent calls
    ///   serialize cleanly without spurious exhaustion errors.
    pub(crate) async fn acquire_with_cadence(
        &self,
        workload: SubprocessWorkloadClass,
        cadence: BackpressureCadence,
        wait_budget: Duration,
    ) -> Result<SubprocessAdmissionPermit, CoreError> {
        let active = self.active_subprocesses.load(Ordering::Acquire) as usize;
        match evaluate_subprocess_admission(workload, cadence, active, self.max_concurrency) {
            SubprocessAdmissionDecision::Admit => {}
            SubprocessAdmissionDecision::Defer(SubprocessDeferReason::HostPressureCritical) => {
                self.deferred_subprocesses.fetch_add(1, Ordering::Relaxed);
                return Err(defer_error(SubprocessDeferReason::HostPressureCritical));
            }
            SubprocessAdmissionDecision::Defer(
                SubprocessDeferReason::ConcurrencyBudgetExhausted,
            ) if workload.is_background()
                && matches!(cadence, BackpressureCadence::ConservingCadence { .. }) =>
            {
                self.deferred_subprocesses.fetch_add(1, Ordering::Relaxed);
                return Err(defer_error(
                    SubprocessDeferReason::ConcurrencyBudgetExhausted,
                ));
            }
            SubprocessAdmissionDecision::Defer(
                SubprocessDeferReason::ConcurrencyBudgetExhausted,
            ) => {}
        }

        let permit =
            match tokio::time::timeout(wait_budget, Arc::clone(&self.semaphore).acquire_owned())
                .await
            {
                Ok(Ok(permit)) => permit,
                Ok(Err(_)) | Err(_) => {
                    self.deferred_subprocesses.fetch_add(1, Ordering::Relaxed);
                    return Err(defer_error(
                        SubprocessDeferReason::ConcurrencyBudgetExhausted,
                    ));
                }
            };

        self.active_subprocesses.fetch_add(1, Ordering::AcqRel);
        Ok(SubprocessAdmissionPermit {
            _permit: permit,
            active_counter: Arc::clone(&self.active_subprocesses),
        })
    }

    /// Attempts to acquire an admission permit without waiting.
    #[cfg(test)]
    pub(crate) fn try_acquire(
        &self,
        workload: SubprocessWorkloadClass,
        cadence: BackpressureCadence,
    ) -> Result<SubprocessAdmissionPermit, CoreError> {
        let active = self.active_subprocesses.load(Ordering::Acquire) as usize;
        match evaluate_subprocess_admission(workload, cadence, active, self.max_concurrency) {
            SubprocessAdmissionDecision::Admit => {}
            SubprocessAdmissionDecision::Defer(reason) => {
                self.deferred_subprocesses.fetch_add(1, Ordering::Relaxed);
                return Err(defer_error(reason));
            }
        }

        let Ok(permit) = Arc::clone(&self.semaphore).try_acquire_owned() else {
            self.deferred_subprocesses.fetch_add(1, Ordering::Relaxed);
            return Err(defer_error(
                SubprocessDeferReason::ConcurrencyBudgetExhausted,
            ));
        };

        self.active_subprocesses.fetch_add(1, Ordering::AcqRel);
        Ok(SubprocessAdmissionPermit {
            _permit: permit,
            active_counter: Arc::clone(&self.active_subprocesses),
        })
    }

    /// Returns a point-in-time local diagnostics snapshot.
    #[must_use]
    pub(crate) fn diagnostics_snapshot(&self) -> SubprocessDiagnosticsSnapshot {
        SubprocessDiagnosticsSnapshot {
            active_subprocesses: self.active_subprocesses.load(Ordering::Acquire),
            deferred_subprocesses: self.deferred_subprocesses.load(Ordering::Relaxed),
        }
    }
}

fn defer_error(reason: SubprocessDeferReason) -> CoreError {
    let message = match reason {
        SubprocessDeferReason::HostPressureCritical => {
            "Background CLI subprocess deferred due to critical host memory/swap pressure"
        }
        SubprocessDeferReason::ConcurrencyBudgetExhausted => {
            "CLI subprocess deferred because the subprocess concurrency budget is exhausted"
        }
    };
    CoreError::ServiceUnavailable {
        code: ServiceCode::Unavailable,
        message: message.to_owned(),
    }
}

static GLOBAL_SUBPROCESS_GATE: OnceLock<SubprocessAdmissionGate> = OnceLock::new();

pub(crate) fn global_subprocess_admission_gate() -> &'static SubprocessAdmissionGate {
    GLOBAL_SUBPROCESS_GATE
        .get_or_init(|| SubprocessAdmissionGate::new(DEFAULT_MAX_SUBPROCESS_CONCURRENCY))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pure_policy_defers_background_work_under_critical_and_caps_conserving_to_one() {
        let full = BackpressureCadence::FullCadence;
        let conserving = BackpressureCadence::ConservingCadence {
            multiplier: 2,
            max_heavy_workers: 1,
        };
        let critical = BackpressureCadence::DeferHeavyKeepMetadata;

        // Under FullCadence with max=2, 0 and 1 active are admitted; 2 is deferred.
        assert_eq!(
            evaluate_subprocess_admission(SubprocessWorkloadClass::BackgroundOcr, full, 0, 2),
            SubprocessAdmissionDecision::Admit
        );
        assert_eq!(
            evaluate_subprocess_admission(SubprocessWorkloadClass::BackgroundAnalysis, full, 1, 2),
            SubprocessAdmissionDecision::Admit
        );
        assert_eq!(
            evaluate_subprocess_admission(SubprocessWorkloadClass::BackgroundOcr, full, 2, 2),
            SubprocessAdmissionDecision::Defer(SubprocessDeferReason::ConcurrencyBudgetExhausted)
        );

        // Under ConservingCadence { max_heavy_workers: 1 }, background concurrency is capped at 1.
        assert_eq!(
            evaluate_subprocess_admission(
                SubprocessWorkloadClass::BackgroundAnalysis,
                conserving,
                0,
                2
            ),
            SubprocessAdmissionDecision::Admit
        );
        assert_eq!(
            evaluate_subprocess_admission(SubprocessWorkloadClass::BackgroundOcr, conserving, 1, 2),
            SubprocessAdmissionDecision::Defer(SubprocessDeferReason::ConcurrencyBudgetExhausted)
        );

        // Under DeferHeavyKeepMetadata (Critical), all background spawns are deferred immediately.
        assert_eq!(
            evaluate_subprocess_admission(SubprocessWorkloadClass::BackgroundOcr, critical, 0, 2),
            SubprocessAdmissionDecision::Defer(SubprocessDeferReason::HostPressureCritical)
        );
        assert_eq!(
            evaluate_subprocess_admission(
                SubprocessWorkloadClass::BackgroundAnalysis,
                critical,
                0,
                2
            ),
            SubprocessAdmissionDecision::Defer(SubprocessDeferReason::HostPressureCritical)
        );

        // Interactive invocations respect max_concurrency without being blocked by background defer.
        assert_eq!(
            evaluate_subprocess_admission(SubprocessWorkloadClass::Interactive, critical, 0, 2),
            SubprocessAdmissionDecision::Admit
        );
        assert_eq!(
            evaluate_subprocess_admission(SubprocessWorkloadClass::Interactive, critical, 2, 2),
            SubprocessAdmissionDecision::Defer(SubprocessDeferReason::ConcurrencyBudgetExhausted)
        );
    }

    #[test]
    fn runtime_gate_enforces_semaphore_and_updates_active_and_deferred_counters() {
        let gate = SubprocessAdmissionGate::new(2);
        let full = BackpressureCadence::FullCadence;
        let critical = BackpressureCadence::DeferHeavyKeepMetadata;

        assert_eq!(
            gate.diagnostics_snapshot(),
            SubprocessDiagnosticsSnapshot {
                active_subprocesses: 0,
                deferred_subprocesses: 0,
            }
        );

        // Background OCR under Critical is deferred and increments deferred counter.
        let crit_err = gate
            .try_acquire(SubprocessWorkloadClass::BackgroundOcr, critical)
            .err()
            .expect("background OCR must defer under critical pressure");
        assert_eq!(crit_err.code(), "service.unavailable");
        assert!(crit_err.to_string().contains("critical host memory/swap"));
        assert_eq!(
            gate.diagnostics_snapshot(),
            SubprocessDiagnosticsSnapshot {
                active_subprocesses: 0,
                deferred_subprocesses: 1,
            }
        );

        // Acquire two permits up to the cap; third attempt defers.
        let p1 = gate
            .try_acquire(SubprocessWorkloadClass::BackgroundOcr, full)
            .expect("first permit");
        let p2 = gate
            .try_acquire(SubprocessWorkloadClass::BackgroundAnalysis, full)
            .expect("second permit");
        assert_eq!(gate.diagnostics_snapshot().active_subprocesses, 2);

        let cap_err = gate
            .try_acquire(SubprocessWorkloadClass::Interactive, full)
            .err()
            .expect("third concurrent subprocess must be deferred");
        assert_eq!(cap_err.code(), "service.unavailable");
        assert!(cap_err.to_string().contains("concurrency budget"));
        assert_eq!(gate.diagnostics_snapshot().deferred_subprocesses, 2);

        // Dropping permits releases slots cleanly.
        drop(p1);
        assert_eq!(gate.diagnostics_snapshot().active_subprocesses, 1);
        let p3 = gate
            .try_acquire(SubprocessWorkloadClass::BackgroundAnalysis, full)
            .expect("permit available after drop");
        assert_eq!(gate.diagnostics_snapshot().active_subprocesses, 2);

        drop(p2);
        drop(p3);
        assert_eq!(gate.diagnostics_snapshot().active_subprocesses, 0);
    }

    #[tokio::test]
    async fn acquire_with_cadence_queues_healthy_bursts_and_sheds_under_pressure() {
        let gate = Arc::new(SubprocessAdmissionGate::new(2));
        let full = BackpressureCadence::FullCadence;
        let conserving = BackpressureCadence::ConservingCadence {
            multiplier: 2,
            max_heavy_workers: 1,
        };
        let critical = BackpressureCadence::DeferHeavyKeepMetadata;

        // Critical pressure rejects background work immediately even with a long wait budget.
        let crit_err = gate
            .acquire_with_cadence(
                SubprocessWorkloadClass::BackgroundAnalysis,
                critical,
                Duration::from_secs(5),
            )
            .await
            .err()
            .expect("critical pressure must reject immediately");
        assert_eq!(crit_err.code(), "service.unavailable");
        assert!(crit_err.to_string().contains("critical host memory/swap"));
        assert_eq!(gate.diagnostics_snapshot().deferred_subprocesses, 1);

        // Under ConservingCadence { max_heavy_workers: 1 }, a second background call sheds immediately.
        let p1 = gate
            .acquire_with_cadence(
                SubprocessWorkloadClass::BackgroundOcr,
                conserving,
                Duration::from_secs(1),
            )
            .await
            .expect("first conserving background permit");
        let conserving_err = gate
            .acquire_with_cadence(
                SubprocessWorkloadClass::BackgroundAnalysis,
                conserving,
                Duration::from_secs(5),
            )
            .await
            .err()
            .expect("second conserving background call must shed immediately");
        assert_eq!(conserving_err.code(), "service.unavailable");
        assert!(conserving_err.to_string().contains("concurrency budget"));
        assert_eq!(gate.diagnostics_snapshot().deferred_subprocesses, 2);

        // Interactive call under ConservingCadence is still admitted up to max_concurrency.
        let p2 = gate
            .acquire_with_cadence(
                SubprocessWorkloadClass::Interactive,
                conserving,
                Duration::from_secs(1),
            )
            .await
            .expect("interactive permit while conserving");
        assert_eq!(gate.diagnostics_snapshot().active_subprocesses, 2);

        // While saturated under FullCadence, an expired wait budget defers and counts.
        let timeout_err = gate
            .acquire_with_cadence(
                SubprocessWorkloadClass::BackgroundOcr,
                full,
                Duration::from_millis(15),
            )
            .await
            .err()
            .expect("saturated gate must defer when wait budget expires");
        assert_eq!(timeout_err.code(), "service.unavailable");
        assert_eq!(gate.diagnostics_snapshot().deferred_subprocesses, 3);

        // Under FullCadence, a queued background caller succeeds as soon as an in-flight permit drops.
        let gate_clone = Arc::clone(&gate);
        let waiter = tokio::spawn(async move {
            gate_clone
                .acquire_with_cadence(
                    SubprocessWorkloadClass::BackgroundAnalysis,
                    full,
                    Duration::from_secs(2),
                )
                .await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        drop(p1);
        let p3 = waiter
            .await
            .expect("waiter join")
            .expect("queued healthy caller must succeed once slot opens");
        assert_eq!(gate.diagnostics_snapshot().active_subprocesses, 2);

        // Under ConservingCadence, a queued Interactive caller still waits for a slot
        // instead of being shed immediately like excess background work.
        let gate_interactive = Arc::clone(&gate);
        let interactive_waiter = tokio::spawn(async move {
            gate_interactive
                .acquire_with_cadence(
                    SubprocessWorkloadClass::Interactive,
                    conserving,
                    Duration::from_secs(2),
                )
                .await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        drop(p2);
        let p4 = interactive_waiter
            .await
            .expect("interactive waiter join")
            .expect("queued interactive caller under conserving cadence must succeed");
        assert_eq!(gate.diagnostics_snapshot().active_subprocesses, 2);

        drop(p3);
        drop(p4);
        assert_eq!(gate.diagnostics_snapshot().active_subprocesses, 0);
    }
}
