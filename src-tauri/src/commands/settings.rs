use tauri::command;

use crate::ipc_error::IpcError;
use crate::runtime_state::{AppState, ConfigRuntimeState};

use super::deep_merge;

/// Helper: wrap a string-valued validation error into an IpcError with the
/// canonical validation.invalid_arguments wire code. The helpers below
/// (`validate_config_bounds`, `reject_forbidden_allowed_subpaths`) return
/// `Result<(), String>` because they have existing tests that pattern-match
/// on the message substring; we preserve that interface and wrap only at
/// the command boundary.
fn validation_error(msg: impl Into<String>) -> IpcError {
    IpcError::new("validation.invalid_arguments", msg)
}

/// List of keys whose sensitive fields are masked before being exposed to the WebView.
#[cfg(test)]
const REDACTED_PATHS: &[(&str, &[&str])] = &[
    ("server", &["base_url", "api_key"]),
    ("ai_provider", &["ocr_api.api_key", "llm_api.api_key"]),
    ("web", &["integration_auth_token"]),
    ("tls", &["enabled", "allow_self_signed"]),
    (
        "grpc",
        &[
            "grpc_endpoint",
            "tls_domain_name",
            "tls_ca_cert_path",
            "tls_client_cert_path",
            "tls_client_key_path",
        ],
    ),
];

const FORBIDDEN_ALLOWED_SUBPATHS: &[(&str, &[&str])] = &[
    ("web", &["integration_auth_token"]),
    // #6256: the auto-updater trust chain must not be downgradable from the
    // WebView. `update` is an allowed top-level key (users toggle channel /
    // auto-install), but `require_signature_verification` and the
    // `signature_public_key` override are part of the Ed25519 verification
    // boundary — a WebView foothold setting `require_signature_verification=false`
    // would re-enable a forged-release install. Block these sub-paths here
    // (1st-line) in addition to the ConfigManager chokepoint integrity check
    // (defense-in-depth); dev self-signing still edits config.json directly.
    (
        "update",
        &["require_signature_verification", "signature_public_key"],
    ),
    // ADR-033 §3.3: the memory-vault custom-path triple is the acknowledgement
    // gate. `analysis` is an allowed top-level key (users toggle
    // `memory_vault.enabled` and `mirror_window_days` here), but a generic
    // patch that sets `custom_path` + `custom_path_acknowledged = true` would
    // point the mirror at an arbitrary — possibly cloud-synced — folder while
    // skipping the warning flow entirely, and `cloud_provider` gates the §3.4
    // egress-ledger record. These three are writable ONLY through
    // `commands::vault::set_vault_mirror_path`, which runs §3.2 detection and
    // enforces the acknowledgement in one place.
    (
        "analysis",
        &[
            "memory_vault.custom_path",
            "memory_vault.custom_path_acknowledged",
            "memory_vault.cloud_provider",
        ],
    ),
    // #14318: the capture-history re-auth gate is writable only through the
    // step-up-checked `commands::reauth::set_capture_reauth_config`.
    ("privacy", &["reauth"]),
];

/// Whitelist of setting keys that can be modified from the WebView.
/// Shared by update_setting + get_allowed_setting_keys.
pub(crate) const ALLOWED_KEYS: &[&str] = &[
    "monitoring",
    "monitor",
    "capture",
    "notification",
    "web",
    "schedule",
    "telemetry",
    "privacy",
    "update",
    "language",
    "theme",
    "analysis",
    "audio",
    "coaching",
    "tracking_schedule",
];

/// D-2 (#7740 write-guard slice): explicit, auditable exceptions to the
/// `ALLOWED_KEYS` <= AppConfig-paths guard (`allowed_keys_are_appconfig_paths_or_explicit_non_config_exceptions`
/// below) — WebView-writable top-level keys that are deliberately NOT
/// `AppConfig` fields. Adding a key here is a conscious, visible opt-out, not a
/// silent gap: the guard test fails for any `ALLOWED_KEYS` entry that is
/// neither a real `AppConfig` top-level path (after the same "capture"/
/// "monitoring" alias normalization `update_setting` applies) nor listed here.
#[cfg(test)]
const NON_CONFIG_ALLOWED_KEYS: &[&str] = &[
    // UI-local: language/theme selection is persisted by the WebView itself
    // (frontend local storage), not by AppConfig. `update_setting` still
    // accepts these top-level keys for a uniform settings-form save flow, but
    // there is no `AppConfig::language` / `AppConfig::theme` field to route
    // them to.
    "language", "theme",
];

