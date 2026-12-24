//! Resource bounds for the existing one-shot CLI transport (#12457).
//!
//! This is not a candidate authorization, billing or no-tools capability gate.

use std::io;
use std::path::Path;
use std::process::Output;
use std::time::Duration;

use maekon_core::error::CoreError;
use maekon_core::error_codes::{InternalCode, NetworkCode};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Child;
use tokio::sync::oneshot;
use tokio::time::{timeout, timeout_at, Instant};

const MAX_STDIN_BYTES: usize = 1024 * 1024;
const MAX_STDOUT_BYTES: usize = 4 * 1024 * 1024;
const MAX_STDERR_BYTES: usize = 256 * 1024;
const MAX_OUTPUT_FILE_BYTES: usize = 4 * 1024 * 1024;
const CLEANUP_GRACE: Duration = Duration::from_secs(1);

fn transport_error(message: &'static str) -> CoreError {
    CoreError::Internal {
        code: InternalCode::Generic,
        message: message.to_owned(),
    }
}

fn timed_out(budget: Duration) -> CoreError {
    CoreError::RequestTimeout {
        code: NetworkCode::Timeout,
        timeout_ms: budget.as_millis().min(u128::from(u64::MAX)) as u64,
    }
}

pub(crate) fn remaining_subprocess_budget(
    started: Instant,
    budget: Duration,
) -> Result<Duration, CoreError> {
    started
        .checked_add(budget)
        .and_then(|deadline| deadline.checked_duration_since(Instant::now()))
        .filter(|remaining| !remaining.is_zero())
        .ok_or_else(|| timed_out(budget))
}

async fn read_limited<R: AsyncRead + Unpin>(
    reader: R,
    limit: usize,
    limit_error: &'static str,
) -> Result<Vec<u8>, CoreError> {
    let mut bytes = Vec::new();
    reader
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| transport_error("Subprocess output read failed"))?;
    if bytes.len() > limit {
        return Err(transport_error(limit_error));
    }
    Ok(bytes)
}

async fn collect(child: &mut Child, prompt: Vec<u8>) -> Result<Output, CoreError> {
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| transport_error("Subprocess stdin pipe is unavailable"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| transport_error("Subprocess stdout pipe is unavailable"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| transport_error("Subprocess stderr pipe is unavailable"))?;

    let write = async move {
        let result = stdin.write_all(&prompt).await;
        drop(stdin); // Deliver EOF; no detached writer survives cancellation.
        match result {
            Ok(()) => Ok(()),
            // Preserve the exit-status contract for a child that exits early.
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
            Err(_) => Err(transport_error("Subprocess stdin write failed")),
        }
    };
    let wait = async {
        child
            .wait()
            .await
            .map_err(|_| transport_error("Subprocess wait failed"))
    };
    // #6262: a child may fill both output pipes before it consumes stdin.
    let ((), stdout, stderr, status) = tokio::try_join!(
        write,
        read_limited(
            stdout,
            MAX_STDOUT_BYTES,
            "Subprocess stdout byte limit exceeded"
        ),
        read_limited(
            stderr,
            MAX_STDERR_BYTES,
            "Subprocess stderr byte limit exceeded"
        ),
        wait,
    )?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

async fn stop_and_reap(
    child: &mut super::super::process_tree::ContainedChild,
) -> Result<(), CoreError> {
    // Terminate the entire process group (Unix) or Job Object (Windows) first so
    // grandchild helper processes cannot leak as orphans, then wait on the direct
    // child as cleanup evidence.
    child.terminate_tree();
    match timeout(CLEANUP_GRACE, child.child_mut().wait()).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(_)) | Err(_) => Err(transport_error("Subprocess cleanup did not complete")),
    }
}

/// Drain both pipes and write stdin concurrently under one execution budget
/// for a bare [`Child`] handle.
///
/// Preserved for existing callers outside `subprocess_provider`; one-shot AI CLI
/// providers use [`write_prompt_and_collect_output_contained`] for full
/// descendant process-tree containment (#14406).
pub(crate) async fn write_prompt_and_collect_output(
    child: Child,
    prompt: &str,
    surface_label: &str,
    budget: Duration,
) -> Result<Output, CoreError> {
    write_prompt_and_collect_output_contained(
        super::super::process_tree::ContainedChild::from_existing(child),
        prompt,
        surface_label,
        budget,
    )
    .await
}

