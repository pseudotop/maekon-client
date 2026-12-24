//! Bounded-memory input for backup restore (#14321).
//!
//! The upload is spooled to a private temporary file instead of being held in
//! memory. One pass over that file checks the whole archive and writes
//! nothing; the restore then reads it back one section at a time. Memory stays
//! bounded by a single record plus the restore's id remap tables, whatever the
//! size of the archive.

use std::fmt;
use std::fs::File;
use std::io::BufReader;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::http::StatusCode;
use futures::StreamExt;
use maekon_api_contracts::backup::{
    BackupMetadata, EventBackup, FrameBackup, FrameTagBackup, SettingsBackup, TagBackup,
};
use serde::de::{
    self, DeserializeOwned, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess,
    Visitor,
};
use serde::Deserialize;
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::error::ApiError;

/// Largest archive the restore route accepts: 4 GiB. Backup creation still
/// builds the whole archive in memory, so a real archive stays far below it.
pub const MAX_RESTORE_BYTES: u64 = 4_294_967_296;

/// Records read ahead of the writer. The writer is the slow side.
const READ_AHEAD: usize = 64;

/// A private temporary copy of an uploaded archive, removed on drop. Every
/// pass that reads it holds a clone of the `Arc`, so the file outlives them.
#[derive(Debug)]
pub(crate) struct SpoolFile {
    path: PathBuf,
}

impl Drop for SpoolFile {
    fn drop(&mut self) {
        // Best effort. Files are opened with delete sharing on Windows, so the
        // removal also completes there once the last handle closes.
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Stream `body` into a new private file in `dir`, refusing more than
/// `max_bytes`. The file is removed again on any error.
pub(crate) async fn spool_upload(
    body: Body,
    dir: &Path,
    max_bytes: u64,
) -> Result<Arc<SpoolFile>, ApiError> {
    let path = dir.join(format!(
        "maekon-restore-{:016x}.json",
        rand::random::<u64>()
    ));
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(&path).await.map_err(spool_error)?;
    let spool = Arc::new(SpoolFile { path });

    let mut received: u64 = 0;
    let mut chunks = body.into_data_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|error| {
            ApiError::BadRequest(format!("The backup upload was interrupted: {error}"))
        })?;
        received += chunk.len() as u64;
        if received > max_bytes {
            return Err(ApiError::Coded {
                status: StatusCode::PAYLOAD_TOO_LARGE.as_u16(),
                code: "input.too_large".to_string(),
                message: format!(
                    "The backup file is larger than the restore limit of {max_bytes} bytes"
                ),
            });
        }
        file.write_all(&chunk).await.map_err(spool_error)?;
    }
    file.flush().await.map_err(spool_error)?;
    Ok(spool)
}

/// An archive that passed the check, with its record sections still on disk.
pub(crate) struct ValidatedArchive {
    pub(crate) settings: Option<SettingsBackup>,
    pub(crate) tags: Option<Section<TagBackup>>,
    pub(crate) frame_tags: Option<Section<FrameTagBackup>>,
    pub(crate) events: Option<Section<EventBackup>>,
    pub(crate) frames: Option<Section<FrameBackup>>,
}

impl ValidatedArchive {
    /// Check the whole spooled archive in one pass that writes nothing. A
    /// truncated or malformed archive is refused before any restore write.
    pub(crate) async fn check(spool: Arc<SpoolFile>) -> Result<Self, ApiError> {
        let reader = Arc::clone(&spool);
        let shape = tokio::task::spawn_blocking(move || read_shape(&reader.path))
            .await
            .map_err(join_error)??;
        Ok(Self {
            settings: shape.settings,
            tags: shape.tags.map(|_| Section::new(&spool, "tags")),
            frame_tags: shape.frame_tags.map(|_| Section::new(&spool, "frame_tags")),
            events: shape.events.map(|_| Section::new(&spool, "events")),
            frames: shape.frames.map(|_| Section::new(&spool, "frames")),
        })
    }
}

/// The layout `BackupArchive` accepts, with every record checked and dropped.
/// Being derived the same way, required fields, duplicate keys, unknown keys
/// and `null` sections behave exactly as they do for `BackupArchive`.
#[derive(Deserialize)]
struct ArchiveShape {
    #[serde(rename = "metadata")]
    _metadata: BackupMetadata,
    settings: Option<SettingsBackup>,
    tags: Option<Vec<Checked<TagBackup>>>,
    frame_tags: Option<Vec<Checked<FrameTagBackup>>>,
    events: Option<Vec<Checked<EventBackup>>>,
    frames: Option<Vec<Checked<FrameBackup>>>,
}

/// A record that was parsed and dropped. Zero-sized, so a vector of them
/// never allocates.
struct Checked<T>(PhantomData<T>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Checked<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        T::deserialize(deserializer).map(|_| Self(PhantomData))
    }
}

fn read_shape(path: &Path) -> Result<ArchiveShape, ApiError> {
    let file = File::open(path).map_err(spool_error)?;
    serde_json::from_reader(BufReader::new(file))
        .map_err(|error| ApiError::Unprocessable(format!("Not a valid Maekon backup: {error}")))
}

