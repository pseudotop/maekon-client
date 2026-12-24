use super::*;
use maekon_core::config::{ExternalDataPolicy, PiiFilterLevel, PrivacyConfig};
use maekon_core::consent::{ConsentManager, ConsentPermissions};
use maekon_core::error::CoreError;
use maekon_core::models::candidate_assessment::candidate_cli::{
    CliCandidateSurface, CliDecodedAnswer, CliRestrictionEvidence, CliTransportFailure,
};
use maekon_core::models::candidate_assessment::{AssessmentOutcome, LocalAssessmentChoice};
use maekon_core::models::candidate_decision::{CandidateSnapshot, DecisionText, DecisionUsage};
use maekon_core::models::candidate_decision_policy::CandidateDecisionPolicy;
use maekon_core::models::context::{ProcessInfo, WindowInfo};
use maekon_core::models::event::ProcessDetail;
use maekon_core::models::gui::GuiCandidate;
use maekon_core::models::intent::ElementBounds;
use maekon_core::models::ui_scene::{NormalizedBounds, UiSceneElement};
use maekon_core::ports::candidate_assessment::{CandidateAttemptGuard, CliCandidateTransportPort};
use maekon_core::ports::monitor::ProcessMonitor;
use maekon_core::ports::secret_store::SecretStore;
use std::sync::atomic::{AtomicUsize, Ordering};
use tempfile::TempDir;

type Hook = Box<dyn FnOnce() + Send>;

struct Monitor {
    window: Mutex<Option<WindowInfo>>,
    after_read: Mutex<Option<Hook>>,
}

#[async_trait]
impl ProcessMonitor for Monitor {
    async fn get_active_window(&self) -> Result<Option<WindowInfo>, CoreError> {
        let window = self.window.lock().clone();
        tokio::task::yield_now().await;
        if let Some(hook) = self.after_read.lock().take() {
            hook();
        }
        Ok(window)
    }

    async fn get_top_processes(&self, _limit: usize) -> Result<Vec<ProcessInfo>, CoreError> {
        Ok(vec![])
    }

    async fn get_detailed_processes(
        &self,
        _foreground_pid: Option<u32>,
        _top_n: usize,
    ) -> Result<Vec<ProcessDetail>, CoreError> {
        Ok(vec![])
    }
}

#[derive(Default)]
struct PanicSecrets(AtomicUsize);

#[async_trait]
impl SecretStore for PanicSecrets {
    async fn retrieve(&self, _namespace: &str, _key: &str) -> Result<Option<String>, CoreError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        panic!("subscription CLI candidate runtime must never query API secrets");
    }

    async fn store(&self, _namespace: &str, _key: &str, _value: &str) -> Result<(), CoreError> {
        unreachable!()
    }

    async fn delete(&self, _namespace: &str, _key: &str) -> Result<(), CoreError> {
        unreachable!()
    }

    async fn delete_namespace(&self, _namespace: &str) -> Result<(), CoreError> {
        unreachable!()
    }
}

struct FakeTransport {
    authority: Mutex<Result<CliCandidateAuthority, DecisionUnavailable>>,
    answer: Mutex<Result<CliDecodedAnswer, CliTransportFailure>>,
    wire_texts: Mutex<Vec<DecisionText>>,
    observe_calls: AtomicUsize,
    invoke_calls: AtomicUsize,
    on_invoke: Mutex<Option<Hook>>,
}

impl FakeTransport {
    fn new(authority: CliCandidateAuthority) -> Self {
        let model = authority.pinned_model.clone();
        Self {
            authority: Mutex::new(Ok(authority)),
            answer: Mutex::new(Ok(CliDecodedAnswer {
                choice: LocalAssessmentChoice::Selected("c0".into()),
                observed_model: Some(model),
                usage: Some(DecisionUsage {
                    input_tokens: 24,
                    output_tokens: 5,
                }),
            })),
            wire_texts: Mutex::new(Vec::new()),
            observe_calls: AtomicUsize::new(0),
            invoke_calls: AtomicUsize::new(0),
            on_invoke: Mutex::new(None),
        }
    }
}

