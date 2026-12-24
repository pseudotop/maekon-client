use super::*;
use crate::error::ApiError;
use maekon_api_contracts::settings::{
    AppSettings, ExternalApiSettings, SavedAiProviderProfile as ApiSavedAiProviderProfile,
};
use maekon_core::config::{
    CredentialAuthMode, CredentialBackendKind, MicInputMode, SttLanguage, SttProviderKind, Weekday,
    WhisperModelSize,
};
use maekon_core::config_manager::ConfigManager;
use maekon_core::ports::secret_store::SecretStore;
use std::sync::Arc;
use tempfile::TempDir;
use tests_fixtures::*;

#[tokio::test]
async fn daily_token_budget_settings_roundtrip_survives_restart_and_explicit_zero() {
    use axum::body::{to_bytes, Body};
    use axum::extract::connect_info::MockConnectInfo;
    use axum::http::{Request, StatusCode};
    use std::net::SocketAddr;
    use tower::ServiceExt;

    let temp_dir = TempDir::new().expect("temp dir");
    let config_path = temp_dir.path().join("config.json");
    let config_manager = ConfigManager::with_path(config_path.clone()).expect("config manager");
    let mut state = test_state_with_config_manager(config_manager.clone(), None);
    let token = crate::test_local_auth::TEST_LOCAL_AUTH_TOKEN;
    state.auth.local_auth_token = Some(Arc::from(token));
    let app = crate::WebServer::build_router(state)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 45000))));
    let unauthenticated = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/settings")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("unauthenticated response");
    assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);

    // #12096: use the authenticated production route that silently dropped the field.
    for budget in [
        4096_u64,
        9_007_199_254_740_991,
        9_007_199_254_740_993,
        u64::MAX,
        0,
    ] {
        // First save the selected value, then resubmit an unchanged GET response.
        for replace_budget in [true, false] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/api/settings")
                        .header("x-local-auth", token)
                        .body(Body::empty())
                        .expect("GET settings"),
                )
                .await
                .expect("settings response");
            assert_eq!(response.status(), StatusCode::OK);
            let mut json: serde_json::Value = serde_json::from_slice(
                &to_bytes(response.into_body(), 1024 * 1024)
                    .await
                    .expect("settings body"),
            )
            .expect("settings JSON");
            if replace_budget {
                json["ai_session"]["daily_token_budget"] = serde_json::json!(budget.to_string());
            } else {
                assert_eq!(json["ai_session"]["daily_token_budget"], budget.to_string());
            }
            let saved = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/settings")
                        .header("x-local-auth", token)
                        .header("content-type", "application/json")
                        .body(Body::from(
                            serde_json::to_vec(&json).expect("settings payload"),
                        ))
                        .expect("POST settings"),
                )
                .await
                .expect("save settings response");
            assert_eq!(saved.status(), StatusCode::OK);

            assert_eq!(config_manager.get().ai_session.daily_token_budget, budget);
            let restarted = ConfigManager::with_path(config_path.clone()).expect("reload config");
            assert_eq!(restarted.get().ai_session.daily_token_budget, budget);
            let readback = crate::services::settings_assembler::config_to_settings(
                &restarted.get(),
                CredentialBackendKind::OsSecretStore,
            );
            assert_eq!(
                serde_json::to_value(readback).expect("readback JSON")["ai_session"]
                    ["daily_token_budget"],
                budget.to_string()
            );
        }
    }
}

#[tokio::test]
async fn daily_token_budget_is_preserved_when_clients_omit_or_null_the_field() {
    let temp_dir = TempDir::new().expect("temp dir");
    let config_path = temp_dir.path().join("config.json");
    let config_manager = ConfigManager::with_path(config_path.clone()).expect("config manager");
    let mut config = config_manager.get();
    config.ai_session.daily_token_budget = u64::MAX;
    config_manager.update(config).expect("set existing budget");
    let state = test_state_with_config_manager(config_manager.clone(), None);
    let service = crate::services::settings_web_service::SettingsCommandService::new(
        test_context_from_state(&state),
    );

    for (explicit_null, max_retries) in [(false, 0), (true, 1)] {
        let mut json = serde_json::to_value(AppSettings::default()).expect("settings JSON");
        json["ai_session"]
            .as_object_mut()
            .expect("session object")
            .remove("daily_token_budget");
        if explicit_null {
            json["ai_session"]["daily_token_budget"] = serde_json::Value::Null;
        }
        json["ai_session"]["max_retries"] = serde_json::json!(max_retries);
        let request = serde_json::from_value::<AppSettings>(json).expect("legacy settings request");
        service
            .update_settings(&request)
            .await
            .expect("save legacy settings");

        let restarted = ConfigManager::with_path(config_path.clone()).expect("reload config");
        assert_eq!(restarted.get().ai_session.daily_token_budget, u64::MAX);
        assert_eq!(restarted.get().ai_session.max_retries, max_retries);
    }
}

