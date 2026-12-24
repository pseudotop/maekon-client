use chrono::{DateTime, Utc};
use maekon_api_contracts::settings::AppSettings;
use maekon_core::acp_mode_policy::keeps_approvals;
use maekon_core::config::{
    AiAccessMode, AiProviderType, AnalysisConfig, CredentialAuthMode, CredentialBackendKind,
    ExternalDataPolicy, LlmProviderType, MicInputMode, NotificationConfig, OcrProviderType,
    PiiFilterLevel, SandboxProfile, StorageConfig, SttLanguage, SttProviderKind, WebConfig,
    Weekday, WhisperModelSize,
};
use maekon_core::ports::secret_store::validate_secret_segment;
use maekon_core::provider_surface::provider_type_from_vendor_id;
use std::collections::HashSet;

use crate::error::ApiError;

pub(crate) fn validate_settings_input(settings: &AppSettings) -> Result<(), ApiError> {
    // #7726 (ctd-W2 E4): delegate storage bounds (retention_days/max_storage_mb) to
    // the core `StorageConfig` SSOT (`crates/maekon-core/src/config/sections/storage.rs`)
    // rather than re-declaring floor/cap literals here. This function previously
    // hardcoded its own `retention_days <= 365` cap that core never enforced (core
    // only ever enforced the floor) — a live divergence: a hand-edited config.json
    // with `retention_days: 1000` loaded fine, but the same value was rejected here.
    // Core deliberately leaves `retention_days` uncapped (see the doc comment on
    // `StorageConfig::validate_bounds`), so that value is now accepted here too.
    // `max_storage_mb`'s floor is also raised (100, was 10 in core) to match what
    // this function has enforced since the original migration.
    StorageConfig {
        db_path: None,
        retention_days: settings.retention_days,
        max_storage_mb: u64::from(settings.max_storage_mb),
    }
    .validate_bounds()
    .map_err(ApiError::BadRequest)?;

    // #7726: delegate to the core `WebConfig` SSOT for the port bound (the desktop
    // WebView CSP allowlist range) instead of the looser, non-matching `>= 1024`
    // sanity check this function previously used on its own — any port outside the
    // CSP-allowed range would have passed this check but still been rejected by
    // `ConfigManager::update`'s internal `AppConfig::validate_bounds()` call later,
    // just with a less specific error. `allow_external`/`integration_auth_token` are
    // intentionally left at their (falsy) `WebConfig::default()` values here — this
    // call validates only the port bound, not the external-access token policy.
    WebConfig {
        port: settings.web_port,
        ..WebConfig::default()
    }
    .validate_bounds()
    .map_err(ApiError::BadRequest)?;

    // #7726: delegate `analysis.max_suggestions` to the core `AnalysisConfig` SSOT.
    // Other fields are left at their defaults so only max_suggestions is checked.
    AnalysisConfig {
        max_suggestions: settings.analysis.max_suggestions as usize,
        ..AnalysisConfig::default()
    }
    .validate_bounds()
    .map_err(ApiError::BadRequest)?;

    // #7726: delegate `notification.idle_notification_mins` to the core
    // `NotificationConfig` SSOT.
    NotificationConfig {
        idle_notification_mins: settings.notification.idle_notification_mins,
        ..NotificationConfig::default()
    }
    .validate_bounds()
    .map_err(ApiError::BadRequest)?;

    if !settings
        .ai_provider
        .ocr_validation
        .min_confidence
        .is_finite()
        || !(0.0..=1.0).contains(&settings.ai_provider.ocr_validation.min_confidence)
    {
        return Err(ApiError::BadRequest(
            "ai_provider.ocr_validation.min_confidence must be within 0.0..=1.0.".to_string(),
        ));
    }
    if !settings
        .ai_provider
        .ocr_validation
        .max_invalid_ratio
        .is_finite()
        || !(0.0..=1.0).contains(&settings.ai_provider.ocr_validation.max_invalid_ratio)
    {
        return Err(ApiError::BadRequest(
            "ai_provider.ocr_validation.max_invalid_ratio must be within 0.0..=1.0.".to_string(),
        ));
    }
    if !settings
        .ai_provider
        .scene_intelligence
        .min_confidence
        .is_finite()
        || !(0.0..=1.0).contains(&settings.ai_provider.scene_intelligence.min_confidence)
    {
        return Err(ApiError::BadRequest(
            "ai_provider.scene_intelligence.min_confidence must be within 0.0..=1.0.".to_string(),
        ));
    }
    if settings.ai_provider.scene_intelligence.max_elements == 0
        || settings.ai_provider.scene_intelligence.max_elements > 1000
    {
        return Err(ApiError::BadRequest(
            "ai_provider.scene_intelligence.max_elements must be within 1..=1000.".to_string(),
        ));
    }
    if settings
        .ai_provider
        .scene_intelligence
        .calibration_min_elements
        == 0
        || settings
            .ai_provider
            .scene_intelligence
            .calibration_min_elements
            > 1000
    {
        return Err(ApiError::BadRequest(
            "ai_provider.scene_intelligence.calibration_min_elements must be within 1..=1000."
                .to_string(),
        ));
    }
    if !settings
        .ai_provider
        .scene_intelligence
        .calibration_min_avg_confidence
        .is_finite()
        || !(0.0..=1.0).contains(
            &settings
                .ai_provider
                .scene_intelligence
                .calibration_min_avg_confidence,
        )
    {
        return Err(ApiError::BadRequest(
            "ai_provider.scene_intelligence.calibration_min_avg_confidence must be within 0.0..=1.0."
                .to_string(),
        ));
    }
    validate_ai_provider_profiles_input(settings)?;
    validate_acp_mode_input(settings)?;
    validate_coaching_settings_input(settings)?;
    validate_audio_settings_input(settings)?;
    validate_focus_auto_settings_input(settings)?;
    Ok(())
}

