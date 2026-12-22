//! Chain access (`getDataProxyRegistration`, `verify`) against a local mock CometBFT JSON-RPC server.

use std::sync::{Arc, Mutex};

use data_proxy_sdk::{DataProxy, DataProxyOptionsOverride, Environment};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

type Handler = Arc<dyn Fn(&Value) -> (u16, String) + Send + Sync>;

struct MockRpc {
    url: String,
    requests: Arc<Mutex<Vec<Value>>>,
}

impl MockRpc {
    async fn start(handler: impl Fn(&Value) -> (u16, String) + Send + Sync + 'static) -> MockRpc {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let handler: Handler = Arc::new(handler);
        let recorded = requests.clone();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else { return };
                tokio::spawn(serve(stream, handler.clone(), recorded.clone()));
            }
        });
        MockRpc { url, requests }
    }

    fn methods(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|r| match r["params"]["path"].as_str() {
                Some(path) => format!("{} {path}", r["method"].as_str().unwrap()),
                None => r["method"].as_str().unwrap().to_string(),
            })
            .collect()
    }

    fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }
}

async fn serve(mut stream: TcpStream, handler: Handler, requests: Arc<Mutex<Vec<Value>>>) {
    let mut buf = Vec::new();
    loop {
        let header_end = loop {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
            let mut chunk = [0u8; 4096];
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        };
        let head = String::from_utf8_lossy(&buf[..header_end]).to_lowercase();
        let content_length: usize = head
            .lines()
            .find_map(|l| l.strip_prefix("content-length:"))
            .map(|v| v.trim().parse().unwrap())
            .unwrap_or(0);
        while buf.len() < header_end + content_length {
            let mut chunk = [0u8; 4096];
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
        let body: Value = serde_json::from_slice(&buf[header_end..header_end + content_length]).unwrap();
        buf.drain(..header_end + content_length);

        requests.lock().unwrap().push(body.clone());
        let (status, response) = handler(&body);
        let reply = format!(
            "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{response}",
            response.len()
        );
        if stream.write_all(reply.as_bytes()).await.is_err() {
            return;
        }
    }
}

fn ok(request: &Value, result: Value) -> (u16, String) {
    (200, json!({"jsonrpc": "2.0", "id": request["id"], "result": result}).to_string())
}

fn status_result() -> Value {
    json!({"node_info": {"version": "0.38.17", "network": "seda-1-devnet"}})
}

fn abci_ok(request: &Value, value: &[u8]) -> (u16, String) {
    ok(request, json!({"response": {"code": 0, "log": "", "info": "", "index": "0", "key": null, "value": b64(value), "proofOps": null, "height": "100", "codespace": ""}}))
}

fn abci_err(request: &Value, code: u32, log: &str) -> (u16, String) {
    ok(request, json!({"response": {"code": code, "log": log, "info": "", "index": "0", "key": null, "value": null, "proofOps": null, "height": "100", "codespace": "sdk"}}))
}

fn b64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn field(num: u8, data: &[u8]) -> Vec<u8> {
    assert!(data.len() < 128);
    let mut out = vec![(num << 3) | 2, data.len() as u8];
    out.extend_from_slice(data);
    out
}

fn path(request: &Value) -> &str {
    request["params"]["path"].as_str().unwrap_or_default()
}

const CORE_CONTRACT_PATH: &str = "/sedachain.wasm_storage.v1.Query/CoreContractRegistry";
const DATA_PROXY_CONFIG_PATH: &str = "/sedachain.data_proxy.v1.Query/DataProxyConfig";
const SMART_QUERY_PATH: &str = "/cosmwasm.wasm.v1.Query/SmartContractState";
const PUBLIC_KEY: &str = "031b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f";

fn data_proxy(rpc_url: &str, core_contract: Option<&str>) -> DataProxy {
    DataProxy::new(
        Some(Environment::Devnet),
        DataProxyOptionsOverride {
            private_key: Some(vec![1u8; 32]),
            rpc_url: Some(rpc_url.to_string()),
            core_contract: core_contract.map(String::from),
            ..Default::default()
        },
    )
    .unwrap()
}

/// Mock chain with a core contract registry and an eligibility contract returning `smart_result`.
async fn chain(smart_result: &'static str) -> MockRpc {
    MockRpc::start(move |req| match req["method"].as_str().unwrap() {
        "status" => ok(req, status_result()),
        "abci_query" => match path(req) {
            CORE_CONTRACT_PATH => abci_ok(req, &field(1, b"seda1core")),
            SMART_QUERY_PATH => abci_ok(req, &field(1, smart_result.as_bytes())),
            _ => abci_err(req, 6, "unknown query path"),
        },
        _ => (500, String::new()),
    })
    .await
}

#[tokio::test]
async fn registration_is_decoded() {
    let mut config = field(1, b"seda1payout");
    config.extend(field(2, &[field(1, b"aseda"), field(2, b"10")].concat()));
    config.extend(field(3, b"my memo"));
    config.extend(field(4, b"seda1admin"));
    let response = field(1, &config);

    let rpc = MockRpc::start(move |req| match req["method"].as_str().unwrap() {
        "status" => ok(req, status_result()),
        _ => abci_ok(req, &response),
    })
    .await;

    let registration = data_proxy(&rpc.url, None).get_data_proxy_registration().await.unwrap();
    assert_eq!(
        serde_json::to_string(&registration.to_json()).unwrap(),
        r#"{"payoutAddress":"seda1payout","fee":{"denom":"aseda","amount":"10"},"memo":"my memo","adminAddress":"seda1admin"}"#
    );

    assert_eq!(rpc.methods(), vec!["status".to_string(), format!("abci_query {DATA_PROXY_CONFIG_PATH}")]);
    let requests = rpc.requests();
    assert_eq!(requests[0]["params"], json!({}));
    let query = &requests[1];
    assert_eq!(query["jsonrpc"], "2.0");
    let mut expected_data = vec![10u8, 66];
    expected_data.extend_from_slice(PUBLIC_KEY.as_bytes());
    assert_eq!(query["params"], json!({"path": DATA_PROXY_CONFIG_PATH, "data": hex::encode(expected_data), "prove": false}));
    let id = query["id"].as_u64().unwrap().to_string();
    assert_eq!(id.len(), 12);
}

#[tokio::test]
async fn registration_not_found() {
    let rpc = MockRpc::start(|req| match req["method"].as_str().unwrap() {
        "status" => ok(req, status_result()),
        _ => abci_err(req, 18, "rpc error: code = NotFound desc = data proxy not found"),
    })
    .await;

    let error = data_proxy(&rpc.url, None).get_data_proxy_registration().await.unwrap_err();
    assert_eq!(error.tag(), Some("FailedToGetDataProxyRegistrationError"));
    assert_eq!(error.to_string(), format!("Failed to get data proxy registration: No registration found for \"{PUBLIC_KEY}\""));
}

#[tokio::test]
async fn registration_missing_config_and_other_errors() {
    let rpc = MockRpc::start(|req| match req["method"].as_str().unwrap() {
        "status" => ok(req, status_result()),
        _ => abci_ok(req, &[]),
    })
    .await;
    let error = data_proxy(&rpc.url, None).get_data_proxy_registration().await.unwrap_err();
    assert_eq!(error.error(), format!("No registration found for \"{PUBLIC_KEY}\""));

    let rpc = MockRpc::start(|req| match req["method"].as_str().unwrap() {
        "status" => ok(req, status_result()),
        _ => abci_err(req, 2, "boom"),
    })
    .await;
    let error = data_proxy(&rpc.url, None).get_data_proxy_registration().await.unwrap_err();
    assert_eq!(error.to_string(), "Failed to get data proxy registration: Error: Query failed with (2): boom");
}

#[tokio::test]
async fn comet_client_errors() {
    // Nothing listens on this port.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let error = data_proxy(&url, None).get_data_proxy_registration().await.unwrap_err();
    assert_eq!(error.tag(), Some("FailedToGetCometClientError"));
    assert_eq!(error.to_string(), "Failed to get comet client: TypeError: fetch failed");

    let error = data_proxy("", None).get_data_proxy_registration().await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "Failed to get comet client: Error: Base URL is missing a protocol. Expected 'ws://' or 'wss://'."
    );

    let rpc = MockRpc::start(|_| (503, "nope".into())).await;
    let error = data_proxy(&rpc.url, None).get_data_proxy_registration().await.unwrap_err();
    assert_eq!(error.to_string(), "Failed to get comet client: Error: Bad status on response: 503");

    let rpc = MockRpc::start(|req| {
        (200, json!({"jsonrpc": "2.0", "id": req["id"], "error": {"code": -32603, "message": "Internal error", "data": "x"}}).to_string())
    })
    .await;
    let error = data_proxy(&rpc.url, None).get_data_proxy_registration().await.unwrap_err();
    assert_eq!(
        error.to_string(),
        r#"Failed to get comet client: Error: {"code":-32603,"message":"Internal error","data":"x"}"#
    );

    let rpc = MockRpc::start(|req| ok(req, json!({"node_info": {}}))).await;
    let error = data_proxy(&rpc.url, None).get_data_proxy_registration().await.unwrap_err();
    assert_eq!(error.to_string(), "Failed to get comet client: Error: Unrecognized version format: must be string");
}

