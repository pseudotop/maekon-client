//! Asynchronous JSON-RPC 2.0 ACP stdio client and managed subprocess lifecycle.

use std::collections::HashMap;
use std::fmt;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex};

use crate::mutex_ext::lock_or_recover;
use crate::process_tree::ManagedChild;

use super::codec::{
    encode_notification, encode_request, encode_response, parse_incoming, AcpIncomingMessage,
    AcpRpcError, RpcId, MAX_ACP_LINE_BYTES,
};

/// Default ACP protocol version advertised during `initialize`.
pub const DEFAULT_PROTOCOL_VERSION: u64 = 1;

const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// Unsolicited ACP notification received from the server (e.g. `session/update`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpNotification {
    pub method: String,
    pub params: serde_json::Value,
}

/// Server-to-client ACP request requiring a correlated client response
/// (e.g. `session/request_permission` with integer or string `id`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpInboundRequest {
    pub id: RpcId,
    pub method: String,
    pub params: serde_json::Value,
}

/// Failure modes of an ACP JSON-RPC 2.0 stdio transport call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpTransportError {
    /// The ACP server returned a JSON-RPC error object.
    Rpc(AcpRpcError),
    /// The stdio transport closed before delivering a response.
    Closed(String),
    /// No correlated response arrived before the per-request deadline.
    Timeout { timeout_ms: u64 },
    /// Underlying process spawn or pipe I/O failure.
    Io(String),
}

impl fmt::Display for AcpTransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rpc(err) => write!(f, "ACP JSON-RPC error {}: {}", err.code, err.message),
            Self::Closed(reason) => write!(f, "ACP transport closed: {reason}"),
            Self::Timeout { timeout_ms } => {
                write!(f, "ACP request timed out after {timeout_ms}ms")
            }
            Self::Io(reason) => write!(f, "ACP transport I/O error: {reason}"),
        }
    }
}

impl std::error::Error for AcpTransportError {}

type PendingMap =
    Arc<StdMutex<HashMap<RpcId, oneshot::Sender<Result<serde_json::Value, AcpRpcError>>>>>;

enum CappedLine {
    Line(String),
    Oversized,
    Eof,
}

async fn read_capped_line<R: AsyncBufRead + Unpin>(reader: &mut R) -> std::io::Result<CappedLine> {
    read_capped_line_with_limit(reader, MAX_ACP_LINE_BYTES).await
}

async fn read_capped_line_with_limit<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<CappedLine> {
    let mut line: Option<Vec<u8>> = Some(Vec::new());
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(match line {
                None => CappedLine::Oversized,
                Some(buf) if buf.is_empty() => CappedLine::Eof,
                Some(buf) => CappedLine::Line(String::from_utf8_lossy(&buf).into_owned()),
            });
        }
        let newline_pos = available.iter().position(|&b| b == b'\n');
        let chunk = match newline_pos {
            Some(pos) => &available[..pos],
            None => available,
        };
        if let Some(buf) = line.as_mut() {
            if buf.len() + chunk.len() <= max_bytes {
                buf.extend_from_slice(chunk);
            } else {
                line = None;
            }
        }
        let consume_len = match newline_pos {
            Some(pos) => pos + 1,
            None => available.len(),
        };
        reader.consume(consume_len);
        if newline_pos.is_some() {
            return Ok(match line {
                None => CappedLine::Oversized,
                Some(buf) => CappedLine::Line(String::from_utf8_lossy(&buf).into_owned()),
            });
        }
    }
}

/// Correlated JSON-RPC 2.0 stdio client for ACP servers.
pub struct AcpClient {
    next_id: AtomicI64,
    pending: PendingMap,
    closed: Arc<AtomicBool>,
    writer: AsyncMutex<Box<dyn AsyncWrite + Send + Unpin>>,
    request_timeout: Duration,
}

