#![cfg(test)]

//! MK-LIFECYCLE-02.4b (#14321): restoring a large backup through the production router.
//!
//! A backup that carries frames or events easily exceeds axum's default
//! 2 MiB request-body limit, which the `Json` extractor used to enforce on
//! `POST /api/backup/restore` — such a restore was refused with 413 before
//! any record was read. The restore now streams the upload to a private
//! temporary file and checks the whole archive before writing anything. The
//! router tests drive the production router, so the extractor and the
//! restore service are both on the path.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{HeaderValue, Method, Request, StatusCode};
use maekon_api_contracts::backup::{
    BackupArchive, BackupIncludes, BackupMetadata, FrameBackup, TagBackup,
};
use maekon_storage::sqlite::SqliteStorage;
use maekon_web::services::backup_service::BackupCommandService;
use maekon_web::services::web_contexts::BackupWebContext;
use maekon_web::storage_port::WebStorage;
use tokio::sync::broadcast;
use tower::ServiceExt;

use maekon_web::app_state::AppState;
use maekon_web::WebServer;

const LOCAL_AUTH_HEADER: &str = "x-local-auth";
const TEST_LOCAL_AUTH_TOKEN: &str = "test-local-auth-token-backup-restore";
const TWO_MIB: usize = 2 * 1024 * 1024;

fn app(storage: Arc<SqliteStorage>) -> axum::Router {
    let (event_tx, _) = broadcast::channel(16);
    let mut state = AppState::with_core(storage, event_tx);
    state.auth.local_auth_token = Some(Arc::from(TEST_LOCAL_AUTH_TOKEN));
    WebServer::build_router(state)
        .layer(axum::middleware::map_request(
            |mut req: axum::extract::Request| async move {
                req.headers_mut().insert(
                    LOCAL_AUTH_HEADER,
                    HeaderValue::from_static(TEST_LOCAL_AUTH_TOKEN),
                );
                req
            },
        ))
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 0))))
}

fn frame(id: i64) -> FrameBackup {
    FrameBackup {
        id,
        timestamp: format!("2025-06-01T10:{:02}:{:02}Z", (id / 60) % 60, id % 60),
        trigger_type: "manual".to_string(),
        app_name: "Editor".to_string(),
        window_title: format!("notes-{id}.md"),
        importance: 0.5,
        width: 1920,
        height: 1080,
        // About 1 KiB of OCR text per frame, the bulk of a real archive.
        ocr_text: Some("lorem ipsum dolor sit amet ".repeat(38)),
    }
}

fn frames_archive(count: i64) -> BackupArchive {
    BackupArchive {
        metadata: BackupMetadata {
            version: "1.0".to_string(),
            created_at: "2026-12-10T00:00:00Z".to_string(),
            app_version: "test".to_string(),
            includes: BackupIncludes {
                settings: false,
                tags: false,
                events: false,
                frames: true,
            },
        },
        settings: None,
        tags: None,
        frame_tags: None,
        events: None,
        frames: Some((1..=count).map(frame).collect()),
    }
}

async fn post_restore(app: axum::Router, body: Vec<u8>) -> (StatusCode, Vec<u8>) {
    post_restore_as(app, Some("application/json"), body).await
}

async fn post_restore_as(
    app: axum::Router,
    content_type: Option<&str>,
    body: Vec<u8>,
) -> (StatusCode, Vec<u8>) {
    let mut request = Request::builder()
        .method(Method::POST)
        .uri("/api/backup/restore");
    if let Some(content_type) = content_type {
        request = request.header("content-type", content_type);
    }
    let response = app
        .oneshot(request.body(Body::from(body)).expect("request"))
        .await
        .expect("router response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("response body");
    (status, bytes.to_vec())
}

async fn frame_count(storage: &Arc<SqliteStorage>) -> usize {
    let storage: Arc<dyn WebStorage> = storage.clone();
    storage
        .list_frame_exports("0000-01-01T00:00:00Z", "9999-12-31T23:59:59Z")
        .await
        .expect("list frames")
        .len()
}

async fn tag_count(storage: &Arc<SqliteStorage>) -> usize {
    let storage: Arc<dyn WebStorage> = storage.clone();
    storage.list_backup_tags().await.expect("list tags").len()
}

/// Tags plus frames, serialized in `BackupArchive` field order, so the
/// `frames` list is the last section in the file.
fn tagged_frames_json(frame_count: i64) -> String {
    let mut archive = frames_archive(frame_count);
    archive.metadata.includes.tags = true;
    archive.tags = Some(vec![TagBackup {
        id: 1,
        name: "work".to_string(),
        color: "#3b82f6".to_string(),
        created_at: "2026-12-01T00:00:00Z".to_string(),
    }]);
    let json = serde_json::to_string(&archive).expect("serialize archive");
    assert!(json.ends_with("]}"), "frames must be the last section");
    json
}

fn service(storage: &Arc<SqliteStorage>) -> BackupCommandService {
    BackupCommandService::new(BackupWebContext {
        storage: storage.clone(),
        config_manager: None,
        pii_sanitizer: None,
    })
}

fn spooled_files(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir).expect("spool dir").count()
}

