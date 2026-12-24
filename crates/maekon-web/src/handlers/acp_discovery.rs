//! Local loopback HTTP handler for dynamic ACP surface metadata discovery
//! (ADR-036, #14130).
//!
//! Mounted ONLY under `/api/ai/providers/acp-discovery` (protected by
//! `require_local_auth`) — never exposed on the external `/integration/v1`
//! router because ACP discovery spawns a local CLI binary.

use axum::{extract::State, Json};
use maekon_api_contracts::ai_providers::{
    AcpSurfaceDiscovery, AcpSurfaceDiscoveryRequest, DEFAULT_ACP_DISCOVERY_SURFACE_ID,
};
use maekon_core::acp_mode_policy::retain_approval_keeping_modes;

use crate::error::ApiError;
use crate::services::web_contexts::AcpDiscoveryWebContext;

fn resolve_surface_id(requested: Option<&str>) -> &str {
    requested
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(DEFAULT_ACP_DISCOVERY_SURFACE_ID)
}

/// `POST /api/ai/providers/acp-discovery` — probe a local ACP stdio provider
/// surface (`initialize` -> `session/new` -> `session/close`) and return its
/// live models, modes, and `configOptions`.
pub async fn discover_acp_surface(
    State(context): State<AcpDiscoveryWebContext>,
    Json(request): Json<AcpSurfaceDiscoveryRequest>,
) -> Result<Json<AcpSurfaceDiscovery>, ApiError> {
    let port = context.acp_discovery.as_ref().ok_or_else(|| {
        ApiError::ServiceUnavailable("ACP surface discovery is not configured.".to_string())
    })?;

    let surface_id = resolve_surface_id(request.surface_id.as_deref());
    let mut discovery = port.discover_surface(surface_id).await?;
    // #14325: offer only the modes a new session would apply.
    retain_approval_keeping_modes(&mut discovery);
    Ok(Json(discovery))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use maekon_core::error::CoreError;
    use maekon_core::error_codes::{AuthCode, NotFoundCode, ValidationCode};
    use maekon_core::ports::acp_discovery::{
        AcpConfigOption, AcpConfigOptionValue, AcpModeOption, AcpModelOption,
        AcpSurfaceDiscoveryPort,
    };
    use tower::ServiceExt;

    use super::*;
    use crate::test_local_auth::{authed_loopback_router, test_app_state};

    struct StubAcpDiscoveryPort {
        captured_surface_id: Mutex<Option<String>>,
        outcome: Mutex<Option<Result<AcpSurfaceDiscovery, CoreError>>>,
    }

    impl StubAcpDiscoveryPort {
        fn new(outcome: Result<AcpSurfaceDiscovery, CoreError>) -> Self {
            Self {
                captured_surface_id: Mutex::new(None),
                outcome: Mutex::new(Some(outcome)),
            }
        }
    }

    #[async_trait]
    impl AcpSurfaceDiscoveryPort for StubAcpDiscoveryPort {
        async fn discover_surface(
            &self,
            surface_id: &str,
        ) -> Result<AcpSurfaceDiscovery, CoreError> {
            *self.captured_surface_id.lock().expect("capture lock") = Some(surface_id.to_string());
            self.outcome
                .lock()
                .expect("outcome lock")
                .take()
                .expect("stub outcome configured")
        }
    }

    fn sample_discovery(surface_id: &str) -> AcpSurfaceDiscovery {
        AcpSurfaceDiscovery {
            surface_id: surface_id.to_string(),
            protocol_version: Some(1),
            agent_name: Some("Antigravity ACP Server".to_string()),
            agent_version: Some("1.5.23".to_string()),
            supports_image_prompts: true,
            current_model_id: Some("gemini-4-neon-high".to_string()),
            available_models: vec![AcpModelOption {
                model_id: "gemini-4-neon-high".to_string(),
                name: "Gemini 4 Neon (High)".to_string(),
            }],
            current_mode_id: Some("bypassPermissions".to_string()),
            available_modes: vec![
                AcpModeOption {
                    id: "default".to_string(),
                    name: "Default".to_string(),
                    description: None,
                },
                AcpModeOption {
                    id: "bypassPermissions".to_string(),
                    name: "Bypass Permissions".to_string(),
                    description: None,
                },
            ],
            config_options: vec![AcpConfigOption {
                id: "thought_level".to_string(),
                name: "Thinking Level".to_string(),
                category: Some("thought_level".to_string()),
                current_value: Some("high".to_string()),
                options: vec![AcpConfigOptionValue {
                    value: "high".to_string(),
                    name: "High".to_string(),
                    description: None,
                }],
            }],
        }
    }

    #[test]
    fn resolve_surface_id_defaults_when_missing_or_blank_and_trims_explicit() {
        assert_eq!(resolve_surface_id(None), DEFAULT_ACP_DISCOVERY_SURFACE_ID);
        assert_eq!(
            resolve_surface_id(Some("   ")),
            DEFAULT_ACP_DISCOVERY_SURFACE_ID
        );
        assert_eq!(
            resolve_surface_id(Some("  provider_surface.custom.acp  ")),
            "provider_surface.custom.acp"
        );
    }

    #[tokio::test]
    async fn acp_discovery_returns_503_when_port_not_configured() {
        let state = test_app_state();
        let app = authed_loopback_router(state);
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/ai/providers/acp-discovery")
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .expect("build request"),
            )
            .await
            .expect("send request");

        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn acp_discovery_returns_200_and_forwards_default_surface_id() {
        let port = Arc::new(StubAcpDiscoveryPort::new(Ok(sample_discovery(
            DEFAULT_ACP_DISCOVERY_SURFACE_ID,
        ))));
        let mut state = test_app_state();
        state.analysis.acp_discovery = Some(port.clone());

        let app = authed_loopback_router(state);
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/ai/providers/acp-discovery")
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .expect("build request"),
            )
            .await
            .expect("send request");

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            port.captured_surface_id
                .lock()
                .expect("capture lock")
                .as_deref(),
            Some(DEFAULT_ACP_DISCOVERY_SURFACE_ID)
        );

        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read body");
        let parsed: AcpSurfaceDiscovery =
            serde_json::from_slice(&body).expect("parse AcpSurfaceDiscovery response");
        assert_eq!(parsed.surface_id, DEFAULT_ACP_DISCOVERY_SURFACE_ID);
        assert_eq!(parsed.available_models.len(), 1);
        assert_eq!(parsed.config_options[0].id, "thought_level");
        // #14325: a mode that skips approvals is never offered or preselected.
        let modes: Vec<&str> = parsed
            .available_modes
            .iter()
            .map(|mode| mode.id.as_str())
            .collect();
        assert_eq!(modes, ["default"]);
        assert_eq!(parsed.current_mode_id, None);
    }

    #[tokio::test]
    async fn acp_discovery_maps_auth_not_found_and_validation_errors() {
        let cases = [
            (
                CoreError::Auth {
                    code: AuthCode::Failed,
                    message: "Authentication required".to_string(),
                },
                StatusCode::UNAUTHORIZED,
            ),
            (
                CoreError::NotFound {
                    code: NotFoundCode::ResourceMissing,
                    resource_type: "acp_cli".to_string(),
                    id: DEFAULT_ACP_DISCOVERY_SURFACE_ID.to_string(),
                },
                StatusCode::NOT_FOUND,
            ),
            (
                CoreError::Validation {
                    code: ValidationCode::InvalidArguments,
                    field: "surface_id".to_string(),
                    message: "not an ACP surface".to_string(),
                },
                StatusCode::BAD_REQUEST,
            ),
        ];

        for (err, expected_status) in cases {
            let mut state = test_app_state();
            state.analysis.acp_discovery = Some(Arc::new(StubAcpDiscoveryPort::new(Err(err))));
            let app = authed_loopback_router(state);
            let response = app
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/ai/providers/acp-discovery")
                        .header("content-type", "application/json")
                        .body(Body::from(
                            r#"{"surface_id":"provider_surface.google.antigravity_acp"}"#,
                        ))
                        .expect("build request"),
                )
                .await
                .expect("send request");
            assert_eq!(response.status(), expected_status);
        }
    }
}
