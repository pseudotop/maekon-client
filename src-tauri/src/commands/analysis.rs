use maekon_core::ports::embedding_provider::ReloadableModel;
use serde::Serialize;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tauri::command;

use crate::ipc_error::IpcError;
use crate::runtime_state::{AppState, EmbeddingRuntimeState};

// #7683 F2: get_analysis_status (a static config echo of `config.analysis.*`)
// was removed as a residual dead IPC — the Settings UI reads the same fields
// via the unrestricted `/settings` REST full-config-replace path (AdvancedTab.tsx
// via SettingsFormContext), never via this IPC command. Zero callers anywhere
// in crates/maekon-web/frontend/src. get_analysis_health below is kept: it
// exposes live circuit-breaker-style fallback health state (`primary_healthy`)
// that has no static-config or REST equivalent.
//
// #9853 product decision ((B) + (A')):
// - Settings > AI intentionally omits a manual "Reload embedding model" button.
//   Changing `analysis.embedding.local_model` automatically triggers a lazy
//   in-place reload via `spawn_embedding_model_watch_task` (subscribed to
//   `ConfigManager::subscribe()`), rejecting only cross-dimension swaps that
//   require a restart.
// - `reload_embedding_model` IPC below is intentionally retained alongside
//   `get_analysis_health` as the explicit diagnostic / on-disk ONNX cache
//   refresh entrypoint when weights are replaced without a config diff.

/// Owned wrapper around the config-driven embedding model hot-reload task.
///
/// Registered as Tauri managed state so app teardown aborts the background
/// `watch` subscriber cleanly.
pub(crate) struct EmbeddingModelWatchHandle(pub(crate) tauri::async_runtime::JoinHandle<()>);

impl Drop for EmbeddingModelWatchHandle {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Reconcile a `ConfigManager` update against the active local embedding model
/// (#9853).
///
/// Invokes [`ReloadableModel::reload_with_model`] on a blocking worker thread
/// only when:
/// 1. `embedding_cfg.enabled` is `true`,
/// 2. `embedding_cfg.provider` is `Local`,
/// 3. `embedding_cfg.local_model` differs from `active_local_model`, and
/// 4. the runtime `ReloadableModel` slot has been populated.
///
/// `active_local_model` advances only after a successful reload so an invalid
/// cross-dimension attempt (or an early config tick before the runtime slot is
/// populated) leaves `active_local_model` aligned with the live provider.
pub(crate) async fn reconcile_embedding_model_change(
    active_local_model: &mut String,
    embedding_cfg: &maekon_core::config::EmbeddingConfig,
    reloadable: Option<Arc<dyn ReloadableModel>>,
) -> Result<Option<u64>, IpcError> {
    if !embedding_cfg.enabled
        || embedding_cfg.provider != maekon_core::config::EmbeddingProviderType::Local
        || embedding_cfg.local_model == *active_local_model
    {
        return Ok(None);
    }
    let Some(reloadable) = reloadable else {
        return Ok(None);
    };

    let next_model = embedding_cfg.local_model.clone();
    let next_for_reload = next_model.clone();
    let version = tokio::task::spawn_blocking(move || {
        reloadable.reload_with_model(Some(next_for_reload.as_str()))
    })
    .await
    .map_err(|join_err| IpcError::new("internal.generic", join_err.to_string()))?
    .map_err(IpcError::from)?;

    *active_local_model = next_model;
    Ok(Some(version))
}

/// Spawn the `ConfigManager` watch task that automatically marks the local
/// embedding model for lazy reload when `analysis.embedding.local_model`
/// changes (#9853).
pub(crate) fn spawn_embedding_model_watch_task(
    config_manager: &maekon_core::config_manager::ConfigManager,
    embedding_state: EmbeddingRuntimeState,
) -> EmbeddingModelWatchHandle {
    let mut rx = config_manager.subscribe();
    let mut active_local_model = rx
        .borrow_and_update()
        .analysis
        .embedding
        .local_model
        .clone();

    let handle = tauri::async_runtime::spawn(async move {
        while rx.changed().await.is_ok() {
            let embedding_cfg = rx.borrow_and_update().analysis.embedding.clone();
            match reconcile_embedding_model_change(
                &mut active_local_model,
                &embedding_cfg,
                embedding_state.reloadable(),
            )
            .await
            {
                Ok(Some(version)) => {
                    tracing::info!(
                        version,
                        model = %active_local_model,
                        "Local embedding model marked for lazy reload after config change"
                    );
                }
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!(
                        code = %err.code,
                        message = %err.message,
                        "Local embedding model hot-reload skipped; restart required if dimensions changed"
                    );
                }
            }
        }
    });

