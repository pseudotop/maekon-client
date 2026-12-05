//! Strict JSON-RPC 2.0 JSONL framing codec for ACP stdio transports (ADR-036).

use std::fmt;

use serde::{Deserialize, Serialize};

/// Required JSON-RPC protocol version tag on every ACP wire frame.
pub const JSONRPC_VERSION: &str = "2.0";

/// Maximum accepted byte length for a single newline-delimited ACP frame.
/// Oversized lines are drained to the next newline and dropped to prevent OOM.
pub const MAX_ACP_LINE_BYTES: usize = 1024 * 1024;

/// JSON-RPC 2.0 request/response identifier.
///
/// ACP servers emit string identifiers on reverse requests such as
/// `session/request_permission` (`"id": "1"`) while clients typically emit
/// monotonically increasing integers.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RpcId {
    /// Signed 64-bit integer identifier.
    Int(i64),
    /// String identifier (preserved verbatim across reverse-request replies).
    Str(String),
}

impl fmt::Display for RpcId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Int(value) => write!(f, "{value}"),
            Self::Str(value) => f.write_str(value),
        }
    }
}

/// JSON-RPC 2.0 error object returned by an ACP server or client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpRpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<serde_json::Value>,
}

/// Classified inbound ACP JSON-RPC 2.0 message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpIncomingMessage {
    /// Correlated response to a prior client request.
    Response {
        id: RpcId,
        outcome: Result<serde_json::Value, AcpRpcError>,
    },
    /// Server-to-client request requiring a correlated response (for example
    /// `session/request_permission`).
    Request {
        id: RpcId,
        method: String,
        params: serde_json::Value,
    },
    /// Unsolicited server-to-client notification (for example `session/update`).
    Notification {
        method: String,
        params: serde_json::Value,
    },
}

/// Encode an outbound JSON-RPC 2.0 request as a single JSONL line.
#[must_use]
pub fn encode_request(id: &RpcId, method: &str, params: &serde_json::Value) -> String {
    let value = serde_json::json!({
        "jsonrpc": JSONRPC_VERSION,
        "id": id,
        "method": method,
        "params": params,
    });
    serialize_jsonl(&value, "ACP request")
}

/// Encode an outbound JSON-RPC 2.0 notification (no `id`) as a single JSONL line.
#[must_use]
pub fn encode_notification(method: &str, params: &serde_json::Value) -> String {
    let value = serde_json::json!({
        "jsonrpc": JSONRPC_VERSION,
        "method": method,
        "params": params,
    });
    serialize_jsonl(&value, "ACP notification")
}

/// Encode a correlated JSON-RPC 2.0 response to a server-to-client request.
///
/// This codec is deliberately decision-agnostic; callers supply the explicit
/// approval or rejection payload.
#[must_use]
pub fn encode_response(id: &RpcId, outcome: Result<serde_json::Value, AcpRpcError>) -> String {
    let value = match outcome {
        Ok(result) => serde_json::json!({
            "jsonrpc": JSONRPC_VERSION,
            "id": id,
            "result": result,
        }),
        Err(err) => {
            let mut error_obj = serde_json::json!({
                "code": err.code,
                "message": err.message,
            });
            if let Some(data) = err.data {
                if let Some(map) = error_obj.as_object_mut() {
                    map.insert("data".to_string(), data);
                }
            }
            serde_json::json!({
                "jsonrpc": JSONRPC_VERSION,
                "id": id,
                "error": error_obj,
            })
        }
    };
    serialize_jsonl(&value, "ACP response")
}

fn serialize_jsonl(value: &serde_json::Value, label: &str) -> String {
    let mut line =
        serde_json::to_string(value).unwrap_or_else(|err| panic!("serialize {label}: {err}"));
    line.push('\n');
    line
}

#[derive(Deserialize)]
struct RawAcpError {
    code: i64,
    message: String,
    #[serde(default)]
    data: Option<serde_json::Value>,
}

