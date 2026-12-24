use super::*;
use crate::config::{
    AiProviderType, ExternalApiEndpoint, LlmProviderType, OcrProviderType, SandboxProfile,
};

fn locked_pii_off() -> ManagedConfig {
    ManagedConfig {
        privacy: ManagedPrivacy {
            pii_filter_level: Some(PiiFilterLevel::Off),
            ..Default::default()
        },
        ..Default::default()
    }
}

#[test]
fn apply_clamps_locked_field_and_reports_dotted_path() {
    let managed = locked_pii_off();
    let mut cfg = AppConfig::default_config();
    cfg.privacy.pii_filter_level = PiiFilterLevel::Strict;

    let clamped = managed.apply(&mut cfg);

    assert_eq!(cfg.privacy.pii_filter_level, PiiFilterLevel::Off);
    assert_eq!(clamped, vec!["privacy.pii_filter_level"]);
}

#[test]
fn apply_is_noop_when_already_compliant() {
    let managed = locked_pii_off();
    let mut cfg = AppConfig::default_config();
    cfg.privacy.pii_filter_level = PiiFilterLevel::Off;

    let clamped = managed.apply(&mut cfg);

    assert!(clamped.is_empty());
    assert_eq!(cfg.privacy.pii_filter_level, PiiFilterLevel::Off);
}

