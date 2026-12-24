mod monitor_loop;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use maekon_core::config_manager::ConfigManager;
use maekon_core::consent::{ConsentManager, ConsentPermissions};
use maekon_core::error::CoreError;
use maekon_core::error_codes::InternalCode;
use maekon_core::models::context::WindowBounds;
use maekon_core::models::dirty_region::DirtyRect;
use maekon_core::ports::consent_manager::{ConsentGate, ConsentManagerPort};
use maekon_core::ports::dirty_region::ScreenChangeSource;
use maekon_core::ports::vision::{
    capture_denied, CaptureAccess, CaptureAuthority, CaptureObservationError, CaptureObserver,
    CapturePauseState, CapturePermit, CaptureScene, CaptureWindow,
};
use maekon_vision::dirty_region::mask::ScreenRect;
use maekon_vision::dirty_region::{ChangeListener, ListenerChanges};
use maekon_vision::ring_buffer::CaptureRingBuffer;
use tokio::sync::Notify;

use super::{
    default_platform_listener_enabled, step_source, MonitorChangeSource, ScreenChangeObservation,
    ScreenChangeRuntime,
};
use crate::capture_services::authority_with_observer;
use crate::scheduler::loops::monitor_phases::{
    discard_closed_capture_cache, CaptureCacheDecision, CaptureCacheEpoch, MonitorTickPermission,
};

pub(super) fn bounds(x: i32, y: i32, width: u32, height: u32) -> WindowBounds {
    WindowBounds {
        x,
        y,
        width,
        height,
    }
}

fn window(native_id: u64, app: &str, title: &str, area: WindowBounds) -> CaptureWindow {
    CaptureWindow {
        native_id,
        pid: 100 + native_id as u32,
        app_name: app.to_string(),
        title: title.to_string(),
        bounds: area,
    }
}

fn allowed_editor_scene() -> CaptureScene {
    let editor = window(1, "Editor", "Notes", bounds(1000, 0, 100, 100));
    CaptureScene {
        foreground: editor.clone(),
        display_id: 7,
        display_bounds: bounds(1000, 0, 200, 100),
        windows: vec![editor],
    }
}

fn scene_with_background(background: CaptureWindow) -> CaptureScene {
    let mut base = allowed_editor_scene();
    base.windows.push(background);
    base
}

fn scene_with_foreground(foreground: CaptureWindow) -> CaptureScene {
    CaptureScene {
        foreground: foreground.clone(),
        display_id: 7,
        display_bounds: bounds(1000, 0, 200, 100),
        windows: vec![foreground],
    }
}

fn vault_background() -> CaptureWindow {
    window(2, "Vault", "Secrets", bounds(1100, 0, 50, 50))
}

fn vault_foreground() -> CaptureWindow {
    window(3, "Vault", "Secrets", bounds(1000, 0, 100, 100))
}

fn sensitive_title_background() -> CaptureWindow {
    window(
        4,
        "Browser",
        "Q4 SecretPayroll Sheet",
        bounds(1100, 0, 50, 50),
    )
}

pub(super) fn full_permissions() -> ConsentPermissions {
    ConsentPermissions {
        screen_capture: true,
        app_usage_analytics: true,
        window_title_collection: true,
        ocr_processing: true,
        activity_pattern_learning: true,
        ..Default::default()
    }
}

fn dirty_rect(left: u32, top: u32, right: u32, bottom: u32) -> DirtyRect {
    DirtyRect {
        left,
        top,
        right,
        bottom,
    }
}

fn changes(rects: &[(i64, i64, i64, i64)], windows_changed: bool) -> ListenerChanges {
    ListenerChanges {
        rects: rects
            .iter()
            .map(|&(left, top, right, bottom)| ScreenRect {
                left,
                top,
                right,
                bottom,
            })
            .collect(),
        windows_changed,
    }
}