#[cfg(test)]
fn redact_sensitive_fields(config: &mut serde_json::Value) {
    let redacted = serde_json::Value::String("[REDACTED]".to_string());
    for &(section, fields) in REDACTED_PATHS {
        if let Some(sec) = config.get_mut(section) {
            for &field in fields {
                // Handle nested paths such as "ocr_api.api_key".
                let parts: Vec<&str> = field.split('.').collect();
                let mut target = &mut *sec;
                let mut found = true;
                for (i, part) in parts.iter().enumerate() {
                    if i == parts.len() - 1 {
                        if let Some(obj) = target.as_object_mut() {
                            if obj.contains_key(*part) {
                                obj.insert((*part).to_string(), redacted.clone());
                            }
                        }
                    } else if let Some(next) = target.get_mut(*part) {
                        target = next;
                    } else {
                        found = false;
                        break;
                    }
                }
                let _ = found; // suppress unused warning
            }
        }
    }
}

/// Pure core of `update_setting` so unit tests can exercise the full JSON ->
/// allowlist -> subpath -> cross-section normalization -> deep merge ->
/// bounds -> managed-policy -> `ConfigManager::update` pipeline without a live
/// Tauri runtime.
fn apply_setting_patch(
    config_manager: &maekon_core::config_manager::ConfigManager,
    config_json: &str,
) -> Result<(maekon_core::config::AppConfig, bool), IpcError> {
    let patch: serde_json::Value =
        serde_json::from_str(config_json).map_err(|e| validation_error(e.to_string()))?;

    let patch_obj = patch
        .as_object()
        .ok_or_else(|| validation_error("expected JSON object"))?;

    // Allowlist check — see module-level ALLOWED_KEYS
    reject_forbidden_top_level_keys(patch_obj)?;

    reject_forbidden_allowed_subpaths(&patch).map_err(validation_error)?;
    // #5707: record whether the `coaching` key is present before normalization
    // (the patch variable is shadowed after normalization).
    let has_coaching_patch = patch_obj.contains_key("coaching");
    let patch = normalize_webview_config_patch(patch);

    // Deep-merge allowed keys into current config.
    // This preserves existing sub-keys that the patch does not mention,
    // preventing silent resets to struct defaults (e.g. privacy.pii_filter_level).
    let current = config_manager.get();
    let mut current_val = serde_json::to_value(&current).map_err(IpcError::from)?;

    if let (Some(base), Some(patch)) = (current_val.as_object_mut(), patch.as_object()) {
        for (k, v) in patch {
            deep_merge(
                base.entry(k.clone()).or_insert(serde_json::Value::Null),
                v.clone(),
            );
        }
    }

    let new_config: maekon_core::config::AppConfig =
        serde_json::from_value(current_val).map_err(IpcError::from)?;

    validate_config_bounds(&new_config).map_err(validation_error)?;

    // Managed (MDM) policy: this WebView IPC is a second interactive write
    // surface alongside the settings HTTP API. Reject an attempt to change an
    // admin-locked field with a clear message rather than letting the write
    // chokepoint silently clamp it (#4832).
    let violations = config_manager.detect_managed_violations(&new_config);
    if !violations.is_empty() {
        return Err(validation_error(format!(
            "the following settings are locked by your administrator and cannot be changed: {}",
            violations.join(", ")
        )));
    }

    config_manager
        .update(new_config.clone())
        .map_err(IpcError::from)?;

    Ok((new_config, has_coaching_patch))
}

/// Setting fields modifiable from the WebView — whitelist model.
///
/// Allowed: monitoring, monitor, capture, notification, web, schedule,
/// telemetry, privacy, update, language, theme, analysis, audio, coaching,
/// tracking_schedule.
/// All other keys are rejected (sandbox, ai_provider, file_access, server, etc.)
///
/// #5707: if the patch contains a `coaching` key, call `CoachingPort::apply_config`
/// after saving the config so the in-session setting change takes effect immediately.
// `apply_setting_patch` is mutation-tested directly; this Tauri IPC shim only
// unwraps `tauri::State` handles and notifies the live coaching engine.
#[mutants::skip]
#[command]
pub async fn update_setting(
    config_json: String,
    state: tauri::State<'_, ConfigRuntimeState>,
    app_state: tauri::State<'_, AppState>,
) -> Result<(), IpcError> {
    let (new_config, has_coaching_patch) =
        apply_setting_patch(state.config_manager(), &config_json)?;

    // #5707: if the patch contains the coaching key, apply it to the engine
    // immediately. `update_setting` is also the path that writes
    // `coaching.enabled=true` when onboarding completes.
    if has_coaching_patch {
        if let Some(ref engine) = app_state.coaching_engine {
            engine.apply_config(new_config.coaching.clone()).await;
        }
    }

    Ok(())
}

/// Validate numeric config bounds to prevent tight loops or resource exhaustion
/// from WebView-supplied values.
fn validate_config_bounds(config: &maekon_core::config::AppConfig) -> Result<(), String> {
    config.validate_bounds()
}

/// Checks the patch object's top-level keys against the ALLOWED_KEYS whitelist.
fn reject_forbidden_top_level_keys(
    patch_obj: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), IpcError> {
    for key in patch_obj.keys() {
        if !ALLOWED_KEYS.contains(&key.as_str()) {
            return Err(validation_error(format!(
                "modifying '{}' from the WebView is not permitted; allowed: {}",
                key,
                ALLOWED_KEYS.join(", "),
            )));
        }
    }
    Ok(())
}

