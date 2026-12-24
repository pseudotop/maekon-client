use std::path::Path;
use std::sync::Arc;

use chrono::Utc;
use maekon_api_contracts::support::{ResourceUsageSnapshotDto, RuntimeLogSnapshotDto};
use maekon_core::config::{AppConfig, PiiFilterLevel, SttProviderKind};
use maekon_core::config_manager::AiEgress;
use maekon_core::ports::consent_manager::ConsentGate;
use maekon_core::ports::pii_sanitizer::PiiSanitizer;
use maekon_core::resource_budget;
use tauri::command;

use crate::ai_invocation_evidence::{
    evidence_path, http_chat_invocation_verified, session_factory_credential,
};
use crate::ai_readiness::{
    build_ai_readiness_snapshot_with_local_preflight, probe_local_chat_preflight,
};
use crate::feature_capabilities::{
    build_feature_capability_snapshot_with_probes,
    probe_provider_surface_endpoint as probe_provider_surface_endpoint_impl,
    FeatureCapabilitySnapshot, FeatureCapabilityState, ProviderEndpointProbeResult,
};
use crate::ipc_error::IpcError;
use crate::runtime_state::{
    AiSessionRuntimeState, AppState, ConfigRuntimeState, SecretBackendCapabilities,
    SecretBackendState,
};
use crate::services::log_helpers;
use crate::session_manager::SessionManagerImpl;
use crate::window_state::main_window_on_screen;

const DEFAULT_LOG_LINE_LIMIT: usize = 200;
const MAX_LOG_LINE_LIMIT: usize = 500;
const MAX_FRONTEND_LOG_MESSAGE_LEN: usize = 4_000;
const MAX_FRONTEND_LOG_CONTEXT_LEN: usize = 12_000;

fn sanitize_runtime_log_snapshot(
    snapshot: RuntimeLogSnapshotDto,
    sanitizer: Option<&dyn PiiSanitizer>,
) -> RuntimeLogSnapshotDto {
    let Some(sanitizer) = sanitizer else {
        return snapshot;
    };

    // #6261: this snapshot is a support/share surface — it is rendered in the UI
    // and copied to the clipboard verbatim. Sanitize at Strict (not Standard) so
    // mask_api_keys (sk-/pk-/ghp_/AKIA/xoxb-/"Bearer <token>"/PEM PRIVATE KEY
    // blocks), mask_ip_addresses, and mask_passport run before any secret that
    // landed in a logged endpoint URL / structured field can be exfiltrated.
    // Standard masks only IBAN/email/phone/card/KR-ID/SSN/user-path.
    RuntimeLogSnapshotDto {
        generated_at: snapshot.generated_at,
        log_dir: sanitizer.sanitize_text(&snapshot.log_dir, PiiFilterLevel::Strict),
        log_file: snapshot
            .log_file
            .map(|file| sanitizer.sanitize_text(&file, PiiFilterLevel::Strict)),
        line_count: snapshot.line_count,
        recent_text: sanitizer.sanitize_text(&snapshot.recent_text, PiiFilterLevel::Strict),
    }
}

fn runtime_log_snapshot_from_dir(
    log_dir: &Path,
    line_limit: usize,
    sanitizer: Option<&dyn PiiSanitizer>,
) -> Result<RuntimeLogSnapshotDto, String> {
    let latest_log = log_helpers::newest_log_file(log_dir)?;
    let (log_file, line_count, recent_text) = if let Some(path) = latest_log {
        let (line_count, recent_text) = log_helpers::tail_log_file(&path, line_limit)?;
        (Some(path.display().to_string()), line_count, recent_text)
    } else {
        (None, 0, String::new())
    };

    let snapshot = RuntimeLogSnapshotDto {
        generated_at: Utc::now().to_rfc3339(),
        log_dir: log_dir.display().to_string(),
        log_file,
        line_count,
        recent_text,
    };

    Ok(sanitize_runtime_log_snapshot(snapshot, sanitizer))
}

pub(crate) fn sanitize_frontend_surface(surface: &str) -> String {
    let trimmed = surface.trim();
    if trimmed.is_empty() {
        return "unknown".to_string();
    }

    let normalized: String = trimmed
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '-'
            }
        })
        .collect();

    normalized.trim_matches('-').to_string()
}

