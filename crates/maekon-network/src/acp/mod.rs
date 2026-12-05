//! Agent Client Protocol (ACP) JSON-RPC 2.0 stdio transport (ADR-036, #14116).
//!
//! ACP CLI servers (such as Antigravity `agy acp --stdio`) speak strict
//! JSON-RPC 2.0 over newline-delimited JSON (JSONL) on stdio:
//! - Every outbound and inbound frame carries `"jsonrpc": "2.0"`.
//! - Request and response identifiers may be either integers or strings
//!   (observed inbound `session/request_permission` requests emit string IDs
//!   such as `"1"`).
//! - Subprocesses are spawned via [`crate::process_tree::ManagedChild`] so
//!   Unix process groups and Windows Job Objects reap both the child and any
//!   grandchild processes on drop.

pub mod codec;
pub mod discovery;
pub mod session;
pub mod transport;

pub use codec::{
    encode_notification, encode_request, encode_response, parse_incoming, AcpIncomingMessage,
    AcpRpcError, RpcId, JSONRPC_VERSION, MAX_ACP_LINE_BYTES,
};
pub use discovery::{
    discover_acp_surface, discover_acp_surface_transport, parse_acp_surface_discovery,
};
pub use session::{
    map_acp_transport_error, AcpSession, AcpSessionConfig, AcpSessionMetadata,
    DEFAULT_TURN_IDLE_TIMEOUT,
};
pub use transport::{
    initialize, AcpClient, AcpClientInfo, AcpInboundRequest, AcpNotification, AcpProcess,
    AcpServerInfo, AcpTransportError, DEFAULT_PROTOCOL_VERSION,
};