pub(super) struct ScriptedObserver {
    permitted: AtomicBool,
    steady: Mutex<Result<CaptureScene, CaptureObservationError>>,
    scripted: Mutex<VecDeque<Result<CaptureScene, CaptureObservationError>>>,
}

impl ScriptedObserver {
    fn new(scene: CaptureScene) -> Arc<Self> {
        Arc::new(Self {
            permitted: AtomicBool::new(true),
            steady: Mutex::new(Ok(scene)),
            scripted: Mutex::new(VecDeque::new()),
        })
    }

    fn set_steady(&self, scene: Result<CaptureScene, CaptureObservationError>) {
        *self.steady.lock().unwrap() = scene;
    }

    fn enqueue(
        &self,
        scenes: impl IntoIterator<Item = Result<CaptureScene, CaptureObservationError>>,
    ) {
        self.scripted.lock().unwrap().extend(scenes);
    }
}

impl CaptureObserver for ScriptedObserver {
    fn check_permission(&self) -> Result<(), CaptureObservationError> {
        if self.permitted.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err(CaptureObservationError::PermissionDenied)
        }
    }

    fn observe(&self, display_id: Option<u32>) -> Result<CaptureScene, CaptureObservationError> {
        self.check_permission()?;
        let next = self
            .scripted
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| self.steady.lock().unwrap().clone());
        if let Ok(ref scene) = next {
            if display_id.is_some_and(|id| id != scene.display_id) {
                return Err(CaptureObservationError::GeometryUnavailable);
            }
        }
        next
    }
}

pub(super) struct RecordedListener {
    pub(super) generation: usize,
    queued: Mutex<VecDeque<Result<ListenerChanges, CoreError>>>,
    stopped: AtomicBool,
    drains: AtomicUsize,
    drained_notify: Arc<Notify>,
    stopped_notify: Arc<Notify>,
}

impl RecordedListener {
    fn new(
        generation: usize,
        drained_notify: Arc<Notify>,
        stopped_notify: Arc<Notify>,
    ) -> Arc<Self> {
        Arc::new(Self {
            generation,
            queued: Mutex::new(VecDeque::new()),
            stopped: AtomicBool::new(false),
            drains: AtomicUsize::new(0),
            drained_notify,
            stopped_notify,
        })
    }

    fn push(&self, result: Result<ListenerChanges, CoreError>) {
        self.queued.lock().unwrap().push_back(result);
    }

    pub(super) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    pub(super) fn drain_count(&self) -> usize {
        self.drains.load(Ordering::SeqCst)
    }
}

struct SharedListenerHandle(Arc<RecordedListener>);

impl ChangeListener for SharedListenerHandle {
    fn drain(&self) -> Result<ListenerChanges, CoreError> {
        self.0.drains.fetch_add(1, Ordering::SeqCst);
        self.0.drained_notify.notify_waiters();
        if self.0.stopped.load(Ordering::SeqCst) {
            return Err(capture_denied("listener stopped"));
        }
        let next = self.0.queued.lock().unwrap().pop_front();
        next.unwrap_or_else(|| Ok(ListenerChanges::default()))
    }

    fn stop(&self) {
        self.0.stopped.store(true, Ordering::SeqCst);
        self.0.queued.lock().unwrap().clear();
        self.0.stopped_notify.notify_waiters();
    }

    fn name(&self) -> &str {
        "runtime-test-listener"
    }
}

impl Drop for SharedListenerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(super) struct ListenerRegistry {
    enabled: AtomicBool,
    starts: AtomicUsize,
    listeners: Mutex<Vec<Arc<RecordedListener>>>,
    pub(super) started_notify: Arc<Notify>,
    pub(super) drained_notify: Arc<Notify>,
    pub(super) stopped_notify: Arc<Notify>,
}

impl ListenerRegistry {
    fn new(enabled: bool) -> Arc<Self> {
        Arc::new(Self {
            enabled: AtomicBool::new(enabled),
            starts: AtomicUsize::new(0),
            listeners: Mutex::new(Vec::new()),
            started_notify: Arc::new(Notify::new()),
            drained_notify: Arc::new(Notify::new()),
            stopped_notify: Arc::new(Notify::new()),
        })
    }

