//! ACP `initialize` + `session/new` authentication and readiness probe
//! (ADR-036, #14124, #14130).
//!
//! Spawns the configured ACP stdio binary (e.g. `agy acp --stdio`), runs a
//! bounded `initialize` -> `session/new` (in an ephemeral empty temp directory)
//! -> best-effort `session/close` handshake via
//! [`maekon_network::acp::discover_acp_surface_transport`], maps the result to
//! [`SubprocessCliAuthStatus`], and drops the [`AcpProcess`] immediately so
//! Unix process groups and Windows Job Objects reap the entire process tree.
//!
//! Probing through `session/new` is required because ACP servers commonly
//! succeed on `initialize` (returning `authMethods`) even before login and
//! enforce authentication on `session/new`. Clean Windows 11 26100 Hyper-V
//! Sandbox verification (`agy 1.5.23`, #14137) confirmed that unauthenticated
//! `initialize` succeeds without spawning a browser and `session/new` returns
//! JSON-RPC 2.0 `code: -32000`, `message: "Authentication required"` (matched
//! below as [`SubprocessCliAuthStatus::Unauthenticated`]); unrecognized
//! transport or RPC errors degrade honestly to
//! [`SubprocessCliAuthStatus::Unknown`].

use std::path::Path;

#[cfg(feature = "analysis")]
use std::time::Duration;

#[cfg(feature = "analysis")]
use maekon_core::ports::acp_discovery::DEFAULT_ACP_DISCOVERY_SURFACE_ID;
#[cfg(feature = "analysis")]
use maekon_network::acp::{discover_acp_surface_transport, AcpClientInfo, AcpTransportError};

use super::SubprocessCliAuthStatus;
#[cfg(feature = "analysis")]
use super::CLI_APP_SERVER_AUTH_PROBE_TIMEOUT_SECS;

/// Sync probe for ACP stdio surfaces: runs a bounded `initialize` handshake on
/// a dedicated current-thread Tokio runtime (safe from sync and async callers),
/// or degrades cleanly to `Unknown` when built without the `analysis` feature.
pub(super) fn probe_acp_initialize(
    executable_path: &Path,
    args: &[String],
) -> (SubprocessCliAuthStatus, Option<String>) {
    #[cfg(feature = "analysis")]
    {
        block_on_acp_initialize(
            executable_path,
            args,
            Duration::from_secs(CLI_APP_SERVER_AUTH_PROBE_TIMEOUT_SECS),
        )
    }

    #[cfg(not(feature = "analysis"))]
    {
        let _ = (executable_path, args);
        (
            SubprocessCliAuthStatus::Unknown,
            Some("acp_initialize_unavailable_no_analysis_feature".to_string()),
        )
    }
}

#[cfg(feature = "analysis")]
fn block_on_acp_initialize(
    executable_path: &Path,
    args: &[String],
    timeout: Duration,
) -> (SubprocessCliAuthStatus, Option<String>) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            return (
                SubprocessCliAuthStatus::Unknown,
                Some(format!("acp_initialize_runtime_error:{err}")),
            );
        }
    };

    let temp_cwd = match tempfile::tempdir() {
        Ok(dir) => dir,
        Err(err) => {
            return (
                SubprocessCliAuthStatus::Unknown,
                Some(format!("acp_initialize_tempdir_error:{err}")),
            );
        }
    };
    let cwd = temp_cwd.path().to_string_lossy().to_string();
    let executable_path = executable_path.to_path_buf();
    let args = args.to_vec();

    let status = runtime.block_on(async move {
        let mut command = tokio::process::Command::new(&executable_path);
        command.args(&args);
        let client_info = AcpClientInfo {
            name: "maekon".to_string(),
            title: "Maekon".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
        };
        let attempt = discover_acp_surface_transport(
            DEFAULT_ACP_DISCOVERY_SURFACE_ID,
            command,
            &client_info,
            &cwd,
            timeout,
        )
        .await;
        match attempt {
            Ok(discovery) => classify_acp_initialize_protocol(discovery.protocol_version),
            Err(err) => classify_acp_initialize_error(&err),
        }
    });
    drop(temp_cwd);
    status
}

/// Classify a successful ACP `initialize` handshake by its reported
/// `protocolVersion`. Agent version strings are inform-only and never gate.
#[cfg(any(feature = "analysis", test))]
pub(super) fn classify_acp_initialize_protocol(
    protocol_version: Option<u64>,
) -> (SubprocessCliAuthStatus, Option<String>) {
    if protocol_version.is_some_and(|version| version >= 1) {
        (
            SubprocessCliAuthStatus::Authenticated,
            Some("cli_acp_initialized".to_string()),
        )
    } else {
        (
            SubprocessCliAuthStatus::Unknown,
            Some("acp_initialize_missing_protocol_version".to_string()),
        )
    }
}

#[cfg(any(feature = "analysis", test))]
const ACP_AUTH_ERROR_MARKERS: [&str; 5] = [
    "unauthenticated",
    "authentication required",
    "not authenticated",
    "unauthorized",
    "login required",
];

