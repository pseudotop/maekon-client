//! Provider routing before optional HTTP factories and credential discovery.

use maekon_core::config::AiAccessMode;
use maekon_core::models::candidate_decision::DecisionUnavailable;
use maekon_core::models::candidate_decision_policy::CandidateDecisionPolicy;
use maekon_core::ports::candidate_assessment::{
    CandidateAssessmentPort, CliCandidateTransportPort, LocalCandidateModelPort,
};
use maekon_core::ports::secret_store::SecretStore;
use std::sync::Arc;

#[cfg(feature = "analysis")]
use super::cli_candidate_assessment::CliCandidateAssessment;
use super::cli_candidate_assessment::CliCandidateControl;
use super::local_candidate_assessment::{LocalAssessmentControl, LocalCandidateAssessment};
#[cfg(feature = "analysis")]
use super::JevCandidateAssessment;
use super::{
    candidate_assessment_route, CandidateAssessmentRoute, ExternalOcrPrivacyGuard,
    UnavailableCandidateAssessment,
};

pub struct CandidateAssessmentRuntime {
    pub provider: Arc<dyn CandidateAssessmentPort>,
    pub control: AssessmentRuntimeControl,
}

pub enum AssessmentRuntimeControl {
    Off,
    Local(LocalAssessmentControl),
    Cli(CliCandidateControl),
    #[cfg(feature = "analysis")]
    Jev(super::CandidateDecisionControl),
}

fn unavailable(reason: DecisionUnavailable) -> CandidateAssessmentRuntime {
    CandidateAssessmentRuntime {
        provider: Arc::new(UnavailableCandidateAssessment::new(reason)),
        control: AssessmentRuntimeControl::Off,
    }
}

/// Build an inert runtime. Callers must bind and explicitly approve it before
/// use. A missing provider always preserves the advisory/manual fallback contract.
/// No consumer, model download, daemon startup or OS execution is wired here.
pub fn build_candidate_assessment_runtime(
    policy: CandidateDecisionPolicy,
    mode: AiAccessMode,
    privacy: ExternalOcrPrivacyGuard,
    storage: Arc<maekon_storage::sqlite::SqliteStorage>,
    local_endpoint: Option<&str>,
    secrets: Option<Arc<dyn SecretStore>>,
) -> CandidateAssessmentRuntime {
    build_candidate_assessment_runtime_with_cli_transport(
        policy,
        mode,
        privacy,
        storage,
        local_endpoint,
        secrets,
        None,
    )
}

/// Build an inert runtime with an optional injected subscription-CLI transport
/// for deterministic offline/fake-executable verification (#14261, #12423).
pub fn build_candidate_assessment_runtime_with_cli_transport(
    policy: CandidateDecisionPolicy,
    mode: AiAccessMode,
    privacy: ExternalOcrPrivacyGuard,
    storage: Arc<maekon_storage::sqlite::SqliteStorage>,
    local_endpoint: Option<&str>,
    secrets: Option<Arc<dyn SecretStore>>,
    cli_transport: Option<Arc<dyn CliCandidateTransportPort>>,
) -> CandidateAssessmentRuntime {
    let route = match candidate_assessment_route(policy, mode) {
        Ok(route) => route,
        Err(reason) => return unavailable(reason),
    };
    match route {
        CandidateAssessmentRoute::LocalRules | CandidateAssessmentRoute::LocalModel => {
            let model: Option<Arc<dyn LocalCandidateModelPort>> =
                if route == CandidateAssessmentRoute::LocalModel {
                    #[cfg(feature = "analysis")]
                    {
                        let Some(endpoint) = local_endpoint else {
                            return unavailable(DecisionUnavailable::Rejected);
                        };
                        let Ok(client) =
                            maekon_network::local_candidate_model::LocalCandidateModelClient::new(
                                endpoint,
                            )
                        else {
                            return unavailable(DecisionUnavailable::Transport);
                        };
                        Some(Arc::new(client))
                    }
                    #[cfg(not(feature = "analysis"))]
                    {
                        let _ = local_endpoint;
                        return unavailable(DecisionUnavailable::Rejected);
                    }
                } else {
                    None
                };
            let audit = Arc::new(maekon_storage::sqlite::SqliteCandidateDecisionAudit::new(
                storage,
            ));
            let (provider, control) =
                LocalCandidateAssessment::new(policy, mode, privacy, audit, model);
            CandidateAssessmentRuntime {
                provider: Arc::new(provider),
                control: AssessmentRuntimeControl::Local(control),
            }
        }
        CandidateAssessmentRoute::CodexCli | CandidateAssessmentRoute::ClaudeCli => {
            #[cfg(feature = "analysis")]
            {
                let transport = cli_transport.unwrap_or_else(|| {
                    Arc::new(
                        crate::subprocess_provider::candidate_cli::SubprocessCliCandidateTransport::discover_default(),
                    )
                });
                let audit = Arc::new(maekon_storage::sqlite::SqliteCandidateDecisionAudit::new(
                    storage,
                ));
                let (provider, control) =
                    CliCandidateAssessment::new(policy, mode, privacy, audit, transport);
                CandidateAssessmentRuntime {
                    provider: Arc::new(provider),
                    control: AssessmentRuntimeControl::Cli(control),
                }
            }
            #[cfg(not(feature = "analysis"))]
            {
                let _ = cli_transport;
                unavailable(DecisionUnavailable::Rejected)
            }
        }
        CandidateAssessmentRoute::JevDirect => {
            #[cfg(feature = "analysis")]
            {
                let Some(secrets) = secrets else {
                    return unavailable(DecisionUnavailable::CredentialUnavailable);
                };
                match super::build_candidate_decision_runtime(privacy, storage, secrets, mode) {
                    Ok((provider, control)) => CandidateAssessmentRuntime {
                        provider: Arc::new(JevCandidateAssessment::new(provider)),
                        control: AssessmentRuntimeControl::Jev(control),
                    },
                    Err(_) => unavailable(DecisionUnavailable::Transport),
                }
            }
            #[cfg(not(feature = "analysis"))]
            {
                let _ = secrets;
                unavailable(DecisionUnavailable::Rejected)
            }
        }
    }
}
