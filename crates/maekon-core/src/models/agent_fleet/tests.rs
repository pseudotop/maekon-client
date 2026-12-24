use super::*;

fn valid_line() -> String {
    r#"{"timestamp":"2026-12-14T10:00:00Z","worktree_hash":"0123456789abcdef","owner_hash":"fedcba9876543210","runner_kind":"cargo_test","peak_phys_footprint_bytes":2147483648,"queue_wait_ms":1450,"wait_reason":"memory_reservation","bounded_backfill_hit":true,"singleflight_hit":false,"prediction_error_ratio":0.125,"active_workers":4}"#.to_string()
}

#[test]
fn lower_hex_hash_validation_enforces_length_and_charset() {
    assert!(is_valid_lower_hex_hash("0123456789abcdef"));
    assert!(is_valid_lower_hex_hash(&"a".repeat(MAX_HASH_HEX_LEN)));
    assert!(!is_valid_lower_hex_hash("0123456789abcde")); // 15 chars
    assert!(!is_valid_lower_hex_hash(&"a".repeat(MAX_HASH_HEX_LEN + 1)));
    assert!(!is_valid_lower_hex_hash("0123456789abcdeF")); // uppercase F
    assert!(!is_valid_lower_hex_hash("0123456789abcdeg")); // non-hex g
    assert!(!is_valid_lower_hex_hash("0123456789abcd/f")); // slash
}

#[test]
fn tainted_raw_text_detector_catches_paths_flags_envs_and_secrets() {
    let tainted_samples = [
        "/Users/alice/repo",
        "/home/bob/project",
        "/Volumes/Work/wt",
        "/var/tmp/build.log",
        "C:\\Users\\alice\\repo",
        "c:\\repo\\file",
        "\\\\server\\share\\file",
        "cargo test --nocapture",
        "sk-live-secret-token",
        "ghp_1234567890abcdef",
        "github_pat_abcdef123456",
        "Bearer eyJhbGciOiJIUzI1NiJ9",
        "AIzaSyDummyKeyValue",
        "AKIAIOSFODNN7EXAMPLE",
        "API_KEY=supersecret",
        "RUSTFLAGS=-Ctarget-cpu=native",
    ];
    for sample in tainted_samples {
        assert!(
            contains_tainted_raw_text(sample),
            "expected tainted sample to be rejected: {sample}"
        );
    }

    let clean_samples = [
        "0123456789abcdef0123456789abcdef",
        "cargo_test",
        "memory_reservation",
        "2026-12-14T10:00:00Z",
        "a=1",
        "KEY=",
        "KEY= value",
        "1A=value",
        "lower_key=value",
    ];
    for sample in clean_samples {
        assert!(
            !contains_tainted_raw_text(sample),
            "clean sample must not be flagged as tainted: {sample}"
        );
    }
}

#[test]
fn parse_sanitized_jsonl_line_accepts_valid_full_and_minimal_records() {
    let parsed = parse_sanitized_jsonl_line(&valid_line()).expect("valid line must parse");
    assert_eq!(parsed.worktree_hash, "0123456789abcdef");
    assert_eq!(parsed.owner_hash, "fedcba9876543210");
    assert_eq!(parsed.runner_kind, AgentRunnerKind::CargoTest);
    assert_eq!(parsed.peak_phys_footprint_bytes, 2_147_483_648);
    assert_eq!(parsed.queue_wait_ms, 1450);
    assert_eq!(parsed.wait_reason, QueueWaitReason::MemoryReservation);
    assert!(parsed.bounded_backfill_hit);
    assert!(!parsed.singleflight_hit);
    assert!((parsed.prediction_error_ratio - 0.125).abs() < 1e-6);
    assert_eq!(parsed.active_workers, 4);
    assert!(parsed.timestamp.is_some());

    let minimal = r#"{"worktree_hash":"0123456789abcdef","owner_hash":"fedcba9876543210","runner_kind":"coding_agent"}"#;
    let parsed_min = parse_sanitized_jsonl_line(minimal).expect("minimal record must parse");
    assert_eq!(parsed_min.runner_kind, AgentRunnerKind::CodingAgent);
    assert_eq!(parsed_min.wait_reason, QueueWaitReason::None);
    assert_eq!(parsed_min.peak_phys_footprint_bytes, 0);
    assert_eq!(parsed_min.queue_wait_ms, 0);
    assert!(!parsed_min.bounded_backfill_hit);
    assert!(!parsed_min.singleflight_hit);
    assert_eq!(parsed_min.prediction_error_ratio, 0.0);
    assert_eq!(parsed_min.active_workers, 1);
    assert!(parsed_min.timestamp.is_none());
}

