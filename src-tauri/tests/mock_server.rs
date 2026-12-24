#![cfg(test)]

use axum::{
    extract::State,
    http::{header, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{atomic::AtomicU64, Arc};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

#[derive(Debug, Default)]
pub struct MockServerState {
    pub request_count: AtomicU64,
    pub sessions: RwLock<HashMap<String, SessionInfo>>,
    pub tokens: RwLock<HashMap<String, TokenInfo>>,
    /// #9492: the most recent `POST /api/v1/auth/tokens` payload, so a test can
    /// assert which request field carried the identifier and which carried the
    /// organization id. Without it a swap on the request side is invisible —
    /// `TokenManager` seeds its session metadata from the *arguments* it was
    /// called with, not from the login response.
    pub last_login: RwLock<Option<LoginRecord>>,
}

/// Identity fields observed on the login request. Deliberately excludes the
/// password: this fixture is not a credential store and nothing should be able
/// to read one back out of it.
///
/// `dead_code`-allowed for the same reason as `TokenInfo`: this file is a
/// shared fixture `mod`-included by several integration test crate roots, and
/// only `auth_status_mapping` reads these fields.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct LoginRecord {
    pub identifier: String,
    pub organization_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionInfo {
    pub session_id: String,
    pub user_id: String,
    pub client_id: String,
    pub created_at: String,
}

// Mirrors the real token-storage wire shape; not every field is read back by
// the mock server's own handlers, but this is a shared fixture (`mod
// mock_server;`, `#[path = ...]`-included by multiple integration test crate
// roots) so keep the full shape rather than trimming per-consumer.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct TokenInfo {
    pub access_token: String,
    pub expires_at: i64,
}

#[derive(Debug, Deserialize)]
pub struct LoginRequest {
    #[serde(alias = "email")]
    pub identifier: String,
    pub password: String,
    // Mirrors the real login request wire shape (shared fixture, see
    // TokenInfo); the mock server does not branch on org scoping, but #9492
    // records it so a test can pin which field the client populated.
    #[serde(default)]
    pub organization_id: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct LoginResponse {
    pub access_token: String,
    pub refresh_token: String,
    pub token_type: String,
    pub expires_in: i64,
}

#[derive(Debug, Deserialize)]
pub struct SessionCreateRequest {
    pub user_id: String,
    pub client_id: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SessionCreateResponse {
    pub session_id: String,
    pub user_id: String,
    pub client_id: String,
    pub permissions: Vec<String>,
}

// The server requires every field here; the mock reads only the number of events.
#[allow(dead_code)]
#[derive(Debug, Deserialize)]
pub struct UploadedEvent {
    pub event_type: String,
    pub timestamp: chrono::DateTime<chrono::Utc>,
}

#[allow(dead_code)]
#[derive(Debug, Deserialize)]
pub struct BatchSyncRequest {
    pub session_id: String,
    pub client_id: String,
    pub events: Vec<UploadedEvent>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BatchSyncResponse {
    pub status: String,
    pub processed_events: usize,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub session_active: bool,
}

pub struct MockServer {
    pub addr: String,
    pub port: u16,
    pub state: Arc<MockServerState>,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl MockServer {
    pub async fn start() -> Self {
        Self::start_on_port(0).await // 0 = random port
    }

    pub async fn start_on_port(port: u16) -> Self {
        let state = Arc::new(MockServerState::default());
        let app = create_router(state.clone());

        let listener = TcpListener::bind(format!("127.0.0.1:{}", port))
            .await
            .expect("failed to bind port");

        let local_addr = listener.local_addr().unwrap();
        let actual_port = local_addr.port();

        let (shutdown_tx, shutdown_rx) = oneshot::channel();

        tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = shutdown_rx.await;
                })
                .await
                .expect("server execution failure");
        });

        tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

        Self {
            addr: format!("http://127.0.0.1:{}", actual_port),
            port: actual_port,
            state,
            shutdown_tx: Some(shutdown_tx),
        }
    }

    pub fn url(&self) -> &str {
        &self.addr
    }

    pub fn request_count(&self) -> u64 {
        self.state
            .request_count
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn session_count(&self) -> usize {
        self.state.sessions.read().len()
    }

    /// #9492: identity fields from the most recent login request, if any.
    ///
    /// `dead_code`-allowed for the same reason as `TokenInfo` — this file is a
    /// shared fixture `mod`-included by several integration test crate roots,
    /// and only `auth_status_mapping` reads this accessor.
    #[allow(dead_code)]
    pub fn last_login(&self) -> Option<LoginRecord> {
        self.state.last_login.read().clone()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

fn create_router(state: Arc<MockServerState>) -> Router {
    Router::new()
        .route("/api/v1/auth/tokens", post(handle_login)) // login
        .route("/api/v1/auth/tokens/refresh", post(handle_refresh)) // token refresh
        .route(
            "/api/v1/user-context/sessions/",
            post(handle_create_session),
        )
        .route(
            "/api/v1/user-context/sessions/{session_id}/heartbeat",
            post(handle_health),
        )
        .route("/api/v1/user-context/batches/", post(handle_batch_sync))
        .route(
            "/api/v1/user-context/suggestions/feedback",
            post(handle_feedback),
        )
        .route(
            "/api/v1/user-context/suggestions/stream",
            get(handle_sse_stream),
        )
        // U2-sse-e2e: the path production `SseStreamClient::stream_url` actually GETs.
        // Streams real `suggestion` SSE events to drive the receiver→queue→notifier chain.
        .route(
            "/api/v1/user-context/sessions/stream",
            get(handle_suggestion_sse_stream),
        )
        .with_state(state)
}

async fn handle_login(
    State(state): State<Arc<MockServerState>>,
    Json(req): Json<LoginRequest>,
) -> impl IntoResponse {
    state
        .request_count
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

    // Record before the credential check so a rejected attempt is observable too.
    *state.last_login.write() = Some(LoginRecord {
        identifier: req.identifier.clone(),
        organization_id: req.organization_id.clone(),
    });

    if req.identifier.is_empty() || req.password.is_empty() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "Invalid credentials"})),
        )
            .into_response();
    }

    let access_token = format!("mock_access_{}", uuid::Uuid::new_v4());
    let refresh_token = format!("mock_refresh_{}", uuid::Uuid::new_v4());

    state.tokens.write().insert(
        access_token.clone(),
        TokenInfo {
            access_token: access_token.clone(),
            expires_at: chrono::Utc::now().timestamp() + 3600,
        },
    );

    Json(LoginResponse {
        access_token,
        refresh_token,
        token_type: "Bearer".to_string(),
        expires_in: 3600,
    })
    .into_response()
}