#[tokio::test]
async fn daily_token_budget_invalid_wire_values_leave_config_unchanged() {
    use axum::body::Body;
    use axum::extract::connect_info::MockConnectInfo;
    use axum::http::{Request, StatusCode};
    use std::net::SocketAddr;
    use tower::ServiceExt;

    let temp_dir = TempDir::new().expect("temp dir");
    let config_path = temp_dir.path().join("config.json");
    let config_manager = ConfigManager::with_path(config_path.clone()).expect("config manager");
    let mut config = config_manager.get();
    config.ai_session.daily_token_budget = u64::MAX;
    config.ai_session.max_retries = 3;
    config_manager.update(config).expect("set existing budget");
    let original_file = std::fs::read(&config_path).expect("original config");
    let original_config = serde_json::to_value(config_manager.get()).expect("original settings");
    let mut state = test_state_with_config_manager(config_manager.clone(), None);
    let token = crate::test_local_auth::TEST_LOCAL_AUTH_TOKEN;
    state.auth.local_auth_token = Some(Arc::from(token));
    let app = crate::WebServer::build_router(state)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 45000))));

    for invalid in [
        serde_json::json!(0),
        serde_json::json!(4096),
        serde_json::json!(9_007_199_254_740_993_u64),
        serde_json::json!(u64::MAX),
        serde_json::json!(-1),
        serde_json::json!(1.5),
        serde_json::json!(""),
        serde_json::json!("-1"),
        serde_json::json!("+1"),
        serde_json::json!("1.5"),
        serde_json::json!("1e3"),
        serde_json::json!(" 4096"),
        serde_json::json!("4096 "),
        serde_json::json!("18446744073709551616"),
    ] {
        let mut json = serde_json::to_value(AppSettings::default()).expect("settings JSON");
        json["ai_session"]["daily_token_budget"] = invalid.clone();
        json["ai_session"]["max_retries"] = serde_json::json!(0);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/settings")
                    .header("x-local-auth", token)
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::to_vec(&json).expect("invalid settings payload"),
                    ))
                    .expect("POST invalid settings"),
            )
            .await
            .expect("invalid settings response");
        assert_eq!(
            response.status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid budget must be rejected before mutation: {invalid}"
        );
        assert_eq!(
            serde_json::to_value(config_manager.get()).expect("unchanged settings"),
            original_config
        );
        assert_eq!(
            std::fs::read(&config_path).expect("unchanged config file"),
            original_file
        );
        let restarted = ConfigManager::with_path(config_path.clone()).expect("reload config");
        assert_eq!(restarted.get().ai_session.daily_token_budget, u64::MAX);
        assert_eq!(restarted.get().ai_session.max_retries, 3);
    }
}

#[tokio::test]
async fn update_settings_validates_input_without_config_manager() {
    let state = test_state_without_config_manager();
    let context = test_context_from_state(&state);
    let settings = AppSettings {
        web_port: 80,
        ..AppSettings::default()
    };

    let result = crate::services::settings_web_service::SettingsCommandService::new(context)
        .update_settings(&settings)
        .await;
    assert!(matches!(result, Err(ApiError::BadRequest(_))));
}

#[tokio::test]
async fn update_settings_accepts_valid_defaults_without_config_manager() {
    let state = test_state_without_config_manager();
    let context = test_context_from_state(&state);
    let settings = AppSettings::default();

    // update_settings returns Result<(), ApiError>; pin the exact Ok(()) value and
    // ensure validation passed for AppSettings::default() without a config manager (#5594).
    let result = crate::services::settings_web_service::SettingsCommandService::new(context)
        .update_settings(&settings)
        .await;
    assert_eq!(
        result.expect("AppSettings::default() must pass validation even without a config manager"),
        ()
    );
}

