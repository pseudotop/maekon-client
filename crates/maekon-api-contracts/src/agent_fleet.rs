//! Local dashboard diagnostics DTOs for background AI coding-agent fleet and
//! build-queue telemetry (`MK-SYSOPT-01.4`, #14407).
//!
//! These contracts extend `GET /api/dashboard/day` in a strictly backward-
//! compatible manner via `#[serde(flatten)]` + `skip_serializing_if = "Option::is_none"`
//! so callers without agent-fleet telemetry receive the exact `DailyDigest`
//! JSON payload.

use maekon_core::models::daily_digest::DailyDigest;
use serde::{Deserialize, Serialize};

/// Activation and consent status of local agent-fleet diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AgentFleetDiagnosticsStatusDto {
    #[default]
    Disabled,
    ConsentRequired,
    Active,
}

/// Sanitized contention rollup across background agent/build worktrees.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AgentFleetContentionSummaryDto {
    pub distinct_worktrees: usize,
    pub record_count: usize,
    pub total_queue_wait_ms: u64,
    pub peak_phys_footprint_bytes: u64,
    pub memory_reservation_waits: u64,
    pub swap_pressure_waits: u64,
    pub bounded_backfill_hits: u64,
    pub singleflight_hits: u64,
    pub dominant_pattern: String,
}

/// Read-only counterfactual concurrency coaching recommendation DTO.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AgentFleetCounterfactualRecommendationDto {
    pub policy: String,
    pub baseline_queue_wait_ms: u64,
    pub projected_queue_wait_ms: u64,
    pub projected_wait_reduction_ms: u64,
    /// Projected wait-time reduction in basis points (`10_000` = 100.00%).
    pub projected_wait_reduction_bps: u32,
    pub projected_swap_events_avoided: u64,
    pub advisory_action: String,
}

/// Read-only local diagnostics payload attached to `GET /api/dashboard/day`
/// when `AgentFleetTelemetryPort` is configured.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AgentFleetDiagnosticsDto {
    pub status: AgentFleetDiagnosticsStatusDto,
    pub enabled: bool,
    pub consent_granted: bool,
    pub bytes_read: u64,
    pub truncated_to_tail: bool,
    pub dropped_tainted_records: u64,
    pub summary: AgentFleetContentionSummaryDto,
    pub recommendations: Vec<AgentFleetCounterfactualRecommendationDto>,
}

/// Backward-compatible `GET /api/dashboard/day` response combining `DailyDigest`
/// with optional local agent-fleet diagnostics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DashboardDayWithFleetResponse {
    #[serde(flatten)]
    pub digest: DailyDigest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_fleet_diagnostics: Option<AgentFleetDiagnosticsDto>,
}

#[cfg(test)]
mod tests {
    use chrono::{NaiveDate, Utc};
    use maekon_core::models::ai_summary::AiSummaryArtifact;
    use maekon_core::models::daily_digest::DailyStatistics;
    use std::collections::HashMap;

    use super::*;

    fn sample_digest() -> DailyDigest {
        DailyDigest {
            date: NaiveDate::from_ymd_opt(2026, 12, 14).expect("valid date"),
            insight: None,
            timeline: Vec::new(),
            statistics: DailyStatistics {
                deep_work_hours: 2.5,
                communication_hours: 0.5,
                meeting_hours: 0.0,
                context_switches: 3,
                longest_focus_mins: 90,
                longest_focus_content: "analysis".to_string(),
                regime_distribution: HashMap::new(),
                comparison: None,
            },
            generated_at: Utc::now(),
            digest_provenance: "heuristic".to_string(),
            ai_narrative: AiSummaryArtifact::default(),
        }
    }

    #[test]
    fn none_diagnostics_omits_extension_field_for_full_backward_compatibility() {
        let resp = DashboardDayWithFleetResponse {
            digest: sample_digest(),
            agent_fleet_diagnostics: None,
        };
        let value = serde_json::to_value(&resp).expect("serialize response");
        let obj = value.as_object().expect("JSON object");
        assert!(!obj.contains_key("agent_fleet_diagnostics"));
        assert_eq!(obj.get("date").and_then(|v| v.as_str()), Some("2026-12-14"));

        // Must deserialize seamlessly as both DailyDigest and DashboardDayWithFleetResponse.
        let as_digest: DailyDigest =
            serde_json::from_value(value.clone()).expect("deserialize DailyDigest");
        assert_eq!(as_digest.date, resp.digest.date);

        let roundtrip: DashboardDayWithFleetResponse =
            serde_json::from_value(value).expect("roundtrip response");
        assert!(roundtrip.agent_fleet_diagnostics.is_none());
    }

    #[test]
    fn active_diagnostics_roundtrips_with_summary_and_recommendations() {
        let diagnostics = AgentFleetDiagnosticsDto {
            status: AgentFleetDiagnosticsStatusDto::Active,
            enabled: true,
            consent_granted: true,
            bytes_read: 512,
            truncated_to_tail: false,
            dropped_tainted_records: 2,
            summary: AgentFleetContentionSummaryDto {
                distinct_worktrees: 3,
                record_count: 5,
                total_queue_wait_ms: 4200,
                peak_phys_footprint_bytes: 3 * 1024 * 1024 * 1024,
                memory_reservation_waits: 2,
                swap_pressure_waits: 1,
                bounded_backfill_hits: 1,
                singleflight_hits: 0,
                dominant_pattern: "excessive_parallel_worker_swap_contention".to_string(),
            },
            recommendations: vec![AgentFleetCounterfactualRecommendationDto {
                policy: "worker_split_j1".to_string(),
                baseline_queue_wait_ms: 4200,
                projected_queue_wait_ms: 2100,
                projected_wait_reduction_ms: 2100,
                projected_wait_reduction_bps: 5000,
                projected_swap_events_avoided: 1,
                advisory_action: "Prefer single-worker execution (-j 1)".to_string(),
            }],
        };

        let resp = DashboardDayWithFleetResponse {
            digest: sample_digest(),
            agent_fleet_diagnostics: Some(diagnostics.clone()),
        };

        let json = serde_json::to_string(&resp).expect("serialize active response");
        let decoded: DashboardDayWithFleetResponse =
            serde_json::from_str(&json).expect("deserialize active response");
        assert_eq!(decoded.agent_fleet_diagnostics, Some(diagnostics));
    }

    #[test]
    fn default_status_is_disabled() {
        assert_eq!(
            AgentFleetDiagnosticsStatusDto::default(),
            AgentFleetDiagnosticsStatusDto::Disabled
        );
        let default_dto = AgentFleetDiagnosticsDto::default();
        assert_eq!(default_dto.status, AgentFleetDiagnosticsStatusDto::Disabled);
        assert!(!default_dto.enabled);
        assert!(!default_dto.consent_granted);
        assert_eq!(default_dto.bytes_read, 0);
        assert!(default_dto.recommendations.is_empty());
    }
}
