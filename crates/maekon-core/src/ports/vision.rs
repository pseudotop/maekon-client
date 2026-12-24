//! Screen capture and frame processing ports — defines contracts for
//! deciding when to capture (`CaptureTrigger`) and how to process frames
//! (`FrameProcessor`: full, delta, thumbnail, or metadata-only).
//! Implemented by `SmartCaptureTrigger` and `EdgeFrameProcessor` in `maekon-vision`.

use async_trait::async_trait;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use crate::error::CoreError;
use crate::models::context::{WindowBounds, WindowInfo};
use crate::models::event::ContextEvent;
use crate::models::frame::ProcessedFrame;

pub trait CaptureTrigger: Send + Sync {
    fn should_capture(&self, event: &ContextEvent) -> Option<CaptureRequest>;
}

#[derive(Debug, Clone)]
pub struct CaptureRequest {
    pub trigger_type: String,
    pub importance: f32,
    pub app_name: String,
    pub window_title: String,
    pub monitor_id: Option<usize>,
    pub app_bundle_id: Option<String>,
    /// Active window bounds for multi-monitor capture targeting.
    /// When set, the frame processor captures the monitor containing
    /// the window instead of always using the primary monitor.
    pub window_bounds: Option<WindowBounds>,
    /// Physical-to-logical scale for the capture source.
    ///
    /// `None` or `Some(1.0)` keeps OCR boxes in source pixels. HiDPI callers can
    /// inject `Some(2.0)` so OCR boxes align with logical window coordinates.
    pub screen_scale_factor: Option<f64>,
    /// Whether OCR/text-region processing is allowed for this capture.
    ///
    /// Screen capture consent permits image capture, but OCR processing requires
    /// its own consent gate. Callers must pass the current effective
    /// `ocr_processing` decision before invoking a `FrameProcessor`.
    pub ocr_processing_permitted: bool,
}

/// A capture's authority must survive awaits and remain revocable. Retaining an
/// older valid frame does not require its window to remain foreground.
#[derive(Debug, Clone, Copy)]
pub enum CaptureAccess {
    Retain,
    Acquire { display_id: u32 },
    CurrentScene,
    Ocr,
    FullText,
}

pub trait CaptureGuard: Send + Sync {
    fn check(&self, access: CaptureAccess) -> Result<(), CoreError>;
    fn display_id(&self) -> Option<u32> {
        None
    }
    fn config_snapshot(&self) -> Option<Arc<crate::config::AppConfig>> {
        None
    }
}

struct PermitInner {
    guard: Arc<dyn CaptureGuard>,
}

/// Single-tick transient reuse scope owned exclusively by the root
/// [`CapturePermit`] returned by [`CapturePermit::new`].
///
/// Cloning a [`CapturePermit`] for historical retention (`CaptureRingBuffer`,
/// `ContextOcr`, `AuthorizedFrameStorage`, `pixel_origin`, or background
/// workers) duplicates only the revocable authority (`Arc<PermitInner>`) and
/// strips the tick scope (`None`). When the root permit drops at the end of
/// its decision unit (tick), this scope's sole strong reference drops to zero
/// and immediately runs any transient cleanup, even while clones remain alive.
#[derive(Default)]
struct PermitTickScope {
    drop_cleanup: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Drop for PermitTickScope {
    fn drop(&mut self) {
        let cleanup = match self.drop_cleanup.lock() {
            Ok(mut slot) => slot.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        if let Some(run) = cleanup {
            run();
        }
    }
}

/// Non-serializable authority bound to the original policy and consent epoch.
/// A fresh grant must never authorize a frame from an earlier grant (#12018).
///
/// The root handle returned by [`CapturePermit::new`] also owns a move-only
/// single-tick reuse scope; [`Clone`] retains the revocable grant authority
/// while stripping the tick scope so historical holders never extend transient
/// frame retention (#12021).
pub struct CapturePermit {
    inner: Arc<PermitInner>,
    tick_scope: Option<Arc<PermitTickScope>>,
}

impl Clone for CapturePermit {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            tick_scope: None,
        }
    }
}

