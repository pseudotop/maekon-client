//! Inbound port and typed DTOs for dynamic ACP surface metadata discovery
//! (ADR-036, #14130).
//!
//! ACP stdio providers such as standalone Antigravity (`agy acp --stdio`)
//! advertise their live models, modes, and selectable configuration options
//! (`model`, `thought_level`, `mode`) in the `session/new` response rather than
//! over a static HTTP `/v1/models` endpoint.
//!
//! This cross-crate contract originates in `maekon-core` (ADR-001 §7) so
//! `maekon-web`, `maekon-network`, `maekon-api-contracts`, and `src-tauri`
//! share one typed schema without adapter-to-adapter coupling.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::error::CoreError;

/// Default ACP surface used when a caller omits `surface_id`.
pub const DEFAULT_ACP_DISCOVERY_SURFACE_ID: &str = "provider_surface.google.antigravity_acp";

/// A flat selectable model entry returned by ACP `session/new` (`models.availableModels`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AcpModelOption {
    pub model_id: String,
    pub name: String,
}

/// A selectable execution mode entry returned by ACP `session/new` (`modes.availableModes`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AcpModeOption {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// One selectable value inside an ACP `configOptions` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AcpConfigOptionValue {
    pub value: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// A structured configuration group returned by ACP `session/new` (`configOptions`),
/// such as `model`, `thought_level`, or `mode`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AcpConfigOption {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_value: Option<String>,
    #[serde(default)]
    pub options: Vec<AcpConfigOptionValue>,
}

/// Live metadata discovered from an ACP stdio provider via
/// `initialize` -> `session/new` -> bounded `session/close`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AcpSurfaceDiscovery {
    pub surface_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    /// Inform-only agent version reported by `initialize.agentInfo.version`.
    /// Never used as a hard compatibility gate (ADR-036).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<String>,
    pub supports_image_prompts: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_model_id: Option<String>,
    #[serde(default)]
    pub available_models: Vec<AcpModelOption>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_mode_id: Option<String>,
    #[serde(default)]
    pub available_modes: Vec<AcpModeOption>,
    #[serde(default)]
    pub config_options: Vec<AcpConfigOption>,
}

/// Inbound port implemented in `src-tauri` and injected into `maekon-web` to
/// serve `POST /api/ai/providers/acp-discovery`.
#[async_trait]
pub trait AcpSurfaceDiscoveryPort: Send + Sync {
    async fn discover_surface(&self, surface_id: &str) -> Result<AcpSurfaceDiscovery, CoreError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acp_surface_discovery_round_trips_and_skips_none_fields() {
        let minimal = AcpSurfaceDiscovery {
            surface_id: DEFAULT_ACP_DISCOVERY_SURFACE_ID.to_string(),
            protocol_version: Some(1),
            agent_name: None,
            agent_version: None,
            supports_image_prompts: true,
            current_model_id: Some("gemini-4-neon-high".to_string()),
            available_models: vec![AcpModelOption {
                model_id: "gemini-4-neon-high".to_string(),
                name: "Gemini 4 Neon (High)".to_string(),
            }],
            current_mode_id: Some("default".to_string()),
            available_modes: vec![AcpModeOption {
                id: "default".to_string(),
                name: "Default".to_string(),
                description: None,
            }],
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
        };

        let json = serde_json::to_string(&minimal).expect("serialize AcpSurfaceDiscovery");
        assert!(!json.contains("agent_name"));
        assert!(!json.contains("agent_version"));
        assert!(!json.contains("description"));
        let decoded: AcpSurfaceDiscovery =
            serde_json::from_str(&json).expect("deserialize AcpSurfaceDiscovery");
        assert_eq!(decoded, minimal);
    }
}
