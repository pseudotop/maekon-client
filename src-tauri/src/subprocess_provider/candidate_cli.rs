//! Official subscription-CLI candidate transport (#14261).
//!
//! Reuses Maekon's bounded one-shot subprocess supervisor, descendant process-tree
//! containment, concurrency admission gate, and Codex `app-server` / Claude `auth status`
//! read-only probes while enforcing strict candidate-assessment restrictions:
//! - Never extracts, reads, or relays user OAuth or session tokens.
//! - Distinguishes binary availability, login verification, and subscription vs
//!   API-key/unknown billing mode (`auth status` logged-in state alone never
//!   certifies included-subscription billing).
//! - Requires explicit version-and-digest restriction evidence (`VerifiedCliRelease`);
//!   read-only sandboxes or `--help` flags alone leave the surface unsupported.
//! - Binds admission waiting, process execution, output-file reading, and cleanup
//!   to the caller's single original approval deadline with zero retries or
//!   cross-provider / paid-API fallbacks.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use async_trait::async_trait;
use maekon_core::error::CoreError;
use maekon_core::models::candidate_assessment::candidate_cli::{
    cli_reference_valid, decode_claude_candidate_output, decode_codex_candidate_output,
    encode_cli_candidate_prompt, CliAccountMode, CliCandidateAuthority, CliCandidateSurface,
    CliDecodedAnswer, CliRestrictionEvidence, CliTransportFailure,
    CLI_CANDIDATE_OUTPUT_SCHEMA_JSON,
};
use maekon_core::models::candidate_decision::{digest_bytes, DecisionText, DecisionUnavailable};
use maekon_core::ports::candidate_assessment::{CandidateAttemptGuard, CliCandidateTransportPort};
use tempfile::tempdir;
use tokio::process::Command;

use super::admission::{SubprocessAdmissionGate, SubprocessWorkloadClass};
use super::auth_probe::probe_cli_surface;
use super::parsing::{
    classify_subprocess_error_with_redactions, disable_claude_attachments, find_executable,
    read_bounded_output_file, sanitize_subprocess_error_output,
    write_prompt_and_collect_output_contained, SubprocessKind,
};
use super::process_tree::spawn_contained_command;
use super::{DetectedSubprocessCli, SubprocessCliAuthStatus, CLI_AUTH_PROBE_TIMEOUT_SECS};

const MAX_CLI_BINARY_HASH_BYTES: u64 = 268_435_456;
const AUTHORITY_OBSERVATION_TTL: Duration = Duration::from_secs(30);
const CODEX_APP_SERVER_SURFACE_ID: &str = "provider_surface.openai.codex_app_server";
const CODEX_ONESHOT_SURFACE_ID: &str = "provider_surface.openai.subprocess_cli";
const CLAUDE_ONESHOT_SURFACE_ID: &str = "provider_surface.anthropic.subprocess_cli";

/// Explicit certification of an unmodified official CLI release whose effective
/// no-tools, MCP, plugin, hook, managed-policy, single-attempt, and pinned-model
/// controls have been verified. Uncertified releases remain unsupported (0 calls).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedCliRelease {
    pub surface: CliCandidateSurface,
    pub executable_sha256: String,
    pub version_reference: String,
    pub pinned_model: String,
    pub restrictions: CliRestrictionEvidence,
}

/// Default policy is empty: no local CLI binary is promoted to candidate support
/// until its exact release digest, effective restrictions, and #12423 evaluation
/// arm are certified.
#[derive(Debug, Clone, Default)]
pub struct VerifiedCliReleasePolicy {
    releases: Vec<VerifiedCliRelease>,
}

impl VerifiedCliReleasePolicy {
    pub fn with_releases(releases: Vec<VerifiedCliRelease>) -> Result<Self, DecisionUnavailable> {
        for release in &releases {
            release.restrictions.validate()?;
            if !cli_reference_valid(&release.pinned_model)
                || release.restrictions.executable_sha256 != release.executable_sha256
                || release.restrictions.version_reference != release.version_reference
            {
                return Err(DecisionUnavailable::ApprovalMissing);
            }
        }
        Ok(Self { releases })
    }

