use axum::{
    body::Body,
    extract::{Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
#[cfg(test)]
use maekon_api_contracts::backup::{
    BackupArchive, BackupIncludes, BackupMetadata, RestoredCounts, TagBackup,
};
use maekon_api_contracts::backup::{BackupQuery, RestoreResult};

use crate::error::ApiError;
use crate::services::backup_restore_stream::MAX_RESTORE_BYTES;
use crate::services::backup_service::{BackupCommandService, BackupDownload, BackupQueryService};
use crate::services::web_contexts::BackupWebContext;

pub async fn create_backup(
    State(context): State<BackupWebContext>,
    Query(params): Query<BackupQuery>,
) -> Result<Response, ApiError> {
    let BackupDownload { filename, body } = BackupQueryService::new(context)
        .create_backup_download(&params)
        .await?;

    Ok((
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                &format!("attachment; filename=\"{filename}\""),
            ),
        ],
        body,
    )
        .into_response())
}

/// The archive is streamed to a private temporary file instead of being
/// buffered, so it is not bound by axum's 2 MiB default body limit (#14321).
pub async fn restore_backup(
    State(context): State<BackupWebContext>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<RestoreResult>, ApiError> {
    // The `Json` extractor this route used refused any other content type.
    // A form on another local origin cannot send this one without a CORS
    // preflight, so the check keeps a cookie-authenticated form post from
    // starting a restore.
    if !is_json_upload(&headers) {
        return Err(ApiError::Coded {
            status: StatusCode::UNSUPPORTED_MEDIA_TYPE.as_u16(),
            code: "validation.invalid_arguments".to_string(),
            message: "A backup restore must be sent as application/json".to_string(),
        });
    }
    Ok(Json(
        BackupCommandService::new(context)
            .restore_upload(body, &std::env::temp_dir(), MAX_RESTORE_BYTES)
            .await?,
    ))
}

fn is_json_upload(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_query_defaults() {
        let query: BackupQuery = serde_json::from_str("{}").unwrap();
        assert!(query.include_settings);
        assert!(query.include_tags);
        assert!(!query.include_events);
        assert!(!query.include_frames);
    }

    #[test]
    fn backup_archive_serializes() {
        let archive = BackupArchive {
            metadata: BackupMetadata {
                version: "1.0".to_string(),
                created_at: "2024-01-30T10:00:00Z".to_string(),
                app_version: "0.1.0".to_string(),
                includes: BackupIncludes {
                    settings: true,
                    tags: true,
                    events: false,
                    frames: false,
                },
            },
            settings: None,
            tags: Some(vec![TagBackup {
                id: 1,
                name: "Work".to_string(),
                color: "#3b82f6".to_string(),
                created_at: "2024-01-30T10:00:00Z".to_string(),
            }]),
            frame_tags: None,
            events: None,
            frames: None,
        };

        let json = serde_json::to_string(&archive).unwrap();
        assert!(json.contains("\"version\":\"1.0\""));
        assert!(json.contains("\"Work\""));
    }

    #[test]
    fn restore_result_serializes() {
        let result = RestoreResult {
            success: true,
            restored: RestoredCounts {
                settings: true,
                tags: 5,
                frame_tags: 10,
                events: 0,
                frames: 0,
            },
            errors: vec![],
            notes: vec![],
        };

        let json = serde_json::to_string(&result).unwrap();
        assert!(json.contains("\"success\":true"));
        assert!(json.contains("\"tags\":5"));
    }
}
