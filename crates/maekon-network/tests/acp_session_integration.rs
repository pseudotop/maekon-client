//! Cross-platform fake-ACP integration tests for `maekon_network::acp::AcpSession`
//! (ADR-036, #14124).

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use maekon_core::codex_approval::CodexApprovalDecider;
use maekon_core::error::CoreError;
use maekon_core::error_codes::{NetworkCode, ValidationCode};
use maekon_core::models::ai_session::{
    MessageRole, OutboundMessage, SessionMessage, SessionState, ToolUseStatus,
};
use maekon_core::models::audit::{AuditEntry, AuditLevel, AuditStats, AuditStatus};
use maekon_core::ports::audit_log::AuditLogPort;
use maekon_core::ports::codex_approval::{
    ApprovalPolicyPort, DefaultDenyUiHook, PolicyVerdict, UiApprovalContext, UiApprovalHook,
};
use maekon_core::ports::conversation_session::ConversationSession;
use maekon_network::acp::{AcpClientInfo, AcpSession, AcpSessionConfig};
use tempfile::TempDir;
use tokio::process::Command;
use tokio::sync::oneshot;

struct FakeAcpSessionFixture {
    _dir: TempDir,
    binary: PathBuf,
}

static FAKE_ACP_SESSION_FIXTURE: OnceLock<FakeAcpSessionFixture> = OnceLock::new();

fn fake_acp_session_binary() -> &'static Path {
    FAKE_ACP_SESSION_FIXTURE
        .get_or_init(compile_fake_acp_session_fixture)
        .binary
        .as_path()
}