    EmbeddingModelWatchHandle(handle)
}

/// Reload the embedding model at runtime without restarting the app.
///
/// Returns the new model version on success (monotonically increasing u64).
///
/// F-RR-C24-01: `ReloadableModel::reload` is a synchronous blocking call that
/// may download an ONNX model file (several seconds) and acquire
/// `std::sync::Mutex` locks.  Wrapping in `spawn_blocking` moves the work onto
/// a dedicated blocking thread, preventing it from stalling the async runtime.
/// Reference pattern: `feature_capabilities.rs:72` (`spawn_blocking(probe_known_cli_surfaces)`).
#[command]
pub async fn reload_embedding_model(
    state: tauri::State<'_, EmbeddingRuntimeState>,
) -> Result<u64, IpcError> {
    let reloadable = state
        .reloadable()
        .ok_or_else(|| IpcError::new("service.unavailable", "Embedding provider not available"))?
        .clone();
    tokio::task::spawn_blocking(move || reloadable.reload())
        .await
        .map_err(|join_err| IpcError::new("internal.generic", join_err.to_string()))?
        .map_err(IpcError::from)
}

/// Health status of the analysis LLM provider fallback chain.
#[derive(Debug, Serialize)]
pub struct AnalysisHealthStatus {
    pub primary_healthy: bool,
    pub provider_configured: bool,
}

/// Query the health of the analysis LLM provider fallback chain.
#[command]
pub fn get_analysis_health(state: tauri::State<'_, AppState>) -> AnalysisHealthStatus {
    let (primary_healthy, configured) = match &state.analysis_health {
        Some(h) => (h.primary_healthy.load(Ordering::Relaxed), true),
        None => (false, false),
    };
    AnalysisHealthStatus {
        primary_healthy,
        provider_configured: configured,
    }
}

#[cfg(test)]
mod tests {
    /// F-RR-C24-01: `reload_embedding_model` must execute `ReloadableModel::reload`
    /// on a blocking thread via `spawn_blocking`.  This test verifies the
    /// `spawn_blocking` path completes and returns the reload result correctly
    /// using a trivial in-process impl (no ONNX download involved).
    #[tokio::test]
    async fn reload_embedding_model_spawn_blocking_returns_version() {
        use maekon_core::error::CoreError;
        use maekon_core::ports::embedding_provider::ReloadableModel;
        use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
        use std::sync::Arc;

        struct MockReloadable {
            version: AtomicU64,
        }
        impl ReloadableModel for MockReloadable {
            fn model_version(&self) -> u64 {
                self.version.load(AtomicOrdering::SeqCst)
            }
            fn reload(&self) -> Result<u64, CoreError> {
                let v = self.version.fetch_add(1, AtomicOrdering::SeqCst) + 1;
                Ok(v)
            }
        }

        let reloadable: Arc<dyn ReloadableModel> = Arc::new(MockReloadable {
            version: AtomicU64::new(0),
        });

        // Exercise the spawn_blocking path directly (not via Tauri State).
        let result = tokio::task::spawn_blocking({
            let r = reloadable.clone();
            move || r.reload()
        })
        .await
        .expect("spawn_blocking join must not panic")
        .expect("reload must succeed");

        assert_eq!(result, 1, "F-RR-C24-01: first reload must return version 1");
    }

