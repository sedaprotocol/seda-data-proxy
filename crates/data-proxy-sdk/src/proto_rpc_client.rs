//! Replacement for cosmjs' `Comet38Client` + `QueryClient` + `createProtobufRpcClient`: CometBFT JSON-RPC
//! over HTTP POST. Errors are the rejected JS errors stringified (`${error}`), e.g. `"TypeError: fetch failed"`.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::js;

#[derive(Debug, Clone)]
pub struct CometClient {
    http: reqwest::Client,
    url: String,
}

/// Decoded `abci_query` response (cosmjs `AbciQueryResponse`, only the fields the SDK uses).
#[derive(Debug, Clone, PartialEq)]
pub struct AbciQueryResponse {
    pub key: Vec<u8>,
    pub value: Vec<u8>,
    pub height: Option<i64>,
    pub code: Option<i64>,
    pub codespace: String,
    pub index: Option<i64>,
    /// `None` = `undefined`.
    pub log: Option<Value>,
    pub info: String,
}

pub(crate) fn default_http_client() -> reqwest::Client {
    // undici defaults: connect 10s, headers/body inactivity 300s, max 20 redirects.
    crate::tls::apply_to_reqwest(reqwest::Client::builder())
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(300))
        .redirect(reqwest::redirect::Policy::limited(20))
        .build()
        .expect("failed to build HTTP client")
}

/// cosmjs `createJsonRpcRequest` id: 12 random digits from 1-9.
fn random_id() -> u64 {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0),
    );
    let mut seed = hasher.finish();
    let mut id = 0u64;
    for _ in 0..12 {
        id = id * 10 + (seed % 9) + 1;
        seed /= 9;
        if seed == 0 {
            seed = RandomState::new().build_hasher().finish();
        }
    }
    id
}

fn is_json_dictionary(value: &Value) -> bool {
    value.is_object()
}

fn stringify(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

/// `parseJsonRpcErrorResponse`: `Ok(error)` when `data` is a JSON-RPC error response.
fn parse_json_rpc_error_response(data: &Value) -> Result<Value, String> {
    let obj = data.as_object().ok_or("Data must be JSON compatible dictionary")?;
    if obj.get("jsonrpc") != Some(&Value::String("2.0".into())) {
        return Err(format!("Got unexpected jsonrpc version: {}", stringify(data)));
    }
    match obj.get("id") {
        Some(Value::Number(_)) | Some(Value::String(_)) | Some(Value::Null) => {}
        _ => return Err("Invalid id field".into()),
    }
    let error = match obj.get("error") {
        Some(e) if is_json_dictionary(e) => e.as_object().expect("checked"),
        _ => return Err("Invalid error field".into()),
    };
    let code = match error.get("code") {
        Some(c @ Value::Number(_)) => c.clone(),
        _ => return Err("Error property 'code' is not a number".into()),
    };
    let message = match error.get("message") {
        Some(m @ Value::String(_)) => m.clone(),
        _ => return Err("Error property 'message' is not a string".into()),
    };
    let mut parsed = Map::new();
    parsed.insert("code".into(), code);
    parsed.insert("message".into(), message);
    if let Some(d) = error.get("data") {
        parsed.insert("data".into(), d.clone());
    }
    Ok(Value::Object(parsed))
}

/// `parseJsonRpcSuccessResponse`, returning `result`.
fn parse_json_rpc_success_response(data: &Value) -> Result<Value, String> {
    let obj = data.as_object().ok_or("Error: Data must be JSON compatible dictionary")?;
    if obj.get("jsonrpc") != Some(&Value::String("2.0".into())) {
        return Err(format!("Error: Got unexpected jsonrpc version: {}", stringify(data)));
    }
    match obj.get("id") {
        Some(Value::Number(_)) | Some(Value::String(_)) => {}
        _ => return Err("Error: Invalid id field".into()),
    }
    obj.get("result").cloned().ok_or_else(|| "Error: Invalid result field".into())
}

/// `HttpClient.execute` after the HTTP round trip: returns the success `result`.
pub(crate) fn handle_json_rpc_response(data: &Value) -> Result<Value, String> {
    match parse_json_rpc_error_response(data) {
        Ok(error) => Err(format!("Error: {}", stringify(&error))),
        Err(_) => parse_json_rpc_success_response(data),
    }
}

fn assert_set(value: Option<&Value>) -> Result<&Value, String> {
    match value {
        None => Err("Error: Value must not be undefined".into()),
        Some(Value::Null) => Err("Error: Value must not be null".into()),
        Some(v) => Ok(v),
    }
}

fn assert_string(value: Option<&Value>) -> Result<String, String> {
    match assert_set(value)? {
        Value::String(s) => Ok(s.clone()),
        _ => Err("Error: Value must be a string".into()),
    }
}

/// `data.<key> ?? ""` then `assertString`.
fn string_or_empty(obj: &Map<String, Value>, key: &str) -> Result<String, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(String::new()),
        other => assert_string(other),
    }
}

