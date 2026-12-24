//! Host memory pressure and self-budget backpressure policy with recovery
//! hysteresis (`MK-SYSOPT-01.2`, #14406).
//!
//! This module is 100% `cfg`-free pure domain logic. It consumes
//! [`HostPressureSnapshot`] (#14404) together with self-resource budget signals
//! (#7918) to choose a scheduler cadence that defers heavy Vision OCR, HNSW
//! embedding, and clustering during host swap pressure while preserving
//! lightweight window/activity metadata.
//!
//! # Fail-Closed Privacy Invariant
//!
//! Backpressure is strictly a subset of the privacy-permitted set. Even under
//! [`BackpressureCadence::FullCadence`], any denied consent (`CONS-PC02`),
//! active privacy mode (#13865), inactive schedule window, user pause, battery
//! saver pause, or app exclusion returns `false`.

use std::collections::VecDeque;

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

use crate::config::AppConfig;
use crate::consent::ConsentPermissions;
use crate::models::system::{HostPressureRegime, HostPressureSnapshot};

use super::{
    capture_permitted_now_with_power, decide_monitor_tick, MonitorTickDecision,
    MONITOR_BATTERY_CADENCE_SECS, MONITOR_IDLE_BACKOFF_SECS, MONITOR_IDLE_CADENCE_SECS,
};

/// Default length of the `confirm-recovery` hysteresis window: the number of
/// consecutive ticks a less severe pressure level must hold before the cadence
/// steps down to it.
pub const DEFAULT_CONFIRM_RECOVERY_TICKS: u32 = 3;

/// Default cadence multiplier applied during [`HostPressureRegime::StableWarning`]
/// or self-budget CPU/leak caution.
pub const DEFAULT_STABLE_WARNING_MULTIPLIER: u32 = 2;

/// Default cadence multiplier applied during [`HostPressureRegime::Turbulent`].
pub const DEFAULT_TURBULENT_MULTIPLIER: u32 = 3;

/// Default heavy-worker cap while in [`BackpressureCadence::ConservingCadence`].
pub const DEFAULT_CONSERVING_MAX_HEAVY_WORKERS: u32 = 1;

/// Default heavy-worker cap while in [`BackpressureCadence::FullCadence`].
pub const DEFAULT_FULL_MAX_HEAVY_WORKERS: u32 = 4;

/// Scheduler execution cadence chosen from host memory pressure and Maekon's
/// own resource budget signals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum BackpressureCadence {
    /// Host memory and self-budget are healthy: run at normal cadence.
    #[default]
    FullCadence,
    /// Host is under warning/turbulent pressure or self CPU/leak caution:
    /// stretch cadence and cap heavy background concurrency.
    ConservingCadence {
        multiplier: u32,
        max_heavy_workers: u32,
    },
    /// Host is critical (`swapout_delta > 0` or kernel critical) or self RSS
    /// exceeded its hard budget: defer heavy Vision OCR, embedding, and
    /// clustering while keeping lightweight window/activity metadata intact.
    DeferHeavyKeepMetadata,
}

/// Flat serializable discriminator for [`BackpressureCadence`] used in local
/// diagnostics snapshots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BackpressureStateKind {
    #[default]
    FullCadence,
    ConservingCadence,
    DeferHeavyKeepMetadata,
}

impl BackpressureCadence {
    /// Returns the flat diagnostics kind for this cadence state.
    #[must_use]
    pub const fn kind(self) -> BackpressureStateKind {
        match self {
            Self::FullCadence => BackpressureStateKind::FullCadence,
            Self::ConservingCadence { .. } => BackpressureStateKind::ConservingCadence,
            Self::DeferHeavyKeepMetadata => BackpressureStateKind::DeferHeavyKeepMetadata,
        }
    }

    /// Returns `true` when heavy Vision OCR, embedding, clustering, and
    /// background analysis subprocesses may execute.
    #[must_use]
    pub const fn allows_heavy_work(self) -> bool {
        !matches!(self, Self::DeferHeavyKeepMetadata)
    }