/// Non-owning identity token bound to one exact [`CapturePermit`] grant.
///
/// Storing this token never extends the permit's lifetime. Matching requires
/// at least one handle for the original grant to still be alive and share the
/// exact same underlying allocation (`Arc::ptr_eq`), so a dropped permit cannot
/// falsely match a later authorization even after pause/resume ABA.
#[derive(Clone)]
pub struct CapturePermitGrant(Weak<PermitInner>);

/// Non-owning identity token bound to the single-tick reuse scope of one exact
/// root [`CapturePermit`].
///
/// Obtained only from a root permit created by [`CapturePermit::new`]; cloned
/// historical permits carry no tick scope. Matching requires both the grant
/// allocation and the root tick-scope allocation to remain alive and match by
/// pointer identity (`Arc::ptr_eq`).
#[derive(Clone)]
pub struct CapturePermitTickScope {
    inner: Weak<PermitInner>,
    scope: Weak<PermitTickScope>,
}

impl std::fmt::Debug for CapturePermit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CapturePermit").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for CapturePermitGrant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CapturePermitGrant").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for CapturePermitTickScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CapturePermitTickScope")
            .finish_non_exhaustive()
    }
}

impl CapturePermitGrant {
    /// Returns `true` only while the original permit is still alive and
    /// `permit` refers to that exact same grant instance.
    #[must_use]
    pub fn matches(&self, permit: &CapturePermit) -> bool {
        self.0
            .upgrade()
            .is_some_and(|origin| Arc::ptr_eq(&origin, &permit.inner))
    }

    /// Returns `true` when both weak tokens refer to the same grant allocation,
    /// including while the last strong [`CapturePermit`] is being dropped.
    #[must_use]
    pub fn same_grant_token(&self, other: &Self) -> bool {
        Weak::ptr_eq(&self.0, &other.0)
    }

    /// Returns `true` while at least one strong [`CapturePermit`] clone for
    /// this grant is still alive.
    #[must_use]
    pub fn is_alive(&self) -> bool {
        self.0.strong_count() > 0
    }
}

impl CapturePermitTickScope {
    /// Returns `true` only while the root permit's tick scope is still alive
    /// and `permit` is that exact root permit (never a historical clone or a
    /// distinct authorization grant).
    #[must_use]
    pub fn matches(&self, permit: &CapturePermit) -> bool {
        let Some(live_scope) = permit.tick_scope.as_ref() else {
            return false;
        };
        let same_inner = self
            .inner
            .upgrade()
            .is_some_and(|origin| Arc::ptr_eq(&origin, &permit.inner));
        let same_scope = self
            .scope
            .upgrade()
            .is_some_and(|origin| Arc::ptr_eq(&origin, live_scope));
        same_inner && same_scope
    }

    /// Returns `true` when both weak tokens refer to the exact same grant and
    /// tick-scope allocation, including while the root tick scope is running
    /// its drop hook.
    #[must_use]
    pub fn same_scope_token(&self, other: &Self) -> bool {
        Weak::ptr_eq(&self.inner, &other.inner) && Weak::ptr_eq(&self.scope, &other.scope)
    }

    /// Returns `true` while the root permit's single-tick scope is still alive.
    #[must_use]
    pub fn is_alive(&self) -> bool {
        self.scope.strong_count() > 0 && self.inner.strong_count() > 0
    }
}

impl CapturePermit {
    pub fn new(guard: Arc<dyn CaptureGuard>) -> Self {
        Self {
            inner: Arc::new(PermitInner { guard }),
            tick_scope: Some(Arc::new(PermitTickScope::default())),
        }
    }

    pub fn check(&self, access: CaptureAccess) -> Result<(), CoreError> {
        self.inner.guard.check(access)
    }

    pub fn display_id(&self) -> Option<u32> {
        self.inner.guard.display_id()
    }

    pub fn config_snapshot(&self) -> Option<Arc<crate::config::AppConfig>> {
        self.inner.guard.config_snapshot()
    }