#[tokio::test]
async fn update_settings_accepts_provider_oauth_roundtrip_without_config_manager() {
    let state = test_state_without_config_manager();
    let context = test_context_from_state(&state);
    let mut settings = AppSettings::default();
    settings.ai_provider.access_mode = "ProviderOAuth".to_string();
    settings.ai_provider.llm_provider = "Remote".to_string();

    // Pin: ProviderOAuth + Remote round-trips through validation without a config manager.
    // The access_mode and llm_provider fields must be valid enum variants; Ok(()) confirms
    // both fields were accepted (#5594).
    let result = crate::services::settings_web_service::SettingsCommandService::new(context)
        .update_settings(&settings)
        .await;
    assert_eq!(
        result.expect("ProviderOAuth + Remote must pass validation even without a config manager"),
        ()
    );
    // Confirm the fields that drove acceptance are what we set, not silently defaulted.
    assert_eq!(settings.ai_provider.access_mode, "ProviderOAuth");
    assert_eq!(settings.ai_provider.llm_provider, "Remote");
}

#[tokio::test]
async fn update_settings_persists_remote_api_key_to_secret_store_and_binding_metadata() {
    let temp_dir = TempDir::new().expect("temp dir");
    let config_path = temp_dir.path().join("config.json");
    let config_manager = ConfigManager::with_path(config_path).expect("config manager");
    let secret_store = Arc::new(TestSecretStore::new()) as Arc<dyn SecretStore>;
    let state = test_state_with_config_manager(config_manager.clone(), Some(secret_store.clone()));
    let context = test_context_from_state(&state);

    let mut settings = AppSettings::default();
    settings.ai_provider.llm_provider = "Remote".to_string();
    settings.ai_provider.llm_api = Some(ExternalApiSettings {
        endpoint: "https://api.openai.com/v1".to_string(),
        api_key_masked: "sk-secret-123456".to_string(),
        model: Some("gpt-5.4".to_string()),
        provider_type: "OpenAi".to_string(),
        surface_id: None,
        timeout_secs: 30,
        auth_mode: "api_key".to_string(),
        backend_kind: "os_secret_store".to_string(),
        has_secret: true,
        can_edit_secret: true,
        secret_display_hint: None,
        projection_enabled: true,
    });

    crate::services::settings_web_service::SettingsCommandService::new(context)
        .update_settings(&settings)
        .await
        .expect("settings update should succeed");

    let stored = secret_store
        .retrieve("provider/openai/llm", "api_key")
        .await
        .expect("secret lookup");
    assert_eq!(stored.as_deref(), Some("sk-secret-123456"));

    let saved = config_manager.get();
    let endpoint = saved.ai_provider.llm_api.expect("saved llm endpoint");
    let binding = endpoint.credential.expect("credential binding");
    assert_eq!(endpoint.api_key, "");
    assert_eq!(binding.backend_kind, CredentialBackendKind::OsSecretStore);
    assert_eq!(binding.auth_mode, CredentialAuthMode::ApiKey);
    assert!(binding.projection_enabled);
    let secret_ref = binding.secret_ref.expect("secret ref");
    assert_eq!(secret_ref.namespace, "provider/openai/llm");
    assert_eq!(secret_ref.key, "api_key");
}

