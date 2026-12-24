use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use maekon_core::error::CoreError;
use maekon_core::models::activity::SessionStats;
use maekon_core::models::context::{ProcessInfo, UserContext, WindowInfo};
use maekon_core::models::event::{ContextEvent, ProcessDetail};
use maekon_core::models::frame::ProcessedFrame;
use maekon_core::models::system::SystemMetrics;
use maekon_core::ports::monitor::{ActivityMonitor, ProcessMonitor, SystemMonitor};
use maekon_core::ports::storage::MetricsStorage;
use maekon_core::ports::vision::{capture_denied, CaptureRequest, CaptureTrigger, FrameProcessor};
use maekon_monitor::input_activity::InputActivityCollector;
use maekon_storage::frame_storage::FrameFileStorage;
use maekon_storage::sqlite::SqliteStorage;
use tokio::sync::{watch, Notify};

use super::{bounds, full_permissions, RuntimeHarness};
use crate::capture_services::{bind_frame_storage, shared_desktop_observer};
use crate::focus_mode::FocusModeState;
use crate::scheduler::egress_policy::PlatformEgressPolicy;
use crate::scheduler::shared_regime_state::SharedRegimeState;
use crate::scheduler::{Scheduler, SchedulerConfig};

struct StubMonitorPorts;

#[async_trait]
impl SystemMonitor for StubMonitorPorts {
    async fn collect_metrics(&self) -> Result<SystemMetrics, CoreError> {
        Ok(SystemMetrics {
            timestamp: Utc::now(),
            cpu_usage: 0.0,
            memory_used: 0,
            memory_total: 0,
            disk_used: 0,
            disk_total: 0,
            network: None,
            typing_wpm: 0.0,
        })
    }
}

#[async_trait]
impl ActivityMonitor for StubMonitorPorts {
    async fn collect_context(&self) -> Result<UserContext, CoreError> {
        Ok(UserContext {
            timestamp: Utc::now(),
            active_window: Some(WindowInfo {
                title: "Notes".to_string(),
                app_name: "Editor".to_string(),
                app_bundle_id: None,
                pid: 101,
                bounds: Some(bounds(1000, 0, 100, 100)),
            }),
            processes: Vec::new(),
        })
    }
}

#[async_trait]
impl ProcessMonitor for StubMonitorPorts {
    async fn get_active_window(&self) -> Result<Option<WindowInfo>, CoreError> {
        Ok(None)
    }

    async fn get_top_processes(&self, _limit: usize) -> Result<Vec<ProcessInfo>, CoreError> {
        Ok(Vec::new())
    }

    async fn get_detailed_processes(
        &self,
        _foreground_pid: Option<u32>,
        _top_n: usize,
    ) -> Result<Vec<ProcessDetail>, CoreError> {
        Ok(Vec::new())
    }
}

impl CaptureTrigger for StubMonitorPorts {
    fn should_capture(&self, _: &ContextEvent) -> Option<CaptureRequest> {
        None
    }
}

#[async_trait]
impl FrameProcessor for StubMonitorPorts {
    async fn capture_and_process(&self, _: &CaptureRequest) -> Result<ProcessedFrame, CoreError> {
        Err(capture_denied("stub frame processor"))
    }
}

async fn wait_for(notify: &Notify, predicate: impl Fn() -> bool, label: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !predicate() {
        let notified = notify.notified();
        if predicate() {
            return;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            panic!("timed out waiting for {label}");
        }
        let _ = tokio::time::timeout(remaining.min(Duration::from_millis(50)), notified).await;
    }
}

#[tokio::test]
#[serial_test::serial]
async fn scheduler_resolves_shared_authority_and_observer_from_frame_storage() {
    let first_observer = shared_desktop_observer();
    assert!(Arc::ptr_eq(&first_observer, &shared_desktop_observer()));

    let harness = RuntimeHarness::new(true, true);
    let sqlite = Arc::new(SqliteStorage::open_in_memory(30).unwrap());
    let ports = Arc::new(StubMonitorPorts);
    let mut scheduler = Scheduler::new(
        SchedulerConfig::default(),
        ports.clone(),
        ports.clone(),
        ports.clone(),
        ports.clone(),
        ports,
        sqlite.clone(),
        sqlite,
        None,
        None,
    );
    assert!(scheduler.resolve_screen_change_runtime().is_none());

    let inner = Arc::new(
        FrameFileStorage::new(harness.dir.path().to_path_buf(), 100, 30)
            .await
            .unwrap(),
    );
    scheduler.frame_storage = Some(bind_frame_storage(inner, Some(harness.authority.clone())));
    let resolved = scheduler
        .resolve_screen_change_runtime()
        .expect("frame_storage authority must resolve a default runtime");
    assert!(Arc::ptr_eq(&resolved.authority, &harness.authority));
    assert!(Arc::ptr_eq(&resolved.observer, &first_observer));

    let override_scheduler = scheduler.with_screen_change_runtime(harness.runtime.clone());
    let overridden = override_scheduler
        .resolve_screen_change_runtime()
        .expect("explicit runtime override must win");
    assert!(Arc::ptr_eq(&overridden, &harness.runtime));
}

