//! Managed (MDM) configuration overlay — issue #4832 (E20-40).
//!
//! An enterprise administrator can deploy a read-only `managed.json` policy file
//! to a system-wide, admin-writable location. Any field present in that file is
//! **locked**: the local user cannot override it. Enforcement happens at the
//! single `ConfigManager` write chokepoint (`update` / `update_with` /
//! construction), so every mutation path — the settings HTTP API, the Tauri
//! WebView IPC, backup restore, scheduler writers — is clamped by construction.
//!
//! ## Design
//! - `managed.json` ABSENT  ⇒ no policy ⇒ normal operation (consumer default).
//! - `managed.json` PRESENT but malformed / bad enum / future schema_version
//!   ⇒ **fail-closed**: the app refuses to start unmanaged (a present-but-broken
//!   policy file means the admin *intended* locks; silently ignoring it would be
//!   fail-open on privacy/telemetry).
//!
//! ## Scope (MVP)
//! Only the hardcoded lockable allowlist below is supported. The struct *is* the
//! allowlist — locking an arbitrary `AppConfig` path is compile-time impossible.
//! Native OS policy stores (registry/plist/dconf), ADMX templates (#4837), and
//! staged-rollout descriptors (#4836) are out of scope; this layer is their
//! foundation (plain serde, dotted-path lock identities, single load seam).

use crate::config::{
    AppConfig, CloudSttPolicy, LlmProviderType, OcrProviderType, PiiFilterLevel, SandboxProfile,
    StorageConfig,
};
use crate::error::CoreError;
use crate::provider_surface::canonical_provider_surface_id;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

fn default_managed_schema_version() -> u32 {
    // Unversioned files predate host enforcement. Advertising v3 explicitly
    // prevents an older client from silently ignoring a new allowlist.
    2
}

fn normalize_policy_token(value: &str) -> String {
    value.trim().to_ascii_lowercase().replace('-', "_")
}

fn sandbox_profile_rank(profile: SandboxProfile) -> u8 {
    match profile {
        SandboxProfile::Permissive => 0,
        SandboxProfile::Standard => 1,
        SandboxProfile::Strict => 2,
    }
}

fn sandbox_profile_id(profile: SandboxProfile) -> &'static str {
    match profile {
        SandboxProfile::Permissive => "permissive",
        SandboxProfile::Standard => "standard",
        SandboxProfile::Strict => "strict",
    }
}

fn feature_pin_reason(feature: &str, pin: ManagedFeaturePin) -> String {
    let state = match pin {
        ManagedFeaturePin::Disabled => "disabled",
        ManagedFeaturePin::AllowedWithUserConsent => "allowed_with_user_consent",
    };
    format!("managed.feature.{feature}.{state}")
}

/// Locked privacy policy fields.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedPrivacy {
    /// Lock `privacy.pii_filter_level` to this value when present.
    #[serde(default)]
    pub pii_filter_level: Option<PiiFilterLevel>,
    /// Enforce a minimum PII filter floor without lowering stricter user values.
    #[serde(default)]
    pub min_pii_filter_level: Option<PiiFilterLevel>,
}

/// Locked telemetry policy fields.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedTelemetry {
    /// Lock `telemetry.enabled` to this value when present.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Lock `telemetry.crash_reports` to this value when present.
    #[serde(default)]
    pub crash_reports: Option<bool>,
}

/// Locked vision (screen-capture) policy fields.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedVision {
    /// Lock `vision.capture_enabled` to this value when present.
    #[serde(default)]
    pub capture_enabled: Option<bool>,
}

/// Locked audio policy fields.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedAudio {
    /// Lock `audio.cloud_stt_policy` to this value when present.
    #[serde(default)]
    pub cloud_stt_policy: Option<CloudSttPolicy>,
}

