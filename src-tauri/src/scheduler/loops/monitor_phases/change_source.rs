//! Monitor-loop runtime lifecycle for `ScreenChangeSource` (#13680).
//!
//! Reuses the shared `LiveCaptureAuthority` and `DesktopObserver` (#12018) to
//! select between OS dirty regions (`ScreenChangeSource::Regions`) and frame
//! capture comparison (`ScreenChangeSource::CaptureComparison`), without
//! changing the ring-buffer capture cadence policy (#12020).
//!
//! Only platforms that passed device validation are enabled by default:
//! Linux X11 (validated on Xvfb) uses `dirty_region::x11::session_listener`,
//! while Linux Wayland, Windows, and macOS fall back to `CaptureComparison`
//! until full multi-monitor / DPI / rotation hardware validation completes.

use std::sync::Arc;

use maekon_core::models::dirty_region::DirtyRegions;
use maekon_core::ports::dirty_region::{DirtyRegionSource, ScreenChangeSource};
use maekon_core::ports::vision::{CaptureAuthority, CaptureObserver, CapturePermit};
use maekon_vision::dirty_region::{screen_change_source, x11_session, ChangeListener};

use super::CaptureCacheDecision;

/// Platform listener starter invoked by `screen_change_source` under a fresh permit.
pub(crate) type ChangeListenerFactory =
    Arc<dyn Fn(CapturePermit) -> Option<Box<dyn ChangeListener>> + Send + Sync>;

/// Whether the default runtime enables an OS dirty-region listener for the
/// given OS and session flags. Only Linux X11 has passed device validation.
pub(super) fn default_platform_listener_enabled(target_os: &str, x11_session_active: bool) -> bool {
    target_os == "linux" && x11_session_active
}

/// Start the validated default OS change listener, or `None` to fall back to
/// capture comparison. Marked `mutants::skip` because connecting to an X11
/// server requires a live display server absent on mutation runners.
#[mutants::skip]
fn default_session_listener(permit: CapturePermit) -> Option<Box<dyn ChangeListener>> {
    let is_x11 = x11_session(|name| std::env::var(name).ok());
    if !default_platform_listener_enabled(std::env::consts::OS, is_x11) {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        maekon_vision::dirty_region::x11::session_listener(permit)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = permit;
        None
    }
}

/// Shared authority, observer, and listener factory for selecting the monitor
/// loop's `ScreenChangeSource`.
#[derive(Clone)]
pub(in crate::scheduler) struct ScreenChangeRuntime {
    authority: Arc<dyn CaptureAuthority>,
    observer: Arc<dyn CaptureObserver>,
    start_listener: ChangeListenerFactory,
}

impl ScreenChangeRuntime {
    pub(in crate::scheduler) fn default_platform(
        authority: Arc<dyn CaptureAuthority>,
        observer: Arc<dyn CaptureObserver>,
    ) -> Self {
        Self {
            authority,
            observer,
            start_listener: Arc::new(default_session_listener),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_listener_factory(
        authority: Arc<dyn CaptureAuthority>,
        observer: Arc<dyn CaptureObserver>,
        start_listener: ChangeListenerFactory,
    ) -> Self {
        Self {
            authority,
            observer,
            start_listener,
        }
    }

    fn open_source(&self) -> OpenedChangeSource {
        let mut listener_attempted = false;
        let source = screen_change_source(
            |permit| {
                listener_attempted = true;
                (self.start_listener)(permit)
            },
            self.authority.clone(),
            self.observer.clone(),
        );
        match source {
            ScreenChangeSource::Regions(regions) => OpenedChangeSource::Regions(regions),
            ScreenChangeSource::CaptureComparison if listener_attempted => {
                OpenedChangeSource::UnsupportedFallback
            }
            ScreenChangeSource::CaptureComparison => OpenedChangeSource::AuthorizationFallback,
        }
    }
}

enum OpenedChangeSource {
    Regions(Arc<dyn DirtyRegionSource>),
    UnsupportedFallback,
    AuthorizationFallback,
}

/// Outcome of one monitor-loop change-source observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::scheduler::loops) enum ScreenChangeObservation {
    /// Capture gate is closed or no change-source runtime is wired.
    Closed,
    /// Using frame capture comparison (unsupported platform/session, listener
    /// start returned `None`, or open-time authorization fallback).
    CaptureComparison,
    /// OS listener observed the interval (empty regions mean observed unchanged).
    Observed(DirtyRegions),
    /// OS listener could not observe the interval (permit revoked, excluded
    /// scene denial, window layout change, or OS error). Never treat as unchanged.
    NotObserved,
}

/// Per-monitor-loop driver owning the active `ScreenChangeSource` lifecycle.
pub(in crate::scheduler::loops) struct MonitorChangeSource {
    runtime: Option<Arc<ScreenChangeRuntime>>,
    source: Option<ScreenChangeSource>,
}

impl MonitorChangeSource {
    pub(in crate::scheduler::loops) fn new(runtime: Option<Arc<ScreenChangeRuntime>>) -> Self {
        Self {
            runtime,
            source: None,
        }
    }

