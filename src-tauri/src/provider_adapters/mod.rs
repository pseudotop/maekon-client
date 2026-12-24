mod candidate_assessment_factory;
pub use candidate_assessment_factory::{
    build_candidate_assessment_runtime, build_candidate_assessment_runtime_with_cli_transport,
    AssessmentRuntimeControl, CandidateAssessmentRuntime,
};
mod cli_candidate_assessment;
pub use cli_candidate_assessment::{CliCandidateApproval, CliCandidateControl, CliCandidateLease};
mod local_candidate_rules;
pub use local_candidate_rules::local_exact_label_choice;
mod candidate_assessment_routing;
pub use candidate_assessment_routing::{
    candidate_assessment_route, CandidateAssessmentRoute, JevCandidateAssessment,
    UnavailableCandidateAssessment,
};
#[cfg(test)]
mod candidate_evaluation_tests;
mod local_candidate_assessment;
#[cfg(test)]
mod local_candidate_privacy_tests;
pub use local_candidate_assessment::{
    LocalAssessmentApproval, LocalAssessmentControl, LocalAssessmentLease,
};
mod gateway_candidate_control;
pub use gateway_candidate_control::{
    GatewayCandidateApproval, GatewayCandidateControl, GatewayCandidateLease,
};
mod codex_ui_approval_hook;
// `FallbackLlmProvider`/`LoopbackLlmProvider` are constructed only by
// `llm_resolver::resolve_local_model_llm_provider`'s `feature = "analysis"`
// arm — the whole module (including its self-contained unit tests) is
// unreachable under `--no-default-features`, so it is gated to match rather
// than leaving the structs to trip `dead_code` there (#7743 ctd-W3 A2b
// follow-up).
#[cfg(feature = "analysis")]
mod fallback_llm;
// `GuardedAnalysisProvider` is constructed only by
// `guard_external_analysis_provider` below, which is itself analysis-only
// (its sole caller, `agent_runtime::analysis_helpers::build_analysis_provider`,
// is `#[cfg(feature = "analysis")]`) — same rationale as `fallback_llm` above.
#[cfg(feature = "analysis")]
mod guarded_analysis;
#[cfg(feature = "analysis")]
mod guarded_candidate_decision;
#[cfg(feature = "analysis")]
pub use guarded_candidate_decision::{
    CandidateDecisionControl, CandidateDecisionPreparer, CandidateShadowApproval,
    PreparedCandidateDecision,
};
mod guarded_conversation;
mod guarded_llm;
mod guarded_ocr;
mod helpers;
mod llm_resolver;
mod observed_llm;
mod ocr_resolver;
mod surface;
mod types;

#[cfg(all(test, feature = "analysis"))]
mod tests;

pub(crate) use codex_ui_approval_hook::{CodexApprovalRegistry, CodexUiApprovalHook};
pub(crate) use guarded_conversation::{ConversationContentGuard, GuardedConversationSession};
pub(crate) use types::ensure_non_external_endpoints_are_loopback;
pub use types::{AiProviderAdapters, ExternalOcrPrivacyGuard, ProviderSource};

use std::sync::Arc;

use maekon_core::config::{AiAccessMode, AiProviderConfig, PiiFilterLevel};
use maekon_core::error::CoreError;
// Only used by `guard_external_analysis_provider` below, itself gated.
#[cfg(feature = "analysis")]
use maekon_core::ports::analysis_provider::AnalysisProvider;
use maekon_core::ports::llm_provider::LlmCallHealth;
#[cfg(feature = "analysis")]
use maekon_core::ports::oauth::OAuthPort;
use maekon_core::ports::secret_store::SecretStoreSet;
#[cfg(feature = "analysis")]
use maekon_core::provider_surface::ProviderSurfaceTransport;
use ocr_resolver::best_local_ocr_provider;