    /// Returns the cadence slowdown factor (`>= 1`).
    #[must_use]
    pub const fn cadence_multiplier(self) -> u32 {
        match self {
            Self::FullCadence | Self::DeferHeavyKeepMetadata => 1,
            Self::ConservingCadence { multiplier, .. } => {
                if multiplier == 0 {
                    1
                } else {
                    multiplier
                }
            }
        }
    }

    /// Returns the maximum number of concurrent heavy background workers
    /// permitted under this cadence.
    #[must_use]
    pub const fn max_heavy_workers(self) -> u32 {
        match self {
            Self::FullCadence => DEFAULT_FULL_MAX_HEAVY_WORKERS,
            Self::ConservingCadence {
                max_heavy_workers, ..
            } => max_heavy_workers,
            Self::DeferHeavyKeepMetadata => 0,
        }
    }

    /// Severity rank used to pick the most severe target in the
    /// confirm-recovery hysteresis window.
    const fn severity_rank(self) -> u32 {
        match self {
            Self::FullCadence => 0,
            Self::ConservingCadence { .. } => self.cadence_multiplier(),
            Self::DeferHeavyKeepMetadata => u32::MAX,
        }
    }
}

/// Self-resource budget signals derived from `MemoryTracker` (#7918).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SelfBudgetSignal {
    pub rss_over_budget: bool,
    pub cpu_over_budget: bool,
    pub leak_suspected: bool,
}

/// Configuration knobs for [`HostPressureBackpressureMachine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackpressureConfig {
    /// Consecutive ticks a less severe pressure level must hold before the
    /// cadence steps down to it.
    pub confirm_recovery_ticks: u32,
    /// Cadence multiplier used for `StableWarning` / self CPU or leak caution.
    pub stable_warning_multiplier: u32,
    /// Cadence multiplier used for `Turbulent` memory pressure.
    pub turbulent_multiplier: u32,
    /// Heavy worker cap while in `ConservingCadence`.
    pub conserving_max_heavy_workers: u32,
}

impl Default for BackpressureConfig {
    fn default() -> Self {
        Self {
            confirm_recovery_ticks: DEFAULT_CONFIRM_RECOVERY_TICKS,
            stable_warning_multiplier: DEFAULT_STABLE_WARNING_MULTIPLIER,
            turbulent_multiplier: DEFAULT_TURBULENT_MULTIPLIER,
            conserving_max_heavy_workers: DEFAULT_CONSERVING_MAX_HEAVY_WORKERS,
        }
    }
}

/// Point-in-time evaluation result emitted by [`HostPressureBackpressureMachine::observe`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackpressureObservation {
    pub regime: HostPressureRegime,
    pub cadence: BackpressureCadence,
    pub recovery_ticks_remaining: u32,
    pub clock_jump_reset_applied: bool,
}

/// Deterministic hysteresis state machine combining host memory pressure and
/// self-budget signals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostPressureBackpressureMachine {
    config: BackpressureConfig,
    current: BackpressureCadence,
    last_regime: HostPressureRegime,
    /// Targets of the latest samples, oldest first, capped at the
    /// confirm-recovery window.
    recent_targets: VecDeque<BackpressureCadence>,
}

impl Default for HostPressureBackpressureMachine {
    fn default() -> Self {
        Self::new(BackpressureConfig::default())
    }
}

impl HostPressureBackpressureMachine {
    /// Creates a new state machine starting in [`BackpressureCadence::FullCadence`].
    #[must_use]
    pub const fn new(config: BackpressureConfig) -> Self {
        Self {
            config,
            current: BackpressureCadence::FullCadence,
            last_regime: HostPressureRegime::Normal,
            recent_targets: VecDeque::new(),
        }
    }

    /// Returns the active backpressure cadence.
    #[must_use]
    pub const fn current_cadence(&self) -> BackpressureCadence {
        self.current
    }

