//! Re-exports [`LivePttController`] from `maekon-core` so audio adapters and
//! app composition roots share one port-driven push-to-talk orchestrator (#14446).

pub use maekon_core::services::live_ptt_controller::LivePttController;