/// #14325: a saved ACP mode must keep the CLI asking before it acts. Sessions
/// refuse any other mode as well; refusing it here tells the caller at once.
fn validate_acp_mode_input(settings: &AppSettings) -> Result<(), ApiError> {
    match settings.ai_session.acp_mode.as_deref().map(str::trim) {
        Some(mode) if !mode.is_empty() && !keeps_approvals(mode) => Err(ApiError::BadRequest(
            "ai_session.acp_mode must be a mode that keeps asking before the CLI acts.".to_string(),
        )),
        _ => Ok(()),
    }
}

fn validate_coaching_settings_input(settings: &AppSettings) -> Result<(), ApiError> {
    for range in settings.coaching.quiet_hours.iter() {
        validate_hhmm(&range.start, "coaching.quiet_hours[].start")?;
        validate_hhmm(&range.end, "coaching.quiet_hours[].end")?;
    }

    for (name, profile) in settings.coaching.profiles.iter() {
        if name.trim().is_empty() {
            return Err(ApiError::BadRequest(
                "coaching.profiles keys must not be empty.".to_string(),
            ));
        }
        if profile.min_interval_secs == 0 || profile.min_interval_secs > 86_400 {
            return Err(ApiError::BadRequest(format!(
                "coaching.profiles.{name}.min_interval_secs must be within 1..=86400."
            )));
        }
    }

    Ok(())
}

fn validate_audio_settings_input(settings: &AppSettings) -> Result<(), ApiError> {
    parse_stt_language(&settings.audio.language)?;
    parse_whisper_model_size(&settings.audio.model_size)?;
    parse_stt_provider(&settings.audio.stt_provider)?;
    parse_mic_input_mode(&settings.audio.mic_input_mode)?;

    if settings.audio.max_recording_secs == 0 || settings.audio.max_recording_secs > 3600 {
        return Err(ApiError::BadRequest(
            "audio.max_recording_secs must be within 1..=3600.".to_string(),
        ));
    }
    if settings.audio.cloud_timeout_secs == 0 || settings.audio.cloud_timeout_secs > 300 {
        return Err(ApiError::BadRequest(
            "audio.cloud_timeout_secs must be within 1..=300.".to_string(),
        ));
    }
    if !settings.audio.vad_threshold.is_finite()
        || !(0.0..=1.0).contains(&settings.audio.vad_threshold)
    {
        return Err(ApiError::BadRequest(
            "audio.vad_threshold must be within 0.0..=1.0.".to_string(),
        ));
    }
    if settings.audio.vad_silence_ms == 0 {
        return Err(ApiError::BadRequest(
            "audio.vad_silence_ms must be greater than 0.".to_string(),
        ));
    }
    if settings.audio.vad_min_speech_ms == 0 {
        return Err(ApiError::BadRequest(
            "audio.vad_min_speech_ms must be greater than 0.".to_string(),
        ));
    }

    Ok(())
}

fn validate_focus_auto_settings_input(settings: &AppSettings) -> Result<(), ApiError> {
    for schedule in settings.focus_auto.trigger_schedules.iter() {
        validate_hhmm(&schedule.start, "focus_auto.trigger_schedules[].start")?;
        validate_hhmm(&schedule.end, "focus_auto.trigger_schedules[].end")?;
        for day in schedule.days.iter() {
            parse_weekday(day)?;
        }
    }
    Ok(())
}

fn validate_hhmm(value: &str, field: &str) -> Result<(), ApiError> {
    let Some((hour, minute)) = value
        .split_once(':')
        .and_then(|(hour, minute)| Some((hour.parse::<u32>().ok()?, minute.parse::<u32>().ok()?)))
    else {
        return Err(ApiError::BadRequest(format!(
            "{field} must use HH:MM format."
        )));
    };

    if hour >= 24 || minute >= 60 {
        return Err(ApiError::BadRequest(format!(
            "{field} must use HH:MM format."
        )));
    }
    Ok(())
}

fn validate_ai_provider_profiles_input(settings: &AppSettings) -> Result<(), ApiError> {
    let mut seen_profile_ids = HashSet::new();

    for profile in settings.ai_provider.saved_profiles.iter() {
        validate_secret_segment(
            &profile.profile_id,
            "ai_provider.saved_profiles[].profile_id",
        )
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;

        if profile.name.trim().is_empty() {
            return Err(ApiError::BadRequest(
                "ai_provider.saved_profiles[].name must not be empty.".to_string(),
            ));
        }

        if !seen_profile_ids.insert(profile.profile_id.as_str()) {
            return Err(ApiError::BadRequest(format!(
                "Duplicate ai_provider.saved_profiles profile_id: {}",
                profile.profile_id
            )));
        }
    }

    if let Some(active_profile_id) = settings
        .ai_provider
        .active_profile_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if !settings
            .ai_provider
            .saved_profiles
            .iter()
            .any(|profile| profile.profile_id == active_profile_id)
        {
            return Err(ApiError::BadRequest(format!(
                "ai_provider.active_profile_id references an unknown saved profile: {active_profile_id}"
            )));
        }
    }

    Ok(())
}

pub(crate) fn parse_pii_filter_level(value: &str) -> Result<PiiFilterLevel, ApiError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "off" => Ok(PiiFilterLevel::Off),
        "basic" => Ok(PiiFilterLevel::Basic),
        "standard" => Ok(PiiFilterLevel::Standard),
        "strict" => Ok(PiiFilterLevel::Strict),
        _ => Err(ApiError::BadRequest(format!(
            "Invalid privacy.pii_filter_level value: {value}"
        ))),
    }
}

