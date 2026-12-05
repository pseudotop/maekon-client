//! `AcpSession` (ADR-036, #14124) — `ConversationSession` backed by an Agent
//! Client Protocol (ACP) JSON-RPC 2.0 stdio subprocess (`agy acp --stdio`).
//!
//! Lifecycle:
//! 1. Spawn subprocess via [`AcpProcess`] (Unix PGID / Windows Job Object) and
//!    complete the `initialize` handshake.
//! 2. Open an ACP session via `session/new` (`cwd`, `mcpServers: []`) and apply
//!    optional `session/set_config_option` overrides (`model`, `mode`,
//!    `thought_level`).
//! 3. Spawn a background fail-closed permission loop answering inbound
//!    `session/request_permission` requests while preserving integer or string
//!    [`RpcId`] values and never auto-selecting `allow_always`.
//! 4. Per turn, drain stale prior notifications (`#6195`), issue
//!    `session/prompt` concurrently while streaming `session/update` events
//!    (`Thinking`, `Text`, render-safe `ToolUse`, `usage_update`) bounded by
//!    [`DEFAULT_TURN_IDLE_TIMEOUT`], and emit a terminal `Result`.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use async_stream::stream;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use tokio::process::Command;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::Mutex as AsyncMutex;

use maekon_core::acp_approval::{decide_acp_permission, fail_closed_outcome};
use maekon_core::codex_approval::CodexApprovalDecider;
use maekon_core::error::CoreError;
use maekon_core::error_codes::{AuthCode, NetworkCode, ValidationCode};
use maekon_core::models::ai_session::{
    Attachment, ConversationSessionInfo, OutboundMessage, SessionMessage, SessionState,
    SessionTransport, TokenUsage, ToolUseStatus,
};
use maekon_core::ports::conversation_session::{ConversationSession, ResponseStream};

use crate::mutex_ext::lock_or_recover;

use super::codec::AcpRpcError;
use super::transport::{
    AcpClientInfo, AcpInboundRequest, AcpNotification, AcpProcess, AcpServerInfo, AcpTransportError,
};

/// Default per-turn idle ceiling between ACP `session/update` notifications
/// before `session/cancel` is sent and the turn terminates (matches Codex `#8057`).
pub const DEFAULT_TURN_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

const DEFAULT_SESSION_REQUEST_TIMEOUT: Duration = Duration::from_secs(300);
const DEFAULT_RATE_LIMIT_RETRY_AFTER_SECS: u64 = 60;
const SESSION_CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

/// Parameters passed when opening an ACP conversation session.
#[derive(Debug, Clone)]
pub struct AcpSessionConfig {
    pub cwd: String,
    pub model: Option<String>,
    pub mode: Option<String>,
    pub thought_level: Option<String>,
    pub provider_name: String,
}

/// Parsed metadata returned by ACP `session/new`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpSessionMetadata {
    pub session_id: String,
    pub current_model_id: Option<String>,
    pub current_mode_id: Option<String>,
    pub raw: serde_json::Value,
}

/// Map an ACP transport or JSON-RPC failure onto the canonical `CoreError`
/// wire taxonomy. 429 / quota failures classify explicitly as
/// [`CoreError::RateLimit`] without silent re-routing (ADR-036).
pub fn map_acp_transport_error(err: AcpTransportError) -> CoreError {
    match err {
        AcpTransportError::Timeout { timeout_ms } => CoreError::RequestTimeout {
            code: NetworkCode::Timeout,
            timeout_ms,
        },
        AcpTransportError::Rpc(rpc) => {
            if is_rate_limit_rpc_error(&rpc) {
                CoreError::RateLimit {
                    code: NetworkCode::RateLimit,
                    retry_after_secs: extract_retry_after_secs(&rpc)
                        .unwrap_or(DEFAULT_RATE_LIMIT_RETRY_AFTER_SECS),
                }
            } else if is_auth_rpc_error(&rpc) {
                CoreError::Auth {
                    code: AuthCode::Failed,
                    message: format!("ACP authentication error {}: {}", rpc.code, rpc.message),
                }
            } else {
                CoreError::Network {
                    code: NetworkCode::Generic,
                    message: format!("ACP rpc error {}: {}", rpc.code, rpc.message),
                }
            }
        }
        AcpTransportError::Closed(msg) | AcpTransportError::Io(msg) => CoreError::Network {
            code: NetworkCode::Generic,
            message: format!("ACP transport: {msg}"),
        },
    }
}

