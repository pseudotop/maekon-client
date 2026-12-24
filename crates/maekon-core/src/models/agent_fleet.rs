//! Domain models and fail-closed JSONL sanitizer for local background AI
//! coding-agent fleet and build-queue telemetry (`MK-SYSOPT-01.4`, #14407).
//!
//! All identifiers in this module are strictly anonymized lower-hex hashes; no
//! raw filesystem paths, CLI flags, environment assignments, or secret tokens
//! may enter in-memory models, logs, suggestions, or API responses.

use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Maximum number of trailing bytes read from a local telemetry JSONL file.
pub const MAX_TAIL_BYTES: usize = 256 * 1024;

/// Maximum number of sanitized records retained in memory per snapshot.
pub const MAX_RECORDS: usize = 512;

/// Minimum length (in ASCII lower-hex characters) for anonymized hash fields.
pub const MIN_HASH_HEX_LEN: usize = 16;

/// Maximum length (in ASCII lower-hex characters) for anonymized hash fields.
pub const MAX_HASH_HEX_LEN: usize = 64;

const ALLOWED_FIELDS: &[&str] = &[
    "timestamp",
    "worktree_hash",
    "owner_hash",
    "runner_kind",
    "peak_phys_footprint_bytes",
    "queue_wait_ms",
    "wait_reason",
    "bounded_backfill_hit",
    "singleflight_hit",
    "prediction_error_ratio",
    "active_workers",
];

const TAINTED_SUBSTRINGS: &[&str] = &[
    "/Users/",
    "/home/",
    "/Volumes/",
    "/var/",
    "C:\\",
    "c:\\",
    "\\\\",
    "--",
    "sk-",
    "ghp_",
    "github_pat_",
    "Bearer ",
    "AIza",
    "AKIA",
];

/// Classification of a background coding-agent or local build/test worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AgentRunnerKind {
    #[default]
    Unknown,
    CargoBuild,
    CargoTest,
    CargoMutants,
    CargoClippy,
    NodeBuild,
    PythonTest,
    CodingAgent,
}

/// Reason a background agent or build job waited in the local execution queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum QueueWaitReason {
    #[default]
    None,
    MemoryReservation,
    SwapPressure,
    WorkerLimit,
    LockContention,
    DuplicateRead,
}

/// Sanitized single record emitted by an anonymized local agent/build scheduler.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentFleetRecord {
    #[serde(default)]
    pub timestamp: Option<DateTime<Utc>>,
    pub worktree_hash: String,
    pub owner_hash: String,
    pub runner_kind: AgentRunnerKind,
    #[serde(default)]
    pub peak_phys_footprint_bytes: u64,
    #[serde(default)]
    pub queue_wait_ms: u64,
    #[serde(default)]
    pub wait_reason: QueueWaitReason,
    #[serde(default)]
    pub bounded_backfill_hit: bool,
    #[serde(default)]
    pub singleflight_hit: bool,
    #[serde(default)]
    pub prediction_error_ratio: f32,
    #[serde(default = "default_active_workers")]
    pub active_workers: u16,
}

fn default_active_workers() -> u16 {
    1
}

/// Configuration for the local agent-fleet telemetry reader.
///
/// Defaults to disabled (`enabled = false`) so no file access occurs unless
/// explicitly opted in and paired with live `CONS-PC02` consent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentFleetTelemetryConfig {
    pub enabled: bool,
    pub telemetry_path: Option<PathBuf>,
    pub max_tail_bytes: usize,
    pub max_records: usize,
}

impl Default for AgentFleetTelemetryConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            telemetry_path: None,
            max_tail_bytes: MAX_TAIL_BYTES,
            max_records: MAX_RECORDS,
        }
    }
}

impl AgentFleetTelemetryConfig {
    /// Return the bounded tail byte cap clamped into `1..=MAX_TAIL_BYTES`.
    #[must_use]
    pub fn effective_max_tail_bytes(&self) -> usize {
        self.max_tail_bytes.clamp(1, MAX_TAIL_BYTES)
    }

    /// Return the bounded record cap clamped into `1..=MAX_RECORDS`.
    #[must_use]
    pub fn effective_max_records(&self) -> usize {
        self.max_records.clamp(1, MAX_RECORDS)
    }
}

/// Sanitized, bounded snapshot of local background agent-fleet telemetry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AgentFleetSnapshot {
    pub enabled: bool,
    pub consent_granted: bool,
    pub bytes_read: u64,
    pub truncated_to_tail: bool,
    pub records: Vec<AgentFleetRecord>,
    pub dropped_tainted_records: u64,
    pub distinct_worktrees: usize,
    pub total_queue_wait_ms: u64,
    pub peak_phys_footprint_bytes: u64,
    pub memory_reservation_waits: u64,
    pub swap_pressure_waits: u64,
    pub bounded_backfill_hits: u64,
    pub singleflight_hits: u64,
}

