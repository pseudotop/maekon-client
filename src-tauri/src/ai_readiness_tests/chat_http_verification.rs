#![cfg(test)]
//! #12530: recorded HTTP Chat invocation evidence as a readiness input.

use super::*;
use crate::commands::system::DesktopCapabilities;
use maekon_core::consent::ConsentPermissions;

const SURFACE: &str = "provider_surface.fixture.direct_http";

fn http_config(model: Option<&str>) -> AppConfig {
    let mut config = AppConfig::default_config();
    config.ai_provider.access_mode = AiAccessMode::ProviderApiKey;
    let mut llm_api = endpoint(SURFACE);
    llm_api.model = model.map(str::to_string);
    config.ai_provider.llm_api = Some(llm_api);
    config
}

fn full_text(granted: bool) -> ConsentPermissions {
    ConsentPermissions {
        full_text_extraction: granted,
        ..Default::default()
    }
}

fn readiness(
    config: &AppConfig,
    availability: FeatureAvailability,
    consent: &ConsentPermissions,
    verified: bool,
) -> AiReadinessSnapshot {
    build_ai_readiness_snapshot_with_local_preflight(
        &provider_snapshot(SURFACE, availability, None),
        config,
        config,
        consent,
        None,
        verified,
    )
}

fn chat_http(snapshot: &AiReadinessSnapshot) -> &AiCapabilityReadiness {
    snapshot
        .find(AiCapabilityId::ChatHttpApi)
        .expect("HTTP chat readiness")
}

#[test]
fn only_matching_evidence_makes_http_chat_ready() {
    let config = http_config(Some("model-a"));

    let unverified = readiness(
        &config,
        FeatureAvailability::Available,
        &full_text(true),
        false,
    );
    let chat = chat_http(&unverified);
    assert_analysis_readiness(
        chat,
        AiReadinessReasonCode::ProviderInvocationUnverified,
        AiReadinessAction::VerifyProviderInvocation,
    );

    let verified = readiness(
        &config,
        FeatureAvailability::Available,
        &full_text(true),
        true,
    );
    let chat = chat_http(&verified);
    assert_analysis_readiness(chat, AiReadinessReasonCode::Ready, AiReadinessAction::None);
    assert_eq!(
        chat.dimensions.provider_invocation,
        AiProviderInvocationReadiness::Ready
    );
    assert_eq!(
        chat.dimensions.model_availability,
        AiModelAvailability::Available
    );
}

#[test]
fn oauth_transport_resolves_the_default_without_replacing_direct_urls() {
    use maekon_core::provider_surface::default_provider_surface_id;

    assert_eq!(
        managed_oauth_transport_url(None, ProviderTransportKind::Llm),
        Some("https://chatgpt.com/backend-api/codex")
    );
    let direct_id =
        default_provider_surface_id(AiProviderType::OpenAi, AiAccessMode::ProviderApiKey).unwrap();
    let mut direct = endpoint(direct_id);
    direct.provider_type = AiProviderType::OpenAi;
    assert!(managed_oauth_transport_url(Some(&direct), ProviderTransportKind::Llm).is_none());
}

