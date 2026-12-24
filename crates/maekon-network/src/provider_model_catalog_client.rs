use async_trait::async_trait;
use maekon_core::ports::provider_model_catalog::{
    ProviderModelCatalogError, ProviderModelCatalogPort, ProviderModelCatalogRequest,
    ProviderModelCatalogResponse,
};
use reqwest::header::{HeaderName, HeaderValue};

use crate::ANTHROPIC_API_VERSION;

#[derive(Debug, Clone, Default)]
pub struct ReqwestProviderModelCatalogClient;

impl ReqwestProviderModelCatalogClient {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl ProviderModelCatalogPort for ReqwestProviderModelCatalogClient {
    async fn fetch_models(
        &self,
        request: ProviderModelCatalogRequest,
    ) -> Result<ProviderModelCatalogResponse, ProviderModelCatalogError> {
        maekon_core::config_manager::AiEgress::ModelCatalog
            .check(&request.endpoint)
            .map_err(|error| ProviderModelCatalogError::Request(error.to_string()))?;
        // #6892: redirect=none — model discovery is also a provider egress that carries
        // api-key/Bearer headers, so disable 30x following (F1 sibling; SSRF host guard is #6894).
        // #8045 C3: https_only backstop. When the maekon-web SSRF guard has already
        // resolved+validated the host and pinned it to loopback address(es) (see the
        // `resolved_addrs` pin below), the actual connection target is loopback, so
        // cleartext is safe even if the endpoint's host string is not literally
        // loopback. Otherwise derive from the endpoint URL — remote endpoints are
        // HTTPS-only, loopback endpoints (e.g. Ollama) keep cleartext.
        let pinned_all_loopback = !request.resolved_addrs.is_empty()
            && request.resolved_addrs.iter().all(|a| a.ip().is_loopback());
        let transport_policy = if pinned_all_loopback {
            maekon_http_core::outbound::TransportPolicy::AllowLoopbackCleartext
        } else {
            maekon_http_core::outbound::TransportPolicy::for_endpoint(&request.endpoint)
        };
        let mut builder = maekon_http_core::outbound::hardened_client_builder(transport_policy)
            .timeout(request.timeout);

        // #6902: when the caller (maekon-web SSRF guard) has already resolved and validated
        // the endpoint host and passed it via `resolved_addrs`, pin that host to these
        // addresses so the transport cannot re-resolve DNS (closing the TOCTOU rebinding
        // window). Apply `resolve_to_addrs` with the bracket-stripped host key
        // (analysis_client::build_loopback_pinned_client precedent; an IP-literal host makes
        // reqwest skip DNS, so the pin is irrelevant either way).
        if !request.resolved_addrs.is_empty() {
            if let Some(host_key) = reqwest::Url::parse(&request.endpoint)
                .ok()
                .and_then(|url| url.host_str().map(host_key_for_pin))
            {
                builder = builder.resolve_to_addrs(&host_key, &request.resolved_addrs);
            }
        }

        let client = builder
            .build()
            .map_err(|error| ProviderModelCatalogError::ClientBuild(error.to_string()))?;

        let mut builder = client.get(&request.endpoint);
        for header in request.headers {
            let name = HeaderName::from_bytes(header.name.as_bytes()).map_err(|error| {
                ProviderModelCatalogError::InvalidHeader(format!("{}: {error}", header.name))
            })?;
            let value = HeaderValue::from_str(&header.value).map_err(|error| {
                ProviderModelCatalogError::InvalidHeader(format!("{}: {error}", header.name))
            })?;
            builder = builder.header(name, value);
        }

        let response = builder
            .send()
            .await
            .map_err(|error| ProviderModelCatalogError::Request(error.to_string()))?;
        let status = response.status().as_u16();
        // #6949: cap the BYOK provider model-catalog response body — a compromised/
        // MITM provider (this carries the api-key/Bearer) could otherwise stream
        // multi-GB and OOM the agent. The multiline `.text().await` here evaded the
        // single-line grep in the #6939/#6940 sweep (the recurring blind spot).
        let body = maekon_http_core::outbound::read_text_capped(
            response,
            maekon_http_core::outbound::MAX_AI_RESPONSE_BYTES,
        )
        .await
        .map_err(|e| {
            ProviderModelCatalogError::ResponseBody(match e {
                maekon_http_core::outbound::BodyReadError::Transport(error) => error.to_string(),
                maekon_http_core::outbound::BodyReadError::TooLarge { len, cap } => {
                    format!("response too large: {len} bytes exceeds cap {cap}")
                }
            })
        })?;

        Ok(ProviderModelCatalogResponse { status, body })
    }
}

/// Host key normalization for reqwest `resolve_to_addrs`: an IPv6-literal host comes from
/// `url.host_str()` wrapped in `[..]` brackets, so strip them (reqwest's resolver map keys
/// on the bare host). Other hosts are left as-is.
fn host_key_for_pin(host: &str) -> String {
    host.strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host)
        .to_string()
}

