//! Cross-platform fake-ACP integration tests for `maekon_network::acp::discovery`
//! (ADR-036, #14130).
//!
//! Compiles a tiny owned zero-dependency Rust executable once via `rustc` and
//! verifies `initialize` -> `session/new` -> bounded `session/close` + child
//! process-tree reap on success, auth rejection, and malformed payloads.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use maekon_core::error::CoreError;
use maekon_core::ports::acp_discovery::DEFAULT_ACP_DISCOVERY_SURFACE_ID;
use maekon_network::acp::{
    discover_acp_surface, discover_acp_surface_transport, AcpClientInfo, AcpTransportError,
};
use tempfile::TempDir;
use tokio::process::Command;

struct FakeAcpDiscoveryFixture {
    _dir: TempDir,
    binary: PathBuf,
}

static FAKE_ACP_DISCOVERY_FIXTURE: OnceLock<FakeAcpDiscoveryFixture> = OnceLock::new();

fn fake_acp_discovery_binary() -> &'static Path {
    let fixture = FAKE_ACP_DISCOVERY_FIXTURE.get_or_init(compile_fake_acp_discovery_fixture);
    fixture.binary.as_path()
}

fn compile_fake_acp_discovery_fixture() -> FakeAcpDiscoveryFixture {
    let dir = tempfile::tempdir().expect("create temp dir for fake ACP discovery binary");
    let source = dir.path().join("fake_acp_discovery.rs");
    let binary = dir.path().join(if cfg!(windows) {
        "fake_acp_discovery.exe"
    } else {
        "fake_acp_discovery"
    });

    std::fs::write(
        &source,
        r#"
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};

fn append_log(path: &str, line: &str) {
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{line}");
    }
}

fn extract_json_id(line: &str) -> String {
    let Some(pos) = line.find("\"id\":") else {
        return "null".to_string();
    };
    let rest = line[pos + 5..].trim_start();
    if let Some(after_quote) = rest.strip_prefix('"') {
        if let Some(end) = after_quote.find('"') {
            return format!("\"{}\"", &after_quote[..end]);
        }
    }
    let digits: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '-')
        .collect();
    if digits.is_empty() {
        "null".to_string()
    } else {
        digits
    }
}

fn main() {
    let mode = std::env::var("MAEKON_ACP_DISC_MODE").unwrap_or_else(|_| "ok".to_string());
    let log_file = std::env::var("MAEKON_ACP_DISC_LOG").ok();
    if let Ok(pid_file) = std::env::var("MAEKON_ACP_DISC_PID_FILE") {
        std::fs::write(pid_file, std::process::id().to_string()).expect("write pid");
    }

    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let mut stdout = std::io::stdout();
    let mut line = String::new();

    loop {
        line.clear();
        let read = reader.read_line(&mut line).expect("read stdin");
        if read == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(ref path) = log_file {
            append_log(path, trimmed);
        }

        let id = extract_json_id(trimmed);
        if trimmed.contains("\"method\":\"initialize\"") {
            writeln!(
                stdout,
                "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"protocolVersion\":1,\"agentInfo\":{{\"name\":\"Antigravity ACP Fake\",\"version\":\"1.5.23\"}},\"agentCapabilities\":{{\"promptCapabilities\":{{\"image\":true}}}},\"authMethods\":[{{\"id\":\"oauth-personal\",\"name\":\"Log in with Google\"}}]}}}}"
            )
            .expect("write initialize");
            stdout.flush().expect("flush");
        } else if trimmed.contains("\"method\":\"session/new\"") {
            if mode == "auth_error" {
                writeln!(
                    stdout,
                    "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"error\":{{\"code\":-32000,\"message\":\"Authentication required\"}}}}"
                )
                .expect("write auth error");
                stdout.flush().expect("flush");
                continue;
            }
            if mode == "missing_session_id" {
                writeln!(
                    stdout,
                    "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"models\":{{\"availableModels\":[]}}}}}}"
                )
                .expect("write missing sessionId");
                stdout.flush().expect("flush");
                continue;
            }
            writeln!(
                stdout,
                "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"sessionId\":\"sess-disc-1\",\"models\":{{\"currentModelId\":\"gemini-4-neon-high\",\"availableModels\":[{{\"modelId\":\"gemini-4-neon-high\",\"name\":\"Gemini 4 Neon (High)\"}},{{\"modelId\":\"claude-opus-5-5-medium\",\"name\":\"Claude Opus 5.5 (Medium)\"}}]}},\"modes\":{{\"currentModeId\":\"default\",\"availableModes\":[{{\"id\":\"default\",\"name\":\"Default\",\"description\":\"Ask before edits.\"}},{{\"id\":\"plan\",\"name\":\"Plan\",\"description\":\"Plan first.\"}}]}},\"configOptions\":[{{\"id\":\"model\",\"name\":\"Model\",\"category\":\"model\",\"currentValue\":\"gemini-4-neon\",\"options\":[{{\"value\":\"gemini-4-neon\",\"name\":\"Gemini 4 Neon\"}}]}},{{\"id\":\"thought_level\",\"name\":\"Thinking Level\",\"category\":\"thought_level\",\"currentValue\":\"high\",\"options\":[{{\"value\":\"low\",\"name\":\"Low\"}},{{\"value\":\"high\",\"name\":\"High\"}}]}}]}}}}"
            )
            .expect("write session/new");
            stdout.flush().expect("flush");
        } else if trimmed.contains("\"method\":\"session/close\"") {
            writeln!(
                stdout,
                "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{}}}}"
            )
            .expect("write session/close");
            stdout.flush().expect("flush");
        }
    }
}
"#,
    )
    .expect("write fake ACP discovery source");

    let compiler = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let status = std::process::Command::new(compiler)
        .arg(&source)
        .arg("-o")
        .arg(&binary)
        .status()
        .expect("compile fake ACP discovery fixture");
    assert!(status.success(), "fake ACP discovery fixture must compile");

    FakeAcpDiscoveryFixture { _dir: dir, binary }
}