pub(crate) fn parse_weekday(value: &str) -> Result<Weekday, ApiError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "mon" => Ok(Weekday::Mon),
        "tue" => Ok(Weekday::Tue),
        "wed" => Ok(Weekday::Wed),
        "thu" => Ok(Weekday::Thu),
        "fri" => Ok(Weekday::Fri),
        "sat" => Ok(Weekday::Sat),
        "sun" => Ok(Weekday::Sun),
        _ => Err(ApiError::BadRequest(format!(
            "Invalid schedule.active_days value: {value}"
        ))),
    }
}

pub(crate) fn parse_stt_language(value: &str) -> Result<SttLanguage, ApiError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "auto" => Ok(SttLanguage::Auto),
        "en" => Ok(SttLanguage::En),
        "ko" => Ok(SttLanguage::Ko),
        _ => Err(ApiError::BadRequest(format!(
            "Invalid audio.language value: {value}"
        ))),
    }
}

pub(crate) fn parse_whisper_model_size(value: &str) -> Result<WhisperModelSize, ApiError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "tiny" => Ok(WhisperModelSize::Tiny),
        "base" => Ok(WhisperModelSize::Base),
        "small" => Ok(WhisperModelSize::Small),
        "medium" => Ok(WhisperModelSize::Medium),
        _ => Err(ApiError::BadRequest(format!(
            "Invalid audio.model_size value: {value}"
        ))),
    }
}

pub(crate) fn parse_stt_provider(value: &str) -> Result<SttProviderKind, ApiError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "local" => Ok(SttProviderKind::Local),
        "cloud" => Ok(SttProviderKind::Cloud),
        _ => Err(ApiError::BadRequest(format!(
            "Invalid audio.stt_provider value: {value}"
        ))),
    }
}

pub(crate) fn parse_mic_input_mode(value: &str) -> Result<MicInputMode, ApiError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "push_to_talk" | "pushtotalk" => Ok(MicInputMode::PushToTalk),
        "voice_activity" | "voiceactivity" => Ok(MicInputMode::VoiceActivity),
        _ => Err(ApiError::BadRequest(format!(
            "Invalid audio.mic_input_mode value: {value}"
        ))),
    }
}

pub(crate) fn parse_sandbox_profile(value: &str) -> Result<SandboxProfile, ApiError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "permissive" => Ok(SandboxProfile::Permissive),
        "standard" | "balanced" => Ok(SandboxProfile::Standard),
        "strict" => Ok(SandboxProfile::Strict),
        _ => Err(ApiError::BadRequest(format!(
            "Invalid sandbox.profile value: {value}"
        ))),
    }
}

pub(crate) fn parse_ocr_provider(value: &str) -> Result<OcrProviderType, ApiError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "local" => Ok(OcrProviderType::Local),
        "remote" => Ok(OcrProviderType::Remote),
        _ => Err(ApiError::BadRequest(format!(
            "Invalid ai_provider.ocr_provider value: {value}"
        ))),
    }
}

pub(crate) fn parse_ai_access_mode(value: &str) -> Result<AiAccessMode, ApiError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "providerapikey" | "provider_api_key" | "api" | "apikey" => {
            Ok(AiAccessMode::ProviderApiKey)
        }
        "localmodel" | "local_model" | "local" => Ok(AiAccessMode::LocalModel),
        "providersubscriptioncli" | "provider_subscription_cli" | "cli" | "subscription" => {
            Ok(AiAccessMode::ProviderSubscriptionCli)
        }
        "provideroauth" | "provider_oauth" | "oauth" => Ok(AiAccessMode::ProviderOAuth),
        _ => Err(ApiError::BadRequest(format!(
            "Invalid ai_provider.access_mode value: {value}"
        ))),
    }
}

pub(crate) fn parse_ai_provider_type(value: &str) -> Result<AiProviderType, ApiError> {
    provider_type_from_vendor_id(value).ok_or_else(|| {
        ApiError::BadRequest(format!(
            "Invalid ai_provider.api.provider_type value: {value}"
        ))
    })
}

pub(crate) fn parse_llm_provider(value: &str) -> Result<LlmProviderType, ApiError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "local" => Ok(LlmProviderType::Local),
        "remote" => Ok(LlmProviderType::Remote),
        _ => Err(ApiError::BadRequest(format!(
            "Invalid ai_provider.llm_provider value: {value}"
        ))),
    }
}

pub(crate) fn parse_external_data_policy(value: &str) -> Result<ExternalDataPolicy, ApiError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "piifilterstrict" => Ok(ExternalDataPolicy::PiiFilterStrict),
        "piifilterstandard" => Ok(ExternalDataPolicy::PiiFilterStandard),
        "allowfiltered" => Ok(ExternalDataPolicy::AllowFiltered),
        "disabled" => Ok(ExternalDataPolicy::PiiFilterStrict),
        _ => Err(ApiError::BadRequest(format!(
            "Invalid ai_provider.external_data_policy value: {value}"
        ))),
    }
}

pub(crate) fn parse_credential_auth_mode(value: &str) -> Result<CredentialAuthMode, ApiError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "api_key" | "apikey" => Ok(CredentialAuthMode::ApiKey),
        "managed_oauth" | "managedoauth" => Ok(CredentialAuthMode::ManagedOAuth),
        "cli_bridge" | "clibridge" => Ok(CredentialAuthMode::CliBridge),
        _ => Err(ApiError::BadRequest(format!(
            "Invalid ai_provider.api.auth_mode value: {value}"
        ))),
    }
}