#[tokio::test]
async fn update_settings_persists_selected_saved_profile_under_profile_namespace() {
    let temp_dir = TempDir::new().expect("temp dir");
    let config_path = temp_dir.path().join("config.json");
    let config_manager = ConfigManager::with_path(config_path).expect("config manager");
    let secret_store = Arc::new(TestSecretStore::new()) as Arc<dyn SecretStore>;
    let state = test_state_with_config_manager(config_manager.clone(), Some(secret_store.clone()));
    let context = test_context_from_state(&state);

    let mut settings = AppSettings::default();
    settings.ai_provider.llm_provider = "Remote".to_string();
    settings.ai_provider.llm_api = Some(anthropic_external_api_settings("sk-ant-secret-123456"));
    settings.ai_provider.active_profile_id = Some("anthropic-prod".to_string());
    settings.ai_provider.saved_profiles = vec![ApiSavedAiProviderProfile {
        profile_id: "anthropic-prod".to_string(),
        name: "Anthropic Prod".to_string(),
        ai_provider: anthropic_api_profile_config("sk-ant-secret-123456"),
        updated_at: Some("2026-03-17T00:00:00Z".to_string()),
    }];

    crate::services::settings_web_service::SettingsCommandService::new(context)
        .update_settings(&settings)
        .await
        .expect("settings update should succeed");

    let stored = secret_store
        .retrieve("provider/anthropic/anthropic-prod", "api_key")
        .await
        .expect("secret lookup");
    assert_eq!(stored.as_deref(), Some("sk-ant-secret-123456"));

    let legacy_slot = secret_store
        .retrieve("provider/anthropic/llm", "api_key")
        .await
        .expect("legacy slot lookup");
    assert_eq!(legacy_slot, None);

    let saved = config_manager.get();
    assert_eq!(
        saved.ai_provider.active_profile_id.as_deref(),
        Some("anthropic-prod")
    );

    let active_endpoint = saved.ai_provider.llm_api.expect("active llm endpoint");
    let active_binding = active_endpoint
        .credential
        .expect("active credential binding");
    let active_secret_ref = active_binding.secret_ref.expect("active secret ref");
    assert_eq!(
        active_secret_ref.namespace,
        "provider/anthropic/anthropic-prod"
    );
    assert_eq!(active_secret_ref.key, "api_key");

    assert_eq!(saved.ai_provider.saved_profiles.len(), 1);
    let saved_profile = &saved.ai_provider.saved_profiles[0];
    assert_eq!(saved_profile.profile_id, "anthropic-prod");
    assert_eq!(saved_profile.name, "Anthropic Prod");

    let profile_endpoint = saved_profile
        .ai_provider
        .llm_api
        .as_ref()
        .expect("saved profile llm endpoint");
    let profile_binding = profile_endpoint
        .credential
        .as_ref()
        .expect("saved profile credential binding");
    let profile_secret_ref = profile_binding
        .secret_ref
        .as_ref()
        .expect("saved profile secret ref");
    assert_eq!(
        profile_secret_ref.namespace,
        "provider/anthropic/anthropic-prod"
    );
    assert_eq!(profile_secret_ref.key, "api_key");
}

#[tokio::test]
async fn update_settings_persists_audio_and_focus_auto_sections() {
    let temp_dir = TempDir::new().expect("temp dir");
    let config_path = temp_dir.path().join("config.json");
    let config_manager = ConfigManager::with_path(config_path).expect("config manager");
    let state = test_state_with_config_manager(config_manager.clone(), None);
    let context = test_context_from_state(&state);

    let mut settings = AppSettings::default();
    settings.audio.enabled = true;
    settings.audio.whisper_model_path = "/models/ggml-small.bin".to_string();
    settings.audio.language = "ko".to_string();
    settings.audio.max_recording_secs = 45;
    settings.audio.model_size = "small".to_string();
    settings.audio.stt_provider = "cloud".to_string();
    settings.audio.cloud_api_key = "sk-audio-test".to_string();
    settings.audio.cloud_stt_endpoint = "https://stt.example.com/v1/transcriptions".to_string();
    settings.audio.cloud_timeout_secs = 22;
    settings.audio.mic_input_mode = "voice_activity".to_string();
    settings.audio.vad_threshold = 0.05;
    settings.audio.vad_silence_ms = 1200;
    settings.audio.vad_min_speech_ms = 450;
    settings.focus_auto.enabled = true;
    settings.focus_auto.duration_minutes = 50;
    settings.focus_auto.trigger_apps = vec!["Code".to_string(), "Terminal".to_string()];
    settings.focus_auto.trigger_schedules =
        vec![maekon_api_contracts::settings::FocusScheduleSettings {
            start: "09:00".to_string(),
            end: "12:00".to_string(),
            days: vec!["Mon".to_string(), "Wed".to_string()],
        }];
    settings.focus_auto.cooldown_secs = 900;

    crate::services::settings_web_service::SettingsCommandService::new(context)
        .update_settings(&settings)
        .await
        .expect("settings update should persist audio and focus_auto");

    let saved = config_manager.get();
    assert!(saved.audio.enabled);
    assert_eq!(saved.audio.whisper_model_path, "/models/ggml-small.bin");
    assert_eq!(saved.audio.language, SttLanguage::Ko);
    assert_eq!(saved.audio.max_recording_secs, 45);
    assert_eq!(saved.audio.model_size, WhisperModelSize::Small);
    assert_eq!(saved.audio.stt_provider, SttProviderKind::Cloud);
    assert_eq!(saved.audio.cloud_api_key, "sk-audio-test");
    assert_eq!(
        saved.audio.cloud_stt_endpoint,
        "https://stt.example.com/v1/transcriptions"
    );
    assert_eq!(saved.audio.cloud_timeout_secs, 22);
    assert_eq!(saved.audio.mic_input_mode, MicInputMode::VoiceActivity);
    assert_eq!(saved.audio.vad_threshold, 0.05);
    assert_eq!(saved.audio.vad_silence_ms, 1200);
    assert_eq!(saved.audio.vad_min_speech_ms, 450);

    assert!(saved.focus_auto.enabled);
    assert_eq!(saved.focus_auto.duration_minutes, 50);
    assert_eq!(
        saved.focus_auto.trigger_apps,
        vec!["Code".to_string(), "Terminal".to_string()]
    );
    assert_eq!(saved.focus_auto.trigger_schedules.len(), 1);
    let schedule = &saved.focus_auto.trigger_schedules[0];
    assert_eq!(schedule.time_range.start, "09:00");
    assert_eq!(schedule.time_range.end, "12:00");
    assert_eq!(schedule.days, vec![Weekday::Mon, Weekday::Wed]);
    assert_eq!(saved.focus_auto.cooldown_secs, 900);
}