pub(crate) fn truncate_log_field(value: String, limit: usize) -> String {
    if value.len() <= limit {
        return value;
    }

    // Walk back to the previous UTF-8 char boundary so we never panic on
    // multi-byte sequences (Korean, emoji, accented Latin, etc.) that
    // straddle the byte limit.
    let mut cut = limit;
    while cut > 0 && !value.is_char_boundary(cut) {
        cut -= 1;
    }

    let mut truncated = value;
    truncated.truncate(cut);
    truncated.push_str(" …(truncated)");
    truncated
}

fn emit_frontend_log(level: &str, surface: &str, message: String, context: Option<String>) {
    match (level, context.as_deref()) {
        ("trace", Some(context)) => tracing::trace!(
            target: "webview.console",
            surface = %surface,
            message = %message,
            context = %context,
            "frontend runtime log"
        ),
        ("trace", None) => tracing::trace!(
            target: "webview.console",
            surface = %surface,
            message = %message,
            "frontend runtime log"
        ),
        ("debug", Some(context)) => tracing::debug!(
            target: "webview.console",
            surface = %surface,
            message = %message,
            context = %context,
            "frontend runtime log"
        ),
        ("debug", None) => tracing::debug!(
            target: "webview.console",
            surface = %surface,
            message = %message,
            "frontend runtime log"
        ),
        ("info", Some(context)) => tracing::info!(
            target: "webview.console",
            surface = %surface,
            message = %message,
            context = %context,
            "frontend runtime log"
        ),
        ("info", None) => tracing::info!(
            target: "webview.console",
            surface = %surface,
            message = %message,
            "frontend runtime log"
        ),
        ("warn", Some(context)) => tracing::warn!(
            target: "webview.console",
            surface = %surface,
            message = %message,
            context = %context,
            "frontend runtime log"
        ),
        ("warn", None) => tracing::warn!(
            target: "webview.console",
            surface = %surface,
            message = %message,
            "frontend runtime log"
        ),
        ("error", Some(context)) => tracing::error!(
            target: "webview.console",
            surface = %surface,
            message = %message,
            context = %context,
            "frontend runtime log"
        ),
        ("error", None) => tracing::error!(
            target: "webview.console",
            surface = %surface,
            message = %message,
            "frontend runtime log"
        ),
        _ => {}
    }
}

/// Query automation status — returns the value derived from user settings.
#[command]
pub async fn get_automation_status(
    state: tauri::State<'_, ConfigRuntimeState>,
) -> Result<bool, IpcError> {
    Ok(state.config_manager().get().automation.enabled)
}

/// Secret backend capability snapshot for desktop runtime surfaces.
#[command]
pub async fn get_secret_backend_capabilities(
    state: tauri::State<'_, SecretBackendState>,
) -> Result<SecretBackendCapabilities, IpcError> {
    Ok(state.0.clone())
}

#[derive(serde::Serialize)]
pub struct DesktopCapabilities {
    #[serde(flatten)]
    capabilities: Option<FeatureCapabilitySnapshot>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    managed_ai_blocked: Vec<AiEgress>,
}

impl DesktopCapabilities {
    pub(crate) async fn collect(
        managed_ai_only: Option<bool>,
        config: &AppConfig,
        inspect: impl std::future::Future<Output = FeatureCapabilitySnapshot>,
    ) -> Self {
        // Opening Support or Settings must not spawn a CLI, probe a provider,
        // read credentials, or record a fictitious request in the ledger.
        let capabilities = if managed_ai_only == Some(true) {
            None
        } else {
            Some(inspect.await)
        };
        Self {
            capabilities,
            managed_ai_blocked: blocked_ai_surfaces(
                config,
                AiEgress::blocked,
                AiEgress::unverifiable_blocked(),
            ),
        }
    }
}