#[test]
fn parse_sanitized_jsonl_line_drops_unknown_fields_tainted_values_and_bad_types() {
    let bad_lines = [
        // Non-JSON / non-object
        "not json at all",
        "[1, 2, 3]",
        // Unknown field carrying raw path / secret / args
        r#"{"worktree_hash":"0123456789abcdef","owner_hash":"fedcba9876543210","runner_kind":"cargo_build","raw_path":"/Users/alice/secret"}"#,
        r#"{"worktree_hash":"0123456789abcdef","owner_hash":"fedcba9876543210","runner_kind":"cargo_build","extra_nested":{"token":"sk-12345"}}"#,
        r#"{"worktree_hash":"0123456789abcdef","owner_hash":"fedcba9876543210","runner_kind":"cargo_build","args":["--release"]}"#,
        // Non-hex hashes
        r#"{"worktree_hash":"/Users/alice/wt","owner_hash":"fedcba9876543210","runner_kind":"cargo_build"}"#,
        r#"{"worktree_hash":"0123456789abcdef","owner_hash":"ghp_secret123456","runner_kind":"cargo_build"}"#,
        // Unknown runner kind or wait reason
        r#"{"worktree_hash":"0123456789abcdef","owner_hash":"fedcba9876543210","runner_kind":"raw_shell"}"#,
        r#"{"worktree_hash":"0123456789abcdef","owner_hash":"fedcba9876543210","runner_kind":"cargo_build","wait_reason":"unknown_reason"}"#,
        // Bad timestamp / negative ratio / zero workers / wrong scalar types
        r#"{"worktree_hash":"0123456789abcdef","owner_hash":"fedcba9876543210","runner_kind":"cargo_build","timestamp":"not-a-date"}"#,
        r#"{"worktree_hash":"0123456789abcdef","owner_hash":"fedcba9876543210","runner_kind":"cargo_build","timestamp":12345}"#,
        r#"{"worktree_hash":"0123456789abcdef","owner_hash":"fedcba9876543210","runner_kind":"cargo_build","prediction_error_ratio":-0.1}"#,
        r#"{"worktree_hash":"0123456789abcdef","owner_hash":"fedcba9876543210","runner_kind":"cargo_build","prediction_error_ratio":1e309}"#,
        r#"{"worktree_hash":"0123456789abcdef","owner_hash":"fedcba9876543210","runner_kind":"cargo_build","active_workers":0}"#,
        r#"{"worktree_hash":"0123456789abcdef","owner_hash":"fedcba9876543210","runner_kind":"cargo_build","queue_wait_ms":-5}"#,
        r#"{"worktree_hash":"0123456789abcdef","owner_hash":"fedcba9876543210","runner_kind":"cargo_build","bounded_backfill_hit":"yes"}"#,
        // Tainted text inside a known string field
        r#"{"worktree_hash":"0123456789abcdef","owner_hash":"fedcba9876543210","runner_kind":"cargo_build","timestamp":"2026-12-14T10:00:00Z --flag"}"#,
    ];

    for line in bad_lines {
        assert!(
            parse_sanitized_jsonl_line(line).is_none(),
            "malformed or tainted line must be dropped fail-closed: {line}"
        );
    }
}