#[async_trait]
impl CliCandidateTransportPort for FakeTransport {
    async fn observe_authority(
        &self,
        _surface: CliCandidateSurface,
    ) -> Result<CliCandidateAuthority, DecisionUnavailable> {
        self.observe_calls.fetch_add(1, Ordering::SeqCst);
        self.authority.lock().clone()
    }

    async fn invoke_candidate(
        &self,
        text: &DecisionText,
        _authority: &CliCandidateAuthority,
        _deadline: Instant,
        _guard: &dyn CandidateAttemptGuard,
    ) -> Result<CliDecodedAnswer, CliTransportFailure> {
        self.invoke_calls.fetch_add(1, Ordering::SeqCst);
        self.wire_texts.lock().push(text.clone());
        if let Some(hook) = self.on_invoke.lock().take() {
            hook();
        }
        self.answer.lock().clone()
    }
}

fn make_request(goal: &str, labels: &[&str]) -> CandidateDecisionRequest {
    CandidateDecisionRequest::new(
        CandidateSnapshot {
            goal: goal.into(),
            scene_id: "scene-1".into(),
            frame_id: "frame-1".into(),
            generation: 1,
            window: WindowInfo {
                title: "Quote Workbook".into(),
                app_name: "CalcApp".into(),
                app_bundle_id: None,
                pid: 77,
                bounds: None,
            },
            candidates: labels
                .iter()
                .enumerate()
                .map(|(index, label)| GuiCandidate {
                    eligible: true,
                    ranking_reason: None,
                    element: UiSceneElement {
                        element_id: format!("local-id-{index}"),
                        label: (*label).into(),
                        bbox_abs: ElementBounds {
                            x: 10,
                            y: 20,
                            width: 80,
                            height: 24,
                        },
                        bbox_norm: NormalizedBounds::new(0.1, 0.2, 0.3, 0.1),
                        role: Some("cell".into()),
                        intent: None,
                        state: Some("enabled".into()),
                        confidence: 0.92,
                        text_masked: None,
                        parent_id: None,
                    },
                })
                .collect(),
        },
        Instant::now(),
        Duration::from_secs(10),
    )
    .unwrap()
}

fn verified_authority(surface: CliCandidateSurface) -> CliCandidateAuthority {
    let now = Instant::now();
    let wall = SystemTime::now();
    CliCandidateAuthority {
        surface,
        executable_reference: "official-cli-bin".into(),
        pinned_model: match surface {
            CliCandidateSurface::CodexCli => "gpt-6.2-sol".into(),
            CliCandidateSurface::ClaudeCli => "claude-sonnet-5".into(),
        },
        restrictions: CliRestrictionEvidence {
            version_reference: "official-cli 1.0.0-verified".into(),
            executable_sha256: format!("sha256:{}", "a".repeat(64)),
            built_in_tools_disabled: true,
            mcp_disabled: true,
            plugins_disabled: true,
            hooks_disabled: true,
            managed_policy_compatible: true,
            internal_retry_disabled: true,
            model_fallback_disabled: true,
        },
        account_mode: CliAccountMode::VerifiedSubscription,
        valid_until: now + Duration::from_secs(300),
        wall_valid_until: wall + Duration::from_secs(300),
    }
}

fn make_approval(authority: CliCandidateAuthority, max_attempts: u32) -> CliCandidateApproval {
    CliCandidateApproval {
        approval_reference: "cli-approval-1".into(),
        principal_namespace: "principal-ns".into(),
        policy_revision: "policy-rev-1".into(),
        trigger: CandidateTrigger::UserRequest,
        max_attempts,
        expires_at: Instant::now() + Duration::from_secs(60),
        authority,
    }
}

struct RuntimeFixture {
    _dir: TempDir,
    storage: Arc<maekon_storage::sqlite::SqliteStorage>,
    #[cfg(feature = "analysis")]
    consent: Arc<ConsentManager>,
    #[cfg(feature = "analysis")]
    monitor: Arc<Monitor>,
    transport: Arc<FakeTransport>,
    secrets: Arc<PanicSecrets>,
    runtime: crate::provider_adapters::CandidateAssessmentRuntime,
    request: CandidateDecisionRequest,
}

