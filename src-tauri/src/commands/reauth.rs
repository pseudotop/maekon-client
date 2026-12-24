//! #8044: capture-history re-authentication Tauri IPC commands.
//!
//! When entering the captured screenshot timeline/replay views, the
//! frontend calls these commands to perform an OS biometric (Touch ID) or
//! app PIN re-auth. On success, the shared gate is opened
//! (`record_success`), and the web middleware (`require_capture_reauth`)
//! then serves capture history.
//!
//! **Fail-closed**: on failed/cancelled/unsupported authentication, the
//! gate does not open. On platforms without biometric support (Windows/
//! Linux) or missing hardware, this converges to the PIN fallback.
//!
//! **Step-up for weakening changes (#14318)**: while the gate is enabled and
//! an authenticator exists (an enrolled PIN or OS biometrics), enrolling,
//! replacing or removing the PIN, disabling the gate, or lengthening its idle
//! timeout needs a successful re-authentication within [`STEP_UP_WINDOW`].
//! Without one the command fails with `auth.reauth_required` and changes
//! nothing; the settings UI then asks the user to re-authenticate and retries
//! once. With no authenticator there is nothing to verify against, so the
//! first PIN enrollment stays open (trust on first use). Enabling the gate or
//! shortening the idle timeout only adds protection and is never gated.
//!
//! **Wrong-PIN limit**: PIN attempts go through
//! [`PinAttemptLimiter`](crate::reauth::pin_attempts::PinAttemptLimiter), which
//! answers `LockedOut` after too many wrong PINs in a row. A successful
//! biometric re-authentication or a PIN change clears the count.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use maekon_core::config::ReauthConfig;
use maekon_core::config_manager::ConfigManager;
use maekon_core::reauth::{
    CaptureReauthGate, ReauthCapabilities, ReauthGateStatus, ReauthMethod, ReauthOutcome,
    ReauthVerifierPort,
};
use maekon_storage::sqlite::SqliteStorage;
use serde::{Deserialize, Serialize};

use crate::ipc_error::IpcError;
use crate::reauth::pin::{hash_pin, REAUTH_PIN_HASH_KEY};
use crate::reauth::pin_attempts::PinAttemptLimiter;
use crate::reauth::ReauthRuntimeState;
use crate::runtime_state::{AppState, ConfigRuntimeState};

/// Default reason shown in the OS biometric prompt (when the frontend does
/// not pass a localized string).
const DEFAULT_REAUTH_REASON: &str = "Confirm it's you to view your capture history";

/// How long a successful re-authentication authorizes a change that weakens
/// the gate. A short step-up window, independent of the viewing idle timeout.
const STEP_UP_WINDOW: Duration = Duration::from_secs(60);

/// Re-authentication status snapshot (used by the frontend to decide which
/// re-auth UI to show).
#[derive(Debug, Clone, Serialize)]
pub struct ReauthStatusResponse {
    /// Whether the re-auth gate is enabled (config value).
    pub enabled: bool,
    /// Idle expiry in seconds.
    pub idle_timeout_secs: u64,
    /// Whether a currently-valid re-auth session exists (i.e. whether
    /// viewing is allowed right now).
    pub authenticated: bool,
    /// Seconds until the current re-auth session expires (rounded up);
    /// `None` when the gate is disabled or locked.
    pub expires_in_secs: Option<u64>,
    /// Whether OS biometrics are currently available.
    pub biometric_available: bool,
    /// Biometric method name ("Touch ID" etc). `None` when unavailable.
    pub biometric_kind: Option<String>,
    /// Whether an app PIN fallback is enrolled.
    pub pin_enrolled: bool,
}

/// A re-authentication attempt request.
#[derive(Debug, Clone, Deserialize)]
pub struct AuthenticateRequest {
    /// Which method to attempt (biometric or PIN).
    pub method: ReauthMethod,
    /// The entered PIN, when using the PIN method.
    #[serde(default)]
    pub pin: Option<String>,
    /// Optional localized reason to show in the OS biometric prompt.
    #[serde(default)]
    pub reason: Option<String>,
}