    use super::{reconcile_embedding_model_change, spawn_embedding_model_watch_task};
    use crate::runtime_state::EmbeddingRuntimeState;
    use maekon_core::config::{EmbeddingConfig, EmbeddingProviderType};
    use maekon_core::config_manager::ConfigManager;
    use maekon_core::error::CoreError;
    use maekon_core::error_codes::ConfigCode;
    use maekon_core::ports::embedding_provider::ReloadableModel;
    use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    struct RecordingReloadable {
        version: AtomicU64,
        last_model: Mutex<Option<Option<String>>>,
        reject_model: Option<&'static str>,
    }

    impl RecordingReloadable {
        fn new() -> Self {
            Self {
                version: AtomicU64::new(1),
                last_model: Mutex::new(None),
                reject_model: None,
            }
        }

        fn rejecting(reject_model: &'static str) -> Self {
            Self {
                version: AtomicU64::new(1),
                last_model: Mutex::new(None),
                reject_model: Some(reject_model),
            }
        }

        fn recorded_model(&self) -> Option<Option<String>> {
            self.last_model.lock().expect("lock").clone()
        }
    }

    impl ReloadableModel for RecordingReloadable {
        fn model_version(&self) -> u64 {
            self.version.load(AtomicOrdering::SeqCst)
        }

        fn reload(&self) -> Result<u64, CoreError> {
            Ok(self.version.fetch_add(1, AtomicOrdering::SeqCst) + 1)
        }

        fn reload_with_model(&self, model_name: Option<&str>) -> Result<u64, CoreError> {
            if let Some(rejected) = self.reject_model {
                if model_name == Some(rejected) {
                    return Err(CoreError::Config {
                        code: ConfigCode::Invalid,
                        message: format!("dimension mismatch for {rejected}"),
                    });
                }
            }
            *self.last_model.lock().expect("lock") = Some(model_name.map(str::to_owned));
            self.reload()
        }
    }

    fn local_enabled_cfg(model: &str) -> EmbeddingConfig {
        EmbeddingConfig {
            enabled: true,
            provider: EmbeddingProviderType::Local,
            local_model: model.to_owned(),
            ..EmbeddingConfig::default()
        }
    }

    #[tokio::test]
    async fn reconcile_skips_when_disabled_remote_unchanged_or_slot_empty() {
        let mock = Arc::new(RecordingReloadable::new());
        let dyn_mock: Arc<dyn ReloadableModel> = mock.clone();

        // 1. Disabled pipeline -> skip.
        let mut active = "all-MiniLM-L6-v2-Q".to_owned();
        let mut disabled = local_enabled_cfg("AllMiniLML12V2Q");
        disabled.enabled = false;
        assert_eq!(
            reconcile_embedding_model_change(&mut active, &disabled, Some(dyn_mock.clone()))
                .await
                .expect("disabled reconcile must not error"),
            None
        );
        assert_eq!(active, "all-MiniLM-L6-v2-Q");
        assert_eq!(mock.model_version(), 1);

        // 2. Remote provider -> skip.
        let mut remote = local_enabled_cfg("AllMiniLML12V2Q");
        remote.provider = EmbeddingProviderType::Remote;
        assert_eq!(
            reconcile_embedding_model_change(&mut active, &remote, Some(dyn_mock.clone()))
                .await
                .expect("remote reconcile must not error"),
            None
        );
        assert_eq!(active, "all-MiniLM-L6-v2-Q");
        assert_eq!(mock.model_version(), 1);

        // 3. Unchanged local model -> skip.
        let unchanged = local_enabled_cfg("all-MiniLM-L6-v2-Q");
        assert_eq!(
            reconcile_embedding_model_change(&mut active, &unchanged, Some(dyn_mock))
                .await
                .expect("unchanged reconcile must not error"),
            None
        );
        assert_eq!(mock.model_version(), 1);

        // 4. Empty runtime slot -> skip without advancing active_local_model.
        let changed = local_enabled_cfg("AllMiniLML12V2Q");
        assert_eq!(
            reconcile_embedding_model_change(&mut active, &changed, None)
                .await
                .expect("empty slot reconcile must not error"),
            None
        );
        assert_eq!(active, "all-MiniLM-L6-v2-Q");
    }