/// One record section of a validated archive, read from disk on demand.
pub(crate) struct Section<T> {
    spool: Arc<SpoolFile>,
    key: &'static str,
    record: PhantomData<fn() -> T>,
}

impl<T: DeserializeOwned + Send + 'static> Section<T> {
    fn new(spool: &Arc<SpoolFile>, key: &'static str) -> Self {
        Self {
            spool: Arc::clone(spool),
            key,
            record: PhantomData,
        }
    }

    /// Start reading this section's records in file order.
    pub(crate) fn records(&self) -> Records<T> {
        let (sender, receiver) = mpsc::channel(READ_AHEAD);
        let spool = Arc::clone(&self.spool);
        let key = self.key;
        let reader =
            tokio::task::spawn_blocking(move || forward_section(&spool.path, key, &sender));
        Records {
            receiver,
            reader: Some(reader),
        }
    }
}

/// The records of one section, delivered in file order.
pub(crate) struct Records<T> {
    receiver: mpsc::Receiver<T>,
    reader: Option<JoinHandle<Result<(), ApiError>>>,
}

impl<T> Records<T> {
    /// The next record, or `None` once the section is exhausted.
    pub(crate) async fn next(&mut self) -> Result<Option<T>, ApiError> {
        if let Some(record) = self.receiver.recv().await {
            return Ok(Some(record));
        }
        // The reader closed the channel; report how it ended.
        if let Some(reader) = self.reader.take() {
            reader.await.map_err(join_error)??;
        }
        Ok(None)
    }
}

/// Blocking: send every record under `key` to `sender`, skipping the other
/// sections. Runs on an archive that already passed `ValidatedArchive::check`.
fn forward_section<T: DeserializeOwned>(
    path: &Path,
    key: &'static str,
    sender: &mpsc::Sender<T>,
) -> Result<(), ApiError> {
    let file = File::open(path).map_err(spool_error)?;
    serde_json::Deserializer::from_reader(BufReader::new(file))
        .deserialize_map(SectionVisitor { key, sender })
        .map_err(|error| ApiError::Internal(format!("Backup restore stopped partway: {error}")))
}

struct SectionVisitor<'a, T> {
    key: &'static str,
    sender: &'a mpsc::Sender<T>,
}

impl<'de, T: DeserializeOwned> Visitor<'de> for SectionVisitor<'_, T> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("a Maekon backup object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key::<String>()? {
            if key == self.key {
                map.next_value_seed(RecordSeed {
                    sender: self.sender,
                })?;
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(())
    }
}

struct RecordSeed<'a, T> {
    sender: &'a mpsc::Sender<T>,
}

impl<'de, T: DeserializeOwned> DeserializeSeed<'de> for RecordSeed<'_, T> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de, T: DeserializeOwned> Visitor<'de> for RecordSeed<'_, T> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("a list of backup records")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while let Some(record) = seq.next_element::<T>()? {
            // The writer side is gone (the restore stopped): stop reading.
            self.sender
                .blocking_send(record)
                .map_err(|_| de::Error::custom("the restore stopped reading"))?;
        }
        Ok(())
    }
}

fn spool_error(error: std::io::Error) -> ApiError {
    ApiError::Internal(format!(
        "Backup restore could not use its temporary file: {error}"
    ))
}

