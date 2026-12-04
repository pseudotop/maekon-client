//! ACP stdio conversation session wiring for [`SessionManagerImpl`] (ADR-036, #14124).
//!
//! Routes [`maekon_api_contracts::provider_specs::SubprocessInvocationMode::AcpStdio`]
//! surfaces (such as `provider_surface.google.antigravity_acp`) through:
//! 1. [`InvocationPolicy::resolve`] — fail-closed `#12094` guard rejecting
//!    `tools_enabled == false` and unsupported explicit sandbox/approval policies
//!    before spawning any binary.
//! 2. [`crate::subprocess_provider::trust`] — warn-and-proceed install-path
//!    allowlist telemetry logging only the executable file name (never the full
//!    path carrying the OS username).
//! 3. [`maekon_network::acp::AcpSession::connect_with_approval`] — long-lived
//!    JSON-RPC 2.0 ACP subprocess bound to Unix PGID / Windows Job Object and
//!    wired to the shared fail-closed approval decider.
//! 4. Inform-only `agentInfo.version` / `protocolVersion` telemetry (never
//!    gates sessions on auto-updated CLI version strings).
//!
//! The caller (`factory::create_subprocess_session`) wraps the returned inner
//! session with [`SessionManagerImpl::decorate_session`], enforcing
//! `AuditingSession → GuardedConversationSession → AcpSession` (ADR-024).

use std::sync::Arc;

#[cfg(feature = "analysis")]
use tracing::{info, warn};

use maekon_api_contracts::provider_specs;
use maekon_core::error::CoreError;
use maekon_core::models::ai_session::SessionConfig;
use maekon_core::ports::conversation_session::ConversationSession;

use crate::session_adapters::invocation_policy::InvocationPolicy;
use crate::subprocess_provider::DetectedSubprocessCli;

#[cfg(feature = "analysis")]
use crate::subprocess_provider::trust;
#[cfg(feature = "analysis")]
use maekon_network::acp::{AcpClientInfo, AcpSession, AcpSessionConfig};

use super::SessionManagerImpl;

#[cfg(any(feature = "analysis", test))]
fn resolve_acp_cwd(configured: Option<&str>) -> String {
    configured
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| std::env::temp_dir().to_string_lossy().to_string())
}

#[cfg(any(feature = "analysis", test))]
fn acp_provider_name(tool_id: &str) -> String {
    format!("subprocess-{tool_id}")
}

