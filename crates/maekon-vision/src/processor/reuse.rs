//! Single-slot, permit-bound transient frame reuse within one capture decision unit (#12021).
//!
//! A monitor tick can capture a ring preview (`preview_authorized`) and then,
//! within the exact same `CapturePermit`, run a full/delta/thumbnail trigger
//! (`capture_authorized`) or a post-event thumbnail (`thumbnail_authorized`).
//! Storing at most one transient frame behind a non-owning
//! `CapturePermitTickScope` eliminates the redundant screen grab while keeping
//! revocation, pause/resume ABA, bounds changes, historical permit cloning, and
//! zeroize-on-eviction fail-closed.

use super::EdgeFrameProcessor;
use crate::encoder::{self, WebPQuality};
use crate::thumbnail;
use image::DynamicImage;
use maekon_core::error::CoreError;
use maekon_core::models::context::WindowBounds;
use maekon_core::ports::vision::{
    capture_denied, CaptureAccess, CapturePermit, CapturePermitTickScope, CapturePreview,
};
use std::sync::{Arc, Mutex};
use zeroize::Zeroize;

fn same_optional_bounds(lhs: Option<WindowBounds>, rhs: Option<WindowBounds>) -> bool {
    match (lhs, rhs) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.x == b.x && a.y == b.y && a.width == b.width && a.height == b.height
        }
        _ => false,
    }
}

pub(super) type ReusedFrame = (Arc<DynamicImage>, Option<usize>);

struct ReusableFrame {
    scope: CapturePermitTickScope,
    window_bounds: Option<WindowBounds>,
    frame: Arc<DynamicImage>,
    monitor_id: Option<usize>,
    thumbnail: Vec<u8>,
    thumbnail_size: (u32, u32),
}

impl Drop for ReusableFrame {
    fn drop(&mut self) {
        self.thumbnail.zeroize();
    }
}

impl ReusableFrame {
    fn matches_frame(&self, permit: &CapturePermit, window_bounds: Option<WindowBounds>) -> bool {
        self.scope.matches(permit) && same_optional_bounds(self.window_bounds, window_bounds)
    }

    fn matches_thumbnail(
        &self,
        permit: &CapturePermit,
        window_bounds: Option<WindowBounds>,
        thumbnail_size: (u32, u32),
    ) -> bool {
        self.matches_frame(permit, window_bounds) && self.thumbnail_size == thumbnail_size
    }

    fn into_frame(self) -> ReusedFrame {
        let frame = Arc::clone(&self.frame);
        let monitor_id = self.monitor_id;
        // Dropping `self` here immediately zeroizes the unused thumbnail bytes.
        drop(self);
        (frame, monitor_id)
    }

    fn into_thumbnail(mut self) -> Vec<u8> {
        std::mem::take(&mut self.thumbnail)
    }
}

/// Holds at most one transient frame bound to a non-owning permit token.
pub(super) struct AuthorizedFrameSlot {
    inner: Arc<Mutex<Option<ReusableFrame>>>,
}