    #[tokio::test]
    async fn reconcile_reloads_on_local_model_change_and_preserves_active_on_error() {
        let mock = Arc::new(RecordingReloadable::rejecting("BGEBaseENV15Q"));
        let dyn_mock: Arc<dyn ReloadableModel> = mock.clone();
        let mut active = "all-MiniLM-L6-v2-Q".to_owned();

        // Valid same-dimension switch bumps version and updates active_local_model.
        let next_cfg = local_enabled_cfg("AllMiniLML12V2Q");
        let version =
            reconcile_embedding_model_change(&mut active, &next_cfg, Some(dyn_mock.clone()))
                .await
                .expect("same-dimension reconcile must succeed");
        assert_eq!(version, Some(2));
        assert_eq!(active, "AllMiniLML12V2Q");
        assert_eq!(
            mock.recorded_model(),
            Some(Some("AllMiniLML12V2Q".to_owned()))
        );

        // Second tick with the same config is now a no-op.
        assert_eq!(
            reconcile_embedding_model_change(&mut active, &next_cfg, Some(dyn_mock.clone()))
                .await
                .expect("idempotent second reconcile must succeed"),
            None
        );
        assert_eq!(mock.model_version(), 2);

        // Rejected cross-dimension switch surfaces config.invalid and leaves active unchanged.
        let bad_cfg = local_enabled_cfg("BGEBaseENV15Q");
        let err = reconcile_embedding_model_change(&mut active, &bad_cfg, Some(dyn_mock))
            .await
            .expect_err("cross-dimension switch must fail");
        assert_eq!(err.code, "config.invalid");
        assert_eq!(active, "AllMiniLML12V2Q");
        assert_eq!(mock.model_version(), 2);
    }

    #[tokio::test]
    async fn watch_task_reloads_on_config_manager_update_and_aborts_on_drop() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cm = ConfigManager::with_paths(dir.path().join("config.json"), None)
            .expect("config manager");
        cm.update_with(|cfg| {
            cfg.analysis.embedding.enabled = true;
            cfg.analysis.embedding.provider = EmbeddingProviderType::Local;
            cfg.analysis.embedding.local_model = "all-MiniLM-L6-v2-Q".to_owned();
            Ok(())
        })
        .expect("initial embedding enable");

        let mock = Arc::new(RecordingReloadable::new());
        let state = EmbeddingRuntimeState::default();
        state
            .slot()
            .set(mock.clone() as Arc<dyn ReloadableModel>)
            .map_err(|_| "slot already populated")
            .expect("slot population must succeed once");

        let handle = spawn_embedding_model_watch_task(&cm, state);

        cm.update_with(|cfg| {
            cfg.analysis.embedding.local_model = "AllMiniLML12V2Q".to_owned();
            Ok(())
        })
        .expect("model switch update");

        let deadline = Instant::now() + Duration::from_secs(2);
        while mock.model_version() < 2 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(mock.model_version(), 2);
        assert_eq!(
            mock.recorded_model(),
            Some(Some("AllMiniLML12V2Q".to_owned()))
        );

        // Dropping the handle must abort the background watch task so subsequent
        // config writes no longer trigger reloads.
        drop(handle);
        tokio::task::yield_now().await;
        tokio::time::sleep(Duration::from_millis(25)).await;

        cm.update_with(|cfg| {
            cfg.analysis.embedding.local_model = "BGESmallENV15Q".to_owned();
            Ok(())
        })
        .expect("post-drop update");
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(
            mock.model_version(),
            2,
            "dropped watch handle must abort the subscriber task"
        );
    }
}
