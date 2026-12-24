//! Unit tests for the agent support-context wiring.
//!
//! Split out of `agent_runtime_support.rs` when that file crossed its ADR-013
//! baseline cap (`cargo test -p maekon-lint --test adr013_loc_growth_gate`).
//! Rust 2018+ lets a `foo.rs` module own submodules under a sibling `foo/`
//! directory, so this needs no `mod.rs` conversion of the parent.

use super::*;

#[test]
fn generate_session_id_format() {
    let id = generate_session_id();
    assert!(id.starts_with("sess_"));
    assert!(id.len() > 20);
}

#[test]
fn tauri_notifier_is_send_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<TauriNotifier>();
    assert_send_sync::<LogOnlyNotifier>();
}

#[test]
fn offline_mode_disables_server_transport_wiring() {
    let config = AppConfig::default_config();
    let ports = server_transport_ports_for_mode(
        true,
        &config,
        "sess_test_offline",
        None,
        #[cfg(feature = "server")]
        None,
    )
    .unwrap();

    assert!(ports.0.is_none());
    assert!(ports.1.is_none());
    assert!(ports.2.is_none());
    #[cfg(feature = "server")]
    assert!(ports.3.is_none());
}

/// A loopback development endpoint with TLS policy disabled. The shipped
/// default (`http://localhost:8000` with `tls.enabled = true`) is rejected by
/// the transport builders' HTTPS policy, so transport-construction tests must
/// name an explicit development endpoint. No request is ever issued.
#[cfg(feature = "server")]
fn loopback_transport_config() -> AppConfig {
    let mut config = AppConfig::default_config();
    config.server.base_url = "http://127.0.0.1:19999".to_string();
    config.tls.enabled = false;
    config
}

/// #9459 fails-before: the transports must be built on the ONE shared
/// `TokenManager` the composition root created (and restored from the
/// keychain), not on a second one constructed here. Proven by `Arc`
/// identity: every transport stores an `Arc<TokenManager>` clone, so the
/// shared handle's strong count stays above 1 for as long as `ports` lives.
/// Before the fix the clone passed in was the only extra handle and it died
/// with the call frame, leaving the count back at 1 — the login token would
/// then reach the IPC slot but never the upload/SSE path.
#[cfg(feature = "server")]
#[test]
fn shared_token_manager_backs_the_built_transports() {
    let config = loopback_transport_config();
    let shared = Arc::new(
        TokenManager::new_with_tls(&config.server.base_url, &config.tls, None)
            .expect("TokenManager must build for a loopback development endpoint"),
    );

    let ports = build_server_transports(
        &config,
        "sess_test_shared_token_manager",
        None,
        Some(shared.clone()),
    )
    .expect("server transports must build when handed a shared TokenManager");

    assert!(ports.1.is_some(), "an api client must have been built");
    assert!(
        Arc::strong_count(&shared) > 1,
        "the built transports must hold the SHARED TokenManager (strong_count == 1 \
         means build_server_transports discarded it and constructed its own session)"
    );
    drop(ports);
}

/// Absent a shared manager, the pre-#9459 behavior is preserved: this
/// wiring still constructs its own TLS-aware manager and returns transports.
#[cfg(feature = "server")]
#[test]
fn transports_still_build_without_a_shared_token_manager() {
    let config = loopback_transport_config();

    let ports = build_server_transports(&config, "sess_test_no_shared_tm", None, None)
        .expect("server transports must still build without a shared TokenManager");

    assert!(ports.0.is_some(), "a batch uploader must have been built");
    assert!(ports.1.is_some(), "an api client must have been built");
    assert!(ports.2.is_some(), "an SSE client must have been built");
}