// Keep configured URLs, credentials and the organization's host list out of IPC.
// STT has a default endpoint even when using on-device speech recognition.
pub(crate) fn blocked_ai_surfaces(
    config: &AppConfig,
    blocked: impl Fn(&str) -> bool,
    cli_blocked: bool,
) -> Vec<AiEgress> {
    use crate::ai_readiness::managed_oauth_transport_url;
    use maekon_api_contracts::provider_specs::ProviderTransportKind;
    use maekon_core::config::{
        AiAccessMode, ExternalApiEndpoint, LlmProviderType, OcrProviderType,
    };
    use maekon_core::provider_surface::{provider_surface_spec, ProviderSurfaceTransport};

    let ai = &config.ai_provider;
    let mode = ai.access_mode.normalized_for_ai_surfaces();
    let transport = |api: &ExternalApiEndpoint| {
        api.surface_id
            .as_deref()
            .and_then(provider_surface_spec)
            .map(|spec| spec.transport)
    };
    let oauth_blocked = |api: Option<&ExternalApiEndpoint>, kind| {
        managed_oauth_transport_url(api, kind).is_some_and(&blocked)
    };
    let ocr =
        ai.ocr_api
            .as_ref()
            .is_some_and(|api| match (mode, transport(api), ai.ocr_provider) {
                (AiAccessMode::LocalModel, _, _) => false,
                (
                    AiAccessMode::ProviderSubscriptionCli,
                    Some(ProviderSurfaceTransport::SubprocessCli),
                    _,
                ) => cli_blocked,
                (AiAccessMode::ProviderOAuth, Some(ProviderSurfaceTransport::ManagedOAuth), _) => {
                    oauth_blocked(Some(api), ProviderTransportKind::Ocr)
                }
                (_, _, OcrProviderType::Remote) => blocked(&api.endpoint),
                _ => false,
            });
    let llm = match (
        mode,
        ai.llm_provider,
        ai.llm_api.as_ref().and_then(transport),
    ) {
        (AiAccessMode::ProviderSubscriptionCli, _, _) => cli_blocked,
        (AiAccessMode::LocalModel, _, _) | (_, LlmProviderType::Local, _) => {
            blocked(&crate::session_manager::factory::resolve_local_llm_target(ai).base_url)
        }
        (AiAccessMode::ProviderOAuth, _, Some(ProviderSurfaceTransport::ManagedOAuth) | None) => {
            oauth_blocked(ai.llm_api.as_ref(), ProviderTransportKind::Llm)
        }
        _ => ai
            .llm_api
            .as_ref()
            .is_some_and(|api| blocked(&api.endpoint)),
    };
    // A Chat session can fall back to its catalog transport when saved
    // provider metadata does not match the selected surface.
    let chat = crate::ai_invocation_evidence::HttpChatTarget::resolve(ai)
        .is_some_and(|target| blocked(&target.url));
    // Analysis uses the saved primary and fallback even when Chat or
    // automation resolves a different catalog URL.
    #[cfg(feature = "analysis")]
    let analysis = match (mode, &ai.llm_api) {
        (AiAccessMode::ProviderSubscriptionCli, _) => false,
        (_, Some(api))
            if crate::ai_readiness::local_model_analysis_endpoints_are_runtime_compatible(ai) =>
        {
            std::iter::once(api)
                .chain(&ai.llm_api_fallback)
                .any(|api| blocked(&api.endpoint))
        }
        _ => false,
    };
    #[cfg(feature = "analysis")]
    let llm = llm || analysis;
    let mut surfaces = Vec::new();
    if ocr {
        surfaces.push(AiEgress::Ocr);
    }
    if llm || chat {
        surfaces.push(AiEgress::Llm);
    }
    if matches!(config.audio.stt_provider, SttProviderKind::Cloud)
        && blocked(&config.audio.cloud_stt_endpoint)
    {
        surfaces.push(AiEgress::Stt);
    }
    #[cfg(feature = "analysis")]
    if config.analysis.embedding.enabled {
        use crate::agent_runtime::embedding_setup::OLLAMA_LOOPBACK_ENDPOINT;
        use maekon_core::config::EmbeddingProviderType;
        let embedding = &config.analysis.embedding;
        let url = match embedding.provider {
            EmbeddingProviderType::Remote => Some(
                embedding
                    .remote_endpoint
                    .as_deref()
                    .unwrap_or(OLLAMA_LOOPBACK_ENDPOINT),
            ),
            #[cfg(not(feature = "embedding"))]
            EmbeddingProviderType::Local => Some(OLLAMA_LOOPBACK_ENDPOINT),
            #[cfg(feature = "embedding")]
            EmbeddingProviderType::Local => None,
        };
        if url.is_some_and(blocked) {
            surfaces.push(AiEgress::Embedding);
        }
    }
    surfaces
}