/// Classify an ACP `initialize` JSON-RPC error code and message.
#[cfg(any(feature = "analysis", test))]
pub(super) fn classify_acp_rpc_error_status(
    code: i64,
    message: &str,
) -> (SubprocessCliAuthStatus, Option<String>) {
    let lower = message.to_ascii_lowercase();
    if ACP_AUTH_ERROR_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
    {
        (
            SubprocessCliAuthStatus::Unauthenticated,
            Some("cli_acp_auth_required".to_string()),
        )
    } else {
        (
            SubprocessCliAuthStatus::Unknown,
            Some(format!("acp_initialize_rpc_error:{code}")),
        )
    }
}

#[cfg(feature = "analysis")]
fn classify_acp_initialize_error(
    err: &AcpTransportError,
) -> (SubprocessCliAuthStatus, Option<String>) {
    match err {
        AcpTransportError::Rpc(rpc) => classify_acp_rpc_error_status(rpc.code, &rpc.message),
        AcpTransportError::Timeout { timeout_ms } => (
            SubprocessCliAuthStatus::Unknown,
            Some(format!("acp_initialize_timeout:{timeout_ms}ms")),
        ),
        AcpTransportError::Closed(_) | AcpTransportError::Io(_) => (
            SubprocessCliAuthStatus::Unknown,
            Some("acp_initialize_transport_error".to_string()),
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        classify_acp_initialize_protocol, classify_acp_rpc_error_status, probe_acp_initialize,
        SubprocessCliAuthStatus,
    };

    #[test]
    fn classify_acp_initialize_protocol_requires_version_at_least_one() {
        assert_eq!(
            classify_acp_initialize_protocol(Some(1)),
            (
                SubprocessCliAuthStatus::Authenticated,
                Some("cli_acp_initialized".to_string())
            )
        );
        assert_eq!(
            classify_acp_initialize_protocol(Some(2)),
            (
                SubprocessCliAuthStatus::Authenticated,
                Some("cli_acp_initialized".to_string())
            )
        );
        assert_eq!(
            classify_acp_initialize_protocol(Some(0)),
            (
                SubprocessCliAuthStatus::Unknown,
                Some("acp_initialize_missing_protocol_version".to_string())
            )
        );
        assert_eq!(
            classify_acp_initialize_protocol(None),
            (
                SubprocessCliAuthStatus::Unknown,
                Some("acp_initialize_missing_protocol_version".to_string())
            )
        );
    }

    #[test]
    fn classify_acp_rpc_error_distinguishes_unauthenticated_and_unknown() {
        assert_eq!(
            classify_acp_rpc_error_status(-32000, "Authentication required"),
            (
                SubprocessCliAuthStatus::Unauthenticated,
                Some("cli_acp_auth_required".to_string())
            )
        );
        assert_eq!(
            classify_acp_rpc_error_status(-32000, "User is UNAUTHENTICATED"),
            (
                SubprocessCliAuthStatus::Unauthenticated,
                Some("cli_acp_auth_required".to_string())
            )
        );
        assert_eq!(
            classify_acp_rpc_error_status(-32601, "method not found"),
            (
                SubprocessCliAuthStatus::Unknown,
                Some("acp_initialize_rpc_error:-32601".to_string())
            )
        );
    }

    #[test]
    fn probe_acp_initialize_degrades_to_unknown_on_missing_binary() {
        let missing = Path::new("definitely_nonexistent_acp_binary_maekon_test");
        let (status, detail) = probe_acp_initialize(missing, &[]);
        assert_eq!(status, SubprocessCliAuthStatus::Unknown);
        #[cfg(feature = "analysis")]
        assert_eq!(detail.as_deref(), Some("acp_initialize_transport_error"));
        #[cfg(not(feature = "analysis"))]
        assert_eq!(
            detail.as_deref(),
            Some("acp_initialize_unavailable_no_analysis_feature")
        );
    }

    #[cfg(feature = "analysis")]
    #[test]
    fn classify_acp_initialize_error_maps_rpc_timeout_and_io() {
        use maekon_network::acp::{AcpRpcError, AcpTransportError};

        use super::classify_acp_initialize_error;

        let auth = classify_acp_initialize_error(&AcpTransportError::Rpc(AcpRpcError {
            code: -32000,
            message: "login required".to_string(),
            data: None,
        }));
        assert_eq!(auth.0, SubprocessCliAuthStatus::Unauthenticated);

        let timeout =
            classify_acp_initialize_error(&AcpTransportError::Timeout { timeout_ms: 8000 });
        assert_eq!(
            timeout,
            (
                SubprocessCliAuthStatus::Unknown,
                Some("acp_initialize_timeout:8000ms".to_string())
            )
        );

        let closed = classify_acp_initialize_error(&AcpTransportError::Closed("eof".to_string()));
        assert_eq!(
            closed,
            (
                SubprocessCliAuthStatus::Unknown,
                Some("acp_initialize_transport_error".to_string())
            )
        );
    }
}
