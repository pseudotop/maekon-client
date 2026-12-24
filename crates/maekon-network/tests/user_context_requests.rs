//! What the app sends to the server's `/api/v1/user-context` routes.
//!
//! `fixtures/user_context_requests.json` is shared with the server: its test
//! `test_maekon_client_requests.py` sends the same requests to the real routes.

#![allow(deprecated)] // the constructors without TLS are for loopback tests
#![allow(clippy::significant_drop_tightening)] // the mock server has to outlive the test

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use maekon_core::error::CoreError;
use maekon_core::models::event::{
    ClipboardContentType, ClipboardEvent, ContextEvent, Event, EventBatch, FileAccessEvent,
    FileEventType, InputActivityEvent, KeyboardActivity, MouseActivity, ProcessDetail,
    ProcessSnapshotEvent, SystemEvent, SystemEventType, UserEvent, UserEventType, WindowInfo,
    WindowLayoutEvent, WindowLayoutEventType,
};
use maekon_core::models::suggestion::{FeedbackType, SuggestionFeedback};
use maekon_core::ports::api_client::{ApiClient, SseClient};
use maekon_network::auth::TokenManager;
use maekon_network::http_client::HttpApiClient;
use maekon_network::sse_client::SseStreamClient;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Clone, Deserialize)]
struct Request {
    method: String,
    path: String,
    body: Option<Value>,
    #[serde(default)]
    answer: Value,
}

struct App {
    server: mockito::ServerGuard,
    requests: BTreeMap<String, Request>,
    tokens: Arc<TokenManager>,
}

impl App {
    async fn signed_in() -> Self {
        let mut server = mockito::Server::new_async().await;
        let tokens = Arc::new(TokenManager::new(&server.url()));
        sign_in(&mut server, &tokens, &jwt(&json!({ "sub": "user-1" }))).await;
        let requests = serde_json::from_str(include_str!("fixtures/user_context_requests.json"))
            .expect("fixture");
        Self {
            server,
            requests,
            tokens,
        }
    }

    /// Answers only the request the fixture describes, and only once.
    async fn expects(&mut self, name: &str) -> mockito::Mock {
        let request = self.requests[name].clone();
        let mock = self
            .server
            .mock(&request.method, request.path.as_str())
            .match_body(match request.body {
                Some(body) => mockito::Matcher::Json(body),
                None => mockito::Matcher::Exact(String::new()),
            })
            .expect(1);
        match name {
            // The app reads the stream until it is told to stop.
            "open_stream" => mock.with_status(403),
            _ => mock.with_body(request.answer.to_string()),
        }
        .create_async()
        .await
    }

    fn client(&self) -> HttpApiClient {
        HttpApiClient::new(
            &self.server.url(),
            self.tokens.clone(),
            Duration::from_secs(5),
        )
        .expect("client")
        .with_client_id("run-1")
        .with_max_retries(0)
    }
}

fn jwt(claims: &Value) -> String {
    let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string());
    format!("e30.{claims}.x")
}

async fn sign_in(server: &mut mockito::ServerGuard, tokens: &TokenManager, access_token: &str) {
    let login = server
        .mock("POST", "/api/v1/auth/tokens")
        .with_body(json!({ "access_token": access_token, "expires_in": 3600 }).to_string())
        .create_async()
        .await;
    let password = uuid::Uuid::new_v4().to_string();
    tokens
        .login_with_org("person", &password, "org")
        .await
        .expect("sign-in");
    login.remove_async().await;
}

fn at() -> chrono::DateTime<chrono::Utc> {
    "2026-12-23T06:00:00Z".parse().expect("time")
}

fn id(number: u8) -> uuid::Uuid {
    format!("00000000-0000-4000-8000-0000000000{number:02}")
        .parse()
        .expect("id")
}

/// One event of every kind. The server refuses the whole batch when one of them
/// has no kind or no time.
fn every_event() -> Vec<Event> {
    let events = vec![
        Event::User(UserEvent {
            event_id: id(1),
            event_type: UserEventType::AppSwitch,
            timestamp: at(),
            app_name: "Editor".into(),
            window_title: "notes.md".into(),
        }),
        Event::System(SystemEvent {
            event_id: id(2),
            event_type: SystemEventType::Alert,
            timestamp: at(),
            data: json!({ "cpu_percent": 91 }),
        }),
        Event::Context(ContextEvent {
            app_name: "Editor".into(),
            window_title: "notes.md".into(),
            prev_app_name: Some("Browser".into()),
            timestamp: at(),
            input_activity_level: 0.5,
        }),
        Event::Input(InputActivityEvent {
            timestamp: at(),
            period_secs: 30,
            mouse: MouseActivity {
                click_count: 3,
                move_distance: 120.5,
                scroll_count: 1,
                last_position: Some((10.0, 20.0)),
                double_click_count: 0,
                right_click_count: 0,
            },
            keyboard: KeyboardActivity {
                keystrokes_per_min: 60,
                total_keystrokes: 30,
                typing_bursts: 2,
                shortcut_count: 1,
                correction_count: 0,
            },
            app_name: "Editor".into(),
            keystroke_profile: None,
        }),
        Event::Process(ProcessSnapshotEvent {
            timestamp: at(),
            processes: vec![ProcessDetail {
                name: "editor".into(),
                pid: 42,
                cpu_percent: 1.5,
                memory_mb: 120.0,
                window_count: 1,
                is_foreground: true,
                running_secs: 60,
                executable_path: None,
            }],
            total_process_count: 1,
        }),
        Event::Window(WindowLayoutEvent {
            timestamp: at(),
            event_type: WindowLayoutEventType::Focus,
            window: WindowInfo {
                app_name: "Editor".into(),
                window_title: "notes.md".into(),
                position: (0, 0),
                size: (800, 600),
                screen_ratio: 0.25,
                is_fullscreen: false,
                z_order: 0,
            },
            screen_resolution: (1920, 1080),
            monitor_index: 0,
        }),
        Event::Clipboard(ClipboardEvent {
            timestamp: at(),
            content_type: ClipboardContentType::Text,
            char_count: 12,
            preview: None,
        }),
        Event::FileAccess(FileAccessEvent {
            timestamp: at(),
            relative_path: "docs/notes.md".into(),
            event_type: FileEventType::Modified,
            extension: Some("md".into()),
        }),
    ];
    for event in &events {
        // No `_` arm: a new kind has to be added above and to the fixture.
        match event {
            Event::User(_)
            | Event::System(_)
            | Event::Context(_)
            | Event::Input(_)
            | Event::Process(_)
            | Event::Window(_)
            | Event::Clipboard(_)
            | Event::FileAccess(_) => {}
        }
    }
    events
}