    pub fn lookup(
        &self,
        surface: CliCandidateSurface,
        executable_sha256: &str,
        version_reference: &str,
    ) -> Option<&VerifiedCliRelease> {
        self.releases.iter().find(|entry| {
            entry.surface == surface
                && entry.executable_sha256 == executable_sha256
                && entry.version_reference == version_reference
        })
    }
}

pub struct SubprocessCliCandidateTransport {
    codex_executable: Option<PathBuf>,
    claude_executable: Option<PathBuf>,
    release_policy: VerifiedCliReleasePolicy,
    admission_gate: Arc<SubprocessAdmissionGate>,
}

impl SubprocessCliCandidateTransport {
    pub fn discover_default() -> Self {
        Self {
            codex_executable: find_executable("codex"),
            claude_executable: find_executable("claude"),
            release_policy: VerifiedCliReleasePolicy::default(),
            admission_gate: Arc::new(SubprocessAdmissionGate::new(
                super::admission::DEFAULT_MAX_SUBPROCESS_CONCURRENCY,
            )),
        }
    }

    pub fn with_certified_releases(
        codex_executable: Option<PathBuf>,
        claude_executable: Option<PathBuf>,
        release_policy: VerifiedCliReleasePolicy,
        max_concurrency: usize,
    ) -> Self {
        Self {
            codex_executable,
            claude_executable,
            release_policy,
            admission_gate: Arc::new(SubprocessAdmissionGate::new(max_concurrency)),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_executables_and_policy(
        codex_executable: Option<PathBuf>,
        claude_executable: Option<PathBuf>,
        release_policy: VerifiedCliReleasePolicy,
        admission_gate: Arc<SubprocessAdmissionGate>,
    ) -> Self {
        Self {
            codex_executable,
            claude_executable,
            release_policy,
            admission_gate,
        }
    }

    fn executable_for(&self, surface: CliCandidateSurface) -> Option<&Path> {
        match surface {
            CliCandidateSurface::CodexCli => self.codex_executable.as_deref(),
            CliCandidateSurface::ClaudeCli => self.claude_executable.as_deref(),
        }
    }
}

#[async_trait]
impl CliCandidateTransportPort for SubprocessCliCandidateTransport {
    async fn observe_authority(
        &self,
        surface: CliCandidateSurface,
    ) -> Result<CliCandidateAuthority, DecisionUnavailable> {
        let Some(path) = self.executable_for(surface) else {
            return Err(DecisionUnavailable::Transport);
        };
        let executable_path = path.to_path_buf();
        let policy = self.release_policy.clone();
        let executable_sha256 = tokio::task::spawn_blocking({
            let path = executable_path.clone();
            move || hash_regular_executable(&path)
        })
        .await
        .map_err(|_| DecisionUnavailable::Transport)??;

        let version_reference = probe_cli_version(&executable_path).await?;
        let account_mode = probe_cli_account_mode(surface, &executable_path).await;
        let now = Instant::now();
        let wall = SystemTime::now();
        let executable_reference = executable_display_reference(&executable_path);

        let (pinned_model, restrictions) = if let Some(certified) =
            policy.lookup(surface, &executable_sha256, &version_reference)
        {
            (
                certified.pinned_model.clone(),
                certified.restrictions.clone(),
            )
        } else {
            (
                default_pinned_model(surface).to_owned(),
                unverified_restrictions(version_reference, executable_sha256),
            )
        };

        Ok(CliCandidateAuthority {
            surface,
            executable_reference,
            pinned_model,
            restrictions,
            account_mode,
            valid_until: now + AUTHORITY_OBSERVATION_TTL,
            wall_valid_until: wall + AUTHORITY_OBSERVATION_TTL,
        })
    }

    async fn invoke_candidate(
        &self,
        text: &DecisionText,
        authority: &CliCandidateAuthority,
        deadline: Instant,
        guard: &dyn CandidateAttemptGuard,
    ) -> Result<CliDecodedAnswer, CliTransportFailure> {
        let now = Instant::now();
        authority
            .validate(now, SystemTime::now())
            .map_err(CliTransportFailure::not_spawned)?;
        guard
            .checkpoint()
            .await
            .map_err(CliTransportFailure::not_spawned)?;

        let Some(executable_path) = self.executable_for(authority.surface) else {
            return Err(CliTransportFailure::not_spawned(
                DecisionUnavailable::Transport,
            ));
        };

        // Re-verify the on-disk executable digest before spawning so binary swap
        // between observe_authority and spawn fails closed with 0 executions.
        let current_sha = tokio::task::spawn_blocking({
            let path = executable_path.to_path_buf();
            move || hash_regular_executable(&path)
        })
        .await
        .map_err(|_| CliTransportFailure::not_spawned(DecisionUnavailable::Transport))?
        .map_err(CliTransportFailure::not_spawned)?;
        if current_sha != authority.restrictions.executable_sha256 {
            return Err(CliTransportFailure::not_spawned(
                DecisionUnavailable::Rejected,
            ));
        }

        let (prompt, request_hash) =
            encode_cli_candidate_prompt(text).map_err(CliTransportFailure::not_spawned)?;

        let admission_budget = remaining_until(deadline)
            .ok_or_else(|| CliTransportFailure::not_spawned(DecisionUnavailable::Expired))?;
        let _permit = self
            .admission_gate
            .acquire_with_cadence(
                SubprocessWorkloadClass::Interactive,
                crate::scheduler::host_backpressure::global_host_backpressure().current_cadence(),
                admission_budget,
            )
            .await
            .map_err(|_| {
                let reason = if remaining_until(deadline).is_none() {
                    DecisionUnavailable::Expired
                } else {
                    DecisionUnavailable::Overloaded
                };
                CliTransportFailure {
                    reason,
                    attempted: false,
                    request_hash: Some(request_hash.clone()),
                    usage: None,
                }
            })?;

        guard
            .checkpoint()
            .await
            .map_err(|reason| CliTransportFailure {
                reason,
                attempted: false,
                request_hash: Some(request_hash.clone()),
                usage: None,
            })?;
        let temp_dir = tempdir().map_err(|_| CliTransportFailure {
            reason: DecisionUnavailable::Transport,
            attempted: false,
            request_hash: Some(request_hash.clone()),
            usage: None,
        })?;

        let started_tokio = tokio::time::Instant::now();
        let total_budget = remaining_until(deadline).ok_or_else(|| CliTransportFailure {
            reason: DecisionUnavailable::Expired,
            attempted: false,
            request_hash: Some(request_hash.clone()),
            usage: None,
        })?;

        let (command, codex_output_path, surface_id, label) = prepare_candidate_command(
            authority.surface,
            executable_path,
            &authority.pinned_model,
            temp_dir.path(),
        )
        .await
        .map_err(|reason| CliTransportFailure {
            reason,
            attempted: false,
            request_hash: Some(request_hash.clone()),
            usage: None,
        })?;

        let exec_budget = remaining_until(deadline).ok_or_else(|| CliTransportFailure {
            reason: DecisionUnavailable::Expired,
            attempted: false,
            request_hash: Some(request_hash.clone()),
            usage: None,
        })?;
        let child = spawn_contained_command(command).map_err(|_| CliTransportFailure {
            reason: DecisionUnavailable::Transport,
            attempted: false,
            request_hash: Some(request_hash.clone()),
            usage: None,
        })?;

        // Process is now live: every exit path from here marks attempted = true.
        let output = write_prompt_and_collect_output_contained(child, &prompt, label, exec_budget)
            .await
            .map_err(|error| CliTransportFailure {
                reason: map_transport_core_error(&error),
                attempted: true,
                request_hash: Some(request_hash.clone()),
                usage: None,
            })?;

        if remaining_until(deadline).is_none() {
            return Err(CliTransportFailure {
                reason: DecisionUnavailable::Expired,
                attempted: true,
                request_hash: Some(request_hash),
                usage: None,
            });
        }
        guard
            .checkpoint()
            .await
            .map_err(|reason| CliTransportFailure {
                reason,
                attempted: true,
                request_hash: Some(request_hash.clone()),
                usage: None,
            })?;

        if !output.status.success() {
            let combined = format!(
                "{}\n{}",
                String::from_utf8_lossy(&output.stderr),
                String::from_utf8_lossy(&output.stdout)
            );
            let reason = classify_nonzero_candidate_exit(surface_id, &combined, &prompt);
            return Err(CliTransportFailure {
                reason,
                attempted: true,
                request_hash: Some(request_hash),
                usage: None,
            });
        }

        let decoded = match authority.surface {
            CliCandidateSurface::CodexCli => {
                let output_path =
                    codex_output_path
                        .as_deref()
                        .ok_or_else(|| CliTransportFailure {
                            reason: DecisionUnavailable::Transport,
                            attempted: true,
                            request_hash: Some(request_hash.clone()),
                            usage: None,
                        })?;
                let rendered = read_bounded_output_file(output_path, started_tokio, total_budget)
                    .await
                    .map_err(|error| CliTransportFailure {
                        reason: map_output_file_core_error(&error),
                        attempted: true,
                        request_hash: Some(request_hash.clone()),
                        usage: None,
                    })?;
                let Some(content) = rendered.filter(|value| !value.trim().is_empty()) else {
                    return Err(CliTransportFailure {
                        reason: DecisionUnavailable::InvalidResponse,
                        attempted: true,
                        request_hash: Some(request_hash),
                        usage: None,
                    });
                };
                decode_codex_candidate_output(content.as_bytes(), text).map_err(|mut failure| {
                    failure.request_hash = Some(request_hash.clone());
                    failure
                })?
            }
            CliCandidateSurface::ClaudeCli => {
                decode_claude_candidate_output(&output.stdout, text, &authority.pinned_model)
                    .map_err(|mut failure| {
                        failure.request_hash = Some(request_hash.clone());
                        failure
                    })?
            }
        };

        if remaining_until(deadline).is_none() {
            return Err(CliTransportFailure {
                reason: DecisionUnavailable::Expired,
                attempted: true,
                request_hash: Some(request_hash),
                usage: decoded.usage,
            });
        }
        guard
            .checkpoint()
            .await
            .map_err(|reason| CliTransportFailure {
                reason,
                attempted: true,
                request_hash: Some(request_hash),
                usage: decoded.usage,
            })?;

        Ok(decoded)
    }
}

pub(crate) fn build_codex_candidate_args(
    workdir: &Path,
    schema_path: &Path,
    output_path: &Path,
    pinned_model: &str,
) -> Vec<std::ffi::OsString> {
    vec![
        "exec".into(),
        "--sandbox".into(),
        "read-only".into(),
        "--ephemeral".into(),
        "--skip-git-repo-check".into(),
        "--color".into(),
        "never".into(),
        "-C".into(),
        workdir.as_os_str().to_owned(),
        "--output-schema".into(),
        schema_path.as_os_str().to_owned(),
        "--output-last-message".into(),
        output_path.as_os_str().to_owned(),
        "--model".into(),
        pinned_model.into(),
        "-".into(),
    ]
}

/// Build strict Claude print-mode args without `--bare` (preserving official OAuth
/// keychain auth without reading credentials) while disabling built-in tools,
/// strict-isolating MCP to an empty config, disabling slash commands/plugins,
/// preventing session persistence, and capping turns to 1.
pub(crate) fn build_claude_candidate_args(
    empty_mcp_path: &Path,
    pinned_model: &str,
) -> Vec<std::ffi::OsString> {
    vec![
        "-p".into(),
        "-".into(),
        "--tools".into(),
        "".into(),
        "--strict-mcp-config".into(),
        "--mcp-config".into(),
        empty_mcp_path.as_os_str().to_owned(),
        "--disable-slash-commands".into(),
        "--no-session-persistence".into(),
        "--max-turns".into(),
        "1".into(),
        "--output-format".into(),
        "json".into(),
        "--json-schema".into(),
        CLI_CANDIDATE_OUTPUT_SCHEMA_JSON.into(),
        "--model".into(),
        pinned_model.into(),
    ]
}

async fn prepare_candidate_command(
    surface: CliCandidateSurface,
    executable_path: &Path,
    pinned_model: &str,
    workdir: &Path,
) -> Result<(Command, Option<PathBuf>, &'static str, &'static str), DecisionUnavailable> {
    let mut command = Command::new(executable_path);
    let (codex_output, surface_id, label) = match surface {
        CliCandidateSurface::CodexCli => {
            let schema_path = workdir.join("candidate.schema.json");
            let output_path = workdir.join("codex-candidate-output.json");
            tokio::fs::write(&schema_path, CLI_CANDIDATE_OUTPUT_SCHEMA_JSON)
                .await
                .map_err(|_| DecisionUnavailable::Transport)?;
            command.args(build_codex_candidate_args(
                workdir,
                &schema_path,
                &output_path,
                pinned_model,
            ));
            (
                Some(output_path),
                CODEX_ONESHOT_SURFACE_ID,
                "Codex CLI candidate",
            )
        }
        CliCandidateSurface::ClaudeCli => {
            let empty_mcp_path = workdir.join("empty-mcp.json");
            tokio::fs::write(&empty_mcp_path, r#"{"mcpServers":{}}"#)
                .await
                .map_err(|_| DecisionUnavailable::Transport)?;
            command.args(build_claude_candidate_args(&empty_mcp_path, pinned_model));
            disable_claude_attachments(&mut command);
            (None, CLAUDE_ONESHOT_SURFACE_ID, "Claude CLI candidate")
        }
    };
    command
        .current_dir(workdir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    Ok((command, codex_output, surface_id, label))
}

fn remaining_until(deadline: Instant) -> Option<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|duration| !duration.is_zero())
}

fn default_pinned_model(surface: CliCandidateSurface) -> &'static str {
    match surface {
        CliCandidateSurface::CodexCli => "gpt-6.2-sol",
        CliCandidateSurface::ClaudeCli => "claude-sonnet-5",
    }
}

fn unverified_restrictions(
    version_reference: String,
    executable_sha256: String,
) -> CliRestrictionEvidence {
    CliRestrictionEvidence {
        version_reference,
        executable_sha256,
        built_in_tools_disabled: false,
        mcp_disabled: false,
        plugins_disabled: false,
        hooks_disabled: false,
        managed_policy_compatible: false,
        internal_retry_disabled: false,
        model_fallback_disabled: false,
    }
}

fn executable_display_reference(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|os| os.to_string_lossy().into_owned())
        .filter(|s| cli_reference_valid(s))
        .unwrap_or_else(|| "official-cli".into());
    name
}