impl AgentFleetSnapshot {
    /// Construct an empty fail-closed snapshot when telemetry is disabled or
    /// consent is denied. Guarantees `bytes_read == 0` and zero records.
    #[must_use]
    pub fn disabled(enabled: bool, consent_granted: bool) -> Self {
        Self {
            enabled,
            consent_granted,
            ..Self::default()
        }
    }

    /// Build a snapshot from already-sanitized records and compute deterministic
    /// contention rollups.
    #[must_use]
    pub fn from_sanitized_records(
        bytes_read: u64,
        truncated_to_tail: bool,
        records: Vec<AgentFleetRecord>,
        dropped_tainted_records: u64,
    ) -> Self {
        let mut worktrees = HashSet::new();
        let mut total_queue_wait_ms: u64 = 0;
        let mut peak_phys_footprint_bytes: u64 = 0;
        let mut memory_reservation_waits: u64 = 0;
        let mut swap_pressure_waits: u64 = 0;
        let mut bounded_backfill_hits: u64 = 0;
        let mut singleflight_hits: u64 = 0;

        for record in &records {
            worktrees.insert(record.worktree_hash.as_str());
            total_queue_wait_ms = total_queue_wait_ms.saturating_add(record.queue_wait_ms);
            peak_phys_footprint_bytes =
                peak_phys_footprint_bytes.max(record.peak_phys_footprint_bytes);
            if record.wait_reason == QueueWaitReason::MemoryReservation {
                memory_reservation_waits = memory_reservation_waits.saturating_add(1);
            }
            if record.wait_reason == QueueWaitReason::SwapPressure {
                swap_pressure_waits = swap_pressure_waits.saturating_add(1);
            }
            if record.bounded_backfill_hit {
                bounded_backfill_hits = bounded_backfill_hits.saturating_add(1);
            }
            if record.singleflight_hit {
                singleflight_hits = singleflight_hits.saturating_add(1);
            }
        }

        Self {
            enabled: true,
            consent_granted: true,
            bytes_read,
            truncated_to_tail,
            distinct_worktrees: worktrees.len(),
            records,
            dropped_tainted_records,
            total_queue_wait_ms,
            peak_phys_footprint_bytes,
            memory_reservation_waits,
            swap_pressure_waits,
            bounded_backfill_hits,
            singleflight_hits,
        }
    }
}

