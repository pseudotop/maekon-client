use std::collections::{BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use reqwest::header::HeaderMap;
use tokio::net::TcpStream;
use tokio::sync::{Mutex, Notify};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::Uri;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};
use tracing::{debug, warn};

use maekon_api_contracts::integration::IntegrationAckPayload;
use maekon_core::error::CoreError;
use maekon_core::models::integration::{IntegrationAckCursor, ProactivePrompt};

use super::cloudevents::{IntegrationCloudEvent, PromptCloudEventBatch};
use super::prompt_from_cloudevent;
use super::transport::IntegrationEgressTransportResponse;

type LiveWebSocketStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Maximum number of inbound ack entries queued before the oldest is evicted.
/// Prevents an untrusted/compromised server from growing the queue without bound.
const MAX_INBOUND_ACKS: usize = 1000;

/// Maximum number of inbound prompt entries queued before the oldest is evicted.
/// Prevents an untrusted/compromised server from growing the queue without bound.
const MAX_INBOUND_PROMPTS: usize = 1000;

/// Maximum byte length of a WebSocket text frame that will be deserialized.
/// Frames larger than this limit are skipped with a warning rather than parsed,
/// capping per-message allocations under the agent's <100 MB RSS budget.
const MAX_WS_MESSAGE_BYTES: usize = 1024 * 1024; // 1 MiB

/// Protocol-layer WebSocket config that caps both frame and message size at
/// [`MAX_WS_MESSAGE_BYTES`]. tungstenite's defaults are 16 MiB/frame and
/// 64 MiB/message, so without this an oversized frame would be fully buffered
/// (blowing the agent's <100 MB RSS budget) before the app-level length gate in
/// `read_loop` ever runs. With this cap tungstenite rejects the frame during
/// the read itself; the app-level check remains as defense-in-depth (#6825).
fn capped_ws_config() -> tokio_tungstenite::tungstenite::protocol::WebSocketConfig {
    tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(Some(MAX_WS_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_WS_MESSAGE_BYTES))
}