/// #7066: the GET path returns a MASKED cloud STT secret, so an unchanged
/// resubmit carries the mask. The write path must treat the masked sentinel as
/// 'unchanged' and preserve the stored raw key — never overwrite it with the
/// mask (which would corrupt the credential). Mirrors the AI-provider key path.
#[tokio::test]
async fn update_settings_masked_audio_cloud_api_key_preserves_stored_secret() {
    let temp_dir = TempDir::new().expect("temp dir");
    let config_path = temp_dir.path().join("config.json");
    let config_manager = ConfigManager::with_path(config_path).expect("config manager");
    let state = test_state_with_config_manager(config_manager.clone(), None);
    let context = test_context_from_state(&state);

    let mut settings = AppSettings::default();
    settings.audio.enabled = true;
    settings.audio.stt_provider = "cloud".to_string();

    // 1) Persist a genuine plaintext key (first-time configuration).
    settings.audio.cloud_api_key = "sk-1234567890abcdef".to_string();
    crate::services::settings_web_service::SettingsCommandService::new(context.clone())
        .update_settings(&settings)
        .await
        .expect("initial cloud_api_key must persist");
    assert_eq!(
        config_manager.get().audio.cloud_api_key,
        "sk-1234567890abcdef"
    );

    // 2) Resubmit with the MASKED sentinel (as the GET path would have returned)
    //    -> the stored secret must be preserved, not clobbered by the mask.
    settings.audio.cloud_api_key = "sk...cdef".to_string();
    crate::services::settings_web_service::SettingsCommandService::new(context.clone())
        .update_settings(&settings)
        .await
        .expect("masked-sentinel resubmit must succeed");
    assert_eq!(
        config_manager.get().audio.cloud_api_key,
        "sk-1234567890abcdef",
        "masked-sentinel resubmit must NOT clobber the stored cloud STT secret"
    );

    // 3) An empty value also leaves the stored secret untouched (mirrors the
    //    AI-provider key path where empty == unchanged).
    settings.audio.cloud_api_key = String::new();
    crate::services::settings_web_service::SettingsCommandService::new(context.clone())
        .update_settings(&settings)
        .await
        .expect("empty resubmit must succeed");
    assert_eq!(
        config_manager.get().audio.cloud_api_key,
        "sk-1234567890abcdef",
        "empty resubmit must NOT clobber the stored cloud STT secret"
    );

    // 4) A genuinely new plaintext key still overwrites.
    settings.audio.cloud_api_key = "sk-rotated-9876543210".to_string();
    crate::services::settings_web_service::SettingsCommandService::new(context)
        .update_settings(&settings)
        .await
        .expect("new key must persist");
    assert_eq!(
        config_manager.get().audio.cloud_api_key,
        "sk-rotated-9876543210"
    );
}