    /// Returns `true` when both handles belong to the exact same authorization
    /// grant (`Arc::ptr_eq`).
    #[must_use]
    pub fn same_grant(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Returns `true` when this handle is the root permit that owns the
    /// single-tick transient reuse scope (as opposed to a retained clone).
    #[must_use]
    pub fn has_tick_scope(&self) -> bool {
        self.tick_scope.is_some()
    }

    /// Creates a non-owning weak identity token bound to this exact grant.
    #[must_use]
    pub fn downgrade_grant(&self) -> CapturePermitGrant {
        CapturePermitGrant(Arc::downgrade(&self.inner))
    }

    /// Creates a non-owning weak token bound to the root permit's single-tick
    /// reuse scope. Returns `None` for cloned historical permits.
    #[must_use]
    pub fn downgrade_tick_scope(&self) -> Option<CapturePermitTickScope> {
        self.tick_scope
            .as_ref()
            .map(|scope| CapturePermitTickScope {
                inner: Arc::downgrade(&self.inner),
                scope: Arc::downgrade(scope),
            })
    }

    /// Registers a single cleanup callback invoked when this root permit's
    /// single-tick scope is dropped, replacing any previous callback.
    ///
    /// Returns `false` (without storing the callback) when called on a cloned
    /// permit that does not own a tick scope or if the scope lock is poisoned.
    pub fn set_tick_drop_cleanup(&self, cleanup: impl FnOnce() + Send + 'static) -> bool {
        let Some(scope) = self.tick_scope.as_ref() else {
            return false;
        };
        if let Ok(mut slot) = scope.drop_cleanup.lock() {
            *slot = Some(Box::new(cleanup));
            true
        } else {
            false
        }
    }
}

pub trait CaptureAuthority: Send + Sync {
    /// Bind the observed native foreground identity before work is queued.
    /// An absent expectation still requires a successful live observation.
    fn authorize(&self, expected: Option<&WindowInfo>) -> Result<CapturePermit, CoreError>;

    /// The windows the user may choose one from, the topmost first. A window that an
    /// exclusion rule covers is left out, so that not even its title is shown (#14442).
    fn choosable_windows(&self) -> Result<Vec<CaptureWindow>, CoreError> {
        Err(capture_denied("window choice unavailable"))
    }

    /// Bind one window the user has chosen, whether or not it is in front. The permit
    /// covers what that window offers to assistive technology and no pixels. Check it with
    /// [`CaptureAccess::CurrentScene`] before and after each look at the window.
    fn authorize_window(&self, native_id: u64) -> Result<CapturePermit, CoreError> {
        let _ = native_id;
        Err(capture_denied("window access unavailable"))
    }

    /// Transition the shared pause flag and invalidate every earlier permit.
    /// A separate post-toggle notification cannot detect an unobserved ABA.
    fn toggle_pause(&self) -> Result<bool, CoreError> {
        Err(capture_denied("capture pause authority unavailable"))
    }
}

/// The capture authority owns both the real pause transition and its epoch.
/// Existing UI/audio readers can keep observing the same boolean, but writers
/// must use this controller. Poisoning or epoch exhaustion closes the gate.
pub struct CapturePauseState {
    paused: Arc<AtomicBool>,
    generation: Mutex<u64>,
}

impl CapturePauseState {
    pub fn new(paused: Arc<AtomicBool>) -> Self {
        Self {
            paused,
            generation: Mutex::new(0),
        }
    }

    pub fn snapshot(&self) -> Result<u64, CoreError> {
        let generation = self
            .generation
            .lock()
            .map_err(|_| capture_denied("pause state poisoned"))?;
        if self.paused.load(Ordering::Acquire) || *generation == u64::MAX {
            return Err(capture_denied("capture paused"));
        }
        Ok(*generation)
    }

    pub fn check(&self, origin: u64) -> Result<(), CoreError> {
        if self.snapshot()? != origin {
            return Err(capture_denied("capture pause epoch changed"));
        }
        Ok(())
    }

