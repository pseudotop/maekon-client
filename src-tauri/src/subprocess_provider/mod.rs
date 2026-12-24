mod acp_auth_probe;
pub(crate) mod acp_discovery;
pub(crate) mod admission;
mod analysis_provider;
mod auth_probe;
pub(crate) mod candidate_cli;
mod llm_provider;
mod ocr_provider;
mod parsing;
mod probe_cache;
pub(crate) mod process_tree;
pub(crate) mod runtime;
mod surface_selection;
// `trust` (BinaryTrust / install_path_trust / default_allowed_roots) is
// consumed only by `session_manager::factory::connect_codex_app_server`,
// which is `#[cfg(feature = "analysis")]` — gating the whole module (its
// unit tests included) keeps `--no-default-features` from tripping
// `dead_code` on it (#7743 ctd-W3 A2b follow-up). The consumer side was
// already gated (`#[cfg(feature = "analysis")] use
// crate::subprocess_provider::trust;` in factory.rs); this makes the
// producer side match.
#[cfg(feature = "analysis")]
pub(crate) mod trust;

use maekon_core::error::CoreError;
use maekon_core::ports::ocr_provider::OcrResult;
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::path::Path;
use std::pin::Pin;

use maekon_api_contracts::provider_specs::{
    subprocess_transport as catalog_subprocess_transport, SurfaceCapabilityKind,
};

// ── Re-exports ────────────────────────────────────────────────

pub use acp_discovery::SubprocessAcpDiscoveryAdapter;
pub use analysis_provider::SubprocessAnalysisProvider;
pub use candidate_cli::{
    SubprocessCliCandidateTransport, VerifiedCliRelease, VerifiedCliReleasePolicy,
};
pub use llm_provider::SubprocessLlmProvider;
pub use ocr_provider::SubprocessOcrProvider;
pub(crate) use probe_cache::CliProbeCache;
pub(crate) use runtime::cli_id_for_surface_id;
pub(crate) use runtime::runtime_ready_for_surface;
pub(crate) use runtime::runtime_supported_for_surface;
#[allow(unused_imports)]
pub(crate) use surface_selection::{
    cli_discovery_report_for_detected, detect_known_cli_surfaces,
    preferred_cli_surface_for_capability, preferred_cli_surface_for_config, probe_for_surface_id,
    probe_known_cli_surfaces, select_cli_surface_for_capability, select_cli_surface_for_config,
};

// ── Shared constants ──────────────────────────────────────────

const DEFAULT_SUBPROCESS_TIMEOUT_SECS: u64 = 60;
const CLI_AUTH_PROBE_TIMEOUT_SECS: u64 = 2;
/// Timeout for the codex app-server structured auth probe (E21 #4868 Part 1).
///
/// Unlike the 2s exec text probe (`CLI_AUTH_PROBE_TIMEOUT_SECS`), the
/// `account/read` probe spawns a real `codex app-server` child, runs the
/// `initialize` handshake, AND issues one JSON-RPC round-trip — far heavier — so
/// it gets a more generous budget. The whole connect+request is wrapped in a
/// timeout; on expiry the probe degrades to `Unknown` and the dropped
/// `AppServerProcess` reaps the spawned process group.
// Only imported by `auth_probe.rs`'s already-`#[cfg(feature = "analysis")]`
// `use super::CLI_APP_SERVER_AUTH_PROBE_TIMEOUT_SECS;` — gate the
// definition to match (#7743 ctd-W3 A2b follow-up).
#[cfg(feature = "analysis")]
const CLI_APP_SERVER_AUTH_PROBE_TIMEOUT_SECS: u64 = 8;
const ACTION_SCHEMA_JSON: &str = r#"{
  "type": "object",
  "properties": {
    "target_text": { "type": ["string", "null"] },
    "target_role": { "type": ["string", "null"] },
    "action_type": { "type": "string" },
    "confidence": { "type": "number", "minimum": 0.0, "maximum": 1.0 }
  },
  "required": ["target_text", "target_role", "action_type", "confidence"],
  "additionalProperties": false
}"#;
/// #10050: structured-output schema for the CLI-backed `AnalysisProvider`.
///
/// The object wrapper (`{"suggestions": [...]}`) is deliberate — Claude Code's
/// `--json-schema` and Codex's `--output-schema` both take a JSON **object**
/// schema, so a bare top-level array is not expressible. `parse_suggestions_output`
/// unwraps it and also tolerates a bare array, matching the remote path's
/// tolerant `parse_candidates`.
const SUGGESTION_SCHEMA_JSON: &str = r#"{
  "type": "object",
  "properties": {
    "suggestions": {
      "type": "array",
      "items": {
        "type": "object",
        "properties": {
          "type": { "type": "string", "enum": ["ProductivityTip", "WorkflowOptimization", "ContextBased", "WorkGuidance"] },
          "content": { "type": "string" },
          "confidence": { "type": "number", "minimum": 0.0, "maximum": 1.0 },
          "reasoning": { "type": ["string", "null"] }
        },
        "required": ["type", "content", "confidence", "reasoning"],
        "additionalProperties": false
      }
    }
  },
  "required": ["suggestions"],
  "additionalProperties": false
}"#;