/// `@cosmjs/encoding` `fromBase64` (strict).
fn from_base64(s: &str) -> Result<Vec<u8>, String> {
    let body = s.trim_end_matches('=');
    let padding = s.len() - body.len();
    let alphabet_ok = body.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'+' || c == b'/');
    if !alphabet_ok || padding > 2 {
        return Err("Error: Invalid base64 string format".into());
    }
    if !s.len().is_multiple_of(4) {
        return Err("Error: Invalid string. Length must be a multiple of 4".into());
    }
    // base64-js ignores non-zero trailing bits, so decode leniently.
    Ok(js::base64_decode_lenient(body))
}

/// `Int53` construction from a JS number.
fn int53_from_number(input: f64) -> Result<i64, String> {
    if input.is_nan() {
        return Err("Error: Input is not a number".into());
    }
    if input.fract() != 0.0 || input.is_infinite() {
        return Err("Error: Input is not an integer".into());
    }
    const MAX_SAFE: f64 = 9007199254740991.0;
    if !(-MAX_SAFE..=MAX_SAFE).contains(&input) {
        return Err(format!("Error: Input not in int53 range: {}", js::number_to_string(input)));
    }
    Ok(input as i64)
}

/// `may(apiToSmallInt, value)`.
fn may_api_to_small_int(value: Option<&Value>) -> Result<Option<i64>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => int53_from_number(js::json_number_to_f64(n)).map(Some),
        Some(Value::String(s)) => {
            let digits = s.strip_prefix('-').unwrap_or(s);
            if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
                return Err("Error: Invalid string format".into());
            }
            let parsed: f64 = s.parse().unwrap_or(f64::NAN);
            int53_from_number(parsed).map(Some)
        }
        Some(_) => Err("TypeError: str.match is not a function".into()),
    }
}

/// `Responses.decodeAbciQuery(rpcResponse)` given the JSON-RPC `result`.
pub(crate) fn decode_abci_query(result: &Value) -> Result<AbciQueryResponse, String> {
    let response = match result {
        Value::Null => return Err("TypeError: Cannot read properties of null (reading 'response')".into()),
        Value::Object(map) => map.get("response"),
        _ => None,
    };
    let data = match assert_set(response)? {
        Value::Object(map) => map,
        Value::Array(_) => return Err("Error: Value must be a simple object".into()),
        _ => return Err("Error: Value must be an object".into()),
    };

    let key = from_base64(&string_or_empty(data, "key")?)?;
    let value = from_base64(&string_or_empty(data, "value")?)?;
    let height = may_api_to_small_int(data.get("height"))?;
    let code = may_api_to_small_int(data.get("code"))?;
    let codespace = string_or_empty(data, "codespace")?;
    let index = may_api_to_small_int(data.get("index"))?;
    let log = data.get("log").cloned();
    let info = string_or_empty(data, "info")?;

    Ok(AbciQueryResponse { key, value, height, code, codespace, index, log, info })
}