#[tokio::test]
async fn an_archive_over_two_mebibytes_restores_through_the_router() {
    let storage = Arc::new(SqliteStorage::open_in_memory(30).expect("in-memory SQLite"));
    let body = serde_json::to_vec(&frames_archive(3_000)).expect("serialize archive");
    assert!(
        body.len() > TWO_MIB,
        "fixture must exceed 2 MiB, got {}",
        body.len()
    );

    let (status, bytes) = post_restore(app(storage.clone()), body).await;

    assert_eq!(
        status,
        StatusCode::OK,
        "body: {}",
        String::from_utf8_lossy(&bytes[..bytes.len().min(300)])
    );
    // `RestoreResult` is serialize-only, so read the wire shape.
    let result: serde_json::Value = serde_json::from_slice(&bytes).expect("restore result");
    assert_eq!(result["success"], true, "errors: {}", result["errors"]);
    assert_eq!(result["restored"]["frames"], 3_000);
    assert_eq!(frame_count(&storage).await, 3_000);
}

#[tokio::test]
async fn a_bad_record_at_the_end_is_refused_before_anything_is_written() {
    let storage = Arc::new(SqliteStorage::open_in_memory(30).expect("in-memory SQLite"));
    // Valid tags and frames first, then one frame of the wrong shape: a
    // restore that wrote while parsing would already have written the rest.
    let json = tagged_frames_json(20);
    let body = format!("{},{{\"id\":\"not-a-number\"}}]}}", &json[..json.len() - 2]);

    let (status, bytes) = post_restore(app(storage.clone()), body.into_bytes()).await;

    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "body: {}",
        String::from_utf8_lossy(&bytes)
    );
    assert_eq!(tag_count(&storage).await, 0);
    assert_eq!(frame_count(&storage).await, 0);
}

#[tokio::test]
async fn a_duplicated_section_is_refused_like_the_typed_archive() {
    let storage = Arc::new(SqliteStorage::open_in_memory(30).expect("in-memory SQLite"));
    let json = tagged_frames_json(2);
    let body = format!("{},\"tags\":[]}}", &json[..json.len() - 1]);

    let (status, _) = post_restore(app(storage.clone()), body.into_bytes()).await;

    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(tag_count(&storage).await, 0);
    assert_eq!(frame_count(&storage).await, 0);
}

#[tokio::test]
async fn the_spooled_upload_is_removed_after_success_and_after_failure() {
    let storage = Arc::new(SqliteStorage::open_in_memory(30).expect("in-memory SQLite"));
    let dir = tempfile::tempdir().expect("spool dir");
    let json = tagged_frames_json(5);

    let result = service(&storage)
        .restore_upload(Body::from(json.clone()), dir.path(), u64::MAX)
        .await
        .expect("restore");
    assert!(result.success, "errors: {:?}", result.errors);
    assert_eq!((result.restored.tags, result.restored.frames), (1, 5));
    assert_eq!(spooled_files(dir.path()), 0);

    let truncated = json[..json.len() / 2].to_string();
    let error = service(&storage)
        .restore_upload(Body::from(truncated), dir.path(), u64::MAX)
        .await
        .expect_err("a truncated archive is refused");
    assert!(
        matches!(error, maekon_web::error::ApiError::Unprocessable(_)),
        "{error:?}"
    );
    assert_eq!(spooled_files(dir.path()), 0);
    assert_eq!(frame_count(&storage).await, 5);
}

#[tokio::test]
async fn only_a_json_upload_can_start_a_restore() {
    // A form post from another local origin can carry the same-site auth
    // cookie, but not this content type without a CORS preflight.
    for content_type in [Some("text/plain"), Some("multipart/form-data"), None] {
        let storage = Arc::new(SqliteStorage::open_in_memory(30).expect("in-memory SQLite"));

        let (status, _) = post_restore_as(
            app(storage.clone()),
            content_type,
            tagged_frames_json(2).into_bytes(),
        )
        .await;

        assert_eq!(
            status,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "{content_type:?}"
        );
        assert_eq!(tag_count(&storage).await, 0);
    }

    let storage = Arc::new(SqliteStorage::open_in_memory(30).expect("in-memory SQLite"));
    let (status, _) = post_restore_as(
        app(storage.clone()),
        Some("Application/JSON; charset=utf-8"),
        tagged_frames_json(2).into_bytes(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(frame_count(&storage).await, 2);
}