/// Parse one newline-delimited ACP JSON-RPC 2.0 frame.
///
/// # Errors
/// Returns an error string when the frame is not valid JSON, does not carry
/// `"jsonrpc": "2.0"`, carries an unsupported `id` type, or fails to match a
/// JSON-RPC request, response, or notification shape.
pub fn parse_incoming(line: &str) -> Result<AcpIncomingMessage, String> {
    let value: serde_json::Value =
        serde_json::from_str(line.trim()).map_err(|err| format!("invalid ACP JSON line: {err}"))?;
    let obj = value
        .as_object()
        .ok_or_else(|| "ACP frame must be a JSON object".to_string())?;

    match obj.get("jsonrpc").and_then(serde_json::Value::as_str) {
        Some(JSONRPC_VERSION) => {}
        Some(other) => {
            return Err(format!(
                "unsupported ACP jsonrpc version '{other}', expected '{JSONRPC_VERSION}'"
            ));
        }
        None => return Err("ACP frame is missing required 'jsonrpc': '2.0' field".to_string()),
    }

    let id = match obj.get("id") {
        None | Some(serde_json::Value::Null) => None,
        Some(raw_id) => Some(parse_rpc_id(raw_id)?),
    };
    let method = match obj.get("method") {
        None => None,
        Some(serde_json::Value::String(name)) if !name.is_empty() => Some(name.clone()),
        Some(_) => return Err("ACP frame 'method' must be a non-empty string".to_string()),
    };
    let has_result = obj.contains_key("result");
    let raw_error = obj.get("error");

    if let Some(id) = id {
        // Server-to-client requests carry both `id` and `method` (without
        // `result` or `error`) and MUST be classified before response matching.
        if !has_result && raw_error.is_none() {
            if let Some(method) = method {
                return Ok(AcpIncomingMessage::Request {
                    id,
                    method,
                    params: obj
                        .get("params")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null),
                });
            }
            return Err(
                "ACP frame with 'id' must carry 'method', 'result', or 'error'".to_string(),
            );
        }

        if let Some(err_val) = raw_error {
            let parsed: RawAcpError = serde_json::from_value(err_val.clone())
                .map_err(|err| format!("invalid ACP error object: {err}"))?;
            return Ok(AcpIncomingMessage::Response {
                id,
                outcome: Err(AcpRpcError {
                    code: parsed.code,
                    message: parsed.message,
                    data: parsed.data,
                }),
            });
        }

        return Ok(AcpIncomingMessage::Response {
            id,
            outcome: Ok(obj
                .get("result")
                .cloned()
                .unwrap_or(serde_json::Value::Null)),
        });
    }

    match method {
        Some(method) => Ok(AcpIncomingMessage::Notification {
            method,
            params: obj
                .get("params")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        }),
        None => Err("ACP frame has neither 'id' nor 'method'".to_string()),
    }
}

fn parse_rpc_id(value: &serde_json::Value) -> Result<RpcId, String> {
    if let Some(int_id) = value.as_i64() {
        return Ok(RpcId::Int(int_id));
    }
    if let Some(str_id) = value.as_str() {
        return Ok(RpcId::Str(str_id.to_string()));
    }
    Err(format!(
        "unsupported ACP JSON-RPC id type (expected integer or string): {value}"
    ))
}

#[cfg(test)]
mod tests {
    use super::{
        encode_notification, encode_request, encode_response, parse_incoming, AcpIncomingMessage,
        AcpRpcError, RpcId, JSONRPC_VERSION, MAX_ACP_LINE_BYTES,
    };

    #[test]
    fn encodes_request_with_jsonrpc_2_and_parses_back() {
        let line = encode_request(
            &RpcId::Int(1),
            "initialize",
            &serde_json::json!({ "protocolVersion": 1 }),
        );
        assert!(line.ends_with('\n'));
        let decoded: serde_json::Value =
            serde_json::from_str(line.trim()).expect("encoded request must be valid JSON");
        assert_eq!(decoded["jsonrpc"], JSONRPC_VERSION);
        assert_eq!(decoded["id"], 1);
        assert_eq!(decoded["method"], "initialize");
    }

    #[test]
    fn parses_string_id_reverse_request_for_permission_prompt() {
        let wire = r#"{"jsonrpc":"2.0","id":"1","method":"session/request_permission","params":{"sessionId":"sess_1","toolCall":{"title":"run_command"}}}"#;
        let parsed = parse_incoming(wire).expect("string-id reverse request must parse");
        match parsed {
            AcpIncomingMessage::Request { id, method, params } => {
                assert_eq!(id, RpcId::Str("1".to_string()));
                assert_eq!(method, "session/request_permission");
                assert_eq!(params["sessionId"], "sess_1");
            }
            other => panic!("expected Request variant, got {other:?}"),
        }
    }

    #[test]
    fn encodes_string_id_response_preserving_string_type() {
        let line = encode_response(
            &RpcId::Str("1".to_string()),
            Ok(serde_json::json!({
                "outcome": { "outcome": "selected", "optionId": "reject_once" }
            })),
        );
        let decoded: serde_json::Value =
            serde_json::from_str(line.trim()).expect("encoded response must be valid JSON");
        assert_eq!(decoded["jsonrpc"], "2.0");
        assert_eq!(decoded["id"], serde_json::Value::String("1".to_string()));
        assert_eq!(decoded["result"]["outcome"]["optionId"], "reject_once");
    }