async fn handle_refresh(State(state): State<Arc<MockServerState>>) -> impl IntoResponse {
    state
        .request_count
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

    let access_token = format!("mock_access_{}", uuid::Uuid::new_v4());

    Json(LoginResponse {
        access_token,
        refresh_token: format!("mock_refresh_{}", uuid::Uuid::new_v4()),
        token_type: "Bearer".to_string(),
        expires_in: 3600,
    })
}

async fn handle_create_session(
    State(state): State<Arc<MockServerState>>,
    Json(req): Json<SessionCreateRequest>,
) -> impl IntoResponse {
    state
        .request_count
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

    let session_id = format!("session_{}", uuid::Uuid::new_v4());

    let session = SessionInfo {
        session_id: session_id.clone(),
        user_id: req.user_id.clone(),
        client_id: req.client_id.clone(),
        created_at: chrono::Utc::now().to_rfc3339(),
    };

    state.sessions.write().insert(session_id.clone(), session);

    Json(SessionCreateResponse {
        session_id,
        user_id: req.user_id,
        client_id: req.client_id,
        permissions: vec!["read".to_string(), "write".to_string()],
    })
}

async fn handle_health(State(state): State<Arc<MockServerState>>) -> impl IntoResponse {
    state
        .request_count
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

    Json(HealthResponse {
        status: "ok".to_string(),
        session_active: true,
    })
}

async fn handle_batch_sync(
    State(state): State<Arc<MockServerState>>,
    Json(req): Json<BatchSyncRequest>,
) -> impl IntoResponse {
    state
        .request_count
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

    Json(BatchSyncResponse {
        status: "success".to_string(),
        processed_events: req.events.len(),
    })
}

async fn handle_feedback(State(state): State<Arc<MockServerState>>) -> impl IntoResponse {
    state
        .request_count
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

    Json(serde_json::json!({"status": "ok"}))
}

async fn handle_sse_stream(State(state): State<Arc<MockServerState>>) -> impl IntoResponse {
    state
        .request_count
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

    let body = "event: ping\ndata: {\"type\":\"ping\"}\n\n";

    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/event-stream")],
        body,
    )
}

