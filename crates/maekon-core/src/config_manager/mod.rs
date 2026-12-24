//! Configuration manager — ADR-013 folder layout.
//!
//! # Submodule responsibilities
//! - [`migration`]  — version migration applied on load
//! - [`persistence`] — file I/O (load / save) with path-injection barriers
//! - [`path_resolution`] — platform config/data directory resolution
//!
//! # Public API
//! All public items that existed on the flat `config_manager.rs` are
//! re-exported from this module so every existing import path
//! (`maekon_core::config_manager::ConfigManager`, etc.) continues to work
//! without any caller-side changes.

mod capture_policy;
mod migration;
mod path_resolution;
pub(crate) mod persistence;

pub use path_resolution::{
    app_dir_name, config_dir, data_dir, flavored_identifier, keychain_service_name,
    managed_config_dir,
};

use crate::config::{load_managed_config, AppConfig, ManagedConfig};
use crate::error::CoreError;
use crate::models::storage_records::EgressLedgerRecord;
use crate::ports::egress_ledger::EgressLedgerSink;
use parking_lot::Mutex;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use tokio::sync::watch;
use tracing::{debug, error, info, warn};

/// Executes `f` (a synchronous, potentially blocking filesystem operation)
/// without stalling the tokio multi-thread worker thread pool.
///
/// In production the Tauri app runs on a `multi_thread` tokio runtime.
/// `tokio::task::block_in_place` notifies the scheduler that this worker thread
/// is about to block, allowing it to move other ready tasks to idle workers so
/// no async task is starved during the disk write.
///
/// `block_in_place` is **only valid on the multi-thread scheduler** — on a
/// `current_thread` runtime it panics with "can call blocking only when running
/// on the multi-threaded runtime". This is detected at runtime (not via a
/// `#[cfg(test)]` gate, which would only cover this crate's own test builds and
/// not downstream crates that compile `maekon-core` in release mode but call
/// `update`/`update_with` from a single-threaded `#[tokio::test]`). When the
/// current runtime is `current_thread`, or there is no runtime at all, `f` is
/// called directly: the IO is a single short config-file write and the
/// `writer_lock` already serialises writers, so a direct call is safe.
///
/// # Holds the parking_lot writer_lock
/// The caller holds `Inner::writer_lock` across this call — that is intentional
/// and safe: we never cross an `.await` point while the guard is held, so
/// the guard's non-`Send`-ness is never an issue.
#[inline]
fn blocking_io<T>(f: impl FnOnce() -> T) -> T {
    use tokio::runtime::{Handle, RuntimeFlavor};
    match Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(f)
        }
        // current_thread runtime, or called outside any tokio runtime.
        _ => f(),
    }
}

/// #14315: a desktop process has one immutable MDM policy. Bind it once, before
/// starting any provider runtime. Looking up the policy at dispatch also covers
/// short-lived clients created by discovery, fallbacks and interactive sessions.
static AI_EGRESS: OnceLock<ManagedAiEgress> = OnceLock::new();

