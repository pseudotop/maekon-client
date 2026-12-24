//! macOS platform monitoring adapters (active window, zero-fork power/idle FFI,
//! and kernel memory-pressure / `phys_footprint` sensors).

mod active_window;
mod power_idle;
pub(crate) mod pressure;

#[cfg(test)]
mod tests;

pub(crate) use active_window::frontmost_via_cgwindowlist;
pub use active_window::{get_active_window_macos, visible_window_app_names};
pub use power_idle::{current_power_status_macos, get_idle_duration_macos, get_idle_time_macos};
pub(crate) use pressure::{collect_raw_host_pressure_macos, process_phys_footprint_macos};
