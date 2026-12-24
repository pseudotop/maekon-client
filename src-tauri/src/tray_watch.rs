/// Tray tooltip and runtime capture/audio privacy reconciliation via
/// `ConfigManager::subscribe`.
///
/// Spawns a background async task that watches the whole-config `watch` channel:
/// - updates the tray tooltip whenever `tracking_schedule` changes;
/// - reconciles active audio capture (VAD + Push-to-Talk) immediately whenever
///   any audio-gate config input changes (`audio.enabled`, `vision.privacy_mode`,
///   `schedule`, `tracking_schedule`);
/// - reconciles capture indicator/status/tray/observer surfaces whenever any
///   screen-capture gate config input changes (`vision.capture_enabled`,
///   `vision.privacy_mode`, `schedule`, `tracking_schedule`).
///
/// Per CONS-PI12: `tray.rs` stays sync. The `tokio::spawn` lives here, wired
/// from `setup.rs` (the composition root) after `setup_tray` returns.
///
/// Watch coalescence is accepted as non-goal per CONS-PM01 / spec §3.7a:
/// rapid enable->disable->enable mutations within a single tick may coalesce.
use maekon_core::config::{AppConfig, TrackingScheduleConfig};
use maekon_core::config_manager::ConfigManager;
use std::future::Future;
use std::sync::Arc;
use tauri::{AppHandle, Runtime};
use tracing::{debug, warn};

/// Owned wrapper around the tray-watch task `JoinHandle`.
///
/// Stored as Tauri managed state so that `main.rs` shutdown code can call
/// `abort()` cleanly on app exit.
pub(crate) struct TrayWatchHandle(pub(crate) tauri::async_runtime::JoinHandle<()>);

impl Drop for TrayWatchHandle {
    fn drop(&mut self) {
        // Best-effort abort on drop; task is also aborted explicitly in the
        // RunEvent::Exit handler in main.rs.
        self.0.abort();
    }
}

/// Pure predicate: should the tray tooltip be updated?
///
/// Returns `true` when the new `tracking_schedule` sub-section differs from
/// the previous one. Extracted as a named function so unit tests can exercise
/// the diff logic without any async machinery.
///
/// A.18 will extend this predicate to also check
/// `notification.tracking_schedule_enabled`.
pub(crate) fn tray_diff_detects_tracking_schedule_change(
    prev: &TrackingScheduleConfig,
    next: &TrackingScheduleConfig,
) -> bool {
    prev != next
}

