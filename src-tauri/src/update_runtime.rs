use maekon_core::config::UpdateConfig;
use maekon_web::update_control::{UpdateAction, UpdateControl};
use tokio::runtime::Handle;

use crate::update_coordinator;

pub(crate) struct UpdateRuntimeBundle {
    pub(crate) update_control: UpdateControl,
    pub(crate) update_action_tx: tokio::sync::mpsc::UnboundedSender<UpdateAction>,
}

pub(crate) struct UpdateRuntimeBuilder<'a> {
    config: &'a UpdateConfig,
    runtime_handle: &'a Handle,
    offline_mode: bool,
}

impl<'a> UpdateRuntimeBuilder<'a> {
    pub(crate) fn new(config: &'a UpdateConfig, runtime_handle: &'a Handle) -> Self {
        Self {
            config,
            runtime_handle,
            offline_mode: false,
        }
    }

    pub(crate) fn with_offline_mode(mut self, offline_mode: bool) -> Self {
        self.offline_mode = offline_mode;
        self
    }

    pub(crate) fn build_and_spawn(&self) -> UpdateRuntimeBundle {
        let mut config = self.config.clone();
        // `integrity_guard::run_preflight` skips the signature policy in offline mode
        // because no update is fetched there. This is what keeps that true.
        config.enabled &= !self.offline_mode;
        let runtime_auto_update = config.auto_install;
        let (update_action_tx, update_action_rx) =
            tokio::sync::mpsc::unbounded_channel::<UpdateAction>();
        let update_control = UpdateControl::new(
            update_action_tx.clone(),
            update_coordinator::initial_status(&config, runtime_auto_update),
        );

        if config.enabled {
            let update_state = update_control.state.clone();
            let update_status_tx = Some(update_control.event_tx.clone());
            self.runtime_handle.spawn(async move {
                update_coordinator::run_update_coordinator(
                    config,
                    update_state,
                    update_action_rx,
                    update_status_tx,
                    runtime_auto_update,
                )
                .await;
            });
        }

        UpdateRuntimeBundle {
            update_control,
            update_action_tx,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updates_are_checked_only_when_enabled_and_online() {
        // Nothing drives this runtime, so a coordinator that starts sends no request.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        for (enabled, offline_mode, starts) in [
            (true, false, true),
            (true, true, false),
            (false, false, false),
            (false, true, false),
        ] {
            let config = UpdateConfig {
                enabled,
                ..UpdateConfig::default()
            };
            let bundle = UpdateRuntimeBuilder::new(&config, runtime.handle())
                .with_offline_mode(offline_mode)
                .build_and_spawn();

            let status = bundle.update_control.state.blocking_read();
            assert_eq!(status.enabled, starts, "{enabled} {offline_mode}");
            // Without a coordinator nobody is left to receive "check now".
            let received = !bundle.update_action_tx.is_closed();
            assert_eq!(received, starts, "{enabled} {offline_mode}");
        }
    }

    #[test]
    fn update_runtime_uses_coordinator_as_single_startup_status_writer() {
        let source = include_str!("update_runtime.rs");
        let timeout_call = concat!("tokio::time", "::timeout");
        let direct_probe_call = concat!("check_for", "_updates(),");

        assert!(
            !source.contains(timeout_call) && !source.contains(direct_probe_call),
            "UpdateRuntimeBuilder must not run its own update probe; the coordinator is the single UpdateStatus writer"
        );
    }
}