fn unapproved_fixture(authority: &CliCandidateAuthority) -> RuntimeFixture {
    let dir = TempDir::new().unwrap();
    let storage = Arc::new(
        maekon_storage::sqlite::SqliteStorage::open(&dir.path().join("audit.db"), 30, None)
            .unwrap(),
    );
    let consent = Arc::new(ConsentManager::new(dir.path().join("consent.json")));
    consent
        .grant_consent(
            ConsentPermissions {
                full_text_extraction: true,
                ..ConsentPermissions::default()
            },
            30,
        )
        .unwrap();
    let request = make_request("Select price for alice@example.com", &["12,500", "Cancel"]);
    let monitor = Arc::new(Monitor {
        window: Mutex::new(Some(request.snapshot().window.clone())),
        after_read: Mutex::new(None),
    });
    let privacy = ExternalOcrPrivacyGuard::new(
        consent.clone(),
        PiiFilterLevel::Strict,
        ExternalDataPolicy::PiiFilterStrict,
        PrivacyConfig::default(),
        monitor.clone(),
        None,
    );
    let transport = Arc::new(FakeTransport::new(authority.clone()));
    let secrets = Arc::new(PanicSecrets::default());
    let runtime = crate::provider_adapters::build_candidate_assessment_runtime_with_cli_transport(
        CandidateDecisionPolicy {
            provider: Some(authority.surface.provider()),
            ..CandidateDecisionPolicy::default()
        },
        AiAccessMode::ProviderSubscriptionCli,
        privacy,
        storage.clone(),
        None,
        Some(secrets.clone()),
        Some(transport.clone()),
    );
    RuntimeFixture {
        _dir: dir,
        storage,
        #[cfg(feature = "analysis")]
        consent,
        #[cfg(feature = "analysis")]
        monitor,
        transport,
        secrets,
        runtime,
        request,
    }
}

#[cfg(feature = "analysis")]
impl RuntimeFixture {
    fn control(&self) -> &CliCandidateControl {
        let crate::provider_adapters::AssessmentRuntimeControl::Cli(control) =
            &self.runtime.control
        else {
            panic!("subscription CLI route must expose CliCandidateControl");
        };
        control
    }
}

#[cfg(feature = "analysis")]
fn build_fixture(surface: CliCandidateSurface, max_attempts: u32) -> RuntimeFixture {
    let authority = verified_authority(surface);
    let fixture = unapproved_fixture(&authority);
    let control = fixture.control();
    control.bind(&fixture.request).unwrap();
    control
        .approve(make_approval(authority, max_attempts))
        .unwrap();
    fixture
}

#[cfg(not(feature = "analysis"))]
#[tokio::test]
async fn subscription_cli_without_analysis_rejects_before_authority_or_inference() {
    for surface in [
        CliCandidateSurface::CodexCli,
        CliCandidateSurface::ClaudeCli,
    ] {
        let f = unapproved_fixture(&verified_authority(surface));
        assert!(matches!(
            f.runtime.control,
            crate::provider_adapters::AssessmentRuntimeControl::Off
        ));
        let result = f.runtime.provider.assess(&f.request).await;
        assert_eq!(
            result.outcome,
            AssessmentOutcome::Unavailable(DecisionUnavailable::Rejected)
        );
        assert!(result.provenance.is_none());
        assert!(result.attempts.is_empty());
        assert_eq!(f.transport.observe_calls.load(Ordering::SeqCst), 0);
        assert_eq!(f.transport.invoke_calls.load(Ordering::SeqCst), 0);
        assert_eq!(f.secrets.0.load(Ordering::SeqCst), 0);
        assert_eq!(f.storage.verify_audit_chain().verified_count, 0);
    }
}