fn compile_fake_acp_session_fixture() -> FakeAcpSessionFixture {
    let dir = tempfile::tempdir().expect("create temp dir for fake ACP session server");
    let source = dir.path().join("fake_acp_session_server.rs");
    let binary = dir.path().join(if cfg!(windows) {
        "fake_acp_session.exe"
    } else {
        "fake_acp_session"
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
    let mode = std::env::var("MAEKON_ACP_SESSION_MODE").unwrap_or_else(|_| "stream".to_string());
    let req_log = std::env::var("MAEKON_ACP_SESSION_LOG").ok();
    let pid_file = std::env::var("MAEKON_ACP_SESSION_PID_FILE").ok();
    if let Some(ref path) = pid_file {
        std::fs::write(path, std::process::id().to_string()).expect("write server pid");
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
        if let Some(ref log_path) = req_log {
            append_log(log_path, trimmed);
        }

        let id = extract_json_id(trimmed);
        if trimmed.contains("\"method\":\"initialize\"") {
            writeln!(
                stdout,
                "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"protocolVersion\":1,\"agentInfo\":{{\"name\":\"antigravity-fake\",\"version\":\"1.5.24\"}},\"agentCapabilities\":{{\"promptCapabilities\":{{\"image\":true}}}},\"authMethods\":[]}}}}"
            )
            .expect("write initialize");
            stdout.flush().expect("flush");
        } else if trimmed.contains("\"method\":\"session/new\"") {
            writeln!(
                stdout,
                "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"sessionId\":\"sess_acp_live_1\",\"models\":{{\"currentModelId\":\"gemini-4-neon\"}},\"modes\":{{\"currentModeId\":\"default\"}}}}}}"
            )
            .expect("write session/new");
            stdout.flush().expect("flush");
        } else if trimmed.contains("\"method\":\"session/set_config_option\"") {
            writeln!(
                stdout,
                "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"configOptions\":[]}}}}"
            )
            .expect("write set_config_option");
            stdout.flush().expect("flush");
        } else if trimmed.contains("\"method\":\"session/close\"") {
            writeln!(
                stdout,
                "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{}}}}"
            )
            .expect("write session/close");
            stdout.flush().expect("flush");
        } else if trimmed.contains("\"method\":\"session/prompt\"") {
            if mode == "rate_limit" {
                writeln!(
                    stdout,
                    "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"error\":{{\"code\":429,\"message\":\"Rate limit exceeded\",\"data\":{{\"retryAfterSecs\":25}}}}}}"
                )
                .expect("write 429 error");
                stdout.flush().expect("flush");
                continue;
            }
            if mode == "stall" {
                continue;
            }
            if mode == "wait_cancel" {
                writeln!(
                    stdout,
                    "{{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{{\"sessionId\":\"sess_acp_live_1\",\"update\":{{\"sessionUpdate\":\"agent_thought_chunk\",\"content\":{{\"type\":\"text\",\"text\":\"working\"}}}}}}}}"
                )
                .expect("write thought");
                stdout.flush().expect("flush");

                let mut cancel_line = String::new();
                let n = reader.read_line(&mut cancel_line).expect("read cancel");
                assert!(n > 0, "expected session/cancel notification");
                if let Some(ref log_path) = req_log {
                    append_log(log_path, cancel_line.trim());
                }
                writeln!(
                    stdout,
                    "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"stopReason\":\"cancelled\"}}}}"
                )
                .expect("write cancelled prompt result");
                stdout.flush().expect("flush");
                continue;
            }
            if mode == "permission" {
                writeln!(
                    stdout,
                    "{{\"jsonrpc\":\"2.0\",\"id\":\"1\",\"method\":\"session/request_permission\",\"params\":{{\"sessionId\":\"sess_acp_live_1\",\"toolCall\":{{\"title\":\"run_command\",\"rawInput\":{{\"CommandLine\":\"echo ok\"}}}},\"options\":[{{\"optionId\":\"allow_always_id\",\"kind\":\"allow_always\"}},{{\"optionId\":\"allow_once_id\",\"kind\":\"allow_once\"}},{{\"optionId\":\"reject_once_id\",\"kind\":\"reject_once\"}}]}}}}"
                )
                .expect("write permission request");
                stdout.flush().expect("flush");

                let mut reply = String::new();
                let n = reader.read_line(&mut reply).expect("read permission reply");
                assert!(n > 0, "expected permission reply");
                if let Some(ref log_path) = req_log {
                    append_log(log_path, reply.trim());
                }

                writeln!(
                    stdout,
                    "{{\"jsonrpc\":\"2.0\",\"id\":\"99\",\"method\":\"client/unsupported_probe\",\"params\":{{}}}}"
                )
                .expect("write unknown reverse request");
                stdout.flush().expect("flush");

                let mut err_reply = String::new();
                let n2 = reader.read_line(&mut err_reply).expect("read unknown reply");
                assert!(n2 > 0, "expected unknown reverse request reply");
                if let Some(ref log_path) = req_log {
                    append_log(log_path, err_reply.trim());
                }
            }

            writeln!(
                stdout,
                "{{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{{\"sessionId\":\"sess_acp_live_1\",\"update\":{{\"sessionUpdate\":\"agent_thought_chunk\",\"content\":{{\"type\":\"text\",\"text\":\"step 1\"}}}}}}}}"
            )
            .expect("write thought");
            writeln!(
                stdout,
                "{{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{{\"sessionId\":\"sess_acp_live_1\",\"update\":{{\"sessionUpdate\":\"tool_call\",\"title\":\"read_workspace\",\"status\":\"in_progress\"}}}}}}"
            )
            .expect("write tool_call");
            writeln!(
                stdout,
                "{{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{{\"sessionId\":\"sess_acp_live_1\",\"update\":{{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{{\"type\":\"text\",\"text\":\"Hello ACP\"}}}}}}}}"
            )
            .expect("write text");
            writeln!(
                stdout,
                "{{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{{\"sessionId\":\"sess_acp_live_1\",\"update\":{{\"sessionUpdate\":\"usage_update\",\"inputTokens\":11,\"outputTokens\":22}}}}}}"
            )
            .expect("write usage_update");
            writeln!(
                stdout,
                "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"stopReason\":\"end_turn\"}}}}"
            )
            .expect("write prompt result");
            stdout.flush().expect("flush");
        }
    }
}
"#,
    )
    .expect("write fake ACP session server source");

    let compiler = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let status = std::process::Command::new(compiler)
        .arg(&source)
        .arg("-o")
        .arg(&binary)
        .status()
        .expect("invoke rustc for fake ACP session server");
    assert!(status.success(), "fake ACP session server must compile");

    FakeAcpSessionFixture { _dir: dir, binary }
}