use llm_resolver::resolve_cli_subscription_llm_provider_with_detected;
use llm_resolver::resolve_local_model_llm_provider;
#[cfg(feature = "analysis")]
use llm_resolver::{resolve_llm_provider, resolve_llm_provider_oauth};
use ocr_resolver::resolve_cli_subscription_ocr_provider;
#[cfg(feature = "analysis")]
use ocr_resolver::{resolve_ocr_provider, resolve_ocr_provider_oauth};
use surface::resolve_direct_surface_adapters;
#[cfg(feature = "analysis")]
use surface::{configured_ocr_surface_transport, llm_uses_managed_oauth};
use types::ProviderSource as PS;

use crate::subprocess_provider::probe_known_cli_surfaces;

// Sole caller: `agent_runtime::analysis_helpers::build_analysis_provider`,
// which is itself `#[cfg(feature = "analysis")]` — gate to match (#7743
// ctd-W3 A2b follow-up). `GuardedAnalysisProvider` (constructed below) is
// gated at its module declaration above for the same reason.
#[cfg(feature = "analysis")]
pub(crate) fn guard_external_analysis_provider(
    provider: Arc<dyn AnalysisProvider>,
    privacy_guard: Option<ExternalOcrPrivacyGuard>,
) -> Result<Arc<dyn AnalysisProvider>, CoreError> {
    let guard = privacy_guard.ok_or_else(|| CoreError::Config {
        code: maekon_core::error_codes::ConfigCode::Missing,
        message: "External analysis provider requires a runtime privacy guard.".to_string(),
    })?;
    Ok(Arc::new(guarded_analysis::GuardedAnalysisProvider::new(
        provider, guard,
    )) as Arc<dyn AnalysisProvider>)
}