#[cfg(feature = "analysis")]
#[tokio::test]
async fn managed_policy_overrides_recorded_chat_evidence_without_audit_writes() {
    use maekon_core::config_manager::ConfigManager;
    use std::sync::Arc;

    const WORKER: &str = "MAEKON_TEST_AI_READINESS_MANAGED_HOSTS";
    if std::env::var_os(WORKER).is_none() {
        // Isolate the process-wide policy from unmanaged readiness tests.
        let output = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env(WORKER, "1")
            .kill_on_drop(true)
            .output()
            .await
            .unwrap();
        let log = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && log.contains("1 passed"),
            "{log}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let mut config = http_config(Some("model-a"));
    let verified = |config: &AppConfig| {
        readiness(
            config,
            FeatureAvailability::Available,
            &full_text(true),
            true,
        )
    };
    assert_eq!(
        chat_http(&verified(&config)).status,
        AiReadinessStatus::Ready
    );

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("managed.json");
    std::fs::write(
        &path,
        r#"{"schema_version":3,"provider_surfaces":{"allowed_hosts":["allowed.test","vision.googleapis.com"]}}"#,
    )
    .unwrap();
    let manager = ConfigManager::with_paths(root.path().join("settings.json"), Some(path)).unwrap();
    let ledger = Arc::new(maekon_storage::sqlite::SqliteStorage::open_in_memory(30).unwrap());
    manager
        .install_managed_ai_egress(ledger.clone(), |url| {
            reqwest::Url::parse(url).ok()?.host_str().map(str::to_owned)
        })
        .unwrap();

    let policy = DesktopCapabilities::collect(Some(true), &config, async {
        panic!("a policy-only request must never run capability probes")
    })
    .await;
    assert_eq!(
        serde_json::to_value(policy).unwrap(),
        serde_json::json!({"managed_ai_blocked":["llm"]})
    );
    for flag in [None, Some(false)] {
        let full = provider_snapshot(SURFACE, FeatureAvailability::Available, None);
        let mut expected = serde_json::to_value(&full).unwrap();
        expected["managed_ai_blocked"] = serde_json::json!(["llm"]);
        let report = DesktopCapabilities::collect(flag, &config, async { full }).await;
        assert_eq!(serde_json::to_value(report).unwrap(), expected);
    }
    assert!(ledger.recent_egress(10).is_empty());

    let blocked = verified(&config);
    let chat = chat_http(&blocked);
    assert_eq!(chat.status, AiReadinessStatus::Blocked);
    assert_eq!(
        chat.dimensions.provider_invocation,
        AiProviderInvocationReadiness::Unavailable
    );
    assert_eq!(
        chat.reason_code,
        AiReadinessReasonCode::ProviderInvocationUnavailable
    );
    config.ai_provider.llm_api.as_mut().unwrap().endpoint = "https://allowed.test/v1".into();
    assert_eq!(
        chat_http(&verified(&config)).status,
        AiReadinessStatus::Ready
    );

    // The wrong provider type makes the session fall back to the denied
    // catalog URL. Repairing it selects the allowed saved URL again.
    config.ai_provider.llm_api.as_mut().unwrap().surface_id =
        Some("provider_surface.openai.direct_api".into());
    assert_eq!(
        chat_http(&verified(&config)).reason_code,
        AiReadinessReasonCode::ProviderInvocationUnavailable
    );
    config.ai_provider.llm_api.as_mut().unwrap().provider_type = AiProviderType::OpenAi;
    assert_eq!(
        chat_http(&verified(&config)).status,
        AiReadinessStatus::Ready
    );

    // Managed OAuth replaces both saved URLs. Only the OCR destination is allowed.
    let ai = &mut config.ai_provider;
    ai.access_mode = AiAccessMode::ProviderOAuth;
    let llm = ai.llm_api.as_mut().unwrap();
    llm.provider_type = AiProviderType::Generic;
    llm.surface_id = Some("provider_surface.openai.managed_oauth".into());
    let snapshot = provider_snapshot(SURFACE, FeatureAvailability::Available, None);
    assert_eq!(
        http_provider_axes(&snapshot, ai).invocation,
        AiProviderInvocationReadiness::Unavailable
    );
    ai.ocr_provider = OcrProviderType::Remote;
    let mut ocr = endpoint("provider_surface.google.managed_oauth");
    ocr.provider_type = AiProviderType::Google;
    ai.ocr_api = Some(ocr);
    assert_eq!(
        ocr_provider_axes(&snapshot, ai, false).invocation,
        AiProviderInvocationReadiness::Unverified
    );
    assert_eq!(
        cli_axes_from_readiness(&[ProviderCliReadiness::InvocationReady]).invocation,
        AiProviderInvocationReadiness::Unavailable
    );
    let local = AiProviderConfig {
        access_mode: AiAccessMode::LocalModel,
        ..Default::default()
    };
    assert_eq!(
        probe_local_chat_preflight(&local).await.invocation,
        AiProviderInvocationReadiness::Unavailable
    );
    assert!(ledger.recent_egress(10).is_empty());
}

#[tokio::test]
async fn capability_requests_only_skip_inspection_on_explicit_policy_only() {
    let config = http_config(Some("model-a"));
    for flag in [None, Some(false)] {
        let snapshot = provider_snapshot(SURFACE, FeatureAvailability::Available, None);
        let expected = serde_json::to_value(&snapshot).unwrap();
        let report = DesktopCapabilities::collect(flag, &config, async { snapshot }).await;
        assert_eq!(serde_json::to_value(report).unwrap(), expected);
    }
    let report = DesktopCapabilities::collect(Some(true), &config, async {
        panic!("unmanaged policy-only reads must not probe either")
    })
    .await;
    assert_eq!(serde_json::to_value(report).unwrap(), serde_json::json!({}));
}

#[test]
fn diagnostics_use_oauth_catalog_local_resolution_and_opaque_cli_policy() {
    use crate::commands::system::blocked_ai_surfaces;
    use maekon_core::config::LlmProviderType;

    let mut c = AppConfig::default_config();
    c.ai_provider.access_mode = AiAccessMode::ProviderOAuth;
    c.ai_provider.llm_provider = LlmProviderType::Remote;
    let api = |surface: &str, provider: AiProviderType| ExternalApiEndpoint {
        endpoint: "https://stale.test".into(),
        provider_type: provider,
        ..endpoint(surface)
    };
    let chatgpt = |u: &str| u.starts_with("https://chatgpt.com/");
    assert_eq!(blocked_ai_surfaces(&c, chatgpt, true), [AiEgress::Llm]);
    c.ai_provider.llm_api = Some(api(
        "provider_surface.openai.managed_oauth",
        AiProviderType::OpenAi,
    ));
    c.ai_provider.ocr_api = Some(api(
        "provider_surface.google.managed_oauth",
        AiProviderType::Google,
    ));
    c.ai_provider.ocr_provider = OcrProviderType::Remote;
    c.ai_provider.ocr_api.as_mut().unwrap().endpoint = "https://ocr.test".into();
    let old_ocr = |u: &str| u == "https://ocr.test";
    assert!(blocked_ai_surfaces(&c, old_ocr, true).is_empty());
    let stale = |u: &str| u == "https://stale.test";
    let analysis = cfg!(feature = "analysis").then_some(AiEgress::Llm);
    let expected = analysis.as_slice();
    assert_eq!(blocked_ai_surfaces(&c, stale, true), expected);
    assert_eq!(blocked_ai_surfaces(&c, chatgpt, true), [AiEgress::Llm]);
    assert_eq!(
        blocked_ai_surfaces(
            &c,
            |u| u.starts_with("https://vision.googleapis.com/"),
            true
        ),
        [AiEgress::Ocr]
    );
    c.ai_provider.access_mode = AiAccessMode::LocalModel;
    c.ai_provider.llm_api_fallback = c.ai_provider.llm_api.clone();
    assert!(blocked_ai_surfaces(&c, old_ocr, true).is_empty());
    assert!(blocked_ai_surfaces(&c, stale, true).is_empty());
    assert_eq!(
        blocked_ai_surfaces(&c, |u| u == "http://localhost:11434", false),
        [AiEgress::Llm]
    );
    let mut local = c.clone();
    let generic = "provider_surface.generic.direct_api";
    let mut primary = api(generic, AiProviderType::Generic);
    primary.endpoint = "http://127.0.0.1:8080".into();
    local.ai_provider.llm_api = Some(primary);
    let loopback = |u: &str| u == "http://127.0.0.1:8080";
    assert!(blocked_ai_surfaces(&local, loopback, false).is_empty());
    local.ai_provider.llm_api_fallback = None;
    assert_eq!(blocked_ai_surfaces(&local, loopback, false), expected);
    c.ai_provider.access_mode = AiAccessMode::ProviderSubscriptionCli;
    c.ai_provider.ocr_api = Some(api(
        "provider_surface.openai.subprocess_cli",
        AiProviderType::OpenAi,
    ));
    assert_eq!(
        blocked_ai_surfaces(&c, |_| false, true),
        [AiEgress::Ocr, AiEgress::Llm]
    );
    assert!(blocked_ai_surfaces(&c, stale, false).is_empty());
    c.ai_provider.ocr_api = None;
    assert_eq!(blocked_ai_surfaces(&c, |_| false, true), [AiEgress::Llm]);
    c.ai_provider.access_mode = AiAccessMode::ProviderApiKey;
    c.ai_provider.llm_api_fallback = None;
    c.ai_provider.llm_api = Some(api(
        "provider_surface.openai.direct_api",
        AiProviderType::Google,
    ));
    let catalog = |u: &str| u.starts_with("https://api.openai.com/");
    assert_eq!(blocked_ai_surfaces(&c, catalog, true), [AiEgress::Llm]);
    c.ai_provider.llm_api.as_mut().unwrap().provider_type = AiProviderType::OpenAi;
    assert!(blocked_ai_surfaces(&c, catalog, true).is_empty());
}

/// With no model configured the session uses the catalog default, and the
/// fingerprint names that model, so the evidence settles model availability.
#[test]
fn evidence_covers_the_default_model_an_empty_setting_resolves_to() {
    let config = http_config(None);

    let unverified = readiness(
        &config,
        FeatureAvailability::Available,
        &full_text(true),
        false,
    );
    assert_eq!(
        chat_http(&unverified).dimensions.model_availability,
        AiModelAvailability::Unavailable
    );

    let verified = readiness(
        &config,
        FeatureAvailability::Available,
        &full_text(true),
        true,
    );
    assert_analysis_readiness(
        chat_http(&verified),
        AiReadinessReasonCode::Ready,
        AiReadinessAction::None,
    );
}

#[test]
fn withdrawn_consent_blocks_http_chat_despite_evidence() {
    let config = http_config(Some("model-a"));
    let snapshot = readiness(
        &config,
        FeatureAvailability::Available,
        &full_text(false),
        true,
    );
    let chat = chat_http(&snapshot);

    assert_analysis_readiness(
        chat,
        AiReadinessReasonCode::ConsentRequired,
        AiReadinessAction::OpenPrivacyConsent,
    );
    // With the transport compiled in, consent is the only remaining blocker.
    let mut granted = chat.dimensions.clone();
    for consent in &mut granted.consent {
        consent.granted = true;
    }
    assert_analysis_readiness(
        &evaluate_ai_readiness(AiCapabilityId::ChatHttpApi, granted),
        AiReadinessReasonCode::Ready,
        AiReadinessAction::None,
    );
}

#[test]
fn evidence_does_not_revive_a_surface_reported_unavailable() {
    let config = http_config(Some("model-a"));
    let snapshot = readiness(
        &config,
        FeatureAvailability::Unavailable,
        &full_text(true),
        true,
    );

    assert_analysis_readiness(
        chat_http(&snapshot),
        AiReadinessReasonCode::ProviderInvocationUnavailable,
        AiReadinessAction::VerifyProviderInvocation,
    );
}

/// The analysis and summary routes share the HTTP endpoint axes, so a leak of
/// the Chat evidence into them would show up in their dimensions even where
/// an earlier blocker hides it from the reason code.
#[test]
fn evidence_changes_no_capability_other_than_http_chat() {
    let config = http_config(Some("model-a"));
    let consent = ConsentPermissions {
        full_text_extraction: true,
        ocr_processing: true,
        activity_pattern_learning: true,
        ..Default::default()
    };
    let unverified = readiness(&config, FeatureAvailability::Available, &consent, false);
    let verified = readiness(&config, FeatureAvailability::Available, &consent, true);

    assert_eq!(unverified.capabilities.len(), verified.capabilities.len());
    for (before, after) in unverified.capabilities.iter().zip(&verified.capabilities) {
        assert_eq!(before.capability_id, after.capability_id);
        if before.capability_id == AiCapabilityId::ChatHttpApi {
            assert_ne!(before, after);
        } else {
            assert_eq!(
                before, after,
                "{:?} must not read the HTTP Chat evidence",
                before.capability_id
            );
        }
    }
}

/// Readiness names the reason a restart is still needed before evidence can
/// matter: evidence recorded for the boot-time provider does not make a
/// saved, not yet applied provider change ready.
#[test]
fn evidence_does_not_skip_a_pending_restart() {
    let boot = http_config(Some("model-a"));
    let current = http_config(Some("model-b"));
    let snapshot = build_ai_readiness_snapshot_with_local_preflight(
        &provider_snapshot(SURFACE, FeatureAvailability::Available, None),
        &current,
        &boot,
        &full_text(true),
        None,
        true,
    );
    let chat = chat_http(&snapshot);

    assert_analysis_readiness(
        chat,
        AiReadinessReasonCode::RestartRequired,
        AiReadinessAction::RestartApp,
    );
}

/// #12561: an HTTP Chat session resolves an API-key binding only, so the
/// OAuth mode names the access-mode mismatch and points at the AI settings,
/// with or without recorded evidence. The same configuration in the API-key
/// mode is the positive control.
#[test]
fn provider_oauth_reports_the_mode_mismatch_despite_evidence() {
    let mut config = http_config(Some("model-a"));
    config.ai_provider.access_mode = AiAccessMode::ProviderOAuth;

    for verified in [false, true] {
        let snapshot = readiness(
            &config,
            FeatureAvailability::Available,
            &full_text(true),
            verified,
        );
        let chat = chat_http(&snapshot);
        assert_analysis_readiness(
            chat,
            AiReadinessReasonCode::AccessModeMismatch,
            AiReadinessAction::OpenAiSettings,
        );
    }

    config.ai_provider.access_mode = AiAccessMode::ProviderApiKey;
    let snapshot = readiness(
        &config,
        FeatureAvailability::Available,
        &full_text(true),
        true,
    );
    assert_analysis_readiness(
        chat_http(&snapshot),
        AiReadinessReasonCode::Ready,
        AiReadinessAction::None,
    );
}

/// A real old serialized setting has no surface identifier. It remains loadable,
/// but invocation evidence cannot repair the missing credential binding.
#[test]
fn legacy_saved_http_settings_request_resave_before_provider_verification() {
    let mut serialized = serde_json::to_value(http_config(Some("model-a"))).unwrap();
    serialized["ai_provider"]["llm_api"]
        .as_object_mut()
        .unwrap()
        .remove("surface_id");
    let mut legacy: AppConfig = serde_json::from_value(serialized).unwrap();
    assert!(legacy
        .ai_provider
        .llm_api
        .as_ref()
        .unwrap()
        .surface_id
        .is_none());
    for surface in [None, Some(""), Some("  ")] {
        legacy.ai_provider.llm_api.as_mut().unwrap().surface_id = surface.map(str::to_string);
        for verified in [false, true] {
            let snapshot = readiness(
                &legacy,
                FeatureAvailability::Available,
                &full_text(true),
                verified,
            );
            let chat = chat_http(&snapshot);
            assert_analysis_readiness(
                chat,
                AiReadinessReasonCode::HttpChatSettingsResaveRequired,
                AiReadinessAction::OpenAiSettings,
            );
            assert!(chat.dimensions.http_chat_settings_resave_required);
            for capability in &snapshot.capabilities {
                if capability.capability_id != AiCapabilityId::ChatHttpApi {
                    assert!(!capability.dimensions.http_chat_settings_resave_required);
                }
            }
        }
    }
    let denied = readiness(
        &legacy,
        FeatureAvailability::Available,
        &full_text(false),
        true,
    );
    assert_analysis_readiness(
        chat_http(&denied),
        AiReadinessReasonCode::ConsentRequired,
        AiReadinessAction::OpenPrivacyConsent,
    );

    legacy.ai_provider.llm_api = None;
    let absent = readiness(
        &legacy,
        FeatureAvailability::Available,
        &full_text(true),
        true,
    );
    assert_analysis_readiness(
        chat_http(&absent),
        AiReadinessReasonCode::EndpointOrProfileRequired,
        AiReadinessAction::OpenAiSettings,
    );
    assert!(
        !chat_http(&absent)
            .dimensions
            .http_chat_settings_resave_required
    );
}

#[test]
fn resaving_a_legacy_endpoint_still_requires_verification_and_runtime_apply() {
    let mut boot = http_config(Some("model-a"));
    boot.ai_provider.llm_api.as_mut().unwrap().surface_id = None;
    let resaved = http_config(Some("model-a"));
    let unverified = readiness(
        &resaved,
        FeatureAvailability::Available,
        &full_text(true),
        false,
    );
    assert_analysis_readiness(
        chat_http(&unverified),
        AiReadinessReasonCode::ProviderInvocationUnverified,
        AiReadinessAction::VerifyProviderInvocation,
    );
    assert!(
        !chat_http(&unverified)
            .dimensions
            .http_chat_settings_resave_required
    );
    let pending = build_ai_readiness_snapshot_with_local_preflight(
        &provider_snapshot(SURFACE, FeatureAvailability::Available, None),
        &resaved,
        &boot,
        &full_text(true),
        None,
        true,
    );
    assert_analysis_readiness(
        chat_http(&pending),
        AiReadinessReasonCode::RestartRequired,
        AiReadinessAction::RestartApp,
    );
    let verified = readiness(
        &resaved,
        FeatureAvailability::Available,
        &full_text(true),
        true,
    );
    assert_analysis_readiness(
        chat_http(&verified),
        AiReadinessReasonCode::Ready,
        AiReadinessAction::None,
    );
}
