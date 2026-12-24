use super::*;
use maekon_core::error_codes::{NotFoundCode, ServiceCode};
use std::future::pending;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

/// Stands for the server: hands out `session-1`, `session-2`, … and answers 404
/// for the sessions listed in `ended`.
#[derive(Default)]
struct Server {
    opened: AtomicUsize,
    down: AtomicBool,
    ended: parking_lot::Mutex<Vec<String>>,
    calls: parking_lot::Mutex<Vec<String>>,
}

impl Server {
    fn answer(&self, call: &str, session: &str) -> Result<(), CoreError> {
        self.calls.lock().push(format!("{call} {session}"));
        if self.ended.lock().iter().any(|ended| ended == session) {
            return Err(CoreError::NotFound {
                code: NotFoundCode::ResourceMissing,
                resource_type: "session".to_string(),
                id: session.to_string(),
            });
        }
        Ok(())
    }

    fn calls(&self) -> Vec<String> {
        std::mem::take(&mut *self.calls.lock())
    }

    async fn sees(&self, call: &str) {
        let seen = async {
            while !self.calls.lock().iter().any(|seen| seen == call) {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(5), seen)
            .await
            .unwrap_or_else(|_| panic!("no `{call}` in {:?}", self.calls()));
    }
}

#[async_trait]
impl ApiClient for Server {
    async fn create_session(&self, client_id: &str) -> Result<SessionCreateResponse, CoreError> {
        self.calls.lock().push(format!("open {client_id}"));
        // Let a second caller in, as a real request would.
        tokio::task::yield_now().await;
        if self.down.load(Ordering::SeqCst) {
            return Err(CoreError::ServiceUnavailable {
                code: ServiceCode::Unavailable,
                message: "down".to_string(),
            });
        }
        let number = self.opened.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(SessionCreateResponse {
            session_id: format!("session-{number}"),
            user_id: "user-1".to_string(),
            client_id: client_id.to_string(),
            capabilities: vec![],
        })
    }

    async fn end_session(&self, session_id: &str) -> Result<(), CoreError> {
        self.answer("end", session_id)
    }

    async fn upload_batch(&self, batch: &EventBatch) -> Result<(), CoreError> {
        self.answer("upload", &batch.session_id)
    }

    async fn send_feedback(&self, feedback: &SuggestionFeedback) -> Result<(), CoreError> {
        self.answer("feedback", &feedback.suggestion_id)
    }