fn test_client_info() -> AcpClientInfo {
    AcpClientInfo {
        name: "maekon".to_string(),
        title: "Maekon".to_string(),
        version: "0.0.1-test".to_string(),
    }
}

fn is_pid_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // SAFETY: `kill(pid, 0)` checks process existence without delivering a signal.
        unsafe { libc::kill(pid as i32, 0) == 0 }
    }

    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };

        // SAFETY: OpenProcess/GetExitCodeProcess/CloseHandle query exit status without mutation.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return false;
            }
            let mut exit_code: u32 = 0;
            let ok = GetExitCodeProcess(handle, &mut exit_code);
            CloseHandle(handle);
            ok != 0 && exit_code == STILL_ACTIVE as u32
        }
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = pid;
        false
    }
}

async fn wait_for_pid_exit(pid: u32, timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if !is_pid_alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    !is_pid_alive(pid)
}

#[tokio::test]
async fn acp_discovery_extracts_metadata_closes_session_and_reaps_child() {
    let temp = tempfile::tempdir().expect("tempdir");
    let log_file = temp.path().join("requests.jsonl");
    let pid_file = temp.path().join("server.pid");

    let mut command = Command::new(fake_acp_discovery_binary());
    command
        .env("MAEKON_ACP_DISC_MODE", "ok")
        .env("MAEKON_ACP_DISC_LOG", &log_file)
        .env("MAEKON_ACP_DISC_PID_FILE", &pid_file);

    let discovery = discover_acp_surface(
        DEFAULT_ACP_DISCOVERY_SURFACE_ID,
        command,
        &test_client_info(),
        &temp.path().to_string_lossy(),
        Duration::from_secs(5),
    )
    .await
    .expect("ACP discovery must succeed");

    assert_eq!(discovery.surface_id, DEFAULT_ACP_DISCOVERY_SURFACE_ID);
    assert_eq!(discovery.protocol_version, Some(1));
    assert_eq!(
        discovery.agent_name.as_deref(),
        Some("Antigravity ACP Fake")
    );
    assert_eq!(discovery.agent_version.as_deref(), Some("1.5.23"));
    assert!(discovery.supports_image_prompts);
    assert_eq!(
        discovery.current_model_id.as_deref(),
        Some("gemini-4-neon-high")
    );
    assert_eq!(discovery.available_models.len(), 2);
    assert_eq!(
        discovery.available_models[1].model_id,
        "claude-opus-5-5-medium"
    );
    assert_eq!(discovery.current_mode_id.as_deref(), Some("default"));
    assert_eq!(discovery.available_modes.len(), 2);
    assert_eq!(discovery.config_options.len(), 2);
    assert_eq!(discovery.config_options[1].id, "thought_level");
    assert_eq!(
        discovery.config_options[1].current_value.as_deref(),
        Some("high")
    );

    let logged = std::fs::read_to_string(&log_file).expect("request log must exist");
    assert!(
        logged.contains("\"method\":\"session/close\"") && logged.contains("\"sess-disc-1\""),
        "discovery must send session/close for the ephemeral session: {logged}"
    );

    let pid: u32 = std::fs::read_to_string(&pid_file)
        .expect("pid file must exist")
        .trim()
        .parse()
        .expect("pid must be numeric");
    assert!(
        wait_for_pid_exit(pid, Duration::from_secs(3)).await,
        "discovery child process (pid {pid}) must be reaped before returning"
    );
}

#[tokio::test]
async fn acp_discovery_maps_session_new_auth_error_and_reaps_child() {
    let temp = tempfile::tempdir().expect("tempdir");
    let pid_file = temp.path().join("server.pid");

    let mut command = Command::new(fake_acp_discovery_binary());
    command
        .env("MAEKON_ACP_DISC_MODE", "auth_error")
        .env("MAEKON_ACP_DISC_PID_FILE", &pid_file);

    let err = discover_acp_surface(
        DEFAULT_ACP_DISCOVERY_SURFACE_ID,
        command,
        &test_client_info(),
        &temp.path().to_string_lossy(),
        Duration::from_secs(5),
    )
    .await
    .expect_err("auth error on session/new must fail discovery");

    match err {
        CoreError::Auth { message, .. } => {
            assert!(
                message.contains("Authentication required"),
                "expected auth error detail, got {message}"
            );
        }
        other => panic!("expected CoreError::Auth, got {other:?}"),
    }

    let pid: u32 = std::fs::read_to_string(&pid_file)
        .expect("pid file must exist")
        .trim()
        .parse()
        .expect("pid must be numeric");
    assert!(
        wait_for_pid_exit(pid, Duration::from_secs(3)).await,
        "child process (pid {pid}) must be reaped after auth error"
    );
}

#[tokio::test]
async fn acp_discovery_transport_rejects_missing_session_id() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut command = Command::new(fake_acp_discovery_binary());
    command.env("MAEKON_ACP_DISC_MODE", "missing_session_id");

    let err = discover_acp_surface_transport(
        DEFAULT_ACP_DISCOVERY_SURFACE_ID,
        command,
        &test_client_info(),
        &temp.path().to_string_lossy(),
        Duration::from_secs(5),
    )
    .await
    .expect_err("missing sessionId must fail closed");

    match err {
        AcpTransportError::Closed(msg) => assert!(msg.contains("sessionId")),
        other => panic!("expected AcpTransportError::Closed, got {other:?}"),
    }
}
