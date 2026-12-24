//! ACP execution modes Maekon may apply from saved settings (#14325).
//!
//! ACP agents name their modes freely, and some of them let the agent edit
//! files or run commands without asking first (`bypassPermissions`,
//! `acceptEdits`, `yolo`, `autoEdit`, `full-access`, ...). The approval bridge
//! in [`crate::acp_approval`] only sees the actions an agent asks about, so a
//! mode saved in Settings must be one that keeps asking.
//!
//! The check is an allowlist: a mode id Maekon does not know is refused, not
//! guessed at. Refusing a mode only leaves the agent in its own default mode.

use crate::ports::acp_discovery::{AcpConfigOption, AcpSurfaceDiscovery};

/// Mode ids that keep the agent asking before it edits files or runs
/// commands: the agent default, plan only, ask, and read only.
const APPROVAL_KEEPING_MODES: [&str; 4] = ["default", "plan", "ask", "read-only"];

/// The ACP `configOptions` id and category that carry the execution mode.
const MODE_OPTION: &str = "mode";

/// Whether Maekon may apply the ACP mode `mode_id` for the user.
#[must_use]
pub fn keeps_approvals(mode_id: &str) -> bool {
    let mode_id = mode_id.trim();
    APPROVAL_KEEPING_MODES
        .iter()
        .any(|mode| mode.eq_ignore_ascii_case(mode_id))
}

/// The saved mode a new session applies: `None` when nothing usable is saved
/// or [`keeps_approvals`] refuses it.
#[must_use]
pub fn mode_to_apply(saved: Option<&str>) -> Option<&str> {
    saved.map(str::trim).filter(|mode| keeps_approvals(mode))
}

/// Drops every mode [`keeps_approvals`] refuses from a discovery result, so a
/// settings screen only offers modes a session would apply. A refused current
/// mode is cleared as well, so the screen never preselects it.
pub fn retain_approval_keeping_modes(discovery: &mut AcpSurfaceDiscovery) {
    discovery
        .available_modes
        .retain(|mode| keeps_approvals(&mode.id));
    if !discovery
        .current_mode_id
        .as_deref()
        .is_some_and(keeps_approvals)
    {
        discovery.current_mode_id = None;
    }
    for option in discovery
        .config_options
        .iter_mut()
        .filter(|option| is_mode_option(option))
    {
        option.options.retain(|value| keeps_approvals(&value.value));
        if !option.current_value.as_deref().is_some_and(keeps_approvals) {
            option.current_value = None;
        }
    }
}

fn is_mode_option(option: &AcpConfigOption) -> bool {
    option.id == MODE_OPTION || option.category.as_deref() == Some(MODE_OPTION)
}

#[cfg(test)]
#[path = "acp_mode_policy_tests.rs"]
mod tests;