#[tokio::test]
#[serial_test::serial]
async fn scheduler_monitor_loop_drives_change_source_through_revocation_and_resume() {
    let harness = RuntimeHarness::new(true, true);
    let sqlite = Arc::new(SqliteStorage::open_in_memory(30).unwrap());
    sqlite
        .upsert_session(&SessionStats::new("runtime-change-source-session".into()))
        .await
        .unwrap();
    let cfg = harness.config.snapshot();
    let scheduler_cfg = SchedulerConfig {
        poll_interval: Duration::from_millis(15),
        upload_enabled: false,
        privacy_config: cfg.privacy.clone(),
        ..Default::default()
    };
    let policy = Arc::new(
        PlatformEgressPolicy::new(&scheduler_cfg)
            .with_config_manager(Some(harness.config.clone()))
            .with_consent_manager(Some(harness.consent.clone())),
    );
    let ports = Arc::new(StubMonitorPorts);
    let mut scheduler = Scheduler::new(
        scheduler_cfg,
        ports.clone(),
        ports.clone(),
        ports.clone(),
        ports.clone(),
        ports,
        sqlite.clone(),
        sqlite,
        None,
        None,
    )
    .with_consent_manager(harness.consent.clone())
    .with_capture_paused(harness.pause_flag.clone(), harness.pause_state.clone())
    .with_screen_change_runtime(harness.runtime.clone());
    scheduler.config_manager = Some(harness.config.clone());

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let task = scheduler.spawn_monitor_loop(
        Duration::from_millis(15),
        u64::MAX,
        "runtime-change-source-session".into(),
        policy,
        Arc::new(InputActivityCollector::new()),
        None,
        Arc::new(SharedRegimeState::new()),
        Arc::new(FocusModeState::new()),
        shutdown_rx,
        None,
    );

    wait_for(
        &harness.registry.started_notify,
        || harness.registry.start_count() >= 1,
        "gen-1 start",
    )
    .await;
    let gen1 = harness.registry.get(0);
    wait_for(
        &harness.registry.drained_notify,
        || gen1.drain_count() >= 1,
        "gen-1 drain",
    )
    .await;

    assert!(harness.authority.toggle_pause().unwrap());
    wait_for(
        &harness.registry.stopped_notify,
        || gen1.is_stopped(),
        "gen-1 stop on pause",
    )
    .await;

    assert!(!harness.authority.toggle_pause().unwrap());
    wait_for(
        &harness.registry.started_notify,
        || harness.registry.start_count() >= 2,
        "gen-2 start after resume",
    )
    .await;
    let gen2 = harness.registry.get(1);

    harness
        .config
        .update_with(|c| {
            c.vision.privacy_mode = true;
            Ok(())
        })
        .unwrap();
    wait_for(
        &harness.registry.stopped_notify,
        || gen2.is_stopped(),
        "gen-2 stop on privacy_mode",
    )
    .await;

    harness
        .config
        .update_with(|c| {
            c.vision.privacy_mode = false;
            Ok(())
        })
        .unwrap();
    wait_for(
        &harness.registry.started_notify,
        || harness.registry.start_count() >= 3,
        "gen-3 start after privacy_mode off",
    )
    .await;
    let gen3 = harness.registry.get(2);
    harness.consent.revoke_consent().unwrap();
    wait_for(
        &harness.registry.stopped_notify,
        || gen3.is_stopped(),
        "gen-3 stop on consent revocation",
    )
    .await;

    harness
        .consent
        .grant_consent(full_permissions(), 30)
        .unwrap();
    wait_for(
        &harness.registry.started_notify,
        || harness.registry.start_count() >= 4,
        "gen-4 start after consent re-grant",
    )
    .await;
    let gen4 = harness.registry.get(3);
    let _ = shutdown_tx.send(true);
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("monitor loop must exit on shutdown")
        .expect("monitor loop task must succeed");
    assert!(gen4.is_stopped(), "shutdown must stop active listener");
}