/// Locked update policy fields (kill-switch foundation, #4836).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedUpdate {
    /// Lock `update.enabled` to this value when present.
    /// Locking `false` is an immediate fleet kill-switch.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Lock `update.min_allowed_version` (semver floor) when present. Pins the
    /// oldest release the auto-updater may install — a downgrade/rollback guard
    /// below a security baseline (#4836).
    #[serde(default)]
    pub min_allowed_version: Option<String>,
    /// Lock `update.max_allowed_version` (semver ceiling) when present. Freezes
    /// the fleet at/below a known-good version — a soft update kill-switch that,
    /// unlike `enabled = false`, still permits updates up to the cap (#4836).
    #[serde(default)]
    pub max_allowed_version: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagedFeaturePin {
    Disabled,
    AllowedWithUserConsent,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedFeaturePins {
    #[serde(default)]
    pub activity_events: Option<ManagedFeaturePin>,
    #[serde(default)]
    pub automation: Option<ManagedFeaturePin>,
    #[serde(default)]
    pub browser_verification: Option<ManagedFeaturePin>,
    #[serde(default)]
    pub record_to_template: Option<ManagedFeaturePin>,
    #[serde(default)]
    pub remote_observe_approve: Option<ManagedFeaturePin>,
    #[serde(default)]
    pub external_ocr_llm: Option<ManagedFeaturePin>,
    #[serde(default)]
    pub telemetry: Option<ManagedFeaturePin>,
    #[serde(default)]
    pub sync: Option<ManagedFeaturePin>,
}

impl ManagedFeaturePins {
    fn unsupported_runtime_pins(&self) -> Vec<&'static str> {
        let mut fields = Vec::new();
        if self.browser_verification.is_some() {
            fields.push("features.browser_verification");
        }
        if self.record_to_template.is_some() {
            fields.push("features.record_to_template");
        }
        if self.remote_observe_approve.is_some() {
            fields.push("features.remote_observe_approve");
        }
        fields
    }

    pub fn locked_fields(&self) -> Vec<&'static str> {
        let mut fields = Vec::new();
        if self.activity_events.is_some() {
            fields.push("features.activity_events");
        }
        if self.automation.is_some() {
            fields.push("features.automation");
        }
        if self.external_ocr_llm.is_some() {
            fields.push("features.external_ocr_llm");
        }
        if self.telemetry.is_some() {
            fields.push("features.telemetry");
        }
        if self.sync.is_some() {
            fields.push("features.sync");
        }
        fields
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedPermissionProfilePolicy {
    #[serde(default)]
    pub allowed_profiles: Vec<String>,
    #[serde(default)]
    pub denied_profiles: Vec<String>,
}

impl ManagedPermissionProfilePolicy {
    pub fn allows_profile(&self, profile_id: &str) -> bool {
        let normalized = normalize_policy_token(profile_id);
        if self
            .denied_profiles
            .iter()
            .any(|candidate| normalize_policy_token(candidate) == normalized)
        {
            return false;
        }
        self.allowed_profiles.is_empty()
            || self
                .allowed_profiles
                .iter()
                .any(|candidate| normalize_policy_token(candidate) == normalized)
    }

    fn locked_fields(&self) -> Vec<&'static str> {
        let mut fields = Vec::new();
        if !self.allowed_profiles.is_empty() {
            fields.push("permission_profiles.allowed_profiles");
        }
        if !self.denied_profiles.is_empty() {
            fields.push("permission_profiles.denied_profiles");
        }
        fields
    }

    fn strictest_allowed_builtin_profile(&self) -> SandboxProfile {
        [
            SandboxProfile::Strict,
            SandboxProfile::Standard,
            SandboxProfile::Permissive,
        ]
        .into_iter()
        .find(|profile| self.allows_profile(sandbox_profile_id(*profile)))
        .unwrap_or(SandboxProfile::Strict)
    }

    fn has_supported_builtin_profile(&self) -> bool {
        [
            SandboxProfile::Strict,
            SandboxProfile::Standard,
            SandboxProfile::Permissive,
        ]
        .into_iter()
        .any(|profile| self.allows_profile(sandbox_profile_id(profile)))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedProviderSurfacePolicy {
    #[serde(default)]
    pub enforce: bool,
    #[serde(default)]
    pub allowlist: Vec<String>,
    /// Independent of surface selection. Omission preserves existing behavior,
    /// an explicit empty array denies every HTTP provider, including loopback.
    #[serde(
        default,
        deserialize_with = "deserialize_ai_hosts",
        skip_serializing_if = "Option::is_none"
    )]
    pub allowed_hosts: Option<Vec<String>>,
}

