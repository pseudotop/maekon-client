use super::*;

fn weekday_from_chrono(day: chrono::Weekday) -> Weekday {
    match day {
        chrono::Weekday::Mon => Weekday::Mon,
        chrono::Weekday::Tue => Weekday::Tue,
        chrono::Weekday::Wed => Weekday::Wed,
        chrono::Weekday::Thu => Weekday::Thu,
        chrono::Weekday::Fri => Weekday::Fri,
        chrono::Weekday::Sat => Weekday::Sat,
        chrono::Weekday::Sun => Weekday::Sun,
    }
}

fn config_manager_with_current_tracking_mute() -> (ConfigManager, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let mgr = ConfigManager::with_path(dir.path().join("config.json")).expect("ConfigManager");
    let now = chrono::Local::now();
    let start = now - ChronoDuration::minutes(30);
    let end = now + ChronoDuration::minutes(30);
    mgr.update_with(|cfg| {
        cfg.tracking_schedule = TrackingScheduleConfig {
            enabled: true,
            windows: vec![TrackingWindow {
                start: start.format("%H:%M").to_string(),
                end: end.format("%H:%M").to_string(),
                days_of_week: vec![weekday_from_chrono(start.weekday())],
                label: "test mute".to_string(),
            }],
            timezone: "Local".to_string(),
        };
        Ok(())
    })
    .expect("update config");
    (mgr, dir)
}

fn upload_policy_with_telemetry_consent(
    consent_manager: Arc<ConsentManager>,
) -> Arc<PlatformEgressPolicy> {
    let config = SchedulerConfig {
        upload_enabled: true,
        external_data_policy: ExternalDataPolicy::PiiFilterStrict,
        ..Default::default()
    };
    Arc::new(PlatformEgressPolicy::new(&config).with_consent_manager(Some(consent_manager)))
}

fn upload_policy_with_tracking_schedule(
    consent_manager: Arc<ConsentManager>,
    config_manager: ConfigManager,
) -> Arc<PlatformEgressPolicy> {
    let config = SchedulerConfig {
        upload_enabled: true,
        external_data_policy: ExternalDataPolicy::PiiFilterStrict,
        ..Default::default()
    };
    Arc::new(
        PlatformEgressPolicy::new(&config)
            .with_consent_manager(Some(consent_manager))
            .with_config_manager(Some(config_manager)),
    )
}

#[tokio::test(start_paused = true)]
async fn batch_flush_respects_tracking_schedule_mute() {
    let dir = tempfile::tempdir().expect("tempdir");
    let consent_manager = Arc::new(ConsentManager::new(dir.path().join("consent.json")));
    consent_manager
        .grant_consent(
            ConsentPermissions {
                telemetry: true,
                ..Default::default()
            },
            30,
        )
        .expect("grant telemetry consent");

    let (config_manager, _config_dir) = config_manager_with_current_tracking_mute();
    let batch_sink = Arc::new(CountingBatchSink::default());
    let scheduler = scheduler_with_batch_sink(batch_sink.clone());
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let handle = scheduler.spawn_sync_loop(
        Duration::from_secs(30),
        upload_policy_with_tracking_schedule(consent_manager, config_manager),
        shutdown_rx,
    );

    tokio::task::yield_now().await;
    assert_eq!(
        batch_sink.flushes.load(Ordering::SeqCst),
        0,
        "batch upload flush must not leave the device during tracking-schedule mute"
    );

    shutdown_tx.send(true).expect("send shutdown");
    handle.await.expect("sync loop join");
}

#[tokio::test(start_paused = true)]
async fn heartbeat_loop_picks_up_telemetry_consent_grant_and_revoke_per_tick() {
    let dir = tempfile::tempdir().expect("tempdir");
    let consent_manager = Arc::new(ConsentManager::new(dir.path().join("consent.json")));
    consent_manager
        .grant_consent(
            ConsentPermissions {
                telemetry: false,
                ..Default::default()
            },
            30,
        )
        .expect("seed telemetry consent off");

    let api_client = Arc::new(CountingApiClient::default());
    let scheduler = scheduler_with_api(api_client.clone());
    let (_shutdown_tx, shutdown_rx) = watch::channel(false);
    let handle = scheduler.spawn_heartbeat_loop(
        Duration::from_secs(30),
        "session-test".to_string(),
        upload_policy_with_telemetry_consent(consent_manager.clone()),
        shutdown_rx,
    );

    tokio::task::yield_now().await;
    assert_eq!(
        api_client.heartbeats.load(Ordering::SeqCst),
        0,
        "startup telemetry=false must not emit a heartbeat"
    );

    consent_manager
        .grant_consent(
            ConsentPermissions {
                telemetry: true,
                ..Default::default()
            },
            30,
        )
        .expect("grant telemetry consent");
    tokio::time::advance(Duration::from_secs(30)).await;
    tokio::task::yield_now().await;
    assert_eq!(
        api_client.heartbeats.load(Ordering::SeqCst),
        1,
        "heartbeat loop must keep running and observe telemetry grant on a later tick"
    );

    consent_manager
        .revoke_consent()
        .expect("revoke telemetry consent");
    tokio::time::advance(Duration::from_secs(30)).await;
    tokio::task::yield_now().await;
    assert_eq!(
        api_client.heartbeats.load(Ordering::SeqCst),
        1,
        "heartbeat loop must observe telemetry revoke on a later tick"
    );

    handle.abort();
}

