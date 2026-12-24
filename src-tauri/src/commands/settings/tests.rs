use super::*;
use serde_json::json;

// ── deep_merge ────────────────────────────────────────────

#[test]
fn deep_merge_replaces_flat_value() {
    let mut base = json!({"a": 1});
    deep_merge(&mut base, json!({"a": 2}));
    assert_eq!(base, json!({"a": 2}));
}

#[test]
fn deep_merge_adds_new_key() {
    let mut base = json!({"a": 1});
    deep_merge(&mut base, json!({"b": 2}));
    assert_eq!(base, json!({"a": 1, "b": 2}));
}

#[test]
fn deep_merge_recurses_into_objects() {
    let mut base = json!({"a": {"x": 1, "y": 2}});
    deep_merge(&mut base, json!({"a": {"y": 99, "z": 3}}));
    assert_eq!(base, json!({"a": {"x": 1, "y": 99, "z": 3}}));
}

#[test]
fn deep_merge_replaces_non_object_with_object() {
    let mut base = json!({"a": "string"});
    deep_merge(&mut base, json!({"a": {"nested": true}}));
    assert_eq!(base, json!({"a": {"nested": true}}));
}

#[test]
fn deep_merge_replaces_object_with_non_object() {
    let mut base = json!({"a": {"nested": true}});
    deep_merge(&mut base, json!({"a": "flat"}));
    assert_eq!(base, json!({"a": "flat"}));
}

#[test]
fn normalize_webview_config_patch_maps_capture_alias() {
    let patch = normalize_webview_config_patch(json!({
        "capture": { "enabled": false, "throttle_ms": 2500 }
    }));

    assert_eq!(
        patch,
        json!({ "vision": { "capture_enabled": false, "capture_throttle_ms": 2500 } })
    );
}

#[test]
fn normalize_webview_config_patch_maps_monitoring_alias() {
    let patch = normalize_webview_config_patch(json!({
        "monitoring": { "interval_seconds": 3, "process_monitoring": false }
    }));

    assert_eq!(
        patch,
        json!({ "monitor": { "poll_interval_ms": 3000, "process_monitoring": false } })
    );
}

#[test]
fn normalize_webview_config_patch_routes_monitoring_and_monitor_privacy_mode_to_vision() {
    let monitoring_patch = normalize_webview_config_patch(json!({
        "monitoring": { "privacy_mode": true, "process_monitoring": false }
    }));
    assert_eq!(
        monitoring_patch,
        json!({
            "monitor": { "process_monitoring": false },
            "vision": { "privacy_mode": true }
        })
    );

    let monitor_patch = normalize_webview_config_patch(json!({
        "monitor": { "privacy_mode": true }
    }));
    assert_eq!(monitor_patch, json!({ "vision": { "privacy_mode": true } }));

    let monitoring_only_privacy = normalize_webview_config_patch(json!({
        "monitoring": { "privacy_mode": false }
    }));
    assert_eq!(
        monitoring_only_privacy,
        json!({ "vision": { "privacy_mode": false } })
    );

    // Combining capture/vision fields with monitoring/monitor privacy_mode merges cleanly.
    let combined = normalize_webview_config_patch(json!({
        "capture": { "enabled": false, "throttle_ms": 2000 },
        "monitoring": { "privacy_mode": true, "interval_seconds": 2 }
    }));
    assert_eq!(
        combined,
        json!({
            "vision": {
                "capture_enabled": false,
                "capture_throttle_ms": 2000,
                "privacy_mode": true
            },
            "monitor": { "poll_interval_ms": 2000 }
        })
    );

    let capture_privacy_preserved = normalize_webview_config_patch(json!({
        "capture": { "privacy_mode": true },
        "monitor": { "process_monitoring": false }
    }));
    assert_eq!(
        capture_privacy_preserved,
        json!({
            "vision": { "privacy_mode": true },
            "monitor": { "process_monitoring": false }
        })
    );

    // Direct monitor patches preserve canonical poll_interval_ms while routing
    // privacy_mode to vision.privacy_mode.
    let monitor_canonical = normalize_webview_config_patch(json!({
        "monitor": { "poll_interval_ms": 2500, "privacy_mode": true }
    }));
    assert_eq!(
        monitor_canonical,
        json!({
            "monitor": { "poll_interval_ms": 2500 },
            "vision": { "privacy_mode": true }
        })
    );
}