#[test]
fn approval_validation_enforces_references_attempt_bounds_and_authority_horizon() {
    let now = Instant::now();
    let wall = SystemTime::now();
    let mut authority = verified_authority(CliCandidateSurface::ClaudeCli);
    authority.valid_until = now + Duration::from_secs(3600);
    authority.wall_valid_until = wall + Duration::from_secs(3600);

    let base = CliCandidateApproval {
        approval_reference: "ref-1".into(),
        principal_namespace: "ns-1".into(),
        policy_revision: "pol-1".into(),
        trigger: CandidateTrigger::UserRequest,
        max_attempts: 1000,
        expires_at: now + Duration::from_secs(3600),
        authority,
    };
    assert_eq!(base.validate(now, wall), Ok(()));

    let mut min_valid = base.clone();
    min_valid.max_attempts = 1;
    min_valid.expires_at = now + Duration::from_micros(1);
    assert_eq!(min_valid.validate(now, wall), Ok(()));

    let mut horizon_bounded = base.clone();
    horizon_bounded.authority.valid_until = now + Duration::from_secs(120);
    horizon_bounded.expires_at = now + Duration::from_secs(121);

    for bad in [
        CliCandidateApproval {
            approval_reference: " ".into(),
            ..base.clone()
        },
        CliCandidateApproval {
            principal_namespace: "x".repeat(257),
            ..base.clone()
        },
        CliCandidateApproval {
            policy_revision: "bad\nrev".into(),
            ..base.clone()
        },
        CliCandidateApproval {
            max_attempts: 0,
            ..base.clone()
        },
        CliCandidateApproval {
            max_attempts: 1001,
            ..base.clone()
        },
        CliCandidateApproval {
            expires_at: now,
            ..base.clone()
        },
        CliCandidateApproval {
            expires_at: now - Duration::from_micros(1),
            ..base.clone()
        },
        CliCandidateApproval {
            expires_at: now + Duration::from_secs(3601),
            ..base
        },
        horizon_bounded,
    ] {
        assert_eq!(
            bad.validate(now, wall),
            Err(DecisionUnavailable::ApprovalMissing)
        );
    }
}

#[test]
fn control_pins_privacy_detects_every_authority_field_drift_and_maps_policy_denials() {
    let req = make_request("Save", &["First", "Second"]);
    let control = CliCandidateControl::default();
    control.bind(&req).unwrap();
    let authority = verified_authority(CliCandidateSurface::CodexCli);
    control
        .approve(make_approval(authority.clone(), 2))
        .unwrap();

    let lease = control.lease(&req).unwrap();
    assert_eq!(control.pin_privacy(&req, &lease, "rev-1"), Ok(()));
    assert_eq!(control.pin_privacy(&req, &lease, "rev-1"), Ok(()));

    // Changed privacy revision or blank revision revokes permanently.
    let c_blank = CliCandidateControl::default();
    c_blank.bind(&req).unwrap();
    c_blank
        .approve(make_approval(authority.clone(), 1))
        .unwrap();
    let l_blank = c_blank.lease(&req).unwrap();
    assert_eq!(
        c_blank.pin_privacy(&req, &l_blank, " "),
        Err(DecisionUnavailable::ConsentOrPolicyDenied)
    );

    assert_eq!(
        control.pin_privacy(&req, &lease, "rev-2"),
        Err(DecisionUnavailable::ConsentOrPolicyDenied)
    );

    // Explicit revoke() permanently cancels an approved session.
    let c_revoked = CliCandidateControl::default();
    c_revoked.bind(&req).unwrap();
    c_revoked
        .approve(make_approval(authority.clone(), 1))
        .unwrap();
    c_revoked.revoke();
    assert_eq!(
        c_revoked.lease(&req).err(),
        Some(DecisionUnavailable::Cancelled)
    );

    // Each authority field drift revokes with Rejected, while Unauthenticated returns Unauthorized.
    for (mutate, expected) in [
        (
            (|a: &mut CliCandidateAuthority| a.surface = CliCandidateSurface::ClaudeCli)
                as fn(&mut CliCandidateAuthority),
            DecisionUnavailable::Rejected,
        ),
        (
            |a: &mut CliCandidateAuthority| a.executable_reference = "other-bin".into(),
            DecisionUnavailable::Rejected,
        ),
        (
            |a: &mut CliCandidateAuthority| a.pinned_model = "other-model".into(),
            DecisionUnavailable::Rejected,
        ),
        (
            |a: &mut CliCandidateAuthority| {
                a.restrictions.version_reference = "official-cli 2.0.0-verified".into();
            },
            DecisionUnavailable::Rejected,
        ),
        (
            |a: &mut CliCandidateAuthority| a.restrictions.hooks_disabled = false,
            DecisionUnavailable::Rejected,
        ),
        (
            |a: &mut CliCandidateAuthority| a.account_mode = CliAccountMode::Unauthenticated,
            DecisionUnavailable::Unauthorized,
        ),
        (
            |a: &mut CliCandidateAuthority| {
                a.valid_until = Instant::now() - Duration::from_secs(1);
            },
            DecisionUnavailable::ApprovalMissing,
        ),
    ] {
        let ctrl = CliCandidateControl::default();
        ctrl.bind(&req).unwrap();
        ctrl.approve(make_approval(authority.clone(), 1)).unwrap();
        let l = ctrl.lease(&req).unwrap();
        let mut drifted = authority.clone();
        mutate(&mut drifted);
        assert_eq!(ctrl.observe_authority(&req, &l, &drifted), Err(expected));
        assert_eq!(ctrl.lease(&req).err(), Some(DecisionUnavailable::Cancelled));
    }

    assert_eq!(
        map_policy_denial(
            CandidatePolicyDenial::AccessModeMismatch,
            CliAccountMode::VerifiedSubscription
        ),
        DecisionUnavailable::LocalOnly
    );
    assert_eq!(
        map_policy_denial(
            CandidatePolicyDenial::AuthenticationUnverified,
            CliAccountMode::Unauthenticated
        ),
        DecisionUnavailable::Unauthorized
    );
    assert_eq!(
        map_policy_denial(
            CandidatePolicyDenial::AuthenticationUnverified,
            CliAccountMode::Unknown
        ),
        DecisionUnavailable::Rejected
    );
}