fn shared_privacy_gate_config_changed(prev: &AppConfig, next: &AppConfig) -> bool {
    (
        prev.vision.privacy_mode,
        prev.schedule.active_hours_enabled,
        prev.schedule.active_start_hour,
        prev.schedule.active_end_hour,
        &prev.schedule.active_days,
        prev.schedule.pause_on_battery_saver,
        &prev.tracking_schedule,
    ) != (
        next.vision.privacy_mode,
        next.schedule.active_hours_enabled,
        next.schedule.active_start_hour,
        next.schedule.active_end_hour,
        &next.schedule.active_days,
        next.schedule.pause_on_battery_saver,
        &next.tracking_schedule,
    )
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ConfigWatchActions {
    pub(crate) update_tray_tooltip: bool,
    pub(crate) reconcile_audio_privacy: bool,
    pub(crate) reconcile_capture_surfaces: bool,
}

/// Pure diff classifier for whole-config watch notifications (#13865).
pub(crate) fn classify_config_watch_actions(
    prev: &AppConfig,
    next: &AppConfig,
) -> ConfigWatchActions {
    let shared_changed = shared_privacy_gate_config_changed(prev, next);
    ConfigWatchActions {
        update_tray_tooltip: tray_diff_detects_tracking_schedule_change(
            &prev.tracking_schedule,
            &next.tracking_schedule,
        ),
        reconcile_audio_privacy: prev.audio.enabled != next.audio.enabled || shared_changed,
        reconcile_capture_surfaces: prev.vision.capture_enabled != next.vision.capture_enabled
            || shared_changed,
    }
}

async fn drive_config_watch<F, Fut>(
    mut rx: tokio::sync::watch::Receiver<Arc<AppConfig>>,
    mut last_cfg: Arc<AppConfig>,
    mut on_change: F,
) where
    F: FnMut(Arc<AppConfig>, ConfigWatchActions) -> Fut,
    Fut: Future<Output = ()>,
{
    while rx.changed().await.is_ok() {
        let cfg = rx.borrow_and_update().clone();
        let actions = classify_config_watch_actions(&last_cfg, &cfg);
        last_cfg = cfg.clone();
        if actions != ConfigWatchActions::default() {
            on_change(cfg, actions).await;
        }
    }
    warn!("tray watch: config channel closed, task exiting");
}

// Reconciling live Tauri windows, tray icons, and managed states requires a
// live desktop runtime host unavailable to headless mutation runners. The diff
// classification, audio teardown, and live gate evaluation are mutation-tested
// directly in unit tests.
#[mutants::skip]
async fn reconcile_tauri_capture_surfaces(app_handle: &AppHandle) {
    use std::sync::atomic::Ordering;
    use tauri::Manager;

    crate::magic_overlay::reconcile_capture_indicator(app_handle);
    if let Some(app_state) = app_handle.try_state::<crate::runtime_state::AppState>() {
        crate::commands::capture_status::emit_current_capture_status(app_handle, &app_state);
        let paused = app_state.capture_paused.load(Ordering::Relaxed);
        let indicator_visible = app_state.indicator_visible.load(Ordering::Relaxed);
        if let Err(e) = crate::tray::sync_tray_state(app_handle, paused, indicator_visible) {
            debug!("tray watch: sync_tray_state failed: {e}");
        }
        if !crate::magic_overlay::effective_capture_permitted(&app_state, paused) {
            crate::commands::capture::stop_ax_focus_observer_if_running();
            if let Some(detection) =
                app_handle.try_state::<crate::runtime_state::DetectionRuntimeState>()
            {
                if detection.is_active() {
                    detection.set_active(false);
                    if let Some(overlay) = detection.overlay() {
                        overlay.clear_detection_scene().await;
                        overlay.set_interactive(false);
                    }
                }
            }
        }
    }
}

/// Build the tray tooltip string for the current `tracking_schedule` config.
///
/// When the schedule is enabled and has at least one window, the tooltip shows
/// the schedule status ("Tracking Schedule Active"). Otherwise it shows the
/// default app name.
///
/// Q7 / CONS-M12 resolution: reuses Paused icon label wording.
fn build_tray_tooltip(cfg: &TrackingScheduleConfig) -> String {
    if cfg.enabled && !cfg.windows.is_empty() {
        "Maekon - Tracking Schedule Active".to_string()
    } else {
        "Maekon".to_string()
    }
}

/// Apply a tooltip update to the main-tray icon.
fn apply_tray_tooltip<R: Runtime>(app: &AppHandle<R>, tooltip: &str) {
    #[cfg(any(not(target_os = "linux"), feature = "app-tray"))]
    if let Some(tray) = app.tray_by_id("main-tray") {
        if let Err(e) = tray.set_tooltip(Some(tooltip)) {
            debug!("tray tooltip update failed: {e}");
        }
    }
    // Linux without `app-tray`: no tray icon exists to retitle.
    #[cfg(all(target_os = "linux", not(feature = "app-tray")))]
    let _ = (app, tooltip);
}

/// Spawn the tray-watch async task.
///
/// Captures:
/// - `config_manager` — subscribes to whole-config changes.
/// - `app_handle` — used to reach the tray icon.
///
/// Returns a `TrayWatchHandle` wrapping the `JoinHandle`. The caller registers
/// it as Tauri managed state for lifetime management.
#[mutants::skip]
pub(crate) fn spawn_tray_watch_task(
    config_manager: &ConfigManager,
    app_handle: AppHandle,
) -> TrayWatchHandle {
    use tauri::Manager;

    let rx = config_manager.subscribe();
    let initial_cfg = config_manager.snapshot();

    let handle = tauri::async_runtime::spawn(async move {
        drive_config_watch(rx, initial_cfg, move |cfg, actions| {
            let app_handle = app_handle.clone();
            async move {
                if actions.update_tray_tooltip {
                    let tooltip = build_tray_tooltip(&cfg.tracking_schedule);
                    apply_tray_tooltip(&app_handle, &tooltip);
                    debug!(
                        enabled = cfg.tracking_schedule.enabled,
                        windows = cfg.tracking_schedule.windows.len(),
                        "tray watch: tracking_schedule changed, tooltip updated"
                    );
                }
                if actions.reconcile_audio_privacy {
                    if let Some(audio) =
                        app_handle.try_state::<crate::runtime_state::AudioRuntimeState>()
                    {
                        crate::commands::audio::reconcile_audio_privacy_gate(&audio);
                    }
                }
                if actions.reconcile_capture_surfaces {
                    reconcile_tauri_capture_surfaces(&app_handle).await;
                }
            }
        })
        .await;
    });

    TrayWatchHandle(handle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use maekon_core::config::TrackingWindow;

    fn make_window() -> TrackingWindow {
        TrackingWindow {
            start: "09:00".to_string(),
            end: "17:00".to_string(),
            days_of_week: vec![],
            label: String::new(),
        }
    }

    fn disabled_cfg() -> TrackingScheduleConfig {
        TrackingScheduleConfig::default()
    }

    fn enabled_cfg_with_window() -> TrackingScheduleConfig {
        TrackingScheduleConfig {
            enabled: true,
            windows: vec![make_window()],
            timezone: "Local".to_string(),
        }
    }

    /// tray_diff_detects_tracking_schedule_change: identical configs → no update.
    #[test]
    fn tray_diff_detects_tracking_schedule_change_same_config_no_update() {
        let cfg = disabled_cfg();
        assert!(
            !tray_diff_detects_tracking_schedule_change(&cfg, &cfg.clone()),
            "identical configs must not trigger a tray update"
        );
    }

    /// tray_diff_detects_tracking_schedule_change: enabled toggle → triggers update.
    #[test]
    fn tray_diff_detects_tracking_schedule_change_enabled_toggle_triggers_update() {
        let prev = disabled_cfg();
        let next = TrackingScheduleConfig {
            enabled: true,
            ..disabled_cfg()
        };
        assert!(
            tray_diff_detects_tracking_schedule_change(&prev, &next),
            "toggling enabled=true must trigger a tray update"
        );
    }

    /// tray_diff_detects_tracking_schedule_change: adding a window → triggers update.
    #[test]
    fn tray_diff_detects_tracking_schedule_change_window_added_triggers_update() {
        let prev = disabled_cfg();
        let next = enabled_cfg_with_window();
        assert!(
            tray_diff_detects_tracking_schedule_change(&prev, &next),
            "adding a tracking window must trigger a tray update"
        );
    }

    /// tray_diff_detects_tracking_schedule_change: enabled=true → disabled=false (reverse).
    #[test]
    fn tray_diff_detects_tracking_schedule_change_disable_triggers_update() {
        let prev = enabled_cfg_with_window();
        let next = disabled_cfg();
        assert!(
            tray_diff_detects_tracking_schedule_change(&prev, &next),
            "disabling an active schedule must trigger a tray update"
        );
    }

    /// build_tray_tooltip: disabled schedule -> default "Maekon" tooltip.
    #[test]
    fn build_tray_tooltip_disabled_returns_default() {
        let cfg = disabled_cfg();
        assert_eq!(build_tray_tooltip(&cfg), "Maekon");
    }

    /// build_tray_tooltip: enabled with window → active schedule tooltip.
    #[test]
    fn build_tray_tooltip_enabled_with_window_returns_active_label() {
        let cfg = enabled_cfg_with_window();
        let tooltip = build_tray_tooltip(&cfg);
        assert!(
            tooltip.contains("Tracking Schedule Active"),
            "active schedule tooltip must mention 'Tracking Schedule Active', got: {tooltip}"
        );
    }

    /// build_tray_tooltip: enabled=true but no windows → still returns default.
    #[test]
    fn build_tray_tooltip_enabled_no_windows_returns_default() {
        let cfg = TrackingScheduleConfig {
            enabled: true,
            windows: vec![],
            timezone: "Local".to_string(),
        };
        assert_eq!(
            build_tray_tooltip(&cfg),
            "Maekon",
            "enabled with no windows should still return default tooltip"
        );
    }

    #[test]
    fn classify_config_watch_actions_distinguishes_privacy_capture_audio_and_unrelated_changes() {
        let base = AppConfig::default_config();
        assert_eq!(
            classify_config_watch_actions(&base, &base),
            ConfigWatchActions {
                update_tray_tooltip: false,
                reconcile_audio_privacy: false,
                reconcile_capture_surfaces: false,
            }
        );

        let mut unrelated = base.clone();
        unrelated.notification.enabled = !base.notification.enabled;
        assert_eq!(
            classify_config_watch_actions(&base, &unrelated),
            ConfigWatchActions {
                update_tray_tooltip: false,
                reconcile_audio_privacy: false,
                reconcile_capture_surfaces: false,
            }
        );

        let mut privacy = base.clone();
        privacy.vision.privacy_mode = true;
        assert_eq!(
            classify_config_watch_actions(&base, &privacy),
            ConfigWatchActions {
                update_tray_tooltip: false,
                reconcile_audio_privacy: true,
                reconcile_capture_surfaces: true,
            }
        );

        let mut screen_only = base.clone();
        screen_only.vision.capture_enabled = !base.vision.capture_enabled;
        assert_eq!(
            classify_config_watch_actions(&base, &screen_only),
            ConfigWatchActions {
                update_tray_tooltip: false,
                reconcile_audio_privacy: false,
                reconcile_capture_surfaces: true,
            }
        );

        let mut audio_only = base.clone();
        audio_only.audio.enabled = !base.audio.enabled;
        assert_eq!(
            classify_config_watch_actions(&base, &audio_only),
            ConfigWatchActions {
                update_tray_tooltip: false,
                reconcile_audio_privacy: true,
                reconcile_capture_surfaces: false,
            }
        );

        let mut ts = base.clone();
        ts.tracking_schedule = enabled_cfg_with_window();
        assert_eq!(
            classify_config_watch_actions(&base, &ts),
            ConfigWatchActions {
                update_tray_tooltip: true,
                reconcile_audio_privacy: true,
                reconcile_capture_surfaces: true,
            }
        );

        // Every schedule gate field triggers both audio and capture reconciliation.
        let schedule_mutations: [fn(&mut AppConfig); 5] = [
            |c| c.schedule.active_hours_enabled = !c.schedule.active_hours_enabled,
            |c| c.schedule.active_start_hour = 10,
            |c| c.schedule.active_end_hour = 19,
            |c| c.schedule.active_days.clear(),
            |c| c.schedule.pause_on_battery_saver = !c.schedule.pause_on_battery_saver,
        ];
        for mutate in schedule_mutations {
            let mut next = base.clone();
            mutate(&mut next);
            assert_eq!(
                classify_config_watch_actions(&base, &next),
                ConfigWatchActions {
                    update_tray_tooltip: false,
                    reconcile_audio_privacy: true,
                    reconcile_capture_surfaces: true,
                }
            );
        }
    }

    #[tokio::test]
    async fn drive_config_watch_tears_down_audio_and_syncs_surfaces_on_privacy_mode_update() {
        use crate::runtime_state::{AudioContext, AudioRuntimeState};
        use maekon_core::consent::{ConsentManager, ConsentPermissions};
        use maekon_core::error::CoreError;
        use maekon_core::models::audio::AudioBuffer;
        use maekon_core::ports::audio_capture::AudioCapturePort;
        use maekon_core::ports::consent_manager::ConsentManagerPort;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        struct RecordingPtt {
            capturing: AtomicBool,
            cancel_calls: AtomicUsize,
        }
        impl AudioCapturePort for RecordingPtt {
            fn start(&self) -> Result<(), CoreError> {
                self.capturing.store(true, Ordering::SeqCst);
                Ok(())
            }
            fn stop(&self) -> Result<AudioBuffer, CoreError> {
                self.capturing.store(false, Ordering::SeqCst);
                Ok(AudioBuffer::new(Vec::new()))
            }
            fn cancel_capture(&self) -> Result<(), CoreError> {
                self.cancel_calls.fetch_add(1, Ordering::SeqCst);
                self.capturing.store(false, Ordering::SeqCst);
                Ok(())
            }
            fn is_capturing(&self) -> bool {
                self.capturing.load(Ordering::SeqCst)
            }
        }

        let dir = tempfile::tempdir().expect("temp dir");
        let manager =
            ConfigManager::with_paths(dir.path().join("config.json"), None).expect("config mgr");
        manager
            .update_with(|c| {
                c.audio.enabled = true;
                Ok(())
            })
            .expect("enable audio");
        let cm = ConsentManager::new(dir.path().join("consent.json"));
        cm.grant_consent(
            ConsentPermissions {
                microphone: true,
                screen_capture: true,
                ..Default::default()
            },
            30,
        )
        .expect("grant consent");
        let ptt = Arc::new(RecordingPtt {
            capturing: AtomicBool::new(true),
            cancel_calls: AtomicUsize::new(0),
        });
        let audio_state = Arc::new(AudioRuntimeState::new(
            manager.clone(),
            Some(Arc::new(cm) as Arc<dyn ConsentManagerPort>),
            Arc::new(AtomicBool::new(false)),
            AudioContext {
                capture: Some(ptt.clone() as Arc<dyn AudioCapturePort>),
                synthetic_fixture: false,
                stt_engine: Arc::new(tokio::sync::RwLock::new(None)),
                model_downloader: None,
                model_dir: dir.path().join("models"),
                downloading: Arc::new(AtomicBool::new(false)),
                download_cancel: Arc::new(AtomicBool::new(false)),
                vad_state: Arc::new(parking_lot::Mutex::new("idle".into())),
            },
            None,
        ));

        let surface_syncs = Arc::new(AtomicUsize::new(0));
        let (done_tx, mut done_rx) = tokio::sync::mpsc::unbounded_channel::<ConfigWatchActions>();
        let rx = manager.subscribe();
        let initial = manager.snapshot();
        let audio_for_watch = audio_state.clone();
        let surface_for_watch = surface_syncs.clone();
        let watch_task = tokio::spawn(drive_config_watch(rx, initial, move |_cfg, actions| {
            let audio_state = audio_for_watch.clone();
            let surface_syncs = surface_for_watch.clone();
            let done_tx = done_tx.clone();
            async move {
                if actions.reconcile_audio_privacy {
                    crate::commands::audio::reconcile_audio_privacy_gate(&audio_state);
                }
                if actions.reconcile_capture_surfaces {
                    surface_syncs.fetch_add(1, Ordering::SeqCst);
                }
                let _ = done_tx.send(actions);
            }
        }));

        let regate_notified = audio_state.audio_regate().notified();
        manager
            .update_with(|c| {
                c.vision.privacy_mode = true;
                Ok(())
            })
            .expect("enable privacy mode");

        let observed = tokio::time::timeout(std::time::Duration::from_secs(2), done_rx.recv())
            .await
            .expect("watch must wake promptly")
            .expect("watch must emit actions");
        assert!(observed.reconcile_audio_privacy);
        assert!(observed.reconcile_capture_surfaces);
        tokio::time::timeout(std::time::Duration::from_secs(2), regate_notified)
            .await
            .expect("audio_regate must be notified immediately");
        assert_eq!(ptt.cancel_calls.load(Ordering::SeqCst), 1);
        assert!(!ptt.is_capturing());
        assert_eq!(surface_syncs.load(Ordering::SeqCst), 1);

        // Unrelated notification change must not trigger audio or surface reconcile.
        manager
            .update_with(|c| {
                c.notification.enabled = !c.notification.enabled;
                Ok(())
            })
            .expect("toggle unrelated notification setting");
        tokio::task::yield_now().await;
        assert_eq!(surface_syncs.load(Ordering::SeqCst), 1);

        // Disabling Privacy Mode triggers surface sync again without flipping capture_paused.
        manager
            .update_with(|c| {
                c.vision.privacy_mode = false;
                Ok(())
            })
            .expect("disable privacy mode");
        let released = tokio::time::timeout(std::time::Duration::from_secs(2), done_rx.recv())
            .await
            .expect("watch must observe privacy_mode release")
            .expect("watch must emit release actions");
        assert!(released.reconcile_capture_surfaces);
        assert_eq!(surface_syncs.load(Ordering::SeqCst), 2);
        assert!(!audio_state.capture_paused().load(Ordering::SeqCst));

        watch_task.abort();
    }
}