impl AuthorizedFrameSlot {
    pub(super) fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(None)),
        }
    }

    pub(super) fn clear(&self) {
        let evicted = match self.inner.lock() {
            Ok(mut guard) => guard.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        drop(evicted);
    }

    pub(super) fn occupied_count(&self) -> usize {
        self.inner
            .lock()
            .map_or(0, |guard| usize::from(guard.is_some()))
    }

    #[cfg(test)]
    pub(super) fn downgrade_frame(&self) -> Option<std::sync::Weak<DynamicImage>> {
        self.inner
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(|entry| Arc::downgrade(&entry.frame)))
    }

    pub(super) fn store(
        &self,
        permit: &CapturePermit,
        window_bounds: Option<WindowBounds>,
        frame: Arc<DynamicImage>,
        monitor_id: Option<usize>,
        mut thumbnail: Vec<u8>,
        thumbnail_size: (u32, u32),
    ) -> Result<(), CoreError> {
        self.clear();
        if let Err(error) = permit.check(CaptureAccess::Retain) {
            thumbnail.zeroize();
            return Err(error);
        }
        // Only a root tick permit owns a single-tick reuse scope; cloned
        // historical permits (ring buffer, ContextOcr, storage) never populate
        // or extend the transient reuse slot.
        let Some(scope) = permit.downgrade_tick_scope() else {
            thumbnail.zeroize();
            return Ok(());
        };
        let entry = ReusableFrame {
            scope: scope.clone(),
            window_bounds,
            frame,
            monitor_id,
            thumbnail,
            thumbnail_size,
        };
        {
            let mut slot = self
                .inner
                .lock()
                .map_err(|_| capture_denied("capture reuse slot poisoned"))?;
            *slot = Some(entry);
        }
        let slot_weak = Arc::downgrade(&self.inner);
        let registered = permit.set_tick_drop_cleanup(move || {
            if let Some(slot) = slot_weak.upgrade() {
                let evicted = match slot.lock() {
                    Ok(mut guard) => {
                        if guard
                            .as_ref()
                            .is_some_and(|existing| existing.scope.same_scope_token(&scope))
                        {
                            guard.take()
                        } else {
                            None
                        }
                    }
                    Err(poisoned) => poisoned.into_inner().take(),
                };
                drop(evicted);
            }
        });
        if !registered {
            self.clear();
        }
        Ok(())
    }

    fn take_entry(&self) -> Result<Option<ReusableFrame>, CoreError> {
        let mut slot = self
            .inner
            .lock()
            .map_err(|_| capture_denied("capture reuse slot poisoned"))?;
        Ok(slot.take())
    }

    pub(super) fn take_frame(
        &self,
        permit: &CapturePermit,
        window_bounds: Option<WindowBounds>,
    ) -> Result<Option<ReusedFrame>, CoreError> {
        let Some(entry) = self.take_entry()? else {
            return Ok(None);
        };
        if !entry.matches_frame(permit, window_bounds) {
            drop(entry);
            return Ok(None);
        }
        // Re-verify live scene and retention authority immediately before reuse.
        permit.check(CaptureAccess::CurrentScene)?;
        permit.check(CaptureAccess::Retain)?;
        Ok(Some(entry.into_frame()))
    }

    pub(super) fn take_thumbnail(
        &self,
        permit: &CapturePermit,
        window_bounds: Option<WindowBounds>,
        thumbnail_size: (u32, u32),
    ) -> Result<Option<Vec<u8>>, CoreError> {
        let Some(entry) = self.take_entry()? else {
            return Ok(None);
        };
        if !entry.matches_thumbnail(permit, window_bounds, thumbnail_size) {
            drop(entry);
            return Ok(None);
        }
        // Re-verify live scene and retention authority immediately before reuse.
        permit.check(CaptureAccess::CurrentScene)?;
        permit.check(CaptureAccess::Retain)?;
        Ok(Some(entry.into_thumbnail()))
    }
}

/// Direct WebP encoding for the legacy thumbnail path, avoiding the redundant
/// base64 encode + decode round-trip (#12021).
pub(super) fn encode_legacy_thumbnail_webp(
    frame: &DynamicImage,
    thumbnail_width: u32,
    thumbnail_height: u32,
) -> Result<Vec<u8>, CoreError> {
    let thumb = thumbnail::resize_to_fit(frame, thumbnail_width, thumbnail_height)?;
    Ok(encoder::encode_webp(&thumb, WebPQuality::Low)?)
}

impl EdgeFrameProcessor {
    pub(super) async fn preview_thumbnail_only(
        &self,
        bounds: Option<WindowBounds>,
        permit: &CapturePermit,
    ) -> Result<CapturePreview, CoreError> {
        permit.check(CaptureAccess::CurrentScene)?;
        let origin = permit.clone();
        let source = self.authorized_capture.clone();
        let (width, height) = (self.thumbnail_width, self.thumbnail_height);
        let (frame, monitor_id, mut thumbnail) = tokio::task::spawn_blocking(move || {
            origin.check(CaptureAccess::Retain)?;
            let (frame, monitor_id) = source.capture(bounds.as_ref(), &origin)?;
            origin.check(CaptureAccess::Retain)?;
            let level = crate::unread_picture::filter_level(&origin);
            let (mut bytes, _, _) = crate::unread_picture::encode(level, &frame, (width, height))?;
            if let Err(error) = origin.check(CaptureAccess::Retain) {
                bytes.zeroize();
                return Err(error);
            }
            Ok::<_, CoreError>((Arc::new(frame), monitor_id, bytes))
        })
        .await
        .map_err(|error| CoreError::Internal {
            code: maekon_core::error_codes::InternalCode::Generic,
            message: format!("thumbnail task panicked: {error}"),
        })??;

        if let Err(error) = permit.check(CaptureAccess::Retain) {
            thumbnail.zeroize();
            return Err(error);
        }
        if let Err(error) = self.reuse_slot.store(
            permit,
            bounds,
            frame,
            monitor_id,
            thumbnail.clone(),
            (width, height),
        ) {
            thumbnail.zeroize();
            return Err(error);
        }
        Ok(CapturePreview {
            thumbnail,
            sample: None,
        })
    }
}