/// Drain both pipes and write stdin concurrently under one execution budget,
/// reaping the entire descendant process tree on timeout, error, or cancellation
/// (`MK-SYSOPT-01.2`, #14406).
///
/// Concurrency and host-pressure admission control is enforced at the provider
/// entry boundary (`subprocess_provider::admission`).
pub(crate) async fn write_prompt_and_collect_output_contained(
    mut contained: super::super::process_tree::ContainedChild,
    prompt: &str,
    _surface_label: &str,
    budget: Duration,
) -> Result<Output, CoreError> {
    let deadline = Instant::now().checked_add(budget);
    // Reject before copying: an overlarge caller-owned prompt is not duplicated.
    let prompt = (prompt.len() <= MAX_STDIN_BYTES).then(|| prompt.as_bytes().to_vec());
    let (mut reply, receive) = oneshot::channel();

    tokio::spawn(async move {
        let mut result = if let Some(deadline) = deadline {
            let work = async {
                let prompt = prompt
                    .ok_or_else(|| transport_error("Subprocess stdin byte limit exceeded"))?;
                collect(contained.child_mut(), prompt).await
            };
            tokio::select! {
                biased;
                _ = reply.closed() => None,
                output = timeout_at(deadline, work) => Some(match output {
                    Ok(Ok(output)) if Instant::now() < deadline => Ok(output),
                    Ok(Err(error)) => Err(error),
                    Ok(Ok(_)) | Err(_) => Err(timed_out(budget)),
                }),
            }
        } else {
            Some(Err(timed_out(budget)))
        };
        if !matches!(&result, Some(Ok(_))) {
            if let Err(error) = stop_and_reap(&mut contained).await {
                if result.is_some() {
                    result = Some(Err(error));
                } else {
                    tracing::warn!("Cancelled CLI subprocess cleanup did not complete");
                }
            }
        }
        if let Some(result) = result {
            // A cancellation racing successful completion discards the output.
            let _ = reply.send(result);
        }
    });

    let output = receive
        .await
        .map_err(|_| transport_error("Subprocess supervisor stopped"))??;
    // The supervisor can finish before a delayed caller polls its receiver.
    if deadline.is_none_or(|deadline| Instant::now() >= deadline) {
        return Err(timed_out(budget));
    }
    Ok(output)
}

fn output_file_options() -> Result<tokio::fs::OpenOptions, CoreError> {
    let mut options = tokio::fs::OpenOptions::new();
    options.read(true);
    set_no_follow_flags(&mut options)?;
    Ok(options)
}

// Standard-library custom_flags avoids adding a dependency to the app.
// These are the fcntl ABI values on the supported desktop architectures.
// Linux O_NOFOLLOW is architecture-specific: the arm64 uapi header defines
// 0x8000, while 0x20000 there is O_LARGEFILE and would follow symlinks.
//
// The changed-line mutation lane builds only Linux x86_64, so the other arms
// are cfg-elided there, and `|` -> `^` is equivalent for these disjoint bits.
// The values are cross-checked against libc in
// docs/testing/cli-candidate-transport.md, and the symlink and FIFO tests
// exercise the host value through `read_output_file`.
#[mutants::skip]
fn set_no_follow_flags(options: &mut tokio::fs::OpenOptions) -> Result<(), CoreError> {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    options.custom_flags(0x20000 | 0x800); // O_NOFOLLOW | O_NONBLOCK
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    options.custom_flags(0x8000 | 0x800); // O_NOFOLLOW | O_NONBLOCK
    #[cfg(target_os = "macos")]
    options.custom_flags(0x100 | 0x4); // O_NOFOLLOW | O_NONBLOCK
    #[cfg(windows)]
    options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);

    #[cfg(any(
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ),
        target_os = "macos",
        windows
    ))]
    return Ok(());

    #[cfg(not(any(
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ),
        target_os = "macos",
        windows
    )))]
    {
        let _ = options;
        Err(transport_error(
            "Bounded subprocess output files are unsupported on this platform",
        ))
    }
}

#[cfg(windows)]
// Compiled only for Windows, so the Linux changed-line mutation lane cannot
// build it. Native Windows execution evidence is still required.
#[mutants::skip]
fn reject_reparse_point(metadata: &std::fs::Metadata) -> Result<(), CoreError> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(transport_error(
            "Subprocess output file must not be a reparse point",
        ));
    }
    Ok(())
}

async fn read_output_file(path: &Path) -> Result<Option<String>, CoreError> {
    let file = match output_file_options()?.open(path).await {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => {
            return Err(transport_error(
                "Subprocess output file could not be opened",
            ))
        }
    };
    let metadata = file
        .metadata()
        .await
        .map_err(|_| transport_error("Subprocess output file metadata is unavailable"))?;
    if !metadata.is_file() {
        return Err(transport_error(
            "Subprocess output file must be a regular file",
        ));
    }
    #[cfg(windows)]
    reject_reparse_point(&metadata)?;
    if metadata.len() > MAX_OUTPUT_FILE_BYTES as u64 {
        return Err(transport_error(
            "Subprocess output file byte limit exceeded",
        ));
    }
    // Enforce the read bound too, including growth after the metadata check.
    let bytes = read_limited(
        file,
        MAX_OUTPUT_FILE_BYTES,
        "Subprocess output file byte limit exceeded",
    )
    .await?;
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| transport_error("Subprocess output file is not UTF-8"))
}

/// Read the CLI-created output in its owned temporary directory. Missing/empty
/// files retain the legacy stdout fallback; invalid files are errors, not fallback.
pub(crate) async fn read_bounded_output_file(
    path: &Path,
    started: Instant,
    budget: Duration,
) -> Result<Option<String>, CoreError> {
    remaining_subprocess_budget(started, budget)?;
    let deadline = started
        .checked_add(budget)
        .ok_or_else(|| timed_out(budget))?;
    let result = timeout_at(deadline, read_output_file(path))
        .await
        .map_err(|_| timed_out(budget))?;
    remaining_subprocess_budget(started, budget)?;
    result
}

#[cfg(test)]
#[path = "bounded_output_tests.rs"]
mod tests;