pub(crate) fn hash_regular_executable(path: &Path) -> Result<String, DecisionUnavailable> {
    hash_regular_executable_capped(path, MAX_CLI_BINARY_HASH_BYTES)
}

pub(crate) fn hash_regular_executable_capped(
    path: &Path,
    max_bytes: u64,
) -> Result<String, DecisionUnavailable> {
    let metadata = std::fs::symlink_metadata(path).map_err(|_| DecisionUnavailable::Transport)?;
    if !metadata.file_type().is_file() {
        return Err(DecisionUnavailable::Rejected);
    }
    let file = std::fs::File::open(path).map_err(|_| DecisionUnavailable::Transport)?;
    let mut bytes = Vec::new();
    file.take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| DecisionUnavailable::Transport)?;
    if bytes.is_empty() || bytes.len() as u64 > max_bytes {
        return Err(DecisionUnavailable::Rejected);
    }
    Ok(format!("sha256:{}", digest_bytes(&bytes)))
}

async fn probe_cli_version(executable_path: &Path) -> Result<String, DecisionUnavailable> {
    let mut command = Command::new(executable_path);
    command
        .arg("--version")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = spawn_contained_command(command).map_err(|_| DecisionUnavailable::Transport)?;
    let output = write_prompt_and_collect_output_contained(
        child,
        "",
        "CLI version probe",
        Duration::from_secs(CLI_AUTH_PROBE_TIMEOUT_SECS),
    )
    .await
    .map_err(|error| map_transport_core_error(&error))?;
    if !output.status.success() {
        return Err(DecisionUnavailable::Rejected);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let first_line = stdout
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let sanitized = sanitize_subprocess_error_output(first_line);
    if !cli_reference_valid(&sanitized) {
        return Err(DecisionUnavailable::Rejected);
    }
    Ok(sanitized)
}

async fn probe_cli_account_mode(
    surface: CliCandidateSurface,
    executable_path: &Path,
) -> CliAccountMode {
    match surface {
        CliCandidateSurface::CodexCli => {
            let path = executable_path.to_path_buf();
            let Ok(probed) = tokio::task::spawn_blocking(move || {
                probe_cli_surface(DetectedSubprocessCli {
                    surface_id: CODEX_APP_SERVER_SURFACE_ID.to_owned(),
                    executable_path: path,
                })
            })
            .await
            else {
                return CliAccountMode::Unknown;
            };
            classify_codex_probed_account_mode(probed.auth_status, probed.auth_detail.as_deref())
        }
        CliCandidateSurface::ClaudeCli => {
            probe_claude_candidate_account_mode(executable_path).await
        }
    }
}

pub(crate) fn classify_codex_probed_account_mode(
    status: SubprocessCliAuthStatus,
    detail: Option<&str>,
) -> CliAccountMode {
    match (status, detail) {
        (SubprocessCliAuthStatus::Authenticated, Some("cli_authenticated_chatgpt")) => {
            CliAccountMode::VerifiedSubscription
        }
        (SubprocessCliAuthStatus::Authenticated, Some("cli_authenticated_apikey")) => {
            CliAccountMode::AuthenticatedMeteredApiKey
        }
        (SubprocessCliAuthStatus::Authenticated, _) => CliAccountMode::AuthenticatedUnknownBilling,
        (
            SubprocessCliAuthStatus::Unauthenticated
            | SubprocessCliAuthStatus::InteractiveRequired
            | SubprocessCliAuthStatus::StaleSession,
            _,
        ) => CliAccountMode::Unauthenticated,
        (SubprocessCliAuthStatus::Unsupported, _) => CliAccountMode::Unavailable,
        (SubprocessCliAuthStatus::Unknown, _) => CliAccountMode::Unknown,
    }
}

async fn probe_claude_candidate_account_mode(executable_path: &Path) -> CliAccountMode {
    let mut command = Command::new(executable_path);
    command
        .arg("auth")
        .arg("status")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let Ok(child) = spawn_contained_command(command) else {
        return CliAccountMode::Unavailable;
    };
    let Ok(output) = write_prompt_and_collect_output_contained(
        child,
        "",
        "Claude auth status probe",
        Duration::from_secs(CLI_AUTH_PROBE_TIMEOUT_SECS),
    )
    .await
    else {
        return CliAccountMode::Unknown;
    };
    if !output.status.success() {
        return classify_claude_auth_probe_stderr(&String::from_utf8_lossy(&output.stderr));
    }
    let Ok(stdout) = std::str::from_utf8(&output.stdout) else {
        return CliAccountMode::Unknown;
    };
    classify_claude_auth_status_json(stdout)
}

pub(crate) fn classify_claude_auth_probe_stderr(raw_stderr: &str) -> CliAccountMode {
    let stderr = raw_stderr.to_ascii_lowercase();
    if stderr.contains("not logged in")
        || stderr.contains("login required")
        || stderr.contains("not authenticated")
    {
        CliAccountMode::Unauthenticated
    } else {
        CliAccountMode::Unknown
    }
}

/// Classify `claude auth status` JSON without assuming `loggedIn: true` proves
/// included-subscription billing. API-key sources and third-party cloud routes
/// are separated from verified first-party subscription tiers.
pub(crate) fn classify_claude_auth_status_json(raw: &str) -> CliAccountMode {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw.trim()) else {
        return CliAccountMode::Unknown;
    };
    let Some(object) = value.as_object() else {
        return CliAccountMode::Unknown;
    };
    match object.get("loggedIn").and_then(serde_json::Value::as_bool) {
        Some(false) => return CliAccountMode::Unauthenticated,
        Some(true) => {}
        None => return CliAccountMode::Unknown,
    }

    let api_provider = object
        .get("apiProvider")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("firstParty");
    if matches!(api_provider, "bedrock" | "vertex" | "foundry") {
        return CliAccountMode::Unavailable;
    }

    let api_key_source = object
        .get("apiKeySource")
        .and_then(serde_json::Value::as_str)
        .map(str::trim);
    if api_key_source
        .is_some_and(|source| !source.is_empty() && !source.eq_ignore_ascii_case("none"))
    {
        return CliAccountMode::AuthenticatedMeteredApiKey;
    }

    let auth_method = object
        .get("authMethod")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let billing_mode = object
        .get("billingMode")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if matches!(
        auth_method,
        "api_key" | "apiKey" | "apikey" | "console" | "console_api_key"
    ) || matches!(billing_mode, "api" | "api_key" | "metered")
    {
        return CliAccountMode::AuthenticatedMeteredApiKey;
    }

    let subscription_type = object
        .get("subscriptionType")
        .and_then(serde_json::Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let verified_oauth = matches!(auth_method, "claude.ai" | "oauth");
    let verified_tier = matches!(
        subscription_type.as_str(),
        "pro" | "max" | "team" | "enterprise"
    );
    if verified_oauth && verified_tier && api_provider == "firstParty" {
        CliAccountMode::VerifiedSubscription
    } else {
        CliAccountMode::AuthenticatedUnknownBilling
    }
}

pub(crate) fn classify_nonzero_candidate_exit(
    surface_id: &str,
    combined_output: &str,
    prompt: &str,
) -> DecisionUnavailable {
    let lowered = combined_output.to_ascii_lowercase();
    if lowered.contains("429") || lowered.contains("usage limit") {
        return DecisionUnavailable::RateLimited;
    }
    match classify_subprocess_error_with_redactions(
        SubprocessKind::Llm,
        surface_id,
        combined_output,
        &[prompt],
    ) {
        CoreError::Auth { .. } => DecisionUnavailable::Unauthorized,
        CoreError::RateLimit { .. } => DecisionUnavailable::RateLimited,
        CoreError::Network { .. } => DecisionUnavailable::Transport,
        _ => DecisionUnavailable::Rejected,
    }
}

fn map_transport_core_error(error: &CoreError) -> DecisionUnavailable {
    match error {
        CoreError::RequestTimeout { .. } => DecisionUnavailable::Timeout,
        CoreError::Internal { message, .. } if message.contains("stdin byte limit exceeded") => {
            DecisionUnavailable::InvalidInput
        }
        CoreError::Internal { message, .. } if message.contains("byte limit exceeded") => {
            DecisionUnavailable::ResponseTooLarge
        }
        _ => DecisionUnavailable::Transport,
    }
}

fn map_output_file_core_error(error: &CoreError) -> DecisionUnavailable {
    match error {
        CoreError::RequestTimeout { .. } => DecisionUnavailable::Timeout,
        CoreError::Internal { message, .. } if message.contains("byte limit exceeded") => {
            DecisionUnavailable::ResponseTooLarge
        }
        _ => DecisionUnavailable::InvalidResponse,
    }
}

#[cfg(test)]
#[path = "candidate_cli_tests.rs"]
mod tests;