pub(crate) fn parse_credential_backend_kind(
    value: &str,
) -> Result<CredentialBackendKind, ApiError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "os_secret_store" | "ossecretstore" => Ok(CredentialBackendKind::OsSecretStore),
        "file_secret_store" | "filesecretstore" => Ok(CredentialBackendKind::FileSecretStore),
        "env" => Ok(CredentialBackendKind::Env),
        "bridge_managed" | "bridgemanaged" => Ok(CredentialBackendKind::BridgeManaged),
        "unavailable" => Ok(CredentialBackendKind::Unavailable),
        _ => Err(ApiError::BadRequest(format!(
            "Invalid ai_provider.api.backend_kind value: {value}"
        ))),
    }
}

pub(crate) fn is_managed_auth_mode(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "managed_oauth" | "cli_bridge"
    )
}

pub(crate) fn trim_to_option(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub(crate) fn parse_optional_rfc3339_utc(
    value: Option<&str>,
    field_name: &str,
) -> Result<Option<DateTime<Utc>>, ApiError> {
    let Some(raw) = value else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    let parsed = DateTime::parse_from_rfc3339(trimmed).map_err(|_| {
        ApiError::BadRequest(format!(
            "{field_name} must use RFC3339 format. Example: 2026-02-24T03:00:00Z"
        ))
    })?;

    Ok(Some(parsed.with_timezone(&Utc)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Datelike, Timelike};
    use maekon_api_contracts::settings::AppSettings;

    fn valid_settings() -> AppSettings {
        AppSettings::default()
    }

    // ── validate_settings_input ─────────────────────────────────────

    #[test]
    fn validate_accepts_default_settings() {
        let s = valid_settings();
        // validate_settings_input returns Result<(), ApiError>; Ok(()) is the
        // complete correct outcome for well-formed defaults.  The contract has no
        // payload beyond the Ok discriminant (#5594).
        validate_settings_input(&s).expect("AppSettings::default() must pass all validation rules");
    }

    #[test]
    fn validate_accepts_blank_or_approval_keeping_acp_modes_only() {
        for mode in [None, Some("  "), Some("plan"), Some(" Default ")] {
            let mut s = valid_settings();
            s.ai_session.acp_mode = mode.map(str::to_string);
            validate_settings_input(&s).expect("blank or approval-keeping ACP mode");
        }
        for mode in ["bypassPermissions", "yolo"] {
            let mut s = valid_settings();
            s.ai_session.acp_mode = Some(mode.to_string());
            let err = validate_settings_input(&s).unwrap_err();
            assert!(
                matches!(&err, ApiError::BadRequest(message) if message.contains("ai_session.acp_mode")),
                "expected the ACP mode to be refused, got: {err:?}"
            );
        }
    }

    #[test]
    fn validate_rejects_invalid_coaching_quiet_hours_time() {
        let mut s = valid_settings();
        s.coaching.quiet_hours = vec![maekon_api_contracts::settings::CoachingTimeRangeSettings {
            start: "24:00".to_string(),
            end: "07:30".to_string(),
        }];

        let err = validate_settings_input(&s).unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest, got: {err:?}"
        );
    }

    #[test]
    fn validate_rejects_zero_coaching_profile_interval() {
        let mut s = valid_settings();
        s.coaching
            .profiles
            .get_mut("FocusGuard")
            .expect("default FocusGuard profile")
            .min_interval_secs = 0;

        let err = validate_settings_input(&s).unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest, got: {err:?}"
        );
    }

    #[test]
    fn validate_rejects_zero_retention_days() {
        let mut s = valid_settings();
        s.retention_days = 0;
        let err = validate_settings_input(&s).unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest, got: {err:?}"
        );
    }

    /// #7726 (ctd-W2 E4): regression coverage for the pre-fix boundary
    /// divergence. Before this change, `retention_days = 1000` was accepted by
    /// core (which never enforced a cap — see `StorageConfig::validate_bounds`)
    /// but rejected here (this function's now-removed 365-day cap) — a value
    /// that loaded fine from a hand-edited `config.json` was inexplicably
    /// un-settable through the web dashboard UI. Both boundaries must now agree
    /// that large retention windows are accepted.
    #[test]
    fn validate_accepts_retention_days_above_former_365_cap() {
        let mut s = valid_settings();
        s.retention_days = 1000;
        validate_settings_input(&s).expect(
            "retention_days=1000 must now be accepted — core deliberately leaves this field uncapped",
        );
    }

    #[test]
    fn validate_accepts_retention_days_boundary() {
        // #7726: the upper end of this range is no longer a rejection boundary
        // (core deliberately leaves retention_days uncapped) — 365 remains a
        // representative "large but plausible" value, not the true ceiling.
        for days in [1u32, 365] {
            let mut s = valid_settings();
            s.retention_days = days;
            // Pin the exact boundary value that was accepted: the loop variable
            // must have been applied to the struct before validation (#5594).
            validate_settings_input(&s)
                .unwrap_or_else(|e| panic!("retention_days={days} must be accepted; got {e:?}"));
            assert_eq!(
                s.retention_days, days,
                "struct field must equal tested boundary"
            );
        }
    }

    #[test]
    fn validate_rejects_max_storage_below_100() {
        let mut s = valid_settings();
        s.max_storage_mb = 99;
        let err = validate_settings_input(&s).unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest, got: {err:?}"
        );
    }

    #[test]
    fn validate_rejects_max_storage_above_10000() {
        let mut s = valid_settings();
        s.max_storage_mb = 10001;
        let err = validate_settings_input(&s).unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest, got: {err:?}"
        );
    }

    #[test]
    fn validate_accepts_max_storage_boundary() {
        for mb in [100u32, 10000] {
            let mut s = valid_settings();
            s.max_storage_mb = mb;
            // Pin the exact boundary value that was accepted (#5594).
            validate_settings_input(&s)
                .unwrap_or_else(|e| panic!("max_storage_mb={mb} must be accepted; got {e:?}"));
            assert_eq!(
                s.max_storage_mb, mb,
                "struct field must equal tested boundary"
            );
        }
    }

    #[test]
    fn validate_rejects_web_port_below_1024() {
        let mut s = valid_settings();
        s.web_port = 1023;
        let err = validate_settings_input(&s).unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest, got: {err:?}"
        );
    }

    /// #7726 (ctd-W2 E4): regression coverage for the pre-fix boundary
    /// divergence. Before this change, `web_port = 1024` was accepted by this
    /// function's own `>= 1024` sanity check, but any port outside
    /// `DEFAULT_WEB_PORT..=DEFAULT_WEB_PORT_END` (the desktop WebView CSP
    /// allowlist enforced by core's `WebConfig::validate_bounds`) would still
    /// have been rejected downstream by `ConfigManager::update`. Both
    /// boundaries must now agree that a port outside the CSP range is rejected
    /// here directly, with an accurate error message.
    #[test]
    fn validate_rejects_web_port_1024_outside_csp_range() {
        let mut s = valid_settings();
        s.web_port = 1024;
        let err = validate_settings_input(&s)
            .expect_err("web_port=1024 is outside the CSP-allowed range and must be rejected");
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest, got: {err:?}"
        );
    }

    #[test]
    fn validate_accepts_web_port_default_csp_range() {
        let mut s = valid_settings();
        s.web_port = maekon_core::config::DEFAULT_WEB_PORT;
        // Pin the exact boundary port: DEFAULT_WEB_PORT is the minimum valid
        // port within the desktop WebView CSP allowlist range.
        // validate_settings_input must accept it and the field must equal what was set (#5594).
        validate_settings_input(&s)
            .expect("web_port=DEFAULT_WEB_PORT (minimum valid CSP-range port) must be accepted");
        assert_eq!(
            s.web_port,
            maekon_core::config::DEFAULT_WEB_PORT,
            "struct field must equal tested boundary"
        );
    }

    #[test]
    fn validate_rejects_ocr_min_confidence_above_1() {
        let mut s = valid_settings();
        s.ai_provider.ocr_validation.min_confidence = 1.01;
        let err = validate_settings_input(&s).unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest, got: {err:?}"
        );
    }

    #[test]
    fn validate_rejects_ocr_min_confidence_negative() {
        let mut s = valid_settings();
        s.ai_provider.ocr_validation.min_confidence = -0.01;
        let err = validate_settings_input(&s).unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest, got: {err:?}"
        );
    }

    #[test]
    fn validate_rejects_ocr_min_confidence_nan() {
        let mut s = valid_settings();
        s.ai_provider.ocr_validation.min_confidence = f64::NAN;
        let err = validate_settings_input(&s).unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest, got: {err:?}"
        );
    }

    #[test]
    fn validate_rejects_ocr_min_confidence_inf() {
        let mut s = valid_settings();
        s.ai_provider.ocr_validation.min_confidence = f64::INFINITY;
        let err = validate_settings_input(&s).unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest, got: {err:?}"
        );
    }

    #[test]
    fn validate_accepts_ocr_min_confidence_boundary() {
        for val in [0.0f64, 1.0] {
            let mut s = valid_settings();
            s.ai_provider.ocr_validation.min_confidence = val;
            // Pin the exact boundary value: 0.0 and 1.0 are the inclusive endpoints
            // of the valid [0.0, 1.0] range (#5594).
            validate_settings_input(&s).unwrap_or_else(|e| {
                panic!("ocr_validation.min_confidence={val} must be accepted; got {e:?}")
            });
            assert!(
                (s.ai_provider.ocr_validation.min_confidence - val).abs() < f64::EPSILON,
                "struct field must equal tested boundary"
            );
        }
    }

    #[test]
    fn validate_rejects_ocr_max_invalid_ratio_above_1() {
        let mut s = valid_settings();
        s.ai_provider.ocr_validation.max_invalid_ratio = 1.001;
        let err = validate_settings_input(&s).unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest, got: {err:?}"
        );
    }

    #[test]
    fn validate_rejects_ocr_max_invalid_ratio_nan() {
        let mut s = valid_settings();
        s.ai_provider.ocr_validation.max_invalid_ratio = f64::NAN;
        let err = validate_settings_input(&s).unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest, got: {err:?}"
        );
    }

    #[test]
    fn validate_rejects_scene_min_confidence_above_1() {
        let mut s = valid_settings();
        s.ai_provider.scene_intelligence.min_confidence = 1.5;
        let err = validate_settings_input(&s).unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest, got: {err:?}"
        );
    }

    #[test]
    fn validate_rejects_scene_min_confidence_neg_inf() {
        let mut s = valid_settings();
        s.ai_provider.scene_intelligence.min_confidence = f64::NEG_INFINITY;
        let err = validate_settings_input(&s).unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest, got: {err:?}"
        );
    }

    #[test]
    fn validate_rejects_scene_max_elements_zero() {
        let mut s = valid_settings();
        s.ai_provider.scene_intelligence.max_elements = 0;
        let err = validate_settings_input(&s).unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest, got: {err:?}"
        );
    }

    #[test]
    fn validate_rejects_scene_max_elements_above_1000() {
        let mut s = valid_settings();
        s.ai_provider.scene_intelligence.max_elements = 1001;
        let err = validate_settings_input(&s).unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest, got: {err:?}"
        );
    }

    #[test]
    fn validate_accepts_scene_max_elements_boundary() {
        for val in [1u32, 1000] {
            let mut s = valid_settings();
            s.ai_provider.scene_intelligence.max_elements = val;
            // Pin the exact boundary value: 1 and 1000 are the inclusive endpoints
            // of the valid [1, 1000] range (#5594).
            validate_settings_input(&s).unwrap_or_else(|e| {
                panic!("scene_intelligence.max_elements={val} must be accepted; got {e:?}")
            });
            assert_eq!(
                s.ai_provider.scene_intelligence.max_elements, val,
                "struct field must equal tested boundary"
            );
        }
    }

    #[test]
    fn validate_rejects_calibration_min_elements_zero() {
        let mut s = valid_settings();
        s.ai_provider.scene_intelligence.calibration_min_elements = 0;
        let err = validate_settings_input(&s).unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest, got: {err:?}"
        );
    }

    #[test]
    fn validate_rejects_calibration_min_elements_above_1000() {
        let mut s = valid_settings();
        s.ai_provider.scene_intelligence.calibration_min_elements = 1001;
        let err = validate_settings_input(&s).unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest, got: {err:?}"
        );
    }

    #[test]
    fn validate_rejects_calibration_min_avg_confidence_above_1() {
        let mut s = valid_settings();
        s.ai_provider
            .scene_intelligence
            .calibration_min_avg_confidence = 1.1;
        let err = validate_settings_input(&s).unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest, got: {err:?}"
        );
    }

    #[test]
    fn validate_rejects_calibration_min_avg_confidence_nan() {
        let mut s = valid_settings();
        s.ai_provider
            .scene_intelligence
            .calibration_min_avg_confidence = f64::NAN;
        let err = validate_settings_input(&s).unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest, got: {err:?}"
        );
    }

    #[test]
    fn validate_rejects_unknown_audio_tokens() {
        let mut s = valid_settings();
        s.audio.stt_provider = "satellite".to_string();
        let err = validate_settings_input(&s).unwrap_err();
        match err {
            ApiError::BadRequest(message) => {
                assert!(message.contains("audio.stt_provider"), "message: {message}");
            }
            other => panic!("expected BadRequest, got {other:?}"),
        }
    }

    #[test]
    fn validate_rejects_invalid_focus_auto_schedule_time() {
        let mut s = valid_settings();
        s.focus_auto.trigger_schedules =
            vec![maekon_api_contracts::settings::FocusScheduleSettings {
                start: "25:00".to_string(),
                end: "12:00".to_string(),
                days: vec!["Mon".to_string()],
            }];
        let err = validate_settings_input(&s).unwrap_err();
        match err {
            ApiError::BadRequest(message) => {
                assert!(
                    message.contains("focus_auto.trigger_schedules[].start"),
                    "message: {message}"
                );
            }
            other => panic!("expected BadRequest, got {other:?}"),
        }
    }

    // ── #7726 (ctd-W2 E4): analysis.max_suggestions / notification.idle_notification_mins ──

    #[test]
    fn validate_rejects_zero_max_suggestions() {
        let mut s = valid_settings();
        s.analysis.max_suggestions = 0;
        let err = validate_settings_input(&s).unwrap_err();
        match err {
            ApiError::BadRequest(message) => {
                assert!(message.contains("max_suggestions"), "message: {message}");
            }
            other => panic!("expected BadRequest, got {other:?}"),
        }
    }

    #[test]
    fn validate_rejects_max_suggestions_above_200() {
        let mut s = valid_settings();
        s.analysis.max_suggestions = 201;
        let err = validate_settings_input(&s).unwrap_err();
        match err {
            ApiError::BadRequest(message) => {
                assert!(message.contains("max_suggestions"), "message: {message}");
            }
            other => panic!("expected BadRequest, got {other:?}"),
        }
    }

    #[test]
    fn validate_accepts_max_suggestions_boundary() {
        for val in [1u32, 200] {
            let mut s = valid_settings();
            s.analysis.max_suggestions = val;
            validate_settings_input(&s)
                .unwrap_or_else(|e| panic!("max_suggestions={val} must be accepted; got {e:?}"));
        }
    }

    #[test]
    fn validate_rejects_zero_idle_notification_mins() {
        let mut s = valid_settings();
        s.notification.idle_notification_mins = 0;
        let err = validate_settings_input(&s).unwrap_err();
        match err {
            ApiError::BadRequest(message) => {
                assert!(
                    message.contains("idle_notification_mins"),
                    "message: {message}"
                );
            }
            other => panic!("expected BadRequest, got {other:?}"),
        }
    }

    // ── parse_pii_filter_level ──────────────────────────────────────

    #[test]
    fn parse_pii_filter_level_valid_lowercase() {
        assert_eq!(parse_pii_filter_level("off").unwrap(), PiiFilterLevel::Off);
        assert_eq!(
            parse_pii_filter_level("basic").unwrap(),
            PiiFilterLevel::Basic
        );
        assert_eq!(
            parse_pii_filter_level("standard").unwrap(),
            PiiFilterLevel::Standard
        );
        assert_eq!(
            parse_pii_filter_level("strict").unwrap(),
            PiiFilterLevel::Strict
        );
    }

    #[test]
    fn parse_pii_filter_level_case_insensitive() {
        assert_eq!(parse_pii_filter_level("OFF").unwrap(), PiiFilterLevel::Off);
        assert_eq!(
            parse_pii_filter_level("Basic").unwrap(),
            PiiFilterLevel::Basic
        );
    }

    #[test]
    fn parse_pii_filter_level_trims_whitespace() {
        assert_eq!(
            parse_pii_filter_level("  strict  ").unwrap(),
            PiiFilterLevel::Strict
        );
    }

    #[test]
    fn parse_pii_filter_level_invalid() {
        let err = parse_pii_filter_level("maximum").unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest, got: {err:?}"
        );
    }

    // ── parse_weekday ───────────────────────────────────────────────

    #[test]
    fn parse_weekday_valid_lowercase() {
        let cases = [
            ("mon", Weekday::Mon),
            ("tue", Weekday::Tue),
            ("wed", Weekday::Wed),
            ("thu", Weekday::Thu),
            ("fri", Weekday::Fri),
            ("sat", Weekday::Sat),
            ("sun", Weekday::Sun),
        ];
        for (input, expected) in cases {
            assert_eq!(parse_weekday(input).unwrap(), expected);
        }
    }

    #[test]
    fn parse_weekday_case_insensitive() {
        assert_eq!(parse_weekday("MON").unwrap(), Weekday::Mon);
        assert_eq!(parse_weekday("Sun").unwrap(), Weekday::Sun);
    }

    #[test]
    fn parse_weekday_invalid() {
        let err = parse_weekday("monday").unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest for 'monday', got: {err:?}"
        );
        let err = parse_weekday("").unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest for '', got: {err:?}"
        );
    }

    // ── parse_sandbox_profile ───────────────────────────────────────

    #[test]
    fn parse_sandbox_profile_valid() {
        assert_eq!(
            parse_sandbox_profile("permissive").unwrap(),
            SandboxProfile::Permissive
        );
        assert_eq!(
            parse_sandbox_profile("standard").unwrap(),
            SandboxProfile::Standard
        );
        assert_eq!(
            parse_sandbox_profile("balanced").unwrap(),
            SandboxProfile::Standard
        );
        assert_eq!(
            parse_sandbox_profile("strict").unwrap(),
            SandboxProfile::Strict
        );
    }

    #[test]
    fn parse_sandbox_profile_invalid() {
        let err = parse_sandbox_profile("relaxed").unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest, got: {err:?}"
        );
    }

    // ── parse_ocr_provider ──────────────────────────────────────────

    #[test]
    fn parse_ocr_provider_valid() {
        assert_eq!(parse_ocr_provider("local").unwrap(), OcrProviderType::Local);
        assert_eq!(
            parse_ocr_provider("remote").unwrap(),
            OcrProviderType::Remote
        );
    }

    #[test]
    fn parse_ocr_provider_invalid() {
        let err = parse_ocr_provider("cloud").unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest, got: {err:?}"
        );
    }

    // ── parse_ai_access_mode ────────────────────────────────────────

    #[test]
    fn parse_ai_access_mode_api_key_aliases() {
        for alias in ["providerapikey", "provider_api_key", "api", "apikey"] {
            assert_eq!(
                parse_ai_access_mode(alias).unwrap(),
                AiAccessMode::ProviderApiKey
            );
        }
    }

    #[test]
    fn parse_ai_access_mode_local_model_aliases() {
        for alias in ["localmodel", "local_model", "local"] {
            assert_eq!(
                parse_ai_access_mode(alias).unwrap(),
                AiAccessMode::LocalModel
            );
        }
    }

    #[test]
    fn parse_ai_access_mode_subscription_cli_aliases() {
        for alias in [
            "providersubscriptioncli",
            "provider_subscription_cli",
            "cli",
            "subscription",
        ] {
            assert_eq!(
                parse_ai_access_mode(alias).unwrap(),
                AiAccessMode::ProviderSubscriptionCli
            );
        }
    }

    #[test]
    fn parse_ai_access_mode_oauth_aliases() {
        for alias in ["provideroauth", "provider_oauth", "oauth"] {
            assert_eq!(
                parse_ai_access_mode(alias).unwrap(),
                AiAccessMode::ProviderOAuth
            );
        }
    }

    #[test]
    fn parse_ai_access_mode_invalid() {
        let err = parse_ai_access_mode("bearer").unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest, got: {err:?}"
        );
    }

    // ── parse_llm_provider ──────────────────────────────────────────

    #[test]
    fn parse_llm_provider_valid() {
        assert_eq!(parse_llm_provider("local").unwrap(), LlmProviderType::Local);
        assert_eq!(
            parse_llm_provider("remote").unwrap(),
            LlmProviderType::Remote
        );
    }

    #[test]
    fn parse_llm_provider_invalid() {
        let err = parse_llm_provider("hybrid").unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest, got: {err:?}"
        );
    }

    // ── parse_external_data_policy ──────────────────────────────────

    #[test]
    fn parse_external_data_policy_valid() {
        assert_eq!(
            parse_external_data_policy("piifilterstrict").unwrap(),
            ExternalDataPolicy::PiiFilterStrict
        );
        assert_eq!(
            parse_external_data_policy("piifilterstandard").unwrap(),
            ExternalDataPolicy::PiiFilterStandard
        );
        assert_eq!(
            parse_external_data_policy("allowfiltered").unwrap(),
            ExternalDataPolicy::AllowFiltered
        );
        assert_eq!(
            parse_external_data_policy("disabled").unwrap(),
            ExternalDataPolicy::PiiFilterStrict
        );
    }

    #[test]
    fn parse_external_data_policy_invalid() {
        let err = parse_external_data_policy("allow_all").unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest, got: {err:?}"
        );
    }

    // ── parse_credential_auth_mode ──────────────────────────────────

    #[test]
    fn parse_credential_auth_mode_api_key_aliases() {
        for alias in ["api_key", "apikey"] {
            assert_eq!(
                parse_credential_auth_mode(alias).unwrap(),
                CredentialAuthMode::ApiKey
            );
        }
    }

    #[test]
    fn parse_credential_auth_mode_managed_oauth_aliases() {
        for alias in ["managed_oauth", "managedoauth"] {
            assert_eq!(
                parse_credential_auth_mode(alias).unwrap(),
                CredentialAuthMode::ManagedOAuth
            );
        }
    }

    #[test]
    fn parse_credential_auth_mode_cli_bridge_aliases() {
        for alias in ["cli_bridge", "clibridge"] {
            assert_eq!(
                parse_credential_auth_mode(alias).unwrap(),
                CredentialAuthMode::CliBridge
            );
        }
    }

    #[test]
    fn parse_credential_auth_mode_invalid() {
        let err = parse_credential_auth_mode("basic_auth").unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest, got: {err:?}"
        );
    }

    // ── parse_credential_backend_kind ───────────────────────────────

    #[test]
    fn parse_credential_backend_kind_os_secret_store_aliases() {
        for alias in ["os_secret_store", "ossecretstore"] {
            assert_eq!(
                parse_credential_backend_kind(alias).unwrap(),
                CredentialBackendKind::OsSecretStore
            );
        }
    }

    #[test]
    fn parse_credential_backend_kind_file_secret_store_aliases() {
        for alias in ["file_secret_store", "filesecretstore"] {
            assert_eq!(
                parse_credential_backend_kind(alias).unwrap(),
                CredentialBackendKind::FileSecretStore
            );
        }
    }

    #[test]
    fn parse_credential_backend_kind_env() {
        assert_eq!(
            parse_credential_backend_kind("env").unwrap(),
            CredentialBackendKind::Env
        );
    }

    #[test]
    fn parse_credential_backend_kind_bridge_managed_aliases() {
        for alias in ["bridge_managed", "bridgemanaged"] {
            assert_eq!(
                parse_credential_backend_kind(alias).unwrap(),
                CredentialBackendKind::BridgeManaged
            );
        }
    }

    #[test]
    fn parse_credential_backend_kind_unavailable() {
        assert_eq!(
            parse_credential_backend_kind("unavailable").unwrap(),
            CredentialBackendKind::Unavailable
        );
    }

    #[test]
    fn parse_credential_backend_kind_invalid() {
        let err = parse_credential_backend_kind("memory").unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "expected ApiError::BadRequest, got: {err:?}"
        );
    }

    // ── is_managed_auth_mode ────────────────────────────────────────

    #[test]
    fn is_managed_auth_mode_returns_true() {
        assert!(is_managed_auth_mode("managed_oauth"));
        assert!(is_managed_auth_mode("cli_bridge"));
    }

    #[test]
    fn is_managed_auth_mode_returns_false() {
        assert!(!is_managed_auth_mode("api_key"));
        assert!(!is_managed_auth_mode("apikey"));
        assert!(!is_managed_auth_mode(""));
    }

    #[test]
    fn is_managed_auth_mode_trims_and_lowercases() {
        assert!(is_managed_auth_mode("  Managed_OAuth  "));
        assert!(is_managed_auth_mode(" CLI_BRIDGE "));
    }

    // ── trim_to_option ──────────────────────────────────────────────

    #[test]
    fn trim_to_option_empty_returns_none() {
        assert_eq!(trim_to_option(""), None);
    }

    #[test]
    fn trim_to_option_whitespace_only_returns_none() {
        assert_eq!(trim_to_option("   "), None);
    }

    #[test]
    fn trim_to_option_non_empty_returns_trimmed() {
        assert_eq!(trim_to_option("  hello  "), Some("hello".to_string()));
    }

    #[test]
    fn trim_to_option_no_trimming_needed() {
        assert_eq!(trim_to_option("value"), Some("value".to_string()));
    }

    // ── parse_optional_rfc3339_utc ──────────────────────────────────

    #[test]
    fn parse_optional_rfc3339_utc_none_returns_ok_none() {
        assert_eq!(parse_optional_rfc3339_utc(None, "field").unwrap(), None);
    }

    #[test]
    fn parse_optional_rfc3339_utc_empty_returns_ok_none() {
        assert_eq!(parse_optional_rfc3339_utc(Some(""), "field").unwrap(), None);
    }

    #[test]
    fn parse_optional_rfc3339_utc_whitespace_returns_ok_none() {
        assert_eq!(
            parse_optional_rfc3339_utc(Some("   "), "field").unwrap(),
            None
        );
    }

    #[test]
    fn parse_optional_rfc3339_utc_valid_returns_datetime() {
        let result = parse_optional_rfc3339_utc(Some("2026-02-24T03:00:00Z"), "field").unwrap();
        assert!(result.is_some());
        let dt = result.unwrap();
        assert_eq!(dt.year(), 2026);
        assert_eq!(dt.month(), 2);
        assert_eq!(dt.day(), 24);
    }

    #[test]
    fn parse_optional_rfc3339_utc_valid_with_offset() {
        let result =
            parse_optional_rfc3339_utc(Some("2026-02-24T12:00:00+09:00"), "field").unwrap();
        assert!(result.is_some());
        // Converted to UTC: 2026-02-24T03:00:00Z
        assert_eq!(result.unwrap().hour(), 3);
    }

    #[test]
    fn parse_optional_rfc3339_utc_invalid_format() {
        let err = parse_optional_rfc3339_utc(Some("not-a-date"), "expires_at")
            .expect_err("should reject invalid format");
        match err {
            ApiError::BadRequest(msg) => {
                assert!(msg.contains("expires_at"));
                assert!(msg.contains("RFC3339"));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }
}
