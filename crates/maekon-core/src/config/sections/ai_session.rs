//! AI session configuration — concurrent session limits, timeouts, and audit retention.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiSessionConfig {
    #[serde(default = "default_max_concurrent")]
    pub max_concurrent_sessions: u32,
    #[serde(default = "default_idle_timeout")]
    pub idle_timeout_secs: u64,
    #[serde(default = "default_session_timeout")]
    pub session_timeout_secs: u64,
    #[serde(default = "default_audit_retention")]
    pub audit_retention_days: u32,
    #[serde(default = "default_health_check")]
    pub health_check_interval_secs: u64,
    #[serde(default = "default_max_history")]
    pub max_history_turns: u32,
    #[serde(default = "default_permission_mode")]
    pub permission_mode: String,
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,
    #[serde(default = "default_max_output_tokens")]
    pub max_output_tokens: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<serde_json::Value>,
    /// Daily token budget (input + output combined). 0 = unlimited.
    #[serde(default)]
    pub daily_token_budget: u64,
    /// ACP execution mode new CLI chat sessions start in (#14325). A session
    /// applies it only when [`crate::acp_mode_policy::keeps_approvals`] does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_mode: Option<String>,
    /// ACP thinking level (`thought_level`) new CLI chat sessions start with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_thought_level: Option<String>,
}

impl Default for AiSessionConfig {
    fn default() -> Self {
        Self {
            max_concurrent_sessions: default_max_concurrent(),
            idle_timeout_secs: default_idle_timeout(),
            session_timeout_secs: default_session_timeout(),
            audit_retention_days: default_audit_retention(),
            health_check_interval_secs: default_health_check(),
            max_history_turns: default_max_history(),
            permission_mode: default_permission_mode(),
            max_retries: default_max_retries(),
            max_output_tokens: default_max_output_tokens(),
            thinking: None,
            daily_token_budget: 0,
            acp_mode: None,
            acp_thought_level: None,
        }
    }
}

fn default_max_concurrent() -> u32 {
    3
}
fn default_idle_timeout() -> u64 {
    300
}
fn default_session_timeout() -> u64 {
    600
}
fn default_audit_retention() -> u32 {
    30
}
fn default_health_check() -> u64 {
    30
}
fn default_max_history() -> u32 {
    100
}
fn default_permission_mode() -> String {
    "dontAsk".to_string()
}
fn default_max_retries() -> u32 {
    3
}
fn default_max_output_tokens() -> u32 {
    4096
}