#[test]
fn parse_sanitized_jsonl_tail_handles_truncation_invalid_utf8_and_record_cap() {
    let line1 = r#"{"worktree_hash":"1111111111111111","owner_hash":"aaaaaaaaaaaaaaaa","runner_kind":"cargo_build","queue_wait_ms":100}"#;
    let line2 = r#"{"worktree_hash":"2222222222222222","owner_hash":"bbbbbbbbbbbbbbbb","runner_kind":"cargo_test","queue_wait_ms":200,"wait_reason":"swap_pressure","singleflight_hit":true}"#;
    let line3 = r#"{"worktree_hash":"3333333333333333","owner_hash":"cccccccccccccccc","runner_kind":"cargo_mutants","queue_wait_ms":300,"wait_reason":"memory_reservation","bounded_backfill_hit":true}"#;

    let mut payload = Vec::new();
    payload.extend_from_slice(b"partial-leading-cut-without-opening-brace\n");
    payload.extend_from_slice(line1.as_bytes());
    payload.extend_from_slice(b"\r\n   \n");
    payload.extend_from_slice(&[0xff, 0xfe, b'\n']); // invalid UTF-8 -> dropped
    payload.extend_from_slice(b"{\"worktree_hash\":\"bad\",\"cmd\":\"/Users/x/y\"}\n"); // tainted -> dropped
    payload.extend_from_slice(line2.as_bytes());
    payload.extend_from_slice(b"\n");
    payload.extend_from_slice(line3.as_bytes());
    payload.extend_from_slice(b"\n");

    let (records, dropped) = parse_sanitized_jsonl_tail(&payload, true, 2);
    assert_eq!(dropped, 2, "invalid UTF-8 and tainted JSON must both count");
    assert_eq!(
        records.len(),
        2,
        "must retain only the trailing max_records"
    );
    assert_eq!(records[0].worktree_hash, "2222222222222222");
    assert_eq!(records[1].worktree_hash, "3333333333333333");

    // Truncated buffer with no newline at all drops the single partial slice cleanly.
    let (empty, dropped_partial) = parse_sanitized_jsonl_tail(b"half-a-line", true, 10);
    assert!(empty.is_empty());
    assert_eq!(dropped_partial, 0);
}

#[test]
fn snapshot_rollups_and_config_bounds_are_deterministic() {
    let default_cfg = AgentFleetTelemetryConfig::default();
    assert!(!default_cfg.enabled);
    assert!(default_cfg.telemetry_path.is_none());
    assert_eq!(default_cfg.effective_max_tail_bytes(), MAX_TAIL_BYTES);
    assert_eq!(default_cfg.effective_max_records(), MAX_RECORDS);

    let zero_cfg = AgentFleetTelemetryConfig {
        enabled: true,
        telemetry_path: None,
        max_tail_bytes: 0,
        max_records: 0,
    };
    assert_eq!(zero_cfg.effective_max_tail_bytes(), 1);
    assert_eq!(zero_cfg.effective_max_records(), 1);

    let huge_cfg = AgentFleetTelemetryConfig {
        enabled: true,
        telemetry_path: None,
        max_tail_bytes: MAX_TAIL_BYTES * 8,
        max_records: MAX_RECORDS * 8,
    };
    assert_eq!(huge_cfg.effective_max_tail_bytes(), MAX_TAIL_BYTES);
    assert_eq!(huge_cfg.effective_max_records(), MAX_RECORDS);

    let disabled = AgentFleetSnapshot::disabled(true, false);
    assert!(disabled.enabled);
    assert!(!disabled.consent_granted);
    assert_eq!(disabled.bytes_read, 0);
    assert!(disabled.records.is_empty());

    let r1 = parse_sanitized_jsonl_line(&valid_line()).unwrap();
    let r2 = parse_sanitized_jsonl_line(
        r#"{"worktree_hash":"aaaaaaaaaaaaaaaa","owner_hash":"bbbbbbbbbbbbbbbb","runner_kind":"cargo_test","peak_phys_footprint_bytes":4294967296,"queue_wait_ms":550,"wait_reason":"swap_pressure","singleflight_hit":true}"#,
    )
    .unwrap();
    let r3 = parse_sanitized_jsonl_line(
        r#"{"worktree_hash":"0123456789abcdef","owner_hash":"fedcba9876543210","runner_kind":"node_build","peak_phys_footprint_bytes":500000,"queue_wait_ms":100,"wait_reason":"none"}"#,
    )
    .unwrap();

    let snap = AgentFleetSnapshot::from_sanitized_records(1024, true, vec![r1, r2, r3], 3);
    assert!(snap.enabled);
    assert!(snap.consent_granted);
    assert_eq!(snap.bytes_read, 1024);
    assert!(snap.truncated_to_tail);
    assert_eq!(snap.distinct_worktrees, 2);
    assert_eq!(snap.total_queue_wait_ms, 2100);
    assert_eq!(snap.peak_phys_footprint_bytes, 4_294_967_296);
    assert_eq!(snap.memory_reservation_waits, 1);
    assert_eq!(snap.swap_pressure_waits, 1);
    assert_eq!(snap.bounded_backfill_hits, 1);
    assert_eq!(snap.singleflight_hits, 1);
    assert_eq!(snap.dropped_tainted_records, 3);
}