// A plain Option<Vec<_>> would interpret an explicit null as unrestricted.
fn deserialize_ai_hosts<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Option<Vec<String>>, D::Error> {
    Vec::deserialize(input)
        .map(Some)
        .map_err(|_| serde::de::Error::custom("expected an array of AI host names"))
}

fn valid_ai_host(host: &str) -> bool {
    if let Some(inner) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        return inner.parse::<std::net::Ipv6Addr>().is_ok();
    }
    host.len() <= 253
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
}

impl ManagedProviderSurfacePolicy {
    pub fn allows_surface(&self, surface_id: Option<&str>) -> bool {
        if !self.is_enforced() {
            return true;
        }

        let Some(surface_id) = surface_id.and_then(canonical_provider_surface_id) else {
            return false;
        };

        self.allowlist.iter().any(|candidate| {
            canonical_provider_surface_id(candidate).is_some_and(|allowed| allowed == surface_id)
        })
    }

    fn is_enforced(&self) -> bool {
        self.enforce || !self.allowlist.is_empty()
    }

    fn locked_fields(&self) -> Vec<&'static str> {
        let mut fields = Vec::new();
        if self.is_enforced() {
            fields.push("provider_surfaces.allowlist");
        }
        if self.allowed_hosts.is_some() {
            fields.push("provider_surfaces.allowed_hosts");
        }
        fields
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedSandboxNetworkPolicy {
    #[serde(default)]
    pub require_sandbox_enabled: bool,
    #[serde(default)]
    pub minimum_profile: Option<SandboxProfile>,
    #[serde(default)]
    pub deny_network: bool,
    #[serde(default)]
    pub deny_local_targets: bool,
    #[serde(default)]
    pub deny_local_binding: bool,
}

impl ManagedSandboxNetworkPolicy {
    fn locked_fields(&self) -> Vec<&'static str> {
        let mut fields = Vec::new();
        if self.require_sandbox_enabled {
            fields.push("sandbox_network.require_sandbox_enabled");
        }
        if self.minimum_profile.is_some() {
            fields.push("sandbox_network.minimum_profile");
        }
        if self.deny_network {
            fields.push("sandbox_network.deny_network");
        }
        if self.deny_local_targets {
            fields.push("sandbox_network.deny_local_targets");
        }
        if self.deny_local_binding {
            fields.push("sandbox_network.deny_local_binding");
        }
        fields
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedAuditPolicy {
    #[serde(default)]
    pub min_retention_days: Option<u32>,
    #[serde(default)]
    pub export_required: bool,
}

impl ManagedAuditPolicy {
    fn locked_fields(&self) -> Vec<&'static str> {
        let mut fields = Vec::new();
        if self.min_retention_days.is_some() {
            fields.push("audit.min_retention_days");
        }
        if self.export_required {
            fields.push("audit.export_required");
        }
        fields
    }
}

/// Locked local activity-storage retention and disk-budget policy (#14101).
///
/// `retention_days` pins an exact retention horizon; `min_retention_days` and
/// `max_retention_days` bound the user's choice when an exact pin is not set.
/// `max_storage_mb` pins the on-disk frame budget (`100..=10_000`) so size
/// eviction cannot silently undercut or balloon the retention window.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedStorage {
    /// Lock `storage.retention_days` to this exact value (`>= 1`) when present.
    #[serde(default)]
    pub retention_days: Option<u32>,
    /// Enforce a minimum `storage.retention_days` floor (`>= 1`) without
    /// shortening a longer user value.
    #[serde(default)]
    pub min_retention_days: Option<u32>,
    /// Enforce a maximum `storage.retention_days` ceiling (`>= 1`) without
    /// extending a shorter user value.
    #[serde(default)]
    pub max_retention_days: Option<u32>,
    /// Lock `storage.max_storage_mb` (`100..=10_000`) when present.
    #[serde(default)]
    pub max_storage_mb: Option<u64>,
}