fn test_client_info() -> AcpClientInfo {
    AcpClientInfo {
        name: "maekon".to_string(),
        title: "Maekon".to_string(),
        version: "0.0.1-test".to_string(),
    }
}

fn user_message(text: &str) -> SessionMessage {
    SessionMessage {
        role: MessageRole::User,
        content: text.to_string(),
        attachments: vec![],
        tools: None,
        context: None,
        response_format: None,
        screen_derived: false,
    }
}

struct NoMatchPolicy;

#[async_trait]
impl ApprovalPolicyPort for NoMatchPolicy {
    async fn verdict_for(
        &self,
        _process_name: &str,
        _args: &[String],
    ) -> Result<PolicyVerdict, String> {
        Ok(PolicyVerdict::NoMatch)
    }
}

struct NoopAudit;

#[async_trait]
impl AuditLogPort for NoopAudit {
    async fn pending_count(&self) -> usize {
        0
    }
    async fn recent_entries(&self, _limit: usize) -> Vec<AuditEntry> {
        Vec::new()
    }
    async fn entries_by_status(&self, _status: &AuditStatus, _limit: usize) -> Vec<AuditEntry> {
        Vec::new()
    }
    async fn entries_by_action_prefix(&self, _prefix: &str, _limit: usize) -> Vec<AuditEntry> {
        Vec::new()
    }
    async fn stats(&self) -> AuditStats {
        AuditStats {
            total: 0,
            completed: 0,
            failed: 0,
            denied: 0,
            timeout: 0,
        }
    }
    async fn has_pending_batch(&self) -> bool {
        false
    }
    async fn log_event(&self, _event_type: &str, _session_id: &str, _details: &str) {}
    async fn log_start_if(&self, _l: AuditLevel, _c: &str, _s: &str, _a: &str) {}
    async fn log_complete_with_time(&self, _l: AuditLevel, _c: &str, _s: &str, _d: &str, _e: u64) {}
    async fn drain_batch(&self) -> Vec<AuditEntry> {
        Vec::new()
    }
    async fn drain_all(&self) -> Vec<AuditEntry> {
        Vec::new()
    }
    async fn entries_by_command_id(&self, _command_id: &str, _limit: usize) -> Vec<AuditEntry> {
        Vec::new()
    }
}

struct ApproveOnceUiHook;

#[async_trait]
impl UiApprovalHook for ApproveOnceUiHook {
    async fn request_approval(&self, _ctx: UiApprovalContext) -> oneshot::Receiver<bool> {
        let (tx, rx) = oneshot::channel();
        let _ = tx.send(true);
        rx
    }
}