/// Drive the heartbeat interval under the paused clock until at least
/// `target` heartbeats have been sent, then return.
async fn advance_until_heartbeats(api: &CountingApiClient, target: usize) {
    for _ in 0..100 {
        if api.heartbeats.load(Ordering::SeqCst) >= target {
            return;
        }
        tokio::time::advance(Duration::from_secs(30)).await;
        tokio::task::yield_now().await;
    }
    panic!(
        "heartbeat count never reached {target} (stuck at {})",
        api.heartbeats.load(Ordering::SeqCst)
    );
}

#[tokio::test(start_paused = true)]
async fn heartbeat_writes_server_health_flag_both_directions() {
    let dir = tempfile::tempdir().expect("tempdir");
    let consent_manager = Arc::new(ConsentManager::new(dir.path().join("consent.json")));
    consent_manager
        .grant_consent(
            ConsentPermissions {
                telemetry: true,
                ..Default::default()
            },
            30,
        )
        .expect("grant telemetry consent");

    let api_client = Arc::new(CountingApiClient::default());
    let server = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let llm = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let cli = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let scheduler = scheduler_with_api(api_client.clone()).with_health_flags(
        server.clone(),
        llm.clone(),
        cli.clone(),
    );
    let (_shutdown_tx, shutdown_rx) = watch::channel(false);
    let handle = scheduler.spawn_heartbeat_loop(
        Duration::from_secs(30),
        "session-test".to_string(),
        upload_policy_with_telemetry_consent(consent_manager.clone()),
        shutdown_rx,
    );

    advance_until_heartbeats(&api_client, 1).await;
    assert!(
        server.load(std::sync::atomic::Ordering::Relaxed),
        "a successful heartbeat must flip server health healthy"
    );

    api_client.fail_heartbeat.store(true, Ordering::SeqCst);
    let before = api_client.heartbeats.load(Ordering::SeqCst);
    advance_until_heartbeats(&api_client, before + 1).await;
    assert!(
        !server.load(std::sync::atomic::Ordering::Relaxed),
        "a failed heartbeat must flip server health unhealthy"
    );

    api_client.fail_heartbeat.store(false, Ordering::SeqCst);
    let before = api_client.heartbeats.load(Ordering::SeqCst);
    advance_until_heartbeats(&api_client, before + 1).await;
    assert!(
        server.load(std::sync::atomic::Ordering::Relaxed),
        "a recovered heartbeat must flip server health healthy again"
    );

    assert!(llm.load(std::sync::atomic::Ordering::Relaxed));
    assert!(cli.load(std::sync::atomic::Ordering::Relaxed));

    handle.abort();
}

#[tokio::test]
async fn successful_batch_upload_confirms_server_health() {
    let dir = tempfile::tempdir().expect("tempdir");
    let consent_manager = Arc::new(ConsentManager::new(dir.path().join("consent.json")));
    consent_manager
        .grant_consent(
            ConsentPermissions {
                telemetry: true,
                ..Default::default()
            },
            30,
        )
        .expect("grant telemetry consent");

    let batch_sink = Arc::new(CountingBatchSink::default());
    let server = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let llm = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let cli = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let scheduler = scheduler_with_batch_sink(batch_sink.clone()).with_health_flags(
        server.clone(),
        llm.clone(),
        cli.clone(),
    );
    let (_shutdown_tx, shutdown_rx) = watch::channel(false);
    let handle = scheduler.spawn_sync_loop(
        Duration::from_millis(10),
        upload_policy_with_telemetry_consent(consent_manager.clone()),
        shutdown_rx,
    );

    let flush_observed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if batch_sink.flushes.load(Ordering::SeqCst) >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    flush_observed.expect("sync loop must flush at least once under granted telemetry consent");
    assert!(
        server.load(std::sync::atomic::Ordering::Relaxed),
        "a successful batch upload must confirm the server reachable"
    );

    handle.abort();
}
