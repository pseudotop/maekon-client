//! Local ACP stdio surface metadata discovery adapter (ADR-036, #14130).
//!
//! Implements [`maekon_core::ports::acp_discovery::AcpSurfaceDiscoveryPort`]
//! in `src-tauri` so the loopback-only `POST /api/ai/providers/acp-discovery`
//! endpoint can query live `models`, `modes`, and `configOptions` from an
//! installed ACP binary (such as `agy acp --stdio`) in an ephemeral empty
//! temporary directory.

#[cfg(any(feature = "analysis", test))]
use std::path::PathBuf;

use async_trait::async_trait;
use maekon_api_contracts::provider_specs::{
    subprocess_invocation_mode, SubprocessInvocationMode, SubprocessTransportSpec,
};
use maekon_core::error::CoreError;
#[cfg(any(feature = "analysis", test))]
use maekon_core::error_codes::NotFoundCode;
use maekon_core::error_codes::ValidationCode;
use maekon_core::ports::acp_discovery::{AcpSurfaceDiscovery, AcpSurfaceDiscoveryPort};

#[cfg(not(feature = "analysis"))]
use maekon_core::error_codes::ServiceCode;

#[cfg(feature = "analysis")]
use std::time::Duration;
#[cfg(feature = "analysis")]
use tracing::{info, warn};

#[cfg(feature = "analysis")]
use super::trust;
use super::{catalog_subprocess_transport, detect_known_cli_surfaces, DetectedSubprocessCli};

#[cfg(feature = "analysis")]
const ACP_DISCOVERY_TIMEOUT_SECS: u64 = 10;

/// Validate that `surface_id` exists in the provider surface catalog and uses
/// [`SubprocessInvocationMode::AcpStdio`], returning its transport spec.
pub(crate) fn validate_acp_discovery_surface(
    surface_id: &str,
) -> Result<SubprocessTransportSpec, CoreError> {
    let mode = subprocess_invocation_mode(surface_id).map_err(|msg| CoreError::Validation {
        code: ValidationCode::InvalidArguments,
        field: "surface_id".to_string(),
        message: format!("unknown or non-subprocess surface '{surface_id}': {msg}"),
    })?;
    if mode != SubprocessInvocationMode::AcpStdio {
        return Err(CoreError::Validation {
            code: ValidationCode::InvalidArguments,
            field: "surface_id".to_string(),
            message: format!("surface '{surface_id}' does not use acp_stdio invocation mode"),
        });
    }
    catalog_subprocess_transport(surface_id)
        .cloned()
        .map_err(|msg| CoreError::Validation {
            code: ValidationCode::InvalidArguments,
            field: "surface_id".to_string(),
            message: format!("ACP transport spec unavailable for '{surface_id}': {msg}"),
        })
}

/// Resolve the detected executable path for an ACP surface from a snapshot of
/// installed subprocess CLIs.
#[cfg(any(feature = "analysis", test))]
pub(crate) fn resolve_detected_acp_binary(
    surface_id: &str,
    detected: &[DetectedSubprocessCli],
) -> Result<PathBuf, CoreError> {
    detected
        .iter()
        .find(|entry| entry.surface_id.eq_ignore_ascii_case(surface_id))
        .map(|entry| entry.executable_path.clone())
        .ok_or_else(|| CoreError::NotFound {
            code: NotFoundCode::ResourceMissing,
            resource_type: "acp_cli".to_string(),
            id: surface_id.to_string(),
        })
}

/// Composition-root adapter backing `POST /api/ai/providers/acp-discovery`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SubprocessAcpDiscoveryAdapter;

impl SubprocessAcpDiscoveryAdapter {
    pub(crate) async fn discover_surface_with_detector<F>(
        &self,
        surface_id: &str,
        detect: F,
    ) -> Result<AcpSurfaceDiscovery, CoreError>
    where
        F: FnOnce() -> Vec<DetectedSubprocessCli>,
    {
        let transport = validate_acp_discovery_surface(surface_id)?;

        #[cfg(feature = "analysis")]
        {
            maekon_core::config_manager::AiEgress::ModelCatalog.check_unverifiable()?;
            let executable_path = resolve_detected_acp_binary(surface_id, &detect())?;

            let allowed_roots = trust::default_allowed_roots_for_tool(&transport.tool_id);
            let binary_trust = trust::install_path_trust(&executable_path, &allowed_roots);
            let exe_name = executable_path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("agy");
            if matches!(binary_trust, trust::BinaryTrust::TrustedPath) {
                info!(
                    surface_id = %surface_id,
                    exe = %exe_name,
                    "ACP discovery binary trusted (ADR-036)"
                );
            } else {
                warn!(
                    surface_id = %surface_id,
                    exe = %exe_name,
                    "ACP discovery binary outside install allowlist; proceeding (ADR-036 telemetry)"
                );
            }

            let temp_cwd = tempfile::tempdir().map_err(|err| CoreError::Network {
                code: maekon_core::error_codes::NetworkCode::Generic,
                message: format!("failed to allocate ephemeral ACP discovery cwd: {err}"),
            })?;
            let cwd = temp_cwd.path().to_string_lossy().to_string();

            let mut command = tokio::process::Command::new(&executable_path);
            command.args(&transport.app_server_args);
            let client_info = maekon_network::acp::AcpClientInfo {
                name: "maekon".to_string(),
                title: "Maekon".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
            };

            let result = maekon_network::acp::discover_acp_surface(
                surface_id,
                command,
                &client_info,
                &cwd,
                Duration::from_secs(ACP_DISCOVERY_TIMEOUT_SECS),
            )
            .await;
            drop(temp_cwd);
            result
        }

        #[cfg(not(feature = "analysis"))]
        {
            let _ = (transport, detect);
            Err(CoreError::ServiceUnavailable {
                code: ServiceCode::Unavailable,
                message: "ACP surface discovery requires the 'analysis' feature".to_string(),
            })
        }
    }
}