    fn factory(self: &Arc<Self>) -> super::ChangeListenerFactory {
        let registry = self.clone();
        Arc::new(move |permit: CapturePermit| {
            let generation = registry.starts.fetch_add(1, Ordering::SeqCst) + 1;
            if permit.check(CaptureAccess::Retain).is_err()
                || !registry.enabled.load(Ordering::SeqCst)
            {
                return None;
            }
            let listener = RecordedListener::new(
                generation,
                registry.drained_notify.clone(),
                registry.stopped_notify.clone(),
            );
            registry.listeners.lock().unwrap().push(listener.clone());
            registry.started_notify.notify_waiters();
            Some(Box::new(SharedListenerHandle(listener)) as Box<dyn ChangeListener>)
        })
    }

    pub(super) fn start_count(&self) -> usize {
        self.starts.load(Ordering::SeqCst)
    }

    fn latest(&self) -> Arc<RecordedListener> {
        self.listeners
            .lock()
            .unwrap()
            .last()
            .cloned()
            .expect("expected at least one started listener")
    }

    pub(super) fn get(&self, index: usize) -> Arc<RecordedListener> {
        self.listeners
            .lock()
            .unwrap()
            .get(index)
            .cloned()
            .expect("expected listener generation")
    }
}

pub(super) struct RuntimeHarness {
    pub(super) dir: tempfile::TempDir,
    pub(super) config: ConfigManager,
    pub(super) consent: Arc<ConsentManager>,
    pub(super) pause_flag: Arc<AtomicBool>,
    pub(super) pause_state: Arc<CapturePauseState>,
    pub(super) observer: Arc<ScriptedObserver>,
    pub(super) authority: Arc<dyn CaptureAuthority>,
    pub(super) registry: Arc<ListenerRegistry>,
    pub(super) runtime: Arc<ScreenChangeRuntime>,
}

impl RuntimeHarness {
    pub(super) fn new(listener_enabled: bool, grant_consent: bool) -> Self {
        crate::scheduler::set_battery_saver_active_for_scheduler(false);
        let dir = tempfile::tempdir().unwrap();
        let config = ConfigManager::with_paths(dir.path().join("config.json"), None).unwrap();
        config
            .update_with(|cfg| {
                cfg.vision.capture_enabled = true;
                cfg.vision.privacy_mode = false;
                cfg.monitor.activity_events_enabled = true;
                cfg.schedule.active_hours_enabled = false;
                cfg.schedule.pause_on_battery_saver = false;
                cfg.tracking_schedule.enabled = false;
                cfg.privacy.excluded_apps = vec!["Vault".to_string()];
                cfg.privacy.excluded_title_patterns = vec!["*SecretPayroll*".to_string()];
                cfg.privacy.auto_exclude_sensitive = true;
                Ok(())
            })
            .unwrap();
        let consent = Arc::new(ConsentManager::new(dir.path().join("consent.json")));
        if grant_consent {
            consent.grant_consent(full_permissions(), 30).unwrap();
        }
        let pause_flag = Arc::new(AtomicBool::new(false));
        let pause_state = Arc::new(CapturePauseState::new(pause_flag.clone()));
        let observer = ScriptedObserver::new(allowed_editor_scene());
        let authority = authority_with_observer(
            config.clone(),
            consent.clone(),
            pause_state.clone(),
            observer.clone(),
        );
        let registry = ListenerRegistry::new(listener_enabled);
        let runtime = Arc::new(ScreenChangeRuntime::with_listener_factory(
            authority.clone(),
            observer.clone(),
            registry.factory(),
        ));
        Self {
            dir,
            config,
            consent,
            pause_flag,
            pause_state,
            observer,
            authority,
            registry,
            runtime,
        }
    }