    pub fn toggle(&self) -> Result<bool, CoreError> {
        let mut generation = self
            .generation
            .lock()
            .map_err(|_| capture_denied("pause state poisoned"))?;
        let Some(next) = generation.checked_add(1).filter(|next| *next < u64::MAX) else {
            *generation = u64::MAX;
            self.paused.store(true, Ordering::Release);
            drop(generation);
            return Err(capture_denied("capture pause epoch exhausted"));
        };
        *generation = next;
        let paused = !self.paused.load(Ordering::Acquire);
        self.paused.store(paused, Ordering::Release);
        // Publish the flag inside the generation lock: readers must never
        // observe the next epoch paired with the previous pause value.
        drop(generation);
        Ok(paused)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureObservationError {
    Unsupported,
    PermissionDenied,
    ForegroundUnavailable,
    EnumerationFailed,
    OwnerUnavailable,
    TitleUnavailable,
    GeometryUnavailable,
}

/// One exact xcap display identity and its platform-native desktop geometry.
/// macOS uses points on both sides of policy intersection; Windows uses
/// physical pixels. Image backing dimensions are not policy coordinates.
#[derive(Debug, Clone)]
pub struct CaptureDisplay {
    pub id: u32,
    pub bounds: WindowBounds,
}

/// Window/display bounds in one platform coordinate space. The native adapter
/// resolves the actual xcap display ID; consumers never mix logical and pixel
/// coordinates to determine which background windows share the capture.
#[derive(Debug, Clone)]
pub struct CaptureWindow {
    pub native_id: u64,
    pub pid: u32,
    pub app_name: String,
    pub title: String,
    pub bounds: WindowBounds,
}

/// What a window can change while it stays open. Its process stays the same, so the name
/// of the application is not asked again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowNow {
    pub pid: u32,
    pub title: String,
}

#[derive(Debug, Clone)]
pub struct CaptureScene {
    pub foreground: CaptureWindow,
    pub display_id: u32,
    pub display_bounds: WindowBounds,
    pub windows: Vec<CaptureWindow>,
}

pub trait CaptureObserver: Send + Sync {
    /// Check native capture permission without enumerating the current scene.
    /// Retaining an earlier frame must not require its window to stay active.
    /// Unsupported adapters cannot mint or retain authorized captures.
    fn check_permission(&self) -> Result<(), CaptureObservationError> {
        Err(CaptureObservationError::Unsupported)
    }

    fn observe(&self, display_id: Option<u32>) -> Result<CaptureScene, CaptureObservationError>;

    /// The windows a person can switch to, the topmost first, without those of this app.
    fn switchable_windows(&self) -> Result<Vec<CaptureWindow>, CaptureObservationError> {
        Err(CaptureObservationError::Unsupported)
    }

    /// One window, wherever it lies. A closed or hidden window is an error, a minimized one
    /// is not. Adapters must make this cheap: it is asked around every look at the window.
    fn window_now(&self, native_id: u64) -> Result<WindowNow, CaptureObservationError> {
        let _ = native_id;
        Err(CaptureObservationError::Unsupported)
    }
}

pub fn capture_denied(reason: &str) -> CoreError {
    CoreError::PermissionDenied {
        code: crate::error_codes::PermissionCode::PrivacyDenied,
        message: format!("capture denied: {reason}"),
    }
}

/// Transient local OCR input. Dropping a static or throttled sample releases
/// the source pixels without polling the recognizer or adding a storage write.
pub struct ContextOcrSample {
    pub signature: Vec<u64>,
    pub sampled_at: std::time::Instant,
    pub reader: std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Option<String>, CoreError>> + Send>,
    >,
}

pub struct CapturePreview {
    pub thumbnail: Vec<u8>,
    pub sample: Option<ContextOcrSample>,
}

/// Captures and processes screen frames based on importance level.
///
/// # Errors
/// Methods return `CoreError::PermissionDenied` (wire:
/// `permission.permission_denied`) when screen-capture permission is
/// missing — emitted by the accessibility adapter before the
/// FrameProcessor is called. `CoreError::Internal` (wire:
/// `internal.generic`) on intra-process failures such as mutex
/// poisoning or image-buffer allocation errors.
/// `CoreError::OcrError` (wire: `provider.ocr_failed`) on OCR extraction
/// failure.
#[async_trait]
pub trait FrameProcessor: Send + Sync {
    fn begin_capture(&self, expected: Option<&WindowInfo>) -> Result<CapturePermit, CoreError> {
        let _ = expected;
        Err(capture_denied("capture authority unavailable"))
    }

    /// Discard and zeroize any transient single-tick reusable frame held by
    /// this processor. Adapters without a reuse slot inherit this no-op.
    fn clear_transient_reuse(&self) {}

    /// App capture paths retain this same permit through ring/storage/results.
    /// Adapters must explicitly implement the guarded acquisition boundary.
    async fn capture_authorized(
        &self,
        request: &CaptureRequest,
        permit: &CapturePermit,
    ) -> Result<ProcessedFrame, CoreError> {
        let _ = (request, permit);
        Err(capture_denied("authorized frame capture unavailable"))
    }

