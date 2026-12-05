//! Dynamic ACP surface metadata discovery (ADR-036, #14130).
//!
//! Spawns an ACP stdio subprocess via [`AcpProcess`], runs `initialize` ->
//! `session/new` (in a caller-supplied ephemeral empty `cwd`), parses the
//! advertised models, modes, and `configOptions` (`model`, `thought_level`,
//! `mode`), sends a bounded best-effort `session/close`, and drops the process
//! handle so Unix PGID / Windows Job Objects reap the full process tree.

use std::time::Duration;

use maekon_core::error::CoreError;
use maekon_core::ports::acp_discovery::{
    AcpConfigOption, AcpConfigOptionValue, AcpModeOption, AcpModelOption, AcpSurfaceDiscovery,
};
use serde_json::Value;
use tokio::process::Command;

use super::session::map_acp_transport_error;
use super::transport::{AcpClientInfo, AcpProcess, AcpServerInfo, AcpTransportError};

const DISCOVERY_SESSION_CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

fn non_empty_str(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

fn supports_image_prompts(server_info: &AcpServerInfo) -> bool {
    server_info
        .agent_capabilities
        .get("promptCapabilities")
        .and_then(|caps| caps.get("image"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn parse_available_models(models: Option<&Value>) -> Vec<AcpModelOption> {
    let Some(entries) = models
        .and_then(|m| m.get("availableModels"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|entry| {
            let model_id = non_empty_str(entry.get("modelId").or_else(|| entry.get("id")))?;
            let name = non_empty_str(entry.get("name")).unwrap_or_else(|| model_id.clone());
            Some(AcpModelOption { model_id, name })
        })
        .collect()
}

fn parse_available_modes(modes: Option<&Value>) -> Vec<AcpModeOption> {
    let Some(entries) = modes
        .and_then(|m| m.get("availableModes"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|entry| {
            let id = non_empty_str(entry.get("id"))?;
            let name = non_empty_str(entry.get("name")).unwrap_or_else(|| id.clone());
            let description = non_empty_str(entry.get("description"));
            Some(AcpModeOption {
                id,
                name,
                description,
            })
        })
        .collect()
}

fn parse_config_option_values(raw: Option<&Value>) -> Vec<AcpConfigOptionValue> {
    let Some(entries) = raw.and_then(Value::as_array) else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|entry| {
            let value = non_empty_str(entry.get("value"))?;
            let name = non_empty_str(entry.get("name")).unwrap_or_else(|| value.clone());
            let description = non_empty_str(entry.get("description"));
            Some(AcpConfigOptionValue {
                value,
                name,
                description,
            })
        })
        .collect()
}

fn parse_config_options(raw: Option<&Value>) -> Vec<AcpConfigOption> {
    let Some(entries) = raw.and_then(Value::as_array) else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|entry| {
            let id = non_empty_str(entry.get("id"))?;
            let name = non_empty_str(entry.get("name")).unwrap_or_else(|| id.clone());
            let category = non_empty_str(entry.get("category"));
            let current_value = non_empty_str(entry.get("currentValue"));
            let options = parse_config_option_values(entry.get("options"));
            Some(AcpConfigOption {
                id,
                name,
                category,
                current_value,
                options,
            })
        })
        .collect()
}

/// Parse ACP `initialize` + `session/new` metadata into a typed
/// [`AcpSurfaceDiscovery`] and return `(discovery, session_id)`.
///
/// # Errors
/// Returns [`AcpTransportError::Closed`] when `session/new` omits a non-empty
/// `sessionId`.
pub fn parse_acp_surface_discovery(
    surface_id: &str,
    server_info: &AcpServerInfo,
    session_new_result: &Value,
) -> Result<(AcpSurfaceDiscovery, String), AcpTransportError> {
    let session_id = non_empty_str(
        session_new_result
            .get("sessionId")
            .or_else(|| session_new_result.get("session_id")),
    )
    .ok_or_else(|| {
        AcpTransportError::Closed("ACP session/new response did not include sessionId".to_string())
    })?;

    let models = session_new_result.get("models");
    let modes = session_new_result.get("modes");

    let discovery = AcpSurfaceDiscovery {
        surface_id: surface_id.to_string(),
        protocol_version: server_info.protocol_version,
        agent_name: server_info.agent_name.clone(),
        agent_version: server_info.agent_version.clone(),
        supports_image_prompts: supports_image_prompts(server_info),
        current_model_id: non_empty_str(models.and_then(|m| m.get("currentModelId"))),
        available_models: parse_available_models(models),
        current_mode_id: non_empty_str(modes.and_then(|m| m.get("currentModeId"))),
        available_modes: parse_available_modes(modes),
        config_options: parse_config_options(session_new_result.get("configOptions")),
    };

    Ok((discovery, session_id))
}

/// Run bounded `initialize` -> `session/new` -> best-effort `session/close`
/// against an ACP stdio subprocess, returning raw [`AcpTransportError`] for
/// callers (such as `acp_auth_probe`) that classify JSON-RPC error codes.
///
/// # Errors
/// Returns [`AcpTransportError`] on spawn, handshake, timeout, RPC error, or
/// malformed `session/new` payload. The spawned process tree is always reaped
/// before returning.
pub async fn discover_acp_surface_transport(
    surface_id: &str,
    command: Command,
    client_info: &AcpClientInfo,
    cwd: &str,
    timeout: Duration,
) -> Result<AcpSurfaceDiscovery, AcpTransportError> {
    let (process, _notifications, _inbound_requests) =
        AcpProcess::connect_with_timeout(command, client_info, timeout).await?;

    let new_result = process
        .request(
            "session/new",
            serde_json::json!({
                "cwd": cwd,
                "mcpServers": [],
            }),
        )
        .await?;

    let (discovery, session_id) =
        parse_acp_surface_discovery(surface_id, process.server_info(), &new_result)?;

    let _ = tokio::time::timeout(
        DISCOVERY_SESSION_CLOSE_TIMEOUT,
        process.request(
            "session/close",
            serde_json::json!({ "sessionId": session_id }),
        ),
    )
    .await;

    drop(process);
    Ok(discovery)
}

/// Discover live ACP surface metadata and map transport failures to canonical
/// [`CoreError`] variants (e.g. `CoreError::Auth`, `CoreError::RateLimit`,
/// `CoreError::RequestTimeout`).
///
/// # Errors
/// Returns [`CoreError`] when the ACP subprocess cannot complete `initialize`
/// and `session/new`.
pub async fn discover_acp_surface(
    surface_id: &str,
    command: Command,
    client_info: &AcpClientInfo,
    cwd: &str,
    timeout: Duration,
) -> Result<AcpSurfaceDiscovery, CoreError> {
    discover_acp_surface_transport(surface_id, command, client_info, cwd, timeout)
        .await
        .map_err(map_acp_transport_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_server_info(image_supported: bool) -> AcpServerInfo {
        AcpServerInfo {
            protocol_version: Some(1),
            agent_name: Some("Antigravity ACP Server".to_string()),
            agent_version: Some("1.5.23".to_string()),
            agent_capabilities: serde_json::json!({
                "promptCapabilities": { "image": image_supported }
            }),
            auth_methods: Vec::new(),
            raw: serde_json::json!({}),
        }
    }

    #[test]
    fn parse_acp_surface_discovery_extracts_models_modes_and_config_options() {
        let server_info = sample_server_info(true);
        let payload = serde_json::json!({
            "sessionId": "sess-123",
            "models": {
                "currentModelId": "gemini-4-neon-high",
                "availableModels": [
                    { "modelId": "gemini-4-neon-high", "name": "Gemini 4 Neon (High)" },
                    { "modelId": "claude-opus-5-5-medium", "name": "" },
                    { "modelId": "   ", "name": "Skipped" }
                ]
            },
            "modes": {
                "currentModeId": "default",
                "availableModes": [
                    { "id": "default", "name": "Default", "description": "Ask before edits." },
                    { "id": "plan" },
                    { "id": "", "name": "Blank" }
                ]
            },
            "configOptions": [
                {
                    "id": "thought_level",
                    "name": "Thinking Level",
                    "category": "thought_level",
                    "currentValue": "high",
                    "options": [
                        { "value": "low", "name": "Low" },
                        { "value": "high", "name": "", "description": "Deep reasoning" },
                        { "value": "", "name": "Ignored" }
                    ]
                },
                {
                    "id": "mode",
                    "options": []
                },
                {
                    "id": "   ",
                    "name": "Ignored"
                }
            ]
        });

        let (discovery, session_id) = parse_acp_surface_discovery(
            "provider_surface.google.antigravity_acp",
            &server_info,
            &payload,
        )
        .expect("valid session/new payload must parse");

        assert_eq!(session_id, "sess-123");
        assert_eq!(
            discovery.surface_id,
            "provider_surface.google.antigravity_acp"
        );
        assert_eq!(discovery.protocol_version, Some(1));
        assert_eq!(
            discovery.agent_name.as_deref(),
            Some("Antigravity ACP Server")
        );
        assert_eq!(discovery.agent_version.as_deref(), Some("1.5.23"));
        assert!(discovery.supports_image_prompts);
        assert_eq!(
            discovery.current_model_id.as_deref(),
            Some("gemini-4-neon-high")
        );
        assert_eq!(
            discovery.available_models,
            vec![
                AcpModelOption {
                    model_id: "gemini-4-neon-high".to_string(),
                    name: "Gemini 4 Neon (High)".to_string(),
                },
                AcpModelOption {
                    model_id: "claude-opus-5-5-medium".to_string(),
                    name: "claude-opus-5-5-medium".to_string(),
                },
            ]
        );
        assert_eq!(discovery.current_mode_id.as_deref(), Some("default"));
        assert_eq!(
            discovery.available_modes,
            vec![
                AcpModeOption {
                    id: "default".to_string(),
                    name: "Default".to_string(),
                    description: Some("Ask before edits.".to_string()),
                },
                AcpModeOption {
                    id: "plan".to_string(),
                    name: "plan".to_string(),
                    description: None,
                },
            ]
        );
        assert_eq!(
            discovery.config_options,
            vec![
                AcpConfigOption {
                    id: "thought_level".to_string(),
                    name: "Thinking Level".to_string(),
                    category: Some("thought_level".to_string()),
                    current_value: Some("high".to_string()),
                    options: vec![
                        AcpConfigOptionValue {
                            value: "low".to_string(),
                            name: "Low".to_string(),
                            description: None,
                        },
                        AcpConfigOptionValue {
                            value: "high".to_string(),
                            name: "high".to_string(),
                            description: Some("Deep reasoning".to_string()),
                        },
                    ],
                },
                AcpConfigOption {
                    id: "mode".to_string(),
                    name: "mode".to_string(),
                    category: None,
                    current_value: None,
                    options: Vec::new(),
                },
            ]
        );
    }

    #[test]
    fn parse_acp_surface_discovery_rejects_missing_or_blank_session_id() {
        let server_info = sample_server_info(false);
        for payload in [
            serde_json::json!({}),
            serde_json::json!({ "sessionId": "   " }),
        ] {
            match parse_acp_surface_discovery(
                "provider_surface.google.antigravity_acp",
                &server_info,
                &payload,
            ) {
                Err(AcpTransportError::Closed(msg)) => {
                    assert!(msg.contains("sessionId"));
                }
                other => panic!("expected AcpTransportError::Closed, got {other:?}"),
            }
        }
    }

    #[test]
    fn parse_acp_surface_discovery_handles_absent_optional_sections() {
        let server_info = sample_server_info(false);
        let payload = serde_json::json!({ "session_id": "snake-session" });
        let (discovery, session_id) = parse_acp_surface_discovery(
            "provider_surface.google.antigravity_acp",
            &server_info,
            &payload,
        )
        .expect("minimal session/new with snake_case session_id must parse");

        assert_eq!(session_id, "snake-session");
        assert!(!discovery.supports_image_prompts);
        assert_eq!(discovery.current_model_id, None);
        assert!(discovery.available_models.is_empty());
        assert_eq!(discovery.current_mode_id, None);
        assert!(discovery.available_modes.is_empty());
        assert!(discovery.config_options.is_empty());
    }
}