#[tokio::test]
async fn acp_session_streams_updates_applies_config_and_closes_cleanly() {
    let temp = tempfile::tempdir().expect("tempdir");
    let log_path = temp.path().join("session.jsonl");
    let mut command = Command::new(fake_acp_session_binary());
    command
        .env("MAEKON_ACP_SESSION_MODE", "stream")
        .env("MAEKON_ACP_SESSION_LOG", &log_path);

    let config = AcpSessionConfig {
        cwd: temp.path().to_string_lossy().to_string(),
        model: Some("gemini-4-carbon".to_string()),
        mode: Some("plan".to_string()),
        thought_level: Some("high".to_string()),
        provider_name: "subprocess-antigravity-acp".to_string(),
    };
    let session = AcpSession::connect_with_timeout_and_approval(
        command,
        &test_client_info(),
        config,
        Duration::from_secs(5),
        None,
    )
    .await
    .expect("ACP session connect must succeed");

    assert_eq!(session.session_id(), "sess_acp_live_1");
    assert_eq!(session.provider_name(), "subprocess-antigravity-acp");
    assert_eq!(
        session.server_info().agent_version.as_deref(),
        Some("1.5.24")
    );
    assert_eq!(
        session.metadata().current_model_id.as_deref(),
        Some("gemini-4-neon")
    );
    assert!(session.is_external());
    assert!(!session.can_self_heal_on_retry());

    let idle_interrupt = session
        .interrupt()
        .await
        .expect_err("interrupt with no active turn must return InvalidArguments");
    assert!(matches!(
        idle_interrupt,
        CoreError::InvalidArguments {
            code: ValidationCode::InvalidArguments,
            ..
        }
    ));

    let mut stream = session
        .send_message(&user_message("hello"))
        .await
        .expect("send_message must start stream");
    let mut events = Vec::new();
    while let Some(item) = tokio::time::timeout(Duration::from_secs(5), stream.next())
        .await
        .expect("stream event must arrive in time")
    {
        events.push(item.expect("stream item must be Ok"));
    }

    assert_eq!(events.len(), 4);
    assert!(matches!(
        &events[0],
        OutboundMessage::Thinking { content, done: false } if content == "step 1"
    ));
    assert!(matches!(
        &events[1],
        OutboundMessage::ToolUse {
            tool,
            input: None,
            status: ToolUseStatus::Started,
            result: None
        } if tool == "read_workspace"
    ));
    assert!(matches!(
        &events[2],
        OutboundMessage::Text { content, done: false } if content == "Hello ACP"
    ));
    match &events[3] {
        OutboundMessage::Result {
            content,
            done,
            usage,
        } => {
            assert_eq!(content, "Hello ACP");
            assert!(*done);
            let u = usage.as_ref().expect("usage must propagate from update");
            assert_eq!(u.input_tokens, 11);
            assert_eq!(u.output_tokens, 22);
        }
        other => panic!("expected terminal Result, got {other:?}"),
    }

    let info_after = session.info();
    assert_eq!(info_after.turn_count, 1);
    assert_eq!(info_after.model, "gemini-4-carbon");
    assert_eq!(info_after.state, SessionState::Active);

    session.terminate().await;
    assert_eq!(session.info().state, SessionState::Terminated);

    let logged = std::fs::read_to_string(&log_path).expect("read request log");
    assert!(logged.contains("\"method\":\"session/set_config_option\""));
    assert!(logged.contains("\"configId\":\"model\""));
    assert!(logged.contains("\"configId\":\"mode\""));
    assert!(logged.contains("\"configId\":\"thought_level\""));
    assert!(logged.contains("\"method\":\"session/close\""));
}