/// Generic feature capability + maturity snapshot for desktop runtime surfaces.
#[command]
pub async fn get_feature_capabilities(
    window: tauri::WebviewWindow,
    managed_ai_only: Option<bool>,
    feature_state: tauri::State<'_, FeatureCapabilityState>,
    app_state: tauri::State<'_, AppState>,
    config_state: tauri::State<'_, ConfigRuntimeState>,
    ai_state: tauri::State<'_, AiSessionRuntimeState>,
) -> Result<DesktopCapabilities, IpcError> {
    let inspect = async {
        feature_capability_snapshot(
            &feature_state,
            &app_state,
            &config_state,
            ai_state.manager_impl(),
            main_window_on_screen(&window),
        )
        .await
    };
    let config = config_state.config_manager().snapshot();
    Ok(DesktopCapabilities::collect(managed_ai_only, &config, inspect).await)
}

/// The snapshot `get_feature_capabilities` returns. `session_manager` is the
/// factory HTTP Chat sessions come from, so recorded invocation evidence is
/// checked against the credential a session would send (#12530). `in_use` tells
/// whether AI CLIs may be started again to see if they are still signed in.
pub(crate) async fn feature_capability_snapshot(
    feature_state: &FeatureCapabilityState,
    app_state: &AppState,
    config_state: &ConfigRuntimeState,
    session_manager: Option<Arc<SessionManagerImpl>>,
    in_use: bool,
) -> FeatureCapabilitySnapshot {
    let detected = feature_state.cli_probes.surfaces(in_use).await;
    let mut snapshot =
        build_feature_capability_snapshot_with_probes(&feature_state.secret_backend, &detected)
            .await;
    let current_config = config_state.config_manager().get();
    let evidence_path = evidence_path();
    let (local_chat_preflight, http_chat_verified) = tokio::join!(
        probe_local_chat_preflight(&current_config.ai_provider),
        http_chat_invocation_verified(
            &current_config.ai_provider,
            |surface_id, url| session_factory_credential(
                session_manager.as_deref(),
                surface_id,
                url
            ),
            evidence_path.as_deref(),
        ),
    );
    let consent =
        ConsentGate::from_ref(app_state.capture.consent_manager.as_ref()).permissions_snapshot();
    snapshot.ai_readiness = Some(build_ai_readiness_snapshot_with_local_preflight(
        &snapshot,
        &current_config,
        &app_state.config,
        &consent,
        Some(local_chat_preflight),
        http_chat_verified,
    ));
    snapshot
}

/// Probe the currently configured provider endpoint for a direct/self-hosted surface.
///
/// #7698 S2: `allow_external_egress` is a WebView-supplied UI toggle and is
/// NEVER, by itself, sufficient authority for this backend-issued outbound
/// network probe. The actual security decision is resolved SERVER-SIDE here
/// from the live `ConsentManager` snapshot and passed down to
/// `probe_provider_surface_endpoint_impl`, which treats the caller flag as at
/// most an additional opt-in on top of it (see
/// `evaluate_provider_endpoint_probe_policy`).
#[command]
pub async fn probe_provider_surface_endpoint(
    state: tauri::State<'_, AppState>,
    surface_id: String,
    endpoint_kind: String,
    endpoint: String,
    allow_external_egress: Option<bool>,
) -> Result<ProviderEndpointProbeResult, IpcError> {
    let consent =
        ConsentGate::from_ref(state.capture.consent_manager.as_ref()).permissions_snapshot();

    Ok(probe_provider_surface_endpoint_impl(
        &surface_id,
        &endpoint_kind,
        &endpoint,
        allow_external_egress.unwrap_or(false),
        &consent,
    )
    .await)
}

#[command]
pub async fn get_runtime_log_snapshot(
    line_limit: Option<usize>,
) -> Result<RuntimeLogSnapshotDto, IpcError> {
    let line_limit = line_limit
        .unwrap_or(DEFAULT_LOG_LINE_LIMIT)
        .clamp(10, MAX_LOG_LINE_LIMIT);
    let sanitizer = maekon_vision::privacy::VisionPiiSanitizer;
    runtime_log_snapshot_from_dir(
        &log_helpers::runtime_log_dir(),
        line_limit,
        Some(&sanitizer),
    )
    .map_err(|msg| IpcError::new("internal.generic", msg))
}