pub fn resolve_ai_provider_adapters(
    config: &AiProviderConfig,
    pii_filter_level: PiiFilterLevel,
    external_ocr_privacy_guard: Option<ExternalOcrPrivacyGuard>,
    secret_stores: Option<SecretStoreSet>,
    #[cfg(feature = "analysis")] oauth_port: Option<Arc<dyn OAuthPort>>,
    // D7 (#4812 / E20-20): the single shared workspace-wide circuit-breaker
    // registry from the composition root. Every remote provider adapter resolved
    // below (OCR/LLM, direct/OAuth) clones this one Arc, so adapters targeting the
    // same endpoint converge on a single breaker (iter-011 consolidation done).
    breaker_registry: Arc<crate::breaker_registry::CircuitBreakerRegistry>,
    // Per-call LLM health handle forwarded to the LocalModel/FU-3 arms only.
    // `None` is safe and leaves those arms with no health tracking.
    llm_call_health: Option<Arc<LlmCallHealth>>,
) -> Result<AiProviderAdapters, CoreError> {
    let mut adapters = match config.access_mode.normalized_for_ai_surfaces() {
        AiAccessMode::LocalModel => {
            // OCR: unchanged — best local OCR (Tesseract / macOS Vision).
            // LLM: C3 — route to loopback Ollama via FallbackLlmProvider;
            //      rule matcher demoted to runtime fallback.
            // Ok-degrade invariant: resolve_local_model_llm_provider never
            // returns Err (Decision 1), so this arm cannot trigger
            // should_fallback_to_noop in automation_controller_builder.
            let (llm, llm_source, llm_fallback_reason) = resolve_local_model_llm_provider(
                config,
                external_ocr_privacy_guard.clone(),
                breaker_registry,
                // #5734: wire the per-call health handle into the Ollama
                // provider so `AutomationStatusDto.llm_healthy` reflects
                // real per-call success/failure.
                llm_call_health,
            )?;
            Ok(AiProviderAdapters {
                ocr: best_local_ocr_provider(),
                llm,
                ocr_source: PS::Local,
                llm_source,
                ocr_fallback_reason: None,
                llm_fallback_reason,
            })
        }
        AiAccessMode::ProviderSubscriptionCli => {
            let probed = probe_known_cli_surfaces();
            let (ocr, ocr_source, ocr_fallback_reason) = resolve_cli_subscription_ocr_provider(
                config,
                pii_filter_level,
                external_ocr_privacy_guard.clone(),
                secret_stores.clone(),
                &probed,
                breaker_registry.clone(),
            )?;
            let (llm, llm_source, llm_fallback_reason) =
                resolve_cli_subscription_llm_provider_with_detected(
                    config,
                    external_ocr_privacy_guard.clone(),
                    &probed,
                )?;
            Ok(AiProviderAdapters {
                ocr,
                llm,
                ocr_source,
                llm_source,
                ocr_fallback_reason,
                llm_fallback_reason,
            })
        }
        AiAccessMode::ProviderApiKey => resolve_direct_surface_adapters(
            config,
            pii_filter_level,
            external_ocr_privacy_guard,
            secret_stores,
            breaker_registry,
            llm_call_health,
        ),
        AiAccessMode::ProviderOAuth => {
            #[cfg(feature = "analysis")]
            {
                let ocr_uses_managed = matches!(
                    configured_ocr_surface_transport(config),
                    Some((_, ProviderSurfaceTransport::ManagedOAuth))
                );
                let llm_uses_managed = llm_uses_managed_oauth(config);
                let oauth = if ocr_uses_managed || llm_uses_managed {
                    Some(oauth_port.ok_or_else(|| {
                        CoreError::Config { code: maekon_core::error_codes::ConfigCode::Invalid, message: "ProviderOAuth mode requires an initialized OAuth runtime for managed provider surfaces.".to_string(), }
                    })?)
                } else {
                    None
                };
                let (ocr, ocr_source, ocr_fallback_reason) = if ocr_uses_managed {
                    resolve_ocr_provider_oauth(
                        config,
                        pii_filter_level,
                        external_ocr_privacy_guard.clone(),
                        oauth.clone().ok_or_else(|| CoreError::Config {
                            code: maekon_core::error_codes::ConfigCode::Invalid,
                            message: "oauth runtime required for managed OCR mode".into(),
                        })?,
                        breaker_registry.clone(),
                    )?
                } else {
                    resolve_ocr_provider(
                        config,
                        pii_filter_level,
                        external_ocr_privacy_guard.clone(),
                        secret_stores.clone(),
                        breaker_registry.clone(),
                    )?
                };
                let (llm, llm_source, llm_fallback_reason) = if llm_uses_managed {
                    resolve_llm_provider_oauth(
                        config,
                        external_ocr_privacy_guard.clone(),
                        oauth.clone().ok_or_else(|| CoreError::Config {
                            code: maekon_core::error_codes::ConfigCode::Invalid,
                            message: "oauth runtime required for managed LLM mode".into(),
                        })?,
                        breaker_registry,
                    )?
                } else {
                    resolve_llm_provider(
                        config,
                        external_ocr_privacy_guard.clone(),
                        secret_stores.clone(),
                        breaker_registry,
                        // OAuth arm: non-managed LLM uses resolve_llm_provider
                        // which may hit the Local sub-arm (FU-3). Forward handle.
                        llm_call_health,
                    )?
                };
                Ok(AiProviderAdapters {
                    ocr,
                    llm,
                    ocr_source,
                    llm_source,
                    ocr_fallback_reason,
                    llm_fallback_reason,
                })
            }
            #[cfg(not(feature = "analysis"))]
            {
                // Iter-109: feature-gate disabled = service unavailable.
                Err(CoreError::ServiceUnavailable {
                    code: maekon_core::error_codes::ServiceCode::Unavailable,
                    message: "ProviderOAuth mode requires the 'analysis' feature".to_string(),
                })
            }
        }
    }?;
    adapters.llm = Arc::new(observed_llm::ConfiguredLlmProvider::new(
        adapters.llm,
        config,
    ));
    Ok(adapters)
}

