use std::fs;
use std::io::Write;
use std::path::PathBuf;

use maekon_core::models::agent_fleet::{
    AgentFleetTelemetryConfig, AgentRunnerKind, QueueWaitReason, MAX_RECORDS, MAX_TAIL_BYTES,
};
use maekon_core::ports::agent_fleet::AgentFleetTelemetryPort;
use tempfile::TempDir;

use super::LocalAgentFleetTelemetryReader;

fn sample_clean_line(worktree_hex: &str, queue_wait_ms: u64, reason: &str) -> String {
    format!(
        r#"{{"timestamp":"2026-12-14T11:00:00Z","worktree_hash":"{worktree_hex}","owner_hash":"fedcba9876543210","runner_kind":"cargo_test","peak_phys_footprint_bytes":1073741824,"queue_wait_ms":{queue_wait_ms},"wait_reason":"{reason}","bounded_backfill_hit":true,"singleflight_hit":false,"prediction_error_ratio":0.2,"active_workers":4}}"#
    )
}

#[tokio::test]
async fn zero_byte_privacy_barrier_never_opens_file_when_consent_denied_or_disabled() {
    // Point at a directory (which would fail with InvalidInput if opened) to
    // prove that neither File::open nor metadata is ever executed.
    let dir = TempDir::new().expect("temp dir");
    let poison_path = dir.path().to_path_buf();

    let enabled_reader = LocalAgentFleetTelemetryReader::new(AgentFleetTelemetryConfig {
        enabled: true,
        telemetry_path: Some(poison_path.clone()),
        max_tail_bytes: MAX_TAIL_BYTES,
        max_records: MAX_RECORDS,
    });

    let denied_snap = enabled_reader
        .collect_snapshot(false)
        .await
        .expect("consent denied must return empty disabled snapshot");
    assert!(denied_snap.enabled);
    assert!(!denied_snap.consent_granted);
    assert_eq!(denied_snap.bytes_read, 0);
    assert!(denied_snap.records.is_empty());
    assert_eq!(
        enabled_reader.filesystem_access_count(),
        0,
        "consent == false must execute 0 filesystem calls"
    );

    let disabled_reader = LocalAgentFleetTelemetryReader::new(AgentFleetTelemetryConfig {
        enabled: false,
        telemetry_path: Some(poison_path),
        max_tail_bytes: MAX_TAIL_BYTES,
        max_records: MAX_RECORDS,
    });
    let disabled_snap = disabled_reader
        .collect_snapshot(true)
        .await
        .expect("disabled config must return empty snapshot");
    assert!(!disabled_snap.enabled);
    assert!(disabled_snap.consent_granted);
    assert_eq!(disabled_snap.bytes_read, 0);
    assert!(disabled_snap.records.is_empty());
    assert_eq!(
        disabled_reader.filesystem_access_count(),
        0,
        "enabled == false must execute 0 filesystem calls"
    );

    // Positive control: enabling + consenting against the directory poison path
    // DOES touch the filesystem, and the directory is refused. Unix opens it and
    // the reader turns it down; Windows denies access to a directory on opening.
    let err = enabled_reader
        .collect_snapshot(true)
        .await
        .expect_err("directory path must be rejected when enabled and consented");
    assert_eq!(enabled_reader.filesystem_access_count(), 1);
    let refusal = if cfg!(target_os = "windows") {
        "os error 5"
    } else {
        "regular file"
    };
    assert!(err.to_string().contains(refusal), "{err}");
}

#[tokio::test]
async fn missing_path_config_and_missing_file_fail_safely() {
    let no_path_reader = LocalAgentFleetTelemetryReader::new(AgentFleetTelemetryConfig {
        enabled: true,
        telemetry_path: None,
        max_tail_bytes: MAX_TAIL_BYTES,
        max_records: MAX_RECORDS,
    });
    let snap = no_path_reader
        .collect_snapshot(true)
        .await
        .expect("none path returns empty disabled snapshot");
    assert_eq!(snap.bytes_read, 0);
    assert!(snap.records.is_empty());
    assert_eq!(no_path_reader.filesystem_access_count(), 0);
    assert!(no_path_reader.config().enabled);

    let dir = TempDir::new().expect("temp dir");
    let absent_file = dir.path().join("does-not-exist.jsonl");
    let absent_reader = LocalAgentFleetTelemetryReader::new(AgentFleetTelemetryConfig {
        enabled: true,
        telemetry_path: Some(absent_file),
        max_tail_bytes: MAX_TAIL_BYTES,
        max_records: MAX_RECORDS,
    });
    let absent_snap = absent_reader
        .collect_snapshot(true)
        .await
        .expect("absent telemetry file returns empty enabled snapshot");
    assert!(absent_snap.enabled);
    assert!(absent_snap.consent_granted);
    assert_eq!(absent_snap.bytes_read, 0);
    assert!(!absent_snap.truncated_to_tail);
    assert!(absent_snap.records.is_empty());
    assert_eq!(absent_reader.filesystem_access_count(), 1);
}

