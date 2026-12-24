use super::*;
use maekon_core::ports::vision::{
    CaptureObservationError, CaptureObserver, CapturePauseState, CaptureScene, CaptureWindow,
    WindowNow,
};
use maekon_monitor::capture_observer;
use maekon_vision::capture_authority::LiveCaptureAuthority;

static SHARED_DESKTOP_OBSERVER: std::sync::OnceLock<Arc<DesktopObserver>> =
    std::sync::OnceLock::new();

pub(crate) fn shared_desktop_observer() -> Arc<dyn CaptureObserver> {
    SHARED_DESKTOP_OBSERVER
        .get_or_init(|| Arc::new(DesktopObserver::new()))
        .clone()
}

pub(crate) fn authority_with_observer(
    config: maekon_core::config_manager::ConfigManager,
    consent: Arc<dyn ConsentManagerPort>,
    pause: Arc<CapturePauseState>,
    observer: Arc<dyn CaptureObserver>,
) -> Arc<dyn CaptureAuthority> {
    Arc::new(LiveCaptureAuthority::new(
        config,
        consent,
        pause,
        observer,
        Arc::new(crate::scheduler::loops::os_permission_helper::capture_environment),
    ))
}

pub(super) fn authority(
    config: maekon_core::config_manager::ConfigManager,
    consent: Arc<dyn ConsentManagerPort>,
    pause: Arc<CapturePauseState>,
) -> Arc<dyn CaptureAuthority> {
    authority_with_observer(config, consent, pause, shared_desktop_observer())
}

// Native enumeration (notably an unresponsive X server) can block indefinitely.
// One worker and one pending query bound the damage. Never reuse a past scene.
type Observation = Result<CaptureScene, CaptureObservationError>;
const QUERY_LIMIT: std::time::Duration = std::time::Duration::from_millis(750);
struct Query {
    requested: Option<u32>,
    started: std::time::Instant,
    reply: std::sync::mpsc::Sender<Observation>,
}

struct DesktopObserver {
    requests: std::sync::mpsc::SyncSender<Query>,
}

impl DesktopObserver {
    fn new() -> Self {
        Self::with_reader(read_scene)
    }

    fn with_reader(read: impl Fn(Option<u32>) -> Observation + Send + 'static) -> Self {
        let (requests, receive) = std::sync::mpsc::sync_channel::<Query>(1);
        let worker = std::thread::Builder::new()
            .name("capture-observer".into())
            .spawn(move || {
                while let Ok(query) = receive.recv() {
                    // Its caller has stopped waiting. Leave the desktop alone.
                    if query.started.elapsed() >= QUERY_LIMIT {
                        continue;
                    }
                    let _ = query.reply.send(read(query.requested));
                }
            });
        if worker.is_err() {
            tracing::warn!("capture observation unavailable");
        }
        Self { requests }
    }

    fn query(&self, requested: Option<u32>) -> Observation {
        let (reply, result) = std::sync::mpsc::channel();
        let started = std::time::Instant::now();
        self.requests
            .try_send(Query {
                requested,
                started,
                reply,
            })
            .map_err(|_| CaptureObservationError::EnumerationFailed)?;
        let observation = result
            .recv_timeout(QUERY_LIMIT)
            .map_err(|_| CaptureObservationError::EnumerationFailed)?;
        if started.elapsed() >= QUERY_LIMIT {
            return Err(CaptureObservationError::EnumerationFailed);
        }
        observation
    }
}

impl CaptureObserver for DesktopObserver {
    fn check_permission(&self) -> Result<(), CaptureObservationError> {
        if !crate::desktop_permissions::screen_capture_os_permission_ok() {
            return Err(CaptureObservationError::PermissionDenied);
        }
        #[cfg(target_os = "linux")]
        if maekon_monitor::linux::detect_display_server()
            != maekon_monitor::linux::DisplayServer::X11
        {
            return Err(CaptureObservationError::Unsupported);
        }
        Ok(())
    }

    fn observe(&self, requested: Option<u32>) -> Result<CaptureScene, CaptureObservationError> {
        self.check_permission()?;
        self.query(requested)
    }

    // These two wait for no other program, so they need no worker and no time limit.
    fn switchable_windows(&self) -> Result<Vec<CaptureWindow>, CaptureObservationError> {
        self.check_permission()?;
        capture_observer::switchable_windows()
    }