#[tokio::test]
async fn acp_session_permission_loop_fails_closed_and_honors_allow_once() {
    for (label, decider, expected_option_id) in [
        ("no_decider_fail_closed", None, "reject_once_id"),
        (
            "default_deny_hook",
            Some(Arc::new(CodexApprovalDecider::new(
                Arc::new(NoMatchPolicy),
                Arc::new(NoopAudit),
                Arc::new(DefaultDenyUiHook),
            ))),
            "reject_once_id",
        ),
        (
            "approve_once_hook",
            Some(Arc::new(CodexApprovalDecider::new(
                Arc::new(NoMatchPolicy),
                Arc::new(NoopAudit),
                Arc::new(ApproveOnceUiHook),
            ))),
            "allow_once_id",
        ),
    ] {
        let temp = tempfile::tempdir().expect("tempdir");
        let log_path = temp.path().join(format!("{label}.jsonl"));
        let mut command = Command::new(fake_acp_session_binary());
        command
            .env("MAEKON_ACP_SESSION_MODE", "permission")
            .env("MAEKON_ACP_SESSION_LOG", &log_path);

        let session = AcpSession::connect_with_timeout_and_approval(
            command,
            &test_client_info(),
            AcpSessionConfig {
                cwd: temp.path().to_string_lossy().to_string(),
                model: None,
                mode: None,
                thought_level: None,
                provider_name: "subprocess-antigravity-acp".to_string(),
            },
            Duration::from_secs(5),
            decider,
        )
        .await
        .expect("ACP permission session must connect");

        let mut stream = session
            .send_message(&user_message("run check"))
            .await
            .expect("send_message must succeed");
        let mut saw_result = false;
        while let Some(item) = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .expect("permission turn must complete")
        {
            if matches!(item.expect("stream Ok"), OutboundMessage::Result { .. }) {
                saw_result = true;
            }
        }
        assert!(saw_result, "{label}: turn must produce terminal Result");

        let logged = std::fs::read_to_string(&log_path).expect("read permission log");
        let permission_reply = logged
            .lines()
            .find(|l| l.contains("\"id\":\"1\""))
            .expect("string-id permission reply must be logged");
        let reply_json: serde_json::Value =
            serde_json::from_str(permission_reply).expect("valid permission reply JSON");
        assert_eq!(reply_json["jsonrpc"], "2.0");
        assert_eq!(reply_json["id"], serde_json::Value::String("1".to_string()));
        assert_eq!(
            reply_json["result"]["outcome"]["optionId"],
            expected_option_id
        );

        let unknown_reply = logged
            .lines()
            .find(|l| l.contains("\"id\":\"99\""))
            .expect("unknown reverse request rejection must be logged");
        let err_json: serde_json::Value =
            serde_json::from_str(unknown_reply).expect("valid unknown error JSON");
        assert_eq!(err_json["error"]["code"], -32601);
    }
}