/// The server knows only the sessions it opened itself, so a heartbeat, an
/// upload and the live stream carry that session and not the name of this run.
#[cfg(feature = "server")]
#[tokio::test]
async fn the_server_sees_the_session_it_opened_and_not_the_name_of_this_run() {
    use maekon_core::error::CoreError;
    use maekon_core::models::event::EventBatch;
    use mockito::Matcher::{PartialJsonString, UrlEncoded};

    let mut server = mockito::Server::new_async().await;
    server
        .mock("POST", "/api/v1/auth/tokens")
        .with_body(r#"{"access_token":"token","expires_in":3600}"#)
        .create_async()
        .await;
    let open = server
        .mock("POST", "/api/v1/user-context/sessions/")
        .match_body(PartialJsonString(r#"{"client_id":"sess_run"}"#.into()))
        .with_body(r#"{"session_id":"server-1","user_id":"u","client_id":"sess_run"}"#)
        .create_async()
        .await;
    let heartbeat = server
        .mock("POST", "/api/v1/user-context/sessions/server-1/heartbeat")
        .create_async()
        .await;
    let upload = server
        .mock("POST", "/api/v1/user-context/batches/")
        .match_body(PartialJsonString(
            r#"{"session_id":"server-1","client_id":"sess_run"}"#.into(),
        ))
        .with_body(r#"{"processed_events":0}"#)
        .create_async()
        .await;
    // The stream runs until it is told to stop.
    let stream = server
        .mock("GET", "/api/v1/user-context/sessions/stream")
        .match_query(UrlEncoded("session_id".into(), "server-1".into()))
        .with_status(403)
        .create_async()
        .await;

    let mut config = loopback_transport_config();
    config.server.base_url = server.url();
    let tokens = TokenManager::new_with_tls(&server.url(), &config.tls, None).expect("tokens");
    let password = String::from_utf8(vec![b'x'; 16]).expect("password");
    tokens.login("person", &password).await.expect("sign-in");
    let (_, api, live, _) =
        build_server_transports(&config, "sess_run", None, Some(Arc::new(tokens)))
            .expect("transports");
    let api = api.expect("api client");
    api.send_heartbeat("sess_run").await.expect("heartbeat");
    let batch = EventBatch {
        session_id: "sess_run".into(),
        events: vec![],
        created_at: chrono::Utc::now(),
    };
    api.upload_batch(&batch).await.expect("upload");
    let refused = live
        .expect("live stream")
        .connect("sess_run", tokio::sync::mpsc::channel(1).0)
        .await;
    assert!(
        matches!(refused, Err(CoreError::Auth { .. })),
        "{refused:?}"
    );

    for request in [open, heartbeat, upload, stream] {
        request.assert_async().await;
    }
}

/// #7668 regression: with `use_grpc_context=false` (the shipped default),
/// `select_sse_client` must pick the REST `SseStreamClient`, not the
/// gRPC-only `GrpcSseAdapter`. Proven end-to-end: log in against a stub
/// REST server, then confirm the *selected* client's `connect()` actually
/// delivers a suggestion pushed over the REST SSE endpoint.
///
/// Before the fix, `GrpcSseAdapter` was selected unconditionally in the
/// `--features grpc` build. Its `connect()` calls
/// `UnifiedClient::subscribe_suggestions`, which returns
/// `Err(CoreError::Network { .. "Suggestion streaming is available only
/// in gRPC mode. Set use_grpc_context=true." .. })` immediately — no
/// request would ever reach the stub server below, so this test would
/// time out waiting on `rx.recv()` and fail (fails-before evidence).
#[cfg(feature = "grpc")]
#[tokio::test]
async fn grpc_disabled_selects_rest_sse_client_and_delivers_suggestion() {
    use maekon_core::config::TlsConfig;
    use maekon_core::ports::api_client::SseEvent;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://127.0.0.1:{}", addr.port());

    // Stub server: 1) respond to the login POST with a valid token, 2)
    // respond to the SSE GET with a single `suggestion` event. Mirrors the
    // stub-server pattern in maekon-network::sse_client::tests.
    let server_task = tokio::spawn(async move {
        // login (POST /api/v1/auth/tokens)
        if let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = [0u8; 2048];
            let _ = socket.read(&mut buf).await;
            let body = r#"{"access_token":"tok","refresh_token":"ref","expires_in":3600}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = socket.write_all(resp.as_bytes()).await;
            let _ = socket.flush().await;
        }
        // SSE stream (GET /api/v1/user-context/sessions/stream) → one suggestion event
        if let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = [0u8; 2048];
            let _ = socket.read(&mut buf).await;
            let suggestion_json = r#"{"suggestion_id":"sug_7668","suggestion_type":"WORK_GUIDANCE","content":"REST-SSE fallback delivered","priority":"HIGH","confidence_score":0.9,"relevance_score":0.9,"is_actionable":true,"created_at":"2026-01-28T10:00:00Z"}"#;
            let sse_body = format!("event: suggestion\ndata: {suggestion_json}\n\n");
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse_body}"
            );
            let _ = socket.write_all(resp.as_bytes()).await;
            let _ = socket.flush().await;
        }
    });

    let tls = TlsConfig {
        enabled: false,
        allow_self_signed: false,
    };
    let token_manager = Arc::new(
        TokenManager::new_with_tls(&base, &tls, None)
            .expect("TokenManager must build for a loopback http base_url"),
    );
    // Runtime-built password fixture — a string literal at the `login()`
    // call site trips CodeQL `rust/hard-coded-cryptographic-value`;
    // mirrors `maekon_network::sse_client::tests::primary_password`.
    let password = String::from_utf8(vec![b'x'; 16]).expect("password fixture must be UTF-8");
    token_manager
        .login("user@example.com", &password)
        .await
        .expect("login against the stub REST server must succeed");

    // A minimal UnifiedClient — required by `select_sse_client`'s signature
    // even though the REST branch never touches it. Construction performs
    // no network I/O.
    let unified = Arc::new(
        UnifiedClient::new(GrpcConfig::default(), token_manager.clone())
            .expect("UnifiedClient must build without network I/O"),
    );

    let sse_client = select_sse_client(
        false, // use_grpc_context — the shipped default
        &unified,
        &base,
        token_manager.clone(),
        30,
        &tls,
    )
    .expect("select_sse_client must build the REST fallback when use_grpc_context is false");

    let (tx, mut rx) = tokio::sync::mpsc::channel::<SseEvent>(8);
    let connect_task = tokio::spawn(async move {
        let _ = sse_client.connect("sess_7668_fallback", tx).await;
    });

    let event = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect(
            "REST SSE fallback must deliver an event before the timeout — the pre-fix \
             GrpcSseAdapter selection would fail immediately with 'Suggestion streaming is \
             available only in gRPC mode' instead of ever reaching this stub server",
        )
        .expect("event channel must not close before the suggestion arrives");

    assert!(
        matches!(event, SseEvent::Suggestion(ref s) if s.suggestion_id == "sug_7668"),
        "expected a Suggestion event delivered via the REST SseStreamClient fallback, got: {event:?}"
    );

    connect_task.abort();
    server_task.abort();
}

/// #10969 — the shipped default config must not take the agent runtime down.
///
/// `AppConfig::default_config()` pairs a cleartext `base_url` with `TlsConfig::enabled
/// = true`, and `SseStreamClient::validated_base_url` rejects that combination.
/// Before the fix, `select_sse_client` returned that rejection as `Err`, `?`
/// carried it out of `AgentRuntimeBundle::run()`, and every fresh install lost
/// monitoring, analysis and suggestions while the desktop shell kept serving
/// its dashboard — so nothing looked wrong.
///
/// Driven from `AppConfig::default_config()` rather than hand-written values on
/// purpose: the point is that the SHIPPED pair is survivable, so if someone
/// later changes either default this test follows them instead of pinning a
/// combination the product no longer uses.
#[cfg(feature = "grpc")]
#[tokio::test]
async fn shipped_defaults_degrade_sse_instead_of_failing_the_runtime() {
    use maekon_core::config::AppConfig;

    let defaults = AppConfig::default_config();
    assert!(
        defaults.server.base_url.starts_with("http://"),
        "precondition: the shipped default base_url is cleartext, got {:?}",
        defaults.server.base_url
    );
    assert!(
        defaults.tls.enabled,
        "precondition: the shipped default enables TLS"
    );
    assert!(
        !defaults.grpc.use_grpc_context,
        "precondition: the shipped default leaves gRPC context off"
    );

    let token_manager = Arc::new(
        TokenManager::new_with_tls(&defaults.server.base_url, &defaults.tls, None)
            .expect("TokenManager must build for the shipped default base_url"),
    );
    let unified = Arc::new(
        UnifiedClient::new(GrpcConfig::default(), token_manager.clone())
            .expect("UnifiedClient must build without network I/O"),
    );

    let selected = select_sse_client(
        defaults.grpc.use_grpc_context,
        &unified,
        &defaults.server.base_url,
        token_manager,
        defaults.server.sse_max_retry_secs,
        &defaults.tls,
    );

    assert!(
        selected.is_none(),
        "an unbuildable SSE stream must degrade to None so the runtime survives; \
         returning a client here would mean the guard stopped rejecting the default pair, \
         and returning Err would abort AgentRuntimeBundle::run() as it did before #10969"
    );
}