#[tokio::test]
async fn drops_tainted_records_and_retains_only_sanitized_entries() {
    let dir = TempDir::new().expect("temp dir");
    let file_path = dir.path().join("agent_fleet.jsonl");

    let mut file = fs::File::create(&file_path).expect("create fixture");
    writeln!(
        file,
        "{}",
        sample_clean_line("0123456789abcdef", 1200, "memory_reservation")
    )
    .unwrap();
    // Tainted lines with raw paths, API secrets, CLI flags, and env vars
    writeln!(
        file,
        r#"{{"worktree_hash":"0123456789abcdef","owner_hash":"fedcba9876543210","runner_kind":"cargo_test","cwd":"/Users/alice/private-repo"}}"#
    )
    .unwrap();
    writeln!(
        file,
        r#"{{"worktree_hash":"sk-live-secret-9999","owner_hash":"fedcba9876543210","runner_kind":"coding_agent"}}"#
    )
    .unwrap();
    writeln!(
        file,
        r#"{{"worktree_hash":"1111111111111111","owner_hash":"ghp_secretToken1234","runner_kind":"cargo_build"}}"#
    )
    .unwrap();
    writeln!(
        file,
        "{}",
        sample_clean_line("aaaaaaaaaaaaaaaa", 800, "swap_pressure")
    )
    .unwrap();

    let reader = LocalAgentFleetTelemetryReader::new(AgentFleetTelemetryConfig {
        enabled: true,
        telemetry_path: Some(file_path),
        max_tail_bytes: MAX_TAIL_BYTES,
        max_records: MAX_RECORDS,
    });

    let snap = reader
        .collect_snapshot(true)
        .await
        .expect("read sanitized snapshot");
    assert!(snap.enabled);
    assert!(snap.consent_granted);
    assert!(!snap.truncated_to_tail);
    assert!(snap.bytes_read > 0);
    assert_eq!(snap.records.len(), 2);
    assert_eq!(snap.dropped_tainted_records, 3);
    assert_eq!(snap.distinct_worktrees, 2);
    assert_eq!(snap.total_queue_wait_ms, 2000);
    assert_eq!(snap.memory_reservation_waits, 1);
    assert_eq!(snap.swap_pressure_waits, 1);
    assert_eq!(snap.records[0].runner_kind, AgentRunnerKind::CargoTest);
    assert_eq!(snap.records[1].wait_reason, QueueWaitReason::SwapPressure);

    // Verify zero raw sensitive substrings survive in serialized snapshot.
    let serialized = format!("{snap:?}");
    for forbidden in ["/Users/", "private-repo", "sk-live", "ghp_"] {
        assert!(
            !serialized.contains(forbidden),
            "forbidden substring leaked into snapshot: {forbidden}"
        );
    }
}

#[tokio::test]
async fn bounded_tail_read_caps_bytes_and_records_from_file_end() {
    let dir = TempDir::new().expect("temp dir");
    let file_path: PathBuf = dir.path().join("large_fleet.jsonl");
    let mut file = fs::File::create(&file_path).expect("create large fixture");

    for idx in 0..20u64 {
        let hex = format!("{idx:016x}");
        writeln!(
            file,
            "{}",
            sample_clean_line(&hex, 100 + idx, "worker_limit")
        )
        .unwrap();
    }
    file.flush().unwrap();

    let total_len = fs::metadata(&file_path).unwrap().len();
    let tail_cap = 900usize;
    assert!(
        total_len > tail_cap as u64,
        "fixture must exceed tail cap to exercise seeking"
    );

    let reader = LocalAgentFleetTelemetryReader::new(AgentFleetTelemetryConfig {
        enabled: true,
        telemetry_path: Some(file_path.clone()),
        max_tail_bytes: tail_cap,
        max_records: 2,
    });

    let snap = reader.collect_snapshot(true).await.expect("read tail");
    assert!(snap.truncated_to_tail);
    assert_eq!(snap.bytes_read, tail_cap as u64);
    assert_eq!(snap.records.len(), 2);
    // Must retain the final 2 records (indices 18 and 19).
    assert_eq!(snap.records[0].worktree_hash, format!("{:016x}", 18));
    assert_eq!(snap.records[1].worktree_hash, format!("{:016x}", 19));
    assert_eq!(snap.dropped_tainted_records, 0);

    // Exact boundary: when file_len == max_tail_bytes, truncated_to_tail must stay false
    // and the very first record must NOT be skipped.
    let exact_reader = LocalAgentFleetTelemetryReader::new(AgentFleetTelemetryConfig {
        enabled: true,
        telemetry_path: Some(file_path),
        max_tail_bytes: usize::try_from(total_len).expect("fits usize"),
        max_records: MAX_RECORDS,
    });
    let exact_snap = exact_reader
        .collect_snapshot(true)
        .await
        .expect("read exact cap");
    assert!(!exact_snap.truncated_to_tail);
    assert_eq!(exact_snap.bytes_read, total_len);
    assert_eq!(exact_snap.records.len(), 20);
    assert_eq!(exact_snap.records[0].worktree_hash, format!("{:016x}", 0));
}