#[tokio::test]
async fn acp_session_idle_timeout_and_interrupt_and_rate_limit() {
    // 1) Idle timeout emits turn_timeout and sends session/cancel.
    {
        let temp = tempfile::tempdir().expect("tempdir");
        let log_path = temp.path().join("stall.jsonl");
        let mut command = Command::new(fake_acp_session_binary());
        command
            .env("MAEKON_ACP_SESSION_MODE", "stall")
            .env("MAEKON_ACP_SESSION_LOG", &log_path);

        let session = AcpSession::connect_with_timeout_and_approval(
            command,
            &test_client_info(),
            AcpSessionConfig {
                cwd: temp.path().to_string_lossy().to_string(),
                model: None,
                mode: None,
                thought_level: None,
                provider_name: "subprocess-antigravity-acp".to_string(),
            },
            Duration::from_secs(5),
            None,
        )
        .await
        .expect("stall session connect")
        .with_turn_idle_timeout(Duration::from_millis(120));

        let mut stream = session
            .send_message(&user_message("hang"))
            .await
            .expect("start stalled turn");
        let first = tokio::time::timeout(Duration::from_secs(3), stream.next())
            .await
            .expect("idle timeout must fire")
            .expect("stream yields timeout error")
            .expect("timeout is OutboundMessage::Error");
        match first {
            OutboundMessage::Error {
                code, retryable, ..
            } => {
                assert_eq!(code, "turn_timeout");
                assert!(retryable);
            }
            other => panic!("expected turn_timeout Error, got {other:?}"),
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        let logged = std::fs::read_to_string(&log_path).expect("read stall log");
        assert!(logged.contains("\"method\":\"session/cancel\""));
    }

    // 2) Concurrent interrupt sends session/cancel for an in-flight turn.
    {
        let temp = tempfile::tempdir().expect("tempdir");
        let log_path = temp.path().join("cancel.jsonl");
        let mut command = Command::new(fake_acp_session_binary());
        command
            .env("MAEKON_ACP_SESSION_MODE", "wait_cancel")
            .env("MAEKON_ACP_SESSION_LOG", &log_path);

        let session = AcpSession::connect_with_timeout_and_approval(
            command,
            &test_client_info(),
            AcpSessionConfig {
                cwd: temp.path().to_string_lossy().to_string(),
                model: None,
                mode: None,
                thought_level: None,
                provider_name: "subprocess-antigravity-acp".to_string(),
            },
            Duration::from_secs(5),
            None,
        )
        .await
        .expect("wait_cancel session connect");

        let mut stream = session
            .send_message(&user_message("long task"))
            .await
            .expect("start cancellable turn");
        let first = tokio::time::timeout(Duration::from_secs(3), stream.next())
            .await
            .expect("first thought must arrive")
            .expect("stream open")
            .expect("thought Ok");
        assert!(matches!(first, OutboundMessage::Thinking { .. }));

        session
            .interrupt()
            .await
            .expect("interrupt during active turn must send session/cancel");

        let terminal = tokio::time::timeout(Duration::from_secs(3), stream.next())
            .await
            .expect("cancelled turn must finish")
            .expect("terminal result present")
            .expect("result Ok");
        assert!(matches!(
            terminal,
            OutboundMessage::Result { done: true, .. }
        ));

        let logged = std::fs::read_to_string(&log_path).expect("read cancel log");
        assert!(logged.contains("\"method\":\"session/cancel\""));
    }

    // 3) 429 RPC error classifies explicitly as CoreError::RateLimit.
    {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut command = Command::new(fake_acp_session_binary());
        command.env("MAEKON_ACP_SESSION_MODE", "rate_limit");

        let session = AcpSession::connect_with_timeout_and_approval(
            command,
            &test_client_info(),
            AcpSessionConfig {
                cwd: temp.path().to_string_lossy().to_string(),
                model: None,
                mode: None,
                thought_level: None,
                provider_name: "subprocess-antigravity-acp".to_string(),
            },
            Duration::from_secs(5),
            None,
        )
        .await
        .expect("rate_limit session connect");

        let mut stream = session
            .send_message(&user_message("trigger 429"))
            .await
            .expect("start rate_limit turn");
        let err = tokio::time::timeout(Duration::from_secs(3), stream.next())
            .await
            .expect("rate_limit response must arrive")
            .expect("stream yields item")
            .expect_err("429 must yield CoreError::RateLimit");
        match err {
            CoreError::RateLimit {
                code,
                retry_after_secs,
            } => {
                assert_eq!(code, NetworkCode::RateLimit);
                assert_eq!(retry_after_secs, 25);
            }
            other => panic!("expected RateLimit error, got {other:?}"),
        }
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
async fn acp_session_drop_without_terminate_aborts_approval_task_and_reaps_child() {
    let temp = tempfile::tempdir().expect("tempdir");
    let pid_file = temp.path().join("server.pid");
    let mut command = Command::new(fake_acp_session_binary());
    command
        .env("MAEKON_ACP_SESSION_MODE", "stream")
        .env("MAEKON_ACP_SESSION_PID_FILE", &pid_file);

    let session = AcpSession::connect_with_timeout_and_approval(
        command,
        &test_client_info(),
        AcpSessionConfig {
            cwd: temp.path().to_string_lossy().to_string(),
            model: None,
            mode: None,
            thought_level: None,
            provider_name: "subprocess-antigravity-acp".to_string(),
        },
        Duration::from_secs(5),
        None,
    )
    .await
    .expect("session connect for drop reap test");

    let pid: u32 = std::fs::read_to_string(&pid_file)
        .expect("fake ACP server pid file must exist")
        .trim()
        .parse()
        .expect("server pid must be numeric");
    assert!(
        is_pid_alive(pid),
        "server process must be alive before drop"
    );

    // Deliberately drop without calling terminate(): Drop must abort the
    // background approval task so the final Arc<AcpProcess> drops and reaps
    // the child process cleanly.
    drop(session);

    assert!(
        wait_for_pid_exit(pid, Duration::from_secs(3)).await,
        "ACP child process (pid {pid}) must be reaped when AcpSession drops without terminate()"
    );
}
