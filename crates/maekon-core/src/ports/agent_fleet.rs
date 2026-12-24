//! Port for reading sanitized, bounded local background AI coding-agent fleet
//! and build-queue telemetry (`MK-SYSOPT-01.4`, #14407).
//!
//! Implementations MUST enforce the zero-byte fail-closed privacy barrier:
//! whenever telemetry is disabled or `activity_pattern_consent` (`CONS-PC02`)
//! is `false`, return [`AgentFleetSnapshot::disabled`] immediately without
//! opening, stat-ing, or reading any file on disk.

use async_trait::async_trait;

use crate::error::CoreError;
use crate::models::agent_fleet::{AgentFleetSnapshot, AgentFleetTelemetryConfig};

/// Consent-gated local telemetry reader for background agent-fleet queues.
#[async_trait]
pub trait AgentFleetTelemetryPort: Send + Sync {
    /// Collect a bounded, sanitized telemetry snapshot when both configuration
    /// and `activity_pattern_consent` (`CONS-PC02`) permit reading.
    ///
    /// # Errors
    /// Returns `CoreError::Io` or `CoreError::Internal` if an explicitly
    /// enabled and consented read encounters an unexpected I/O failure.
    async fn collect_snapshot(
        &self,
        activity_pattern_consent: bool,
    ) -> Result<AgentFleetSnapshot, CoreError>;

    /// Return the active reader configuration.
    fn config(&self) -> AgentFleetTelemetryConfig;
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DisabledStubPort;

    #[async_trait]
    impl AgentFleetTelemetryPort for DisabledStubPort {
        async fn collect_snapshot(
            &self,
            activity_pattern_consent: bool,
        ) -> Result<AgentFleetSnapshot, CoreError> {
            Ok(AgentFleetSnapshot::disabled(
                false,
                activity_pattern_consent,
            ))
        }

        fn config(&self) -> AgentFleetTelemetryConfig {
            AgentFleetTelemetryConfig::default()
        }
    }

    #[tokio::test]
    async fn default_port_config_is_disabled_fail_closed() {
        let port = DisabledStubPort;
        let cfg = port.config();
        assert!(!cfg.enabled);
        assert!(cfg.telemetry_path.is_none());

        let snap = port
            .collect_snapshot(false)
            .await
            .expect("disabled stub snapshot");
        assert!(!snap.enabled);
        assert!(!snap.consent_granted);
        assert_eq!(snap.bytes_read, 0);
        assert!(snap.records.is_empty());
    }
}