impl AcpClient {
    /// Wrap an ACP server's `reader` (stdout) and `writer` (stdin), spawning
    /// the background demultiplexer task for responses, notifications, and
    /// server-to-client requests.
    pub fn new<R, W>(
        reader: R,
        writer: W,
    ) -> (
        Self,
        mpsc::UnboundedReceiver<AcpNotification>,
        mpsc::UnboundedReceiver<AcpInboundRequest>,
    )
    where
        R: AsyncRead + Send + Unpin + 'static,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        let pending: PendingMap = Arc::new(StdMutex::new(HashMap::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let (notif_tx, notif_rx) = mpsc::unbounded_channel();
        let (request_tx, request_rx) = mpsc::unbounded_channel();

        let read_pending = pending.clone();
        let read_closed = closed.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(reader);
            loop {
                let line = match read_capped_line(&mut reader).await {
                    Ok(CappedLine::Line(line)) => line,
                    Ok(CappedLine::Oversized) => {
                        tracing::warn!(
                            cap_bytes = MAX_ACP_LINE_BYTES,
                            "ACP JSON-RPC line exceeds size limit, dropping"
                        );
                        continue;
                    }
                    Ok(CappedLine::Eof) | Err(_) => break,
                };
                if line.trim().is_empty() {
                    continue;
                }
                match parse_incoming(&line) {
                    Ok(AcpIncomingMessage::Response { id, outcome }) => {
                        if let Some(tx) = lock_or_recover(&read_pending, "acp.pending").remove(&id)
                        {
                            let _ = tx.send(outcome);
                        }
                    }
                    Ok(AcpIncomingMessage::Request { id, method, params }) => {
                        let _ = request_tx.send(AcpInboundRequest { id, method, params });
                    }
                    Ok(AcpIncomingMessage::Notification { method, params }) => {
                        let _ = notif_tx.send(AcpNotification { method, params });
                    }
                    Err(err) => tracing::warn!(error = %err, "ACP parse error"),
                }
            }
            read_closed.store(true, Ordering::SeqCst);
            lock_or_recover(&read_pending, "acp.pending").clear();
        });

        (
            Self {
                next_id: AtomicI64::new(1),
                pending,
                closed,
                writer: AsyncMutex::new(Box::new(writer)),
                request_timeout: DEFAULT_REQUEST_TIMEOUT,
            },
            notif_rx,
            request_rx,
        )
    }

    /// Override the per-request timeout (default 120 seconds).
    #[must_use]
    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// Whether the underlying read loop has reached EOF or I/O failure.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Send an ACP JSON-RPC 2.0 request and await its correlated response.
    ///
    /// # Errors
    /// Returns [`AcpTransportError`] on closed pipe, I/O error, timeout, or
    /// JSON-RPC error response.
    pub async fn request(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, AcpTransportError> {
        if self.is_closed() {
            return Err(AcpTransportError::Closed(
                "ACP transport already closed".to_string(),
            ));
        }
        let id = RpcId::Int(self.next_id.fetch_add(1, Ordering::Relaxed));
        let (tx, rx) = oneshot::channel();
        lock_or_recover(&self.pending, "acp.pending").insert(id.clone(), tx);

        if self.is_closed() {
            lock_or_recover(&self.pending, "acp.pending").remove(&id);
            return Err(AcpTransportError::Closed(
                "ACP transport closed while sending".to_string(),
            ));
        }

        let line = encode_request(&id, method, &params);
        if let Err(err) = self.write_line(&line).await {
            lock_or_recover(&self.pending, "acp.pending").remove(&id);
            return Err(err);
        }

        match tokio::time::timeout(self.request_timeout, rx).await {
            Ok(Ok(Ok(value))) => Ok(value),
            Ok(Ok(Err(rpc))) => Err(AcpTransportError::Rpc(rpc)),
            Ok(Err(_)) => Err(AcpTransportError::Closed(
                "ACP transport closed before responding".to_string(),
            )),
            Err(_elapsed) => {
                lock_or_recover(&self.pending, "acp.pending").remove(&id);
                Err(AcpTransportError::Timeout {
                    timeout_ms: self.request_timeout.as_millis() as u64,
                })
            }
        }
    }

    /// Send a fire-and-forget ACP JSON-RPC 2.0 notification.
    ///
    /// # Errors
    /// Returns [`AcpTransportError`] if the transport is closed or writing fails.
    pub async fn notify(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<(), AcpTransportError> {
        if self.is_closed() {
            return Err(AcpTransportError::Closed(
                "ACP transport already closed".to_string(),
            ));
        }
        let line = encode_notification(method, &params);
        self.write_line(&line).await
    }

    /// Send a correlated JSON-RPC 2.0 response to an inbound server-to-client
    /// request (supporting both integer and string [`RpcId`] values).
    ///
    /// # Errors
    /// Returns [`AcpTransportError`] if the transport is closed or writing fails.
    pub async fn respond(
        &self,
        id: &RpcId,
        outcome: Result<serde_json::Value, AcpRpcError>,
    ) -> Result<(), AcpTransportError> {
        if self.is_closed() {
            return Err(AcpTransportError::Closed(
                "ACP transport already closed".to_string(),
            ));
        }
        let line = encode_response(id, outcome);
        self.write_line(&line).await
    }

    async fn write_line(&self, line: &str) -> Result<(), AcpTransportError> {
        let mut writer = self.writer.lock().await;
        writer
            .write_all(line.as_bytes())
            .await
            .map_err(|err| AcpTransportError::Io(err.to_string()))?;
        writer
            .flush()
            .await
            .map_err(|err| AcpTransportError::Io(err.to_string()))
    }
}

/// Identifies Maekon during the ACP `initialize` handshake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpClientInfo {
    pub name: String,
    pub title: String,
    pub version: String,
}

