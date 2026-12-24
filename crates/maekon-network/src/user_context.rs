//! Addresses and JSON of the server's `/api/v1/user-context` routes.
//!
//! The server owns this contract. `tests/fixtures/user_context_requests.json`
//! holds one request per route: the tests of this crate compare what the app
//! sends with that file, and the server's tests feed the same file to the real
//! routes. A change on either side fails one of the two.

use maekon_core::models::event::{Event, EventBatch};
use maekon_core::models::suggestion::{FeedbackType, SuggestionFeedback};
use serde::Deserialize;
use serde_json::{json, Map, Value};

pub(crate) const SESSIONS: &str = "/api/v1/user-context/sessions/";
pub(crate) const STREAM: &str = "/api/v1/user-context/sessions/stream";
pub(crate) const BATCHES: &str = "/api/v1/user-context/batches/";
pub(crate) const FEEDBACK: &str = "/api/v1/user-context/suggestions/feedback";

pub(crate) fn session(id: &str) -> String {
    format!("{SESSIONS}{id}")
}

pub(crate) fn heartbeat(id: &str) -> String {
    format!("{SESSIONS}{id}/heartbeat")
}

/// The server requires `user_id` but records the person the access token names.
pub(crate) fn open_session(user_id: &str, client_id: &str) -> Value {
    json!({ "user_id": user_id, "client_id": client_id })
}

pub(crate) fn upload(
    client_id: &str,
    sync_sequence: u64,
    batch: &EventBatch,
) -> Result<Value, serde_json::Error> {
    let events = batch
        .events
        .iter()
        .map(event)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({
        "session_id": batch.session_id,
        "client_id": client_id,
        "sync_sequence": sync_sequence,
        "events": events,
    }))
}

/// What the server says about an upload.
#[derive(Deserialize)]
pub(crate) struct Stored {
    pub(crate) processed_events: usize,
    /// The number it wants to see in the next upload. It logs a warning for any
    /// other, except in the first upload of a session.
    #[serde(default)]
    pub(crate) sync_sequence: u64,
}

/// The server keeps the kind and the time of an event next to its other fields.
fn event(event: &Event) -> Result<Value, serde_json::Error> {
    let mut payload: Map<String, Value> = serde_json::from_value(serde_json::to_value(event)?)?;
    let kind = payload.remove("type");
    let timestamp = payload.remove("timestamp");
    Ok(json!({ "event_type": kind, "timestamp": timestamp, "payload": payload }))
}

pub(crate) fn feedback(user_id: &str, feedback: &SuggestionFeedback) -> Value {
    let feedback_type = match feedback.feedback_type {
        FeedbackType::Accepted => "accepted",
        FeedbackType::Rejected => "rejected",
        FeedbackType::Deferred => "deferred",
    };
    json!({
        "suggestion_id": feedback.suggestion_id,
        "user_id": user_id,
        "feedback_type": feedback_type,
        "comment": feedback.comment,
        "timestamp": feedback.timestamp,
    })
}