impl SessionManagerImpl {
    /// Connect an ACP stdio conversation session for a detected catalog surface.
    pub(super) async fn create_acp_session(
        &self,
        surface: &DetectedSubprocessCli,
        config: &SessionConfig,
    ) -> Result<Arc<dyn ConversationSession>, CoreError> {
        InvocationPolicy::resolve(config, provider_specs::SubprocessInvocationMode::AcpStdio)?;

        #[cfg(not(feature = "analysis"))]
        {
            let _ = surface;
            Err(CoreError::Config {
                code: maekon_core::error_codes::ConfigCode::Invalid,
                message: "ACP stdio session transport requires the 'analysis' feature".to_string(),
            })
        }

        #[cfg(feature = "analysis")]
        {
            let transport =
                provider_specs::subprocess_transport(&surface.surface_id).map_err(|msg| {
                    CoreError::Config {
                        code: maekon_core::error_codes::ConfigCode::Invalid,
                        message: format!("ACP transport spec unavailable: {msg}"),
                    }
                })?;

            let allowed_roots = trust::default_allowed_roots_for_tool(&transport.tool_id);
            let binary_trust = trust::install_path_trust(&surface.executable_path, &allowed_roots);
            let exe_name = surface
                .executable_path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("agy");
            if matches!(binary_trust, trust::BinaryTrust::TrustedPath) {
                info!(
                    surface_id = %surface.surface_id,
                    exe = %exe_name,
                    "ACP binary trusted (ADR-036)"
                );
            } else {
                warn!(
                    surface_id = %surface.surface_id,
                    exe = %exe_name,
                    "ACP binary outside install allowlist; proceeding (ADR-036 telemetry)"
                );
            }

            let mut command = tokio::process::Command::new(&surface.executable_path);
            command.args(&transport.app_server_args);
            let client_info = AcpClientInfo {
                name: "maekon".to_string(),
                title: "Maekon".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
            };
            let acp_config = AcpSessionConfig {
                cwd: resolve_acp_cwd(config.cwd.as_deref()),
                model: config.model.clone(),
                mode: None,
                thought_level: None,
                provider_name: acp_provider_name(&transport.tool_id),
            };

            let session = AcpSession::connect_with_approval(
                command,
                &client_info,
                acp_config,
                self.codex_approval_decider.clone(),
            )
            .await?;

            // Inform-only handshake telemetry: never gate sessions on auto-updated
            // agent version strings (ADR-036).
            info!(
                surface_id = %surface.surface_id,
                protocol_version = session.server_info().protocol_version.unwrap_or(0),
                agent_name = session.server_info().agent_name.as_deref().unwrap_or("<absent>"),
                agent_version = session.server_info().agent_version.as_deref().unwrap_or("<absent>"),
                "ACP session initialized (inform-only)"
            );

            Ok(Arc::new(session))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use async_trait::async_trait;
    use maekon_api_contracts::provider_specs::SubprocessInvocationMode;
    use maekon_core::config::AiSessionConfig;
    use maekon_core::error::CoreError;
    use maekon_core::error_codes::PolicyCode;
    use maekon_core::models::ai_session::{SessionConfig, SessionTransport};
    use maekon_core::models::audit::{AuditEntry, AuditLevel, AuditStats, AuditStatus};
    use maekon_core::ports::audit_log::AuditLogPort;

    use crate::session_manager::factory::{subprocess_adapter_kind, SubprocessAdapterKind};
    use crate::session_manager::SessionManagerImpl;
    use crate::subprocess_provider::DetectedSubprocessCli;

    use super::{acp_provider_name, resolve_acp_cwd};

    struct NoopAudit;

    #[async_trait]
    impl AuditLogPort for NoopAudit {
        async fn pending_count(&self) -> usize {
            0
        }
        async fn recent_entries(&self, _limit: usize) -> Vec<AuditEntry> {
            Vec::new()
        }
        async fn entries_by_status(&self, _status: &AuditStatus, _limit: usize) -> Vec<AuditEntry> {
            Vec::new()
        }
        async fn entries_by_action_prefix(&self, _prefix: &str, _limit: usize) -> Vec<AuditEntry> {
            Vec::new()
        }
        async fn stats(&self) -> AuditStats {
            AuditStats {
                total: 0,
                completed: 0,
                failed: 0,
                denied: 0,
                timeout: 0,
            }
        }
        async fn has_pending_batch(&self) -> bool {
            false
        }
        async fn log_event(&self, _event_type: &str, _session_id: &str, _details: &str) {}
        async fn log_start_if(&self, _l: AuditLevel, _c: &str, _s: &str, _a: &str) {}
        async fn log_complete_with_time(
            &self,
            _l: AuditLevel,
            _c: &str,
            _s: &str,
            _d: &str,
            _e: u64,
        ) {
        }
        async fn drain_batch(&self) -> Vec<AuditEntry> {
            Vec::new()
        }
        async fn drain_all(&self) -> Vec<AuditEntry> {
            Vec::new()
        }
        async fn entries_by_command_id(&self, _command_id: &str, _limit: usize) -> Vec<AuditEntry> {
            Vec::new()
        }
    }

    fn base_session_config(tools_enabled: bool) -> SessionConfig {
        SessionConfig {
            transport: SessionTransport::Subprocess,
            surface_id: Some("provider_surface.google.antigravity_acp".to_string()),
            model: None,
            system_prompt: None,
            tools_enabled,
            cwd: None,
            sandbox_policy: None,
            approval_policy: None,
        }
    }

    #[test]
    fn acp_stdio_mode_dispatches_to_acp_adapter_kind() {
        assert_eq!(
            subprocess_adapter_kind(Some(SubprocessInvocationMode::AcpStdio)),
            SubprocessAdapterKind::AcpStdio
        );
    }

    #[test]
    fn resolves_acp_cwd_and_provider_name() {
        assert_eq!(resolve_acp_cwd(Some(" /workspace/app ")), "/workspace/app");
        let fallback_blank = resolve_acp_cwd(Some("   "));
        assert!(!fallback_blank.is_empty());
        let fallback_none = resolve_acp_cwd(None);
        assert!(!fallback_none.is_empty());
        assert_eq!(
            acp_provider_name("antigravity_acp"),
            "subprocess-antigravity_acp"
        );
    }

    #[tokio::test]
    async fn create_acp_session_denies_tools_enabled_false_before_spawning() {
        let manager = SessionManagerImpl::new(
            Arc::new(AiSessionConfig::default()),
            Arc::new(NoopAudit),
            None,
        );
        let surface = DetectedSubprocessCli {
            surface_id: "provider_surface.google.antigravity_acp".to_string(),
            executable_path: PathBuf::from("nonexistent-agy-binary"),
        };

        let err = match manager
            .create_acp_session(&surface, &base_session_config(false))
            .await
        {
            Ok(_) => panic!("tools_enabled=false must be denied before spawning (#12094)"),
            Err(err) => err,
        };
        assert!(matches!(
            err,
            CoreError::PolicyDenied {
                code: PolicyCode::Denied,
                ..
            }
        ));

        let mut with_sandbox = base_session_config(true);
        with_sandbox.sandbox_policy = Some("read-only".to_string());
        let sandbox_err = match manager.create_acp_session(&surface, &with_sandbox).await {
            Ok(_) => panic!("explicit sandbox policy must be denied on ACP stdio"),
            Err(err) => err,
        };
        assert!(matches!(
            sandbox_err,
            CoreError::PolicyDenied {
                code: PolicyCode::Denied,
                ..
            }
        ));

        let unknown_surface = DetectedSubprocessCli {
            surface_id: "provider_surface.unknown.acp".to_string(),
            executable_path: PathBuf::from("nonexistent-agy-binary"),
        };
        let spec_err = match manager
            .create_acp_session(&unknown_surface, &base_session_config(true))
            .await
        {
            Ok(_) => panic!("unknown ACP surface must return Config error"),
            Err(err) => err,
        };
        assert!(matches!(spec_err, CoreError::Config { .. }));

        let spawn_err = match manager
            .create_acp_session(&surface, &base_session_config(true))
            .await
        {
            Ok(_) => panic!("missing binary must fail cleanly"),
            Err(err) => err,
        };
        #[cfg(feature = "analysis")]
        assert!(matches!(spawn_err, CoreError::Network { .. }));
        #[cfg(not(feature = "analysis"))]
        assert!(matches!(spawn_err, CoreError::Config { .. }));
    }
}