#[cfg(feature = "analysis")]
#[tokio::test]
async fn factory_composes_sanitized_cli_assessment_durable_audit_and_no_output_cache() {
    let f = build_fixture(CliCandidateSurface::ClaudeCli, 2);
    let first = f.runtime.provider.assess(&f.request).await;
    assert_eq!(
        first.outcome,
        AssessmentOutcome::Selected {
            candidate_id: "local-id-0".into()
        }
    );
    let provenance = first.provenance.as_ref().unwrap();
    assert_eq!(provenance.provider, CandidateProvider::ClaudeCli);
    assert_eq!(provenance.transport, AssessmentTransport::OfficialCli);
    assert_eq!(provenance.inference_provider, "anthropic-claude-cli");
    assert_eq!(
        provenance.requested_model.as_deref(),
        Some("claude-sonnet-5")
    );
    assert_eq!(
        provenance.observed_model.as_deref(),
        Some("claude-sonnet-5")
    );
    assert!(matches!(first.evidence, AssessmentEvidence::ModelReported));
    assert!(first.cache_source.is_none());

    // Wire text sent to CLI must be PII-sanitized and opaque (`c0`, `c1`, never `local-id-0`).
    {
        let sent = f.transport.wire_texts.lock();
        assert_eq!(sent.len(), 1);
        assert!(!sent[0].goal.contains("alice@example.com"));
        assert_eq!(sent[0].candidates[0].id, "c0");
    }

    // Second identical call must NOT hit a cache: it re-observes live CLI state and consumes attempt 2.
    *f.transport.answer.lock() = Ok(CliDecodedAnswer {
        choice: LocalAssessmentChoice::Selected("c1".into()),
        observed_model: Some("claude-sonnet-5".into()),
        usage: None,
    });
    let second = f.runtime.provider.assess(&f.request).await;
    assert_eq!(
        second.outcome,
        AssessmentOutcome::Selected {
            candidate_id: "local-id-1".into()
        }
    );
    assert!(second.cache_source.is_none());
    assert_eq!(f.transport.invoke_calls.load(Ordering::SeqCst), 2);
    let AssessmentAttempt::Cli(second_attempt) = &second.attempts[0] else {
        panic!("expected CLI attempt record");
    };
    assert_eq!(
        second_attempt.cost_uncertainty,
        CliCostUncertainty::UnknownUsageAndQuota
    );

    // Third call hits non-refundable attempt budget without spawning.
    let third = f.runtime.provider.assess(&f.request).await;
    assert_eq!(
        third.outcome,
        AssessmentOutcome::Unavailable(DecisionUnavailable::BudgetExceeded)
    );
    assert!(third.attempts.is_empty());
    assert_eq!(f.transport.invoke_calls.load(Ordering::SeqCst), 2);
    assert_eq!(f.secrets.0.load(Ordering::SeqCst), 0);

    // Durable SQLite audit chain recorded 4 entries (BeforeAttempt + AfterAttempt x 2).
    let chain = f.storage.verify_audit_chain();
    assert!(chain.ok);
    assert_eq!(chain.verified_count, 4);
}

