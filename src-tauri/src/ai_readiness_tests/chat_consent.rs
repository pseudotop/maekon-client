#![cfg(test)]

use super::*;

#[test]
fn selected_invocation_ready_cli_requires_full_text_consent_and_tracks_withdrawal() {
    let provider = provider_snapshot(
        "provider_surface.openai.subprocess_cli",
        FeatureAvailability::Available,
        Some(ProviderCliReadiness::InvocationReady),
    );
    let mut config = AppConfig::default_config();
    config.ai_provider.access_mode = AiAccessMode::ProviderSubscriptionCli;
    config.ai_provider.llm_api = Some(endpoint("provider_surface.openai.subprocess_cli"));

    for granted in [false, true, false] {
        let permissions = maekon_core::consent::ConsentPermissions {
            full_text_extraction: granted,
            ..Default::default()
        };
        let readiness = build_ai_readiness_snapshot(&provider, &config, &config, &permissions);
        let chat = readiness
            .find(AiCapabilityId::ChatSubprocess)
            .expect("subprocess chat readiness");
        assert_eq!(
            chat.dimensions.consent,
            vec![AiConsentReadiness {
                field: AiConsentField::FullTextExtraction,
                granted,
            }]
        );
        if granted {
            assert_analysis_readiness(chat, AiReadinessReasonCode::Ready, AiReadinessAction::None);
        } else {
            assert_analysis_readiness(
                chat,
                AiReadinessReasonCode::ConsentRequired,
                AiReadinessAction::OpenPrivacyConsent,
            );
            let mut missing_dimension = chat.dimensions.clone();
            missing_dimension.consent.clear();
            // Removing consent alone cannot enable a transport missing from the build.
            assert_analysis_readiness(
                &evaluate_ai_readiness(AiCapabilityId::ChatSubprocess, missing_dimension),
                AiReadinessReasonCode::Ready,
                AiReadinessAction::None,
            );
        }
        assert_eq!(readiness.capabilities.len(), 7);
    }
}

#[test]
fn configured_http_is_unverified_until_a_model_invocation_succeeds() {
    let provider = provider_snapshot(
        "provider_surface.fixture.direct_http",
        FeatureAvailability::Available,
        None,
    );
    let mut config = AppConfig::default_config();
    config.ai_provider.access_mode = AiAccessMode::ProviderApiKey;
    config.ai_provider.llm_api = Some(endpoint("provider_surface.fixture.direct_http"));

    let denied = build_ai_readiness_snapshot(&provider, &config, &config, &Default::default());
    let denied_chat = denied
        .find(AiCapabilityId::ChatHttpApi)
        .expect("HTTP chat readiness");
    assert_analysis_readiness(
        denied_chat,
        AiReadinessReasonCode::ConsentRequired,
        AiReadinessAction::OpenPrivacyConsent,
    );

    let readiness = build_ai_readiness_snapshot(
        &provider,
        &config,
        &config,
        &maekon_core::consent::ConsentPermissions {
            full_text_extraction: true,
            ..Default::default()
        },
    );

    let chat = readiness
        .find(AiCapabilityId::ChatHttpApi)
        .expect("HTTP chat readiness");
    assert_analysis_readiness(
        chat,
        AiReadinessReasonCode::ProviderInvocationUnverified,
        AiReadinessAction::VerifyProviderInvocation,
    );
    assert_eq!(
        chat.dimensions.model_availability,
        AiModelAvailability::Unverified
    );
}