/// Whether a stored PIN verifier (PHC) exists — i.e. whether a PIN is enrolled.
fn pin_enrolled(storage: &SqliteStorage) -> bool {
    storage
        .get_meta(REAUTH_PIN_HASH_KEY)
        .is_some_and(|value| !value.trim().is_empty())
}

/// Whether the user has any way to re-authenticate: an enrolled PIN or OS
/// biometrics.
fn authenticator_available(storage: &SqliteStorage, biometric_available: bool) -> bool {
    pin_enrolled(storage) || biometric_available
}

/// Fails with `auth.reauth_required` (the code the web gate returns for
/// capture history) unless a re-authentication succeeded within `window`.
/// With no authenticator there is nothing to step up with, so the change is
/// allowed (trust on first use).
fn require_recent_reauth(
    gate: &CaptureReauthGate,
    authenticator_available: bool,
    window: Duration,
) -> Result<(), IpcError> {
    if !authenticator_available || gate.authenticated_within(window) {
        return Ok(());
    }
    Err(IpcError::new(
        "auth.reauth_required",
        "re-authenticate before weakening capture-history protection",
    ))
}

/// Authorizes enrolling, replacing or removing the PIN. A disabled gate
/// protects nothing, so only an enabled gate needs the step-up.
fn authorize_pin_change(
    storage: &SqliteStorage,
    gate: &CaptureReauthGate,
    biometric_available: bool,
) -> Result<(), IpcError> {
    if !gate.status().enabled {
        return Ok(());
    }
    require_recent_reauth(
        gate,
        authenticator_available(storage, biometric_available),
        STEP_UP_WINDOW,
    )
}

/// Whether moving the live gate to `requested` weakens it: disabling an
/// enabled gate, or lengthening its (clamped) idle timeout.
fn weakens_gate(current: &ReauthGateStatus, requested: &ReauthConfig) -> bool {
    current.enabled
        && (!requested.enabled
            || requested.effective_idle_timeout() > Duration::from_secs(current.idle_timeout_secs))
}

/// Enrolls or replaces the PIN after the step-up check (Argon2 hashing —
/// the caller runs this in `spawn_blocking`).
fn store_pin(
    storage: &SqliteStorage,
    gate: &CaptureReauthGate,
    pin_attempts: &PinAttemptLimiter,
    biometric_available: bool,
    pin: &str,
) -> Result<(), IpcError> {
    authorize_pin_change(storage, gate, biometric_available)?;
    let phc = hash_pin(pin)?;
    storage
        .set_meta_checked(REAUTH_PIN_HASH_KEY, &phc)
        .map_err(IpcError::from)?;
    // Wrong guesses at the old PIN say nothing about the new one.
    pin_attempts.reset(storage)
}

/// Removes the PIN after the step-up check.
fn remove_pin(
    storage: &SqliteStorage,
    gate: &CaptureReauthGate,
    pin_attempts: &PinAttemptLimiter,
    biometric_available: bool,
) -> Result<(), IpcError> {
    authorize_pin_change(storage, gate, biometric_available)?;
    storage
        .delete_meta_checked(REAUTH_PIN_HASH_KEY)
        .map_err(IpcError::from)?;
    pin_attempts.reset(storage)
}