    fn tick_decision(&self, epoch: &mut CaptureCacheEpoch) -> CaptureCacheDecision {
        let cfg = self.config.snapshot();
        let consent_port: Arc<dyn ConsentManagerPort> = self.consent.clone();
        let consent_snap = ConsentGate::from_ref(Some(&consent_port)).permissions_snapshot();
        let paused = self.pause_flag.load(Ordering::Acquire);
        let perm = MonitorTickPermission::evaluate(Some(&cfg), &consent_snap, paused);
        epoch.observe(perm.allows_capture_cache(), &self.pause_state)
    }
}

#[test]
fn default_platform_listener_only_enables_validated_linux_x11() {
    assert!(default_platform_listener_enabled("linux", true));
    assert!(!default_platform_listener_enabled("linux", false));
    assert!(!default_platform_listener_enabled("windows", true));
    assert!(!default_platform_listener_enabled("windows", false));
    assert!(!default_platform_listener_enabled("macos", true));
    assert!(!default_platform_listener_enabled("macos", false));
}

#[cfg(not(target_os = "linux"))]
#[tokio::test]
#[serial_test::serial]
async fn default_runtime_falls_back_to_capture_comparison_on_unvalidated_platforms() {
    let harness = RuntimeHarness::new(true, true);
    let default_runtime = Arc::new(ScreenChangeRuntime::default_platform(
        harness.authority.clone(),
        harness.observer.clone(),
    ));
    let mut source = MonitorChangeSource::new(Some(default_runtime));
    let mut epoch = CaptureCacheEpoch::default();
    assert_eq!(
        source.observe_tick(harness.tick_decision(&mut epoch)).await,
        ScreenChangeObservation::CaptureComparison
    );
    assert!(matches!(
        source.selected_source(),
        Some(ScreenChangeSource::CaptureComparison)
    ));
}

#[tokio::test]
#[serial_test::serial]
async fn runtime_selects_regions_or_falls_back_to_capture_comparison() {
    let harness = RuntimeHarness::new(true, true);
    let mut epoch = CaptureCacheEpoch::default();
    let mut change_source = MonitorChangeSource::new(Some(harness.runtime.clone()));

    let first = change_source
        .observe_tick(harness.tick_decision(&mut epoch))
        .await;
    assert!(matches!(
        first,
        ScreenChangeObservation::Observed(ref regions) if regions.is_empty()
    ));
    assert!(matches!(
        change_source.selected_source(),
        Some(ScreenChangeSource::Regions(_))
    ));
    assert_eq!(harness.registry.start_count(), 1);

    harness
        .registry
        .latest()
        .push(Ok(changes(&[(990, 10, 1020, 30)], false)));
    let ScreenChangeObservation::Observed(regions) = change_source
        .observe_tick(harness.tick_decision(&mut epoch))
        .await
    else {
        panic!("expected observed dirty regions");
    };
    assert_eq!(regions.rects(), &[dirty_rect(0, 10, 20, 30)]);

    let unsupported = RuntimeHarness::new(false, true);
    let mut unsupported_epoch = CaptureCacheEpoch::default();
    let mut unsupported_source = MonitorChangeSource::new(Some(unsupported.runtime.clone()));
    for _ in 0..2 {
        assert_eq!(
            unsupported_source
                .observe_tick(unsupported.tick_decision(&mut unsupported_epoch))
                .await,
            ScreenChangeObservation::CaptureComparison
        );
    }
    assert_eq!(unsupported.registry.start_count(), 1);
    let (next_latched, sync_obs) = step_source(
        &unsupported.runtime,
        Some(ScreenChangeSource::CaptureComparison),
    );
    assert!(matches!(
        next_latched,
        Some(ScreenChangeSource::CaptureComparison)
    ));
    assert_eq!(sync_obs, ScreenChangeObservation::CaptureComparison);

    let denied_init = RuntimeHarness::new(true, false);
    let mut denied_source = MonitorChangeSource::new(Some(denied_init.runtime.clone()));
    let open_override = CaptureCacheDecision {
        preserve: true,
        proceed: true,
        pause_epoch: Some(0),
    };
    assert_eq!(
        denied_source.observe_tick(open_override).await,
        ScreenChangeObservation::CaptureComparison
    );
    assert_eq!(denied_init.registry.start_count(), 0);
    assert!(denied_source.selected_source().is_none());

    denied_init
        .consent
        .grant_consent(full_permissions(), 30)
        .unwrap();
    assert!(matches!(
        denied_source.observe_tick(open_override).await,
        ScreenChangeObservation::Observed(_)
    ));
    assert_eq!(denied_init.registry.start_count(), 1);

    let mut unwired = MonitorChangeSource::new(None);
    assert_eq!(
        unwired.observe_tick(open_override).await,
        ScreenChangeObservation::Closed
    );
}