/// Extended local diagnostics snapshot returned by `get_resource_usage_snapshot`
/// (`MK-SYSOPT-01.2`, #14406).
///
/// Flattens [`ResourceUsageSnapshotDto`] to stay wire-compatible with existing
/// consumers while exposing current host-pressure regime, backpressure state,
/// confirm-recovery hysteresis ticks remaining, deferred heavy task count, and
/// active/deferred CLI subprocess counters with `#[serde(default)]`.
///
/// LOCAL ONLY (ADR-016): zero external egress.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ResourceUsageDiagnosticsSnapshot {
    #[serde(flatten)]
    pub base: ResourceUsageSnapshotDto,
    #[serde(default)]
    pub host_pressure_regime: maekon_core::models::system::HostPressureRegime,
    #[serde(default)]
    pub backpressure_state: maekon_core::capture_gate::host_pressure::BackpressureStateKind,
    #[serde(default)]
    pub recovery_hysteresis_remaining_ticks: u32,
    #[serde(default)]
    pub deferred_heavy_tasks: u64,
    #[serde(default)]
    pub active_subprocesses: u64,
    #[serde(default)]
    pub deferred_subprocesses: u64,
}

pub(crate) fn assemble_resource_usage_diagnostics(
    generated_at: String,
    sample: Option<crate::memory_profiler::ResourceUsageSample>,
    backpressure: crate::scheduler::host_backpressure::HostBackpressureDiagnostics,
    subprocess: crate::subprocess_provider::admission::SubprocessDiagnosticsSnapshot,
) -> ResourceUsageDiagnosticsSnapshot {
    let base = match sample {
        Some(sample) => ResourceUsageSnapshotDto {
            generated_at,
            rss_bytes: sample.rss_bytes,
            cpu_percent: sample.cpu_percent,
            rss_budget_bytes: resource_budget::RSS_BUDGET_BYTES,
            cpu_budget_percent: resource_budget::CPU_BUDGET_PERCENT,
            rss_within_budget: resource_budget::rss_within_budget(sample.rss_bytes),
            cpu_within_budget: resource_budget::cpu_within_budget(sample.cpu_percent),
            measured: true,
        },
        // Unsupported platform / restricted process visibility: report the
        // budget but mark it unmeasured, and do NOT signal a false breach.
        None => ResourceUsageSnapshotDto {
            generated_at,
            rss_bytes: 0,
            cpu_percent: 0.0,
            rss_budget_bytes: resource_budget::RSS_BUDGET_BYTES,
            cpu_budget_percent: resource_budget::CPU_BUDGET_PERCENT,
            rss_within_budget: true,
            cpu_within_budget: true,
            measured: false,
        },
    };

    ResourceUsageDiagnosticsSnapshot {
        base,
        host_pressure_regime: backpressure.host_pressure_regime,
        backpressure_state: backpressure.backpressure_state,
        recovery_hysteresis_remaining_ticks: backpressure.recovery_hysteresis_remaining_ticks,
        deferred_heavy_tasks: backpressure.deferred_heavy_tasks,
        active_subprocesses: subprocess.active_subprocesses,
        deferred_subprocesses: subprocess.deferred_subprocesses,
    }
}

/// #7918 / #14406: local diagnostics snapshot of the desktop agent's OWN
/// process RSS + CPU, host memory pressure regime, backpressure hysteresis,
/// and CLI subprocess admission counters.
///
/// LOCAL ONLY: this samples the current process via sysinfo and reads
/// process-local backpressure/subprocess counters for the local dashboard /
/// bug-report surface. Nothing here egresses (ADR-016).
pub(crate) async fn get_resource_usage_snapshot_from(
    backpressure: &crate::scheduler::host_backpressure::HostBackpressureState,
    subprocess_gate: &crate::subprocess_provider::admission::SubprocessAdmissionGate,
) -> Result<ResourceUsageDiagnosticsSnapshot, IpcError> {
    // sysinfo CPU sampling needs two refreshes separated by a short interval,
    // so `sample_self_resource_usage` BLOCKS for that window — run it off the
    // async executor so it never stalls a tokio worker.
    let sample = tokio::task::spawn_blocking(crate::memory_profiler::sample_self_resource_usage)
        .await
        .map_err(|e| {
            IpcError::new(
                "internal.generic",
                format!("resource sample task failed: {e}"),
            )
        })?;

    Ok(assemble_resource_usage_diagnostics(
        Utc::now().to_rfc3339(),
        sample,
        backpressure.diagnostics_snapshot(),
        subprocess_gate.diagnostics_snapshot(),
    ))
}

#[command]
pub async fn get_resource_usage_snapshot() -> Result<ResourceUsageDiagnosticsSnapshot, IpcError> {
    get_resource_usage_snapshot_from(
        crate::scheduler::host_backpressure::global_host_backpressure(),
        crate::subprocess_provider::admission::global_subprocess_admission_gate(),
    )
    .await
}

