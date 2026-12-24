//! Consent-gated (`CONS-PC02`), bounded local JSONL tail reader for
//! anonymized background AI coding-agent fleet telemetry (`MK-SYSOPT-01.4`, #14407).
//!
//! # Zero-Byte Fail-Closed Privacy Barrier
//! When telemetry is disabled OR `activity_pattern_consent` (`CONS-PC02`) is
//! `false`, [`LocalAgentFleetTelemetryReader`] returns
//! [`AgentFleetSnapshot::disabled`] immediately without calling `File::open`,
//! `metadata`, or reading a single byte from disk.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use maekon_core::error::CoreError;
use maekon_core::models::agent_fleet::{
    parse_sanitized_jsonl_tail, AgentFleetSnapshot, AgentFleetTelemetryConfig,
};
use maekon_core::ports::agent_fleet::AgentFleetTelemetryPort;

/// Bounded local JSONL tail reader implementing [`AgentFleetTelemetryPort`].
#[derive(Debug, Clone)]
pub struct LocalAgentFleetTelemetryReader {
    config: AgentFleetTelemetryConfig,
    filesystem_access_count: Arc<AtomicU64>,
}

impl LocalAgentFleetTelemetryReader {
    /// Create a reader with the given telemetry configuration.
    #[must_use]
    pub fn new(config: AgentFleetTelemetryConfig) -> Self {
        Self {
            config,
            filesystem_access_count: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Return the total number of filesystem open attempts executed by this
    /// reader. Always remains `0` when disabled or when `CONS-PC02` consent is
    /// denied.
    #[must_use]
    pub fn filesystem_access_count(&self) -> u64 {
        self.filesystem_access_count.load(Ordering::Acquire)
    }

    /// Synchronous implementation of the zero-byte privacy barrier and bounded
    /// incremental tail reader.
    ///
    /// # Errors
    /// Returns [`CoreError::Io`] on unexpected filesystem errors when telemetry
    /// is explicitly enabled and consented. Missing files (`NotFound`) return
    /// an empty enabled snapshot.
    pub fn collect_snapshot_sync(
        &self,
        activity_pattern_consent: bool,
    ) -> Result<AgentFleetSnapshot, CoreError> {
        if !self.config.enabled || !activity_pattern_consent {
            return Ok(AgentFleetSnapshot::disabled(
                self.config.enabled,
                activity_pattern_consent,
            ));
        }

        let Some(path) = self.config.telemetry_path.as_deref() else {
            return Ok(AgentFleetSnapshot::disabled(
                self.config.enabled,
                activity_pattern_consent,
            ));
        };

        self.filesystem_access_count.fetch_add(1, Ordering::AcqRel);
        read_bounded_tail_snapshot(
            path,
            self.config.effective_max_tail_bytes(),
            self.config.effective_max_records(),
        )
    }
}

fn read_bounded_tail_snapshot(
    path: &Path,
    max_tail_bytes: usize,
    max_records: usize,
) -> Result<AgentFleetSnapshot, CoreError> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(AgentFleetSnapshot::from_sanitized_records(
                0,
                false,
                Vec::new(),
                0,
            ));
        }
        Err(err) => return Err(CoreError::Io(err)),
    };

    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(CoreError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "agent fleet telemetry source must be a regular file",
        )));
    }

    let file_len = metadata.len();
    let max_bytes_u64 = max_tail_bytes as u64;
    let truncated_to_tail = file_len > max_bytes_u64;
    if truncated_to_tail {
        file.seek(SeekFrom::Start(file_len - max_bytes_u64))?;
    }

    let initial_cap = usize::try_from(file_len.min(max_bytes_u64)).unwrap_or(max_tail_bytes);
    let mut buf = Vec::with_capacity(initial_cap);
    file.take(max_bytes_u64).read_to_end(&mut buf)?;

    let bytes_read = buf.len() as u64;
    let (records, dropped_tainted_records) =
        parse_sanitized_jsonl_tail(&buf, truncated_to_tail, max_records);

    Ok(AgentFleetSnapshot::from_sanitized_records(
        bytes_read,
        truncated_to_tail,
        records,
        dropped_tainted_records,
    ))
}

#[async_trait]
impl AgentFleetTelemetryPort for LocalAgentFleetTelemetryReader {
    async fn collect_snapshot(
        &self,
        activity_pattern_consent: bool,
    ) -> Result<AgentFleetSnapshot, CoreError> {
        self.collect_snapshot_sync(activity_pattern_consent)
    }

    fn config(&self) -> AgentFleetTelemetryConfig {
        self.config.clone()
    }
}

#[cfg(test)]
mod tests;