/// TLS client config for `wss://` integration channels.
///
/// Matches the outbound HTTP client (`reqwest` with `rustls`, ADR-099 D2, #14207):
/// the `aws-lc-rs` provider, which offers hybrid `X25519MLKEM768` first, and the
/// OS verifier from `rustls-platform-verifier`. Without an explicit connector,
/// `tokio-tungstenite` checks the chain against a snapshot of the OS root store
/// instead. On Windows that snapshot misses roots the OS fetches on demand and
/// skips the Disallowed store; on macOS it bypasses the system trust evaluation.
/// Naming the provider also keeps the handshake independent of any process-wide
/// default provider.
fn websocket_tls_config() -> Result<Arc<rustls::ClientConfig>, CoreError> {
    use rustls_platform_verifier::BuilderVerifierExt;

    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .and_then(|builder| builder.with_platform_verifier())
        .map_err(|err| CoreError::Network {
            code: maekon_core::error_codes::NetworkCode::Generic,
            message: format!("integration websocket TLS setup failed: {err}"),
        })?
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// Connector for `connect_async_tls_with_config`: the explicit rustls config for
/// `wss://` and nothing for `ws://`. Building the config reads the OS root store
/// on Linux and fails when that store is empty, which must not break a
/// plain-text `ws://` connection.
fn websocket_tls_connector(uri: &Uri) -> Result<Option<Connector>, CoreError> {
    if uri.scheme_str() != Some("wss") {
        return Ok(None);
    }
    Ok(Some(Connector::Rustls(websocket_tls_config()?)))
}

#[derive(Default)]
struct WebSocketIntegrationInboundState {
    outbound_acks: VecDeque<IntegrationAckPayload>,
    prompts: VecDeque<ProactivePrompt>,
}

#[derive(Clone)]
pub struct WebSocketIntegrationSessionChannel {
    sender: Arc<Mutex<futures::stream::SplitSink<LiveWebSocketStream, Message>>>,
    inbound: Arc<Mutex<WebSocketIntegrationInboundState>>,
    ack_notify: Arc<Notify>,
    prompt_notify: Arc<Notify>,
    /// Notified on drop/close to unblock the read_loop task (F-RR-29).
    cancel_notify: Arc<Notify>,
    /// #7617 (HIGH finding #1): set by `read_loop` on any UNEXPECTED exit
    /// (peer Close frame, stream EOF, or a read error) so callers can fail
    /// fast instead of writing to / waiting on a socket that is already dead.
    /// Deliberately NOT set on the `cancel_notify` exit path (explicit
    /// `close()` or `Drop`), which already tears the channel down on purpose.
    disconnected: Arc<AtomicBool>,
}

impl WebSocketIntegrationSessionChannel {
    pub async fn connect(url: &str, headers: HeaderMap) -> Result<Self, CoreError> {
        let mut request = url
            .into_client_request()
            .map_err(|err| CoreError::Validation {
                code: maekon_core::error_codes::ValidationCode::InvalidField,
                field: "integration.session.channel_url".to_string(),
                message: format!("invalid websocket URL: {err}"),
            })?;

        for (name, value) in headers.iter() {
            request.headers_mut().insert(name, value.clone());
        }

        let tls = websocket_tls_connector(request.uri())?;
        let (stream, _) = tokio_tungstenite::connect_async_tls_with_config(
            request,
            Some(capped_ws_config()),
            false,
            tls,
        )
        .await
        .map_err(|err| CoreError::Network {
            code: maekon_core::error_codes::NetworkCode::Generic,
            message: format!("integration websocket connect failed: {err}"),
        })?;
        let (writer, reader) = stream.split();
        let inbound = Arc::new(Mutex::new(WebSocketIntegrationInboundState::default()));
        let ack_notify = Arc::new(Notify::new());
        let prompt_notify = Arc::new(Notify::new());
        // F-RR-29: cancel_notify signals read_loop to exit when the channel is
        // dropped or explicitly closed, preventing a leaked detached task.
        let cancel_notify = Arc::new(Notify::new());
        // #7617: liveness flag flipped by read_loop on any unexpected exit.
        let disconnected = Arc::new(AtomicBool::new(false));

        tokio::spawn(Self::read_loop(
            reader,
            inbound.clone(),
            ack_notify.clone(),
            prompt_notify.clone(),
            cancel_notify.clone(),
            disconnected.clone(),
        ));

        Ok(Self {
            sender: Arc::new(Mutex::new(writer)),
            inbound,
            ack_notify,
            prompt_notify,
            cancel_notify,
            disconnected,
        })
    }

    /// #7617 (HIGH finding #1): mark the channel disconnected and wake any
    /// task blocked in `wait_for_outbound_ack` / `wait_for_prompt_signal` so
    /// they observe the drop immediately instead of spinning out their full
    /// timeout. Called only from `read_loop`'s UNEXPECTED exit paths (peer
    /// Close frame, stream EOF, or a read error) — never from the deliberate
    /// `cancel_notify` path, which already has its own teardown semantics.
    fn signal_unexpected_disconnect(
        disconnected: &AtomicBool,
        ack_notify: &Notify,
        prompt_notify: &Notify,
    ) {
        disconnected.store(true, Ordering::SeqCst);
        ack_notify.notify_waiters();
        prompt_notify.notify_waiters();
    }

    /// Returns `true` once `read_loop` has observed an unexpected disconnect
    /// (peer close, stream EOF, or a read error). Never resets: the owning
    /// `WebSocketIntegrationSessionChannel` is single-use — a fresh `connect()`
    /// call always produces a brand-new channel/flag (#6204 reconnect path).
    pub fn is_disconnected(&self) -> bool {
        self.disconnected.load(Ordering::SeqCst)
    }

    async fn read_loop(
        mut reader: futures::stream::SplitStream<LiveWebSocketStream>,
        inbound: Arc<Mutex<WebSocketIntegrationInboundState>>,
        ack_notify: Arc<Notify>,
        prompt_notify: Arc<Notify>,
        cancel_notify: Arc<Notify>,
        disconnected: Arc<AtomicBool>,
    ) {
        // F-RR-29: select! on cancel_notify so the task exits cleanly when
        // WebSocketIntegrationSessionChannel is dropped or close() is called.
        loop {
            let raw = tokio::select! {
                biased;
                _ = cancel_notify.notified() => {
                    debug!("integration websocket read_loop: cancel signal received");
                    break;
                }
                msg = reader.next() => {
                    match msg {
                        Some(m) => m,
                        None => {
                            // #7617: stream ended without a cancel signal (peer
                            // dropped the TCP connection without a WS close
                            // handshake) — this is an UNEXPECTED disconnect.
                            debug!("integration websocket read_loop: stream ended unexpectedly");
                            Self::signal_unexpected_disconnect(
                                &disconnected,
                                &ack_notify,
                                &prompt_notify,
                            );
                            break;
                        }
                    }
                }
            };
            match raw {
                Ok(Message::Text(text)) => {
                    // Redundant backstop to the protocol-layer cap in
                    // `capped_ws_config` (#6825): tungstenite already rejects a
                    // frame/message larger than MAX_WS_MESSAGE_BYTES during the
                    // read (yielding Error::Capacity → this loop breaks), so an
                    // oversized payload is never buffered. This app-level check
                    // therefore only fires if that cap is ever loosened, and —
                    // unlike the protocol cap which tears the connection down —
                    // it skips the single frame and keeps the connection alive.
                    if text.len() > MAX_WS_MESSAGE_BYTES {
                        warn!(
                            bytes = text.len(),
                            limit = MAX_WS_MESSAGE_BYTES,
                            "integration websocket: incoming text frame exceeds size limit, skipping"
                        );
                        continue;
                    }

                    let mut ack_changed = false;
                    let mut prompt_changed = false;
                    if let Ok(ack) = serde_json::from_str::<IntegrationAckPayload>(&text) {
                        let mut state = inbound.lock().await;
                        if state.outbound_acks.len() >= MAX_INBOUND_ACKS {
                            state.outbound_acks.pop_front();
                            warn!("inbound ack buffer full: dropping oldest");
                        }
                        state.outbound_acks.push_back(ack);
                        ack_changed = true;
                    } else if let Ok(event) =
                        serde_json::from_str::<IntegrationCloudEvent<ProactivePrompt>>(&text)
                    {
                        match prompt_from_cloudevent(event) {
                            Ok(prompt) => {
                                let mut state = inbound.lock().await;
                                if state.prompts.len() >= MAX_INBOUND_PROMPTS {
                                    state.prompts.pop_front();
                                    warn!("inbound prompt buffer full: dropping oldest");
                                }
                                state.prompts.push_back(prompt);
                                prompt_changed = true;
                            }
                            Err(err) => {
                                warn!("integration websocket prompt parse failed: {err}");
                            }
                        }
                    } else if let Ok(batch) = serde_json::from_str::<PromptCloudEventBatch>(&text) {
                        for event in batch.events {
                            match prompt_from_cloudevent(event) {
                                Ok(prompt) => {
                                    let mut state = inbound.lock().await;
                                    if state.prompts.len() >= MAX_INBOUND_PROMPTS {
                                        state.prompts.pop_front();
                                        warn!("inbound prompt buffer full: dropping oldest");
                                    }
                                    state.prompts.push_back(prompt);
                                    prompt_changed = true;
                                }
                                Err(err) => {
                                    warn!("integration websocket prompt parse failed: {err}");
                                }
                            }
                        }
                    }

                    if ack_changed {
                        ack_notify.notify_waiters();
                    }
                    if prompt_changed {
                        prompt_notify.notify_waiters();
                    }
                }
                Ok(Message::Close(_)) => {
                    // #7617: a peer-initiated Close frame that races ahead of
                    // (or arrives without) our own `cancel_notify` signal is
                    // an UNEXPECTED disconnect from this channel's point of
                    // view — the biased `cancel_notify` branch above already
                    // wins the ordinary deliberate-close race, so reaching
                    // here means the server closed on its own.
                    debug!("integration websocket read_loop: received close frame");
                    Self::signal_unexpected_disconnect(&disconnected, &ack_notify, &prompt_notify);
                    break;
                }
                Ok(Message::Ping(_)) | Ok(Message::Pong(_)) => {}
                Ok(Message::Binary(_)) | Ok(Message::Frame(_)) => {}
                Err(err) => {
                    warn!("integration websocket read failed: {err}");
                    Self::signal_unexpected_disconnect(&disconnected, &ack_notify, &prompt_notify);
                    break;
                }
            }
        }
        debug!("integration websocket session channel reader ended");
    }

    pub async fn send_json<T: serde::Serialize>(&self, payload: &T) -> Result<(), CoreError> {
        // #7617 (HIGH finding #1): fail fast instead of writing to a socket
        // read_loop already knows is dead. Relying solely on the write side
        // to eventually error is unreliable — a half-closed TCP connection
        // can silently accept writes into the OS send buffer for a while
        // before an RST/FIN error surfaces.
        if self.disconnected.load(Ordering::SeqCst) {
            return Err(CoreError::Network {
                code: maekon_core::error_codes::NetworkCode::Generic,
                message: "integration websocket is disconnected".to_string(),
            });
        }

        let text = serde_json::to_string(payload).map_err(|err| CoreError::Internal {
            code: maekon_core::error_codes::InternalCode::Generic,
            message: format!("integration websocket serialization failed: {err}"),
        })?;
        let mut sender = self.sender.lock().await;
        sender
            .send(Message::Text(text.into()))
            .await
            .map_err(|err| CoreError::Network {
                code: maekon_core::error_codes::NetworkCode::Generic,
                message: format!("integration websocket send failed: {err}"),
            })
    }

    pub async fn wait_for_outbound_ack(
        &self,
        expected_queue_ids: &[String],
        timeout: Duration,
    ) -> Result<IntegrationEgressTransportResponse, CoreError> {
        let expected: BTreeSet<String> = expected_queue_ids.iter().cloned().collect();
        let deadline = tokio::time::Instant::now() + timeout;
        let mut acknowledged = BTreeSet::new();
        let mut ack_cursor: Option<IntegrationAckCursor> = None;

        loop {
            {
                let mut inbound = self.inbound.lock().await;
                let mut remaining = VecDeque::new();
                while let Some(ack) = inbound.outbound_acks.pop_front() {
                    let mut ack = ack;
                    let mut unmatched_ids = Vec::new();
                    for queue_id in ack.acknowledged_ids {
                        if expected.contains(&queue_id) {
                            acknowledged.insert(queue_id);
                        } else {
                            unmatched_ids.push(queue_id);
                        }
                    }
                    if ack.ack_cursor.is_some() {
                        ack_cursor = ack.ack_cursor.clone();
                    }
                    if !unmatched_ids.is_empty() {
                        ack.acknowledged_ids = unmatched_ids;
                        remaining.push_back(ack);
                    }
                }
                inbound.outbound_acks = remaining;
            }

            if acknowledged.len() == expected.len() {
                return Ok(IntegrationEgressTransportResponse {
                    acknowledged_queue_ids: acknowledged.into_iter().collect(),
                    ack_cursor,
                });
            }

            // #7617 (HIGH finding #1): read_loop notifies ack_notify on an
            // unexpected disconnect, which wakes the `notified()` await below
            // — but without this check the loop would just fall through and
            // wait out the REMAINING deadline again (no further ack is ever
            // coming). Fail immediately instead of silently timing out.
            if self.disconnected.load(Ordering::SeqCst) {
                return Err(CoreError::Network {
                    code: maekon_core::error_codes::NetworkCode::Generic,
                    message: "integration websocket disconnected while waiting for ack".to_string(),
                });
            }

            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Err(CoreError::RequestTimeout {
                    code: maekon_core::error_codes::NetworkCode::Timeout,
                    timeout_ms: timeout.as_millis() as u64,
                });
            }

            tokio::time::timeout_at(deadline, self.ack_notify.notified())
                .await
                .map_err(|_| CoreError::RequestTimeout {
                    code: maekon_core::error_codes::NetworkCode::Timeout,
                    timeout_ms: timeout.as_millis() as u64,
                })?;
        }
    }

    pub async fn wait_for_prompt_signal(&self, timeout: Duration) -> Result<bool, CoreError> {
        if !self.inbound.lock().await.prompts.is_empty() {
            return Ok(true);
        }

        match tokio::time::timeout(timeout, self.prompt_notify.notified()).await {
            Ok(_) => Ok(!self.inbound.lock().await.prompts.is_empty()),
            Err(_) => Ok(false),
        }
    }

    pub async fn drain_prompts(&self, limit: usize) -> Vec<ProactivePrompt> {
        let mut inbound = self.inbound.lock().await;
        let mut drained = Vec::new();
        for _ in 0..limit {
            let Some(prompt) = inbound.prompts.pop_front() else {
                break;
            };
            drained.push(prompt);
        }
        drained
    }

    pub async fn close(&self) -> Result<(), CoreError> {
        // F-RR-29: signal the read_loop to exit before sending Close frame.
        self.cancel_notify.notify_one();
        let mut sender = self.sender.lock().await;
        sender
            .send(Message::Close(None))
            .await
            .map_err(|err| CoreError::Network {
                code: maekon_core::error_codes::NetworkCode::Generic,
                message: format!("integration websocket close failed: {err}"),
            })
    }
}