#[command]
pub async fn record_frontend_log(
    surface: String,
    level: String,
    message: String,
    context: Option<String>,
) -> Result<(), IpcError> {
    let surface = sanitize_frontend_surface(&surface);
    let surface = if surface.is_empty() {
        "unknown".to_string()
    } else {
        surface
    };
    // #7067: sanitize frontend-supplied strings for PII before they reach the
    // durable on-disk log, matching report_frontend_error (error_report.rs). The
    // frontend log bridge forwards raw console.error/onerror/unhandledrejection
    // payloads, which can carry emails / tokens / file paths / IPs. Sanitize at
    // Strict (not Standard) — matching the sibling get_runtime_log_snapshot — so
    // mask_api_keys (sk-/pk-/ghp_/AKIA/xoxb-/"Bearer <token>"/PEM PRIVATE KEY),
    // mask_ip_addresses, and mask_passport run before any secret that lands in a
    // frontend log line is persisted (and later re-emitted via the diagnostics
    // bundle). Standard masks only IBAN/email/phone/card/KR-ID/SSN/user-path,
    // leaving API keys / Bearer tokens / IPs intact. Runs after trim+truncate.
    let message = truncate_log_field(message.trim().to_string(), MAX_FRONTEND_LOG_MESSAGE_LEN);
    let message =
        maekon_vision::privacy::sanitize_title_with_level(&message, PiiFilterLevel::Strict);
    let context = context
        .map(|value| truncate_log_field(value.trim().to_string(), MAX_FRONTEND_LOG_CONTEXT_LEN))
        .filter(|value| !value.is_empty())
        .map(|value| {
            maekon_vision::privacy::sanitize_title_with_level(&value, PiiFilterLevel::Strict)
        });

    let level = match level.trim().to_ascii_lowercase().as_str() {
        "trace" => "trace",
        "debug" => "debug",
        "info" => "info",
        "warn" | "warning" => "warn",
        "error" => "error",
        other => {
            return Err(IpcError::new(
                "validation.invalid_arguments",
                format!("Unsupported frontend log level: {other}"),
            ));
        }
    };
    emit_frontend_log(level, &surface, message, context);

    Ok(())
}