#[async_trait]
impl AcpSurfaceDiscoveryPort for SubprocessAcpDiscoveryAdapter {
    async fn discover_surface(&self, surface_id: &str) -> Result<AcpSurfaceDiscovery, CoreError> {
        self.discover_surface_with_detector(surface_id, detect_known_cli_surfaces)
            .await
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use maekon_core::error::CoreError;
    use maekon_core::ports::acp_discovery::{
        AcpSurfaceDiscoveryPort, DEFAULT_ACP_DISCOVERY_SURFACE_ID,
    };

    use super::{
        resolve_detected_acp_binary, validate_acp_discovery_surface, DetectedSubprocessCli,
        SubprocessAcpDiscoveryAdapter,
    };

    #[test]
    fn validate_acp_discovery_surface_accepts_antigravity_acp_and_rejects_others() {
        let transport = validate_acp_discovery_surface(DEFAULT_ACP_DISCOVERY_SURFACE_ID)
            .expect("antigravity_acp must validate as acp_stdio");
        assert_eq!(transport.tool_id, "agy");
        assert!(
            transport.app_server_args.iter().any(|arg| arg == "--stdio"),
            "transport args must include --stdio"
        );

        for rejected in [
            "provider_surface.openai.codex_app_server",
            "provider_surface.google.antigravity_cli",
            "provider_surface.unknown.surface",
        ] {
            match validate_acp_discovery_surface(rejected) {
                Err(CoreError::Validation { field, .. }) => assert_eq!(field, "surface_id"),
                other => panic!("expected CoreError::Validation for {rejected}, got {other:?}"),
            }
        }
    }

    #[test]
    fn resolve_detected_acp_binary_matches_case_insensitively_or_returns_not_found() {
        let detected = vec![DetectedSubprocessCli {
            surface_id: DEFAULT_ACP_DISCOVERY_SURFACE_ID.to_string(),
            executable_path: PathBuf::from("/usr/local/bin/agy"),
        }];
        let found =
            resolve_detected_acp_binary("PROVIDER_SURFACE.GOOGLE.ANTIGRAVITY_ACP", &detected)
                .expect("case-insensitive surface match must succeed");
        assert_eq!(found, PathBuf::from("/usr/local/bin/agy"));

        match resolve_detected_acp_binary(DEFAULT_ACP_DISCOVERY_SURFACE_ID, &[]) {
            Err(CoreError::NotFound {
                resource_type, id, ..
            }) => {
                assert_eq!(resource_type, "acp_cli");
                assert_eq!(id, DEFAULT_ACP_DISCOVERY_SURFACE_ID);
            }
            other => panic!("expected CoreError::NotFound when absent, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn adapter_rejects_non_acp_surface_and_missing_binary() {
        let adapter = SubprocessAcpDiscoveryAdapter;

        match adapter
            .discover_surface("provider_surface.openai.codex_app_server")
            .await
        {
            Err(CoreError::Validation { field, .. }) => assert_eq!(field, "surface_id"),
            other => panic!("expected CoreError::Validation for codex_app_server, got {other:?}"),
        }

        let missing = adapter
            .discover_surface_with_detector(DEFAULT_ACP_DISCOVERY_SURFACE_ID, Vec::new)
            .await;
        #[cfg(feature = "analysis")]
        match missing {
            Err(CoreError::NotFound { resource_type, .. }) => assert_eq!(resource_type, "acp_cli"),
            other => panic!("expected CoreError::NotFound when no CLI detected, got {other:?}"),
        }
        #[cfg(not(feature = "analysis"))]
        match missing {
            Err(CoreError::ServiceUnavailable { .. }) => {}
            other => {
                panic!("expected CoreError::ServiceUnavailable without analysis, got {other:?}")
            }
        }
    }

    #[cfg(feature = "analysis")]
    #[tokio::test]
    async fn adapter_returns_network_error_when_detected_binary_cannot_spawn() {
        let adapter = SubprocessAcpDiscoveryAdapter;
        let result = adapter
            .discover_surface_with_detector(DEFAULT_ACP_DISCOVERY_SURFACE_ID, || {
                vec![DetectedSubprocessCli {
                    surface_id: DEFAULT_ACP_DISCOVERY_SURFACE_ID.to_string(),
                    executable_path: PathBuf::from("definitely_nonexistent_acp_discovery_binary"),
                }]
            })
            .await;
        match result {
            Err(CoreError::Network { message, .. }) => {
                assert!(
                    message.contains("ACP transport"),
                    "expected ACP transport error message, got {message}"
                );
            }
            other => panic!("expected CoreError::Network on spawn failure, got {other:?}"),
        }
    }
}