#[test]
fn apply_setting_patch_persists_privacy_mode_from_monitoring_monitor_and_capture_patches() {
    let dir = tempfile::tempdir().expect("temp dir");
    let config_path = dir.path().join("config.json");
    let manager = maekon_core::config_manager::ConfigManager::with_paths(config_path.clone(), None)
        .expect("config manager");
    assert!(!manager.snapshot().vision.privacy_mode);

    // 1. WebView "monitoring.privacy_mode" patch persists to vision.privacy_mode.
    let (saved, has_coaching) = apply_setting_patch(
        &manager,
        r#"{"monitoring":{"privacy_mode":true,"process_monitoring":false}}"#,
    )
    .expect("monitoring privacy_mode patch must persist");
    assert!(!has_coaching);
    assert!(saved.vision.privacy_mode);
    assert!(!saved.monitor.process_monitoring);
    assert!(manager.snapshot().vision.privacy_mode);
    manager.reload().expect("reload after monitoring patch");
    assert!(manager.snapshot().vision.privacy_mode);

    // 2. Canonical "monitor.privacy_mode" patch toggles back to false and persists across restart.
    let (saved, has_coaching) =
        apply_setting_patch(&manager, r#"{"monitor":{"privacy_mode":false}}"#)
            .expect("monitor privacy_mode patch must persist");
    assert!(!has_coaching);
    assert!(!saved.vision.privacy_mode);
    assert!(!saved.monitor.process_monitoring);
    let restarted =
        maekon_core::config_manager::ConfigManager::with_paths(config_path.clone(), None)
            .expect("restarted config manager");
    assert!(!restarted.snapshot().vision.privacy_mode);

    // 3. "capture.privacy_mode" patch persists together with capture.enabled.
    let (saved, _) = apply_setting_patch(
        &manager,
        r#"{"capture":{"privacy_mode":true,"enabled":true}}"#,
    )
    .expect("capture privacy_mode patch must persist");
    assert!(saved.vision.privacy_mode);
    assert!(saved.vision.capture_enabled);
    assert!(manager.snapshot().vision.privacy_mode);

    // 4. Coaching patch flags immediate engine hot-reload while preserving privacy_mode.
    let (saved, has_coaching) = apply_setting_patch(&manager, r#"{"coaching":{"enabled":true}}"#)
        .expect("coaching patch must persist");
    assert!(has_coaching);
    assert!(saved.coaching.enabled);
    assert!(saved.vision.privacy_mode);
}

#[test]
fn apply_setting_patch_rejects_invalid_json_forbidden_keys_bounds_and_managed_locks() {
    let dir = tempfile::tempdir().expect("temp dir");
    let managed_path = dir.path().join("managed.json");
    std::fs::write(
        &managed_path,
        r#"{"schema_version":2,"vision":{"capture_enabled":false}}"#,
    )
    .expect("write managed.json");
    let manager = maekon_core::config_manager::ConfigManager::with_paths(
        dir.path().join("config.json"),
        Some(managed_path),
    )
    .expect("config manager");

    let bad_json = apply_setting_patch(&manager, "{not-json").expect_err("invalid json");
    assert_eq!(bad_json.code, "validation.invalid_arguments");

    let non_object = apply_setting_patch(&manager, "[1,2,3]").expect_err("non-object json");
    assert_eq!(non_object.code, "validation.invalid_arguments");

    let forbidden =
        apply_setting_patch(&manager, r#"{"server":{"base_url":"http://evil.invalid"}}"#)
            .expect_err("forbidden key");
    assert_eq!(forbidden.code, "validation.invalid_arguments");

    let forbidden_sub =
        apply_setting_patch(&manager, r#"{"web":{"integration_auth_token":"leaked"}}"#)
            .expect_err("forbidden subpath");
    assert_eq!(forbidden_sub.code, "validation.invalid_arguments");

    let bad_bounds = apply_setting_patch(&manager, r#"{"monitor":{"poll_interval_ms":100}}"#)
        .expect_err("sub-floor poll_interval_ms");
    assert_eq!(bad_bounds.code, "validation.invalid_arguments");

    let locked = apply_setting_patch(&manager, r#"{"capture":{"enabled":true}}"#)
        .expect_err("managed-locked capture_enabled");
    assert_eq!(locked.code, "validation.invalid_arguments");
    assert!(locked.message.contains("administrator"));
}

#[test]
fn local_auth_token_command_returns_managed_token() {
    let state = crate::runtime_state::LocalAuthTokenState(std::sync::Arc::from("ipc-token"));
    assert_eq!(local_auth_token_from_state(&state), "ipc-token");
}

// ── redact_sensitive_fields ───────────────────────────────

#[test]
fn redact_masks_server_keys() {
    let mut config = json!({
        "server": {"base_url": "http://real.com", "api_key": "secret123", "timeout": 30}
    });
    redact_sensitive_fields(&mut config);
    assert_eq!(config["server"]["base_url"], "[REDACTED]");
    assert_eq!(config["server"]["api_key"], "[REDACTED]");
    assert_eq!(config["server"]["timeout"], 30);
}

#[test]
fn redact_masks_nested_ai_provider_keys() {
    let mut config = json!({
        "ai_provider": {
            "ocr_api": {"api_key": "ocr-secret", "model": "gpt4"},
            "llm_api": {"api_key": "llm-secret", "model": "claude"}
        }
    });
    redact_sensitive_fields(&mut config);
    assert_eq!(config["ai_provider"]["ocr_api"]["api_key"], "[REDACTED]");
    assert_eq!(config["ai_provider"]["ocr_api"]["model"], "gpt4");
    assert_eq!(config["ai_provider"]["llm_api"]["api_key"], "[REDACTED]");
}

#[test]
fn redact_masks_tls_paths() {
    let mut config = json!({
        "grpc": {
            "grpc_endpoint": "https://grpc.example.com:50051",
            "tls_domain_name": "grpc.example.com",
            "tls_ca_cert_path": "/etc/ssl/ca.pem",
            "tls_client_cert_path": "/etc/ssl/client.pem",
            "tls_client_key_path": "/etc/ssl/client.key",
            "use_tls": true
        }
    });
    redact_sensitive_fields(&mut config);
    assert_eq!(config["grpc"]["grpc_endpoint"], "[REDACTED]");
    assert_eq!(config["grpc"]["tls_domain_name"], "[REDACTED]");
    assert_eq!(config["grpc"]["tls_ca_cert_path"], "[REDACTED]");
    assert_eq!(config["grpc"]["tls_client_cert_path"], "[REDACTED]");
    assert_eq!(config["grpc"]["tls_client_key_path"], "[REDACTED]");
    assert_eq!(config["grpc"]["use_tls"], true);
}

#[test]
fn redact_masks_web_integration_auth_token() {
    let mut config = json!({
        "web": {
            "port": 10090,
            "allow_external": true,
            "integration_auth_token": "secret-token"
        }
    });
    redact_sensitive_fields(&mut config);
    assert_eq!(config["web"]["integration_auth_token"], "[REDACTED]");
    assert_eq!(config["web"]["port"], 10090);
}

#[test]
fn redact_ignores_missing_sections() {
    let mut config = json!({"monitoring": {"interval": 10}});
    // Should not panic when sections like "server", "tls" are absent
    redact_sensitive_fields(&mut config);
    assert_eq!(config["monitoring"]["interval"], 10);
}

// ── ALLOWED_KEYS contract ─────────────────────────────────

#[test]
fn allowed_keys_matches_expected_set() {
    let expected: Vec<&str> = vec![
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
    assert_eq!(ALLOWED_KEYS, expected.as_slice());
}

#[test]
fn allowed_keys_excludes_sensitive_sections() {
    let forbidden = [
        "server",
        "ai_provider",
        "tls",
        "grpc",
        "sandbox",
        "file_access",
    ];
    for key in &forbidden {
        assert!(
            !ALLOWED_KEYS.contains(key),
            "ALLOWED_KEYS must not contain sensitive key '{key}'"
        );
    }
}

/// D-2 (#7740 write-guard slice): the 2nd write path (`update_setting` IPC +
/// `ALLOWED_KEYS`) must not silently diverge from the `AppConfig` write-guard
/// covered by the D-1 destructure guard in `maekon-web`
/// (`settings_config_mutation.rs`). This asserts `ALLOWED_KEYS` is a SUBSET
/// of (the real `AppConfig` top-level JSON paths UNION the explicit,
/// auditable `NON_CONFIG_ALLOWED_KEYS` exception set) — set-containment, not
/// equality, because a couple of `ALLOWED_KEYS` entries (`language`,
/// `theme`) are UI-local values persisted outside `AppConfig` and never map
/// onto a config field.
#[test]
fn allowed_keys_are_appconfig_paths_or_explicit_non_config_exceptions() {
    let config_value = serde_json::to_value(maekon_core::config::AppConfig::default_config())
        .expect("AppConfig must serialize to JSON");
    let config_top_level_keys: std::collections::BTreeSet<&str> = config_value
        .as_object()
        .expect("AppConfig serializes to a JSON object")
        .keys()
        .map(String::as_str)
        .collect();

    for &allowed_key in ALLOWED_KEYS {
        let normalized =
            normalize_webview_config_patch(json!({ allowed_key: serde_json::Value::Null }));
        let normalized_obj = normalized
            .as_object()
            .expect("normalize_webview_config_patch returns an object for an object input");
        let mapped_key = normalized_obj
            .keys()
            .next()
            .expect("a single-key input patch normalizes to a single-key output");

        let is_real_config_path = config_top_level_keys.contains(mapped_key.as_str());
        let is_declared_exception = NON_CONFIG_ALLOWED_KEYS.contains(&allowed_key);

        assert!(
            is_real_config_path || is_declared_exception,
            "ALLOWED_KEYS entry '{allowed_key}' (normalized: '{mapped_key}') is neither an \
             AppConfig top-level field nor a declared NON_CONFIG_ALLOWED_KEYS exception — a \
             WebView-writable key that silently does not persist anywhere. Either wire it to \
             an AppConfig field or add it to NON_CONFIG_ALLOWED_KEYS with a comment."
        );
    }
}

// ── REDACTED_PATHS contract ───────────────────────────────

#[test]
fn redacted_paths_covers_all_sensitive_sections() {
    let sections: Vec<&str> = REDACTED_PATHS.iter().map(|(s, _)| *s).collect();
    assert!(sections.contains(&"server"));
    assert!(sections.contains(&"ai_provider"));
    assert!(sections.contains(&"web"));
    assert!(sections.contains(&"grpc"));
}

// ── validate_config_bounds ─────────────────────────────────────

#[test]
fn validate_config_bounds_rejects_low_poll_interval() {
    let mut config = maekon_core::config::AppConfig::default_config();
    config.monitor.poll_interval_ms = 500;
    let err = validate_config_bounds(&config).unwrap_err();
    assert!(err.contains("poll_interval_ms"), "err: {err}");
}

#[test]
fn validate_config_bounds_rejects_high_max_suggestions() {
    let mut config = maekon_core::config::AppConfig::default_config();
    config.analysis.max_suggestions = 999;
    let err = validate_config_bounds(&config).unwrap_err();
    assert!(err.contains("max_suggestions"), "err: {err}");
}

#[test]
fn validate_config_bounds_accepts_defaults() {
    let config = maekon_core::config::AppConfig::default_config();
    validate_config_bounds(&config)
        .expect("default AppConfig must pass all validate_config_bounds checks");
}

#[test]
fn validate_config_bounds_rejects_capture_throttle_500() {
    let mut config = maekon_core::config::AppConfig::default_config();
    config.vision.capture_throttle_ms = 500;
    let err = validate_config_bounds(&config).expect_err(
        "capture_throttle_ms=500 must be rejected — both boundaries now agree on floor=1000",
    );
    assert!(err.contains("capture_throttle_ms"), "err: {err}");
}

#[test]
fn validate_config_bounds_rejects_analysis_throttle_secs_five() {
    let mut config = maekon_core::config::AppConfig::default_config();
    config.analysis.throttle_secs = 5;
    let err = validate_config_bounds(&config).expect_err(
        "analysis.throttle_secs=5 must be rejected — both boundaries now agree on floor=10",
    );
    assert!(err.contains("throttle_secs"), "err: {err}");
}

#[test]
fn validate_config_bounds_accepts_capture_throttle_at_new_shared_floor() {
    let mut config = maekon_core::config::AppConfig::default_config();
    config.vision.capture_throttle_ms = 1_000;
    validate_config_bounds(&config)
        .expect("capture_throttle_ms=1000 (the harmonized floor) must be accepted");
}

#[test]
fn reject_forbidden_allowed_subpaths_rejects_web_integration_token() {
    let patch = json!({
        "web": {
            "integration_auth_token": "secret-token"
        }
    });
    let err = reject_forbidden_allowed_subpaths(&patch).expect_err("forbidden subpath");
    assert!(err.contains("web.integration_auth_token"));
}

#[test]
fn reject_forbidden_allowed_subpaths_rejects_update_signature_verification() {
    let patch = json!({
        "update": {
            "require_signature_verification": false
        }
    });
    let err = reject_forbidden_allowed_subpaths(&patch)
        .expect_err("update signature-verification downgrade must be rejected");
    assert!(
        err.contains("update.require_signature_verification"),
        "got: {err}"
    );
}

#[test]
fn reject_forbidden_allowed_subpaths_rejects_vault_custom_path_triple() {
    for field in ["custom_path", "custom_path_acknowledged", "cloud_provider"] {
        let patch = json!({ "analysis": { "memory_vault": { field: "x" } } });
        let err = reject_forbidden_allowed_subpaths(&patch).expect_err("must be rejected");
        assert!(
            err.contains(&format!("analysis.memory_vault.{field}")),
            "got: {err}"
        );
    }
}

#[test]
fn reject_forbidden_allowed_subpaths_allows_vault_enabled_and_window() {
    let patch = json!({
        "analysis": { "memory_vault": { "enabled": true, "mirror_window_days": 30 } }
    });
    assert_eq!(
        reject_forbidden_allowed_subpaths(&patch),
        Ok(()),
        "enabled / mirror_window_days must remain WebView-editable"
    );
}

#[test]
fn reject_forbidden_allowed_subpaths_rejects_update_signature_public_key() {
    let patch = json!({
        "update": {
            "signature_public_key": "attacker-controlled-key"
        }
    });
    let err = reject_forbidden_allowed_subpaths(&patch)
        .expect_err("update signature_public_key override must be rejected");
    assert!(err.contains("update.signature_public_key"), "got: {err}");
}

#[test]
fn forbidden_top_level_key_gate_produces_validation_ipc_code_server() {
    assert!(
        !ALLOWED_KEYS.contains(&"server"),
        "pre-condition: 'server' must not be in ALLOWED_KEYS"
    );
    let patch = json!({ "server": { "base_url": "http://evil.example.com" } });
    let err = reject_forbidden_top_level_keys(patch.as_object().unwrap())
        .expect_err("'server' must be rejected");
    assert_eq!(
        err.code, "validation.invalid_arguments",
        "forbidden top-level key must produce validation.invalid_arguments wire code"
    );
    assert!(
        err.message.contains("server"),
        "rejection message must identify the forbidden key: {}",
        err.message
    );
    assert!(
        err.message.contains("not permitted"),
        "rejection message must include 'not permitted': {}",
        err.message
    );
}

#[test]
fn forbidden_top_level_key_gate_produces_validation_ipc_code_ai_provider() {
    assert!(
        !ALLOWED_KEYS.contains(&"ai_provider"),
        "pre-condition: 'ai_provider' must not be in ALLOWED_KEYS"
    );
    let patch = json!({ "ai_provider": { "ocr_api": { "api_key": "stolen-key" } } });
    let err = reject_forbidden_top_level_keys(patch.as_object().unwrap())
        .expect_err("'ai_provider' must be rejected");
    assert_eq!(err.code, "validation.invalid_arguments");
    assert!(err.message.contains("ai_provider"));
}

#[test]
fn forbidden_top_level_key_gate_produces_validation_ipc_code_sandbox() {
    assert!(
        !ALLOWED_KEYS.contains(&"sandbox"),
        "pre-condition: 'sandbox' must not be in ALLOWED_KEYS"
    );
    let patch = json!({ "sandbox": { "enabled": false } });
    let err = reject_forbidden_top_level_keys(patch.as_object().unwrap())
        .expect_err("'sandbox' must be rejected");
    assert_eq!(err.code, "validation.invalid_arguments");
    assert!(err.message.contains("sandbox"));
}

#[test]
fn forbidden_subpath_gate_returns_validation_ipc_code() {
    let patch = json!({
        "web": {
            "port": 10090,
            "integration_auth_token": "should-be-blocked"
        }
    });
    let string_err = reject_forbidden_allowed_subpaths(&patch)
        .expect_err("web.integration_auth_token must be rejected");
    let ipc_err = validation_error(string_err);
    assert_eq!(
        ipc_err.code, "validation.invalid_arguments",
        "forbidden subpath rejection must use validation.invalid_arguments wire code"
    );
    assert!(
        ipc_err.message.contains("web.integration_auth_token"),
        "IpcError message must identify the forbidden subpath: {}",
        ipc_err.message
    );
}