/// Parsed subset of the ACP `initialize` response, retaining `raw` for
/// forward compatibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpServerInfo {
    pub protocol_version: Option<u64>,
    pub agent_name: Option<String>,
    pub agent_version: Option<String>,
    pub agent_capabilities: serde_json::Value,
    pub auth_methods: Vec<serde_json::Value>,
    pub raw: serde_json::Value,
}

/// Execute the ACP `initialize` handshake and parse [`AcpServerInfo`].
///
/// Agent version fields are inform-only per ADR-036 (never gate sessions on
/// auto-updated CLI version strings).
///
/// # Errors
/// Returns [`AcpTransportError`] if the request fails or times out.
pub async fn initialize(
    client: &AcpClient,
    info: &AcpClientInfo,
) -> Result<AcpServerInfo, AcpTransportError> {
    let result = client
        .request(
            "initialize",
            serde_json::json!({
                "protocolVersion": DEFAULT_PROTOCOL_VERSION,
                "clientCapabilities": {},
                "clientInfo": {
                    "name": info.name,
                    "title": info.title,
                    "version": info.version,
                },
            }),
        )
        .await?;

    let protocol_version = result
        .get("protocolVersion")
        .and_then(serde_json::Value::as_u64);
    let agent_info = result.get("agentInfo");
    let agent_name = agent_info
        .and_then(|value| value.get("name"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    let agent_version = agent_info
        .and_then(|value| value.get("version"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    let agent_capabilities = result
        .get("agentCapabilities")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    let auth_methods = result
        .get("authMethods")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();

    Ok(AcpServerInfo {
        protocol_version,
        agent_name,
        agent_version,
        agent_capabilities,
        auth_methods,
        raw: result,
    })
}

/// Owns a spawned ACP stdio server subprocess, its [`AcpClient`] transport,
/// and the `initialize` handshake snapshot. Dropping terminates the entire
/// child process tree on both Unix and Windows.
pub struct AcpProcess {
    child: ManagedChild,
    client: AcpClient,
    server_info: AcpServerInfo,
    last_activity: StdMutex<tokio::time::Instant>,
}

impl AcpProcess {
    /// Spawn `command` with piped stdio, bind it to a process tree, and run
    /// the ACP `initialize` handshake with the default 120s timeout.
    ///
    /// # Errors
    /// Returns [`AcpTransportError`] on spawn, pipe setup, or handshake failure.
    pub async fn connect(
        command: Command,
        info: &AcpClientInfo,
    ) -> Result<
        (
            Self,
            mpsc::UnboundedReceiver<AcpNotification>,
            mpsc::UnboundedReceiver<AcpInboundRequest>,
        ),
        AcpTransportError,
    > {
        Self::connect_with_timeout(command, info, DEFAULT_REQUEST_TIMEOUT).await
    }

    /// Spawn `command` and run `initialize` with an explicit per-request timeout.
    ///
    /// # Errors
    /// Returns [`AcpTransportError`] on spawn, pipe setup, timeout, or RPC error.
    pub async fn connect_with_timeout(
        mut command: Command,
        info: &AcpClientInfo,
        request_timeout: Duration,
    ) -> Result<
        (
            Self,
            mpsc::UnboundedReceiver<AcpNotification>,
            mpsc::UnboundedReceiver<AcpInboundRequest>,
        ),
        AcpTransportError,
    > {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let mut child =
            ManagedChild::spawn(command).map_err(|err| AcpTransportError::Io(err.to_string()))?;
        let stdout = child
            .take_stdout()
            .ok_or_else(|| AcpTransportError::Io("ACP child stdout not captured".to_string()))?;
        let stdin = child
            .take_stdin()
            .ok_or_else(|| AcpTransportError::Io("ACP child stdin not captured".to_string()))?;

        let (client, notifications, inbound_requests) = AcpClient::new(stdout, stdin);
        let client = client.with_request_timeout(request_timeout);
        let server_info = initialize(&client, info).await?;

        Ok((
            Self {
                child,
                client,
                server_info,
                last_activity: StdMutex::new(tokio::time::Instant::now()),
            },
            notifications,
            inbound_requests,
        ))
    }

    /// Parsed ACP `initialize` response metadata.
    #[must_use]
    pub fn server_info(&self) -> &AcpServerInfo {
        &self.server_info
    }

    /// Duration elapsed since the last request, notification, or response.
    #[must_use]
    pub fn idle_for(&self) -> Duration {
        lock_or_recover(&self.last_activity, "acp.last_activity").elapsed()
    }

    /// OS PID of the direct ACP subprocess, if still running.
    #[must_use]
    pub fn child_id(&self) -> Option<u32> {
        self.child.id()
    }

    /// Send an ACP JSON-RPC 2.0 request and refresh the idle clock.
    ///
    /// # Errors
    /// Propagates [`AcpTransportError`] from [`AcpClient::request`].
    pub async fn request(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, AcpTransportError> {
        self.touch_activity();
        self.client.request(method, params).await
    }

    /// Send an ACP JSON-RPC 2.0 notification and refresh the idle clock.
    ///
    /// # Errors
    /// Propagates [`AcpTransportError`] from [`AcpClient::notify`].
    pub async fn notify(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<(), AcpTransportError> {
        self.touch_activity();
        self.client.notify(method, params).await
    }

    /// Reply to an inbound server-to-client request and refresh the idle clock.
    ///
    /// # Errors
    /// Propagates [`AcpTransportError`] from [`AcpClient::respond`].
    pub async fn respond(
        &self,
        id: &RpcId,
        outcome: Result<serde_json::Value, AcpRpcError>,
    ) -> Result<(), AcpTransportError> {
        self.touch_activity();
        self.client.respond(id, outcome).await
    }

    fn touch_activity(&self) {
        *lock_or_recover(&self.last_activity, "acp.last_activity") = tokio::time::Instant::now();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    use super::{
        read_capped_line, read_capped_line_with_limit, AcpClient, AcpTransportError, CappedLine,
        RpcId, MAX_ACP_LINE_BYTES,
    };

    #[tokio::test]
    async fn read_capped_line_with_limit_handles_multichunk_boundaries_and_eof() {
        // Use an 8-byte BufReader window with an 18-byte limit so every valid,
        // exact-boundary, and oversized line spans multiple fill_buf chunks.
        let payload = concat!(
            "abcd1234efgh12\n",         // 14 bytes (8 + 6): valid multi-chunk (< limit)
            "0123456789abcdefgh\n",     // 18 bytes (8 + 8 + 2): exact limit boundary
            "abcdefghijklmnopqrstuv\n", // 22 bytes (8 + 8 + 6): oversized multi-chunk
            "ok\n",                     // 2 bytes: valid resync after oversized drop
            "tail",                     // 4 bytes without newline: valid EOF line
        );
        let mut reader = BufReader::with_capacity(8, payload.as_bytes());

        match read_capped_line_with_limit(&mut reader, 18)
            .await
            .expect("valid multi-chunk line")
        {
            CappedLine::Line(line) => assert_eq!(line, "abcd1234efgh12"),
            other => panic!("expected Line, got {}", format_capped_variant(&other)),
        }
        match read_capped_line_with_limit(&mut reader, 18)
            .await
            .expect("exact-boundary line")
        {
            CappedLine::Line(line) => assert_eq!(line, "0123456789abcdefgh"),
            other => panic!(
                "expected exact-limit Line, got {}",
                format_capped_variant(&other)
            ),
        }
        match read_capped_line_with_limit(&mut reader, 18)
            .await
            .expect("oversized multi-chunk line")
        {
            CappedLine::Oversized => {}
            other => panic!("expected Oversized, got {}", format_capped_variant(&other)),
        }
        match read_capped_line_with_limit(&mut reader, 18)
            .await
            .expect("resynced line")
        {
            CappedLine::Line(line) => assert_eq!(line, "ok"),
            other => panic!(
                "expected resynced Line, got {}",
                format_capped_variant(&other)
            ),
        }
        match read_capped_line_with_limit(&mut reader, 18)
            .await
            .expect("trailing EOF line")
        {
            CappedLine::Line(line) => assert_eq!(line, "tail"),
            other => panic!(
                "expected trailing EOF Line, got {}",
                format_capped_variant(&other)
            ),
        }
        match read_capped_line_with_limit(&mut reader, 18)
            .await
            .expect("empty EOF")
        {
            CappedLine::Eof => {}
            other => panic!("expected Eof, got {}", format_capped_variant(&other)),
        }

        let oversized_eof = "0123456789abcdefghijklmno";
        let mut eof_reader = BufReader::with_capacity(8, oversized_eof.as_bytes());
        match read_capped_line_with_limit(&mut eof_reader, 18)
            .await
            .expect("oversized EOF line")
        {
            CappedLine::Oversized => {}
            other => panic!(
                "expected Oversized at EOF, got {}",
                format_capped_variant(&other)
            ),
        }
    }

    fn format_capped_variant(value: &CappedLine) -> &'static str {
        match value {
            CappedLine::Line(_) => "Line",
            CappedLine::Oversized => "Oversized",
            CappedLine::Eof => "Eof",
        }
    }

    #[tokio::test]
    async fn read_capped_line_drops_oversized_and_resyncs() {
        let oversized = format!("{}\n", "x".repeat(MAX_ACP_LINE_BYTES + 32));
        let payload = format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{}}}}\n{oversized}{{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{{}}}}\n");
        let bytes = payload.into_bytes();
        let mut reader = BufReader::new(bytes.as_slice());

        match read_capped_line(&mut reader).await.expect("first line") {
            CappedLine::Line(line) => assert!(line.contains("\"id\":1")),
            _ => panic!("expected first in-budget line"),
        }
        match read_capped_line(&mut reader).await.expect("oversized line") {
            CappedLine::Oversized => {}
            _ => panic!("expected oversized line to be dropped"),
        }
        match read_capped_line(&mut reader).await.expect("resynced line") {
            CappedLine::Line(line) => assert!(line.contains("\"id\":2")),
            _ => panic!("expected resynced line after oversized drop"),
        }
    }

    #[tokio::test]
    async fn client_demuxes_string_id_reverse_request_and_replies_with_jsonrpc_2() {
        let (server_to_client_w, server_to_client_r) = tokio::io::duplex(4096);
        let (client_to_server_w, client_to_server_r) = tokio::io::duplex(4096);
        let (client, mut notifs, mut inbound_reqs) =
            AcpClient::new(server_to_client_r, client_to_server_w);

        let mut server_out = server_to_client_w;
        server_out
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{\"update\":{\"sessionUpdate\":\"agent_message_chunk\"}}}\n",
            )
            .await
            .expect("write notification");
        server_out
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":\"1\",\"method\":\"session/request_permission\",\"params\":{\"sessionId\":\"s1\"}}\n",
            )
            .await
            .expect("write reverse request");

        let notif = tokio::time::timeout(Duration::from_secs(2), notifs.recv())
            .await
            .expect("notification must arrive before timeout")
            .expect("notification received");
        assert_eq!(notif.method, "session/update");

        let req = tokio::time::timeout(Duration::from_secs(2), inbound_reqs.recv())
            .await
            .expect("reverse request must arrive before timeout")
            .expect("reverse request received");
        assert_eq!(req.id, RpcId::Str("1".to_string()));
        assert_eq!(req.method, "session/request_permission");

        client
            .respond(
                &req.id,
                Ok(serde_json::json!({
                    "outcome": { "outcome": "selected", "optionId": "reject_once" }
                })),
            )
            .await
            .expect("respond must write JSON-RPC 2.0 reply");

        let mut server_in = BufReader::new(client_to_server_r);
        let mut reply_line = String::new();
        server_in
            .read_line(&mut reply_line)
            .await
            .expect("read reply");
        let parsed: serde_json::Value =
            serde_json::from_str(reply_line.trim()).expect("valid JSON reply");
        assert_eq!(parsed["jsonrpc"], "2.0");
        assert_eq!(parsed["id"], "1");
        assert_eq!(parsed["result"]["outcome"]["optionId"], "reject_once");
    }

    #[tokio::test]
    async fn client_times_out_when_server_never_replies() {
        let (_server_w, server_r) = tokio::io::duplex(1024);
        let (client_w, _client_r) = tokio::io::duplex(1024);
        let (client, _notifs, _reqs) = AcpClient::new(server_r, client_w);
        let client = client.with_request_timeout(Duration::from_millis(50));

        let err = client
            .request("initialize", serde_json::json!({}))
            .await
            .expect_err("stalled request must time out");
        match err {
            AcpTransportError::Timeout { timeout_ms } => assert_eq!(timeout_ms, 50),
            other => panic!("expected Timeout error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn client_sends_notifications_and_fails_closed_after_eof() {
        let (server_to_client_w, server_to_client_r) = tokio::io::duplex(4096);
        let (client_to_server_w, client_to_server_r) = tokio::io::duplex(4096);
        let (client, _notifs, _reqs) = AcpClient::new(server_to_client_r, client_to_server_w);
        assert!(!client.is_closed());

        client
            .notify("session/cancel", serde_json::json!({ "sessionId": "s1" }))
            .await
            .expect("notify must write JSON-RPC 2.0 line");

        let mut server_in = BufReader::new(client_to_server_r);
        let mut line = String::new();
        server_in.read_line(&mut line).await.expect("read notify");
        let parsed: serde_json::Value =
            serde_json::from_str(line.trim()).expect("valid JSON notification");
        assert_eq!(parsed["jsonrpc"], "2.0");
        assert_eq!(parsed["method"], "session/cancel");
        assert_eq!(parsed["params"]["sessionId"], "s1");

        drop(server_to_client_w);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while !client.is_closed() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(client.is_closed());

        let req_err = client
            .request("initialize", serde_json::json!({}))
            .await
            .expect_err("request after EOF must fail closed");
        assert!(matches!(req_err, AcpTransportError::Closed(_)));

        let notif_err = client
            .notify("session/cancel", serde_json::json!({}))
            .await
            .expect_err("notify after EOF must fail closed");
        assert!(matches!(notif_err, AcpTransportError::Closed(_)));

        let resp_err = client
            .respond(&RpcId::Int(1), Ok(serde_json::json!({})))
            .await
            .expect_err("respond after EOF must fail closed");
        assert!(matches!(resp_err, AcpTransportError::Closed(_)));
    }

    #[test]
    fn formats_all_transport_error_variants() {
        let rpc = AcpTransportError::Rpc(super::AcpRpcError {
            code: -32000,
            message: "auth required".to_string(),
            data: None,
        });
        assert!(rpc.to_string().contains("-32000"));
        assert!(rpc.to_string().contains("auth required"));

        let closed = AcpTransportError::Closed("eof".to_string());
        assert!(closed.to_string().contains("eof"));

        let timeout = AcpTransportError::Timeout { timeout_ms: 250 };
        assert!(timeout.to_string().contains("250ms"));

        let io = AcpTransportError::Io("broken pipe".to_string());
        assert!(io.to_string().contains("broken pipe"));
    }
}