const RATE_LIMIT_ERROR_MARKERS: [&str; 5] = [
    "429",
    "rate limit",
    "rate_limit",
    "quota",
    "resource_exhausted",
];

const AUTH_ERROR_MARKERS: [&str; 5] = [
    "unauthenticated",
    "authentication required",
    "not authenticated",
    "unauthorized",
    "login required",
];

fn is_rate_limit_rpc_error(rpc: &AcpRpcError) -> bool {
    if matches!(rpc.code, 429 | -32029) {
        return true;
    }
    let lower = rpc.message.to_ascii_lowercase();
    RATE_LIMIT_ERROR_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

fn is_auth_rpc_error(rpc: &AcpRpcError) -> bool {
    let lower = rpc.message.to_ascii_lowercase();
    AUTH_ERROR_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

fn extract_retry_after_secs(rpc: &AcpRpcError) -> Option<u64> {
    let data = rpc.data.as_ref()?;
    data.get("retryAfterSecs")
        .or_else(|| data.get("retry_after_secs"))
        .or_else(|| data.get("retryAfter"))
        .and_then(serde_json::Value::as_u64)
}

fn parse_acp_usage(value: &serde_json::Value) -> Option<TokenUsage> {
    let usage = value.get("usage").unwrap_or(value);
    let count = |camel: &str, snake: &str| -> Option<u64> {
        usage
            .get(camel)
            .or_else(|| usage.get(snake))
            .and_then(serde_json::Value::as_u64)
    };
    let input_tokens = count("inputTokens", "input_tokens");
    let output_tokens = count("outputTokens", "output_tokens");
    if input_tokens.is_none() && output_tokens.is_none() {
        return None;
    }
    Some(TokenUsage {
        input_tokens: input_tokens.unwrap_or(0),
        output_tokens: output_tokens.unwrap_or(0),
    })
}

fn supports_image_prompts(server_info: &AcpServerInfo) -> bool {
    server_info
        .agent_capabilities
        .get("promptCapabilities")
        .and_then(|caps| caps.get("image"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

fn build_prompt_blocks(message: &SessionMessage, supports_image: bool) -> Vec<serde_json::Value> {
    let mut blocks = vec![serde_json::json!({
        "type": "text",
        "text": message.content,
    })];
    if supports_image {
        for attachment in &message.attachments {
            if let Attachment::Image {
                mime,
                data: Some(data),
                ..
            } = attachment
            {
                blocks.push(serde_json::json!({
                    "type": "image",
                    "mimeType": mime,
                    "data": data,
                }));
            }
        }
    }
    blocks
}

fn map_session_update(
    params: &serde_json::Value,
    accumulated: &mut String,
    latest_usage: &mut Option<TokenUsage>,
) -> Option<OutboundMessage> {
    let update = params.get("update").unwrap_or(params);
    let kind = update
        .get("sessionUpdate")
        .and_then(serde_json::Value::as_str)?;

    match kind {
        "agent_thought_chunk" => {
            let text = update
                .get("content")
                .and_then(|c| c.get("text"))
                .and_then(serde_json::Value::as_str)?;
            Some(OutboundMessage::Thinking {
                content: text.to_string(),
                done: false,
            })
        }
        "agent_message_chunk" => {
            let text = update
                .get("content")
                .and_then(|c| c.get("text"))
                .and_then(serde_json::Value::as_str)?;
            accumulated.push_str(text);
            Some(OutboundMessage::Text {
                content: text.to_string(),
                done: false,
            })
        }
        "tool_call" | "tool_call_update" => {
            let tool = update
                .get("title")
                .or_else(|| update.get("kind"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("tool")
                .to_string();
            let status = match update.get("status").and_then(serde_json::Value::as_str) {
                Some("completed") => ToolUseStatus::Completed,
                Some("failed" | "error") => ToolUseStatus::Failed,
                _ => ToolUseStatus::Started,
            };
            // Render-safe summary only: never forward raw file contents or
            // tool input/output payloads into chat UI events.
            Some(OutboundMessage::ToolUse {
                tool,
                input: None,
                status,
                result: None,
            })
        }
        "usage_update" => {
            if let Some(usage) = parse_acp_usage(update) {
                *latest_usage = Some(usage);
            }
            None
        }
        other => {
            tracing::debug!(session_update = other, "ignoring unrecognized ACP update");
            None
        }
    }
}

fn parse_session_metadata(result: &serde_json::Value) -> Result<AcpSessionMetadata, CoreError> {
    let session_id = result
        .get("sessionId")
        .or_else(|| result.get("session_id"))
        .and_then(serde_json::Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .ok_or_else(|| CoreError::Network {
            code: NetworkCode::Generic,
            message: "ACP session/new response did not include sessionId".to_string(),
        })?;
    let current_model_id = result
        .get("models")
        .and_then(|m| m.get("currentModelId"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    let current_mode_id = result
        .get("modes")
        .and_then(|m| m.get("currentModeId"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);

    Ok(AcpSessionMetadata {
        session_id,
        current_model_id,
        current_mode_id,
        raw: result.clone(),
    })
}

struct TurnInFlightGuard {
    flag: Arc<AtomicBool>,
}

impl TurnInFlightGuard {
    fn acquire(flag: Arc<AtomicBool>) -> Self {
        flag.store(true, Ordering::SeqCst);
        Self { flag }
    }
}

impl Drop for TurnInFlightGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::SeqCst);
    }
}

/// Conversation session backed by a long-lived ACP stdio subprocess.
pub struct AcpSession {
    process: Arc<AcpProcess>,
    metadata: AcpSessionMetadata,
    provider_name: String,
    model: String,
    created_at: DateTime<Utc>,
    last_active: StdMutex<DateTime<Utc>>,
    turn_count: AtomicU32,
    state: StdMutex<SessionState>,
    turn_in_flight: Arc<AtomicBool>,
    notifications: Arc<AsyncMutex<UnboundedReceiver<AcpNotification>>>,
    turn_idle_timeout: Duration,
    approval_task: StdMutex<Option<tokio::task::JoinHandle<()>>>,
}

impl AcpSession {
    /// Spawn an ACP subprocess, run `initialize` and `session/new`, apply
    /// optional config overrides, and wire the fail-closed permission loop.
    ///
    /// # Errors
    /// Returns [`CoreError`] on spawn, handshake, or `session/new` failure.
    pub async fn connect_with_approval(
        command: Command,
        client_info: &AcpClientInfo,
        config: AcpSessionConfig,
        decider: Option<Arc<CodexApprovalDecider>>,
    ) -> Result<Self, CoreError> {
        Self::connect_with_timeout_and_approval(
            command,
            client_info,
            config,
            DEFAULT_SESSION_REQUEST_TIMEOUT,
            decider,
        )
        .await
    }

    /// Connect with an explicit per-request RPC timeout (used by integration
    /// tests so broken transport states fail fast).
    ///
    /// # Errors
    /// Returns [`CoreError`] on spawn, handshake, timeout, or `session/new` failure.
    pub async fn connect_with_timeout_and_approval(
        command: Command,
        client_info: &AcpClientInfo,
        config: AcpSessionConfig,
        request_timeout: Duration,
        decider: Option<Arc<CodexApprovalDecider>>,
    ) -> Result<Self, CoreError> {
        let (process, notifications, inbound_requests) =
            AcpProcess::connect_with_timeout(command, client_info, request_timeout)
                .await
                .map_err(map_acp_transport_error)?;

        let new_result = process
            .request(
                "session/new",
                serde_json::json!({
                    "cwd": config.cwd,
                    "mcpServers": [],
                }),
            )
            .await
            .map_err(map_acp_transport_error)?;

        let metadata = parse_session_metadata(&new_result)?;
        let session_id = metadata.session_id.clone();

        Self::apply_optional_config(&process, &session_id, "model", config.model.as_deref()).await;
        Self::apply_optional_config(&process, &session_id, "mode", config.mode.as_deref()).await;
        Self::apply_optional_config(
            &process,
            &session_id,
            "thought_level",
            config.thought_level.as_deref(),
        )
        .await;

        let model = config
            .model
            .or_else(|| metadata.current_model_id.clone())
            .unwrap_or_else(|| "acp-default".to_string());

        let process = Arc::new(process);
        let approval_task = Self::spawn_permission_task(process.clone(), inbound_requests, decider);

        Ok(Self {
            process,
            metadata,
            provider_name: config.provider_name,
            model,
            created_at: Utc::now(),
            last_active: StdMutex::new(Utc::now()),
            turn_count: AtomicU32::new(0),
            state: StdMutex::new(SessionState::Active),
            turn_in_flight: Arc::new(AtomicBool::new(false)),
            notifications: Arc::new(AsyncMutex::new(notifications)),
            turn_idle_timeout: DEFAULT_TURN_IDLE_TIMEOUT,
            approval_task: StdMutex::new(Some(approval_task)),
        })
    }

    async fn apply_optional_config(
        process: &AcpProcess,
        session_id: &str,
        config_id: &str,
        value: Option<&str>,
    ) {
        let Some(value) = value.map(str::trim).filter(|val| !val.is_empty()) else {
            return;
        };
        if let Err(err) = process
            .request(
                "session/set_config_option",
                serde_json::json!({
                    "sessionId": session_id,
                    "configId": config_id,
                    "value": value,
                }),
            )
            .await
        {
            tracing::warn!(
                session_id = %session_id,
                config_id,
                error = %err,
                "ACP session/set_config_option failed; keeping server default"
            );
        }
    }

    /// Override the per-turn notification idle timeout (defaults to
    /// [`DEFAULT_TURN_IDLE_TIMEOUT`]).
    #[must_use]
    pub fn with_turn_idle_timeout(mut self, timeout: Duration) -> Self {
        self.turn_idle_timeout = timeout;
        self
    }

    /// Parsed ACP `initialize` handshake metadata (inform-only).
    #[must_use]
    pub fn server_info(&self) -> &AcpServerInfo {
        self.process.server_info()
    }

    /// Parsed ACP `session/new` metadata (session ID, current model/mode, raw).
    #[must_use]
    pub fn metadata(&self) -> &AcpSessionMetadata {
        &self.metadata
    }

    fn spawn_permission_task(
        process: Arc<AcpProcess>,
        mut inbound_requests: UnboundedReceiver<AcpInboundRequest>,
        decider: Option<Arc<CodexApprovalDecider>>,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let next_correlation = AtomicU64::new(1);
            while let Some(req) = inbound_requests.recv().await {
                if req.method == "session/request_permission" {
                    let correlation_id = next_correlation.fetch_add(1, Ordering::Relaxed);
                    let outcome = match decider.as_deref() {
                        Some(decider) => {
                            decide_acp_permission(decider, correlation_id, &req.params).await
                        }
                        None => fail_closed_outcome(&req.params),
                    };
                    let payload = outcome.to_response_payload();
                    if let Err(err) = process.respond(&req.id, Ok(payload)).await {
                        tracing::warn!(
                            request_id = %req.id,
                            error = %err,
                            "failed to write ACP permission response (fail-closed)"
                        );
                    }
                } else {
                    let method_not_found = AcpRpcError {
                        code: -32601,
                        message: format!("Unsupported client method '{}'", req.method),
                        data: None,
                    };
                    if let Err(err) = process.respond(&req.id, Err(method_not_found)).await {
                        tracing::warn!(
                            request_id = %req.id,
                            method = %req.method,
                            error = %err,
                            "failed to reject unsupported ACP reverse request"
                        );
                    }
                }
            }
        })
    }
}

impl Drop for AcpSession {
    fn drop(&mut self) {
        if let Some(handle) =
            lock_or_recover(&self.approval_task, "acp_session.approval_task").take()
        {
            handle.abort();
        }
    }
}

#[async_trait]
impl ConversationSession for AcpSession {
    async fn send_message(&self, message: &SessionMessage) -> Result<ResponseStream, CoreError> {
        // Drain stale notifications from any abandoned prior turn (#6195).
        let mut guard = self.notifications.clone().lock_owned().await;
        while guard.try_recv().is_ok() {}

        self.turn_count.fetch_add(1, Ordering::Relaxed);
        *lock_or_recover(&self.last_active, "acp_session.last_active") = Utc::now();

        let prompt_blocks =
            build_prompt_blocks(message, supports_image_prompts(self.server_info()));
        let prompt_params = serde_json::json!({
            "sessionId": self.metadata.session_id,
            "prompt": prompt_blocks,
        });

        let process = self.process.clone();
        let session_id = self.metadata.session_id.clone();
        let turn_idle_timeout = self.turn_idle_timeout;
        let turn_in_flight = self.turn_in_flight.clone();

        let stream: ResponseStream = Box::pin(stream! {
            let _turn_guard = TurnInFlightGuard::acquire(turn_in_flight);
            let mut guard = guard;
            let mut accumulated = String::new();
            let mut latest_usage: Option<TokenUsage> = None;

            let prompt_fut = process.request("session/prompt", prompt_params);
            tokio::pin!(prompt_fut);
            let idle_sleep = tokio::time::sleep(turn_idle_timeout);
            tokio::pin!(idle_sleep);

            loop {
                tokio::select! {
                    biased;
                    maybe_note = guard.recv() => {
                        match maybe_note {
                            Some(note) => {
                                idle_sleep
                                    .as_mut()
                                    .reset(tokio::time::Instant::now() + turn_idle_timeout);
                                if note.method == "session/update" {
                                    if let Some(outbound) = map_session_update(
                                        &note.params,
                                        &mut accumulated,
                                        &mut latest_usage,
                                    ) {
                                        yield Ok(outbound);
                                    }
                                }
                            }
                            None => {
                                yield Err(CoreError::Network {
                                    code: NetworkCode::Generic,
                                    message: "ACP notification stream closed during turn".to_string(),
                                });
                                break;
                            }
                        }
                    }
                    prompt_res = &mut prompt_fut => {
                        while let Ok(note) = guard.try_recv() {
                            if note.method == "session/update" {
                                if let Some(outbound) = map_session_update(
                                    &note.params,
                                    &mut accumulated,
                                    &mut latest_usage,
                                ) {
                                    yield Ok(outbound);
                                }
                            }
                        }
                        match prompt_res {
                            Ok(result) => {
                                let usage = parse_acp_usage(&result).or(latest_usage);
                                yield Ok(OutboundMessage::Result {
                                    content: accumulated,
                                    done: true,
                                    usage,
                                });
                                break;
                            }
                            Err(err) => {
                                yield Err(map_acp_transport_error(err));
                                break;
                            }
                        }
                    }
                    () = &mut idle_sleep => {
                        let _ = process
                            .notify(
                                "session/cancel",
                                serde_json::json!({ "sessionId": session_id }),
                            )
                            .await;
                        yield Ok(OutboundMessage::Error {
                            code: "turn_timeout".to_string(),
                            message: format!(
                                "ACP turn produced no update for {}s",
                                turn_idle_timeout.as_secs()
                            ),
                            retryable: true,
                        });
                        break;
                    }
                }
            }
        });

        Ok(stream)
    }

    fn info(&self) -> ConversationSessionInfo {
        ConversationSessionInfo {
            session_id: self.metadata.session_id.clone(),
            provider_name: self.provider_name.clone(),
            model: self.model.clone(),
            state: *lock_or_recover(&self.state, "acp_session.state"),
            transport: SessionTransport::Subprocess,
            created_at: self.created_at,
            last_active: *lock_or_recover(&self.last_active, "acp_session.last_active"),
            turn_count: self.turn_count.load(Ordering::Relaxed),
            title: None,
        }
    }

    fn session_id(&self) -> &str {
        &self.metadata.session_id
    }

    fn provider_name(&self) -> &str {
        &self.provider_name
    }

    async fn terminate(&self) {
        *lock_or_recover(&self.state, "acp_session.state") = SessionState::Terminated;
        if let Some(handle) =
            lock_or_recover(&self.approval_task, "acp_session.approval_task").take()
        {
            handle.abort();
        }
        let _ = tokio::time::timeout(
            SESSION_CLOSE_TIMEOUT,
            self.process.request(
                "session/close",
                serde_json::json!({ "sessionId": self.metadata.session_id }),
            ),
        )
        .await;
    }

    fn can_self_heal_on_retry(&self) -> bool {
        false
    }

    fn is_external(&self) -> bool {
        true
    }

    async fn interrupt(&self) -> Result<(), CoreError> {
        if !self.turn_in_flight.load(Ordering::SeqCst) {
            return Err(CoreError::InvalidArguments {
                code: ValidationCode::InvalidArguments,
                message: "ACP session has no in-flight turn to cancel".to_string(),
            });
        }
        self.process
            .notify(
                "session/cancel",
                serde_json::json!({ "sessionId": self.metadata.session_id }),
            )
            .await
            .map_err(map_acp_transport_error)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use maekon_core::error::CoreError;
    use maekon_core::error_codes::{AuthCode, NetworkCode};
    use maekon_core::models::ai_session::{
        Attachment, MessageRole, OutboundMessage, SessionMessage, TokenUsage, ToolUseStatus,
    };

    use super::{
        build_prompt_blocks, map_acp_transport_error, map_session_update, parse_acp_usage,
        parse_session_metadata, supports_image_prompts, AcpRpcError, AcpServerInfo,
        AcpTransportError, DEFAULT_TURN_IDLE_TIMEOUT,
    };

    #[test]
    fn default_turn_idle_timeout_is_300_seconds() {
        assert_eq!(DEFAULT_TURN_IDLE_TIMEOUT, Duration::from_secs(300));
    }

    #[test]
    fn maps_rate_limit_auth_timeout_and_generic_acp_errors() {
        let rpc_err = |code, msg: &str, data| {
            map_acp_transport_error(AcpTransportError::Rpc(AcpRpcError {
                code,
                message: msg.to_string(),
                data,
            }))
        };
        assert!(matches!(
            rpc_err(
                429,
                "Too many requests",
                Some(serde_json::json!({ "retryAfterSecs": 15 }))
            ),
            CoreError::RateLimit {
                code: NetworkCode::RateLimit,
                retry_after_secs: 15
            }
        ));
        assert!(matches!(
            rpc_err(-32000, "RESOURCE_EXHAUSTED: quota exceeded", None),
            CoreError::RateLimit {
                code: NetworkCode::RateLimit,
                retry_after_secs: 60
            }
        ));
        assert!(matches!(
            rpc_err(-32000, "Authentication required", None),
            CoreError::Auth { code: AuthCode::Failed, ref message } if message.contains("Authentication required")
        ));
        assert!(matches!(
            map_acp_transport_error(AcpTransportError::Timeout { timeout_ms: 4200 }),
            CoreError::RequestTimeout {
                code: NetworkCode::Timeout,
                timeout_ms: 4200
            }
        ));
        assert!(matches!(
            rpc_err(-32601, "method not found", None),
            CoreError::Network { code: NetworkCode::Generic, ref message } if message.contains("-32601")
        ));
        assert!(matches!(
            map_acp_transport_error(AcpTransportError::Closed("eof".to_string())),
            CoreError::Network {
                code: NetworkCode::Generic,
                ..
            }
        ));
    }

    #[test]
    fn builds_prompt_blocks_respecting_image_capability() {
        let msg = SessionMessage {
            role: MessageRole::User,
            content: "Describe this".to_string(),
            attachments: vec![
                Attachment::Image {
                    mime: "image/png".to_string(),
                    path: None,
                    data: Some("Zm9v".to_string()),
                },
                Attachment::Image {
                    mime: "image/jpeg".to_string(),
                    path: Some("/tmp/x.jpg".to_string()),
                    data: None,
                },
            ],
            tools: None,
            context: None,
            response_format: None,
            screen_derived: false,
        };
        let with_images = build_prompt_blocks(&msg, true);
        assert_eq!(with_images.len(), 2);
        assert_eq!(with_images[1]["mimeType"], "image/png");
        assert_eq!(with_images[1]["data"], "Zm9v");
        assert_eq!(build_prompt_blocks(&msg, false).len(), 1);

        let caps_server = AcpServerInfo {
            protocol_version: Some(1),
            agent_name: None,
            agent_version: None,
            agent_capabilities: serde_json::json!({ "promptCapabilities": { "image": true } }),
            auth_methods: vec![],
            raw: serde_json::json!({}),
        };
        assert!(supports_image_prompts(&caps_server));
    }

    #[test]
    fn maps_session_updates_and_parses_usage_and_metadata() {
        let mut acc = String::new();
        let mut usage: Option<TokenUsage> = None;

        let thought = map_session_update(
            &serde_json::json!({"update":{"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"thinking..."}}}),
            &mut acc,
            &mut usage,
        );
        assert!(
            matches!(thought, Some(OutboundMessage::Thinking { content, done: false }) if content == "thinking...")
        );

        let text = map_session_update(
            &serde_json::json!({"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"answer"}}}),
            &mut acc,
            &mut usage,
        );
        assert!(
            matches!(text, Some(OutboundMessage::Text { content, done: false }) if content == "answer")
        );
        assert_eq!(acc, "answer");

        let started = map_session_update(
            &serde_json::json!({"update":{"sessionUpdate":"tool_call","title":"run_command","status":"in_progress"}}),
            &mut acc,
            &mut usage,
        );
        assert!(matches!(
            started,
            Some(OutboundMessage::ToolUse { tool, input: None, status: ToolUseStatus::Started, result: None }) if tool == "run_command"
        ));
        let done = map_session_update(
            &serde_json::json!({"update":{"sessionUpdate":"tool_call_update","kind":"execute","status":"completed"}}),
            &mut acc,
            &mut usage,
        );
        assert!(matches!(
            done,
            Some(OutboundMessage::ToolUse {
                status: ToolUseStatus::Completed,
                ..
            })
        ));
        let failed = map_session_update(
            &serde_json::json!({"update":{"sessionUpdate":"tool_call_update","title":"run_command","status":"failed"}}),
            &mut acc,
            &mut usage,
        );
        assert!(matches!(
            failed,
            Some(OutboundMessage::ToolUse {
                status: ToolUseStatus::Failed,
                ..
            })
        ));

        assert!(map_session_update(
            &serde_json::json!({"update":{"sessionUpdate":"usage_update","inputTokens":120,"outputTokens":45}}),
            &mut acc,
            &mut usage,
        )
        .is_none());
        let captured = usage.expect("usage_update must populate usage");
        assert_eq!((captured.input_tokens, captured.output_tokens), (120, 45));

        assert!(parse_acp_usage(&serde_json::json!({})).is_none());
        let only_in =
            parse_acp_usage(&serde_json::json!({ "input_tokens": 9 })).expect("input_tokens");
        assert_eq!((only_in.input_tokens, only_in.output_tokens), (9, 0));
        let only_out =
            parse_acp_usage(&serde_json::json!({ "output_tokens": 7 })).expect("output_tokens");
        assert_eq!((only_out.input_tokens, only_out.output_tokens), (0, 7));

        let meta = parse_session_metadata(&serde_json::json!({
            "sessionId": "sess_42",
            "models": { "currentModelId": "gemini-4-neon" },
            "modes": { "currentModeId": "default" }
        }))
        .expect("valid session/new metadata");
        assert_eq!(meta.session_id, "sess_42");
        assert_eq!(meta.current_model_id.as_deref(), Some("gemini-4-neon"));
        assert_eq!(meta.current_mode_id.as_deref(), Some("default"));
        let missing_id = parse_session_metadata(&serde_json::json!({ "sessionId": "" }))
            .expect_err("empty sessionId must fail");
        assert!(matches!(missing_id, CoreError::Network { .. }));
    }
}