    /// Release any active OS listener immediately (e.g. pause, privacy mode,
    /// consent revocation, or closed capture cache).
    pub(in crate::scheduler::loops) fn reset(&mut self) {
        self.source = None;
    }

    #[cfg(test)]
    pub(super) fn selected_source(&self) -> Option<&ScreenChangeSource> {
        self.source.as_ref()
    }

    /// Reconcile the active source against the tick's capture-cache decision
    /// and observe OS change regions off the async worker thread when open.
    pub(in crate::scheduler::loops) async fn observe_tick(
        &mut self,
        decision: CaptureCacheDecision,
    ) -> ScreenChangeObservation {
        if !decision.proceed {
            self.reset();
            return ScreenChangeObservation::Closed;
        }
        if !decision.preserve {
            self.reset();
        }
        let Some(runtime) = self.runtime.clone() else {
            return ScreenChangeObservation::Closed;
        };
        if matches!(self.source, Some(ScreenChangeSource::CaptureComparison)) {
            return ScreenChangeObservation::CaptureComparison;
        }
        let current = self.source.take();
        match tokio::task::spawn_blocking(move || step_source(&runtime, current)).await {
            Ok((next_source, observation)) => {
                self.source = next_source;
                observation
            }
            Err(error) => {
                tracing::warn!(%error, "screen change source task panicked");
                ScreenChangeObservation::NotObserved
            }
        }
    }
}

fn step_source(
    runtime: &ScreenChangeRuntime,
    current: Option<ScreenChangeSource>,
) -> (Option<ScreenChangeSource>, ScreenChangeObservation) {
    let source = match current {
        Some(ScreenChangeSource::CaptureComparison) => {
            return (
                Some(ScreenChangeSource::CaptureComparison),
                ScreenChangeObservation::CaptureComparison,
            );
        }
        Some(ScreenChangeSource::Regions(regions)) => regions,
        None => match runtime.open_source() {
            OpenedChangeSource::Regions(regions) => regions,
            OpenedChangeSource::UnsupportedFallback => {
                return (
                    Some(ScreenChangeSource::CaptureComparison),
                    ScreenChangeObservation::CaptureComparison,
                );
            }
            OpenedChangeSource::AuthorizationFallback => {
                return (None, ScreenChangeObservation::CaptureComparison);
            }
        },
    };
    match source.take() {
        Ok(regions) => (
            Some(ScreenChangeSource::Regions(source)),
            ScreenChangeObservation::Observed(regions),
        ),
        Err(error) => {
            tracing::debug!(%error, "OS change source not observed; releasing listener");
            (None, ScreenChangeObservation::NotObserved)
        }
    }
}

#[cfg(test)]
mod tests;
