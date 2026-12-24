//! One window the user has chosen (#14442), under the same live policy as a capture.
//!
//! A capture fails when any visible window is excluded, because the picture shows them all.
//! Here only the chosen window is read, so only its own name and title count.

use std::sync::Arc;

use maekon_core::config::AppConfig;
use maekon_core::error::CoreError;
use maekon_core::ports::vision::{
    capture_denied, CaptureAccess, CaptureGuard, CapturePermit, CaptureWindow,
};

use super::{LiveState, PolicyBinding};
use crate::privacy::{sanitize_title_with_level, should_exclude_by_policy};

struct WindowGuard {
    state: Arc<LiveState>,
    policy: PolicyBinding,
    permission_epoch: u64,
    native_id: u64,
    pid: u32,
    app_name: String,
}

fn unavailable() -> CoreError {
    capture_denied("chosen window unavailable")
}

fn switchable(state: &LiveState) -> Result<Vec<CaptureWindow>, CoreError> {
    let windows = state.observer.switchable_windows();
    windows.map_err(|_| capture_denied("window list unavailable"))
}

/// Titles follow the consent and the filter that recorded titles follow. The exclusion
/// rules see the real one.
pub(super) fn choosable(state: &LiveState) -> Result<Vec<CaptureWindow>, CoreError> {
    let policy = state.bind_policy()?;
    state.permission_epoch()?;
    let mut windows = switchable(state)?;
    let permissions = state.check_policy(&policy)?;
    let privacy = &policy.config.privacy;
    windows.retain(|window| !should_exclude_by_policy(privacy, &window.app_name, &window.title));
    for window in &mut windows {
        window.title = if permissions.window_title_collection {
            sanitize_title_with_level(&window.title, privacy.pii_filter_level)
        } else {
            String::new()
        };
    }
    Ok(windows)
}

pub(super) fn authorize(
    state: &Arc<LiveState>,
    native_id: u64,
) -> Result<CapturePermit, CoreError> {
    let policy = state.bind_policy()?;
    let permission_epoch = state.permission_epoch()?;
    let mut windows = switchable(state)?.into_iter();
    let window = windows.find(|window| window.native_id == native_id);
    let window = window.ok_or_else(unavailable)?;
    let guard = WindowGuard {
        state: Arc::clone(state),
        policy,
        permission_epoch,
        native_id,
        pid: window.pid,
        app_name: window.app_name,
    };
    guard.check(CaptureAccess::CurrentScene)?;
    Ok(CapturePermit::new(Arc::new(guard)))
}

impl WindowGuard {
    fn unrevoked(&self) -> Result<(), CoreError> {
        self.state.check_policy(&self.policy)?;
        if self.state.permission_epoch()? != self.permission_epoch {
            return Err(capture_denied("native capture permission changed"));
        }
        Ok(())
    }

    fn still_allowed(&self) -> Result<(), CoreError> {
        let now = self.state.observer.window_now(self.native_id);
        let now = now.map_err(|_| unavailable())?;
        if now.pid != self.pid {
            return Err(unavailable());
        }
        // The title changes with the page, so a rule can cover the window at any time.
        let privacy = &self.policy.config.privacy;
        if should_exclude_by_policy(privacy, &self.app_name, &now.title) {
            return Err(capture_denied("chosen window excluded"));
        }
        Ok(())
    }
}

impl CaptureGuard for WindowGuard {
    fn check(&self, access: CaptureAccess) -> Result<(), CoreError> {
        match access {
            CaptureAccess::Retain => self.unrevoked(),
            CaptureAccess::CurrentScene => {
                self.unrevoked()?;
                self.still_allowed()?;
                // The window was asked outside the policy locks.
                self.unrevoked()
            }
            CaptureAccess::Acquire { .. } | CaptureAccess::Ocr | CaptureAccess::FullText => {
                Err(capture_denied("not covered by a window permit"))
            }
        }
    }

    fn config_snapshot(&self) -> Option<Arc<AppConfig>> {
        Some(Arc::clone(&self.policy.config))
    }
}

#[cfg(test)]
#[path = "window/tests.rs"]
mod tests;