/// Build an inert advisory runtime. The trusted caller must separately bind a
/// fresh snapshot and supply approved shadow-session evidence before any egress.
/// No GUI command or suggestion consumer is wired by this factory (#12422).
#[cfg(feature = "analysis")]
pub fn build_candidate_decision_runtime(
    privacy: ExternalOcrPrivacyGuard,
    storage: Arc<maekon_storage::sqlite::SqliteStorage>,
    secrets: Arc<dyn maekon_core::ports::secret_store::SecretStore>,
    mode: AiAccessMode,
) -> Result<
    (
        Arc<dyn maekon_core::ports::candidate_decision::CandidateDecisionPort>,
        CandidateDecisionControl,
    ),
    CoreError,
> {
    let backend = maekon_network::candidate_decision_client::JevCandidateDecisionClient::new()
        .map_err(|_| CoreError::Config {
            code: maekon_core::error_codes::ConfigCode::Invalid,
            message: "Candidate decision transport initialization failed".into(),
        })?;
    let audit = maekon_storage::sqlite::SqliteCandidateDecisionAudit::new(storage);
    let (provider, control) = guarded_candidate_decision::GuardedCandidateDecision::new(
        Arc::new(backend),
        Arc::new(audit),
        secrets,
        privacy,
        mode,
    );
    Ok((Arc::new(provider), control))
}

#[cfg(test)]
#[cfg(feature = "analysis")]
mod intent_observation_tests {
    use super::*;
    use maekon_core::config::{AiProviderType, ExternalApiEndpoint};
    use maekon_core::models::intent_execution::*;
    use maekon_core::ports::llm_provider::ScreenContext;

    #[tokio::test]
    async fn factory_rule_degradation_preserves_requested_model_and_one_actual_attempt() {
        // The cleartext remote endpoint is refused at construction. No server,
        // external inference or invented failed model call is needed.
        let config = AiProviderConfig {
            access_mode: AiAccessMode::LocalModel,
            llm_api: Some(ExternalApiEndpoint {
                endpoint: "http://canary.invalid:11434/v1/responses".into(),
                api_key: String::new(),
                model: Some("CANARY_MODEL".into()),
                timeout_secs: 5,
                provider_type: AiProviderType::Ollama,
                surface_id: Some("provider_surface.ollama.local_http".into()),
                credential: None,
            }),
            ..Default::default()
        };
        let adapters = resolve_ai_provider_adapters(
            &config,
            PiiFilterLevel::Standard,
            None,
            None,
            None,
            maekon_http_core::circuit_breaker::CircuitBreakerRegistry::new(),
            None,
        )
        .unwrap();
        let observer = IntentExecutionObserver::new(IntentSubmission::default());
        observer.configure(
            adapters.llm.intent_requested_provider_class(),
            adapters.llm.intent_configuration_reason(),
        );
        let screen = ScreenContext {
            visible_texts: vec![],
            active_app: String::new(),
            active_window_title: String::new(),
            layout_description: None,
        };
        adapters
            .llm
            .interpret_intent_observed(&screen, "save", None, &observer)
            .await
            .unwrap();
        observer.planning_succeeded();
        let receipt = observer.snapshot();
        assert_eq!(
            receipt.requested_provider_class,
            IntentProviderClass::LocalModel
        );
        assert_eq!(
            receipt.configuration_reason,
            Some(IntentConfigurationReason::RuleOnlyDegradation)
        );
        assert_eq!(receipt.attempts.len(), 1);
        assert_eq!(
            receipt.attempts[0].effective_provider_class,
            IntentProviderClass::Rule
        );
        assert_eq!(receipt.attempts[0].outcome, IntentAttemptOutcome::Succeeded);
        assert_eq!(receipt.planning_outcome, IntentPlanningOutcome::Rule);
        assert!(!serde_json::to_string(&receipt).unwrap().contains("CANARY"));
        assert!(!serde_json::to_string(&receipt)
            .unwrap()
            .contains("canary.invalid"));
    }
}
