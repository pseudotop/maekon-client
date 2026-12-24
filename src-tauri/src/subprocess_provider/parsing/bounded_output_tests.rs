use super::*;
use std::path::PathBuf;
use std::process::Stdio;
use tempfile::TempDir;
use tokio::process::Command;

// This executable only reads/writes its owned pipes, supplied test paths and
// fixed bytes. It never invokes a model, shell, user CLI or network endpoint.
struct FakeCli {
    _directory: TempDir,
    binary: PathBuf,
}

impl FakeCli {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("owned fake executable directory");
        let source = temp.path().join("fake.rs");
        let binary = temp
            .path()
            .join(if cfg!(windows) { "fake.exe" } else { "fake" });
        std::fs::write(&source, r#"
use std::io::{Read, Write};
fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let mode = args[0].as_str();
    let n: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    match mode {
        "echo" => {
            let mut input = Vec::new();
            std::io::stdin().read_to_end(&mut input).unwrap();
            std::io::stdout().write_all(&input).unwrap();
            std::io::stderr().write_all(b"diagnostic").unwrap();
        }
        "duplex" => {
            std::io::stdout().write_all(&vec![b'o'; n]).unwrap();
            std::io::stderr().write_all(&vec![b'e'; n]).unwrap();
            let mut input = Vec::new();
            std::io::stdin().read_to_end(&mut input).unwrap();
            std::io::stdout().write_all(&input).unwrap();
        }
        "stdout" | "stderr" => {
            if mode == "stdout" { std::io::stdout().write_all(&vec![b'o'; n]).unwrap(); }
            else { std::io::stderr().write_all(&vec![b'e'; n]).unwrap(); }
            // Keep the pipe open to distinguish a streaming cap from a size
            // check that only runs after EOF. TTL also bounds a broken control.
            if args.get(2).map(String::as_str) == Some("hold") {
                std::thread::sleep(std::time::Duration::from_secs(3));
            }
        }
        "stall" => {
            std::fs::write(&args[2], b"started").unwrap();
            std::thread::sleep(std::time::Duration::from_secs(3));
        }
        "grandchild-sleep" => {
            std::thread::sleep(std::time::Duration::from_secs(15));
        }
        "spawn-grandchild" => {
            let exe = std::env::current_exe().unwrap();
            let mut grandchild = std::process::Command::new(exe)
                .arg("grandchild-sleep")
                .arg("0")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let tmp_path = format!("{}.tmp", &args[2]);
            std::fs::write(&tmp_path, grandchild.id().to_string()).unwrap();
            std::fs::rename(&tmp_path, &args[2]).unwrap();
            let _ = grandchild.wait();
        }
        "early-exit" => {
            std::io::stderr().write_all(b"early").unwrap();
            std::process::exit(7);
        }
        "exec" => {
            let output = args.windows(2).find(|p| p[0] == "--output-last-message").unwrap()[1].clone();
            let mut input = String::new();
            std::io::stdin().read_to_string(&mut input).unwrap();
            match input.as_str() {
                "FILE_LIMIT" => std::fs::write(&output, vec![b'x'; 4 * 1024 * 1024 + 1]).unwrap(),
                "FILE_UTF8" => std::fs::write(&output, [0xff]).unwrap(),
                "FILE_DIRECTORY" => std::fs::create_dir(&output).unwrap(),
                "FILE_EMPTY" => std::fs::write(&output, []).unwrap(),
                "FILE_MISSING" => (),
                _ => std::fs::write(&output, b"file-result").unwrap(),
            }
            std::io::stdout().write_all(b"stdout-fallback").unwrap();
        }
        _ => panic!("unexpected fixture mode"),
    }
}
"#).expect("fake executable source");
        let compiler = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let status = std::process::Command::new(compiler)
            .arg(&source)
            .arg("-o")
            .arg(&binary)
            .status()
            .expect("compile owned executable");
        assert!(status.success(), "the process fixture must compile");
        Self {
            _directory: temp,
            binary,
        }
    }

    fn spawn(&self, mode: &str, size: usize, extra: Option<&Path>) -> Child {
        let mut command = Command::new(&self.binary);
        command.arg(mode).arg(size.to_string());
        if let Some(extra) = extra {
            command.arg(extra);
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
            .kill_on_drop(true)
            .spawn()
            .expect("spawn owned executable")
    }

    #[cfg(target_os = "linux")]
    fn spawn_contained(
        &self,
        mode: &str,
        size: usize,
        extra: Option<&Path>,
    ) -> crate::subprocess_provider::process_tree::ContainedChild {
        let mut command = Command::new(&self.binary);
        command.arg(mode).arg(size.to_string());
        if let Some(extra) = extra {
            command.arg(extra);
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        crate::subprocess_provider::process_tree::spawn_contained_command(command)
            .expect("spawn contained executable")
    }
}

async fn invoke(child: Child, prompt: &str, budget: Duration) -> Result<Output, CoreError> {
    tokio::time::timeout(
        Duration::from_secs(6),
        write_prompt_and_collect_output(child, prompt, "owned fake CLI", budget),
    )
    .await
    .expect("transport itself must remain bounded")
}

#[tokio::test]
async fn exact_stdin_limit_and_utf8_are_delivered_without_shell_interpretation() {
    let fixture = FakeCli::new();
    let prompt = "가;\n".repeat(128 * 1024); // Five UTF-8 bytes per repetition.
    let output = invoke(
        fixture.spawn("echo", 0, None),
        &prompt,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, prompt.as_bytes());
    assert_eq!(output.stderr, b"diagnostic");
    let prompt = "x".repeat(1024 * 1024);
    let output = invoke(
        fixture.spawn("echo", 0, None),
        &prompt,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    assert_eq!(output.stdout, prompt.as_bytes());
}

#[tokio::test]
async fn both_pipes_are_drained_while_a_large_stdin_write_is_pending() {
    let fixture = FakeCli::new();
    let prompt = "p".repeat(512 * 1024);
    let output = invoke(
        fixture.spawn("duplex", 96 * 1024, None),
        &prompt,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    assert!(output.status.success());
    assert_eq!(&output.stdout[..96 * 1024], vec![b'o'; 96 * 1024]);
    assert_eq!(&output.stdout[96 * 1024..], prompt.as_bytes());
    assert_eq!(output.stderr, vec![b'e'; 96 * 1024]);
}

#[tokio::test]
async fn stdout_and_stderr_exact_limits_are_not_truncated() {
    let fixture = FakeCli::new();
    for (mode, limit) in [("stdout", 4 * 1024 * 1024), ("stderr", 256 * 1024)] {
        let output = invoke(fixture.spawn(mode, limit, None), "", Duration::from_secs(2))
            .await
            .unwrap();
        assert!(output.status.success());
        if mode == "stdout" {
            assert_eq!(output.stdout, vec![b'o'; limit]);
        } else {
            assert_eq!(output.stderr, vec![b'e'; limit]);
        }
    }
}

#[tokio::test]
async fn streaming_stdout_and_stderr_overflow_fail_before_eof_and_reap() {
    let fixture = FakeCli::new();
    for (mode, limit) in [("stdout", 4 * 1024 * 1024), ("stderr", 256 * 1024)] {
        let child = fixture.spawn(mode, limit + 1, Some(Path::new("hold")));
        let pid = child.id().unwrap();
        let error = invoke(child, "", Duration::from_millis(700))
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains(&format!("{mode} byte limit exceeded")),
            "{error}"
        );
        assert_reaped(pid);
    }
}

#[tokio::test]
async fn excess_stdin_is_rejected_without_retaining_the_child_or_echoing_input() {
    let fixture = FakeCli::new();
    let child = fixture.spawn("echo", 0, None);
    let pid = child.id().unwrap();
    let prompt = "private@example.invalid".repeat(60_000);
    let error = invoke(child, &prompt, Duration::from_secs(2))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("stdin byte limit exceeded"));
    assert!(!error.to_string().contains("private@example.invalid"));
    assert_reaped(pid);
}

#[tokio::test]
async fn early_nonzero_exit_preserves_status_even_with_pending_stdin() {
    let fixture = FakeCli::new();
    let output = invoke(
        fixture.spawn("early-exit", 0, None),
        &"p".repeat(512 * 1024),
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    assert_eq!(output.status.code(), Some(7));
    assert_eq!(output.stderr, b"early");
}

#[tokio::test]
async fn nonconsuming_stdin_times_out_and_the_direct_child_is_reaped() {
    let fixture = FakeCli::new();
    let temp = tempfile::tempdir().unwrap();
    let ready = temp.path().join("ready");
    let child = fixture.spawn("stall", 0, Some(&ready));
    let pid = child.id().unwrap();
    let error = invoke(child, &"p".repeat(512 * 1024), Duration::from_millis(250))
        .await
        .unwrap_err();
    assert_eq!(error.code(), "network.timeout");
    assert!(
        ready.exists(),
        "the owned process must actually have started"
    );
    assert_reaped(pid);
}

#[tokio::test]
async fn cancellation_of_the_parent_reaps_the_running_direct_child() {
    let fixture = FakeCli::new();
    let temp = tempfile::tempdir().unwrap();
    let ready = temp.path().join("ready");
    let child = fixture.spawn("stall", 0, Some(&ready));
    let pid = child.id().unwrap();
    let task = tokio::spawn(async move {
        write_prompt_and_collect_output(
            child,
            &"p".repeat(512 * 1024),
            "owned fake CLI",
            Duration::from_secs(5),
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while !ready.exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("owned process handshake");
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    #[cfg(target_os = "linux")]
    tokio::time::timeout(Duration::from_secs(1), async {
        while Path::new(&format!("/proc/{pid}")).exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("cancelled direct child must be reaped, including zombies");
    assert_reaped(pid);
}

fn assert_reaped(pid: u32) {
    #[cfg(target_os = "linux")]
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "owned PID {pid} is still present"
    );
    #[cfg(not(target_os = "linux"))]
    let _ = pid; // Linux /proc is the explicit native reaping observation.
}

#[tokio::test]
async fn file_limit_utf8_missing_empty_and_directory_contracts() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("output");
    let read = |path: PathBuf| async move {
        read_bounded_output_file(&path, Instant::now(), Duration::from_secs(2)).await
    };
    assert_eq!(read(file.clone()).await.unwrap(), None);
    std::fs::write(&file, b"").unwrap();
    assert_eq!(read(file.clone()).await.unwrap().as_deref(), Some(""));
    std::fs::write(&file, vec![b'f'; 4 * 1024 * 1024]).unwrap();
    assert_eq!(
        read(file.clone()).await.unwrap().unwrap().len(),
        4 * 1024 * 1024
    );
    std::fs::write(&file, vec![b'f'; 4 * 1024 * 1024 + 1]).unwrap();
    assert!(read(file.clone())
        .await
        .unwrap_err()
        .to_string()
        .contains("file byte limit exceeded"));
    std::fs::write(&file, [0xff]).unwrap();
    assert!(read(file)
        .await
        .unwrap_err()
        .to_string()
        .contains("not UTF-8"));
    // Windows may reject a directory at open, before the metadata check.
    assert!(read(temp.path().to_path_buf())
        .await
        .unwrap_err()
        .to_string()
        .contains("output file"));
}

#[cfg(unix)]
#[tokio::test]
async fn output_file_symlink_is_rejected_without_following_private_target() {
    let temp = tempfile::tempdir().unwrap();
    let target = temp.path().join("private");
    let link = temp.path().join("output");
    std::fs::write(&target, b"private-canary@example.invalid").unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let error = read_bounded_output_file(&link, Instant::now(), Duration::from_secs(2))
        .await
        .unwrap_err();
    assert!(!error.to_string().contains("private-canary"));
    assert!(error.to_string().contains("could not be opened"));
    assert_eq!(
        std::fs::read(&target).unwrap(),
        b"private-canary@example.invalid"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn output_file_fifo_is_rejected_without_a_writer_or_blocked_open() {
    let temp = tempfile::tempdir().unwrap();
    let fifo = temp.path().join("output");
    assert!(std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap()
        .success());
    let error = tokio::time::timeout(
        Duration::from_secs(1),
        read_bounded_output_file(&fifo, Instant::now(), Duration::from_millis(500)),
    )
    .await
    .expect("FIFO open must not block")
    .unwrap_err();
    assert!(error.to_string().contains("regular file"));
}

#[tokio::test]
async fn expired_original_budget_cannot_return_an_already_available_file() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("output");
    std::fs::write(&file, b"late-success").unwrap();
    let error = read_bounded_output_file(
        &file,
        Instant::now() - Duration::from_secs(1),
        Duration::from_millis(1),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code(), "network.timeout");
}

#[tokio::test]
async fn actual_codex_consumer_rejects_invalid_files_instead_of_stdout_recovery() {
    let fixture = FakeCli::new();
    use crate::subprocess_provider::{DetectedSubprocessCli, SubprocessLlmProvider};
    use maekon_core::config::AiProviderConfig;

    let provider = SubprocessLlmProvider::new(
        DetectedSubprocessCli {
            surface_id: "provider_surface.openai.subprocess_cli".into(),
            executable_path: fixture.binary.clone(),
        },
        &AiProviderConfig::default(),
    );
    for (prompt, expected) in [
        ("FILE_LIMIT", "file byte limit exceeded"),
        ("FILE_UTF8", "not UTF-8"),
        ("FILE_DIRECTORY", "output file"),
    ] {
        let error = provider.run_codex(prompt).await.unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
    }
    for prompt in ["FILE_MISSING", "FILE_EMPTY"] {
        assert_eq!(provider.run_codex(prompt).await.unwrap(), "stdout-fallback");
    }
    assert_eq!(provider.run_codex("FILE_OK").await.unwrap(), "file-result");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn delayed_caller_cannot_receive_success_after_the_original_deadline() {
    use std::future::{poll_fn, Future};
    use std::task::Poll;

    let fixture = FakeCli::new();
    let child = fixture.spawn("echo", 0, None);
    let pid = child.id().unwrap();
    let started = Instant::now();
    let mut call = Box::pin(write_prompt_and_collect_output(
        child,
        "finished-before-deadline",
        "owned fake CLI",
        Duration::from_secs(1),
    ));
    poll_fn(|context| {
        assert!(call.as_mut().poll(context).is_pending());
        Poll::Ready(())
    })
    .await;
    tokio::time::timeout(Duration::from_millis(500), async {
        while Path::new(&format!("/proc/{pid}")).exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("positive control: direct child finished before the execution deadline");
    // Leave the ready receiver unpolled until the original execution deadline.
    tokio::time::sleep_until(started + Duration::from_millis(1100)).await;
    assert_eq!(call.await.unwrap_err().code(), "network.timeout");
    assert_reaped(pid);
}

#[cfg(target_os = "linux")]
async fn wait_for_pid_file(path: &Path) -> u32 {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(contents) = std::fs::read_to_string(path) {
                if let Ok(pid) = contents.trim().parse::<u32>() {
                    return pid;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("grandchild PID file must be written")
}

#[cfg(target_os = "linux")]
async fn wait_until_proc_gone(pid: u32, label: &str) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while Path::new(&format!("/proc/{pid}")).exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{label} PID {pid} must terminate and be reaped"));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn grandchild_process_tree_is_reaped_on_timeout() {
    let fixture = FakeCli::new();
    let temp = tempfile::tempdir().unwrap();
    let grandchild_pid_file = temp.path().join("grandchild.pid");
    let contained = fixture.spawn_contained("spawn-grandchild", 0, Some(&grandchild_pid_file));
    let child_pid = contained.id().expect("child pid");

    let run = tokio::spawn(async move {
        write_prompt_and_collect_output_contained(
            contained,
            "timeout-grandchild",
            "owned fake CLI",
            Duration::from_millis(400),
        )
        .await
    });

    let grandchild_pid = wait_for_pid_file(&grandchild_pid_file).await;
    assert!(
        Path::new(&format!("/proc/{grandchild_pid}")).exists(),
        "positive control: grandchild PID {grandchild_pid} must be alive before timeout"
    );

    let err = run
        .await
        .expect("task join")
        .expect_err("grandchild test must hit timeout");
    assert_eq!(err.code(), "network.timeout");

    wait_until_proc_gone(child_pid, "direct child").await;
    wait_until_proc_gone(grandchild_pid, "grandchild sleeper").await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn grandchild_process_tree_is_reaped_on_caller_cancellation() {
    let fixture = FakeCli::new();
    let temp = tempfile::tempdir().unwrap();
    let grandchild_pid_file = temp.path().join("grandchild-cancel.pid");
    let contained = fixture.spawn_contained("spawn-grandchild", 0, Some(&grandchild_pid_file));
    let child_pid = contained.id().expect("child pid");

    let task = tokio::spawn(async move {
        write_prompt_and_collect_output_contained(
            contained,
            "cancel-grandchild",
            "owned fake CLI",
            Duration::from_secs(10),
        )
        .await
    });

    let grandchild_pid = wait_for_pid_file(&grandchild_pid_file).await;
    assert!(
        Path::new(&format!("/proc/{grandchild_pid}")).exists(),
        "positive control: grandchild PID {grandchild_pid} must be alive before cancellation"
    );

    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());

    wait_until_proc_gone(child_pid, "cancelled direct child").await;
    wait_until_proc_gone(grandchild_pid, "cancelled grandchild sleeper").await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn dropping_contained_child_reaps_child_and_grandchild() {
    let fixture = FakeCli::new();
    let temp = tempfile::tempdir().unwrap();
    let grandchild_pid_file = temp.path().join("grandchild-drop.pid");
    let contained = fixture.spawn_contained("spawn-grandchild", 0, Some(&grandchild_pid_file));
    let child_pid = contained.id().expect("child pid");

    let grandchild_pid = wait_for_pid_file(&grandchild_pid_file).await;
    assert!(
        Path::new(&format!("/proc/{grandchild_pid}")).exists(),
        "positive control: grandchild PID {grandchild_pid} must be alive before drop"
    );

    drop(contained);

    wait_until_proc_gone(child_pid, "dropped direct child").await;
    wait_until_proc_gone(grandchild_pid, "dropped grandchild sleeper").await;
}