pub fn anthropic_version_header() -> (&'static str, &'static str) {
    ("anthropic-version", ANTHROPIC_API_VERSION)
}

#[cfg(test)]
mod tests {
    use super::*;
    use maekon_core::ports::provider_model_catalog::ProviderModelCatalogRequest;
    use std::time::Duration;

    fn req(
        endpoint: String,
        resolved_addrs: Vec<std::net::SocketAddr>,
    ) -> ProviderModelCatalogRequest {
        ProviderModelCatalogRequest {
            endpoint,
            headers: Vec::new(),
            timeout: Duration::from_secs(5),
            resolved_addrs,
        }
    }

    /// #6902: with the host left as an unresolvable fake name and mockito's real address
    /// pinned via `resolved_addrs`, the transport must connect to the pinned address without
    /// re-resolving DNS, so the request reaches it. This proves the guard-validated address is
    /// actually pinned all the way down to the transport (rebinding blocked).
    #[tokio::test]
    async fn pinned_addrs_bypass_host_resolution() {
        let mut server = mockito::Server::new_async().await;
        let m = server
            .mock("GET", "/v1/models")
            .with_status(200)
            .with_body("{\"models\":[]}")
            .create_async()
            .await;
        let port = server.socket_address().port();
        // Unresolvable host — without the pin the connection itself fails.
        let endpoint = format!("http://pinned-host.invalid:{port}/v1/models");

        let client = ReqwestProviderModelCatalogClient::new();
        let resp = client
            .fetch_models(req(endpoint, vec![server.socket_address()]))
            .await
            .expect("pin 된 주소로 요청이 도달해야 한다");

        assert_eq!(resp.status, 200, "pin 된 mockito 가 200 을 반환해야 한다");
        m.assert_async().await;
    }

    /// Control: without the pin, the same unresolvable host must fail to connect (reinforcing
    /// that the test above succeeds thanks to the pin).
    #[tokio::test]
    async fn unpinned_unresolvable_host_fails() {
        let endpoint = "http://pinned-host.invalid:9/v1/models".to_string();
        let client = ReqwestProviderModelCatalogClient::new();
        let result = client.fetch_models(req(endpoint, Vec::new())).await;
        assert!(
            matches!(result, Err(ProviderModelCatalogError::Request(_))),
            "핀 없는 해소 불가 host 는 Request 에러여야 한다: {result:?}"
        );
    }
}