/// `Comet38Client.detectVersion` validation of the `status` result.
pub(crate) fn detect_version(result: &Value) -> Result<String, String> {
    let node_info = result.as_object().and_then(|r| r.get("node_info"));
    if !js::is_truthy(Some(result)) || !js::is_truthy(node_info) {
        return Err("Error: Unrecognized format for status response".into());
    }
    match node_info.and_then(|n| n.as_object()).and_then(|n| n.get("version")) {
        Some(Value::String(v)) => Ok(v.clone()),
        _ => Err("Error: Unrecognized version format: must be string".into()),
    }
}

impl CometClient {
    /// `Comet38Client.connect(rpc)`: picks the transport and says "hi" with a `status` call.
    pub async fn connect(rpc: &str) -> Result<CometClient, String> {
        Self::connect_with(default_http_client(), rpc).await
    }

    pub(crate) async fn connect_with(http: reqwest::Client, rpc: &str) -> Result<CometClient, String> {
        let use_http = rpc.starts_with("http://") || rpc.starts_with("https://");
        if !use_http {
            if !rpc.contains("://") {
                return Err("Error: Base URL is missing a protocol. Expected 'ws://' or 'wss://'.".into());
            }
            return Err(format!("Error: WebSocket RPC endpoints are not supported: {rpc}"));
        }
        let client = CometClient { http, url: rpc.to_string() };
        let status = client.execute("status", json!({})).await?;
        detect_version(&status)?;
        Ok(client)
    }

    /// `HttpClient.execute`: POST the JSON-RPC request and return the success `result`.
    async fn execute(&self, method: &str, params: Value) -> Result<Value, String> {
        let request = json!({
            "jsonrpc": "2.0",
            "id": random_id(),
            "method": method,
            "params": params,
        });
        let url = reqwest::Url::parse(&self.url)
            .map_err(|_| format!("TypeError: Failed to parse URL from {}", self.url))?;
        let response = self
            .http
            .post(url)
            .header("content-type", "application/json")
            .header("accept", "*/*")
            .header("accept-language", "*")
            .header("sec-fetch-mode", "cors")
            .header("user-agent", "node")
            .body(stringify(&request))
            .send()
            .await
            .map_err(|_| "TypeError: fetch failed".to_string())?;

        let status = response.status().as_u16();
        if status >= 400 {
            return Err(format!("Error: Bad status on response: {status}"));
        }
        let body = response.bytes().await.map_err(|_| "TypeError: fetch failed".to_string())?;
        let text = String::from_utf8_lossy(&body);
        let text = text.strip_prefix('\u{FEFF}').unwrap_or(&text);
        let data: Value = serde_json::from_str(text).map_err(|e| format!("SyntaxError: {e}"))?;
        handle_json_rpc_response(&data)
    }

    /// `cometClient.abciQuery({ path, data, prove: false })`.
    pub async fn abci_query(&self, path: &str, data: &[u8]) -> Result<AbciQueryResponse, String> {
        let result = self
            .execute(
                "abci_query",
                json!({ "path": path, "data": hex::encode(data), "prove": false }),
            )
            .await?;
        decode_abci_query(&result)
    }
}

/// cosmjs `ProtobufRpcClient` (`createProtobufRpcClient(new QueryClient(cometClient))`).
#[derive(Debug, Clone)]
pub struct ProtobufRpcClient {
    comet: CometClient,
}

impl ProtobufRpcClient {
    pub fn new(comet: CometClient) -> Self {
        ProtobufRpcClient { comet }
    }

    pub fn comet_client(&self) -> &CometClient {
        &self.comet
    }