    fn window_now(&self, native_id: u64) -> Result<WindowNow, CaptureObservationError> {
        capture_observer::window_now(native_id)
    }
}

fn read_scene(requested: Option<u32>) -> Observation {
    let displays = maekon_vision::capture::capture_displays()?;
    let (windows, foreground) = capture_observer::observe_windows()?;
    let scene = capture_observer::capture_scene_from_windows(&displays, windows, foreground, None)?;
    on_requested_display(scene, requested)
}

/// A window that moved to another display cannot answer for the requested one.
fn on_requested_display(scene: CaptureScene, requested: Option<u32>) -> Observation {
    if requested.is_some_and(|id| id != scene.display_id) {
        return Err(CaptureObservationError::GeometryUnavailable);
    }
    Ok(scene)
}

#[cfg(test)]
mod tests {
    use super::*;
    use maekon_core::models::context::WindowBounds;

    /// Linux lists the windows that share a display only through X11. macOS
    /// answers from the permission that this machine really has.
    #[cfg(not(target_os = "macos"))]
    #[test]
    #[serial_test::serial]
    fn a_session_that_cannot_list_its_windows_is_refused() {
        let observer =
            DesktopObserver::with_reader(|_| panic!("a permission check must not read the scene"));
        let original = std::env::var_os("XDG_SESSION_TYPE");
        let [x11, wayland] = ["x11", "wayland"].map(|session| {
            std::env::set_var("XDG_SESSION_TYPE", session);
            observer.check_permission()
        });
        match original {
            Some(session) => std::env::set_var("XDG_SESSION_TYPE", session),
            None => std::env::remove_var("XDG_SESSION_TYPE"),
        }
        assert_eq!(x11, Ok(()));
        let expected = if cfg!(target_os = "linux") {
            Err(CaptureObservationError::Unsupported)
        } else {
            Ok(())
        };
        assert_eq!(wayland, expected);
    }

    #[test]
    #[serial_test::serial]
    fn single_windows_are_known_only_on_windows() {
        let observer =
            DesktopObserver::with_reader(|_| panic!("a single window must not read the scene"));
        let missing = if cfg!(target_os = "windows") {
            CaptureObservationError::OwnerUnavailable
        } else {
            CaptureObservationError::Unsupported
        };
        assert_eq!(observer.window_now(0), Err(missing));
        // macOS answers from the permission that this machine really has.
        #[cfg(target_os = "linux")]
        assert!(matches!(
            observer.switchable_windows(),
            Err(CaptureObservationError::Unsupported)
        ));
        #[cfg(target_os = "windows")]
        assert!(observer.switchable_windows().unwrap().len() < 1_000);
    }

    #[test]
    fn a_scene_answers_only_for_the_display_it_was_read_from() {
        let bounds = WindowBounds {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
        };
        let foreground = CaptureWindow {
            native_id: 1,
            pid: 1,
            app_name: "Notes".into(),
            title: "Synthetic".into(),
            bounds,
        };
        let scene = CaptureScene {
            foreground: foreground.clone(),
            display_id: 7,
            display_bounds: bounds,
            windows: vec![foreground],
        };
        for requested in [None, Some(7)] {
            let answer = on_requested_display(scene.clone(), requested).unwrap();
            assert_eq!(answer.display_id, 7);
        }
        assert_eq!(
            on_requested_display(scene, Some(9)).unwrap_err(),
            CaptureObservationError::GeometryUnavailable
        );
    }

    #[test]
    fn observer_timeout_never_reuses_a_late_answer_for_another_display() {
        let (release, wait) = std::sync::mpsc::channel();
        let observer = DesktopObserver::with_reader(move |requested| {
            if requested == Some(7) {
                wait.recv().unwrap();
                return Err(CaptureObservationError::PermissionDenied);
            }
            Err(CaptureObservationError::ForegroundUnavailable)
        });
        assert!(matches!(
            observer.query(Some(7)),
            Err(CaptureObservationError::EnumerationFailed)
        ));
        release.send(()).unwrap();
        assert!(matches!(
            observer.query(Some(9)),
            Err(CaptureObservationError::ForegroundUnavailable)
        ));
    }
}
