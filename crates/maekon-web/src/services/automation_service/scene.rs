use maekon_api_contracts::automation::{SceneCalibrationDto, SceneCalibrationQuery, SceneQuery};
use maekon_core::error::CoreError;
use maekon_core::models::ui_scene::UiScene;

use crate::error::ApiError;
use crate::services::web_contexts::AutomationWebContext;

use super::helpers::{
    apply_scene_intelligence_filter, build_scene_calibration, infer_image_format,
    read_scene_intelligence_config, resolve_frame_image_path,
};

#[derive(Clone)]
pub struct AutomationSceneQueryService {
    ctx: AutomationWebContext,
}

impl AutomationSceneQueryService {
    pub fn new(ctx: AutomationWebContext) -> Self {
        Self { ctx }
    }

    async fn analyze_scene_by_query(
        &self,
        controller: &dyn maekon_core::ports::automation::AutomationPort,
        frame_id: Option<i64>,
        app_name: Option<&str>,
        screen_id: Option<&str>,
    ) -> Result<UiScene, ApiError> {
        let analyze_result = if let Some(frame_id) = frame_id {
            let stored_path = self
                .ctx
                .storage
                .get_frame_file_path(frame_id)
                .await
                .map_err(ApiError::from)?
                .ok_or_else(|| ApiError::NotFound(format!("frame {frame_id} has no image")))?;

            let image_path = resolve_frame_image_path(&self.ctx, &stored_path)?;
            let image_data = tokio::fs::read(&image_path)
                .await
                .map_err(|e| ApiError::Internal(format!("Failed to read frame image: {e}")))?;

            controller
                .analyze_scene_from_image(
                    image_data,
                    infer_image_format(&image_path),
                    app_name,
                    screen_id,
                )
                .await
        } else {
            ensure_live_scene_permitted(&self.ctx)?;
            controller.analyze_scene(app_name, screen_id).await
        };

        match analyze_result {
            Ok(scene) => Ok(scene),
            Err(CoreError::PermissionDenied { message: msg, .. }) => Err(ApiError::Forbidden(msg)),
            Err(
                CoreError::PolicyDenied { message: msg, .. }
                | CoreError::InvalidArguments { message: msg, .. },
            ) => Err(ApiError::BadRequest(msg)),
            Err(CoreError::ElementNotFound { name: msg, .. }) => Err(ApiError::BadRequest(msg)),
            // Iter-101 cascading fix from iter-100: "Scene analyzer is not
            // configured" now emits CoreError::Config{Missing} (was
            // Internal.Generic). Add both variants to the match arm so
            // the BadRequest routing still fires.
            Err(
                CoreError::Internal {
                    code: _,
                    message: msg,
                }
                | CoreError::Config {
                    code: _,
                    message: msg,
                },
            ) if msg.contains("Scene analyzer")
                || msg.contains("scene analysis is not supported")
                || msg.contains("direct image scene analysis") =>
            {
                Err(ApiError::BadRequest(msg))
            }
            Err(e) => Err(ApiError::Internal(format!("Scene analysis failed: {e}"))),
        }
    }

    pub async fn get_scene(&self, query: SceneQuery) -> Result<UiScene, ApiError> {
        let Some(ref controller) = self.ctx.automation_controller else {
            return Err(ApiError::BadRequest(
                "Automation controller is not active.".to_string(),
            ));
        };

        let scene_cfg = read_scene_intelligence_config(&self.ctx);
        let scene = self
            .analyze_scene_by_query(
                controller.as_ref(),
                query.frame_id,
                query.app_name.as_deref(),
                query.screen_id.as_deref(),
            )
            .await?;
        apply_scene_intelligence_filter(scene, &scene_cfg)
    }

    pub async fn get_scene_calibration(
        &self,
        query: SceneCalibrationQuery,
    ) -> Result<SceneCalibrationDto, ApiError> {
        let Some(ref controller) = self.ctx.automation_controller else {
            return Err(ApiError::BadRequest(
                "Automation controller is not active.".to_string(),
            ));
        };

        let scene_cfg = read_scene_intelligence_config(&self.ctx);
        let scene = self
            .analyze_scene_by_query(
                controller.as_ref(),
                query.frame_id,
                query.app_name.as_deref(),
                query.screen_id.as_deref(),
            )
            .await?;
        let filtered = apply_scene_intelligence_filter(scene, &scene_cfg)?;
        Ok(build_scene_calibration(&filtered, &scene_cfg))
    }
}

fn ensure_live_scene_permitted(ctx: &AutomationWebContext) -> Result<(), ApiError> {
    if ctx
        .config_manager
        .as_ref()
        .is_some_and(|cm| cm.snapshot().vision.privacy_mode)
    {
        return Err(ApiError::Forbidden(
            "Scene analysis blocked because Privacy Mode is active".to_string(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use maekon_core::config_manager::ConfigManager;
    use tempfile::TempDir;

    #[test]
    fn ensure_live_scene_permitted_follows_live_privacy_mode_toggle() {
        let temp_dir = TempDir::new().expect("temp dir");
        let config_manager =
            ConfigManager::with_path(temp_dir.path().join("config.json")).expect("config manager");
        let mut state = crate::test_local_auth::test_app_state_with_event_capacity(4);
        state.core.config_manager = Some(config_manager.clone());
        let ctx = AutomationWebContext::from_state(&state);

        assert!(
            matches!(ensure_live_scene_permitted(&ctx), Ok(())),
            "live scene analysis must be allowed when Privacy Mode is off"
        );

        config_manager
            .update_with(|cfg| {
                cfg.vision.privacy_mode = true;
                Ok(())
            })
            .expect("enable privacy mode");
        let denied = ensure_live_scene_permitted(&ctx)
            .expect_err("live scene analysis must fail when Privacy Mode is active");
        match denied {
            ApiError::Forbidden(msg) => {
                assert!(
                    msg.contains("Privacy Mode"),
                    "unexpected forbidden message: {msg}"
                );
            }
            other => panic!("expected ApiError::Forbidden, got {other:?}"),
        }

        config_manager
            .update_with(|cfg| {
                cfg.vision.privacy_mode = false;
                Ok(())
            })
            .expect("disable privacy mode");
        assert!(
            matches!(ensure_live_scene_permitted(&ctx), Ok(())),
            "live scene analysis must resume once Privacy Mode is released"
        );
    }
}
