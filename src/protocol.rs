//! JSON-RPC 2.0 lines between the launcher and the module
//! (`docs/modulos.md`, section 4, and the API 4 app spec).

use serde_json::{json, Value};

pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
/// The launcher's "permission denied": for installs, no recent user action.
pub const DENIED: i64 = -32001;
/// The launcher's rate limit; for installs, also the module's quota.
pub const LIMIT: i64 = -32003;

/// An error answer to one of our requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    /// A request or notification from the launcher (`id` is `None` for a
    /// notification).
    Call { id: Option<Value>, method: String, params: Value },
    /// The answer to one of our requests.
    Answer { id: u64, result: Result<Value, RpcError> },
}

pub fn parse(line: &str) -> Option<Incoming> {
    let v: Value = serde_json::from_str(line).ok()?;
    let id = v.get("id").cloned().filter(|i| !i.is_null());
    if let Some(method) = v.get("method").and_then(Value::as_str) {
        let params = v.get("params").cloned().unwrap_or(Value::Null);
        return Some(Incoming::Call { id, method: method.to_string(), params });
    }
    let id = id?.as_u64()?;
    let result = match v.get("error") {
        Some(e) => Err(RpcError {
            code: e.get("code").and_then(Value::as_i64).unwrap_or(0),
            message: e.get("message").and_then(Value::as_str).unwrap_or("error").to_string(),
        }),
        None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
    };
    Some(Incoming::Answer { id, result })
}

pub fn notify(method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "method": method, "params": params})
}

pub fn request(id: u64, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

pub fn reply(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

pub fn error(id: &Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// A catalog text with arguments: `{"key": "@k", "args": {...}}`.
pub fn text(key: &str, args: Value) -> Value {
    json!({"key": key, "args": args})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_and_answers() {
        let call = parse(r#"{"jsonrpc":"2.0","id":3,"method":"shutdown","params":{}}"#).unwrap();
        assert_eq!(call, Incoming::Call { id: Some(json!(3)), method: "shutdown".into(), params: json!({}) });
        let note = parse(r#"{"jsonrpc":"2.0","method":"screen.more","params":{"screen":"catalog"}}"#).unwrap();
        assert!(matches!(note, Incoming::Call { id: None, .. }));
        let ok = parse(r#"{"jsonrpc":"2.0","id":7,"result":{"game_key":"gb/x.gb"}}"#).unwrap();
        assert_eq!(ok, Incoming::Answer { id: 7, result: Ok(json!({"game_key":"gb/x.gb"})) });
        let err = parse(r#"{"jsonrpc":"2.0","id":8,"error":{"code":-32001,"message":"denied"}}"#).unwrap();
        assert_eq!(err, Incoming::Answer { id: 8, result: Err(RpcError { code: -32001, message: "denied".into() }) });
        assert!(parse("not json").is_none());
    }
}
