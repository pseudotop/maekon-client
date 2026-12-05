//! Cross-platform fake-ACP integration tests for `maekon_network::acp` and
//! `maekon_network::process_tree` (ADR-036, #14116).
//!
//! Compiles a tiny owned zero-dependency Rust executable once via `rustc` so
//! the exact same stdio JSON-RPC 2.0 handshake, string-ID reverse-request
//! round-trip, and child+grandchild tree reap contracts execute natively on
//! Windows (Win32 Job Object), Linux, and macOS (Unix process group).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use maekon_network::acp::{AcpClientInfo, AcpProcess, AcpTransportError, RpcId};
use tempfile::TempDir;
use tokio::process::Command;

struct FakeAcpFixture {
    _dir: TempDir,
    binary: PathBuf,
}

static FAKE_ACP_FIXTURE: OnceLock<FakeAcpFixture> = OnceLock::new();

fn fake_acp_binary() -> &'static Path {
    let fixture = FAKE_ACP_FIXTURE.get_or_init(compile_fake_acp_fixture);
    fixture.binary.as_path()
}

fn compile_fake_acp_fixture() -> FakeAcpFixture {
    let dir = tempfile::tempdir().expect("create temp dir for fake ACP server");
    let source = dir.path().join("fake_acp_server.rs");
    let binary = dir.path().join(if cfg!(windows) {
        "fake_acp.exe"
    } else {
        "fake_acp"
    });

    std::fs::write(
        &source,
        r#"
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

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
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("grandchild") {
        let pid_file = &args[1];
        std::fs::write(pid_file, std::process::id().to_string()).expect("write grandchild pid");
        std::thread::sleep(Duration::from_secs(30));
        return;
    }

    let mode = std::env::var("MAEKON_ACP_MODE").unwrap_or_else(|_| "ok".to_string());
    let req_log = std::env::var("MAEKON_ACP_REQ_LOG").ok();
    let grandchild_pid_file = std::env::var("MAEKON_ACP_GRANDCHILD_PID_FILE").ok();
    let mut _grandchild = None;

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
            if mode == "spawn_grandchild" {
                if let Some(ref pid_file) = grandchild_pid_file {
                    let exe = std::env::current_exe().expect("current exe");
                    let child = Command::new(exe)
                        .arg("grandchild")
                        .arg(pid_file)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                        .expect("spawn grandchild");
                    _grandchild = Some(child);
                    for _ in 0..100 {
                        if std::path::Path::new(pid_file).exists() {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                }
            }
            if mode == "auth_error" {
                writeln!(
                    stdout,
                    "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"error\":{{\"code\":-32000,\"message\":\"Authentication required\"}}}}"
                )
                .expect("write auth error");
                stdout.flush().expect("flush");
                continue;
            }
            writeln!(
                stdout,
                "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"protocolVersion\":1,\"agentInfo\":{{\"name\":\"antigravity-fake\",\"version\":\"1.5.23\"}},\"agentCapabilities\":{{\"promptCapabilities\":{{\"image\":true}}}},\"authMethods\":[],\"extraField\":\"preserved\"}}}}"
            )
            .expect("write initialize result");
            stdout.flush().expect("flush");
        } else if trimmed.contains("\"method\":\"session/new\"") {
            writeln!(
                stdout,
                "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"sessionId\":\"sess_acp_1\",\"models\":{{\"currentModelId\":\"gemini-4-neon\",\"availableModels\":[{{\"modelId\":\"gemini-4-neon\",\"name\":\"Gemini 4 Neon\"}},{{\"modelId\":\"gemini-4-carbon\",\"name\":\"Gemini 4 Carbon\"}}]}},\"modes\":{{\"currentModeId\":\"default\",\"availableModes\":[{{\"id\":\"default\",\"name\":\"Default\"}}]}}}}}}"
            )
            .expect("write session/new result");
            stdout.flush().expect("flush");
        } else if trimmed.contains("\"method\":\"session/prompt\"") {
            writeln!(
                stdout,
                "{{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{{\"sessionId\":\"sess_acp_1\",\"update\":{{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{{\"type\":\"text\",\"text\":\"Hello from fake ACP\"}}}}}}}}"
            )
            .expect("write session/update");
            stdout.flush().expect("flush");

            if mode == "permission_roundtrip" {
                writeln!(
                    stdout,
                    "{{\"jsonrpc\":\"2.0\",\"id\":\"1\",\"method\":\"session/request_permission\",\"params\":{{\"sessionId\":\"sess_acp_1\",\"toolCall\":{{\"title\":\"run_command\"}},\"options\":[{{\"optionId\":\"allow_once\",\"kind\":\"allow_once\"}},{{\"optionId\":\"reject_once\",\"kind\":\"reject_once\"}}]}}}}"
                )
                .expect("write reverse permission request");
                stdout.flush().expect("flush");

                let mut reply = String::new();
                let n = reader.read_line(&mut reply).expect("read permission reply");
                assert!(n > 0, "expected permission reply before EOF");
                if let Some(ref log_path) = req_log {
                    append_log(log_path, reply.trim());
                }
            }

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
    .expect("write fake ACP source");

    let compiler = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let status = std::process::Command::new(compiler)
        .arg(&source)
        .arg("-o")
        .arg(&binary)
        .status()
        .expect("invoke rustc for fake ACP server");
    assert!(status.success(), "fake ACP server fixture must compile");

    FakeAcpFixture { _dir: dir, binary }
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

        // SAFETY: OpenProcess returns a handle or null if the process does not exist;
        // GetExitCodeProcess writes the exit status into `exit_code` and CloseHandle releases it.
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
async fn acp_initialize_request_carries_jsonrpc_2_and_client_info() {
    let temp = tempfile::tempdir().expect("tempdir");
    let req_log = temp.path().join("requests.jsonl");

    let mut command = Command::new(fake_acp_binary());
    command
        .env("MAEKON_ACP_MODE", "ok")
        .env("MAEKON_ACP_REQ_LOG", &req_log);

    let (process, _notifs, _reqs) = tokio::time::timeout(
        Duration::from_secs(5),
        AcpProcess::connect(command, &test_client_info()),
    )
    .await
    .expect("ACP initialize handshake must finish within 5s")
    .expect("ACP initialize handshake must succeed");

    assert_eq!(process.server_info().protocol_version, Some(1));
    assert_eq!(
        process.server_info().agent_name.as_deref(),
        Some("antigravity-fake")
    );
    assert_eq!(
        process.server_info().agent_version.as_deref(),
        Some("1.5.23")
    );
    assert_eq!(process.server_info().raw["extraField"], "preserved");

    let logged = std::fs::read_to_string(&req_log).expect("read request log");
    let first_line = logged
        .lines()
        .next()
        .expect("initialize line must be logged");
    let frame: serde_json::Value =
        serde_json::from_str(first_line).expect("logged initialize must be valid JSON");
    assert_eq!(frame["jsonrpc"], "2.0");
    assert_eq!(frame["method"], "initialize");
    assert_eq!(frame["params"]["protocolVersion"], 1);
    assert_eq!(frame["params"]["clientInfo"]["name"], "maekon");

    tokio::time::sleep(Duration::from_millis(120)).await;
    let idle_before_notify = process.idle_for();
    assert!(
        idle_before_notify >= Duration::from_millis(80),
        "idle_for must grow while no RPC traffic occurs (got {idle_before_notify:?})"
    );

    process
        .notify("session/cancel", serde_json::json!({ "sessionId": "noop" }))
        .await
        .expect("process notify must write JSON-RPC 2.0 notification");
    let idle_after_notify = process.idle_for();
    assert!(
        idle_after_notify < idle_before_notify,
        "notify must reset idle_for via touch_activity (before={idle_before_notify:?}, after={idle_after_notify:?})"
    );
}

#[tokio::test]
async fn acp_session_new_prompt_and_string_id_permission_round_trip() {
    let temp = tempfile::tempdir().expect("tempdir");
    let req_log = temp.path().join("requests.jsonl");

    let mut command = Command::new(fake_acp_binary());
    command
        .env("MAEKON_ACP_MODE", "permission_roundtrip")
        .env("MAEKON_ACP_REQ_LOG", &req_log);

    let (process, mut notifs, mut inbound_reqs) =
        AcpProcess::connect_with_timeout(command, &test_client_info(), Duration::from_secs(5))
            .await
            .expect("ACP handshake must succeed");

    let session_res = process
        .request(
            "session/new",
            serde_json::json!({ "cwd": temp.path().to_string_lossy(), "mcpServers": [] }),
        )
        .await
        .expect("session/new must succeed");
    assert_eq!(session_res["sessionId"], "sess_acp_1");
    assert_eq!(session_res["models"]["currentModelId"], "gemini-4-neon");

    let prompt_future = process.request(
        "session/prompt",
        serde_json::json!({
            "sessionId": "sess_acp_1",
            "prompt": [{ "type": "text", "text": "ping" }],
        }),
    );

    let responder = async {
        let req = tokio::time::timeout(Duration::from_secs(5), inbound_reqs.recv())
            .await
            .expect("permission request must arrive in time")
            .expect("inbound request channel open");
        assert_eq!(req.id, RpcId::Str("1".to_string()));
        assert_eq!(req.method, "session/request_permission");
        process
            .respond(
                &req.id,
                Ok(serde_json::json!({
                    "outcome": { "outcome": "selected", "optionId": "reject_once" }
                })),
            )
            .await
            .expect("permission reply must succeed");
    };

    let (prompt_result, ()) = tokio::join!(prompt_future, responder);
    let prompt_value = prompt_result.expect("session/prompt must complete after reply");
    assert_eq!(prompt_value["stopReason"], "end_turn");

    let update = tokio::time::timeout(Duration::from_secs(2), notifs.recv())
        .await
        .expect("session/update notification must arrive")
        .expect("notification channel open");
    assert_eq!(update.method, "session/update");
    assert_eq!(
        update.params["update"]["content"]["text"],
        "Hello from fake ACP"
    );

    let logged = std::fs::read_to_string(&req_log).expect("read request log");
    let reply_line = logged
        .lines()
        .last()
        .expect("permission reply must be logged");
    let reply_json: serde_json::Value =
        serde_json::from_str(reply_line).expect("permission reply must be JSON");
    assert_eq!(reply_json["jsonrpc"], "2.0");
    assert_eq!(reply_json["id"], serde_json::Value::String("1".to_string()));
    assert_eq!(reply_json["result"]["outcome"]["optionId"], "reject_once");
}

#[tokio::test]
async fn acp_process_reaps_child_and_grandchild_on_drop() {
    let temp = tempfile::tempdir().expect("tempdir");
    let grandchild_pid_file = temp.path().join("grandchild.pid");

    let mut command = Command::new(fake_acp_binary());
    command
        .env("MAEKON_ACP_MODE", "spawn_grandchild")
        .env("MAEKON_ACP_GRANDCHILD_PID_FILE", &grandchild_pid_file);

    let (process, _notifs, _reqs) =
        AcpProcess::connect_with_timeout(command, &test_client_info(), Duration::from_secs(5))
            .await
            .expect("ACP handshake with grandchild must succeed");

    let child_pid = process.child_id().expect("child pid must be known");
    let grandchild_pid: u32 = std::fs::read_to_string(&grandchild_pid_file)
        .expect("grandchild pid file must exist")
        .trim()
        .parse()
        .expect("grandchild pid must be numeric");

    assert!(is_pid_alive(child_pid), "child must be alive before drop");
    assert!(
        is_pid_alive(grandchild_pid),
        "grandchild must be alive before drop"
    );

    drop(process);

    assert!(
        wait_for_pid_exit(child_pid, Duration::from_secs(5)).await,
        "direct ACP child (pid {child_pid}) must be reaped on drop"
    );
    assert!(
        wait_for_pid_exit(grandchild_pid, Duration::from_secs(5)).await,
        "ACP grandchild (pid {grandchild_pid}) must be reaped on drop"
    );
}

#[tokio::test]
async fn acp_initialize_propagates_rpc_error() {
    let mut command = Command::new(fake_acp_binary());
    command.env("MAEKON_ACP_MODE", "auth_error");

    let err = match AcpProcess::connect_with_timeout(
        command,
        &test_client_info(),
        Duration::from_secs(5),
    )
    .await
    {
        Ok(_) => panic!("auth_error fixture must fail initialize"),
        Err(err) => err,
    };
    match err {
        AcpTransportError::Rpc(rpc) => {
            assert_eq!(rpc.code, -32000);
            assert!(rpc.message.contains("Authentication required"));
        }
        other => panic!("expected AcpTransportError::Rpc, got {other:?}"),
    }
}