#[test]
fn unknown_clean_field_and_single_invalid_hash_are_rejected_fail_closed() {
    // Unknown field with benign scalar value must still be dropped.
    assert!(parse_sanitized_jsonl_line(
        r#"{"worktree_hash":"0123456789abcdef","owner_hash":"fedcba9876543210","runner_kind":"cargo_build","unknown_clean_key":42}"#
    )
    .is_none());

    // Only worktree_hash invalid (owner_hash valid) -> rejected.
    assert!(parse_sanitized_jsonl_line(
        r#"{"worktree_hash":"short","owner_hash":"fedcba9876543210","runner_kind":"cargo_build"}"#
    )
    .is_none());

    // Only owner_hash invalid (worktree_hash valid) -> rejected.
    assert!(parse_sanitized_jsonl_line(
        r#"{"worktree_hash":"0123456789abcdef","owner_hash":"short","runner_kind":"cargo_build"}"#
    )
    .is_none());
}

#[test]
fn constants_serde_defaults_and_tail_boundaries_are_exact() {
    assert_eq!(MAX_TAIL_BYTES, 262_144);
    assert_eq!(MAX_RECORDS, 512);

    // Direct serde deserialization without active_workers must use default_active_workers() == 1.
    let minimal_json = r#"{"worktree_hash":"0123456789abcdef","owner_hash":"fedcba9876543210","runner_kind":"coding_agent"}"#;
    let direct: AgentFleetRecord =
        serde_json::from_str(minimal_json).expect("deserialize AgentFleetRecord with defaults");
    assert_eq!(direct.active_workers, 1);

    // Env-var assignment exact boundaries: 1-char key rejected, 2-char key with 1-char value accepted.
    assert!(!contains_tainted_raw_text("A=1"));
    assert!(!contains_tainted_raw_text("AB="));
    assert!(contains_tainted_raw_text("AB=1"));
    assert!(contains_tainted_raw_text("A1=x"));
    assert!(contains_tainted_raw_text("prefix A_1=val"));

    // Non-truncated tail read must keep the very first line; exact cap keeps all records.
    let line1 = r#"{"worktree_hash":"1111111111111111","owner_hash":"aaaaaaaaaaaaaaaa","runner_kind":"cargo_build","prediction_error_ratio":0.0,"active_workers":1}"#;
    let line2 = r#"{"worktree_hash":"2222222222222222","owner_hash":"bbbbbbbbbbbbbbbb","runner_kind":"cargo_test","active_workers":2}"#;
    let full = format!("{line1}\n{line2}\n");
    let (records, dropped) = parse_sanitized_jsonl_tail(full.as_bytes(), false, 2);
    assert_eq!(dropped, 0);
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].worktree_hash, "1111111111111111");
    assert_eq!(records[1].worktree_hash, "2222222222222222");

    // Overflowing active_workers (> u16::MAX) is dropped fail-closed.
    assert!(parse_sanitized_jsonl_line(
        r#"{"worktree_hash":"1111111111111111","owner_hash":"aaaaaaaaaaaaaaaa","runner_kind":"cargo_build","active_workers":70000}"#
    )
    .is_none());
}