impl ManagedStorage {
    fn locked_fields(&self) -> Vec<&'static str> {
        let mut fields = Vec::new();
        if self.retention_days.is_some() {
            fields.push("storage.retention_days");
        }
        if self.min_retention_days.is_some() {
            fields.push("storage.min_retention_days");
        }
        if self.max_retention_days.is_some() {
            fields.push("storage.max_retention_days");
        }
        if self.max_storage_mb.is_some() {
            fields.push("storage.max_storage_mb");
        }
        fields
    }

    fn apply(&self, cfg: &mut AppConfig, clamped: &mut Vec<&'static str>) {
        if let Some(days) = self.retention_days {
            if cfg.storage.retention_days != days {
                cfg.storage.retention_days = days;
                clamped.push("storage.retention_days");
            }
        }
        if let Some(min_days) = self.min_retention_days {
            if cfg.storage.retention_days < min_days {
                cfg.storage.retention_days = min_days;
                clamped.push("storage.min_retention_days");
            }
        }
        if let Some(max_days) = self.max_retention_days {
            if cfg.storage.retention_days > max_days {
                cfg.storage.retention_days = max_days;
                clamped.push("storage.max_retention_days");
            }
        }
        if let Some(max_mb) = self.max_storage_mb {
            if cfg.storage.max_storage_mb != max_mb {
                cfg.storage.max_storage_mb = max_mb;
                clamped.push("storage.max_storage_mb");
            }
        }
    }

    fn validate(&self) -> Result<(), String> {
        let default = AppConfig::default_config().storage;
        for (name, value) in [
            ("storage.retention_days", self.retention_days),
            ("storage.min_retention_days", self.min_retention_days),
            ("storage.max_retention_days", self.max_retention_days),
        ] {
            if let Some(days) = value {
                StorageConfig {
                    retention_days: days,
                    ..default.clone()
                }
                .validate_bounds()
                .map_err(|err| err.replace("storage.retention_days", name))?;
            }
        }
        if let (Some(min_days), Some(max_days)) = (self.min_retention_days, self.max_retention_days)
        {
            if min_days > max_days {
                return Err(format!(
                    "storage.min_retention_days ({min_days}) must be <= storage.max_retention_days ({max_days})"
                ));
            }
        }
        if let Some(days) = self.retention_days {
            if self.min_retention_days.is_some_and(|min| days < min)
                || self.max_retention_days.is_some_and(|max| days > max)
            {
                return Err(
                    "storage.retention_days must lie within storage.min_retention_days..=storage.max_retention_days"
                        .into(),
                );
            }
        }
        if let Some(max_mb) = self.max_storage_mb {
            StorageConfig {
                max_storage_mb: max_mb,
                ..default
            }
            .validate_bounds()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedSignaturePolicy {
    #[serde(default)]
    pub require_signature: bool,
    #[serde(default)]
    pub bundle_signature: Option<String>,
    /// #9638: read nowhere — `validate()` only checks `bundle_signature`
    /// PRESENCE (no cryptographic verification exists yet, and no key lookup
    /// consults this id). Deprecated instead of removed because this crate is
    /// exported to the public repository.
    #[deprecated(note = "never consulted — signature verification is presence-only (#9638)")]
    #[serde(default)]
    pub key_id: Option<String>,
}

impl ManagedSignaturePolicy {
    fn validate(&self) -> Result<(), String> {
        if self.require_signature
            && self
                .bundle_signature
                .as_deref()
                .map(str::trim)
                .unwrap_or_default()
                .is_empty()
        {
            return Err("managed policy requires signature but bundle_signature is missing".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedEffectiveSetting {
    pub path: String,
    pub user_value: serde_json::Value,
    pub effective_value: serde_json::Value,
    pub managed_reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedEffectiveReport {
    pub entries: Vec<ManagedEffectiveSetting>,
}

/// Read-only managed policy overlay loaded from `managed.json`.
///
/// Each field carries an `Option`: `Some(v)` = locked to `v`, `None` = the user
/// remains free to set it. Unknown extra keys are tolerated (no
/// `deny_unknown_fields`) so a newer admin-authored file does not brick an older
/// client; forward incompatibility is handled by [`Self::SUPPORTED_SCHEMA_VERSION`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedConfig {
    /// Policy schema version — downgrade guard. A file authored for a *newer*
    /// schema than this client supports is rejected (fail-closed) rather than
    /// silently mis-parsed.
    #[serde(default = "default_managed_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub privacy: ManagedPrivacy,
    #[serde(default)]
    pub telemetry: ManagedTelemetry,
    #[serde(default)]
    pub vision: ManagedVision,
    #[serde(default)]
    pub audio: ManagedAudio,
    #[serde(default)]
    pub update: ManagedUpdate,
    #[serde(default)]
    pub features: ManagedFeaturePins,
    #[serde(default)]
    pub permission_profiles: ManagedPermissionProfilePolicy,
    #[serde(default)]
    pub provider_surfaces: ManagedProviderSurfacePolicy,
    #[serde(default)]
    pub sandbox_network: ManagedSandboxNetworkPolicy,
    #[serde(default)]
    pub audit: ManagedAuditPolicy,
    #[serde(default)]
    pub storage: ManagedStorage,
    #[serde(default)]
    pub signature: ManagedSignaturePolicy,
}

impl ManagedConfig {
    /// Highest `managed.json` schema version this client understands.
    pub const SUPPORTED_SCHEMA_VERSION: u32 = 3;

    /// Clamp every locked field of `cfg` to its managed value.
    ///
    /// Returns the dotted-path identities of the fields that were actually
    /// changed (pre-clamp value differed from the managed value). An empty
    /// result means the config already complied with policy.
    pub fn apply(&self, cfg: &mut AppConfig) -> Vec<&'static str> {
        let mut clamped = Vec::new();

        if let Some(v) = self.privacy.pii_filter_level {
            if cfg.privacy.pii_filter_level != v {
                cfg.privacy.pii_filter_level = v;
                clamped.push("privacy.pii_filter_level");
            }
        }
        if let Some(v) = self.privacy.min_pii_filter_level {
            if cfg.privacy.pii_filter_level < v {
                cfg.privacy.pii_filter_level = v;
                clamped.push("privacy.min_pii_filter_level");
            }
        }
        if let Some(v) = self.telemetry.enabled {
            if cfg.telemetry.enabled != v {
                cfg.telemetry.enabled = v;
                clamped.push("telemetry.enabled");
            }
        }
        if let Some(v) = self.telemetry.crash_reports {
            if cfg.telemetry.crash_reports != v {
                cfg.telemetry.crash_reports = v;
                clamped.push("telemetry.crash_reports");
            }
        }
        if let Some(v) = self.vision.capture_enabled {
            if cfg.vision.capture_enabled != v {
                cfg.vision.capture_enabled = v;
                clamped.push("vision.capture_enabled");
            }
        }
        if let Some(v) = self.audio.cloud_stt_policy {
            if cfg.audio.cloud_stt_policy != v {
                cfg.audio.cloud_stt_policy = v;
                clamped.push("audio.cloud_stt_policy");
            }
        }
        if let Some(v) = self.update.enabled {
            if cfg.update.enabled != v {
                cfg.update.enabled = v;
                clamped.push("update.enabled");
            }
        }
        if let Some(ref v) = self.update.min_allowed_version {
            if cfg.update.min_allowed_version.as_deref() != Some(v.as_str()) {
                cfg.update.min_allowed_version = Some(v.clone());
                clamped.push("update.min_allowed_version");
            }
        }
        if let Some(ref v) = self.update.max_allowed_version {
            if cfg.update.max_allowed_version.as_deref() != Some(v.as_str()) {
                cfg.update.max_allowed_version = Some(v.clone());
                clamped.push("update.max_allowed_version");
            }
        }
        self.apply_feature_pins(cfg, &mut clamped);
        self.apply_permission_profile_policy(cfg, &mut clamped);
        self.apply_provider_surface_policy(cfg, &mut clamped);
        self.apply_sandbox_network_policy(cfg, &mut clamped);
        self.apply_audit_policy(cfg, &mut clamped);
        self.storage.apply(cfg, &mut clamped);

        clamped
    }

    fn apply_feature_pins(&self, cfg: &mut AppConfig, clamped: &mut Vec<&'static str>) {
        if self.features.activity_events == Some(ManagedFeaturePin::Disabled)
            && cfg.monitor.activity_events_enabled
        {
            cfg.monitor.activity_events_enabled = false;
            clamped.push("features.activity_events");
        }

        if self.features.automation == Some(ManagedFeaturePin::Disabled) && cfg.automation.enabled {
            cfg.automation.enabled = false;
            clamped.push("features.automation");
        }

        if self.features.telemetry == Some(ManagedFeaturePin::Disabled) && cfg.telemetry.enabled {
            cfg.telemetry.enabled = false;
            clamped.push("features.telemetry");
        }

        if self.features.sync == Some(ManagedFeaturePin::Disabled) && cfg.sync.enabled {
            cfg.sync.enabled = false;
            clamped.push("features.sync");
        }

        if self.features.external_ocr_llm == Some(ManagedFeaturePin::Disabled) {
            let mut changed = false;
            if cfg.ai_provider.ocr_provider == OcrProviderType::Remote {
                cfg.ai_provider.ocr_provider = OcrProviderType::Local;
                cfg.ai_provider.ocr_api = None;
                changed = true;
            }
            if cfg.ai_provider.llm_provider == LlmProviderType::Remote {
                cfg.ai_provider.llm_provider = LlmProviderType::Local;
                cfg.ai_provider.llm_api = None;
                cfg.ai_provider.llm_api_fallback = None;
                changed = true;
            }
            if cfg.ai_provider.bypass_pii_filter_for_external_ocr {
                cfg.ai_provider.bypass_pii_filter_for_external_ocr = false;
                changed = true;
            }
            if changed {
                clamped.push("features.external_ocr_llm");
            }
        }
    }

    fn apply_provider_surface_policy(&self, cfg: &mut AppConfig, clamped: &mut Vec<&'static str>) {
        if !self.provider_surfaces.is_enforced() {
            return;
        }

        let mut changed = false;
        if cfg.ai_provider.ocr_provider == OcrProviderType::Remote
            && !self.provider_surfaces.allows_surface(
                cfg.ai_provider
                    .ocr_api
                    .as_ref()
                    .and_then(|api| api.surface_id.as_deref()),
            )
        {
            cfg.ai_provider.ocr_provider = OcrProviderType::Local;
            cfg.ai_provider.ocr_api = None;
            changed = true;
        }

        if cfg.ai_provider.llm_provider == LlmProviderType::Remote
            && !self.provider_surfaces.allows_surface(
                cfg.ai_provider
                    .llm_api
                    .as_ref()
                    .and_then(|api| api.surface_id.as_deref()),
            )
        {
            cfg.ai_provider.llm_provider = LlmProviderType::Local;
            cfg.ai_provider.llm_api = None;
            cfg.ai_provider.llm_api_fallback = None;
            changed = true;
        }

        if changed {
            clamped.push("provider_surfaces.allowlist");
        }
    }

    fn apply_permission_profile_policy(
        &self,
        cfg: &mut AppConfig,
        clamped: &mut Vec<&'static str>,
    ) {
        if self.permission_profiles.locked_fields().is_empty() {
            return;
        }

        let current_profile = sandbox_profile_id(cfg.automation.sandbox.profile);
        if self.permission_profiles.allows_profile(current_profile) {
            return;
        }

        cfg.automation.sandbox.profile =
            self.permission_profiles.strictest_allowed_builtin_profile();
        for field in self.permission_profiles.locked_fields() {
            clamped.push(field);
        }
    }

    fn apply_sandbox_network_policy(&self, cfg: &mut AppConfig, clamped: &mut Vec<&'static str>) {
        if self.sandbox_network.require_sandbox_enabled && !cfg.automation.sandbox.enabled {
            cfg.automation.sandbox.enabled = true;
            clamped.push("sandbox_network.require_sandbox_enabled");
        }

        if let Some(minimum) = self.sandbox_network.minimum_profile {
            if sandbox_profile_rank(cfg.automation.sandbox.profile) < sandbox_profile_rank(minimum)
            {
                cfg.automation.sandbox.profile = minimum;
                clamped.push("sandbox_network.minimum_profile");
            }
        }

        let network_denial_fields = [
            (
                self.sandbox_network.deny_network,
                "sandbox_network.deny_network",
            ),
            (
                self.sandbox_network.deny_local_targets,
                "sandbox_network.deny_local_targets",
            ),
            (
                self.sandbox_network.deny_local_binding,
                "sandbox_network.deny_local_binding",
            ),
        ];
        if cfg.automation.sandbox.allow_network
            && network_denial_fields
                .iter()
                .any(|(enabled, _field)| *enabled)
        {
            cfg.automation.sandbox.allow_network = false;
            for (enabled, field) in network_denial_fields {
                if enabled {
                    clamped.push(field);
                }
            }
        }
    }

    fn apply_audit_policy(&self, cfg: &mut AppConfig, clamped: &mut Vec<&'static str>) {
        if let Some(min_retention_days) = self.audit.min_retention_days {
            if cfg.ai_session.audit_retention_days < min_retention_days {
                cfg.ai_session.audit_retention_days = min_retention_days;
                clamped.push("audit.min_retention_days");
            }
        }
    }

    /// Dotted-path identities where `candidate` violates a locked managed value.
    ///
    /// Read-only: used by interactive write paths (settings API, Tauri IPC) to
    /// reject a user override with a clear "managed by your administrator"
    /// message *before* the silent clamp at the write chokepoint.
    pub fn violations(&self, candidate: &AppConfig) -> Vec<&'static str> {
        // Reuse the single source of truth: probe a clone and report what would
        // be clamped. Avoids divergence between detection and enforcement.
        let mut probe = candidate.clone();
        self.apply(&mut probe)
    }

    /// Dotted-path identities of every field this policy locks (regardless of
    /// whether the current config complies). Foundation for ADMX docs / UI
    /// greying (#4837).
    pub fn locked_fields(&self) -> Vec<&'static str> {
        let mut fields = Vec::new();
        if self.privacy.pii_filter_level.is_some() {
            fields.push("privacy.pii_filter_level");
        }
        if self.privacy.min_pii_filter_level.is_some() {
            fields.push("privacy.min_pii_filter_level");
        }
        if self.telemetry.enabled.is_some() {
            fields.push("telemetry.enabled");
        }
        if self.telemetry.crash_reports.is_some() {
            fields.push("telemetry.crash_reports");
        }
        if self.vision.capture_enabled.is_some() {
            fields.push("vision.capture_enabled");
        }
        if self.audio.cloud_stt_policy.is_some() {
            fields.push("audio.cloud_stt_policy");
        }
        if self.update.enabled.is_some() {
            fields.push("update.enabled");
        }
        if self.update.min_allowed_version.is_some() {
            fields.push("update.min_allowed_version");
        }
        if self.update.max_allowed_version.is_some() {
            fields.push("update.max_allowed_version");
        }
        fields.extend(self.features.locked_fields());
        fields.extend(self.permission_profiles.locked_fields());
        fields.extend(self.provider_surfaces.locked_fields());
        fields.extend(self.sandbox_network.locked_fields());
        fields.extend(self.audit.locked_fields());
        fields.extend(self.storage.locked_fields());
        fields
    }

    pub fn validate_bundle(&self) -> Result<(), String> {
        self.signature.validate()?;
        self.storage.validate()?;
        let unsupported_feature_pins = self.features.unsupported_runtime_pins();
        if !unsupported_feature_pins.is_empty() {
            return Err(format!(
                "{} are not enforceable by this runtime; remove these reserved pins or upgrade to a client that wires their gates",
                unsupported_feature_pins.join(", ")
            ));
        }
        if !self.permission_profiles.locked_fields().is_empty()
            && !self.permission_profiles.has_supported_builtin_profile()
        {
            return Err(
                "permission_profiles leave no supported built-in sandbox profile available"
                    .to_string(),
            );
        }
        if let Some(hosts) = &self.provider_surfaces.allowed_hosts {
            if self.schema_version < 3 || !hosts.iter().all(|host| valid_ai_host(host)) {
                return Err(
                    "provider_surfaces.allowed_hosts requires schema 3 and exact host names".into(),
                );
            }
        }
        for surface_id in &self.provider_surfaces.allowlist {
            if canonical_provider_surface_id(surface_id).is_none() {
                return Err(format!(
                    "provider_surfaces.allowlist contains unknown surface `{surface_id}`"
                ));
            }
        }
        Ok(())
    }

    pub fn effective_report(&self, candidate: &AppConfig) -> ManagedEffectiveReport {
        let mut effective = candidate.clone();
        self.apply(&mut effective);

        let mut entries = Vec::new();
        self.push_feature_effective_entry(
            &mut entries,
            "activity_events",
            self.features.activity_events,
            candidate.monitor.activity_events_enabled,
            effective.monitor.activity_events_enabled,
        );
        self.push_feature_effective_entry(
            &mut entries,
            "automation",
            self.features.automation,
            candidate.automation.enabled,
            effective.automation.enabled,
        );
        self.push_feature_effective_entry(
            &mut entries,
            "telemetry",
            self.features.telemetry,
            candidate.telemetry.enabled,
            effective.telemetry.enabled,
        );
        self.push_feature_effective_entry(
            &mut entries,
            "sync",
            self.features.sync,
            candidate.sync.enabled,
            effective.sync.enabled,
        );
        self.push_feature_effective_entry(
            &mut entries,
            "external_ocr_llm",
            self.features.external_ocr_llm,
            candidate.ai_provider.ocr_provider == OcrProviderType::Remote
                || candidate.ai_provider.llm_provider == LlmProviderType::Remote,
            effective.ai_provider.ocr_provider == OcrProviderType::Remote
                || effective.ai_provider.llm_provider == LlmProviderType::Remote,
        );

        ManagedEffectiveReport { entries }
    }

    fn push_feature_effective_entry(
        &self,
        entries: &mut Vec<ManagedEffectiveSetting>,
        feature: &'static str,
        pin: Option<ManagedFeaturePin>,
        user_value: bool,
        effective_value: bool,
    ) {
        let Some(pin) = pin else {
            return;
        };

        entries.push(ManagedEffectiveSetting {
            path: format!("features.{feature}"),
            user_value: serde_json::json!(user_value),
            effective_value: serde_json::json!(effective_value),
            managed_reason: Some(feature_pin_reason(feature, pin).to_string()),
        });
    }
}

/// Load the managed policy from `path`.
///
/// - Path ABSENT ⇒ `Ok(None)` (no policy = normal operation). The `try_exists()`
///   check runs *before* any canonicalize/read so an absent file never errors
///   on dev/CI machines.
/// - Path present but unreadable / malformed JSON / bad enum token / a
///   `schema_version` newer than [`ManagedConfig::SUPPORTED_SCHEMA_VERSION`]
///   ⇒ `Err` (**fail-closed**): the caller must refuse to start unmanaged.
pub fn load_managed_config(path: &Path) -> Result<Option<ManagedConfig>, CoreError> {
    if !path.try_exists().map_err(|_| CoreError::Config {
        code: crate::error_codes::ConfigCode::Invalid,
        message: "Cannot determine whether managed policy exists (fail-closed)".into(),
    })? {
        return Ok(None);
    }

    let content = fs::read_to_string(path).map_err(|e| CoreError::Config {
        code: crate::error_codes::ConfigCode::Invalid,
        message: format!(
            "Managed config present but unreadable (fail-closed): {}: {}",
            path.display(),
            e
        ),
    })?;

    let managed: ManagedConfig = serde_json::from_str(&content).map_err(|e| CoreError::Config {
        code: crate::error_codes::ConfigCode::Invalid,
        message: format!(
            "Managed config present but malformed (fail-closed): {}: {}",
            path.display(),
            e
        ),
    })?;

    if managed.schema_version > ManagedConfig::SUPPORTED_SCHEMA_VERSION {
        return Err(CoreError::Config {
            code: crate::error_codes::ConfigCode::Invalid,
            message: format!(
                "Managed config schema_version {} exceeds supported {} (fail-closed; upgrade the client): {}",
                managed.schema_version,
                ManagedConfig::SUPPORTED_SCHEMA_VERSION,
                path.display()
            ),
        });
    }

    managed
        .validate_bundle()
        .map_err(|message| CoreError::Config {
            code: crate::error_codes::ConfigCode::Invalid,
            message: format!("Managed config failed validation (fail-closed): {message}"),
        })?;

    Ok(Some(managed))
}

#[cfg(test)]
#[path = "managed/tests.rs"]
mod tests;