/// U2-sse-e2e: SSE stream handler that emits a real `suggestion` event.
///
/// Emits exactly the text format that production `SseStreamClient::connect` parses
/// via `Eventsource`. Event order:
///   1. `connection` — parsed as `SseEvent::Connected` (`session_id` required)
///   2. `suggestion` — parsed as `SseEvent::Suggestion(Suggestion)` (the JSON body
///      follows the `maekon_core::models::suggestion::Suggestion` serde contract:
///      enums are SCREAMING_SNAKE_CASE)
///   3. `close`      — `SseEvent::Close` → terminates the receiver's run() loop
///
/// Because the stream ends with a `close` event, the receiver does not fall into a
/// reconnect loop and returns from run() naturally. Although it is a single static
/// body, it passes through the real HTTP/SSE transport path, so this is a live e2e
/// rather than an in-memory test.
async fn handle_suggestion_sse_stream(
    State(state): State<Arc<MockServerState>>,
) -> impl IntoResponse {
    state
        .request_count
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

    // Build a JSON body via serialization that exactly matches the Suggestion serde
    // contract. (Composed with serde_json::json! rather than hand-writing field
    // names / enum spellings.)
    let suggestion_json = serde_json::json!({
        "suggestion_id": "u2-sse-e2e-1",
        "suggestion_type": "WORK_GUIDANCE",
        "content": "Suggestion delivered over the live SSE path",
        "priority": "HIGH",
        "confidence_score": 0.91,
        "relevance_score": 0.88,
        "is_actionable": true,
        "created_at": "2026-06-03T10:00:00Z",
        "source": "LLM_SERVER"
    })
    .to_string();

    // SSE frame: each event is separated by `event:`/`data:` lines + a blank line.
    let body = format!(
        "event: connection\ndata: {{\"session_id\":\"u2-sse-session\"}}\n\n\
         event: suggestion\ndata: {suggestion_json}\n\n\
         event: close\ndata: \n\n"
    );

    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/event-stream")],
        body,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_mock_server_starts() {
        let server = MockServer::start().await;
        assert!(!server.url().is_empty());
        assert!(server.port > 0);
    }

    #[tokio::test]
    async fn test_login_endpoint() {
        let server = MockServer::start().await;

        let client = reqwest::Client::new();
        let resp = client
            .post(format!("{}/api/v1/auth/tokens", server.url()))
            .json(&serde_json::json!({
                "email": "test@example.com",
                "password": "test-password-placeholder"
            }))
            .send()
            .await
            .unwrap();

        assert_eq!(resp.status(), 200);

        let body: LoginResponse = resp.json().await.unwrap();
        assert!(body.access_token.starts_with("mock_access_"));
        assert_eq!(body.token_type, "Bearer");
    }

    #[tokio::test]
    async fn test_session_creation() {
        let server = MockServer::start().await;

        let client = reqwest::Client::new();
        let resp = client
            .post(format!("{}/api/v1/user-context/sessions/", server.url()))
            .json(&serde_json::json!({
                "user_id": "user_1",
                "client_id": "test_client_123"
            }))
            .send()
            .await
            .unwrap();

        assert_eq!(resp.status(), 200);

        let body: SessionCreateResponse = resp.json().await.unwrap();
        assert!(body.session_id.starts_with("session_"));
        assert_eq!(body.client_id, "test_client_123");
        assert_eq!(server.session_count(), 1);
    }

    #[tokio::test]
    async fn test_batch_sync() {
        let server = MockServer::start().await;

        let client = reqwest::Client::new();
        let resp = client
            .post(format!("{}/api/v1/user-context/batches/", server.url()))
            .json(&serde_json::json!({
                "session_id": "session_1",
                "client_id": "test_client_123",
                "events": [
                    {"event_type": "Window", "timestamp": "2026-06-03T10:00:00Z"},
                    {"event_type": "Window", "timestamp": "2026-06-03T10:00:01Z"}
                ]
            }))
            .send()
            .await
            .unwrap();

        assert_eq!(resp.status(), 200);

        let body: BatchSyncResponse = resp.json().await.unwrap();
        assert_eq!(body.processed_events, 2);
    }

    #[tokio::test]
    async fn test_health_check() {
        let server = MockServer::start().await;

        let client = reqwest::Client::new();
        let resp = client
            .post(format!(
                "{}/api/v1/user-context/sessions/test_session_1/heartbeat",
                server.url()
            ))
            .send()
            .await
            .unwrap();

        assert_eq!(resp.status(), 200);

        let body: HealthResponse = resp.json().await.unwrap();
        assert_eq!(body.status, "ok");
        assert!(body.session_active);
    }

    #[tokio::test]
    async fn test_request_counting() {
        let server = MockServer::start().await;
        assert_eq!(server.request_count(), 0);

        let client = reqwest::Client::new();

        let _ = client
            .post(format!(
                "{}/api/v1/user-context/sessions/s1/heartbeat",
                server.url()
            ))
            .send()
            .await;
        let _ = client
            .post(format!(
                "{}/api/v1/user-context/sessions/s2/heartbeat",
                server.url()
            ))
            .send()
            .await;
        let _ = client
            .post(format!(
                "{}/api/v1/user-context/sessions/s3/heartbeat",
                server.url()
            ))
            .send()
            .await;

        assert_eq!(server.request_count(), 3);
    }
}