#[cfg(test)]
mod managed_host_tests {
    use super::*;
    use crate::ai_llm_client::RemoteLlmProvider;
    use crate::ai_ocr_client::RemoteOcrProvider;
    use crate::analysis_client::AnalysisClient;
    use crate::candidate_decision_client::JevCandidateDecisionClient;
    use crate::gateway_candidate_decision::GatewayCandidateDecisionClient;
    use crate::http_api_session::{HttpApiSession, HttpApiSessionInit};
    use crate::local_llm_session::LocalLlmSession;
    use crate::ollama_discovery::{list_installed_models, probe_ollama, OllamaProbe};
    use crate::remote_embedding_client::RemoteEmbeddingProvider;
    use maekon_core::config::{AiProviderType, AiSessionConfig, ExternalApiEndpoint};
    use maekon_core::config_manager::ConfigManager;
    use maekon_core::error::CoreError;
    use maekon_core::models::ai_session::SessionMessage;
    use maekon_core::models::candidate_decision::{
        DecisionOption, DecisionText, DecisionUnavailable,
    };
    use maekon_core::ports::analysis_provider::AnalysisProvider;
    use maekon_core::ports::candidate_assessment::CandidateAttemptGuard;
    use maekon_core::ports::candidate_decision::CandidateDecisionBackendPort;
    use maekon_core::ports::candidate_gateway::GatewayCandidateBackendPort;
    use maekon_core::ports::conversation_session::ConversationSession;
    use maekon_core::ports::credential_source::CredentialSource;
    use maekon_core::ports::embedding_provider::EmbeddingProvider;
    use maekon_core::ports::llm_provider::{LlmProvider, ScreenContext};
    use maekon_core::ports::ocr_provider::OcrProvider;
    use maekon_http_core::circuit_breaker::CircuitBreakerRegistry;
    use std::sync::Arc;
    use std::time::Duration;

    fn endpoint(base: &str) -> ExternalApiEndpoint {
        ExternalApiEndpoint {
            endpoint: format!("{base}/v1/chat/completions"),
            api_key: "private-key".into(),
            model: None,
            timeout_secs: 5,
            provider_type: AiProviderType::OpenAi,
            surface_id: None,
            credential: None,
        }
    }