fn join_error(error: tokio::task::JoinError) -> ApiError {
    ApiError::Internal(format!("Backup restore task failed: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARCHIVE: &str = r##"{
        "metadata": {"version": "1.0", "created_at": "2026-12-10T00:00:00Z",
                     "app_version": "test",
                     "includes": {"settings": true, "tags": true, "events": false, "frames": false}},
        "settings": {"capture_enabled": true, "capture_interval_secs": 5,
                     "idle_threshold_secs": 300, "metrics_interval_secs": 5, "web_port": 10090,
                     "notification_enabled": true, "idle_notification_mins": 30,
                     "long_session_notification_mins": 60, "high_usage_threshold_percent": 90},
        "tags": [{"id": 7, "name": "work", "color": "#3b82f6", "created_at": "2026-12-01T00:00:00Z"},
                 {"id": 9, "name": "home", "color": "#ef4444", "created_at": "2026-12-02T00:00:00Z"}],
        "frame_tags": [{"frame_id": 1, "tag_id": 7, "created_at": "2026-12-03T00:00:00Z"}],
        "events": null,
        "unknown_section": {"kept": false}
    }"##;

    fn body_in_chunks(parts: &[&'static [u8]]) -> Body {
        let chunks: Vec<Result<Vec<u8>, std::io::Error>> =
            parts.iter().map(|part| Ok(part.to_vec())).collect();
        Body::from_stream(futures::stream::iter(chunks))
    }

    fn files_in(dir: &Path) -> usize {
        std::fs::read_dir(dir).expect("spool dir").count()
    }

    #[tokio::test]
    async fn spool_accepts_exactly_the_limit_across_chunks() {
        let dir = tempfile::tempdir().expect("temp dir");

        let spool = spool_upload(body_in_chunks(&[b"1234", b"5678"]), dir.path(), 8)
            .await
            .expect("an upload of exactly the limit is accepted");

        assert_eq!(
            std::fs::read(&spool.path).expect("spooled bytes"),
            b"12345678"
        );
    }

    #[tokio::test]
    async fn spool_refuses_one_byte_over_the_limit_and_leaves_no_file() {
        let dir = tempfile::tempdir().expect("temp dir");

        let error = spool_upload(body_in_chunks(&[b"1234", b"56789"]), dir.path(), 8)
            .await
            .expect_err("one byte over the limit is refused");

        assert!(
            matches!(error, ApiError::Coded { status: 413, .. }),
            "{error:?}"
        );
        assert_eq!(files_in(dir.path()), 0);
    }

    #[tokio::test]
    async fn interrupted_upload_is_refused_and_leaves_no_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let chunks: Vec<Result<Vec<u8>, std::io::Error>> = vec![
            Ok(b"{\"metadata\"".to_vec()),
            Err(std::io::Error::other("connection reset")),
        ];

        let error = spool_upload(
            Body::from_stream(futures::stream::iter(chunks)),
            dir.path(),
            64,
        )
        .await
        .expect_err("a broken upload is refused");

        assert!(matches!(error, ApiError::BadRequest(_)), "{error:?}");
        assert_eq!(files_in(dir.path()), 0);
    }

    #[tokio::test]
    async fn spool_file_is_private_and_removed_once_released() {
        let dir = tempfile::tempdir().expect("temp dir");
        let spool = spool_upload(Body::from("{}"), dir.path(), 64)
            .await
            .expect("spooled");
        let path = spool.path.clone();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path)
                .expect("metadata")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        drop(spool);

        assert!(
            !path.exists(),
            "spool file must be removed: {}",
            path.display()
        );
    }

    #[tokio::test]
    async fn check_keeps_settings_and_reads_sections_back_in_file_order() {
        let dir = tempfile::tempdir().expect("temp dir");
        let spool = spool_upload(Body::from(ARCHIVE), dir.path(), 1 << 20)
            .await
            .expect("spooled");

        let archive = ValidatedArchive::check(spool).await.expect("valid archive");

        assert_eq!(archive.settings.as_ref().map(|s| s.web_port), Some(10090));
        // `null` and absent sections are both "not in the archive".
        assert!(archive.events.is_none());
        assert!(archive.frames.is_none());
        let mut tags = archive.tags.as_ref().expect("tags section").records();
        let mut ids = Vec::new();
        while let Some(tag) = tags.next().await.expect("tag record") {
            ids.push(tag.id);
        }
        assert_eq!(ids, vec![7, 9]);
        let mut relations = archive.frame_tags.as_ref().expect("relations").records();
        let relation = relations.next().await.expect("read").expect("one relation");
        assert_eq!((relation.frame_id, relation.tag_id), (1, 7));
        assert!(relations.next().await.expect("end").is_none());

        drop(archive);
        assert_eq!(files_in(dir.path()), 0);
    }

    #[tokio::test]
    async fn check_refuses_a_truncated_archive_and_leaves_no_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let spool = spool_upload(
            Body::from(&ARCHIVE[..ARCHIVE.len() / 2]),
            dir.path(),
            1 << 20,
        )
        .await
        .expect("spooled");

        let error = ValidatedArchive::check(spool)
            .await
            .err()
            .expect("a truncated archive is refused");

        assert!(matches!(error, ApiError::Unprocessable(_)), "{error:?}");
        assert_eq!(files_in(dir.path()), 0);
    }

    fn forward(text: &str, key: &'static str) -> (Vec<TagBackup>, Result<(), ApiError>) {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("archive.json");
        std::fs::write(&path, text).expect("write archive");
        let (sender, mut receiver) = mpsc::channel(16);
        let outcome = forward_section(&path, key, &sender);
        drop(sender);
        let mut records = Vec::new();
        while let Ok(record) = receiver.try_recv() {
            records.push(record);
        }
        (records, outcome)
    }

    fn internal_message(outcome: Result<(), ApiError>) -> String {
        match outcome {
            Err(ApiError::Internal(message)) => message,
            other => panic!("expected an internal error, got {other:?}"),
        }
    }

    #[test]
    fn section_reader_forwards_only_its_own_section() {
        let (tags, outcome) = forward(ARCHIVE, "tags");

        outcome.expect("valid archive");
        let names: Vec<&str> = tags.iter().map(|tag| tag.name.as_str()).collect();
        assert_eq!(names, vec!["work", "home"]);
    }

    #[test]
    fn section_reader_names_what_it_expected() {
        let (_, outcome) = forward("[]", "tags");
        assert!(
            internal_message(outcome).contains("expected a Maekon backup object"),
            "top-level shape"
        );

        let (_, outcome) = forward(r#"{"tags": 5}"#, "tags");
        assert!(
            internal_message(outcome).contains("expected a list of backup records"),
            "section shape"
        );
    }
}