#[cfg(feature = "analysis")]
#[tokio::test]
async fn pre_and_mid_flight_auth_or_billing_drift_blocks_publication_and_retains_audit() {
    // 1. Pre-attempt API-key billing drift -> Rejected, 0 spawns, 0 audit entries.
    let f = build_fixture(CliCandidateSurface::CodexCli, 3);
    {
        let mut drifted = verified_authority(CliCandidateSurface::CodexCli);
        drifted.account_mode = CliAccountMode::AuthenticatedMeteredApiKey;
        *f.transport.authority.lock() = Ok(drifted);
    }
    let pre_drift = f.runtime.provider.assess(&f.request).await;
    assert_eq!(
        pre_drift.outcome,
        AssessmentOutcome::Unavailable(DecisionUnavailable::Rejected)
    );
    assert_eq!(f.transport.invoke_calls.load(Ordering::SeqCst), 0);
    assert_eq!(f.storage.verify_audit_chain().verified_count, 0);

    // 2. Mid-flight auth-mode drift (VerifiedSubscription -> AuthenticatedMeteredApiKey during invoke):
    //    blocks selection publication, revokes runtime, and commits AfterAttempt with usage & uncertainty.
    let f2 = build_fixture(CliCandidateSurface::ClaudeCli, 3);
    let transport_ref = f2.transport.clone();
    *f2.transport.on_invoke.lock() = Some(Box::new(move || {
        let mut drifted = verified_authority(CliCandidateSurface::ClaudeCli);
        drifted.account_mode = CliAccountMode::AuthenticatedMeteredApiKey;
        *transport_ref.authority.lock() = Ok(drifted);
    }));
    let mid_drift = f2.runtime.provider.assess(&f2.request).await;
    assert_eq!(
        mid_drift.outcome,
        AssessmentOutcome::Unavailable(DecisionUnavailable::Rejected)
    );
    assert!(mid_drift.provenance.is_none());
    assert_eq!(mid_drift.attempts.len(), 1);
    let AssessmentAttempt::Cli(recorded) = &mid_drift.attempts[0] else {
        panic!("expected CLI attempt");
    };
    assert_eq!(recorded.send_state, CliSendState::Spawned);
    assert_eq!(
        recorded.usage,
        Some(DecisionUsage {
            input_tokens: 24,
            output_tokens: 5,
        })
    );
    assert_eq!(
        recorded.cost_uncertainty,
        CliCostUncertainty::SubscriptionQuotaUnobserved
    );
    assert_eq!(recorded.failure, Some(DecisionUnavailable::Rejected));
    let chain = f2.storage.verify_audit_chain();
    assert!(chain.ok);
    assert_eq!(chain.verified_count, 2);

    // Control is permanently revoked after mid-flight drift.
    let subsequent = f2.runtime.provider.assess(&f2.request).await;
    assert_eq!(
        subsequent.outcome,
        AssessmentOutcome::Unavailable(DecisionUnavailable::Cancelled)
    );
    assert_eq!(f2.transport.invoke_calls.load(Ordering::SeqCst), 1);
}