    /// `QueryClient.queryAbci(path, request)` returning the response value.
    pub async fn query_abci(&self, path: &str, request: &[u8]) -> Result<Vec<u8>, String> {
        let response = self.comet.abci_query(path, request).await?;
        if let Some(code) = response.code.filter(|c| *c != 0) {
            return Err(format!(
                "Error: Query failed with ({code}): {}",
                js::value_to_js_string(response.log.as_ref())
            ));
        }
        if response.height.is_none_or(|h| h == 0) {
            return Err("Error: No query height returned".into());
        }
        Ok(response.value)
    }

    pub async fn request(&self, service: &str, method: &str, data: &[u8]) -> Result<Vec<u8>, String> {
        self.query_abci(&format!("/{service}/{method}"), data).await
    }
}

/// `getProtobufRpcClient(rpc)`.
pub async fn get_protobuf_rpc_client(rpc: &str) -> Result<ProtobufRpcClient, String> {
    CometClient::connect(rpc).await.map(ProtobufRpcClient::new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_rpc_error_response_is_restringified_in_field_order() {
        let data = json!({"jsonrpc": "2.0", "id": 1, "error": {"data": "boom", "message": "Internal error", "code": -32603}});
        assert_eq!(
            handle_json_rpc_response(&data).unwrap_err(),
            r#"Error: {"code":-32603,"message":"Internal error","data":"boom"}"#
        );
    }

    #[test]
    fn json_rpc_success_validation() {
        assert_eq!(handle_json_rpc_response(&json!({"jsonrpc": "2.0", "id": "x", "result": null})).unwrap(), Value::Null);
        assert_eq!(
            handle_json_rpc_response(&json!({"jsonrpc": "2.0", "id": 1})).unwrap_err(),
            "Error: Invalid result field"
        );
        assert_eq!(
            handle_json_rpc_response(&json!({"jsonrpc": "1.0", "id": 1, "result": 1})).unwrap_err(),
            r#"Error: Got unexpected jsonrpc version: {"jsonrpc":"1.0","id":1,"result":1}"#
        );
        assert_eq!(
            handle_json_rpc_response(&json!([1])).unwrap_err(),
            "Error: Data must be JSON compatible dictionary"
        );
    }

    #[test]
    fn status_validation() {
        assert_eq!(detect_version(&json!({"node_info": {"version": "0.38.1"}})).unwrap(), "0.38.1");
        assert_eq!(
            detect_version(&json!({})).unwrap_err(),
            "Error: Unrecognized format for status response"
        );
        assert_eq!(
            detect_version(&json!({"node_info": {"version": 1}})).unwrap_err(),
            "Error: Unrecognized version format: must be string"
        );
    }

    #[test]
    fn abci_query_decoding() {
        let decoded =
            decode_abci_query(&json!({"response": {"code": 0, "log": "", "value": "YWJj", "height": "12"}})).unwrap();
        assert_eq!(decoded.value, b"abc");
        assert_eq!(decoded.height, Some(12));
        assert_eq!(decoded.code, Some(0));

        assert_eq!(
            decode_abci_query(&json!({"response": {"value": "YWJ"}})).unwrap_err(),
            "Error: Invalid string. Length must be a multiple of 4"
        );
        assert_eq!(
            decode_abci_query(&json!({"response": {"value": "YW-_"}})).unwrap_err(),
            "Error: Invalid base64 string format"
        );
        assert_eq!(
            decode_abci_query(&json!({"response": {"height": "1.5"}})).unwrap_err(),
            "Error: Invalid string format"
        );
        assert_eq!(decode_abci_query(&json!({})).unwrap_err(), "Error: Value must not be undefined");
        assert_eq!(
            decode_abci_query(&json!(null)).unwrap_err(),
            "TypeError: Cannot read properties of null (reading 'response')"
        );
    }

    #[test]
    fn random_ids_have_twelve_nonzero_digits() {
        for _ in 0..50 {
            let id = random_id().to_string();
            assert_eq!(id.len(), 12);
            assert!(!id.contains('0'));
        }
    }
}