    #[test]
    fn encodes_and_parses_notification_and_error_response() {
        let notif =
            encode_notification("session/cancel", &serde_json::json!({ "sessionId": "s1" }));
        match parse_incoming(&notif).expect("notification must parse") {
            AcpIncomingMessage::Notification { method, params } => {
                assert_eq!(method, "session/cancel");
                assert_eq!(params["sessionId"], "s1");
            }
            other => panic!("expected Notification variant, got {other:?}"),
        }

        let err_line = encode_response(
            &RpcId::Int(7),
            Err(AcpRpcError {
                code: -32000,
                message: "authentication required".to_string(),
                data: Some(serde_json::json!({ "reason": "unauthenticated" })),
            }),
        );
        match parse_incoming(&err_line).expect("error response must parse") {
            AcpIncomingMessage::Response { id, outcome } => {
                assert_eq!(id, RpcId::Int(7));
                let err = outcome.expect_err("response must carry RpcError");
                assert_eq!(err.code, -32000);
                assert_eq!(err.message, "authentication required");
                assert_eq!(
                    err.data,
                    Some(serde_json::json!({ "reason": "unauthenticated" }))
                );
            }
            other => panic!("expected Response variant, got {other:?}"),
        }
    }

    #[test]
    fn rejects_frame_missing_or_mismatched_jsonrpc_version() {
        let missing = r#"{"id":1,"method":"initialize","params":{}}"#;
        let missing_err =
            parse_incoming(missing).expect_err("frame without jsonrpc field must fail");
        assert!(missing_err.contains("jsonrpc"));

        let wrong_version = r#"{"jsonrpc":"1.0","id":1,"result":{}}"#;
        let wrong_err =
            parse_incoming(wrong_version).expect_err("frame with non-2.0 jsonrpc must fail");
        assert!(wrong_err.contains("1.0"));
    }

    #[test]
    fn rejects_invalid_id_types_and_empty_id_frames() {
        let bool_id = r#"{"jsonrpc":"2.0","id":true,"result":{}}"#;
        let bool_err = parse_incoming(bool_id).expect_err("boolean id must be rejected");
        assert!(bool_err.contains("unsupported ACP JSON-RPC id type"));

        let incomplete = r#"{"jsonrpc":"2.0","id":"1"}"#;
        let incomplete_err =
            parse_incoming(incomplete).expect_err("id frame without method/result/error must fail");
        assert!(incomplete_err.contains("must carry"));
    }

    #[test]
    fn formats_rpc_id_variants_and_omits_absent_error_data() {
        assert_eq!(RpcId::Int(42).to_string(), "42");
        assert_eq!(RpcId::Str("req-1".to_string()).to_string(), "req-1");

        let line = encode_response(
            &RpcId::Int(9),
            Err(AcpRpcError {
                code: -32601,
                message: "method not found".to_string(),
                data: None,
            }),
        );
        let decoded: serde_json::Value =
            serde_json::from_str(line.trim()).expect("encoded error must be valid JSON");
        assert_eq!(decoded["jsonrpc"], "2.0");
        assert_eq!(decoded["error"]["code"], -32601);
        assert_eq!(decoded["error"].get("data"), None);
    }

    #[test]
    fn max_acp_line_bytes_is_one_mebibyte() {
        assert_eq!(MAX_ACP_LINE_BYTES, 1_048_576);
    }

    #[test]
    fn rejects_empty_and_non_string_method_fields() {
        let empty_notif = r#"{"jsonrpc":"2.0","method":""}"#;
        let notif_err =
            parse_incoming(empty_notif).expect_err("empty notification method must be rejected");
        assert!(notif_err.contains("non-empty string"));

        let empty_int_req = r#"{"jsonrpc":"2.0","id":1,"method":""}"#;
        let int_err =
            parse_incoming(empty_int_req).expect_err("empty request method must be rejected");
        assert!(int_err.contains("non-empty string"));

        let empty_str_req = r#"{"jsonrpc":"2.0","id":"req-1","method":""}"#;
        let str_err = parse_incoming(empty_str_req)
            .expect_err("empty string-id request method must be rejected");
        assert!(str_err.contains("non-empty string"));

        let numeric_method = r#"{"jsonrpc":"2.0","method":123}"#;
        let numeric_err =
            parse_incoming(numeric_method).expect_err("non-string method must be rejected");
        assert!(numeric_err.contains("non-empty string"));
    }
}