#[cfg(feature = "analysis")]
#[tokio::test]
async fn background_trigger_scene_rebind_consent_revocation_and_clock_rollback_fail_closed() {
    // Background trigger is ineligible for subscription CLIs (0 spawns).
    let dir = TempDir::new().unwrap();
    let storage = Arc::new(
        maekon_storage::sqlite::SqliteStorage::open(&dir.path().join("bg.db"), 30, None).unwrap(),
    );
    let consent = Arc::new(ConsentManager::new(dir.path().join("consent.json")));
    consent
        .grant_consent(
            ConsentPermissions {
                full_text_extraction: true,
                ..ConsentPermissions::default()
            },
            30,
        )
        .unwrap();
    let req = make_request("Save", &["Save"]);
    let monitor = Arc::new(Monitor {
        window: Mutex::new(Some(req.snapshot().window.clone())),
        after_read: Mutex::new(None),
    });
    let privacy = ExternalOcrPrivacyGuard::new(
        consent.clone(),
        PiiFilterLevel::Strict,
        ExternalDataPolicy::PiiFilterStrict,
        PrivacyConfig::default(),
        monitor,
        None,
    );
    let authority = verified_authority(CliCandidateSurface::CodexCli);
    let transport = Arc::new(FakeTransport::new(authority.clone()));
    let runtime = crate::provider_adapters::build_candidate_assessment_runtime_with_cli_transport(
        CandidateDecisionPolicy {
            provider: Some(CandidateProvider::CodexCli),
            ..CandidateDecisionPolicy::default()
        },
        AiAccessMode::ProviderSubscriptionCli,
        privacy,
        storage,
        None,
        None,
        Some(transport.clone()),
    );
    let crate::provider_adapters::AssessmentRuntimeControl::Cli(control) = &runtime.control else {
        panic!("expected CLI control");
    };
    control.bind(&req).unwrap();
    let mut bg_approval = make_approval(authority, 1);
    bg_approval.trigger = CandidateTrigger::Background;
    control.approve(bg_approval).unwrap();
    let bg_res = runtime.provider.assess(&req).await;
    assert_eq!(
        bg_res.outcome,
        AssessmentOutcome::Unavailable(DecisionUnavailable::Rejected)
    );
    assert_eq!(transport.invoke_calls.load(Ordering::SeqCst), 0);

    // Scene rebind (A -> B) makes A stale; wall-clock rollback revokes permanently.
    let f = build_fixture(CliCandidateSurface::CodexCli, 2);
    let other_req = make_request("Other goal", &["Save"]);
    f.control().bind(&other_req).unwrap();
    assert_eq!(
        f.runtime.provider.assess(&f.request).await.outcome,
        AssessmentOutcome::Unavailable(DecisionUnavailable::Stale)
    );

    f.control()
        .set_clock_observation_for_test(SystemTime::now() + Duration::from_secs(10));
    assert_eq!(
        f.runtime.provider.assess(&other_req).await.outcome,
        AssessmentOutcome::Unavailable(DecisionUnavailable::Expired)
    );
    assert_eq!(
        f.runtime.provider.assess(&other_req).await.outcome,
        AssessmentOutcome::Unavailable(DecisionUnavailable::Cancelled)
    );

    // Consent revocation during invoke blocks late publication.
    let f_consent = build_fixture(CliCandidateSurface::ClaudeCli, 2);
    let consent_ref = f_consent.consent.clone();
    *f_consent.transport.on_invoke.lock() = Some(Box::new(move || {
        consent_ref.revoke_consent().unwrap();
    }));
    let revoked_res = f_consent.runtime.provider.assess(&f_consent.request).await;
    assert_eq!(
        revoked_res.outcome,
        AssessmentOutcome::Unavailable(DecisionUnavailable::ConsentOrPolicyDenied)
    );
    assert!(revoked_res.provenance.is_none());

    // Window focus drift during invoke blocks late publication as Stale.
    let f_win = build_fixture(CliCandidateSurface::ClaudeCli, 2);
    let monitor_ref = f_win.monitor.clone();
    *f_win.transport.on_invoke.lock() = Some(Box::new(move || {
        monitor_ref.window.lock().as_mut().unwrap().pid += 1;
    }));
    let stale_res = f_win.runtime.provider.assess(&f_win.request).await;
    assert_eq!(
        stale_res.outcome,
        AssessmentOutcome::Unavailable(DecisionUnavailable::Stale)
    );
    assert!(stale_res.provenance.is_none());
}