/// Persists `requested` and applies it to the live gate, after the step-up
/// check when it weakens the gate (blocking config file write — the caller
/// runs this in `spawn_blocking`).
fn apply_reauth_config(
    config_manager: &ConfigManager,
    storage: &SqliteStorage,
    gate: &CaptureReauthGate,
    biometric_available: bool,
    requested: &ReauthConfig,
) -> Result<(), IpcError> {
    if weakens_gate(&gate.status(), requested) {
        require_recent_reauth(
            gate,
            authenticator_available(storage, biometric_available),
            STEP_UP_WINDOW,
        )?;
    }
    // update_with only changes reauth, preserving privacy's other fields (a
    // direct field edit, not a full overwrite).
    let new_config = config_manager.update_with(|config| {
        config.privacy.reauth.enabled = requested.enabled;
        config.privacy.reauth.idle_timeout_secs = requested.idle_timeout_secs;
        Ok(())
    })?;
    // Apply to the live gate immediately (using the clamped idle timeout).
    let applied = new_config.privacy.reauth;
    gate.update_config(applied.enabled, applied.effective_idle_timeout());
    Ok(())
}

/// Returns the current re-auth status + platform capabilities + PIN
/// enrollment state.
#[tauri::command]
pub async fn get_capture_reauth_status(
    reauth: tauri::State<'_, ReauthRuntimeState>,
    state: tauri::State<'_, AppState>,
) -> Result<ReauthStatusResponse, IpcError> {
    let status = reauth.gate.status();
    let ReauthCapabilities {
        biometric_available,
        biometric_kind,
    } = reauth.verifier.capabilities();
    Ok(ReauthStatusResponse {
        enabled: status.enabled,
        idle_timeout_secs: status.idle_timeout_secs,
        authenticated: status.authenticated,
        expires_in_secs: status.expires_in_secs,
        biometric_available,
        biometric_kind,
        pin_enrolled: pin_enrolled(&state.storage),
    })
}

/// Performs re-authentication to view capture history.
///
/// - `Biometric`: shows the OS biometric prompt. Opens the gate on success.
///   Returns `Unsupported` on unsupported platforms/missing hardware (the
///   frontend then falls back to PIN).
/// - `Pin`: compares against the stored Argon2id verifier through the
///   wrong-PIN limit. Opens the gate on success. Returns `Unsupported` if no
///   PIN is enrolled, `Failed` on a mismatch (fail-closed), or `LockedOut`
///   after too many wrong PINs in a row.
///
/// Only an `Authenticated` outcome opens the gate via `gate.record_success()`.
// `authenticate` is mutation-tested directly; this Tauri IPC shim only
// unwraps `tauri::State` handles from a live app runtime.
#[mutants::skip]
#[tauri::command]
pub async fn authenticate_capture_history(
    reauth: tauri::State<'_, ReauthRuntimeState>,
    state: tauri::State<'_, AppState>,
    request: AuthenticateRequest,
) -> Result<ReauthOutcome, IpcError> {
    // Clone the Arcs up front so we don't hold the State borrow across an await.
    authenticate(
        reauth.gate.clone(),
        reauth.verifier.clone(),
        reauth.pin_attempts.clone(),
        state.storage.clone(),
        request,
    )
    .await
}

/// One re-authentication attempt; opens `gate` only on `Authenticated`.
async fn authenticate(
    gate: Arc<CaptureReauthGate>,
    verifier: Arc<dyn ReauthVerifierPort>,
    pin_attempts: Arc<PinAttemptLimiter>,
    storage: Arc<SqliteStorage>,
    request: AuthenticateRequest,
) -> Result<ReauthOutcome, IpcError> {
    let outcome = match request.method {
        ReauthMethod::Biometric => {
            let reason = request
                .reason
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map_or_else(|| DEFAULT_REAUTH_REASON.to_string(), ToString::to_string);
            let outcome = verifier.verify_biometric(&reason).await;
            if outcome.is_authenticated() {
                // Whoever passes the OS check may also start over with the PIN.
                run_blocking("PIN attempt reset", move || pin_attempts.reset(&storage)).await?;
            }
            outcome
        }
        ReauthMethod::Pin => {
            let Some(pin) = request.pin else {
                return Err(IpcError::new(
                    "validation.invalid_arguments",
                    "PIN is required for PIN re-authentication",
                ));
            };
            // Argon2 verification is CPU-intensive → spawn_blocking.
            run_blocking("PIN verification", move || {
                pin_attempts.verify(&storage, &pin, SystemTime::now())
            })
            .await?
        }
    };

    if outcome.is_authenticated() {
        gate.record_success();
    }
    Ok(outcome)
}