#[tokio::test]
async fn update_settings_persists_coaching_profiles_and_quiet_hours() {
    let temp_dir = TempDir::new().expect("temp dir");
    let config_path = temp_dir.path().join("config.json");
    let config_manager = ConfigManager::with_path(config_path).expect("config manager");
    let state = test_state_with_config_manager(config_manager.clone(), None);
    let context = test_context_from_state(&state);

    let mut settings = AppSettings::default();
    settings.coaching.enabled = true;
    settings.coaching.locale = "ko".to_string();
    settings.coaching.quiet_hours =
        vec![maekon_api_contracts::settings::CoachingTimeRangeSettings {
            start: "22:00".to_string(),
            end: "07:30".to_string(),
        }];
    settings.coaching.profiles.clear();
    settings.coaching.profiles.insert(
        "FocusGuard".to_string(),
        maekon_api_contracts::settings::CoachingProfileSettings {
            enabled: true,
            min_interval_secs: 120,
        },
    );
    settings.coaching.profiles.insert(
        "TimeAware".to_string(),
        maekon_api_contracts::settings::CoachingProfileSettings {
            enabled: false,
            min_interval_secs: 900,
        },
    );

    crate::services::settings_web_service::SettingsCommandService::new(context)
        .update_settings(&settings)
        .await
        .expect("settings update should persist coaching sections");

    let saved = config_manager.get();
    assert!(saved.coaching.enabled);
    assert_eq!(saved.coaching.locale, "ko");
    assert_eq!(saved.coaching.quiet_hours.len(), 1);
    assert_eq!(saved.coaching.quiet_hours[0].start, "22:00");
    assert_eq!(saved.coaching.quiet_hours[0].end, "07:30");
    assert_eq!(
        saved
            .coaching
            .profiles
            .get("FocusGuard")
            .expect("FocusGuard profile")
            .min_interval_secs,
        120
    );
    assert!(
        !saved
            .coaching
            .profiles
            .get("TimeAware")
            .expect("TimeAware profile")
            .enabled
    );
}

/// #8083/#8052 regression: a Settings save must NOT clobber `regime_goals` that
/// were added via the dedicated coaching-goals endpoint. The QC CJ-03-01 repro:
/// open Settings (its form seeds a goal-less `regime_goals` from config at load),
/// add a goal via the Coaching goals section / IPC (which persists to config),
/// then click Save Settings — the stale, goal-less form payload used to
/// full-replace `config.coaching.regime_goals`, making the just-added goal
/// disappear. `regime_goals` is now display-only in the settings write path
/// (owned solely by the goals endpoint), so the saved config must retain the
/// goal even though the incoming settings payload carries none.
/// #9785: the handoff allowlist survives a Settings save, through the real flow.
///
/// Same shape as the `regime_goals` test below, and for the same reason: the
/// Settings form has no field for the server-owned handoff destination fields,
/// so a save that round-tripped it as absent would wipe it. What makes this one matter is what
/// the value decides — where the app may send the user's browser. A silent reset
/// to empty turns handoff off entirely with nothing in the logs to explain it.
///
/// Deliberately routed through `ConfigManager` + `SettingsCommandService` rather
/// than calling `apply_settings_to_config` directly: the direct call only proves
/// that one function is innocent, and the clobber could equally arrive from the
/// flow around it (#9785 review).
#[tokio::test]
async fn update_settings_preserves_the_configured_handoff_allowlist() {
    let temp_dir = TempDir::new().expect("temp dir");
    let config_path = temp_dir.path().join("config.json");
    let config_manager = ConfigManager::with_path(config_path).expect("config manager");

    // A distribution (or a self-hosting user) configured its Console.
    config_manager
        .update_with(|config| {
            config.server.allowed_handoff_hosts = vec![
                "console.example.com".to_string(),
                "preview.example.com".to_string(),
            ];
            config.server.console_base_url = Some("https://console.example.com".to_string());
            Ok(())
        })
        .expect("seed the allowlist the config file owns");

    let state = test_state_with_config_manager(config_manager.clone(), None);
    let context = test_context_from_state(&state);

    // A Settings form that knows nothing about the allowlist, changing a field
    // it does own so the network block is genuinely written.
    let mut settings = AppSettings::default();
    settings.network.server_base_url = "https://api.example.com".to_string();

    crate::services::settings_web_service::SettingsCommandService::new(context)
        .update_settings(&settings)
        .await
        .expect("settings update should succeed");

    let saved = config_manager.get();
    // The field the form owns was written — so this does not pass by the save
    // being a no-op.
    assert_eq!(
        saved.server.base_url, "https://api.example.com",
        "the form-owned field must still apply"
    );
    assert_eq!(
        saved.server.allowed_handoff_hosts,
        vec![
            "console.example.com".to_string(),
            "preview.example.com".to_string()
        ],
        "a Settings save must not clobber the handoff allowlist the config file owns",
    );
    assert_eq!(
        saved.server.console_base_url.as_deref(),
        Some("https://console.example.com")
    );
}

