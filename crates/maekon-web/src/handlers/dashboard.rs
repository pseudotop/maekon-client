use axum::extract::{Query, State};
use axum::Json;
use chrono::{NaiveDate, Utc};
use tracing::debug;

use maekon_api_contracts::agent_fleet::DashboardDayWithFleetResponse;
use maekon_api_contracts::dashboard::DashboardDayQuery;

use crate::error::ApiError;
use crate::services::{agent_fleet_service, dashboard_service};
use crate::AppState;

/// GET /api/dashboard/day?date=YYYY-MM-DD — daily timetable + insight +
/// optional local read-only agent-fleet diagnostics.
pub async fn get_dashboard_day(
    State(state): State<AppState>,
    Query(params): Query<DashboardDayQuery>,
) -> Result<Json<DashboardDayWithFleetResponse>, ApiError> {
    let date_str = params
        .date
        .unwrap_or_else(|| Utc::now().format("%Y-%m-%d").to_string());
    debug!("GET /api/dashboard/day date={}", date_str);

    let date = NaiveDate::parse_from_str(&date_str, "%Y-%m-%d")
        .map_err(|e| ApiError::BadRequest(format!("Invalid date format: {e}")))?;

    // Iter-96: CoreError → ApiError via semantic From impl (preserves wire code).
    let digest = dashboard_service::get_or_generate_digest(&state, &date_str, date)
        .await
        .map_err(ApiError::from)?;
    let agent_fleet_diagnostics = agent_fleet_service::collect_dashboard_diagnostics(&state).await;

    Ok(Json(DashboardDayWithFleetResponse {
        digest,
        agent_fleet_diagnostics,
    }))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::Arc;

    use async_trait::async_trait;
    use maekon_api_contracts::agent_fleet::AgentFleetDiagnosticsStatusDto;
    use maekon_core::config_manager::ConfigManager;
    use maekon_core::consent::{ConsentManager, ConsentPermissions};
    use maekon_core::error::CoreError;
    use maekon_core::models::agent_fleet::{
        parse_sanitized_jsonl_tail, AgentFleetSnapshot, MAX_RECORDS,
    };
    use maekon_core::models::daily_digest::DailyDigest;
    use maekon_core::ports::agent_fleet::AgentFleetTelemetryPort;
    use tempfile::TempDir;

    use super::*;

    struct SpyAgentFleetPort {
        enabled: bool,
        raw_jsonl: Vec<u8>,
        fail_with_io: bool,
        reads_attempted: Arc<AtomicU64>,
        last_consent_seen: Arc<AtomicBool>,
    }

    impl SpyAgentFleetPort {
        fn new(enabled: bool, raw_jsonl: impl Into<Vec<u8>>) -> Self {
            Self {
                enabled,
                raw_jsonl: raw_jsonl.into(),
                fail_with_io: false,
                reads_attempted: Arc::new(AtomicU64::new(0)),
                last_consent_seen: Arc::new(AtomicBool::new(false)),
            }
        }
    }

    #[async_trait]
    impl AgentFleetTelemetryPort for SpyAgentFleetPort {
        async fn collect_snapshot(
            &self,
            activity_pattern_consent: bool,
        ) -> Result<AgentFleetSnapshot, CoreError> {
            self.last_consent_seen
                .store(activity_pattern_consent, Ordering::SeqCst);
            if !self.enabled || !activity_pattern_consent {
                return Ok(AgentFleetSnapshot::disabled(
                    self.enabled,
                    activity_pattern_consent,
                ));
            }
            self.reads_attempted.fetch_add(1, Ordering::SeqCst);
            if self.fail_with_io {
                return Err(CoreError::Io(std::io::Error::other("simulated io error")));
            }
            let (records, dropped) =
                parse_sanitized_jsonl_tail(&self.raw_jsonl, false, MAX_RECORDS);
            Ok(AgentFleetSnapshot::from_sanitized_records(
                self.raw_jsonl.len() as u64,
                false,
                records,
                dropped,
            ))
        }

        fn config(&self) -> maekon_core::models::agent_fleet::AgentFleetTelemetryConfig {
            maekon_core::models::agent_fleet::AgentFleetTelemetryConfig {
                enabled: self.enabled,
                ..Default::default()
            }
        }
    }

    fn state_with_config_dir(dir: &TempDir) -> AppState {
        let mut state = crate::test_local_auth::test_app_state_with_event_capacity(8);
        let cfg_mgr = ConfigManager::with_path(dir.path().join("config.json"))
            .expect("create config manager");
        state.core.config_manager = Some(cfg_mgr);
        state
    }

    #[test]
    fn dashboard_day_query_defaults() {
        let json = r#"{}"#;
        let query: DashboardDayQuery = serde_json::from_str(json).unwrap();
        assert!(query.date.is_none());
    }

    #[test]
    fn dashboard_day_query_with_date() {
        let json = r#"{"date": "2026-03-18"}"#;
        let query: DashboardDayQuery = serde_json::from_str(json).unwrap();
        assert_eq!(query.date.as_deref(), Some("2026-03-18"));
    }

    #[tokio::test]
    async fn get_dashboard_day_unconfigured_preserves_daily_digest_backward_compatibility() {
        let state = crate::test_local_auth::test_app_state_with_event_capacity(8);
        let Json(resp) = get_dashboard_day(
            State(state),
            Query(DashboardDayQuery {
                date: Some("2026-12-14".to_string()),
            }),
        )
        .await
        .expect("get_dashboard_day succeeds");

        assert!(resp.agent_fleet_diagnostics.is_none());
        let json_val = serde_json::to_value(&resp).expect("serialize dashboard response");
        assert!(
            !json_val
                .as_object()
                .expect("JSON object")
                .contains_key("agent_fleet_diagnostics"),
            "omitted diagnostics must not emit agent_fleet_diagnostics key"
        );
        let digest: DailyDigest =
            serde_json::from_value(json_val).expect("deserialize legacy DailyDigest");
        assert_eq!(digest.date.to_string(), "2026-12-14");
    }

    #[tokio::test]
    async fn get_dashboard_day_rejects_invalid_date_format() {
        let state = crate::test_local_auth::test_app_state_with_event_capacity(8);
        let err = get_dashboard_day(
            State(state),
            Query(DashboardDayQuery {
                date: Some("not-a-date".to_string()),
            }),
        )
        .await
        .expect_err("invalid date must return BadRequest");
        assert!(matches!(err, ApiError::BadRequest(_)));
    }

    #[tokio::test]
    async fn get_dashboard_day_denies_telemetry_read_without_cons_pc02_consent() {
        let dir = TempDir::new().expect("temp dir");
        let mut state = state_with_config_dir(&dir);

        // No consent.json present -> must fail closed with 0 bytes read and 0 reads attempted.
        let spy = Arc::new(SpyAgentFleetPort::new(
            true,
            b"{\"worktree_hash\":\"0123456789abcdef\",\"owner_hash\":\"fedcba9876543210\",\"runner_kind\":\"cargo_test\",\"queue_wait_ms\":1000}\n".to_vec(),
        ));
        state.analysis.agent_fleet_telemetry = Some(spy.clone());

        let Json(resp) = get_dashboard_day(
            State(state.clone()),
            Query(DashboardDayQuery {
                date: Some("2026-12-14".to_string()),
            }),
        )
        .await
        .expect("get_dashboard_day succeeds when consent missing");

        let diag = resp
            .agent_fleet_diagnostics
            .expect("diagnostics attached when port configured");
        assert_eq!(diag.status, AgentFleetDiagnosticsStatusDto::ConsentRequired);
        assert!(diag.enabled);
        assert!(!diag.consent_granted);
        assert_eq!(diag.bytes_read, 0);
        assert_eq!(diag.summary.record_count, 0);
        assert_eq!(spy.reads_attempted.load(Ordering::SeqCst), 0);
        assert!(!spy.last_consent_seen.load(Ordering::SeqCst));

        // Explicit consent record with activity_pattern_learning = false must also stay closed.
        let consent_mgr = ConsentManager::new(dir.path().join("consent.json"));
        consent_mgr
            .grant_consent(
                ConsentPermissions {
                    screen_capture: true,
                    activity_pattern_learning: false,
                    ..ConsentPermissions::default()
                },
                30,
            )
            .expect("save partial consent");

        let Json(resp_denied) = get_dashboard_day(
            State(state),
            Query(DashboardDayQuery {
                date: Some("2026-12-14".to_string()),
            }),
        )
        .await
        .expect("get_dashboard_day succeeds when CONS-PC02 false");
        let diag_denied = resp_denied
            .agent_fleet_diagnostics
            .expect("diagnostics present");
        assert_eq!(
            diag_denied.status,
            AgentFleetDiagnosticsStatusDto::ConsentRequired
        );
        assert_eq!(diag_denied.bytes_read, 0);
        assert_eq!(spy.reads_attempted.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn get_dashboard_day_exposes_sanitized_multi_worktree_contention_and_drops_tainted_lines()
    {
        let dir = TempDir::new().expect("temp dir");
        let mut state = state_with_config_dir(&dir);

        let consent_mgr = ConsentManager::new(dir.path().join("consent.json"));
        consent_mgr
            .grant_consent(
                ConsentPermissions {
                    activity_pattern_learning: true,
                    ..ConsentPermissions::default()
                },
                30,
            )
            .expect("grant CONS-PC02 consent");

        let fixture = concat!(
            r#"{"worktree_hash":"1111111111111111","owner_hash":"aaaaaaaaaaaaaaaa","runner_kind":"cargo_test","peak_phys_footprint_bytes":2147483648,"queue_wait_ms":2000,"wait_reason":"memory_reservation","bounded_backfill_hit":false,"singleflight_hit":false,"active_workers":4}"#,
            "\n",
            r#"{"worktree_hash":"2222222222222222","owner_hash":"bbbbbbbbbbbbbbbb","runner_kind":"cargo_build","peak_phys_footprint_bytes":1073741824,"queue_wait_ms":1000,"wait_reason":"memory_reservation","bounded_backfill_hit":false,"singleflight_hit":false,"active_workers":2}"#,
            "\n",
            r#"{"worktree_hash":"3333333333333333","owner_hash":"cccccccccccccccc","runner_kind":"cargo_test","raw_path":"/Users/alice/secret-repo"}"#,
            "\n",
            r#"{"worktree_hash":"sk-live-secret-9999","owner_hash":"dddddddddddddddd","runner_kind":"coding_agent"}"#,
            "\n",
            r#"{"worktree_hash":"4444444444444444","owner_hash":"ghp_secretToken12345","runner_kind":"cargo_clippy"}"#,
            "\n",
        );

        let spy = Arc::new(SpyAgentFleetPort::new(true, fixture.as_bytes().to_vec()));
        state.analysis.agent_fleet_telemetry = Some(spy.clone());

        let Json(resp) = get_dashboard_day(
            State(state),
            Query(DashboardDayQuery {
                date: Some("2026-12-14".to_string()),
            }),
        )
        .await
        .expect("get_dashboard_day succeeds with active diagnostics");

        let diag = resp
            .agent_fleet_diagnostics
            .as_ref()
            .expect("active diagnostics present");
        assert_eq!(diag.status, AgentFleetDiagnosticsStatusDto::Active);
        assert!(diag.enabled);
        assert!(diag.consent_granted);
        assert_eq!(diag.bytes_read, fixture.len() as u64);
        assert_eq!(diag.dropped_tainted_records, 3);
        assert_eq!(diag.summary.distinct_worktrees, 2);
        assert_eq!(diag.summary.record_count, 2);
        assert_eq!(diag.summary.total_queue_wait_ms, 3000);
        assert_eq!(diag.summary.memory_reservation_waits, 2);
        assert_eq!(
            diag.summary.dominant_pattern,
            "multi_worktree_memory_backlog"
        );
        assert_eq!(diag.recommendations.len(), 2);
        assert_eq!(diag.recommendations[0].policy, "worker_split_j1");
        assert_eq!(diag.recommendations[0].projected_wait_reduction_ms, 1600);
        assert_eq!(diag.recommendations[0].projected_wait_reduction_bps, 5333);
        assert_eq!(diag.recommendations[1].policy, "bounded_backfill");
        assert_eq!(diag.recommendations[1].projected_wait_reduction_ms, 1050);
        assert_eq!(spy.reads_attempted.load(Ordering::SeqCst), 1);

        let serialized = serde_json::to_string(&resp).expect("serialize full dashboard response");
        for forbidden in ["/Users/", "secret-repo", "sk-live", "ghp_"] {
            assert!(
                !serialized.contains(forbidden),
                "raw sensitive string leaked into API response: {forbidden}"
            );
        }
    }

    #[tokio::test]
    async fn get_dashboard_day_degrades_fail_closed_on_telemetry_port_io_error() {
        let dir = TempDir::new().expect("temp dir");
        let mut state = state_with_config_dir(&dir);

        let consent_mgr = ConsentManager::new(dir.path().join("consent.json"));
        consent_mgr
            .grant_consent(
                ConsentPermissions {
                    activity_pattern_learning: true,
                    ..ConsentPermissions::default()
                },
                30,
            )
            .expect("grant consent");

        let mut spy = SpyAgentFleetPort::new(true, Vec::new());
        spy.fail_with_io = true;
        state.analysis.agent_fleet_telemetry = Some(Arc::new(spy));

        let Json(resp) = get_dashboard_day(
            State(state),
            Query(DashboardDayQuery {
                date: Some("2026-12-14".to_string()),
            }),
        )
        .await
        .expect("dashboard stays available when optional telemetry errors");

        let diag = resp
            .agent_fleet_diagnostics
            .expect("degraded diagnostics attached");
        assert_eq!(diag.status, AgentFleetDiagnosticsStatusDto::Disabled);
        assert!(!diag.enabled);
        assert!(diag.consent_granted);
        assert_eq!(diag.bytes_read, 0);
        assert_eq!(diag.summary.dominant_pattern, "none");
        assert!(diag.recommendations.is_empty());
    }
}