    /// Returns the last observed [`HostPressureRegime`].
    #[must_use]
    pub const fn last_regime(&self) -> HostPressureRegime {
        self.last_regime
    }

    /// Returns how many additional consecutive healthy ticks are required before
    /// the machine returns to [`BackpressureCadence::FullCadence`].
    #[must_use]
    pub fn recovery_ticks_remaining(&self) -> u32 {
        if matches!(self.current, BackpressureCadence::FullCadence) {
            return 0;
        }
        let healthy_streak = self
            .recent_targets
            .iter()
            .rev()
            .take_while(|target| matches!(target, BackpressureCadence::FullCadence))
            .count();
        self.required_recovery_ticks()
            .saturating_sub(healthy_streak as u32)
    }

    const fn required_recovery_ticks(&self) -> u32 {
        if self.config.confirm_recovery_ticks == 0 {
            1
        } else {
            self.config.confirm_recovery_ticks
        }
    }

    /// Evaluates one raw host pressure snapshot plus self-budget signals into
    /// the immediate (unsmoothed) target cadence.
    #[must_use]
    pub fn classify_target(
        &self,
        snapshot: &HostPressureSnapshot,
        self_budget: SelfBudgetSignal,
    ) -> BackpressureCadence {
        if snapshot.regime == HostPressureRegime::Critical
            || snapshot.swapout_delta > 0
            || self_budget.rss_over_budget
        {
            return BackpressureCadence::DeferHeavyKeepMetadata;
        }
        if snapshot.regime == HostPressureRegime::Turbulent {
            return BackpressureCadence::ConservingCadence {
                multiplier: self.config.turbulent_multiplier.max(1),
                max_heavy_workers: self.config.conserving_max_heavy_workers.max(1),
            };
        }
        if snapshot.regime == HostPressureRegime::StableWarning
            || self_budget.cpu_over_budget
            || self_budget.leak_suspected
        {
            return BackpressureCadence::ConservingCadence {
                multiplier: self.config.stable_warning_multiplier.max(1),
                max_heavy_workers: self.config.conserving_max_heavy_workers.max(1),
            };
        }
        BackpressureCadence::FullCadence
    }

    /// Feeds one host pressure sample + self-budget observation and updates the
    /// hysteresis state machine.
    ///
    /// The cadence is the most severe target among the latest
    /// `confirm_recovery_ticks` samples, which means:
    ///
    /// - Escalation happens immediately.
    /// - Every step down needs a full window without the more severe target, so
    ///   returning to [`BackpressureCadence::FullCadence`] requires
    ///   `confirm_recovery_ticks` consecutive healthy samples.
    /// - A host that settles at a warning level after a critical spike runs at the
    ///   warning cadence instead of staying deferred until it is healthy (#14632).
    /// - `snapshot.clock_jump_reset` (sleep/wake discontinuity) discards the
    ///   pre-sleep samples and restarts the window at the current cadence, so the
    ///   machine never exits backpressure prematurely on stale pre-sleep ticks.
    pub fn observe(
        &mut self,
        snapshot: &HostPressureSnapshot,
        self_budget: SelfBudgetSignal,
    ) -> BackpressureObservation {
        self.last_regime = snapshot.regime;
        let target = self.classify_target(snapshot, self_budget);

        if snapshot.clock_jump_reset {
            self.recent_targets.clear();
            self.recent_targets
                .push_back(Self::most_severe([self.current, target]));
        } else {
            self.recent_targets.push_back(target);
            if self.recent_targets.len() > self.required_recovery_ticks() as usize {
                self.recent_targets.pop_front();
            }
        }
        self.current = Self::most_severe(self.recent_targets.iter().copied());

        BackpressureObservation {
            regime: self.last_regime,
            cadence: self.current,
            recovery_ticks_remaining: self.recovery_ticks_remaining(),
            clock_jump_reset_applied: snapshot.clock_jump_reset,
        }
    }