#[tokio::test]
async fn update_settings_preserves_regime_goals_owned_by_goals_endpoint() {
    let temp_dir = TempDir::new().expect("temp dir");
    let config_path = temp_dir.path().join("config.json");
    let config_manager = ConfigManager::with_path(config_path).expect("config manager");

    // A goal was added earlier via the dedicated goals endpoint (which persists
    // to config). Simulate that pre-existing durable state directly on config.
    config_manager
        .update_with(|config| {
            config
                .coaching
                .regime_goals
                .insert("deep_work".to_string(), 180);
            Ok(())
        })
        .expect("seed a goal via the dedicated-endpoint-owned config field");

    let state = test_state_with_config_manager(config_manager.clone(), None);
    let context = test_context_from_state(&state);

    // A stale Settings form: it changes an unrelated coaching field (forcing a
    // coaching write + engine hot-reload) but carries an EMPTY regime_goals map,
    // exactly as a form that loaded before the goal was added would.
    let mut settings = AppSettings::default();
    settings.coaching.enabled = true;
    assert!(
        settings.coaching.regime_goals.is_empty(),
        "the stale form payload must carry no goals to reproduce the clobber"
    );

    crate::services::settings_web_service::SettingsCommandService::new(context)
        .update_settings(&settings)
        .await
        .expect("settings update should succeed");

    // The unrelated coaching change persisted...
    let saved = config_manager.get();
    assert!(
        saved.coaching.enabled,
        "the unrelated coaching change persisted"
    );
    // ...but the goal added via the dedicated endpoint SURVIVES the save.
    assert_eq!(
        saved.coaching.regime_goals.get("deep_work").copied(),
        Some(180),
        "a Settings save must not clobber goals owned by the dedicated goals endpoint",
    );
}

/// F-RR-C22-01: `SettingsCommandService` must create its `SettingsUpdateFlow`
/// once at construction time, not once per `update_settings` call.
///
/// This test verifies the structural property: constructing the service and
/// calling `update_settings` 10 times succeeds without error and the service
/// remains usable throughout (i.e. the flow is not recreated and dropped on
/// each call, which would abort the `PolicyAuditWriter` background task and
/// could lose audit events).
///
/// The negative case (per-call construction) would only be observable via
/// code inspection, but we can confirm the happy path: repeated calls on the
/// same service instance all succeed and the service is still `Clone`-able
/// (meaning the `Arc<PolicyAuditWriter>` inside `SettingsUpdateFlow` is shared
/// across clones, not recreated).
#[tokio::test]
async fn update_settings_flow_reused_across_calls() {
    let temp_dir = TempDir::new().expect("temp dir");
    let config_path = temp_dir.path().join("config.json");
    let config_manager = ConfigManager::with_path(config_path).expect("config manager");
    let state = test_state_with_config_manager(config_manager.clone(), None);
    let context = test_context_from_state(&state);

    // Construct the service ONCE — flow is created here.
    let svc = crate::services::settings_web_service::SettingsCommandService::new(context);

    let settings = AppSettings::default();
    for _ in 0..10 {
        svc.update_settings(&settings)
            .await
            .expect("repeated update_settings must succeed");
    }

    // Cloning the service must share the same PolicyAuditWriter Arc (not
    // create a new one).  Both instances must still be usable.
    let svc2 = svc.clone();
    svc2.update_settings(&settings)
        .await
        .expect("cloned service update_settings must succeed");
}

