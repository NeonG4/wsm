//! The workstation tools as an MCP server, for the Claude Code run that answers a question.
//!
//! Streamable HTTP, JSON responses only (no event stream), and only what Claude Code needs:
//! `initialize`, `tools/list`, `tools/call` and `ping`. Each question gets its own bearer token
//! (see `assistant.rs`), valid only while it's being answered; the tools offered and allowed are
//! that question's, built from the workstations' Claude switches.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{Value, json};

use crate::assistant::{self, Ctx};
use crate::state::Hub;

const PROTOCOL_VERSION: &str = "2025-06-18";

pub async fn handler(State(hub): State<Arc<Hub>>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    // Only Claude Code on this computer: never through Tailscale's proxy, whatever the token.
    if headers.contains_key("x-forwarded-for") || headers.contains_key("tailscale-user-login") {
        return StatusCode::FORBIDDEN.into_response();
    }
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    let Some(ctx) = hub.assistant.session(token) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Ok(msg) = serde_json::from_slice::<Value>(&body) else {
        return (StatusCode::BAD_REQUEST, Json(error(Value::Null, -32700, "parse error"))).into_response();
    };
    match msg {
        Value::Array(batch) => {
            let mut out = Vec::new();
            for m in batch {
                out.extend(handle(&ctx, m).await);
            }
            if out.is_empty() { StatusCode::ACCEPTED.into_response() } else { Json(Value::Array(out)).into_response() }
        }
        m => match handle(&ctx, m).await {
            Some(resp) => Json(resp).into_response(),
            // A notification or a response: nothing to say back.
            None => StatusCode::ACCEPTED.into_response(),
        },
    }
}

/// No server-to-client stream: Claude Code falls back to plain request/response.
pub async fn no_stream() -> StatusCode {
    StatusCode::METHOD_NOT_ALLOWED
}

fn error(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// Answer one JSON-RPC message; `None` for notifications.
pub(crate) async fn handle(ctx: &Ctx, msg: Value) -> Option<Value> {
    let id = msg.get("id").cloned().filter(|id| !id.is_null())?;
    let Some(method) = msg["method"].as_str() else { return Some(error(id, -32600, "invalid request")) };
    let params = &msg["params"];
    let result = match method {
        "initialize" => json!({
            "protocolVersion": params["protocolVersion"].as_str().unwrap_or(PROTOCOL_VERSION),
            "capabilities": {"tools": {"listChanged": false}},
            "serverInfo": {"name": "workstation-manager", "version": env!("CARGO_PKG_VERSION")},
        }),
        "ping" => json!({}),
        "tools/list" => json!({"tools": assistant::mcp_tools(ctx)}),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or("");
            let args = if params["arguments"].is_object() { params["arguments"].clone() } else { json!({}) };
            let out = assistant::call_tool(ctx, name, &args).await;
            if let Err(e) = &out {
                tracing::info!(tool = %name, "assistant tool failed: {e}");
            } else {
                tracing::debug!(tool = %name, "assistant tool used");
            }
            assistant::tool_content(out)
        }
        _ => return Some(error(id, -32601, "method not found")),
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}