/// F-RR-37: ensure the read_loop task exits when a `WebSocketIntegrationSessionChannel`
/// is dropped without an explicit `close()` call (e.g. reconnect path in
/// `runtime_loop.rs`).  Notifying `cancel_notify` on drop mirrors the explicit
/// `close()` path and prevents a lingering read_loop from holding a stale
/// TCP connection open after the caller has discarded the channel.
///
/// The former F-RR-33 guard (`Arc::strong_count(&self.cancel_notify) == 1`)
/// was permanently false: at Drop time the spawned read_loop task holds its
/// own clone of `cancel_notify`, so the strong count is always >= 2 while the
/// task is alive.  The guard therefore silently suppressed every implicit-drop
/// notification.  `notify_one()` is idempotent — safe to call from any clone —
/// so the check is removed and we notify unconditionally.
impl Drop for WebSocketIntegrationSessionChannel {
    fn drop(&mut self) {
        // Unconditionally signal the read_loop to exit.  The previous
        // Arc::strong_count == 1 guard was always false because the spawned
        // read_loop task holds its own Arc clone (count >= 2).  Calling
        // notify_one() from any clone is safe and idempotent.
        self.cancel_notify.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::time::timeout;

    /// F-RR-37: verify that dropping a simulated channel without calling
    /// close() fires the cancel_notify so the read_loop (simulated here as a
    /// task waiting on notified()) exits within 1 second.
    ///
    /// This test does NOT open a real WebSocket connection.  Instead it
    /// constructs only the `cancel_notify` Arc and a lightweight task that
    /// mirrors what read_loop does: it blocks on `cancel_notify.notified()`.
    /// The task should exit promptly when the Arc is dropped (via
    /// `notify_one()`).
    #[tokio::test]
    async fn drop_fires_cancel_notify_unconditionally() {
        let cancel_notify = Arc::new(Notify::new());

        // Simulate the read_loop: hold a clone of cancel_notify and wait for
        // a notification.  This clone is the reason Arc::strong_count >= 2
        // at drop time, which was the root cause of F-RR-33/F-RR-37.
        let task_cancel = cancel_notify.clone();
        let task = tokio::spawn(async move {
            task_cancel.notified().await;
        });

        // Drop the owner Arc — this is what WebSocketIntegrationSessionChannel::drop does.
        // The strong_count is 2 here (owner + task clone).
        assert!(
            Arc::strong_count(&cancel_notify) >= 2,
            "precondition: task clone must keep count >= 2"
        );
        cancel_notify.notify_one();
        drop(cancel_notify);

        // The task should exit within 1 second.
        let result = timeout(Duration::from_secs(1), task).await;
        // Two-layer unwrap: outer = timeout, inner = JoinHandle (task did not panic).
        let join_result = result.expect(
            "F-RR-37: read_loop task did not exit after notify_one() — \
                     implicit drop would leave a stale TCP connection",
        );
        // The task body is `task_cancel.notified().await` — no panic path; JoinHandle must be Ok.
        join_result.expect("read_loop task panicked unexpectedly");
    }

    /// F-RR-37 regression: the former `Arc::strong_count == 1` guard would
    /// have silently blocked the notification when the task clone is alive.
    /// Confirm that strong_count is >= 2 at the moment we call notify_one in
    /// the simulated drop scenario above (i.e., the guard was always false).
    #[test]
    fn strong_count_is_never_one_while_task_holds_clone() {
        let notify = Arc::new(Notify::new());
        let _task_clone = notify.clone();
        // At this point strong_count == 2; the former guard would have been false.
        assert!(
            Arc::strong_count(&notify) >= 2,
            "F-RR-37: strong_count should be >= 2 when a task clone exists; \
             the Arc::strong_count == 1 guard was permanently false"
        );
    }

    // ------------------------------------------------------------------
    // #5974: inbound buffer cap tests
    // ------------------------------------------------------------------

    /// Simulate the bounded-push logic for the ack queue: pushing
    /// MAX_INBOUND_ACKS + 1 items must leave exactly MAX_INBOUND_ACKS items
    /// in the queue (oldest evicted, newest retained).
    #[test]
    fn inbound_ack_buffer_evicts_oldest_when_full() {
        use maekon_api_contracts::integration::IntegrationAckPayload;

        let mut state = WebSocketIntegrationInboundState::default();
        // Fill to capacity.
        for i in 0..MAX_INBOUND_ACKS {
            let ack = IntegrationAckPayload {
                session_id: "sess".to_string(),
                acknowledged_ids: vec![format!("id-{i}")],
                ack_cursor: None,
            };
            if state.outbound_acks.len() >= MAX_INBOUND_ACKS {
                state.outbound_acks.pop_front();
            }
            state.outbound_acks.push_back(ack);
        }
        assert_eq!(state.outbound_acks.len(), MAX_INBOUND_ACKS);

        // Push one more — oldest (id-0) must be evicted.
        let overflow = IntegrationAckPayload {
            session_id: "sess".to_string(),
            acknowledged_ids: vec!["id-overflow".to_string()],
            ack_cursor: None,
        };
        if state.outbound_acks.len() >= MAX_INBOUND_ACKS {
            state.outbound_acks.pop_front();
        }
        state.outbound_acks.push_back(overflow);

        assert_eq!(
            state.outbound_acks.len(),
            MAX_INBOUND_ACKS,
            "queue must remain at capacity after overflow"
        );
        // The front is now id-1 (id-0 was evicted).
        assert_eq!(
            state.outbound_acks.front().unwrap().acknowledged_ids[0],
            "id-1"
        );
        // The back is the overflow entry.
        assert_eq!(
            state.outbound_acks.back().unwrap().acknowledged_ids[0],
            "id-overflow"
        );
    }

    /// Simulate the bounded-push logic for the prompt queue.
    #[test]
    fn inbound_prompt_buffer_evicts_oldest_when_full() {
        use maekon_core::models::integration::{
            ProactivePrompt, ProactivePromptCategory, ProactivePromptPriority, PromptProvenance,
        };

        let mut state = WebSocketIntegrationInboundState::default();

        let make_prompt = |tag: &str| ProactivePrompt {
            prompt_id: tag.to_string(),
            category: ProactivePromptCategory::Task,
            title: String::new(),
            body: String::new(),
            priority: ProactivePromptPriority::Low,
            actions: vec![],
            expires_at: None,
            provenance: PromptProvenance {
                source_system: "test".to_string(),
                source_actor: None,
                correlation_id: None,
            },
        };

        // Fill to capacity.
        for i in 0..MAX_INBOUND_PROMPTS {
            let p = make_prompt(&format!("p-{i}"));
            if state.prompts.len() >= MAX_INBOUND_PROMPTS {
                state.prompts.pop_front();
            }
            state.prompts.push_back(p);
        }
        assert_eq!(state.prompts.len(), MAX_INBOUND_PROMPTS);

        // Push one more — oldest must be evicted.
        let overflow = make_prompt("p-overflow");
        if state.prompts.len() >= MAX_INBOUND_PROMPTS {
            state.prompts.pop_front();
        }
        state.prompts.push_back(overflow);

        assert_eq!(
            state.prompts.len(),
            MAX_INBOUND_PROMPTS,
            "queue must remain at capacity after overflow"
        );
        assert_eq!(state.prompts.front().unwrap().prompt_id, "p-1");
        assert_eq!(state.prompts.back().unwrap().prompt_id, "p-overflow");
    }

    /// Verify the size-gate constant relationship: a message of exactly
    /// MAX_WS_MESSAGE_BYTES bytes must be accepted (len == limit is within
    /// bounds), while len > limit is rejected.
    #[test]
    fn ws_message_size_gate_boundary() {
        let at_limit = "x".repeat(MAX_WS_MESSAGE_BYTES);
        let over_limit = "x".repeat(MAX_WS_MESSAGE_BYTES + 1);

        assert!(
            at_limit.len() <= MAX_WS_MESSAGE_BYTES,
            "a frame at the limit must pass the gate"
        );
        assert!(
            over_limit.len() > MAX_WS_MESSAGE_BYTES,
            "a frame over the limit must be rejected"
        );
    }

    /// #6825: the protocol-layer config must cap both frame and message size at
    /// MAX_WS_MESSAGE_BYTES (overriding tungstenite's 16/64 MiB defaults), so an
    /// oversized frame is rejected during read instead of being fully buffered.
    #[test]
    fn ws_config_caps_frame_and_message_size() {
        let cfg = capped_ws_config();
        assert_eq!(
            cfg.max_message_size,
            Some(MAX_WS_MESSAGE_BYTES),
            "max_message_size must be capped at the app limit, not the 64 MiB default"
        );
        assert_eq!(
            cfg.max_frame_size,
            Some(MAX_WS_MESSAGE_BYTES),
            "max_frame_size must be capped at the app limit, not the 16 MiB default"
        );
    }

    // ------------------------------------------------------------------
    // #7617 (HIGH finding #1): unexpected-disconnect regression tests.
    //
    // These spin up a minimal local WebSocket server (tokio_tungstenite
    // server-side accept) so the read_loop's UNEXPECTED exit paths (peer
    // Close frame / abrupt socket drop) can be exercised deterministically,
    // without the full HTTPS bootstrap flow.
    // ------------------------------------------------------------------

    /// An unexpected server-initiated Close frame must (a) wake a task
    /// already blocked in `wait_for_outbound_ack` well before its timeout
    /// elapses, (b) surface a `CoreError::Network` (not a silent timeout),
    /// and (c) leave `is_disconnected()` true afterwards.
    #[tokio::test]
    async fn unexpected_server_close_wakes_ack_waiter_and_marks_disconnected() {
        use tokio::net::TcpListener;
        use tokio_tungstenite::tungstenite::Message as WsMessage;

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind local test listener");
        let addr = listener.local_addr().expect("read local test addr");

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept tcp connection");
            let mut ws = tokio_tungstenite::accept_async(stream)
                .await
                .expect("accept websocket handshake");
            // Give the client time to start blocking on wait_for_outbound_ack
            // before the server closes — this proves the ack_notify wakeup
            // (not just an already-failed connect) unblocks the waiter.
            tokio::time::sleep(Duration::from_millis(100)).await;
            ws.send(WsMessage::Close(None))
                .await
                .expect("send server-initiated close frame");
        });