    async fn thumbnail_authorized(
        &self,
        window_bounds: Option<&WindowBounds>,
        permit: &CapturePermit,
    ) -> Result<Vec<u8>, CoreError> {
        let _ = (window_bounds, permit);
        Err(capture_denied("authorized thumbnail capture unavailable"))
    }

    async fn preview_authorized(
        &self,
        bounds: Option<&WindowBounds>,
        permit: &CapturePermit,
        _context_enabled: bool,
    ) -> Result<CapturePreview, CoreError> {
        let thumbnail = self.thumbnail_authorized(bounds, permit).await?;
        Ok(CapturePreview {
            thumbnail,
            sample: None,
        })
    }

    async fn capture_and_process(
        &self,
        capture_request: &CaptureRequest,
    ) -> Result<ProcessedFrame, CoreError>;

    /// Capture a lightweight thumbnail for ring buffer use.
    ///
    /// `window_bounds`, when set, targets the monitor containing the active
    /// window so multi-monitor dashcam pre/post-event frames capture the
    /// correct display instead of always the primary one (#8054 P2-3). `None`
    /// falls back to the primary monitor. Returns raw WebP bytes at low
    /// quality. Default returns unsupported error.
    async fn capture_thumbnail(
        &self,
        window_bounds: Option<&WindowBounds>,
    ) -> Result<Vec<u8>, CoreError> {
        let _ = window_bounds;
        Err(CoreError::Internal {
            code: crate::error_codes::InternalCode::Generic,
            message: "thumbnail capture not supported".to_string(),
        })
    }
}

#[cfg(test)]
mod capture_contract_tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::error_codes::PermissionCode;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[test]
    fn legacy_capture_observer_cannot_grant_native_permission() {
        struct LegacyObserver;
        impl CaptureObserver for LegacyObserver {
            fn observe(&self, _: Option<u32>) -> Result<CaptureScene, CaptureObservationError> {
                panic!("permission checking must not enumerate a scene")
            }
        }

        let observer: &dyn CaptureObserver = &LegacyObserver;
        assert!(matches!(
            observer.check_permission(),
            Err(CaptureObservationError::Unsupported)
        ));
        assert!(matches!(
            observer.switchable_windows(),
            Err(CaptureObservationError::Unsupported)
        ));
        assert_eq!(
            observer.window_now(1),
            Err(CaptureObservationError::Unsupported)
        );
    }

    struct PauseGuard {
        pause: Arc<CapturePauseState>,
        origin: u64,
    }

    impl CaptureGuard for PauseGuard {
        fn check(&self, _: CaptureAccess) -> Result<(), CoreError> {
            self.pause.check(self.origin)
        }
    }

    #[test]
    fn pause_aba_invalidates_all_access_without_an_intervening_check() {
        let flag = Arc::new(AtomicBool::new(false));
        let pause = Arc::new(CapturePauseState::new(flag.clone()));
        let permit = CapturePermit::new(Arc::new(PauseGuard {
            pause: pause.clone(),
            origin: pause.snapshot().unwrap(),
        }));
        assert!(pause.toggle().unwrap());
        assert!(!pause.toggle().unwrap());
        assert!(!flag.load(Ordering::Acquire));
        for access in [
            CaptureAccess::Retain,
            CaptureAccess::Acquire { display_id: 37 },
            CaptureAccess::CurrentScene,
            CaptureAccess::Ocr,
            CaptureAccess::FullText,
        ] {
            assert_denied(permit.check(access));
        }
        let fresh = pause.snapshot().unwrap();
        assert_eq!(fresh, 2);
        pause.check(fresh).unwrap();
    }

    #[test]
    fn pause_transition_on_another_thread_invalidates_origin() {
        let pause = Arc::new(CapturePauseState::new(Arc::new(AtomicBool::new(false))));
        let origin = pause.snapshot().unwrap();
        let writer = pause.clone();
        std::thread::spawn(move || {
            assert!(writer.toggle().unwrap());
            assert_denied(writer.snapshot());
            assert!(!writer.toggle().unwrap());
        })
        .join()
        .unwrap();
        assert_denied(pause.check(origin));
        pause.check(pause.snapshot().unwrap()).unwrap();
    }