    async fn send_heartbeat(&self, session_id: &str) -> Result<(), CoreError> {
        self.answer("heartbeat", session_id)
    }
}

#[async_trait]
impl SseClient for Server {
    async fn connect(
        &self,
        session_id: &str,
        _tx: mpsc::Sender<SseEvent>,
    ) -> Result<(), CoreError> {
        self.answer("stream", session_id)?;
        pending().await
    }
}

fn batch() -> EventBatch {
    EventBatch {
        session_id: "run-1".to_string(),
        events: vec![],
        created_at: chrono::Utc::now(),
    }
}

/// `mockito` answers the sign-in; everything else goes to [`Server`].
async fn sign_in(server: &mut mockito::ServerGuard) -> Arc<TokenManager> {
    server
        .mock("POST", "/api/v1/auth/tokens")
        .with_body(r#"{"access_token":"token","expires_in":3600}"#)
        .create_async()
        .await;
    #[allow(deprecated)]
    let tokens = Arc::new(TokenManager::new(&server.url()));
    sign_in_again(&tokens).await;
    tokens
}

async fn sign_in_again(tokens: &TokenManager) {
    let password = uuid::Uuid::new_v4().to_string();
    tokens
        .login_with_org("person", &password, "org")
        .await
        .expect("sign-in");
}

struct App {
    server: Arc<Server>,
    session: Arc<ServerSession>,
    tokens: Arc<TokenManager>,
    _auth: mockito::ServerGuard,
}

impl App {
    async fn start() -> Self {
        let mut auth = mockito::Server::new_async().await;
        let tokens = sign_in(&mut auth).await;
        let server = Arc::new(Server::default());
        let session = Arc::new(ServerSession::new(server.clone(), tokens.clone(), "run-1"));
        Self {
            server,
            session,
            tokens,
            _auth: auth,
        }
    }

    fn listen(&self) -> tokio::task::JoinHandle<Result<(), CoreError>> {
        let stream = SessionStream::new(self.server.clone(), self.session.clone());
        tokio::spawn(async move { stream.connect("run-1", mpsc::channel(1).0).await })
    }
}

async fn ends(stream: tokio::task::JoinHandle<Result<(), CoreError>>) -> Result<(), CoreError> {
    tokio::time::timeout(Duration::from_secs(5), stream)
        .await
        .expect("the stream must end")
        .expect("the stream must not panic")
}

#[tokio::test]
async fn an_upload_and_a_heartbeat_share_one_server_session() {
    let app = App::start().await;
    let batch = batch();
    let (upload, heartbeat) = tokio::join!(
        app.session.upload_batch(&batch),
        app.session.send_heartbeat("run-1"),
    );
    upload.expect("upload");
    heartbeat.expect("heartbeat");

    let mut calls = app.server.calls();
    calls.sort();
    assert_eq!(
        calls,
        ["heartbeat session-1", "open run-1", "upload session-1"]
    );
}

#[tokio::test]
async fn a_heartbeat_replaces_a_session_the_server_ended() {
    let app = App::start().await;
    app.session.send_heartbeat("run-1").await.expect("first");
    app.server.ended.lock().push("session-1".to_string());
    app.server.calls();

    app.session.send_heartbeat("run-1").await.expect("replaced");
    app.session.send_heartbeat("run-1").await.expect("next");
    assert_eq!(
        app.server.calls(),
        ["heartbeat session-1", "open run-1", "heartbeat session-2"]
    );
}

#[tokio::test]
async fn nothing_is_uploaded_without_a_session_and_the_next_upload_tries_again() {
    let app = App::start().await;
    app.server.down.store(true, Ordering::SeqCst);
    let error = app.session.upload_batch(&batch()).await.unwrap_err();
    assert!(matches!(error, CoreError::ServiceUnavailable { .. }));
    assert_eq!(app.server.calls(), ["open run-1"]);

    app.server.down.store(false, Ordering::SeqCst);
    app.session.upload_batch(&batch()).await.expect("upload");
    assert_eq!(app.server.calls(), ["open run-1", "upload session-1"]);
}

#[tokio::test]
async fn the_next_person_gets_a_session_of_their_own() {
    let app = App::start().await;
    app.session.upload_batch(&batch()).await.expect("upload");
    sign_in_again(&app.tokens).await;
    app.server.calls();

    app.session.upload_batch(&batch()).await.expect("upload");
    assert_eq!(app.server.calls(), ["open run-1", "upload session-2"]);
}

#[tokio::test]
async fn the_stream_opens_no_session_and_waits_for_one() {
    let app = App::start().await;
    let stream = app.listen();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(app.server.calls(), Vec::<String>::new());
    assert!(!stream.is_finished());

    app.session
        .send_heartbeat("run-1")
        .await
        .expect("heartbeat");
    app.server.sees("stream session-1").await;
    stream.abort();
}

#[tokio::test]
async fn the_stream_ends_with_its_session() {
    let app = App::start().await;
    app.session
        .send_heartbeat("run-1")
        .await
        .expect("heartbeat");
    let stream = app.listen();
    app.server.sees("stream session-1").await;

    app.server.ended.lock().push("session-1".to_string());
    app.session.send_heartbeat("run-1").await.expect("replaced");
    ends(stream).await.expect("ended quietly");

    let stream = app.listen();
    app.server.sees("stream session-2").await;
    stream.abort();
}

#[tokio::test]
async fn the_stream_ends_when_someone_else_signs_in() {
    let app = App::start().await;
    app.session
        .send_heartbeat("run-1")
        .await
        .expect("heartbeat");
    let stream = app.listen();
    app.server.sees("stream session-1").await;

    sign_in_again(&app.tokens).await;
    ends(stream).await.expect("ended quietly");
}

#[tokio::test]
async fn a_stream_the_server_refuses_drops_the_session() {
    let app = App::start().await;
    app.session
        .send_heartbeat("run-1")
        .await
        .expect("heartbeat");
    app.server.ended.lock().push("session-1".to_string());
    app.server.calls();

    let error = ends(app.listen()).await.unwrap_err();
    assert!(matches!(error, CoreError::NotFound { .. }));
    app.session
        .send_heartbeat("run-1")
        .await
        .expect("heartbeat");
    assert_eq!(
        app.server.calls(),
        ["stream session-1", "open run-1", "heartbeat session-2"]
    );
}

#[tokio::test]
async fn feedback_and_explicit_sessions_pass_through() {
    let app = App::start().await;
    let feedback = SuggestionFeedback {
        suggestion_id: "suggestion-1".to_string(),
        feedback_type: maekon_core::models::suggestion::FeedbackType::Accepted,
        timestamp: chrono::Utc::now(),
        comment: None,
        regime_id: None,
    };
    app.session
        .send_feedback(&feedback)
        .await
        .expect("feedback");
    let opened = app.session.create_session("other").await.expect("open");
    app.session
        .end_session(&opened.session_id)
        .await
        .expect("end");
    assert_eq!(
        app.server.calls(),
        ["feedback suggestion-1", "open other", "end session-1"]
    );
}