#[test]
fn policy_bundle_disables_features_without_granting_consent() {
    let managed = ManagedConfig {
        features: ManagedFeaturePins {
            automation: Some(ManagedFeaturePin::Disabled),
            telemetry: Some(ManagedFeaturePin::AllowedWithUserConsent),
            sync: Some(ManagedFeaturePin::Disabled),
            external_ocr_llm: Some(ManagedFeaturePin::Disabled),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut cfg = AppConfig::default_config();
    cfg.automation.enabled = true;
    cfg.telemetry.enabled = true;
    cfg.sync.enabled = true;
    cfg.ai_provider.ocr_provider = OcrProviderType::Remote;
    cfg.ai_provider.llm_provider = LlmProviderType::Remote;

    let mut clamped = managed.apply(&mut cfg);
    clamped.sort_unstable();

    assert!(!cfg.automation.enabled);
    assert!(
        cfg.telemetry.enabled,
        "managed allow must not grant consent or disable user intent"
    );
    assert!(!cfg.sync.enabled);
    assert_eq!(cfg.ai_provider.ocr_provider, OcrProviderType::Local);
    assert_eq!(cfg.ai_provider.llm_provider, LlmProviderType::Local);
    assert_eq!(
        clamped,
        vec![
            "features.automation",
            "features.external_ocr_llm",
            "features.sync",
        ]
    );
}

#[test]
fn minimum_pii_floor_never_lowers_a_stricter_user_choice() {
    let managed = ManagedConfig {
        privacy: ManagedPrivacy {
            min_pii_filter_level: Some(PiiFilterLevel::Standard),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut basic = AppConfig::default_config();
    basic.privacy.pii_filter_level = PiiFilterLevel::Basic;

    let clamped = managed.apply(&mut basic);

    assert_eq!(basic.privacy.pii_filter_level, PiiFilterLevel::Standard);
    assert_eq!(clamped, vec!["privacy.min_pii_filter_level"]);

    let mut strict = AppConfig::default_config();
    strict.privacy.pii_filter_level = PiiFilterLevel::Strict;

    let clamped = managed.apply(&mut strict);

    assert_eq!(strict.privacy.pii_filter_level, PiiFilterLevel::Strict);
    assert!(clamped.is_empty());
}

#[test]
fn provider_surface_allowlist_is_default_deny_for_remote_surfaces() {
    let managed = ManagedConfig {
        provider_surfaces: ManagedProviderSurfacePolicy {
            allowlist: vec!["provider_surface.openai.managed_oauth".to_string()],
            ..Default::default()
        },
        ..Default::default()
    };
    let mut cfg = AppConfig::default_config();
    cfg.ai_provider.llm_provider = LlmProviderType::Remote;
    cfg.ai_provider.llm_api = Some(ExternalApiEndpoint {
        endpoint: "https://api.anthropic.com".to_string(),
        api_key: "not-used-in-test".to_string(),
        model: None,
        timeout_secs: 30,
        provider_type: AiProviderType::Anthropic,
        surface_id: Some("provider_surface.anthropic.direct_api".to_string()),
        credential: None,
    });

    let clamped = managed.apply(&mut cfg);

    assert_eq!(cfg.ai_provider.llm_provider, LlmProviderType::Local);
    assert!(cfg.ai_provider.llm_api.is_none());
    assert_eq!(clamped, vec!["provider_surfaces.allowlist"]);
    assert!(!managed
        .provider_surfaces
        .allows_surface(Some("provider_surface.anthropic.direct_api")));
    assert!(!managed.provider_surfaces.allows_surface(None));
    assert!(managed
        .provider_surfaces
        .allows_surface(Some("PROVIDER_SURFACE.OPENAI.MANAGED_OAUTH")));
}

#[test]
fn sandbox_network_policy_can_only_narrow_runtime_authority() {
    let managed = ManagedConfig {
        sandbox_network: ManagedSandboxNetworkPolicy {
            require_sandbox_enabled: true,
            minimum_profile: Some(SandboxProfile::Strict),
            deny_network: true,
            deny_local_targets: true,
            deny_local_binding: true,
        },
        ..Default::default()
    };
    let mut cfg = AppConfig::default_config();
    cfg.automation.sandbox.enabled = false;
    cfg.automation.sandbox.profile = SandboxProfile::Permissive;
    cfg.automation.sandbox.allow_network = true;

    let mut clamped = managed.apply(&mut cfg);
    clamped.sort_unstable();

    assert!(cfg.automation.sandbox.enabled);
    assert_eq!(cfg.automation.sandbox.profile, SandboxProfile::Strict);
    assert!(!cfg.automation.sandbox.allow_network);
    assert_eq!(
        clamped,
        vec![
            "sandbox_network.deny_local_binding",
            "sandbox_network.deny_local_targets",
            "sandbox_network.deny_network",
            "sandbox_network.minimum_profile",
            "sandbox_network.require_sandbox_enabled",
        ]
    );
}

#[test]
fn unsupported_feature_pins_fail_closed_instead_of_advertising_unenforced_locks() {
    let managed = ManagedConfig {
        features: ManagedFeaturePins {
            browser_verification: Some(ManagedFeaturePin::Disabled),
            record_to_template: Some(ManagedFeaturePin::Disabled),
            remote_observe_approve: Some(ManagedFeaturePin::Disabled),
            ..Default::default()
        },
        ..Default::default()
    };

    let err = managed
        .validate_bundle()
        .expect_err("unsupported feature pins must fail closed");

    assert!(err.contains("browser_verification"));
    assert!(err.contains("not enforceable"));
}

#[test]
fn permission_profile_policy_requires_at_least_one_supported_builtin_profile() {
    let managed = ManagedConfig {
        permission_profiles: ManagedPermissionProfilePolicy {
            allowed_profiles: vec!["future_custom_profile".to_string()],
            denied_profiles: Vec::new(),
        },
        ..Default::default()
    };

    let err = managed
        .validate_bundle()
        .expect_err("unsupported-only profile policy must fail closed");

    assert!(err.contains("permission_profiles"));
    assert!(err.contains("no supported built-in"));
}

#[test]
fn required_signature_without_signature_fails_closed() {
    // A per-test directory: a fixed name under the shared temp dir races when two
    // test processes run at once (cargo-mutants `-j 2`, #14282).
    let dir = tempfile::tempdir().expect("test dir");
    let path = dir.path().join("managed.json");
    std::fs::write(
        &path,
        r#"{
            "schema_version": 2,
            "signature": { "require_signature": true }
        }"#,
    )
    .expect("write managed.json");

    let err = load_managed_config(&path).expect_err("unsigned required bundle must fail closed");

    assert!(err.to_string().contains("signature"));
}

#[test]
fn effective_report_includes_user_value_effective_value_and_reason() {
    let managed = ManagedConfig {
        features: ManagedFeaturePins {
            automation: Some(ManagedFeaturePin::Disabled),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut cfg = AppConfig::default_config();
    cfg.automation.enabled = true;

    let report = managed.effective_report(&cfg);
    let automation = report
        .entries
        .iter()
        .find(|entry| entry.path == "features.automation")
        .expect("feature entry");

    assert_eq!(automation.user_value, serde_json::json!(true));
    assert_eq!(automation.effective_value, serde_json::json!(false));
    assert_eq!(
        automation.managed_reason.as_deref(),
        Some("managed.feature.automation.disabled")
    );
}

#[test]
fn schema_v1_policy_migrates_with_new_bundle_defaults() {
    let json = r#"{
        "schema_version": 1,
        "telemetry": { "enabled": false }
    }"#;

    let managed: ManagedConfig = serde_json::from_str(json).expect("v1 policy must parse");

    assert_eq!(managed.schema_version, 1);
    assert_eq!(managed.telemetry.enabled, Some(false));
    assert!(managed.features.locked_fields().is_empty());
    assert!(managed.provider_surfaces.allowlist.is_empty());
}

#[test]
fn apply_leaves_unlocked_fields_untouched() {
    // Only telemetry.enabled is locked; pii must pass through.
    let managed = ManagedConfig {
        telemetry: ManagedTelemetry {
            enabled: Some(false),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut cfg = AppConfig::default_config();
    cfg.privacy.pii_filter_level = PiiFilterLevel::Strict;
    cfg.telemetry.enabled = true;

    let clamped = managed.apply(&mut cfg);

    assert_eq!(clamped, vec!["telemetry.enabled"]);
    assert!(!cfg.telemetry.enabled);
    // Unlocked field preserved (no over-clamp).
    assert_eq!(cfg.privacy.pii_filter_level, PiiFilterLevel::Strict);
}

#[test]
fn violations_matches_apply_without_mutating_candidate() {
    let managed = locked_pii_off();
    let mut cfg = AppConfig::default_config();
    cfg.privacy.pii_filter_level = PiiFilterLevel::Strict;

    let v = managed.violations(&cfg);

    assert_eq!(v, vec!["privacy.pii_filter_level"]);
    // Candidate is untouched by a read-only check.
    assert_eq!(cfg.privacy.pii_filter_level, PiiFilterLevel::Strict);
}

#[test]
fn locked_fields_enumerates_only_present_locks() {
    let managed = ManagedConfig {
        privacy: ManagedPrivacy {
            pii_filter_level: Some(PiiFilterLevel::Off),
            ..Default::default()
        },
        update: ManagedUpdate {
            enabled: Some(false),
            ..Default::default()
        },
        ..Default::default()
    };

    let mut fields = managed.locked_fields();
    fields.sort_unstable();
    assert_eq!(fields, vec!["privacy.pii_filter_level", "update.enabled"]);
}

#[test]
fn load_absent_path_is_normal_operation() {
    let dir = tempfile::tempdir().expect("test dir");
    // Both an existing and a missing parent directory must give Ok(None).
    for path in [
        dir.path().join("does-not-exist-managed.json"),
        dir.path()
            .join("missing-parent")
            .join("does-not-exist-managed.json"),
    ] {
        let result = load_managed_config(&path).expect("absent path must be Ok(None)");
        assert!(result.is_none());
    }
}

#[test]
fn deserialize_tolerates_unknown_keys() {
    let json = r#"{ "telemetry": { "enabled": false }, "future_key": { "x": 1 } }"#;
    let managed: ManagedConfig =
        serde_json::from_str(json).expect("unknown keys must be tolerated");
    assert_eq!(managed.telemetry.enabled, Some(false));
}

#[test]
fn serde_tokens_match_appconfig_wire_format() {
    // Admin authors managed.json by hand; the tokens MUST match the
    // AppConfig wire format the rest of the client uses.
    let json = r#"{
        "privacy": { "pii_filter_level": "Off" },
        "audio": { "cloud_stt_policy": "disabled" }
    }"#;
    let managed: ManagedConfig = serde_json::from_str(json).expect("must parse admin tokens");
    assert_eq!(managed.privacy.pii_filter_level, Some(PiiFilterLevel::Off));
    assert_eq!(
        managed.audio.cloud_stt_policy,
        Some(CloudSttPolicy::Disabled)
    );
}

#[test]
fn apply_clamps_locked_update_version_window() {
    // #4836: an MDM-locked update version window overwrites the user's
    // values at the write chokepoint and reports the dotted paths.
    let managed = ManagedConfig {
        update: ManagedUpdate {
            min_allowed_version: Some("1.2.0".to_string()),
            max_allowed_version: Some("2.0.0".to_string()),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut cfg = AppConfig::default_config();
    cfg.update.min_allowed_version = None;
    cfg.update.max_allowed_version = Some("9.9.9".to_string());

    let mut clamped = managed.apply(&mut cfg);
    clamped.sort_unstable();

    assert_eq!(cfg.update.min_allowed_version.as_deref(), Some("1.2.0"));
    assert_eq!(cfg.update.max_allowed_version.as_deref(), Some("2.0.0"));
    assert_eq!(
        clamped,
        vec!["update.max_allowed_version", "update.min_allowed_version"]
    );
}

#[test]
fn apply_update_version_window_is_noop_when_already_compliant() {
    let managed = ManagedConfig {
        update: ManagedUpdate {
            max_allowed_version: Some("2.0.0".to_string()),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut cfg = AppConfig::default_config();
    cfg.update.max_allowed_version = Some("2.0.0".to_string());

    let clamped = managed.apply(&mut cfg);
    assert!(clamped.is_empty());
}

#[test]
fn locked_fields_includes_update_version_window() {
    let managed = ManagedConfig {
        update: ManagedUpdate {
            min_allowed_version: Some("1.0.0".to_string()),
            max_allowed_version: Some("2.0.0".to_string()),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut fields = managed.locked_fields();
    fields.sort_unstable();
    assert_eq!(
        fields,
        vec!["update.max_allowed_version", "update.min_allowed_version"]
    );
}

/// E20-45 #4837: the published JSON Schema (docs/contracts/managed.schema.json)
/// MUST document every field the code can lock. If a new lockable field is
/// added to `ManagedConfig` without updating the schema, this test fails —
/// keeping the hand-written schema in lockstep with the allowlist.
#[test]
fn published_json_schema_covers_every_lockable_field() {
    let schema_src = include_str!("../../../../../docs/contracts/managed.schema.json");
    let schema: serde_json::Value =
        serde_json::from_str(schema_src).expect("managed.schema.json must be valid JSON");
    let props = &schema["properties"];

    // Universe of lockable dotted paths = a ManagedConfig with every field set.
    let all_locked = ManagedConfig {
        schema_version: ManagedConfig::SUPPORTED_SCHEMA_VERSION,
        privacy: ManagedPrivacy {
            pii_filter_level: Some(PiiFilterLevel::Strict),
            min_pii_filter_level: Some(PiiFilterLevel::Standard),
        },
        telemetry: ManagedTelemetry {
            enabled: Some(true),
            crash_reports: Some(true),
        },
        vision: ManagedVision {
            capture_enabled: Some(true),
        },
        audio: ManagedAudio {
            cloud_stt_policy: Some(CloudSttPolicy::Disabled),
        },
        update: ManagedUpdate {
            enabled: Some(true),
            min_allowed_version: Some("1.0.0".to_string()),
            max_allowed_version: Some("2.0.0".to_string()),
        },
        features: ManagedFeaturePins {
            activity_events: Some(ManagedFeaturePin::AllowedWithUserConsent),
            automation: Some(ManagedFeaturePin::Disabled),
            browser_verification: Some(ManagedFeaturePin::Disabled),
            record_to_template: Some(ManagedFeaturePin::Disabled),
            remote_observe_approve: Some(ManagedFeaturePin::Disabled),
            external_ocr_llm: Some(ManagedFeaturePin::Disabled),
            telemetry: Some(ManagedFeaturePin::AllowedWithUserConsent),
            sync: Some(ManagedFeaturePin::Disabled),
        },
        permission_profiles: ManagedPermissionProfilePolicy {
            allowed_profiles: vec!["standard".to_string()],
            denied_profiles: vec!["permissive".to_string()],
        },
        provider_surfaces: ManagedProviderSurfacePolicy {
            enforce: true,
            allowlist: vec!["provider_surface.openai.managed_oauth".to_string()],
            allowed_hosts: Some(vec!["api.openai.com".into()]),
        },
        sandbox_network: ManagedSandboxNetworkPolicy {
            require_sandbox_enabled: true,
            minimum_profile: Some(SandboxProfile::Strict),
            deny_network: true,
            deny_local_targets: true,
            deny_local_binding: true,
        },
        audit: ManagedAuditPolicy {
            min_retention_days: Some(90),
            export_required: true,
        },
        storage: ManagedStorage {
            retention_days: Some(30),
            min_retention_days: Some(7),
            max_retention_days: Some(90),
            max_storage_mb: Some(500),
        },
        signature: ManagedSignaturePolicy::default(),
    };

    for path in all_locked.locked_fields() {
        let (parent, child) = path.split_once('.').expect("locked paths are dotted");
        assert!(
            props[parent]["properties"][child].is_object(),
            "docs/contracts/managed.schema.json is missing a definition for locked \
             field `{path}` — add it to the schema so the published contract matches \
             ManagedConfig"
        );
    }

    // New policies must pin v3. Legacy files remain valid without a host list.
    assert_eq!(
        props["schema_version"]["enum"],
        serde_json::json!([1, 2, 3])
    );
    assert_eq!(
        schema["if"]["properties"]["provider_surfaces"]["required"],
        serde_json::json!(["allowed_hosts"])
    );
    assert_eq!(
        schema["then"]["required"],
        serde_json::json!(["schema_version"])
    );
    assert_eq!(
        schema["then"]["properties"]["schema_version"]["const"],
        serde_json::json!(ManagedConfig::SUPPORTED_SCHEMA_VERSION)
    );
}

#[test]
fn storage_exact_pin_clamps_retention_days_and_max_storage_mb() {
    let managed = ManagedConfig {
        storage: ManagedStorage {
            retention_days: Some(14),
            max_storage_mb: Some(1_000),
            ..Default::default()
        },
        ..Default::default()
    };
    assert_eq!(
        managed.locked_fields(),
        vec!["storage.retention_days", "storage.max_storage_mb"]
    );

    let mut cfg = AppConfig::default_config();
    cfg.storage.retention_days = 90;
    cfg.storage.max_storage_mb = 500;
    let clamped = managed.apply(&mut cfg);
    assert_eq!(cfg.storage.retention_days, 14);
    assert_eq!(cfg.storage.max_storage_mb, 1_000);
    assert_eq!(
        clamped,
        vec!["storage.retention_days", "storage.max_storage_mb"]
    );

    // Already compliant values produce no clamp entry.
    assert!(managed.apply(&mut cfg).is_empty());
}

#[test]
fn storage_retention_window_clamps_only_values_outside_floor_and_ceiling() {
    let managed = ManagedConfig {
        storage: ManagedStorage {
            min_retention_days: Some(14),
            max_retention_days: Some(60),
            ..Default::default()
        },
        ..Default::default()
    };
    assert_eq!(
        managed.locked_fields(),
        vec!["storage.min_retention_days", "storage.max_retention_days"]
    );

    for (input, expected, clamped_fields) in [
        (13, 14, vec!["storage.min_retention_days"]),
        (14, 14, Vec::new()),
        (30, 30, Vec::new()),
        (60, 60, Vec::new()),
        (61, 60, vec!["storage.max_retention_days"]),
    ] {
        let mut cfg = AppConfig::default_config();
        cfg.storage.retention_days = input;
        let clamped = managed.apply(&mut cfg);
        assert_eq!(cfg.storage.retention_days, expected, "input={input}");
        assert_eq!(clamped, clamped_fields, "input={input}");
    }
}

#[test]
fn storage_policy_validation_rejects_out_of_bounds_and_conflicting_rules_fail_closed() {
    let valid_cases = [
        ManagedStorage {
            retention_days: Some(1),
            min_retention_days: Some(1),
            max_retention_days: Some(1),
            max_storage_mb: Some(100),
        },
        ManagedStorage {
            retention_days: Some(30),
            min_retention_days: Some(30),
            max_retention_days: Some(30),
            max_storage_mb: Some(10_000),
        },
    ];
    for storage in valid_cases {
        let managed = ManagedConfig {
            storage,
            ..Default::default()
        };
        assert_eq!(managed.validate_bundle(), Ok(()));
    }

    let invalid_cases = [
        (
            ManagedStorage {
                retention_days: Some(0),
                ..Default::default()
            },
            "storage.retention_days",
        ),
        (
            ManagedStorage {
                min_retention_days: Some(0),
                ..Default::default()
            },
            "storage.min_retention_days",
        ),
        (
            ManagedStorage {
                max_retention_days: Some(0),
                ..Default::default()
            },
            "storage.max_retention_days",
        ),
        (
            ManagedStorage {
                min_retention_days: Some(31),
                max_retention_days: Some(30),
                ..Default::default()
            },
            "storage.min_retention_days",
        ),
        (
            ManagedStorage {
                retention_days: Some(29),
                min_retention_days: Some(30),
                ..Default::default()
            },
            "storage.retention_days",
        ),
        (
            ManagedStorage {
                retention_days: Some(31),
                max_retention_days: Some(30),
                ..Default::default()
            },
            "storage.retention_days",
        ),
        (
            ManagedStorage {
                max_storage_mb: Some(99),
                ..Default::default()
            },
            "storage.max_storage_mb",
        ),
        (
            ManagedStorage {
                max_storage_mb: Some(10_001),
                ..Default::default()
            },
            "storage.max_storage_mb",
        ),
    ];
    for (storage, expected_field) in invalid_cases {
        let managed = ManagedConfig {
            storage,
            ..Default::default()
        };
        let err = managed
            .validate_bundle()
            .expect_err("invalid storage lock must fail closed");
        assert!(
            err.contains(expected_field),
            "expected `{expected_field}` in `{err}`"
        );
    }

    let dir = tempfile::tempdir().expect("test dir");
    let path = dir.path().join("managed.json");
    std::fs::write(&path, r#"{ "storage": { "retention_days": 0 } }"#)
        .expect("write invalid managed.json");
    let err = load_managed_config(&path).expect_err("zero retention lock must fail closed at load");
    assert!(err.to_string().contains("storage.retention_days"));
}

#[test]
fn activity_events_feature_pin_disables_or_defers_to_user_consent_without_forcing_on() {
    let disabled_policy = ManagedConfig {
        vision: ManagedVision {
            capture_enabled: Some(false),
        },
        features: ManagedFeaturePins {
            activity_events: Some(ManagedFeaturePin::Disabled),
            ..Default::default()
        },
        ..Default::default()
    };
    assert_eq!(
        disabled_policy.locked_fields(),
        vec!["vision.capture_enabled", "features.activity_events"]
    );

    let mut cfg = AppConfig::default_config();
    assert!(cfg.monitor.activity_events_enabled);
    let clamped = disabled_policy.apply(&mut cfg);
    assert!(!cfg.vision.capture_enabled);
    assert!(!cfg.monitor.activity_events_enabled);
    assert_eq!(
        clamped,
        vec!["vision.capture_enabled", "features.activity_events"]
    );
    // Already compliant config must report no additional clamp entries.
    assert!(disabled_policy.apply(&mut cfg).is_empty());

    let report = disabled_policy.effective_report(&AppConfig::default_config());
    assert_eq!(
        report.entries,
        vec![ManagedEffectiveSetting {
            path: "features.activity_events".to_string(),
            user_value: serde_json::json!(true),
            effective_value: serde_json::json!(false),
            managed_reason: Some("managed.feature.activity_events.disabled".to_string()),
        }]
    );

    // CONS-PC02: allowed_with_user_consent never forces activity_events_enabled=true
    // when the user disabled it locally, nor grants consent.
    let consent_gated_policy = ManagedConfig {
        vision: ManagedVision {
            capture_enabled: Some(false),
        },
        features: ManagedFeaturePins {
            activity_events: Some(ManagedFeaturePin::AllowedWithUserConsent),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut user_disabled = AppConfig::default_config();
    user_disabled.vision.capture_enabled = false;
    user_disabled.monitor.activity_events_enabled = false;
    let clamped_allowed = consent_gated_policy.apply(&mut user_disabled);
    assert!(clamped_allowed.is_empty());
    assert!(!user_disabled.monitor.activity_events_enabled);

    let allowed_report = consent_gated_policy.effective_report(&user_disabled);
    assert_eq!(
        allowed_report.entries,
        vec![ManagedEffectiveSetting {
            path: "features.activity_events".to_string(),
            user_value: serde_json::json!(false),
            effective_value: serde_json::json!(false),
            managed_reason: Some(
                "managed.feature.activity_events.allowed_with_user_consent".to_string()
            ),
        }]
    );
}