    #[test]
    fn pause_epoch_exhaustion_stays_closed_instead_of_wrapping() {
        let flag = Arc::new(AtomicBool::new(false));
        let pause = CapturePauseState::new(flag.clone());
        *pause.generation.lock().unwrap() = u64::MAX - 1;
        assert_denied(pause.toggle());
        assert_denied(pause.toggle());
        assert_denied(pause.snapshot());
        assert!(flag.load(Ordering::Acquire));
    }

    #[test]
    fn poisoned_pause_state_never_authorizes_or_toggles() {
        let pause = Arc::new(CapturePauseState::new(Arc::new(AtomicBool::new(false))));
        let writer = pause.clone();
        let panic = std::thread::spawn(move || {
            let _guard = writer.generation.lock().unwrap();
            panic!("synthetic poisoned pause owner");
        })
        .join()
        .unwrap_err();
        assert_eq!(
            panic.downcast_ref::<&str>(),
            Some(&"synthetic poisoned pause owner")
        );
        assert_denied(pause.snapshot());
        assert_denied(pause.toggle());
    }

    fn assert_denied<T>(result: Result<T, CoreError>) {
        match result {
            Err(CoreError::PermissionDenied { code, .. }) => {
                assert_eq!(code, PermissionCode::PrivacyDenied);
            }
            Err(error) => panic!("expected privacy denial, got {error}"),
            Ok(_) => panic!("an unauthorized capture contract returned success"),
        }
    }

    #[test]
    fn an_authority_refuses_what_it_does_not_support() {
        struct Basic;
        impl CaptureAuthority for Basic {
            fn authorize(&self, _: Option<&WindowInfo>) -> Result<CapturePermit, CoreError> {
                Err(capture_denied("synthetic authority has no grant"))
            }
        }
        assert_denied(Basic.toggle_pause());
        assert_denied(Basic.choosable_windows());
        assert_denied(Basic.authorize_window(1));
    }

    struct OriginGuard {
        allowed: Arc<AtomicBool>,
        config: Arc<AppConfig>,
    }

    impl CaptureGuard for OriginGuard {
        fn check(&self, _: CaptureAccess) -> Result<(), CoreError> {
            if self.allowed.load(Ordering::Acquire) {
                Ok(())
            } else {
                Err(capture_denied("synthetic grant revoked"))
            }
        }

        fn display_id(&self) -> Option<u32> {
            Some(37)
        }

        fn config_snapshot(&self) -> Option<Arc<AppConfig>> {
            Some(self.config.clone())
        }
    }

    struct MetadataUnavailable;

    impl CaptureGuard for MetadataUnavailable {
        fn check(&self, _: CaptureAccess) -> Result<(), CoreError> {
            Ok(())
        }
    }

    #[test]
    fn capture_permit_preserves_origin_and_revocation_across_clones() {
        let allowed = Arc::new(AtomicBool::new(true));
        let config = Arc::new(AppConfig::default_config());
        let permit = CapturePermit::new(Arc::new(OriginGuard {
            allowed: allowed.clone(),
            config: config.clone(),
        }));
        let cloned = permit.clone();
        for current in [&permit, &cloned] {
            assert_eq!(current.display_id(), Some(37));
            assert!(Arc::ptr_eq(&current.config_snapshot().unwrap(), &config));
            assert!(format!("{current:?}").contains("CapturePermit"));
            current
                .check(CaptureAccess::Acquire { display_id: 37 })
                .unwrap();
        }

        allowed.store(false, Ordering::Release);
        for access in [
            CaptureAccess::Retain,
            CaptureAccess::Acquire { display_id: 37 },
            CaptureAccess::CurrentScene,
            CaptureAccess::Ocr,
            CaptureAccess::FullText,
        ] {
            assert_denied(permit.check(access));
            assert_denied(cloned.check(access));
        }
    }

    #[test]
    fn a_guard_without_metadata_does_not_invent_a_display_or_policy() {
        let permit = CapturePermit::new(Arc::new(MetadataUnavailable));
        assert!(permit.display_id().is_none());
        assert!(permit.config_snapshot().is_none());
    }