#[tokio::test]
#[serial_test::serial]
async fn runtime_revocation_stops_listener_and_reopens_fresh_generation() {
    #[derive(Clone, Copy)]
    enum Axis {
        Pause,
        PauseAba,
        PrivacyMode,
        ConsentRevoked,
        ScreenCaptureOff,
    }

    for axis in [
        Axis::Pause,
        Axis::PauseAba,
        Axis::PrivacyMode,
        Axis::ConsentRevoked,
        Axis::ScreenCaptureOff,
    ] {
        let harness = RuntimeHarness::new(true, true);
        let mut epoch = CaptureCacheEpoch::default();
        let mut source = MonitorChangeSource::new(Some(harness.runtime.clone()));
        let ring = CaptureRingBuffer::new(3, 2, 0.5);
        let (mut frame, mut ocr, mut focused, mut summary) = (None, Vec::new(), None, None);

        let decision = harness.tick_decision(&mut epoch);
        assert!(matches!(
            source.observe_tick(decision).await,
            ScreenChangeObservation::Observed(_)
        ));
        let gen1 = harness.registry.get(0);
        assert_eq!(gen1.generation, 1);
        gen1.push(Ok(changes(&[(1000, 0, 1050, 50)], false)));
        let drains_before = gen1.drain_count();
        let stale_open = CaptureCacheDecision {
            preserve: true,
            proceed: true,
            pause_epoch: decision.pause_epoch,
        };

        match axis {
            Axis::Pause => {
                assert!(harness.authority.toggle_pause().unwrap());
                assert_eq!(
                    source.observe_tick(stale_open).await,
                    ScreenChangeObservation::NotObserved
                );
                assert!(gen1.is_stopped());
                assert_eq!(gen1.drain_count(), drains_before);
                let closed = harness.tick_decision(&mut epoch);
                assert!(discard_closed_capture_cache(
                    closed,
                    &ring,
                    &mut frame,
                    &mut ocr,
                    &mut focused,
                    &mut summary,
                    None
                ));
                assert_eq!(
                    source.observe_tick(closed).await,
                    ScreenChangeObservation::Closed
                );
                assert!(!harness.authority.toggle_pause().unwrap());
            }
            Axis::PauseAba => {
                assert!(harness.authority.toggle_pause().unwrap());
                assert!(!harness.authority.toggle_pause().unwrap());
                let aba = harness.tick_decision(&mut epoch);
                assert!(!aba.preserve && aba.proceed);
                assert!(matches!(
                    source.observe_tick(aba).await,
                    ScreenChangeObservation::Observed(_)
                ));
                assert!(gen1.is_stopped());
                assert_eq!(gen1.drain_count(), drains_before);
                assert_eq!(harness.registry.start_count(), 2);
                continue;
            }
            Axis::PrivacyMode => {
                harness
                    .config
                    .update_with(|cfg| {
                        cfg.vision.privacy_mode = true;
                        Ok(())
                    })
                    .unwrap();
                assert_eq!(
                    source.observe_tick(stale_open).await,
                    ScreenChangeObservation::NotObserved
                );
                assert!(gen1.is_stopped());
                assert_eq!(gen1.drain_count(), drains_before);
                assert_eq!(
                    source.observe_tick(harness.tick_decision(&mut epoch)).await,
                    ScreenChangeObservation::Closed
                );
                harness
                    .config
                    .update_with(|cfg| {
                        cfg.vision.privacy_mode = false;
                        Ok(())
                    })
                    .unwrap();
            }
            Axis::ConsentRevoked => {
                harness.consent.revoke_consent().unwrap();
                assert_eq!(
                    source.observe_tick(stale_open).await,
                    ScreenChangeObservation::NotObserved
                );
                assert!(gen1.is_stopped());
                assert_eq!(gen1.drain_count(), drains_before);
                assert_eq!(
                    source.observe_tick(harness.tick_decision(&mut epoch)).await,
                    ScreenChangeObservation::Closed
                );
                harness
                    .consent
                    .grant_consent(full_permissions(), 30)
                    .unwrap();
            }
            Axis::ScreenCaptureOff => {
                harness
                    .consent
                    .grant_consent(
                        ConsentPermissions {
                            screen_capture: false,
                            ..full_permissions()
                        },
                        30,
                    )
                    .unwrap();
                let closed = harness.tick_decision(&mut epoch);
                assert!(!closed.proceed);
                assert_eq!(
                    source.observe_tick(closed).await,
                    ScreenChangeObservation::Closed
                );
                assert!(gen1.is_stopped());
                assert_eq!(gen1.drain_count(), drains_before);
                harness
                    .consent
                    .grant_consent(full_permissions(), 30)
                    .unwrap();
            }
        }

        assert!(matches!(
            source.observe_tick(harness.tick_decision(&mut epoch)).await,
            ScreenChangeObservation::Observed(_)
        ));
        assert_eq!(harness.registry.start_count(), 2);
        let gen2 = harness.registry.get(1);
        assert_eq!(gen2.generation, 2);
        assert!(!gen2.is_stopped());
        assert_eq!(gen1.drain_count(), drains_before);

        gen2.push(Ok(changes(&[(1010, 20, 1040, 60)], false)));
        let ScreenChangeObservation::Observed(regions) =
            source.observe_tick(harness.tick_decision(&mut epoch)).await
        else {
            panic!("gen 2 must observe fresh changes after recovery");
        };
        assert_eq!(regions.rects(), &[dirty_rect(10, 20, 40, 60)]);
    }
}