// #7683 F2: preview_update was removed as a residual dead IPC duplicate — the
// UpdatePanel.tsx frontend component drives update status/actions through the
// embedded HTTP API (fetchUpdateStatus/postUpdateAction in api/client.ts)
// instead. Zero callers of this IPC anywhere in crates/maekon-web/frontend/src.

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::thread;
    use std::time::Duration;

    struct MarkerSanitizer;

    impl PiiSanitizer for MarkerSanitizer {
        fn sanitize_text(&self, text: &str, level: PiiFilterLevel) -> String {
            // #5857: the Windows path separator is '\\' — a hardcoded POSIX path
            // ("/Users/alice") would not match the real path that tempdir creates,
            // so it would fail to produce the marker. Assemble it from the OS
            // separator so the wiring check carries the same meaning on both platforms.
            let sep = std::path::MAIN_SEPARATOR;
            let user_path = format!("{sep}Users{sep}alice");
            // Email + user-path mask at Standard and above.
            let mut out = text
                .replace("alice@example.com", "[EMAIL]")
                .replace(&user_path, "[USER]");
            // #6261: API-key/secret masking mirrors the real VisionPiiSanitizer
            // cascade — mask_api_keys runs ONLY at Strict. This makes the test a
            // genuine regression guard: if the snapshot sanitizer regresses to
            // Standard, the provider secret survives and the assertion below
            // fails (the previous level-agnostic mock masked unconditionally,
            // giving false confidence).
            if level == PiiFilterLevel::Strict {
                out = out.replace("sk-ant-secret", "[PROVIDER_SECRET]");
            }
            out
        }
    }

    #[test]
    fn runtime_log_snapshot_returns_empty_when_directory_is_missing() {
        let dir = PathBuf::from("/nonexistent/maekon-log-tests");
        let snapshot =
            runtime_log_snapshot_from_dir(&dir, 50, None).expect("snapshot should still succeed");

        assert_eq!(snapshot.log_dir, dir.display().to_string());
        assert!(snapshot.log_file.is_none());
        assert_eq!(snapshot.line_count, 0);
        assert!(snapshot.recent_text.is_empty());
    }

    #[test]
    fn runtime_log_snapshot_reads_tail_of_newest_file() {
        let temp = tempfile::tempdir().expect("tempdir");
        let older = temp.path().join("maekon.log.older");
        let newer = temp.path().join("maekon.log.newer");

        fs::write(&older, "old-1\nold-2\n").expect("write older log");
        thread::sleep(Duration::from_millis(20));
        fs::write(&newer, "new-1\nnew-2\nnew-3\n").expect("write newer log");

        let snapshot =
            runtime_log_snapshot_from_dir(temp.path(), 2, None).expect("snapshot should succeed");
        let log_file = snapshot.log_file.expect("newest file should be selected");

        assert_eq!(snapshot.log_dir, temp.path().display().to_string());
        assert!(log_file.ends_with("maekon.log.newer"));
        assert_eq!(snapshot.line_count, 2);
        assert_eq!(snapshot.recent_text, "new-2\nnew-3");
    }

    #[test]
    fn runtime_log_snapshot_sanitizes_support_display_and_copy_text() {
        let temp = tempfile::tempdir().expect("tempdir");
        let user_dir = temp.path().join("Users").join("alice").join("Library");
        fs::create_dir_all(&user_dir).expect("create nested log dir");
        let log = user_dir.join("maekon.log");
        fs::write(
            &log,
            "provider failed for alice@example.com\nendpoint token sk-ant-secret\n",
        )
        .expect("write log");
        let sanitizer = MarkerSanitizer;

        let snapshot = runtime_log_snapshot_from_dir(&user_dir, 20, Some(&sanitizer))
            .expect("snapshot should succeed");

        let sep = std::path::MAIN_SEPARATOR;
        let raw_user_path = format!("{sep}Users{sep}alice");
        assert!(snapshot.log_dir.contains("[USER]"));
        assert!(!snapshot.log_dir.contains(&raw_user_path));
        let log_file = snapshot.log_file.expect("log file should be selected");
        assert!(log_file.contains("[USER]"));
        assert!(!log_file.contains(&raw_user_path));
        assert!(snapshot.recent_text.contains("[EMAIL]"));
        assert!(snapshot.recent_text.contains("[PROVIDER_SECRET]"));
        assert!(!snapshot.recent_text.contains("alice@example.com"));
        assert!(!snapshot.recent_text.contains("sk-ant-secret"));
    }

    #[test]
    fn record_frontend_log_masks_api_keys_and_ips_at_strict() {
        // #7067 regression: the frontend log bridge must sanitize at Strict so
        // API keys / Bearer tokens / IPs are masked before they reach the durable
        // on-disk runtime log. Before the fix (Standard level), mask_api_keys /
        // mask_ip_addresses did not run and these secrets were persisted verbatim.
        // We capture the tracing output the command emits and assert the secrets
        // are masked — this fails at Standard and passes at Strict.
        use std::io::Write;
        use std::sync::{Arc, Mutex};
        use tracing_subscriber::fmt::MakeWriter;

        #[derive(Clone)]
        struct CapturingWriter(Arc<Mutex<Vec<u8>>>);

        impl Write for CapturingWriter {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().expect("buffer lock").extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        impl<'a> MakeWriter<'a> for CapturingWriter {
            type Writer = CapturingWriter;
            fn make_writer(&'a self) -> Self::Writer {
                self.clone()
            }
        }

        let buffer = Arc::new(Mutex::new(Vec::<u8>::new()));
        let subscriber = tracing_subscriber::fmt()
            .with_writer(CapturingWriter(buffer.clone()))
            .with_ansi(false)
            .with_max_level(tracing::Level::TRACE)
            .finish();

        // `with_default` binds the subscriber to this thread; the current-thread
        // runtime polls the (fully synchronous) command body on the same thread,
        // so the emitted event is captured into `buffer`.
        tracing::subscriber::with_default(subscriber, || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("current-thread runtime");
            runtime.block_on(async {
                record_frontend_log(
                    "diagnostics".to_string(),
                    "error".to_string(),
                    "fetch failed with key sk-livesecretABCDEFGH at 203.0.113.7".to_string(),
                    Some(
                        "Authorization Bearer abcdefghijklmnop rejected from 198.51.100.23"
                            .to_string(),
                    ),
                )
                .await
                .expect("record_frontend_log should succeed");
            });
        });

        let output = String::from_utf8(buffer.lock().expect("buffer lock").clone())
            .expect("captured tracing output is valid UTF-8");

        // Strict-only masks must have run.
        assert!(
            output.contains("[API_KEY]"),
            "expected API key / Bearer token to be masked, got: {output}"
        );
        assert!(
            output.contains("[IP]"),
            "expected IP addresses to be masked, got: {output}"
        );
        // Raw secrets must NOT survive into the durable log.
        assert!(
            !output.contains("sk-livesecretABCDEFGH"),
            "raw API key leaked into log: {output}"
        );
        assert!(
            !output.contains("abcdefghijklmnop"),
            "raw Bearer token leaked into log: {output}"
        );
        assert!(
            !output.contains("203.0.113.7"),
            "raw IP leaked into log: {output}"
        );
        assert!(
            !output.contains("198.51.100.23"),
            "raw IP leaked into log: {output}"
        );
    }

    #[test]
    fn sanitize_frontend_surface_normalizes_unsafe_characters() {
        assert_eq!(
            sanitize_frontend_surface("tracking panel/main"),
            "tracking-panel-main"
        );
        assert_eq!(sanitize_frontend_surface(""), "unknown");
    }
}