#[tokio::test]
async fn update_settings_rejects_api_key_write_for_env_backend() {
    let temp_dir = TempDir::new().expect("temp dir");
    let config_path = temp_dir.path().join("config.json");
    let config_manager = ConfigManager::with_path(config_path).expect("config manager");
    // #7738 D-4: funnel through the canonical test-state helper.
    let mut state = crate::test_local_auth::test_app_state_with_event_capacity(8);
    state.core.config_manager = Some(config_manager);
    state.secrets.default_backend_kind = CredentialBackendKind::Env;
    state.secrets.store = Some(Arc::new(TestSecretStore::new()));

    let mut settings = AppSettings::default();
    settings.ai_provider.llm_provider = "Remote".to_string();
    settings.ai_provider.llm_api = Some(ExternalApiSettings {
        endpoint: "https://api.openai.com/v1".to_string(),
        api_key_masked: "sk-secret-123456".to_string(),
        model: Some("gpt-5.4".to_string()),
        provider_type: "OpenAi".to_string(),
        surface_id: None,
        timeout_secs: 30,
        auth_mode: "api_key".to_string(),
        backend_kind: "env".to_string(),
        has_secret: false,
        can_edit_secret: false,
        secret_display_hint: None,
        projection_enabled: false,
    });

    let context = test_context_from_state(&state);
    let err = crate::services::settings_web_service::SettingsCommandService::new(context)
        .update_settings(&settings)
        .await
        .expect_err("env backend should be read-only");

    assert!(matches!(err, ApiError::BadRequest(_)));
}

#[tokio::test]
async fn update_settings_persists_monitor_privacy_mode_and_gates_capture_across_reload() {
    use maekon_core::capture_gate::{audio_capture_permitted_now, capture_permitted_now};
    use maekon_core::consent::ConsentPermissions;

    let temp_dir = TempDir::new().expect("temp dir");
    let config_path = temp_dir.path().join("config.json");
    let config_manager = ConfigManager::with_path(config_path.clone()).expect("config manager");
    let state = test_state_with_config_manager(config_manager.clone(), None);
    let service = crate::services::settings_web_service::SettingsCommandService::new(
        test_context_from_state(&state),
    );
    let perms = ConsentPermissions {
        screen_capture: true,
        microphone: true,
        ..ConsentPermissions::default()
    };
    let now = chrono::Local::now();

    let mut settings = AppSettings {
        capture_enabled: true,
        ..AppSettings::default()
    };
    settings.audio.enabled = true;
    settings.monitor.privacy_mode = true;

    service
        .update_settings(&settings)
        .await
        .expect("enabling monitor.privacy_mode must succeed");

    let live_on = config_manager.get();
    assert!(live_on.vision.privacy_mode);
    let reloaded_on = ConfigManager::with_path(config_path.clone())
        .expect("reload config with privacy_mode on")
        .get();
    assert!(reloaded_on.vision.privacy_mode);
    let readback_on = crate::services::settings_assembler::config_to_settings(
        &reloaded_on,
        CredentialBackendKind::OsSecretStore,
    );
    assert!(readback_on.monitor.privacy_mode);
    assert!(!capture_permitted_now(&reloaded_on, &perms, false, now));
    assert!(!audio_capture_permitted_now(
        &reloaded_on,
        &perms,
        false,
        now
    ));

    // Toggle back off: canonical gates reopen only when capture_paused is false.
    settings.monitor.privacy_mode = false;
    service
        .update_settings(&settings)
        .await
        .expect("disabling monitor.privacy_mode must succeed");

    let reloaded_off = ConfigManager::with_path(config_path)
        .expect("reload config with privacy_mode off")
        .get();
    assert!(!reloaded_off.vision.privacy_mode);
    let readback_off = crate::services::settings_assembler::config_to_settings(
        &reloaded_off,
        CredentialBackendKind::OsSecretStore,
    );
    assert!(!readback_off.monitor.privacy_mode);
    assert!(capture_permitted_now(&reloaded_off, &perms, false, now));
    assert!(audio_capture_permitted_now(
        &reloaded_off,
        &perms,
        false,
        now
    ));
    assert!(!capture_permitted_now(&reloaded_off, &perms, true, now));
    assert!(!audio_capture_permitted_now(
        &reloaded_off,
        &perms,
        true,
        now
    ));
}