/// Runs blocking storage/Argon2 work off the async runtime.
async fn run_blocking<T: Send + 'static>(
    what: &'static str,
    work: impl FnOnce() -> Result<T, IpcError> + Send + 'static,
) -> Result<T, IpcError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|join_err| {
            IpcError::new(
                "internal.generic",
                format!("{what} task join failed: {join_err}"),
            )
        })?
}

/// Enrolls/updates the app PIN fallback (stored as an Argon2id hash).
///
/// While the gate is enabled and an authenticator exists, this needs a
/// recent re-authentication (see the module docs).
// `store_pin` is mutation-tested directly; this Tauri IPC shim only unwraps
// `tauri::State` handles from a live app runtime.
#[mutants::skip]
#[tauri::command]
pub async fn register_capture_reauth_pin(
    reauth: tauri::State<'_, ReauthRuntimeState>,
    state: tauri::State<'_, AppState>,
    pin: String,
) -> Result<(), IpcError> {
    let storage = state.storage.clone();
    let gate = reauth.gate.clone();
    let pin_attempts = reauth.pin_attempts.clone();
    let biometric_available = reauth.verifier.capabilities().biometric_available;
    // Argon2 hashing is CPU-intensive → spawn_blocking.
    run_blocking("PIN registration", move || {
        store_pin(&storage, &gate, &pin_attempts, biometric_available, &pin)
    })
    .await
}

/// Removes the enrolled app PIN fallback.
///
/// While the gate is enabled and an authenticator exists, this needs a
/// recent re-authentication (see the module docs).
// `remove_pin` is mutation-tested directly; this Tauri IPC shim only unwraps
// `tauri::State` handles from a live app runtime.
#[mutants::skip]
#[tauri::command]
pub async fn clear_capture_reauth_pin(
    reauth: tauri::State<'_, ReauthRuntimeState>,
    state: tauri::State<'_, AppState>,
) -> Result<(), IpcError> {
    let storage = state.storage.clone();
    let gate = reauth.gate.clone();
    let pin_attempts = reauth.pin_attempts.clone();
    let biometric_available = reauth.verifier.capabilities().biometric_available;
    run_blocking("PIN clear", move || {
        remove_pin(&storage, &gate, &pin_attempts, biometric_available)
    })
    .await
}

/// Immediately locks the re-auth session (the viewer's "Lock now"). Hiding
/// the app does not call this; the session runs out after the idle timeout.
///
/// Forces re-authentication the next time capture history is viewed.
#[tauri::command]
pub async fn lock_capture_reauth(
    reauth: tauri::State<'_, ReauthRuntimeState>,
) -> Result<(), IpcError> {
    reauth.gate.lock();
    Ok(())
}