const OCR_SCHEMA_JSON: &str = r#"{
  "type": "object",
  "properties": {
    "results": {
      "type": "array",
      "items": {
        "type": "object",
        "properties": {
          "text": { "type": "string" },
          "x": { "type": "integer" },
          "y": { "type": "integer" },
          "width": { "type": "integer", "minimum": 0 },
          "height": { "type": "integer", "minimum": 0 },
          "confidence": { "type": "number", "minimum": 0.0, "maximum": 1.0 }
        },
        "required": ["text", "x", "y", "width", "height", "confidence"],
        "additionalProperties": false
      }
    }
  },
  "required": ["results"],
  "additionalProperties": false
}"#;

// ── Shared types ──────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedSubprocessCli {
    pub surface_id: String,
    pub executable_path: std::path::PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SubprocessCliVersionStatus {
    NotChecked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
// `Missing`/`StaleProcessEnv` are produced only by the Windows dependency
// evaluation path — dead on other targets by design.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub enum SubprocessCliDependencyStatus {
    Ready,
    Missing,
    StaleProcessEnv,
    NotRequired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SubprocessCliDiscoveryReport {
    pub candidate_name: String,
    #[serde(skip_serializing)]
    pub executable_path: String,
    pub executable_hint: String,
    pub version_status: SubprocessCliVersionStatus,
    pub dependency_status: SubprocessCliDependencyStatus,
    pub status_reason: Option<String>,
    pub env_refresh_required: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubprocessCliAuthStatus {
    Authenticated,
    Unauthenticated,
    Unsupported,
    StaleSession,
    InteractiveRequired,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbedSubprocessCli {
    pub detected: DetectedSubprocessCli,
    pub auth_status: SubprocessCliAuthStatus,
    pub auth_detail: Option<String>,
}

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Copy)]
struct SubprocessInvocationRuntime {
    llm_invoke:
        for<'a> fn(&'a SubprocessLlmProvider, &'a str) -> BoxFuture<'a, Result<String, CoreError>>,
    ocr_invoke: for<'a> fn(
        &'a SubprocessOcrProvider,
        &'a Path,
        &'a Path,
    ) -> BoxFuture<'a, Result<String, CoreError>>,
}

#[derive(Debug, Clone, Deserialize)]
struct SubprocessOcrEnvelope {
    results: Vec<OcrResult>,
}

// ── Internal helper re-exports for submodules ─────────────────

use parsing::write_prompt_and_collect_output_contained;
pub(crate) use parsing::{
    append_codex_reasoning_effort, append_model_flag, append_oneshot_flags,
    append_session_tool_restriction_flags, classify_subprocess_error_with_redactions,
    disable_claude_attachments, sanitize_subprocess_error_output, write_prompt_and_collect_output,
    SubprocessKind, DEFAULT_CODEX_SUBPROCESS_MODEL,
};
#[allow(unused_imports)]
use parsing::{
    build_codex_ocr_prompt, build_intent_prompt, build_path_based_ocr_prompt, find_executable,
    is_gemini_json_flag_error, parse_interpreted_action_output, parse_ocr_output,
    truncate_for_error, write_subprocess_ocr_image,
};
use runtime::invocation_runtime_for_surface;

fn default_llm_model_for_surface(surface_id: &str) -> Result<Option<String>, String> {
    maekon_api_contracts::provider_specs::default_surface_model(
        surface_id,
        SurfaceCapabilityKind::Llm,
    )
}

fn default_ocr_model_for_surface(surface_id: &str) -> Result<Option<String>, String> {
    maekon_api_contracts::provider_specs::default_surface_model(
        surface_id,
        SurfaceCapabilityKind::Ocr,
    )
}

fn provider_name_for_surface_id(surface_id: &str) -> Result<String, String> {
    Ok(format!("subprocess-{}", cli_id_for_surface_id(surface_id)?))
}