    fn message() -> SessionMessage {
        serde_json::from_str(r#"{"role":"user","content":"patient"}"#).unwrap()
    }

    fn local_session(url: &str) -> LocalLlmSession {
        LocalLlmSession::new(
            "id".into(),
            "local".into(),
            url.into(),
            None,
            Arc::default(),
        )
    }

    fn denied<T>(result: Result<T, CoreError>) {
        let Err(CoreError::PolicyDenied { message, .. }) = result else {
            panic!("request was not blocked by policy");
        };
        assert!(message.contains("managed host allowlist"));
        assert!(!message.contains("private"));
    }

    async fn check_providers(url: &str, allowed: &str) {
        let registry = CircuitBreakerRegistry::new();
        let config = endpoint(url);
        let ocr = RemoteOcrProvider::new(
            &ExternalApiEndpoint {
                provider_type: AiProviderType::Ollama,
                surface_id: Some("provider_surface.ollama.local_http".into()),
                ..config.clone()
            },
            registry.clone(),
        )
        .unwrap();
        // A denied OCR call may not send even the preliminary /api/show.
        denied(ocr.extract_elements(b"patient", "png").await);
        let screen = ScreenContext {
            visible_texts: vec!["patient".into()],
            active_app: "private".into(),
            active_window_title: "private".into(),
            layout_description: None,
        };
        let llm = RemoteLlmProvider::new(&config, registry.clone()).unwrap();
        denied(llm.interpret_intent(&screen, "private").await);
        let analysis = AnalysisClient::new(&config, registry.clone());
        denied(analysis.summarize_text("patient", "private").await);
        assert!(AnalysisClient::new_local_enrichment(&config, registry.clone()).is_none());
        let embedding = RemoteEmbeddingProvider::new(
            url.into(),
            "secret".into(),
            "test".into(),
            2,
            5,
            registry.clone(),
        );
        denied(embedding.embed("patient").await);
        let http = HttpApiSession::new(HttpApiSessionInit {
            surface_id: "provider_surface.openai.direct_api".into(),
            model: "gpt-5-mini".into(),
            endpoint: config.endpoint,
            credential: CredentialSource::ApiKey(config.api_key),
            provider_type: AiProviderType::OpenAi,
            system_prompt: None,
            config: Arc::new(AiSessionConfig::default()),
            default_tools: None,
            breaker_registry: registry,
        });
        denied(http.send_message(&message()).await);
        denied(local_session(url).send_message(&message()).await);

        // An approved provider really receives the image and prompt. A 403
        // response must still be handled by the existing auth error mapping.
        let approved = ExternalApiEndpoint {
            model: Some("claude-sonnet-5".into()),
            provider_type: AiProviderType::Anthropic,
            ..endpoint(allowed)
        };
        // Managed OAuth can route to a different host from the settings URL.
        // A blank secret store makes an early credential lookup observable.
        let override_url = || CredentialSource::ManagedOAuth {
            provider_id: "test".into(),
            api_base_url: format!("{url}/api/private"),
            oauth_port: Arc::new(crate::oauth::OAuthClient::new(
                Arc::new(
                    maekon_storage::env_secret_store::EnvSecretStore::from_snapshot(
                        Default::default(),
                    ),
                ),
                vec![],
            )),
        };
        let ocr = RemoteOcrProvider::new_with_credential(
            &approved,
            override_url(),
            CircuitBreakerRegistry::new(),
        )
        .unwrap();
        let llm = RemoteLlmProvider::new_with_credential(
            &approved,
            override_url(),
            CircuitBreakerRegistry::new(),
        )
        .unwrap();
        denied(ocr.extract_elements(b"private", "png").await);
        denied(llm.interpret_intent(&screen, "private").await);

        let ocr = RemoteOcrProvider::new(&approved, CircuitBreakerRegistry::new()).unwrap();
        let llm = RemoteLlmProvider::new(&approved, CircuitBreakerRegistry::new()).unwrap();
        assert!(matches!(
            ocr.extract_elements(b"image", "png").await,
            Err(CoreError::Auth { .. })
        ));
        assert!(matches!(
            llm.interpret_intent(&screen, "private").await,
            Err(CoreError::Auth { .. })
        ));
        let embedding = RemoteEmbeddingProvider::new(
            format!("{allowed}/v1/embeddings"),
            "secret".into(),
            "test".into(),
            2,
            5,
            CircuitBreakerRegistry::new(),
        );
        assert_eq!(embedding.embed("public").await.unwrap(), vec![0.0, 1.0]);
    }

    struct Guard;

    #[async_trait]
    impl CandidateAttemptGuard for Guard {
        async fn checkpoint(&self) -> Result<(), DecisionUnavailable> {
            panic!("managed denial must precede an attempt");
        }
    }

    async fn check_candidate_transports() {
        let text = DecisionText {
            goal: "private".into(),
            candidates: (0..2)
                .map(|i| DecisionOption {
                    id: format!("c{i}"),
                    text: "patient".into(),
                    role: Some("button".into()),
                    intent: None,
                    state: None,
                })
                .collect(),
        };
        // Empty keys preclude real outbound traffic even with the gate removed.
        let Ok(jev) = JevCandidateDecisionClient::new() else {
            panic!("Jev client creation failed")
        };
        let Err(failure) = jev.choose(&text, "").await else {
            panic!("unexpected Jev request")
        };
        assert_eq!(failure.reason, DecisionUnavailable::ConsentOrPolicyDenied);
        assert!(!failure.attempted);
        let Ok(gateway) = GatewayCandidateDecisionClient::new() else {
            panic!("gateway client creation failed")
        };
        let Err(failure) = gateway.choose(&text, "", &Guard).await else {
            panic!("unexpected gateway request")
        };
        assert_eq!(failure.reason, DecisionUnavailable::ConsentOrPolicyDenied);
        assert!(!failure.attempted);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn managed_endpoint_gates_all_transports_and_redirects() {
        // Tests using the regular providers must retain the consumer path.
        const CHILD: &str = "MAEKON_TEST_NETWORK_HOST_POLICY";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap()])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let log = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success() && log.contains("1 passed"), "{log}");
            return;
        }

        let mut receiver = mockito::Server::new_async().await;
        let no_post = receiver
            .mock("POST", mockito::Matcher::Any)
            .expect(0)
            .create_async()
            .await;
        let no_get = receiver
            .mock("GET", mockito::Matcher::Any)
            .expect(0)
            .create_async()
            .await;
        let blocked = receiver.url().replace("127.0.0.1", "localhost");
        let mut approved = mockito::Server::new_async().await;
        let catalog = approved
            .mock("GET", "/v1/models")
            .with_body("[]")
            .create_async()
            .await;
        let version = approved
            .mock("GET", "/api/version")
            .with_status(307)
            .with_header("location", &blocked)
            .create_async()
            .await;
        let chat = approved
            .mock("POST", "/api/chat")
            .with_status(307)
            .with_header("location", &blocked)
            .create_async()
            .await;

        // A client created before runtime injection must still see the policy.
        let client = ReqwestProviderModelCatalogClient::new();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("managed.json");
        std::fs::write(
            &path,
            r#"{"schema_version":3,"provider_surfaces":{"allowed_hosts":["127.0.0.1"]}}"#,
        )
        .unwrap();
        let manager =
            ConfigManager::with_paths(dir.path().join("config.json"), Some(path)).unwrap();
        let ledger = Arc::new(maekon_storage::sqlite::SqliteStorage::open_in_memory(30).unwrap());
        manager
            .install_managed_ai_egress(ledger.clone(), |url| {
                reqwest::Url::parse(url).ok()?.host_str().map(str::to_owned)
            })
            .unwrap();

        let inputs = approved
            .mock("POST", "/v1/chat/completions")
            .expect(2)
            .with_status(403)
            .create_async()
            .await;
        let vectors = approved
            .mock("POST", "/v1/embeddings")
            .with_body(r#"{"data":[{"embedding":[0.0,1.0]}]}"#)
            .create_async()
            .await;
        check_providers(&blocked, &approved.url()).await;
        inputs.assert_async().await;
        vectors.assert_async().await;
        check_candidate_transports().await;
        let timeout = Duration::from_secs(3);
        let request = |endpoint, resolved_addrs| ProviderModelCatalogRequest {
            endpoint,
            headers: Vec::new(),
            timeout,
            resolved_addrs,
        };
        let pinned = request(
            format!("{blocked}/private?key=secret"),
            vec![receiver.socket_address()],
        );
        assert!(matches!(client.fetch_models(pinned).await,
            Err(ProviderModelCatalogError::Request(message)) if message.contains("managed host allowlist")));
        assert_eq!(
            probe_ollama(&blocked, timeout).await,
            OllamaProbe::Unreachable
        );
        assert!(list_installed_models(&blocked, timeout).await.is_none());

        let permitted = request(format!("{}/v1/models", approved.url()), vec![]);
        assert_eq!(client.fetch_models(permitted).await.unwrap().status, 200);
        assert_eq!(
            probe_ollama(&approved.url(), timeout).await,
            OllamaProbe::NotOllama
        );
        assert!(matches!(
            local_session(&approved.url()).send_message(&message()).await,
            Err(CoreError::Network { message, .. }) if message.contains("307")
        ));
        for mock in [catalog, version, chat, no_get, no_post] {
            mock.assert_async().await;
        }
        let rows = ledger.recent_egress(100);
        let mut counts = std::collections::BTreeMap::new();
        for row in &rows {
            assert_eq!(row.disposition, "blocked");
            assert_eq!((row.byte_count, row.recipient_count), (0, 0));
            let serialized = serde_json::to_string(row).unwrap();
            for value in ["localhost", "private", "patient", "secret"] {
                assert!(!serialized.contains(value));
            }
            *counts.entry(row.destination.as_str()).or_insert(0) += 1;
        }
        assert_eq!(
            counts,
            [
                ("ai.ocr", 2),
                ("ai.llm", 8),
                ("ai.embedding", 1),
                ("ai.model_catalog", 3)
            ]
            .into()
        );
    }
}