/// Updates the re-auth configuration (enabled / idle expiry) — persists to
/// config AND **applies to the live gate immediately**.
///
/// Saves the setting to `config.privacy.reauth`, then updates the running
/// shared gate via `update_config`. On enable, the gate starts locked (it is
/// fail-closed until `record_success`), so a gate just turned on is never
/// left open by a stale authentication. The toggle takes effect immediately
/// without waiting for a restart. Disabling an enabled gate or lengthening
/// its idle timeout needs a recent re-authentication (see the module docs).
// `apply_reauth_config` is mutation-tested directly; this Tauri IPC shim only
// unwraps `tauri::State` handles from a live app runtime.
#[mutants::skip]
#[tauri::command]
pub async fn set_capture_reauth_config(
    config_state: tauri::State<'_, ConfigRuntimeState>,
    reauth: tauri::State<'_, ReauthRuntimeState>,
    state: tauri::State<'_, AppState>,
    enabled: bool,
    idle_timeout_secs: u64,
) -> Result<(), IpcError> {
    let config_manager = config_state.config_manager().clone();
    let storage = state.storage.clone();
    let gate = reauth.gate.clone();
    let biometric_available = reauth.verifier.capabilities().biometric_available;
    let requested = ReauthConfig {
        enabled,
        idle_timeout_secs,
    };
    // Blocking config file write → spawn_blocking.
    tokio::task::spawn_blocking(move || {
        apply_reauth_config(
            &config_manager,
            &storage,
            &gate,
            biometric_available,
            &requested,
        )
    })
    .await
    .map_err(|join_err| {
        IpcError::new(
            "internal.generic",
            format!("reauth config task join failed: {join_err}"),
        )
    })?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reauth::pin::verify_pin;

    fn storage() -> SqliteStorage {
        SqliteStorage::open_in_memory(30).expect("in-memory storage")
    }

    fn enroll(storage: &SqliteStorage, pin: &str) {
        let phc = hash_pin(pin).expect("hash");
        storage
            .set_meta_checked(REAUTH_PIN_HASH_KEY, &phc)
            .expect("store PIN");
    }

    fn stored_pin_matches(storage: &SqliteStorage, pin: &str) -> bool {
        storage
            .get_meta(REAUTH_PIN_HASH_KEY)
            .is_some_and(|phc| verify_pin(pin, &phc))
    }

    fn enabled_gate() -> CaptureReauthGate {
        CaptureReauthGate::new(true, Duration::from_secs(300))
    }

    fn requested(enabled: bool, idle_timeout_secs: u64) -> ReauthConfig {
        ReauthConfig {
            enabled,
            idle_timeout_secs,
        }
    }

    fn config_manager(dir: &tempfile::TempDir) -> ConfigManager {
        ConfigManager::with_paths(dir.path().join("config.json"), None).expect("config manager")
    }

    fn assert_reauth_required(result: Result<(), IpcError>) {
        let err = result.unwrap_err();
        assert_eq!(err.code, "auth.reauth_required", "got: {err:?}");
    }

    #[test]
    fn replacing_pin_without_recent_reauth_keeps_the_old_pin() {
        let storage = storage();
        enroll(&storage, "2468");
        let gate = enabled_gate();

        assert_reauth_required(store_pin(
            &storage,
            &gate,
            &PinAttemptLimiter::default(),
            false,
            "1357",
        ));
        assert!(stored_pin_matches(&storage, "2468"));
        assert!(!stored_pin_matches(&storage, "1357"));
    }

    #[test]
    fn removing_pin_without_recent_reauth_keeps_it_enrolled() {
        let storage = storage();
        enroll(&storage, "2468");
        let gate = enabled_gate();

        assert_reauth_required(remove_pin(
            &storage,
            &gate,
            &PinAttemptLimiter::default(),
            false,
        ));
        assert!(pin_enrolled(&storage));
    }

    #[test]
    fn pin_change_after_recent_reauth_is_applied() {
        let storage = storage();
        enroll(&storage, "2468");
        let gate = enabled_gate();
        gate.record_success();

        store_pin(
            &storage,
            &gate,
            &PinAttemptLimiter::default(),
            false,
            "1357",
        )
        .expect("replace after re-auth");
        assert!(stored_pin_matches(&storage, "1357"));
        remove_pin(&storage, &gate, &PinAttemptLimiter::default(), false)
            .expect("remove after re-auth");
        assert!(!pin_enrolled(&storage));
    }

    #[test]
    fn lock_revokes_the_step_up() {
        let storage = storage();
        enroll(&storage, "2468");
        let gate = enabled_gate();
        gate.record_success();
        gate.lock();

        assert_reauth_required(remove_pin(
            &storage,
            &gate,
            &PinAttemptLimiter::default(),
            false,
        ));
        assert!(pin_enrolled(&storage));
    }

    #[test]
    fn stale_reauth_does_not_authorize() {
        let gate = enabled_gate();
        gate.record_success();
        // Time always passes after the record, so a zero window is stale.
        assert_reauth_required(require_recent_reauth(&gate, true, Duration::ZERO));
        require_recent_reauth(&gate, true, STEP_UP_WINDOW).expect("fresh re-auth");
    }

    #[test]
    fn first_pin_with_biometrics_needs_a_biometric_reauth() {
        // Enrolling a first PIN adds a way in, so it needs the authenticator
        // that already exists.
        let storage = storage();
        let gate = enabled_gate();

        assert_reauth_required(store_pin(
            &storage,
            &gate,
            &PinAttemptLimiter::default(),
            true,
            "2468",
        ));
        assert!(!pin_enrolled(&storage));
    }

    #[test]
    fn first_pin_without_any_authenticator_is_trust_on_first_use() {
        let storage = storage();
        let gate = enabled_gate();

        store_pin(
            &storage,
            &gate,
            &PinAttemptLimiter::default(),
            false,
            "2468",
        )
        .expect("first PIN with no authenticator");
        assert!(stored_pin_matches(&storage, "2468"));
    }

    #[test]
    fn pin_changes_on_a_disabled_gate_need_no_reauth() {
        let storage = storage();
        enroll(&storage, "2468");
        let gate = CaptureReauthGate::new(false, Duration::from_secs(300));

        store_pin(&storage, &gate, &PinAttemptLimiter::default(), true, "1357")
            .expect("replace on a disabled gate");
        assert!(stored_pin_matches(&storage, "1357"));
    }

    #[test]
    fn weakens_gate_flags_only_disabling_or_a_longer_idle_timeout() {
        let enabled = enabled_gate().status();
        assert!(weakens_gate(&enabled, &requested(false, 300)));
        assert!(weakens_gate(&enabled, &requested(true, 301)));
        assert!(!weakens_gate(&enabled, &requested(true, 300)));
        assert!(!weakens_gate(&enabled, &requested(true, 60)));
        // Requests are compared after clamping: 9999s is the 3600s maximum.
        let at_max = CaptureReauthGate::new(true, Duration::from_secs(3600)).status();
        assert!(!weakens_gate(&at_max, &requested(true, 9999)));

        let disabled = CaptureReauthGate::new(false, Duration::from_secs(300)).status();
        assert!(!weakens_gate(&disabled, &requested(false, 3600)));
        assert!(!weakens_gate(&disabled, &requested(true, 3600)));
    }

    #[test]
    fn disabling_without_recent_reauth_changes_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config_manager = config_manager(&dir);
        let storage = storage();
        enroll(&storage, "2468");
        let gate = enabled_gate();

        assert_reauth_required(apply_reauth_config(
            &config_manager,
            &storage,
            &gate,
            false,
            &requested(false, 300),
        ));
        assert!(config_manager.get().privacy.reauth.enabled);
        assert!(gate.status().enabled);
        assert!(!gate.is_satisfied());
    }

    #[test]
    fn longer_idle_timeout_needs_biometric_reauth_too() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config_manager = config_manager(&dir);
        let gate = enabled_gate();

        assert_reauth_required(apply_reauth_config(
            &config_manager,
            &storage(),
            &gate,
            true,
            &requested(true, 600),
        ));
        assert_eq!(config_manager.get().privacy.reauth.idle_timeout_secs, 300);
        assert_eq!(gate.status().idle_timeout_secs, 300);
    }

    #[test]
    fn disabling_after_recent_reauth_is_applied() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config_manager = config_manager(&dir);
        let storage = storage();
        enroll(&storage, "2468");
        let gate = enabled_gate();
        gate.record_success();

        apply_reauth_config(
            &config_manager,
            &storage,
            &gate,
            false,
            &requested(false, 300),
        )
        .expect("disable after re-auth");
        assert!(!config_manager.get().privacy.reauth.enabled);
        assert!(!gate.status().enabled);
    }

    #[test]
    fn tightening_needs_no_reauth() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config_manager = config_manager(&dir);
        let storage = storage();
        enroll(&storage, "2468");
        let gate = enabled_gate();

        apply_reauth_config(&config_manager, &storage, &gate, true, &requested(true, 60))
            .expect("shorter idle timeout");
        assert_eq!(config_manager.get().privacy.reauth.idle_timeout_secs, 60);
        assert_eq!(gate.status().idle_timeout_secs, 60);
    }

    #[test]
    fn disabling_without_any_authenticator_is_allowed() {
        // No PIN and no biometrics: nothing could have opened the gate either.
        let dir = tempfile::tempdir().expect("tempdir");
        let config_manager = config_manager(&dir);
        let gate = enabled_gate();

        apply_reauth_config(
            &config_manager,
            &storage(),
            &gate,
            false,
            &requested(false, 300),
        )
        .expect("disable with no authenticator");
        assert!(!config_manager.get().privacy.reauth.enabled);
        assert!(gate.is_satisfied());
    }

    #[test]
    fn settings_patch_cannot_write_the_reauth_config() {
        // The generic `update_setting` patch must not reach `privacy.reauth`;
        // only `set_capture_reauth_config` above may change it.
        let reject = crate::commands::settings::reject_forbidden_allowed_subpaths;
        let err = reject(&serde_json::json!({ "privacy": { "reauth": { "enabled": false } } }))
            .unwrap_err();
        assert!(err.contains("privacy.reauth"), "got: {err}");
        assert_eq!(
            reject(&serde_json::json!({ "privacy": { "pii_filter_level": "strict" } })),
            Ok(()),
            "other privacy fields stay editable"
        );
    }

    #[test]
    fn authenticate_request_deserializes_method_and_pin() {
        let json = r#"{"method":"pin","pin":"1234"}"#;
        let request: AuthenticateRequest = serde_json::from_str(json).expect("deserialise");
        assert_eq!(request.method, ReauthMethod::Pin);
        assert_eq!(request.pin.as_deref(), Some("1234"));
        assert!(request.reason.is_none());
    }

    #[test]
    fn authenticate_request_biometric_without_pin() {
        // Non-ASCII reason string round-trips through JSON unchanged
        // (localized prompt reasons are arbitrary UTF-8).
        let json = r#"{"method":"biometric","reason":"열람 확인"}"#;
        let request: AuthenticateRequest = serde_json::from_str(json).expect("deserialise");
        assert_eq!(request.method, ReauthMethod::Biometric);
        assert!(request.pin.is_none());
        assert_eq!(request.reason.as_deref(), Some("열람 확인"));
    }

    #[test]
    fn status_response_serializes_expected_fields() {
        let response = ReauthStatusResponse {
            enabled: true,
            idle_timeout_secs: 300,
            authenticated: false,
            expires_in_secs: Some(120),
            biometric_available: true,
            biometric_kind: Some("Touch ID".to_string()),
            pin_enrolled: false,
        };
        let value = serde_json::to_value(&response).expect("serialise");
        assert_eq!(value["enabled"], serde_json::json!(true));
        assert_eq!(value["idle_timeout_secs"], serde_json::json!(300));
        assert_eq!(value["authenticated"], serde_json::json!(false));
        assert_eq!(value["expires_in_secs"], serde_json::json!(120));
        assert_eq!(value["biometric_available"], serde_json::json!(true));
        assert_eq!(value["biometric_kind"], serde_json::json!("Touch ID"));
        assert_eq!(value["pin_enrolled"], serde_json::json!(false));
    }
}

#[cfg(test)]
#[path = "reauth_attempt_tests.rs"]
mod attempt_tests;