#[tokio::test]
async fn verify_eligible_and_caches_clients() {
    let rpc = chain(r#"{"status":"eligible","block_height":123}"#).await;
    let dp = data_proxy(&rpc.url, None);

    let result = dp.verify("my-proof").await.unwrap();
    assert!(result.is_valid);
    assert_eq!(result.status, "eligible");
    assert_eq!(result.current_height, 123);

    dp.verify("my-proof").await.unwrap();
    assert_eq!(
        rpc.methods(),
        vec![
            "status".to_string(),
            format!("abci_query {CORE_CONTRACT_PATH}"),
            format!("abci_query {SMART_QUERY_PATH}"),
            format!("abci_query {SMART_QUERY_PATH}"),
        ]
    );

    let requests = rpc.requests();
    assert_eq!(requests[1]["params"]["data"], "");
    let mut expected = field(1, b"seda1core");
    expected.extend(field(2, br#"{"get_executor_eligibility":{"data":"my-proof"}}"#));
    assert_eq!(requests[2]["params"]["data"], hex::encode(expected));
}

#[tokio::test]
async fn verify_with_configured_core_contract_skips_registry() {
    let rpc = chain(r#"{"status":"not_eligible","block_height":"77"}"#).await;
    let dp = data_proxy(&rpc.url, Some("seda1configured"));

    let result = dp.verify("p").await.unwrap();
    assert!(!result.is_valid);
    assert_eq!(result.status, "not_eligible");
    assert_eq!(result.current_height, 77);
    assert_eq!(rpc.methods(), vec!["status".to_string(), format!("abci_query {SMART_QUERY_PATH}")]);
    assert!(rpc.requests()[1]["params"]["data"].as_str().unwrap().starts_with(&hex::encode(field(1, b"seda1configured"))));
}

#[tokio::test]
async fn verify_wraps_client_errors() {
    let error = data_proxy("", None).verify("p").await.unwrap_err();
    assert_eq!(error.tag(), Some("FailedToVerifyCoreProofError"));
    assert_eq!(
        error.to_string(),
        "Failed to verify core proof: FailedToGetCometClientError: Failed to get comet client: Error: Base URL is missing a protocol. Expected 'ws://' or 'wss://'."
    );

    let rpc = MockRpc::start(|req| match req["method"].as_str().unwrap() {
        "status" => ok(req, status_result()),
        _ => abci_err(req, 5, "registry unavailable"),
    })
    .await;
    let error = data_proxy(&rpc.url, None).verify("p").await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "Failed to verify core proof: FailedToGetCoreContractAddressError: Failed to get core contract address: Error: Query failed with (5): registry unavailable"
    );
}

#[tokio::test]
async fn verify_query_errors() {
    // The "not found: contract" rewrite only applies to messages starting with it, which queryAbci errors never do.
    let rpc = MockRpc::start(|req| match req["method"].as_str().unwrap() {
        "status" => ok(req, status_result()),
        _ => abci_err(req, 22, "not found: contract"),
    })
    .await;
    let error = data_proxy(&rpc.url, Some("seda1x")).verify("p").await.unwrap_err();
    assert_eq!(error.to_string(), "Failed to verify core proof: Error: Query failed with (22): not found: contract");

    let rpc = chain("not json").await;
    let error = data_proxy(&rpc.url, None).verify("p").await.unwrap_err();
    assert_eq!(error.tag(), Some("FailedToVerifyCoreProofError"));
    assert!(error
        .to_string()
        .starts_with("Failed to verify core proof: Error: Could not JSON parse smart query response from contract: SyntaxError: "));
}

#[tokio::test]
async fn verify_defects() {
    let rpc = chain("null").await;
    let error = data_proxy(&rpc.url, None).verify("p").await.unwrap_err();
    assert_eq!(error.tag(), None);
    assert_eq!(error.to_string(), "TypeError: Cannot read properties of null (reading 'status')");

    let rpc = chain(r#"{"status":"eligible"}"#).await;
    let error = data_proxy(&rpc.url, None).verify("p").await.unwrap_err();
    assert_eq!(error.to_string(), "TypeError: Cannot convert undefined to a BigInt");
}

#[tokio::test]
async fn query_height_is_required() {
    let rpc = MockRpc::start(|req| match req["method"].as_str().unwrap() {
        "status" => ok(req, status_result()),
        _ => ok(req, json!({"response": {"code": 0, "value": b64(&field(1, b"seda1core")), "height": "0"}})),
    })
    .await;
    let error = data_proxy(&rpc.url, None).verify("p").await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "Failed to verify core proof: FailedToGetCoreContractAddressError: Failed to get core contract address: Error: No query height returned"
    );
}