#[tokio::test]
#[serial_test::serial]
async fn runtime_excluded_windows_mask_rectangles_and_layout_changes_fail_closed() {
    let harness = RuntimeHarness::new(true, true);
    let mut epoch = CaptureCacheEpoch::default();
    let mut source = MonitorChangeSource::new(Some(harness.runtime.clone()));

    assert!(matches!(
        source.observe_tick(harness.tick_decision(&mut epoch)).await,
        ScreenChangeObservation::Observed(_)
    ));

    // 1. Background excluded app (`Vault`) subtracted via LiveCaptureAuthority config snapshot.
    harness.observer.enqueue([
        Ok(allowed_editor_scene()),
        Ok(allowed_editor_scene()),
        Ok(scene_with_background(vault_background())),
    ]);
    harness
        .registry
        .latest()
        .push(Ok(changes(&[(1090, 0, 1160, 10)], false)));
    let ScreenChangeObservation::Observed(masked_bg) =
        source.observe_tick(harness.tick_decision(&mut epoch)).await
    else {
        panic!("expected subtracted regions for background excluded app");
    };
    assert_eq!(
        masked_bg.rects(),
        &[dirty_rect(90, 0, 100, 10), dirty_rect(150, 0, 160, 10)]
    );

    // Next tick: Vault disappeared, excluded_before still masks its prior bounds.
    harness.registry.latest().push(Ok(changes(
        &[(1100, 0, 1150, 50), (1160, 0, 1170, 10)],
        false,
    )));
    let ScreenChangeObservation::Observed(after_gone) =
        source.observe_tick(harness.tick_decision(&mut epoch)).await
    else {
        panic!("expected excluded_before subtraction");
    };
    assert_eq!(after_gone.rects(), &[dirty_rect(160, 0, 170, 10)]);

    // 2. Foreground excluded app (`Vault`) subtracted geometrically.
    harness.observer.enqueue([
        Ok(allowed_editor_scene()),
        Ok(allowed_editor_scene()),
        Ok(scene_with_foreground(vault_foreground())),
    ]);
    harness
        .registry
        .latest()
        .push(Ok(changes(&[(1000, 0, 1200, 100)], false)));
    let ScreenChangeObservation::Observed(masked_fg) =
        source.observe_tick(harness.tick_decision(&mut epoch)).await
    else {
        panic!("expected subtracted regions for foreground excluded app");
    };
    assert_eq!(masked_fg.rects(), &[dirty_rect(100, 0, 200, 100)]);

    // 3. Sensitive-title window (`*SecretPayroll*`) subtracted geometrically.
    assert!(matches!(
        source.observe_tick(harness.tick_decision(&mut epoch)).await,
        ScreenChangeObservation::Observed(_)
    ));
    harness.observer.enqueue([
        Ok(allowed_editor_scene()),
        Ok(allowed_editor_scene()),
        Ok(scene_with_background(sensitive_title_background())),
    ]);
    harness
        .registry
        .latest()
        .push(Ok(changes(&[(1090, 0, 1160, 10)], false)));
    let ScreenChangeObservation::Observed(masked_title) =
        source.observe_tick(harness.tick_decision(&mut epoch)).await
    else {
        panic!("expected subtracted regions for sensitive-title window");
    };
    assert_eq!(
        masked_title.rects(),
        &[dirty_rect(90, 0, 100, 10), dirty_rect(150, 0, 160, 10)]
    );

    // 4. Steady excluded scenes (foreground, background, sensitive title) fail closed.
    for blocked_scene in [
        scene_with_foreground(vault_foreground()),
        scene_with_background(vault_background()),
        scene_with_background(sensitive_title_background()),
    ] {
        let active = harness.registry.latest();
        active.push(Ok(changes(&[(1000, 0, 1200, 100)], false)));
        harness.observer.set_steady(Ok(blocked_scene));
        assert_eq!(
            source.observe_tick(harness.tick_decision(&mut epoch)).await,
            ScreenChangeObservation::NotObserved
        );
        assert!(active.is_stopped());
        assert!(source.selected_source().is_none());

        harness.observer.set_steady(Ok(allowed_editor_scene()));
        assert!(matches!(
            source.observe_tick(harness.tick_decision(&mut epoch)).await,
            ScreenChangeObservation::Observed(_)
        ));
    }

    // 5. Window layout change (`windows_changed = true`) returns NotObserved (never empty).
    let gen_before_layout = harness.registry.start_count();
    harness
        .registry
        .latest()
        .push(Ok(changes(&[(1000, 0, 1020, 20)], true)));
    assert_eq!(
        source.observe_tick(harness.tick_decision(&mut epoch)).await,
        ScreenChangeObservation::NotObserved
    );
    assert!(source.selected_source().is_none());
    assert!(matches!(
        source.observe_tick(harness.tick_decision(&mut epoch)).await,
        ScreenChangeObservation::Observed(_)
    ));
    assert_eq!(harness.registry.start_count(), gen_before_layout + 1);

    // 6. OS internal failure returns NotObserved and recovers cleanly.
    harness.registry.latest().push(Err(CoreError::Internal {
        code: InternalCode::Generic,
        message: "synthetic OS listener error".to_string(),
    }));
    assert_eq!(
        source.observe_tick(harness.tick_decision(&mut epoch)).await,
        ScreenChangeObservation::NotObserved
    );
    assert!(source.selected_source().is_none());
    assert!(matches!(
        source.observe_tick(harness.tick_decision(&mut epoch)).await,
        ScreenChangeObservation::Observed(_)
    ));
}
