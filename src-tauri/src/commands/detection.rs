use serde::Serialize;
use std::sync::atomic::Ordering;
use tauri::State;
use tracing::{info, warn};

use crate::ipc_error::IpcError;
use crate::runtime_state::{AppState, DetectionRuntimeState};

/// Fail-closed capture gate for on-demand detection overlay scene analysis (#13865).
pub(crate) fn detection_capture_permitted(app_state: &AppState) -> Result<(), IpcError> {
    let paused = app_state.capture_paused.load(Ordering::Relaxed);
    if crate::magic_overlay::effective_capture_permitted(app_state, paused) {
        Ok(())
    } else if app_state.live_config().vision.privacy_mode {
        Err(IpcError::new(
            "permission.permission_denied",
            "Detection overlay blocked because Privacy Mode is active",
        ))
    } else {
        Err(IpcError::new(
            "permission.permission_denied",
            "Detection overlay blocked because screen capture is not permitted",
        ))
    }
}

#[derive(Debug, PartialEq, Eq)]
enum DetectionAnalysisOverlayAction {
    ShowScene,
    ClearAndClickThrough,
}

fn detection_overlay_action_for_result<T, E>(
    result: &Result<T, E>,
) -> DetectionAnalysisOverlayAction {
    match result {
        Ok(_) => DetectionAnalysisOverlayAction::ShowScene,
        Err(_) => DetectionAnalysisOverlayAction::ClearAndClickThrough,
    }
}

#[derive(Debug, Serialize)]
pub struct ToggleDetectionResponse {
    pub active: bool,
}

// Live Tauri detection overlay IPC; `detection_capture_permitted` is mutation-tested directly.
#[mutants::skip]
#[tauri::command]
pub async fn toggle_detection_overlay(
    active: bool,
    state: State<'_, DetectionRuntimeState>,
    app_state: State<'_, AppState>,
) -> Result<ToggleDetectionResponse, IpcError> {
    if active {
        if let Err(err) = detection_capture_permitted(&app_state) {
            state.set_active(false);
            if let Some(overlay) = state.overlay() {
                overlay.clear_detection_scene().await;
                overlay.set_interactive(false);
            }
            return Err(err);
        }
        state.set_active(true);
        info!("detection overlay activated — running scene analysis");
        spawn_detection_analysis_from_state(&state);
    } else {
        state.set_active(false);
        info!("detection overlay deactivated");
        if let Some(overlay) = state.overlay() {
            overlay.clear_detection_scene().await;
            overlay.set_interactive(false);
        }
    }

    Ok(ToggleDetectionResponse { active })
}

// Live Tauri detection overlay IPC; `detection_capture_permitted` is mutation-tested directly.
#[mutants::skip]
#[tauri::command]
pub async fn refresh_detection_overlay(
    state: State<'_, DetectionRuntimeState>,
    app_state: State<'_, AppState>,
) -> Result<(), IpcError> {
    if !state.is_active() {
        // Precondition violation: caller requested an operation that depends
        // on runtime state not yet established. validation.invalid_arguments
        // surfaces this as "the request was malformed given current state"
        // — frontend can branch on this code to re-enable the overlay first.
        return Err(IpcError::new(
            "validation.invalid_arguments",
            "detection overlay is not active",
        ));
    }
    if let Err(err) = detection_capture_permitted(&app_state) {
        state.set_active(false);
        if let Some(overlay) = state.overlay() {
            overlay.clear_detection_scene().await;
            overlay.set_interactive(false);
        }
        return Err(err);
    }
    info!("detection overlay manual refresh");
    spawn_detection_analysis_from_state(&state);
    Ok(())
}

/// Helper for global shortcut handlers and IPC commands.
/// Clones only the detection-scoped resources needed for scene analysis.
pub fn spawn_detection_analysis_from_state(state: &DetectionRuntimeState) {
    let finder = match state.scene_finder() {
        Some(finder) => finder,
        None => {
            warn!("scene_finder not configured — cannot run detection");
            return;
        }
    };

    let overlay = match state.overlay() {
        Some(overlay) => overlay,
        None => {
            warn!("magic_overlay not available — cannot show detection");
            return;
        }
    };

    tokio::spawn(async move {
        let result = finder.analyze_scene(None, None).await;
        match detection_overlay_action_for_result(&result) {
            DetectionAnalysisOverlayAction::ShowScene => {
                if let Ok(scene) = result {
                    overlay.emit_detection_scene(&scene).await;
                }
            }
            DetectionAnalysisOverlayAction::ClearAndClickThrough => {
                if let Err(e) = result {
                    warn!("detection scene analysis failed: {e}");
                }
                overlay.clear_detection_scene().await;
                overlay.set_interactive(false);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{
        detection_capture_permitted, detection_overlay_action_for_result,
        DetectionAnalysisOverlayAction,
    };
    use std::sync::atomic::Ordering;

    #[test]
    fn detection_analysis_failure_clears_interactive_overlay() {
        let result: Result<(), &str> = Err("scene analysis failed");

        assert_eq!(
            detection_overlay_action_for_result(&result),
            DetectionAnalysisOverlayAction::ClearAndClickThrough
        );
    }

    #[test]
    fn detection_capture_permitted_enforces_live_privacy_mode_and_pause() {
        let fixture =
            crate::commands::capture_status::tests::PauseFixture::with_config_manager(true);
        let cm = fixture
            .state
            .config_manager
            .as_ref()
            .expect("live ConfigManager");

        assert_eq!(
            detection_capture_permitted(&fixture.state)
                .expect("detection capture permitted while Privacy Mode and pause are off"),
            ()
        );

        cm.update_with(|cfg| {
            cfg.vision.privacy_mode = true;
            Ok(())
        })
        .expect("enable privacy mode");
        let err = detection_capture_permitted(&fixture.state)
            .expect_err("Privacy Mode must block detection overlay");
        assert_eq!(err.code, "permission.permission_denied");
        assert!(
            err.message.contains("Privacy Mode"),
            "unexpected message: {}",
            err.message
        );

        cm.update_with(|cfg| {
            cfg.vision.privacy_mode = false;
            Ok(())
        })
        .expect("disable privacy mode");
        fixture.state.capture_paused.store(true, Ordering::SeqCst);
        let paused_err = detection_capture_permitted(&fixture.state)
            .expect_err("capture_paused must block detection overlay");
        assert_eq!(paused_err.code, "permission.permission_denied");
        assert!(
            paused_err.message.contains("not permitted"),
            "unexpected message: {}",
            paused_err.message
        );

        fixture.state.capture_paused.store(false, Ordering::SeqCst);
        assert_eq!(
            detection_capture_permitted(&fixture.state)
                .expect("detection capture permitted while Privacy Mode and pause are off"),
            ()
        );
    }
}