    #[test]
    fn same_grant_and_tick_scope_separate_authority_from_transient_reuse() {
        let first = CapturePermit::new(Arc::new(MetadataUnavailable));
        let first_clone = first.clone();
        let second = CapturePermit::new(Arc::new(MetadataUnavailable));

        assert!(first.same_grant(&first_clone));
        assert!(!first.same_grant(&second));
        assert!(first.has_tick_scope());
        assert!(!first_clone.has_tick_scope());
        assert!(second.has_tick_scope());

        let grant_token = first.downgrade_grant();
        assert!(format!("{grant_token:?}").contains("CapturePermitGrant"));
        assert!(grant_token.is_alive());
        assert!(grant_token.matches(&first));
        assert!(grant_token.matches(&first_clone));
        assert!(!grant_token.matches(&second));
        assert!(grant_token.same_grant_token(&first_clone.downgrade_grant()));
        assert!(!grant_token.same_grant_token(&second.downgrade_grant()));

        assert!(first_clone.downgrade_tick_scope().is_none());
        let tick_token = first
            .downgrade_tick_scope()
            .expect("root permit must expose a single-tick reuse scope");
        let second_tick = second
            .downgrade_tick_scope()
            .expect("second root permit must expose its own tick scope");
        assert!(format!("{tick_token:?}").contains("CapturePermitTickScope"));
        assert!(tick_token.is_alive());
        assert!(tick_token.matches(&first));
        assert!(!tick_token.matches(&first_clone));
        assert!(!tick_token.matches(&second));
        assert!(tick_token.same_scope_token(&first.downgrade_tick_scope().unwrap()));
        assert!(!tick_token.same_scope_token(&second_tick));

        let clone_cleanup_ran = Arc::new(AtomicUsize::new(0));
        let clone_cleanup_flag = Arc::clone(&clone_cleanup_ran);
        assert!(
            !first_clone.set_tick_drop_cleanup(move || {
                clone_cleanup_flag.fetch_add(1, Ordering::SeqCst);
            }),
            "cloned historical permits must not accept tick drop cleanup"
        );

        let cleaned = Arc::new(AtomicUsize::new(0));
        let cleaned_flag = Arc::clone(&cleaned);
        assert!(first.set_tick_drop_cleanup(move || {
            cleaned_flag.fetch_add(1, Ordering::SeqCst);
        }));

        // Dropping the root permit immediately ends the tick scope even while
        // retained clones (ring buffer, OCR history, storage) keep the grant alive.
        drop(first);
        assert!(grant_token.is_alive());
        assert!(!tick_token.is_alive());
        assert!(!tick_token.matches(&first_clone));
        assert_eq!(cleaned.load(Ordering::SeqCst), 1);
        first_clone
            .check(CaptureAccess::Retain)
            .expect("cloned historical permit must remain usable for retention checks");

        drop(first_clone);
        assert!(!grant_token.is_alive());
        assert!(!grant_token.matches(&second));
        assert_eq!(cleaned.load(Ordering::SeqCst), 1);
        assert_eq!(clone_cleanup_ran.load(Ordering::SeqCst), 0);
    }

    struct LegacyProcessor(AtomicUsize);

    #[async_trait]
    impl FrameProcessor for LegacyProcessor {
        async fn capture_and_process(
            &self,
            _: &CaptureRequest,
        ) -> Result<ProcessedFrame, CoreError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(capture_denied("legacy fixture entered"))
        }
    }

    #[tokio::test]
    async fn legacy_processors_reject_authorized_calls_without_delegation() {
        let processor = LegacyProcessor(AtomicUsize::new(0));
        let request = CaptureRequest {
            trigger_type: "contract-fixture".into(),
            importance: 1.0,
            app_name: "synthetic".into(),
            window_title: "synthetic".into(),
            monitor_id: None,
            app_bundle_id: None,
            window_bounds: None,
            screen_scale_factor: None,
            ocr_processing_permitted: false,
        };
        assert_denied(processor.capture_and_process(&request).await);
        assert_eq!(processor.0.swap(0, Ordering::SeqCst), 1);

        let permit = CapturePermit::new(Arc::new(MetadataUnavailable));
        processor.clear_transient_reuse();
        assert_denied(processor.begin_capture(None));
        assert_denied(processor.capture_authorized(&request, &permit).await);
        assert_denied(processor.thumbnail_authorized(None, &permit).await);
        assert_eq!(processor.0.load(Ordering::SeqCst), 0);
    }
}