pub(super) fn reject_forbidden_allowed_subpaths(patch: &serde_json::Value) -> Result<(), String> {
    for &(section, fields) in FORBIDDEN_ALLOWED_SUBPATHS {
        let Some(section_value) = patch.get(section) else {
            continue;
        };

        for &field in fields {
            let mut target = section_value;
            let mut found = true;
            for part in field.split('.') {
                if let Some(next) = target.get(part) {
                    target = next;
                } else {
                    found = false;
                    break;
                }
            }

            if found {
                return Err(format!(
                    "modifying '{}.{}' from the WebView is not permitted",
                    section, field
                ));
            }
        }
    }

    Ok(())
}

fn normalize_webview_config_patch(patch: serde_json::Value) -> serde_json::Value {
    let Some(patch_obj) = patch.as_object() else {
        return patch;
    };

    let mut normalized = serde_json::Map::new();
    for (key, value) in patch_obj {
        match key.as_str() {
            "capture" => merge_patch_value(
                &mut normalized,
                "vision",
                normalize_capture_patch(value.clone()),
            ),
            "monitoring" | "monitor" => apply_monitoring_patch(&mut normalized, value.clone()),
            _ => merge_patch_value(&mut normalized, key, value.clone()),
        }
    }

    serde_json::Value::Object(normalized)
}

fn normalize_capture_patch(value: serde_json::Value) -> serde_json::Value {
    let Some(source) = value.as_object() else {
        return value;
    };

    let mut target = serde_json::Map::new();
    for (key, value) in source {
        let target_key = match key.as_str() {
            "enabled" => "capture_enabled",
            "throttle_ms" => "capture_throttle_ms",
            _ => key.as_str(),
        };
        target.insert(target_key.to_string(), value.clone());
    }

    serde_json::Value::Object(target)
}

fn apply_monitoring_patch(
    normalized: &mut serde_json::Map<String, serde_json::Value>,
    value: serde_json::Value,
) {
    let Some(source) = value.as_object() else {
        merge_patch_value(normalized, "monitor", value);
        return;
    };

    let mut target = serde_json::Map::new();
    let mut privacy_mode = None;
    for (key, value) in source {
        // #13865: mirror settings_config_mutation.rs — monitor/monitoring
        // privacy_mode is persisted under vision.privacy_mode, not monitor.
        if key == "privacy_mode" {
            privacy_mode = Some(value.clone());
            continue;
        }
        let (target_key, target_value) = if key == "interval_seconds" {
            let ms = value
                .as_u64()
                .map(|seconds| serde_json::Value::from(seconds.saturating_mul(1000)))
                .unwrap_or_else(|| value.clone());
            ("poll_interval_ms", ms)
        } else {
            (key.as_str(), value.clone())
        };
        target.insert(target_key.to_string(), target_value);
    }

    if let Some(mode) = privacy_mode {
        merge_patch_value(
            normalized,
            "vision",
            serde_json::json!({ "privacy_mode": mode }),
        );
        if !target.is_empty() {
            merge_patch_value(normalized, "monitor", serde_json::Value::Object(target));
        }
    } else {
        merge_patch_value(normalized, "monitor", serde_json::Value::Object(target));
    }
}

fn merge_patch_value(
    target: &mut serde_json::Map<String, serde_json::Value>,
    key: &str,
    value: serde_json::Value,
) {
    if let Some(existing) = target.get_mut(key) {
        deep_merge(existing, value);
    } else {
        target.insert(key.to_string(), value);
    }
}

/// Returns the list of allowed setting keys — for frontend allowlist validation
/// and drift detection.
#[command]
pub async fn get_allowed_setting_keys() -> Vec<String> {
    ALLOWED_KEYS.iter().map(|s| s.to_string()).collect()
}

/// Query the web server port — for determining the frontend API base URL.
#[command]
pub async fn get_web_port(state: tauri::State<'_, ConfigRuntimeState>) -> Result<u16, IpcError> {
    Ok(state.web_port())
}

/// E20-41 (#4833): query the per-session local-auth token the frontend attaches
/// to `/api` calls. A race-safe fallback for when `window.__MAEKON_LOCAL_AUTH__`
/// has not been injected yet. Exposed only over IPC (Tauri internal channel) —
/// never returned over HTTP.
fn local_auth_token_from_state(state: &crate::runtime_state::LocalAuthTokenState) -> String {
    state.0.to_string()
}

#[command]
pub async fn get_local_auth_token(
    state: tauri::State<'_, crate::runtime_state::LocalAuthTokenState>,
) -> Result<String, IpcError> {
    Ok(local_auth_token_from_state(state.inner()))
}

#[cfg(test)]
mod tests;