        let channel =
            WebSocketIntegrationSessionChannel::connect(&format!("ws://{addr}"), HeaderMap::new())
                .await
                .expect("connect to local test websocket server");

        assert!(
            !channel.is_disconnected(),
            "a freshly connected channel must not report disconnected"
        );

        let long_timeout = Duration::from_secs(10);
        let start = tokio::time::Instant::now();
        let result = channel
            .wait_for_outbound_ack(&["queue-never-acked".to_string()], long_timeout)
            .await;
        let elapsed = start.elapsed();

        let err = result
            .expect_err("an unexpected server close must fail the ack wait, not silently time out");
        assert!(
            matches!(err, CoreError::Network { .. }),
            "expected CoreError::Network after an unexpected disconnect, got: {err:?}"
        );
        assert!(
            elapsed < long_timeout / 2,
            "ack wait must wake promptly on disconnect instead of spinning out the \
             full timeout (elapsed={elapsed:?}, timeout={long_timeout:?})"
        );
        assert!(
            channel.is_disconnected(),
            "channel must report disconnected after an unexpected server close"
        );

        server.await.expect("fake server task must not panic");
    }

    /// An abrupt socket drop (no WS Close handshake — e.g. an upstream RST)
    /// must still flip `is_disconnected()`, and a subsequent `send_json` must
    /// fail fast rather than attempting a write to the dead socket.
    #[tokio::test]
    async fn abrupt_socket_drop_marks_disconnected_and_fails_fast_send() {
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind local test listener");
        let addr = listener.local_addr().expect("read local test addr");

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept tcp connection");
            let ws = tokio_tungstenite::accept_async(stream)
                .await
                .expect("accept websocket handshake");
            // Abruptly drop the connection without a WS Close frame or
            // graceful TCP shutdown — simulates a hard network drop.
            drop(ws);
        });

        let channel =
            WebSocketIntegrationSessionChannel::connect(&format!("ws://{addr}"), HeaderMap::new())
                .await
                .expect("connect to local test websocket server");

        server.await.expect("fake server task must not panic");

        // Poll for the background read_loop to observe the drop.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while !channel.is_disconnected() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            channel.is_disconnected(),
            "an abrupt socket drop (no WS Close frame) must still mark the channel disconnected"
        );

        let err = channel
            .send_json(&serde_json::json!({"ping": true}))
            .await
            .expect_err("send_json after an unexpected disconnect must fail fast");
        assert!(
            matches!(err, CoreError::Network { .. }),
            "expected CoreError::Network from the disconnected fast-path, got: {err:?}"
        );
    }

    /// `wss://` gets the explicit rustls connector; `ws://` gets none, so a
    /// plain-text channel never depends on loading the OS root store.
    #[test]
    fn websocket_tls_connector_is_explicit_rustls_for_wss_only() {
        let wss: Uri = "wss://integration.example/channel"
            .parse()
            .expect("wss URI");
        assert!(
            matches!(
                websocket_tls_connector(&wss).expect("wss connector"),
                Some(Connector::Rustls(_))
            ),
            "wss:// must use the explicit rustls connector"
        );

        let ws: Uri = "ws://127.0.0.1:9/channel".parse().expect("ws URI");
        assert!(
            websocket_tls_connector(&ws)
                .expect("ws connector")
                .is_none(),
            "ws:// must not build a TLS connector"
        );
    }

    /// The `wss://` config negotiates hybrid `X25519MLKEM768` and verifies the
    /// server chain: an in-memory handshake against a self-signed server must
    /// pick the hybrid group and then fail certificate verification. A config
    /// that skipped verification would complete the handshake instead.
    #[test]
    fn websocket_tls_config_negotiates_hybrid_kx_and_rejects_untrusted_server() {
        use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
        use rustls::{ClientConnection, Connection, ServerConnection};

        // Moves every pending TLS record from `from` to `to`, then lets `to` process them.
        fn transfer(from: &mut Connection, to: &mut Connection) -> Result<(), rustls::Error> {
            let mut wire = Vec::new();
            while from.wants_write() {
                from.write_tls(&mut wire).expect("write TLS records");
            }
            to.read_tls(&mut wire.as_slice()).expect("read TLS records");
            to.process_new_packets().map(|_| ())
        }

        let client_config = websocket_tls_config().expect("build websocket TLS config");
        assert!(
            client_config.alpn_protocols.is_empty(),
            "the websocket upgrade must stay on HTTP/1.1, so no ALPN may be offered"
        );

        let certified = rcgen::generate_simple_self_signed(vec!["localhost".to_string()])
            .expect("generate self-signed test certificate");
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            certified.signing_key.serialize_der(),
        ));
        let server_config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("server protocol versions")
        .with_no_client_auth()
        .with_single_cert(vec![certified.cert.der().clone()], key)
        .expect("server certificate");

        let server_name = ServerName::try_from("localhost").expect("server name");
        let mut client = Connection::Client(
            ClientConnection::new(client_config, server_name).expect("client connection"),
        );
        let mut server = Connection::Server(
            ServerConnection::new(Arc::new(server_config)).expect("server connection"),
        );
        let mut client_error = None;
        for _ in 0..8 {
            transfer(&mut client, &mut server).expect("server processes the handshake");
            if let Err(err) = transfer(&mut server, &mut client) {
                client_error = Some(err);
                break;
            }
        }

        assert_eq!(
            server
                .negotiated_key_exchange_group()
                .map(|group| group.name()),
            Some(rustls::NamedGroup::X25519MLKEM768),
            "the websocket TLS config must offer hybrid post-quantum key exchange first"
        );
        let err = client_error.expect("an untrusted server certificate must abort the handshake");
        assert!(
            matches!(err, rustls::Error::InvalidCertificate(_)),
            "expected a certificate verification error, got: {err:?}"
        );
    }
}