/// Validate that a hash identifier consists solely of 16..=64 lowercase ASCII
/// hexadecimal characters.
#[must_use]
pub fn is_valid_lower_hex_hash(value: &str) -> bool {
    let bytes = value.as_bytes();
    (MIN_HASH_HEX_LEN..=MAX_HASH_HEX_LEN).contains(&bytes.len())
        && bytes.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Return `true` when `raw` contains any forbidden path fragment, CLI flag,
/// environment-variable assignment, or secret token prefix.
#[must_use]
pub fn contains_tainted_raw_text(raw: &str) -> bool {
    TAINTED_SUBSTRINGS.iter().any(|needle| raw.contains(needle)) || has_env_assignment(raw)
}

fn has_env_assignment(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    for (idx, &byte) in bytes.iter().enumerate() {
        if byte != b'=' {
            continue;
        }
        // Require a non-empty, non-whitespace value immediately after '='.
        if bytes.get(idx + 1).is_none_or(u8::is_ascii_whitespace) {
            continue;
        }
        let key_len = bytes[..idx]
            .iter()
            .rev()
            .take_while(|&&b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            .count();
        if key_len >= 2 && bytes[idx - key_len].is_ascii_uppercase() {
            return true;
        }
    }
    false
}

fn is_allowed_field(key: &str) -> bool {
    ALLOWED_FIELDS.contains(&key)
}

fn extract_optional_u64(map: &Map<String, Value>, key: &str) -> Option<u64> {
    match map.get(key) {
        None => Some(0),
        Some(v) => v.as_u64(),
    }
}

fn extract_optional_bool(map: &Map<String, Value>, key: &str) -> Option<bool> {
    match map.get(key) {
        None => Some(false),
        Some(v) => v.as_bool(),
    }
}

fn extract_optional_ratio(map: &Map<String, Value>, key: &str) -> Option<f32> {
    match map.get(key) {
        None => Some(0.0),
        Some(v) => {
            let num = v.as_f64()?;
            if !num.is_finite() || num < 0.0 {
                return None;
            }
            let as_f32 = num as f32;
            if !as_f32.is_finite() {
                return None;
            }
            Some(as_f32)
        }
    }
}

fn extract_optional_workers(map: &Map<String, Value>, key: &str) -> Option<u16> {
    match map.get(key) {
        None => Some(1),
        Some(v) => {
            let raw = v.as_u64()?;
            let workers = u16::try_from(raw).ok()?;
            if workers == 0 {
                return None;
            }
            Some(workers)
        }
    }
}

/// Parse and sanitize one non-empty JSONL line fail-closed.
///
/// Any malformed JSON, unknown field, non-hex hash, invalid enum variant,
/// negative/NaN ratio, or raw path/flag/env/secret text causes the entire
/// record to be dropped (`None`).
#[must_use]
pub fn parse_sanitized_jsonl_line(line: &str) -> Option<AgentFleetRecord> {
    let value: Value = serde_json::from_str(line).ok()?;
    let Value::Object(map) = value else {
        return None;
    };

    if map.keys().any(|key| !is_allowed_field(key)) {
        return None;
    }

    let worktree_hash = map.get("worktree_hash")?.as_str()?;
    let owner_hash = map.get("owner_hash")?.as_str()?;
    if !is_valid_lower_hex_hash(worktree_hash) || !is_valid_lower_hex_hash(owner_hash) {
        return None;
    }

    let runner_kind: AgentRunnerKind =
        serde_json::from_value(map.get("runner_kind")?.clone()).ok()?;

    let timestamp = match map.get("timestamp") {
        None | Some(Value::Null) => None,
        Some(Value::String(ts)) => Some(DateTime::parse_from_rfc3339(ts).ok()?.with_timezone(&Utc)),
        Some(_) => return None,
    };

    let wait_reason: QueueWaitReason = match map.get("wait_reason") {
        None | Some(Value::Null) => QueueWaitReason::None,
        Some(v) => serde_json::from_value(v.clone()).ok()?,
    };

    let peak_phys_footprint_bytes = extract_optional_u64(&map, "peak_phys_footprint_bytes")?;
    let queue_wait_ms = extract_optional_u64(&map, "queue_wait_ms")?;
    let bounded_backfill_hit = extract_optional_bool(&map, "bounded_backfill_hit")?;
    let singleflight_hit = extract_optional_bool(&map, "singleflight_hit")?;
    let prediction_error_ratio = extract_optional_ratio(&map, "prediction_error_ratio")?;
    let active_workers = extract_optional_workers(&map, "active_workers")?;

    Some(AgentFleetRecord {
        timestamp,
        worktree_hash: worktree_hash.to_string(),
        owner_hash: owner_hash.to_string(),
        runner_kind,
        peak_phys_footprint_bytes,
        queue_wait_ms,
        wait_reason,
        bounded_backfill_hit,
        singleflight_hit,
        prediction_error_ratio,
        active_workers,
    })
}

/// Parse a bounded trailing byte slice of a JSONL file into at most
/// `max_records` sanitized records plus a count of dropped tainted/malformed
/// lines.
///
/// When `truncated_to_tail` is `true`, the leading partial line up to and
/// including the first `\n` is skipped cleanly because the read started at an
/// arbitrary byte offset.
#[must_use]
pub fn parse_sanitized_jsonl_tail(
    raw_bytes: &[u8],
    truncated_to_tail: bool,
    max_records: usize,
) -> (Vec<AgentFleetRecord>, u64) {
    let cap = max_records.clamp(1, MAX_RECORDS);
    let mut lines = raw_bytes.split(|&b| b == b'\n');
    if truncated_to_tail {
        // Discard the leading partial slice before the first newline.
        let _ = lines.next();
    }

    let mut retained: VecDeque<AgentFleetRecord> = VecDeque::with_capacity(cap.min(64));
    let mut dropped_tainted_records: u64 = 0;

    for raw_line in lines {
        let trimmed_cr = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if trimmed_cr.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Ok(line) = std::str::from_utf8(trimmed_cr) else {
            dropped_tainted_records = dropped_tainted_records.saturating_add(1);
            continue;
        };
        if let Some(record) = parse_sanitized_jsonl_line(line) {
            if retained.len() == cap {
                retained.pop_front();
            }
            retained.push_back(record);
        } else {
            dropped_tainted_records = dropped_tainted_records.saturating_add(1);
        }
    }

    (retained.into_iter().collect(), dropped_tainted_records)
}

#[cfg(test)]
mod tests;
