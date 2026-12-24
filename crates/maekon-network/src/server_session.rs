//! The session this run of the app holds on the server.
//!
//! The app names its own run and hands that name to every caller. The server
//! hands out a session of its own and closes it when no heartbeat arrives for
//! an hour. It answers 404 to a heartbeat or a stream for any other session,
//! and events sent under the name of a run belong to no session there.
//! [`ServerSession`] and [`SessionStream`] stand between the two: callers keep
//! using the name of the run, the server sees its own session.

use std::sync::Arc;

use async_trait::async_trait;
use maekon_core::error::CoreError;
use maekon_core::models::event::EventBatch;
use maekon_core::models::suggestion::SuggestionFeedback;
use maekon_core::ports::api_client::{ApiClient, SessionCreateResponse, SseClient, SseEvent};
use tokio::sync::{mpsc, watch, Mutex};
use tracing::info;

use crate::auth::TokenManager;

#[derive(Clone, PartialEq, Eq)]
struct Open {
    id: String,
    /// The sign-in the session was opened with. It belongs to that person only.
    sign_in: u64,
}

/// Opens a session with the first upload or heartbeat and keeps it until the
/// server ends it or someone else signs in.
pub struct ServerSession {
    api: Arc<dyn ApiClient>,
    tokens: Arc<TokenManager>,
    client_id: String,
    /// Held while a session is being opened, so that an upload and a heartbeat
    /// at the same moment open one session and not two.
    opening: Mutex<()>,
    open: watch::Sender<Option<Open>>,
}

impl ServerSession {
    pub fn new(
        api: Arc<dyn ApiClient>,
        tokens: Arc<TokenManager>,
        client_id: impl Into<String>,
    ) -> Self {
        Self {
            api,
            tokens,
            client_id: client_id.into(),
            opening: Mutex::new(()),
            open: watch::Sender::new(None),
        }
    }

    async fn id(&self) -> Result<String, CoreError> {
        let _opening = self.opening.lock().await;
        let sign_in = *self.tokens.subscribe_session_generation().borrow();
        let open = self.open.borrow().clone();
        if let Some(open) = open.filter(|open| open.sign_in == sign_in) {
            return Ok(open.id);
        }
        self.open.send_replace(None);
        let id = self.api.create_session(&self.client_id).await?.session_id;
        self.open.send_replace(Some(Open {
            id: id.clone(),
            sign_in,
        }));
        info!("server session opened");
        Ok(id)
    }

    fn forget(&self, id: &str) {
        self.open.send_if_modified(|open| {
            let ended = open.as_ref().is_some_and(|open| open.id == id);
            if ended {
                info!("server session ended");
                *open = None;
            }
            ended
        });
    }
}

#[async_trait]
impl ApiClient for ServerSession {
    async fn create_session(&self, client_id: &str) -> Result<SessionCreateResponse, CoreError> {
        self.api.create_session(client_id).await
    }

    async fn end_session(&self, session_id: &str) -> Result<(), CoreError> {
        self.api.end_session(session_id).await
    }

    async fn upload_batch(&self, batch: &EventBatch) -> Result<(), CoreError> {
        let mut batch = batch.clone();
        batch.session_id = self.id().await?;
        self.api.upload_batch(&batch).await
    }

    async fn send_feedback(&self, feedback: &SuggestionFeedback) -> Result<(), CoreError> {
        self.api.send_feedback(feedback).await
    }

    async fn send_heartbeat(&self, _run: &str) -> Result<(), CoreError> {
        let id = self.id().await?;
        match self.api.send_heartbeat(&id).await {
            Err(CoreError::NotFound { .. }) => {
                self.forget(&id);
                self.id().await.map(|_| ())
            }
            result => result,
        }
    }
}

/// The live stream of the session a [`ServerSession`] holds.
///
/// It never opens a session itself: uploads and heartbeats run only after the
/// user agreed to send data, the stream does not check that. It waits for them.
pub struct SessionStream {
    stream: Arc<dyn SseClient>,
    session: Arc<ServerSession>,
}

impl SessionStream {
    pub fn new(stream: Arc<dyn SseClient>, session: Arc<ServerSession>) -> Self {
        Self { stream, session }
    }
}

#[async_trait]
impl SseClient for SessionStream {
    async fn connect(&self, _run: &str, tx: mpsc::Sender<SseEvent>) -> Result<(), CoreError> {
        let mut signed_in = self.session.tokens.subscribe_session_generation();
        let mut open = self.session.open.subscribe();
        let current = open
            .wait_for(Option::is_some)
            .await
            .ok()
            .and_then(|open| open.clone());
        let Some(current) = current else {
            return Ok(());
        };
        tokio::select! {
            result = self.stream.connect(&current.id, tx) => {
                if matches!(result, Err(CoreError::NotFound { .. })) {
                    self.session.forget(&current.id);
                }
                result
            }
            // Another session or another person: the caller connects again.
            _ = open.wait_for(|open| open.as_ref() != Some(&current)) => Ok(()),
            _ = signed_in.wait_for(|now| *now != current.sign_in) => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests;