    fn most_severe(targets: impl IntoIterator<Item = BackpressureCadence>) -> BackpressureCadence {
        targets
            .into_iter()
            .max_by_key(|target| target.severity_rank())
            .unwrap_or_default()
    }
}

/// Composes [`decide_monitor_tick`] with host-pressure backpressure.
///
/// - Under [`BackpressureCadence::FullCadence`], returns the exact baseline
///   power-aware monitor decision.
/// - Under [`BackpressureCadence::ConservingCadence`], stretches the effective
///   tick period by `multiplier` while keeping `skip_expensive` governed by
///   `battery_saver`.
/// - Under [`BackpressureCadence::DeferHeavyKeepMetadata`], preserves the
///   lightweight metadata tick (`process` unchanged from baseline) while
///   forcing `skip_expensive = true` so AX/heavy vision/GUI-LLM work is
///   deferred.
#[must_use]
pub fn decide_monitor_tick_with_backpressure(
    tick_counter: u64,
    idle_secs: u64,
    battery_saver: bool,
    cadence: BackpressureCadence,
) -> MonitorTickDecision {
    let base = decide_monitor_tick(tick_counter, idle_secs, battery_saver);
    match cadence {
        BackpressureCadence::FullCadence => base,
        BackpressureCadence::ConservingCadence { .. } => {
            let idle = idle_secs >= MONITOR_IDLE_BACKOFF_SECS;
            let base_cadence = match (idle, battery_saver) {
                (false, false) => 1,
                (true, false) => MONITOR_IDLE_CADENCE_SECS,
                (false, true) => MONITOR_BATTERY_CADENCE_SECS,
                (true, true) => MONITOR_IDLE_CADENCE_SECS.max(MONITOR_BATTERY_CADENCE_SECS),
            };
            let effective_cadence =
                base_cadence.saturating_mul(u64::from(cadence.cadence_multiplier()));
            MonitorTickDecision {
                process: tick_counter.is_multiple_of(effective_cadence),
                skip_expensive: battery_saver,
            }
        }
        BackpressureCadence::DeferHeavyKeepMetadata => MonitorTickDecision {
            process: base.process,
            skip_expensive: true,
        },
    }
}

/// Fail-closed composite gate for heavy capture / Vision OCR / embedding work
/// under host-pressure backpressure.
///
/// Even when `cadence` is [`BackpressureCadence::FullCadence`], any denied
/// privacy gate (consent, privacy mode, capture toggle, active hours, tracking
/// schedule, user pause, battery saver pause, or excluded app) returns `false`.
#[must_use]
pub fn heavy_capture_permitted_with_backpressure(
    cfg: &AppConfig,
    consent: &ConsentPermissions,
    capture_paused: bool,
    battery_saver_active: bool,
    app_excluded: bool,
    now: DateTime<Local>,
    cadence: BackpressureCadence,
) -> bool {
    capture_permitted_now_with_power(cfg, consent, capture_paused, battery_saver_active, now)
        && !app_excluded
        && cadence.allows_heavy_work()
}

/// Fail-closed composite gate for lightweight window/activity metadata
/// collection under host-pressure backpressure.
///
/// Backpressure never weakens consent, privacy mode, schedule, pause, or
/// battery-saver gates, and [`BackpressureCadence::DeferHeavyKeepMetadata`]
/// keeps lightweight metadata permitted when the privacy gate is open.
#[must_use]
pub fn metadata_capture_permitted_with_backpressure(
    cfg: &AppConfig,
    consent: &ConsentPermissions,
    capture_paused: bool,
    battery_saver_active: bool,
    now: DateTime<Local>,
    _cadence: BackpressureCadence,
) -> bool {
    capture_permitted_now_with_power(cfg, consent, capture_paused, battery_saver_active, now)
}

#[cfg(test)]
#[path = "host_pressure_tests.rs"]
mod tests;
