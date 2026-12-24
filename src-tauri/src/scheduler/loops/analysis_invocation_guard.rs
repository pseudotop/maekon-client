//! Revocable authority for local analysis and each result sink.

use std::future::{poll_fn, Future};
use std::sync::{atomic::Ordering, Arc};

use maekon_core::config::AppConfig;
use maekon_core::config_manager::ConfigManager;
use maekon_core::error::CoreError;
use maekon_core::ports::consent_manager::{ConsentGate, ConsentManagerPort};
use maekon_core::ports::vision::{capture_denied, CaptureAccess, CapturePauseState, CapturePermit};

/// Bind the exact grant and settings publication before the provider awaits.
/// A disable/re-enable or a new grant must not revive the earlier invocation.
pub(super) struct AnalysisGrant {
    manager: ConfigManager,
    settings: Arc<AppConfig>,
    consent: Arc<dyn ConsentManagerPort>,
    consent_id: String,
}

impl AnalysisGrant {
    pub(super) fn bind(
        config: Option<ConfigManager>,
        consent: Option<Arc<dyn ConsentManagerPort>>,
    ) -> Option<Self> {
        let manager = config?;
        let settings = manager.snapshot();
        let consent = consent?;
        let consent_id = consent.effective_consent()?.consent_id;
        let grant = Self {
            manager,
            settings,
            consent,
            consent_id,
        };
        grant.check().ok()?;
        Some(grant)
    }

    pub(super) fn check(&self) -> Result<(), CoreError> {
        let record = self
            .consent
            .effective_consent()
            .ok_or_else(|| capture_denied("analysis consent unavailable"))?;
        if record.consent_id != self.consent_id
            || self.consent.erasing().load(Ordering::Acquire)
            || !crate::local_analysis_status::missing_local_analysis_permissions(
                &record.permissions,
            )
            .is_empty()
            || !self.settings.analysis.enabled
            || !Arc::ptr_eq(&self.manager.snapshot(), &self.settings)
            || !crate::scheduler::capture_permitted_now(&self.settings, &record.permissions, false)
        {
            return Err(capture_denied("analysis authority changed"));
        }
        Ok(())
    }
}

/// Periodic AX/history results share the output checks without receiving a
/// capture permit or inheriting an unrelated OCR scene.
pub(crate) trait PublicationGuard: Sync {
    fn check_publication(&self) -> Result<(), CoreError>;
}

impl PublicationGuard for CapturePermit {
    fn check_publication(&self) -> Result<(), CoreError> {
        self.check(CaptureAccess::Retain)?;
        self.check(CaptureAccess::Ocr)
    }
}

pub(super) struct PeriodicPublication<'a> {
    grant: AnalysisGrant,
    pause: &'a CapturePauseState,
    epoch: u64,
}

impl<'a> PeriodicPublication<'a> {
    pub(super) fn bind(
        config: Option<ConfigManager>,
        consent: Option<Arc<dyn ConsentManagerPort>>,
        pause: &'a CapturePauseState,
    ) -> Option<Self> {
        let epoch = pause.snapshot().ok()?;
        let grant = AnalysisGrant::bind(config, consent)?;
        Some(Self {
            grant,
            pause,
            epoch,
        })
    }
}

impl PublicationGuard for PeriodicPublication<'_> {
    fn check_publication(&self) -> Result<(), CoreError> {
        self.grant.check()?;
        self.pause.check(self.epoch)
    }
}