#[cfg(test)]
mod managed_host_tests {
    #[cfg(feature = "analysis")]
    #[test]
    fn diagnostics_only_name_blocked_surfaces_and_cover_fallbacks() {
        use super::*;
        use maekon_core::config::{EmbeddingProviderType, LlmProviderType, OcrProviderType};
        let mut config = AppConfig::default_config();
        config.ai_provider.ocr_provider = OcrProviderType::Remote;
        config.ai_provider.llm_provider = LlmProviderType::Remote;
        assert!(blocked_ai_surfaces(&config, |_| true, true).is_empty());
        let api = |url: &str| {
            serde_json::from_value(serde_json::json!({
                "endpoint": url, "api_key": "private"
            }))
            .unwrap()
        };
        config.ai_provider.llm_api_fallback = Some(api("https://fallback.test"));
        assert!(blocked_ai_surfaces(&config, |_| true, true).is_empty());
        config.ai_provider.ocr_api = Some(api("https://ocr.test"));
        config.ai_provider.llm_api = Some(api("https://primary.test"));
        config.audio.stt_provider = SttProviderKind::Cloud;
        config.audio.cloud_stt_endpoint = "https://speech.test".into();
        config.analysis.embedding.enabled = true;
        config.analysis.embedding.provider = EmbeddingProviderType::Remote;
        config.analysis.embedding.remote_endpoint = Some("https://embedding.test".into());
        for (url, surface) in [
            ("https://ocr.test", AiEgress::Ocr),
            ("https://primary.test", AiEgress::Llm),
            ("https://fallback.test", AiEgress::Llm),
            ("https://speech.test", AiEgress::Stt),
            ("https://embedding.test", AiEgress::Embedding),
        ] {
            assert_eq!(
                blocked_ai_surfaces(&config, |value| value == url, false),
                [surface]
            );
        }
        let denied = blocked_ai_surfaces(&config, |_| true, true);
        assert_eq!(
            serde_json::to_string(&denied).unwrap(),
            r#"["ocr","llm","stt","embedding"]"#
        );
        assert!(blocked_ai_surfaces(&config, |_| false, false).is_empty());
        config.analysis.embedding.enabled = false;
        assert!(blocked_ai_surfaces(&config, |u| u.contains("embedding"), true).is_empty());
        config.analysis.embedding.enabled = true;
        config.analysis.embedding.provider = EmbeddingProviderType::Local;
        assert!(blocked_ai_surfaces(&config, |u| u.contains("embedding.test"), true).is_empty());
        let at_loopback = |u: &str| u == "http://localhost:11434/v1/embeddings";
        #[cfg(not(feature = "embedding"))]
        assert_eq!(
            blocked_ai_surfaces(&config, at_loopback, true),
            [AiEgress::Embedding]
        );
        #[cfg(feature = "embedding")]
        assert!(blocked_ai_surfaces(&config, at_loopback, true).is_empty());
        config.analysis.embedding.provider = EmbeddingProviderType::Remote;
        config.analysis.embedding.remote_endpoint = None;
        assert_eq!(
            blocked_ai_surfaces(&config, at_loopback, true),
            [AiEgress::Embedding]
        );
    }
}