fn batch(events: Vec<Event>) -> EventBatch {
    EventBatch {
        session_id: "session-1".into(),
        events,
        created_at: at(),
    }
}

#[tokio::test]
async fn the_access_token_says_who_is_signed_in() {
    let mut server = mockito::Server::new_async().await;
    let tokens = TokenManager::new(&server.url());
    assert_eq!(tokens.user_id().await, None, "nobody is signed in");
    for (access_token, person) in [
        (jwt(&json!({ "sub": "user-1" })), Some("user-1")),
        (jwt(&json!({ "organization_id": "org-1" })), None),
        ("not-a-jwt".to_string(), None),
    ] {
        sign_in(&mut server, &tokens, &access_token).await;
        assert_eq!(tokens.user_id().await.as_deref(), person);
    }
}

#[tokio::test]
async fn sessions_are_opened_kept_and_ended_as_the_server_expects() {
    let mut app = App::signed_in().await;
    let client = app.client();

    let open = app.expects("create_session").await;
    let session = client.create_session("run-1").await.expect("open");
    assert_eq!(session.session_id, "session-1");
    open.assert_async().await;

    let heartbeat = app.expects("send_heartbeat").await;
    client.send_heartbeat("session-1").await.expect("heartbeat");
    heartbeat.assert_async().await;

    let end = app.expects("end_session").await;
    client.end_session("session-1").await.expect("end");
    end.assert_async().await;
}

#[tokio::test]
async fn every_kind_of_event_is_uploaded_as_the_server_expects() {
    let mut app = App::signed_in().await;
    let upload = app.expects("upload_batch").await;
    let client = app.client();
    client
        .upload_batch(&batch(every_event()))
        .await
        .expect("upload");
    upload.assert_async().await;

    let next = app.requests.get_mut("upload_batch").expect("request");
    next.body.as_mut().expect("body")["sync_sequence"] = next.answer["sync_sequence"].clone();
    let upload = app.expects("upload_batch").await;
    client
        .upload_batch(&batch(every_event()))
        .await
        .expect("next upload");
    upload.assert_async().await;
}

#[tokio::test]
async fn feedback_is_sent_as_the_server_expects() {
    let mut app = App::signed_in().await;
    let feedback = app.expects("send_feedback").await;
    app.client()
        .send_feedback(&SuggestionFeedback {
            suggestion_id: "suggestion-1".into(),
            feedback_type: FeedbackType::Accepted,
            timestamp: at(),
            comment: Some("useful".into()),
            regime_id: Some("stays in the app".into()),
        })
        .await
        .expect("feedback");
    feedback.assert_async().await;
}

#[tokio::test]
async fn the_live_stream_is_opened_as_the_server_expects() {
    let mut app = App::signed_in().await;
    let stream = app.expects("open_stream").await;
    let error = SseStreamClient::new(&app.server.url(), app.tokens.clone(), 1)
        .connect("session-1", tokio::sync::mpsc::channel(1).0)
        .await
        .expect_err("the mock refuses");
    assert!(matches!(error, CoreError::Auth { .. }));
    stream.assert_async().await;
}

/// A 404 on the stream means that this session is gone. Asking again for the
/// same one cannot help, so the caller hears about it at once.
#[tokio::test]
async fn a_stream_without_its_session_is_reported_after_one_request() {
    let mut app = App::signed_in().await;
    let gone = app
        .server
        .mock("GET", app.requests["open_stream"].path.as_str())
        .with_status(404)
        .expect(1)
        .create_async()
        .await;
    let error = SseStreamClient::new(&app.server.url(), app.tokens.clone(), 1)
        .connect("session-1", tokio::sync::mpsc::channel(1).0)
        .await
        .expect_err("there is no such session");
    assert!(matches!(error, CoreError::NotFound { .. }));
    gone.assert_async().await;
}

/// The server reports a failed upload with status 200. The events must stay in
/// the queue of the app.
#[tokio::test]
async fn an_upload_of_which_nothing_was_stored_is_not_a_success() {
    let mut app = App::signed_in().await;
    app.server
        .mock("POST", app.requests["upload_batch"].path.as_str())
        .with_body(json!({ "status": "failed", "processed_events": 0 }).to_string())
        .create_async()
        .await;
    let error = app
        .client()
        .upload_batch(&batch(every_event()))
        .await
        .expect_err("nothing was stored");
    assert!(
        matches!(error, CoreError::ServiceUnavailable { .. }),
        "the uploader tries again only after a temporary error, got {error:?}"
    );
}