/// Storage and toasts can await internal locks before issuing a side effect.
/// Check before each poll, including the resumption that enters the sink.
pub(super) async fn guarded_effect<F: Future>(
    guard: Option<&dyn PublicationGuard>,
    effect: F,
) -> Result<F::Output, CoreError> {
    let mut effect = std::pin::pin!(effect);
    poll_fn(|cx| {
        if let Some(guard) = guard {
            guard.check_publication()?;
        }
        effect.as_mut().poll(cx).map(Ok)
    })
    .await
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum PeriodicInvocationBlock {
    AnalysisDisabled,
    ConsentRequired(Vec<&'static str>),
    CapturePolicyBlocked,
}

pub(super) struct LiveAnalysisConfig {
    pub(super) config: Option<Arc<maekon_core::config::AppConfig>>,
    pub(super) enabled: bool,
}

/// Read one internally consistent live settings snapshot and resolve the
/// analysis switch, falling back to the spawn-time value only in compositions
/// without a `ConfigManager`.
pub(super) fn analysis_config_now(
    config_manager: Option<&ConfigManager>,
    fallback_analysis_enabled: bool,
) -> LiveAnalysisConfig {
    let config = config_manager.map(ConfigManager::snapshot);
    let enabled = config
        .as_ref()
        .map_or(fallback_analysis_enabled, |config| config.analysis.enabled);
    LiveAnalysisConfig { config, enabled }
}

/// Re-read every revocable authority at the final provider boundary. The
/// periodic loop awaits a synchronous server-coexistence read after its first
/// tick snapshot, so that earlier snapshot is not sufficient authorization.
pub(super) fn periodic_invocation_block(
    config_manager: Option<&ConfigManager>,
    fallback_analysis_enabled: bool,
    consent_manager: Option<&Arc<dyn ConsentManagerPort>>,
    capture_paused: bool,
) -> Option<PeriodicInvocationBlock> {
    let live_config = analysis_config_now(config_manager, fallback_analysis_enabled);
    let permissions = ConsentGate::from_ref(consent_manager).permissions_snapshot();
    let capture_permitted = live_config.config.as_ref().is_some_and(|cfg| {
        crate::scheduler::capture_permitted_now(cfg, &permissions, capture_paused)
    });
    classify_periodic_invocation(live_config.enabled, &permissions, capture_permitted)
}

fn classify_periodic_invocation(
    analysis_enabled: bool,
    permissions: &maekon_core::consent::ConsentPermissions,
    capture_permitted: bool,
) -> Option<PeriodicInvocationBlock> {
    if !analysis_enabled {
        return Some(PeriodicInvocationBlock::AnalysisDisabled);
    }
    let missing = crate::local_analysis_status::missing_local_analysis_permissions(permissions);
    if !missing.is_empty() {
        return Some(PeriodicInvocationBlock::ConsentRequired(missing));
    }
    if !capture_permitted {
        return Some(PeriodicInvocationBlock::CapturePolicyBlocked);
    }
    None
}

#[cfg(feature = "local-suggestions")]
pub(super) async fn record_periodic_invocation_block(
    manager: Option<&Arc<crate::suggestion_manager::SuggestionManager>>,
    block: PeriodicInvocationBlock,
) {
    use crate::local_analysis_status::{
        LocalAnalysisProducer, LocalAnalysisStatus, LocalAnalysisStatusKind,
    };

    let Some(manager) = manager else {
        return;
    };
    match block {
        PeriodicInvocationBlock::AnalysisDisabled => {
            crate::local_analysis_status::record_periodic_status(
                Some(manager),
                LocalAnalysisStatusKind::PolicyBlocked,
                "analysis_disabled",
                0,
            )
            .await;
        }
        PeriodicInvocationBlock::ConsentRequired(missing) => {
            let queue_count = manager.queue().lock().await.len();
            manager
                .record_local_analysis(LocalAnalysisStatus::consent_required(
                    LocalAnalysisProducer::Periodic,
                    missing,
                    queue_count,
                ))
                .await;
        }
        PeriodicInvocationBlock::CapturePolicyBlocked => {
            crate::local_analysis_status::record_periodic_status(
                Some(manager),
                LocalAnalysisStatusKind::PolicyBlocked,
                "capture_policy_blocked",
                0,
            )
            .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn final_gate_observes_consent_withdrawn_after_the_tick_snapshot() {
        let initial = maekon_core::consent::ConsentPermissions {
            screen_capture: true,
            ocr_processing: true,
            activity_pattern_learning: true,
            ..Default::default()
        };
        assert_eq!(classify_periodic_invocation(true, &initial, true), None);

        let mut withdrawn = initial;
        withdrawn.ocr_processing = false;
        assert!(matches!(
            classify_periodic_invocation(true, &withdrawn, true),
            Some(PeriodicInvocationBlock::ConsentRequired(missing))
                if missing == vec!["ocr_processing"]
        ));
    }

    #[test]
    fn live_analysis_switch_overrides_stale_fallback() {
        let fixture_dir = tempfile::tempdir().expect("config tempdir");
        let manager = ConfigManager::with_paths(fixture_dir.path().join("config.json"), None)
            .expect("create isolated config");
        manager
            .update_with(|config| {
                config.analysis.enabled = false;
                Ok(())
            })
            .expect("disable analysis");
        assert!(!analysis_config_now(Some(&manager), true).enabled);

        manager
            .update_with(|config| {
                config.analysis.enabled = true;
                Ok(())
            })
            .expect("enable analysis");
        assert!(analysis_config_now(Some(&manager), false).enabled);
    }

    #[test]
    fn a_grant_needs_the_switch_every_permission_and_no_erasure() {
        use maekon_core::consent::{ConsentManager, ConsentPermissions};

        let dir = tempfile::tempdir().expect("grant tempdir");
        let config = ConfigManager::with_paths(dir.path().join("config.json"), None)
            .expect("create isolated config");
        let switch = |enabled| {
            config
                .update_with(|config| {
                    config.analysis.enabled = enabled;
                    Ok(())
                })
                .expect("set the analysis switch");
        };
        let consent: Arc<dyn ConsentManagerPort> =
            Arc::new(ConsentManager::new(dir.path().join("consent.json")));
        let allow = |ocr_processing, activity_pattern_learning| {
            consent
                .grant_consent(
                    ConsentPermissions {
                        screen_capture: true,
                        ocr_processing,
                        activity_pattern_learning,
                        ..Default::default()
                    },
                    30,
                )
                .expect("grant synthetic consent");
        };
        let bind = || AnalysisGrant::bind(Some(config.clone()), Some(consent.clone()));

        switch(true);
        allow(true, true);
        let grant = bind().expect("every condition holds");
        consent.erasing().store(true, Ordering::Release);
        assert_eq!(
            grant.check().expect_err("an erasure is running").code(),
            capture_denied("").code()
        );
        consent.erasing().store(false, Ordering::Release);
        grant.check().expect("the erasure ended");

        switch(false);
        assert!(bind().is_none(), "the analysis switch is off");
        switch(true);
        for (ocr, learning) in [(false, true), (true, false)] {
            allow(ocr, learning);
            assert!(bind().is_none(), "ocr={ocr} learning={learning}");
        }
        allow(true, true);
        assert!(bind().is_some(), "the last refusals had one cause each");
    }
}