struct ManagedAiEgress {
    hosts: Vec<String>,
    // The composition root supplies the HTTP transport's URL parser. The
    // domain never splits endpoint strings or performs DNS lookups.
    parse_host: fn(&str) -> Option<String>,
    ledger: Weak<dyn EgressLedgerSink>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AiEgress {
    Ocr,
    Llm,
    Stt,
    Embedding,
    ModelCatalog,
    Probe,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiTransport {
    Unmanaged,
    Managed,
}

impl ManagedAiEgress {
    fn allows(&self, endpoint: &str) -> bool {
        (self.parse_host)(endpoint)
            .is_some_and(|host| self.hosts.iter().any(|h| h.eq_ignore_ascii_case(&host)))
    }

    fn record_denial(&self, surface: AiEgress) {
        // Only a closed set of categories can reach the ledger. URLs may
        // include credentials, identifiable paths, query parameters or PII.
        let record = EgressLedgerRecord {
            record_id: uuid::Uuid::new_v4().to_string(),
            event_type: "ManagedAiEgress".into(),
            event_id: None,
            byte_count: 0,
            recipient_count: 0,
            destination: match surface {
                AiEgress::Ocr => "ai.ocr",
                AiEgress::Llm => "ai.llm",
                AiEgress::Stt => "ai.stt",
                AiEgress::Embedding => "ai.embedding",
                AiEgress::ModelCatalog => "ai.model_catalog",
                AiEgress::Probe => "ai.probe",
            }
            .into(),
            disposition: "blocked".into(),
            consent_state: "provider_surfaces.allowed_hosts".into(),
            occurred_at: chrono::Utc::now().to_rfc3339(),
        };
        let Some(ledger) = self.ledger.upgrade() else {
            warn!(target: "managed_policy", ?surface, "AI egress ledger is unavailable");
            return;
        };
        if blocking_io(|| ledger.record_egress(&record)).is_err() {
            warn!(target: "managed_policy", ?surface, "Could not record blocked AI request");
        }
    }
}

impl AiEgress {
    /// A read-only diagnostic must never create a fictitious audit record.
    pub fn blocked(endpoint: &str) -> bool {
        AI_EGRESS
            .get()
            .is_some_and(|policy| !policy.allows(endpoint))
    }

    /// CLI tools own their network stack. A host list can never attest a
    /// subprocess destination, even if the user also configured an HTTP URL.
    pub fn unverifiable_blocked() -> bool {
        AI_EGRESS.get().is_some()
    }

    /// Check before spawning a provider or writing inputs to temporary files.
    pub fn check_unverifiable(self) -> Result<(), CoreError> {
        self.admit(None).map(drop)
    }

    /// Guard the resolved URL before credentials, probes, or request bodies
    /// leave the device. The caller must prevent redirects in managed mode.
    pub fn check(self, endpoint: &str) -> Result<AiTransport, CoreError> {
        self.admit(Some(endpoint))
    }

    fn admit(self, endpoint: Option<&str>) -> Result<AiTransport, CoreError> {
        let Some(policy) = AI_EGRESS.get() else {
            return Ok(AiTransport::Unmanaged);
        };
        if endpoint.is_some_and(|url| policy.allows(url)) {
            return Ok(AiTransport::Managed);
        }
        policy.record_denial(self);
        Err(CoreError::PolicyDenied {
            code: crate::error_codes::PolicyCode::Denied,
            message: "AI endpoint blocked by the managed host allowlist".into(),
        })
    }
}

/// Configuration store with a `watch`-backed broadcast bus.
///
/// The source of truth is `inner.sender.borrow()`. Writers go through
/// `update`, `update_with`, or `reload`, each of which serialises on
/// `inner.writer_lock` and then publishes under the watch write lock. `subscribe()` /
/// `snapshot()` are zero-cost reads.
///
/// `Clone` is cheap: clones share `Arc<Inner>`. The `writer_lock` is therefore
/// process-wide (all clones contend on the same mutex), which matches the
/// previous `Arc<RwLock<AppConfig>>` semantics.
#[derive(Debug, Clone)]
pub struct ConfigManager {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    /// Broadcast + source of truth. `borrow()` is cheap.
    sender: watch::Sender<Arc<AppConfig>>,
    /// Updated only while holding the watch write lock. Capture snapshots read
    /// it under that same watch's read lock, so policy and epoch cannot tear.
    capture_policy_epoch: AtomicU64,
    /// Linearises concurrent writers across the (non-atomic) compute-new →
    /// persist → publish sequence. Held briefly, never across `.await`.
    writer_lock: Mutex<()>,
    config_path: PathBuf,
    /// Admin-deployed managed (MDM) policy, loaded once at construction.
    /// `None` = no policy file = consumer/normal operation (#4832).
    managed: Option<ManagedConfig>,
    /// `true` when the on-disk config was found corrupt at construction and we
    /// fell back to the privacy-preserving recovery default (telemetry/capture
    /// off). Surfaced to the UI via
    /// [`ConfigManager::config_was_reset_from_corruption`] so the user can be
    /// told their settings were reset rather than silently re-enabling
    /// collection. Set once at construction; never mutated after.
    config_reset_from_corruption: bool,
}

/// Map an `AppConfig::validate_bounds` failure message to a typed config error
/// (#6102-4). Shared by the `update` / `update_with` / `reload` write paths so
/// an out-of-range value is rejected consistently.
fn map_bounds_error(message: String) -> CoreError {
    CoreError::Config {
        code: crate::error_codes::ConfigCode::Invalid,
        message,
    }
}

impl ConfigManager {
    pub fn new() -> Result<Self, CoreError> {
        let config_path = path_resolution::default_config_path()?;
        Self::with_path(config_path)
    }

    /// Construct using the platform-default managed-policy path (`managed.json`).
    ///
    /// Resolves the managed path via [`path_resolution::managed_config_path`]
    /// (honoring `MAEKON_MANAGED_CONFIG_PATH`). A present-but-broken managed
    /// file makes this fail-closed; an absent one is normal operation.
    pub fn with_path(config_path: PathBuf) -> Result<Self, CoreError> {
        let managed_path = path_resolution::managed_config_path()?;
        Self::with_paths(config_path, Some(managed_path))
    }

    /// Construct with explicit config + managed paths.
    ///
    /// `managed_path == None` means "no managed policy at all" (used by tests to
    /// exercise the consumer path without the platform default leaking in).
    /// `Some(path)` is loaded fail-closed: malformed/future-schema ⇒ `Err`.
    pub fn with_paths(
        config_path: PathBuf,
        managed_path: Option<PathBuf>,
    ) -> Result<Self, CoreError> {
        persistence::validate_config_file_path(&config_path)?;

        // Load managed policy first: a present-but-broken file must abort
        // startup BEFORE we touch the user config (fail-closed).
        let managed = match managed_path {
            Some(path) => load_managed_config(&path)?,
            None => None,
        };

        if let Some(parent) = config_path.parent() {
            if !parent.exists() {
                fs::create_dir_all(parent).map_err(|e| CoreError::Config {
                    code: crate::error_codes::ConfigCode::Invalid,
                    message: format!(
                        "Failed to create config directory: {}: {}",
                        parent.display(),
                        e
                    ),
                })?;
                info!("settings create: {}", parent.display());
            }
        }

        // Set when an existing config file fails to parse and we fall back to
        // the privacy-preserving recovery default (see below).
        let mut config_reset_from_corruption = false;
        // #10985: set ONLY for the unreadable-newer case. The file on disk is
        // well-formed and belongs to a build we cannot read, so nothing in this
        // startup may write to it — not the fallback, and not the clamp
        // rewrites that run after it. Suppressing the fallback alone left the
        // clamps as a second door to the same destruction.
        let mut config_is_from_newer_client = false;
        let mut initial = if config_path.exists() {
            match migration::load_and_migrate_from_file(&config_path) {
                Ok(c) => c,
                // #10985: a config written by a NEWER client is not corrupt. It
                // is the user's settings, still well-formed, and the previous
                // code overwrote it with recovery defaults — so rolling back to
                // an older build silently destroyed them, and rolling forward
                // again found a downgraded file. Read-only fallback here: run on
                // defaults for this session, leave the file exactly as it is.
                Err(e)
                    if matches!(
                        &e,
                        CoreError::Config { code, .. }
                            if *code == crate::error_codes::ConfigCode::SchemaTooNew
                    ) =>
                {
                    error!(
                        path = %config_path.display(),
                        error = %e,
                        "config was written by a newer client; running on defaults for this \
                         session WITHOUT modifying the file — install the newer build again to \
                         recover these settings"
                    );
                    config_reset_from_corruption = true;
                    config_is_from_newer_client = true;
                    AppConfig::fail_closed_recovery_default()
                }
                Err(e) => {
                    // Distinct error-level signal: a corrupt config means the
                    // user's prior privacy choices were lost. This is NOT the
                    // routine "file missing -> seed defaults" path, so it must
                    // not be hidden behind the warn-level noise floor.
                    error!(
                        path = %config_path.display(),
                        error = %e,
                        "config file corrupted; settings reset to privacy-preserving \
                         defaults (telemetry/capture disabled until re-enabled)"
                    );
                    config_reset_from_corruption = true;
                    // Fail-closed: do not seed any telemetry/capture intent
                    // over an unrecoverable opt-out.
                    let recovery_config = AppConfig::fail_closed_recovery_default();
                    // Overwrite the corrupt file so the next launch is clean.
                    if let Err(e) = persistence::save_to_file(&config_path, &recovery_config) {
                        debug!("save_to_file failed: {e}");
                    }
                    recovery_config
                }
            }
        } else {
            let default_config = AppConfig::default_config();
            persistence::save_to_file(&config_path, &default_config)?;
            info!("default settings file create: {}", config_path.display());
            default_config
        };

        // Clamp the loaded config to managed policy BEFORE seeding the broadcast
        // bus, so the very first `get()`/`subscribe()` already observes the
        // locked values (no stale-read gap), and rewrite the user config on disk
        // so the lock survives a future launch even if policy later disappears.
        if let Some(managed) = &managed {
            let clamped = managed.apply(&mut initial);
            if !clamped.is_empty() {
                warn!(
                    target: "managed_policy",
                    fields = ?clamped,
                    "managed policy clamped user config at startup (override blocked)"
                );
                // #10985: the clamp is enforced in memory either way — the policy
                // governs this session regardless. Persisting it is only about
                // surviving a relaunch, and that is not worth writing recovery
                // defaults over the newer build's intact settings. The newer
                // build will re-apply the policy on its own next launch.
                if config_is_from_newer_client {
                    warn!(
                        target: "managed_policy",
                        path = %config_path.display(),
                        "managed clamp NOT persisted: the config on disk was written by a newer \
                         client and is preserved for it; the clamp applies to this session only"
                    );
                } else if let Err(e) = persistence::save_to_file(&config_path, &initial) {
                    debug!("save_to_file (managed clamp) failed: {e}");
                }
            }
        }

        // #6169/#6177: bounds-clamp the loaded config BEFORE seeding the bus.
        // Unlike the write chokepoints (`update`/`update_with`/`reload`), which
        // REJECT out-of-range values, the INITIAL-LOAD path must stay fail-open:
        // a hand-edited / downgrade config.json with sub-floor intervals (e.g.
        // `monitor.poll_interval_ms: 0` or `analysis.interval_secs: 0`) would
        // otherwise reach the scheduler unvalidated and panic or hot-spin a
        // `tokio::time::interval`. Raise such values to their floor and persist
        // the correction (mirrors the managed-clamp rewrite above) so the fix
        // survives a relaunch. Applied after the managed overlay so a managed
        // value is clamped to policy first, then to its floor.
        //
        // #6883: the same clamp also fail-closes `web.allow_external` when the persisted
        // `integration_auth_token` is sub-strength and snaps an out-of-range `web.port`,
        // so a downgrade / hand-edited config that never passed the #6772 write-path
        // strength gate cannot bind the integration API to 0.0.0.0 with a weak bearer.
        let bounds_clamped = initial.clamp_bounds();
        if !bounds_clamped.is_empty() {
            warn!(
                target: "config_bounds",
                fields = ?bounds_clamped,
                "config bounds clamped at startup (interval floors: fail-open; web.allow_external/port: fail-closed) — see `fields`"
            );
            // #10985: same reason as the managed clamp above. Today this is
            // unreachable in the newer-client case because the recovery default
            // is already in bounds — but that is a property of the current
            // defaults, not a guarantee. Gating it here means a future default
            // drifting out of bounds cannot reopen the destruction.
            if config_is_from_newer_client {
                warn!(
                    target: "config_bounds",
                    path = %config_path.display(),
                    "bounds clamp NOT persisted: the config on disk was written by a newer client \
                     and is preserved for it"
                );
            } else if let Err(e) = persistence::save_to_file(&config_path, &initial) {
                debug!("save_to_file (bounds clamp) failed: {e}");
            }
        }

        let (sender, _rx) = watch::channel(Arc::new(initial));
        // Dropping `_rx` is fine — `watch::Sender` does not require any receivers
        // to exist. `subscribe()` lazily creates them.

        Ok(Self {
            inner: Arc::new(Inner {
                sender,
                capture_policy_epoch: AtomicU64::new(0),
                writer_lock: Mutex::new(()),
                config_path,
                managed,
                config_reset_from_corruption,
            }),
        })
    }

    /// The runtime retains the ledger. A second installation cannot replace a
    /// previously installed policy, even while requests are in flight.
    pub fn install_managed_ai_egress(
        &self,
        ledger: Arc<dyn EgressLedgerSink>,
        parse_host: fn(&str) -> Option<String>,
    ) -> Result<(), CoreError> {
        let Some(hosts) = self
            .inner
            .managed
            .as_ref()
            .and_then(|policy| policy.provider_surfaces.allowed_hosts.as_ref())
        else {
            return Ok(());
        };
        // Reject ambiguous noncanonical address literals (e.g. octal IPv4).
        // The parser used for requests must recognize each complete host.
        let mut canonical_hosts = Vec::with_capacity(hosts.len());
        for host in hosts {
            let canonical = parse_host(&format!("https://{host}/"))
                .ok_or_else(|| map_bounds_error("Invalid managed AI host".into()))?;
            // Bracketed literals already passed Ipv6Addr validation. The URL
            // parser canonicalizes equivalent expanded and compressed forms.
            if !host.starts_with('[') && !canonical.eq_ignore_ascii_case(host) {
                return Err(map_bounds_error("Invalid managed AI host".into()));
            }
            canonical_hosts.push(canonical);
        }
        AI_EGRESS
            .set(ManagedAiEgress {
                hosts: canonical_hosts,
                parse_host,
                ledger: Arc::downgrade(&ledger),
            })
            .map_err(|_| map_bounds_error("Managed AI egress policy already installed".into()))
    }

    /// Whether the config was reset to privacy-preserving defaults because the
    /// on-disk file was found corrupt at construction.
    ///
    /// `true` means the user's prior settings (possibly including an explicit
    /// telemetry/capture opt-out) could not be recovered, so collection knobs
    /// were forced off and the user should be prompted to review them. The UI
    /// reads this once after startup to surface a "settings were reset" notice.
    pub fn config_was_reset_from_corruption(&self) -> bool {
        self.inner.config_reset_from_corruption
    }

    pub fn get(&self) -> AppConfig {
        AppConfig::clone(&self.inner.sender.borrow())
    }

    /// Subscribe to whole-config change notifications.
    ///
    /// The receiver starts at the current config. `changed().await` resolves
    /// after the next `update` / `update_with` / `reload`. Dropping a receiver
    /// does not affect any other subscriber.
    ///
    /// `watch` has latest-wins semantics: rapid mutations may be coalesced and
    /// a subscriber that wakes late will see only the final value, not every
    /// intermediate transition. Consumers whose correctness depends on
    /// observing every transition (audit-log callers, counters) must either
    /// keep a tick-based poll structure OR run every `update` through their
    /// own side-effect channel. See ADR-016 for the audit-coalescing hazard.
    pub fn subscribe(&self) -> watch::Receiver<Arc<AppConfig>> {
        self.inner.sender.subscribe()
    }

    /// Cheap read-only snapshot of the current config.
    ///
    /// Equivalent to `subscribe().borrow().clone()` without registering a
    /// subscriber. Prefer this over `get()` when the caller is happy with an
    /// `Arc<AppConfig>` (no deep clone).
    pub fn snapshot(&self) -> Arc<AppConfig> {
        self.inner.sender.borrow().clone()
    }

    /// Coherent policy snapshot and process-local revocation epoch. Unrelated
    /// settings and identical publications preserve the epoch; capture policy
    /// transitions advance it even when the original values are later restored.
    /// Epoch exhaustion denies capture instead of wrapping to an old authority.
    pub fn capture_policy_snapshot(&self) -> Result<(Arc<AppConfig>, u64), CoreError> {
        let current = self.inner.sender.borrow();
        // The watch lock synchronizes both fields; the atomic needs no separate
        // ordering and does not add another lock to the capture hot path.
        let epoch = self.inner.capture_policy_epoch.load(Ordering::Relaxed);
        let config = Arc::clone(&current);
        drop(current);
        if epoch == u64::MAX {
            return Err(CoreError::PermissionDenied {
                code: crate::error_codes::PermissionCode::PrivacyDenied,
                message: "capture policy epoch exhausted".to_string(),
            });
        }
        Ok((config, epoch))
    }

    /// Called after validation/persistence while holding the writer lock.
    fn publish(&self, next: AppConfig) {
        self.inner.sender.send_modify(|current| {
            if capture_policy::changed(current, &next) {
                let epoch = self.inner.capture_policy_epoch.load(Ordering::Relaxed);
                self.inner
                    .capture_policy_epoch
                    .store(epoch.saturating_add(1), Ordering::Relaxed);
            }
            *current = Arc::new(next);
        });
    }

    pub fn update(&self, mut new_config: AppConfig) -> Result<(), CoreError> {
        let _guard = self.inner.writer_lock.lock();
        // Managed-policy clamp: this is THE write chokepoint, so every caller
        // (settings API, Tauri IPC, backup restore, scheduler) is enforced by
        // construction — a per-callsite guard would leak via siblings (#4832).
        self.enforce_managed_overlay(&mut new_config);
        // #6102-4: reject out-of-range values at THE write chokepoint (after the
        // managed clamp, so a managed value clamped into range is honored, but a
        // caller override that escapes the bounds is rejected rather than spinning
        // the scheduler loops on a sub-second interval).
        new_config.validate_bounds().map_err(map_bounds_error)?;
        // #6256: reject an auto-updater signature-verification downgrade at THE
        // write chokepoint, so every interactive write surface (settings HTTP
        // API, Tauri IPC, backup restore) is covered by construction — not just
        // the WebView allowlist. `validate_integrity_policy` is a no-op when
        // updates are disabled and passes the default (verification on), so this
        // only blocks `update.enabled=true` paired with
        // `require_signature_verification=false`.
        new_config.update.validate_integrity_policy()?;
        // `blocking_io` wraps `block_in_place` so that the multi-thread tokio
        // scheduler can move other tasks off this worker thread while the
        // synchronous fs::write executes, preventing worker-thread starvation.
        // The parking_lot guard is held across the call (no `.await`), which is
        // safe — parking_lot guards are non-`Send` only in the async-Send sense,
        // and we are in a synchronous stack frame throughout.
        blocking_io(|| persistence::save_to_file(&self.inner.config_path, &new_config))?;
        self.publish(new_config);
        debug!(
            "settings save complete: {}",
            self.inner.config_path.display()
        );
        Ok(())
    }

    /// Atomically read-modify-write the config while holding the writer lock
    /// throughout, preventing TOCTOU races between concurrent callers.
    pub fn update_with<F>(&self, updater: F) -> Result<AppConfig, CoreError>
    where
        F: FnOnce(&mut AppConfig) -> Result<(), String>,
    {
        let _guard = self.inner.writer_lock.lock();
        let mut new_cfg = (**self.inner.sender.borrow()).clone();
        updater(&mut new_cfg).map_err(|message| CoreError::Config {
            code: crate::error_codes::ConfigCode::Invalid,
            message,
        })?;
        // Managed-policy clamp at the chokepoint (see `update`).
        self.enforce_managed_overlay(&mut new_cfg);
        // #6102-4: bounds check after the managed clamp (see `update`).
        new_cfg.validate_bounds().map_err(map_bounds_error)?;
        // #6256: same updater signature-verification downgrade guard as `update`.
        new_cfg.update.validate_integrity_policy()?;
        // Same `block_in_place` guard as `update` — see comment there.
        blocking_io(|| persistence::save_to_file(&self.inner.config_path, &new_cfg))?;
        let snapshot = new_cfg.clone();
        self.publish(new_cfg);
        debug!(
            "settings save complete: {}",
            self.inner.config_path.display()
        );
        Ok(snapshot)
    }

    pub fn config_path(&self) -> &PathBuf {
        &self.inner.config_path
    }

    pub fn reload(&self) -> Result<(), CoreError> {
        let _guard = self.inner.writer_lock.lock();
        let mut reloaded = migration::load_and_migrate_from_file(&self.inner.config_path)?;
        // Re-clamp on reload so an externally edited config.json cannot escape
        // managed policy (cheap defense-in-depth at an existing writer).
        self.enforce_managed_overlay(&mut reloaded);
        // #6102-4: an externally hand-edited config.json must not load out-of-range
        // values that escape the scheduler's interval floors.
        reloaded.validate_bounds().map_err(map_bounds_error)?;
        self.publish(reloaded);
        info!("settings load complete");
        Ok(())
    }

    /// Clamp `cfg` to managed policy in place. No-op when no policy is loaded.
    ///
    /// Emits a `managed_policy` warn record for each clamp so every write path
    /// produces an override-attempt audit trail by construction. (A structured
    /// audit-event sink is the ADMX follow-up hook, #4837.)
    fn enforce_managed_overlay(&self, cfg: &mut AppConfig) {
        let Some(managed) = &self.inner.managed else {
            return;
        };
        let clamped = managed.apply(cfg);
        if !clamped.is_empty() {
            warn!(
                target: "managed_policy",
                fields = ?clamped,
                "managed policy re-clamped a write (user override blocked)"
            );
        }
    }

    /// Dotted-path identities where `candidate` violates a locked managed value.
    ///
    /// Interactive write paths (settings API, Tauri IPC) call this BEFORE
    /// `update`/`update_with` to reject a user override with a clear message,
    /// instead of relying on the silent chokepoint clamp. Empty when there is no
    /// managed policy or the candidate complies.
    pub fn detect_managed_violations(&self, candidate: &AppConfig) -> Vec<String> {
        match &self.inner.managed {
            Some(managed) => managed
                .violations(candidate)
                .into_iter()
                .map(str::to_string)
                .collect(),
            None => Vec::new(),
        }
    }

    /// Dotted-path identities of all fields locked by managed policy (for ADMX
    /// docs / UI greying, #4837). Empty when there is no managed policy.
    pub fn managed_locked_fields(&self) -> Vec<String> {
        match &self.inner.managed {
            Some(managed) => managed
                .locked_fields()
                .into_iter()
                .map(str::to_string)
                .collect(),
            None => Vec::new(),
        }
    }

    /// Returns the platform-appropriate config directory for this application.
    ///
    /// Delegates to [`path_resolution::config_dir`].
    pub fn config_dir() -> Result<PathBuf, CoreError> {
        path_resolution::config_dir()
    }

    /// Returns the platform-appropriate data directory for this application.
    ///
    /// Delegates to [`path_resolution::data_dir`].
    pub fn data_dir() -> Result<PathBuf, CoreError> {
        path_resolution::data_dir()
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod ai_egress_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_explicit_v3_can_enable_an_exact_host_policy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("managed.json");
        let load = |value: serde_json::Value| {
            fs::write(&path, value.to_string()).unwrap();
            load_managed_config(&path).map(Option::unwrap)
        };
        let unreadable = load_managed_config(dir.path()).unwrap_err();
        assert!(unreadable.to_string().contains("unreadable (fail-closed)"));
        let legacy = load(json!({})).unwrap();
        assert_eq!(legacy.schema_version, 2);
        assert!(legacy.provider_surfaces.allowed_hosts.is_none());
        assert!(legacy.locked_fields().is_empty());
        let invalid = |result: Result<ManagedConfig, CoreError>| {
            let error = result.unwrap_err();
            assert!(matches!(
                error,
                CoreError::Config {
                    code: crate::error_codes::ConfigCode::Invalid,
                    ..
                }
            ));
            assert!(error.to_string().contains("fail-closed"));
        };
        invalid(load(json!({"provider_surfaces":{"allowed_hosts":[]}})));
        for version in [1, 2, 4] {
            invalid(load(
                json!({"schema_version":version, "provider_surfaces":{"allowed_hosts":[]}}),
            ));
        }
        let hosts =
            |hosts| load(json!({"schema_version":3, "provider_surfaces":{"allowed_hosts":hosts}}));
        let empty = hosts(json!([])).unwrap();
        assert_eq!(empty.provider_surfaces.allowed_hosts, Some(vec![]));
        assert_eq!(empty.locked_fields(), ["provider_surfaces.allowed_hosts"]);
        let valid = json!(["eu-gw.example.org", "127.0.0.1", "[::1]", "LOCALHOST"]);
        let policy = hosts(valid.clone()).unwrap();
        assert_eq!(
            serde_json::to_value(&policy).unwrap()["provider_surfaces"]["allowed_hosts"],
            valid
        );
        assert!(policy.provider_surfaces.allows_surface(None));
        let max_label = "a".repeat(63);
        let max_host = format!("{max_label}.{max_label}.{max_label}.{}", "b".repeat(61));
        let maximum = hosts(json!([max_host])).unwrap();
        assert_eq!(
            maximum.provider_surfaces.allowed_hosts.as_deref(),
            Some(std::slice::from_ref(&max_host))
        );
        for bad in [
            json!(null),
            json!(false),
            json!("host"),
            json!([null]),
            json!(["ok", 1]),
            json!([""]),
            json!(["a..b"]),
            json!([".example"]),
            json!(["a."]),
            json!(["-invalid"]),
            json!(["invalid-"]),
            json!(["[::g]"]),
            json!(["a_b"]),
            json!(["*.example.org"]),
            json!(["127.0.0.1:80"]),
            json!(["a@b"]),
            json!(["https://api.test"]),
            json!(["a/other"]),
            json!(["host name"]),
            json!(["a".repeat(64)]),
            json!([format!("{max_host}b")]),
        ] {
            invalid(hosts(bad));
        }
    }

    #[derive(Default)]
    struct Ledger(Mutex<Vec<EgressLedgerRecord>>);

    impl EgressLedgerSink for Ledger {
        fn record_egress(&self, row: &EgressLedgerRecord) -> Result<(), CoreError> {
            self.0.lock().push(row.clone());
            // Storage failure cannot change a policy decision.
            Err(map_bounds_error("simulated write failure".into()))
        }
    }

    #[test]
    fn managed_policy_is_immutable_and_audits_concurrent_denials() {
        // Isolate the real process-wide installation from every other test.
        const SCENARIO: &str = "MAEKON_TEST_MANAGED_HOSTS";
        let Ok(scenario) = std::env::var(SCENARIO) else {
            for case in ["deny-all", "allow-one"] {
                let output = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", std::thread::current().name().unwrap()])
                    .env(SCENARIO, case)
                    .output()
                    .unwrap();
                let stdout = String::from_utf8_lossy(&output.stdout);
                assert!(
                    output.status.success() && stdout.contains("1 passed"),
                    "{stdout}"
                );
            }
            return;
        };

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("managed.json");
        let config_path = dir.path().join("config.json");
        let ledger = Arc::new(Ledger::default());
        let install = |hosts| {
            let policy = json!({"schema_version":3, "provider_surfaces":{"allowed_hosts":hosts}});
            fs::write(&path, policy.to_string()).unwrap();
            ConfigManager::with_paths(config_path.clone(), Some(path.clone()))
                .unwrap()
                .install_managed_ai_egress(ledger.clone(), |url| match url {
                    "https://ALLOWED.test/" | "https://allowed.test/v1" => {
                        Some("allowed.test".into())
                    }
                    "https://127.1/" => Some("127.0.0.1".into()),
                    "https://[0:0:0:0:0:0:0:1]/" | "http://[::1]/" => Some("[::1]".into()),
                    "https://invalid.test/" => None,
                    _ => Some("blocked.test".into()),
                })
        };
        let consumer = ConfigManager::with_paths(config_path.clone(), None).unwrap();
        consumer
            .install_managed_ai_egress(ledger.clone(), |_| panic!("unmanaged"))
            .unwrap();
        assert_eq!(AiEgress::Ocr.check("???").unwrap(), AiTransport::Unmanaged);
        assert!(!AiEgress::blocked("???"));
        assert!(!AiEgress::unverifiable_blocked());
        AiEgress::Llm.check_unverifiable().unwrap();
        let error = install(json!(["invalid.test"])).unwrap_err();
        assert!(error.to_string().contains("Invalid managed AI host"));
        let error = install(json!(["127.1"])).unwrap_err();
        assert!(error.to_string().contains("Invalid managed AI host"));
        let deny_all = scenario == "deny-all";
        install(if deny_all {
            json!([])
        } else {
            json!(["ALLOWED.test", "[0:0:0:0:0:0:0:1]"])
        })
        .unwrap();
        let error = install(json!(["blocked.test"])).unwrap_err();
        assert!(error.to_string().contains("already installed"));
        consumer.reload().unwrap();
        let allowed = "https://allowed.test/v1";
        let private = "https://blocked.test/patient?q=secret";
        assert_eq!(AiEgress::blocked(allowed), deny_all);
        assert!(AiEgress::blocked(private));
        assert_eq!(AiEgress::blocked("http://[::1]/"), deny_all);
        assert!(AiEgress::unverifiable_blocked());
        assert!(ledger.0.lock().is_empty());
        assert!(matches!(
            AiEgress::Llm.check_unverifiable(),
            Err(CoreError::PolicyDenied { .. })
        ));
        assert_eq!(ledger.0.lock().pop().unwrap().destination, "ai.llm");
        if deny_all {
            assert!(matches!(
                AiEgress::Ocr.check(allowed),
                Err(CoreError::PolicyDenied { .. })
            ));
            assert_eq!(ledger.0.lock().len(), 1);
            return;
        }
        assert_eq!(AiEgress::Llm.check(allowed).unwrap(), AiTransport::Managed);
        std::thread::scope(|scope| {
            for surface in [
                AiEgress::Ocr,
                AiEgress::Llm,
                AiEgress::Stt,
                AiEgress::Embedding,
            ] {
                scope.spawn(move || {
                    let error = surface.check(private).unwrap_err();
                    assert!(matches!(error, CoreError::PolicyDenied { .. }));
                    assert!(!error.to_string().contains("secret"));
                });
            }
        });
        let rows = ledger.0.lock().clone();
        assert_eq!(rows.len(), 4);
        let mut ids = std::collections::HashSet::new();
        for row in &rows {
            assert!(ids.insert(&row.record_id));
            assert_eq!(row.disposition, "blocked");
            assert_eq!(row.consent_state, "provider_surfaces.allowed_hosts");
            assert_eq!((row.byte_count, row.recipient_count), (0, 0));
            assert!(row.event_id.is_none());
            let serialized = serde_json::to_string(row).unwrap();
            for private_value in ["blocked.test", "patient", "secret"] {
                assert!(!serialized.contains(private_value));
            }
        }
        drop(ledger);
        assert!(matches!(
            AiEgress::Stt.check(private),
            Err(CoreError::PolicyDenied { .. })
        ));
    }
}
