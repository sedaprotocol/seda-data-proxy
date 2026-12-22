//! Port of `proxy-server.test.ts`, with local mock upstreams instead of msw.

mod common;

use std::sync::Arc;

use common::{base_config, data_proxy, upstream_route, MockResponse, MockServer, TEST_PUBLIC_KEY};
use data_proxy::config::config_parser::{Config, StatusApiKey};
use data_proxy::modules::ModuleRegistry;
use data_proxy::proxy_server::{start_proxy_server_with_health, ProxyServerHandle, ProxyServerOptions};
use data_proxy::services::socket_health::SocketHealthRegistry;
use data_proxy_sdk::DataProxy;
use serde_json_free::Json;

/// Minimal JSON assertions without pulling serde into the crate.
mod serde_json_free {
	pub use data_proxy::js::json::Value as Json;

	pub fn parse(text: &str) -> Json {
		data_proxy::js::json::parse(text).unwrap_or_else(|error| panic!("invalid JSON {text:?}: {error}"))
	}

	pub fn canonical(text: &str) -> String {
		data_proxy::js::json::stringify(&parse(text))
	}
}

const CHAIN_ID: &str = "seda-1-devnet";

async fn rpc_server() -> MockServer {
	MockServer::start(|request| {
		assert_eq!(request.path(), "/status");
		MockResponse::json(format!(r#"{{"result":{{"node_info":{{"network":"{CHAIN_ID}"}}}}}}"#))
	})
	.await
}

struct Proxy {
	handle: ProxyServerHandle,
	data_proxy: Arc<DataProxy>,
	_rpc: MockServer,
}

impl Proxy {
	fn url(&self, path: &str) -> String {
		format!("http://localhost:{}{path}", self.handle.local_addr().port())
	}
}

async fn start(config: Config) -> Proxy {
	let rpc = rpc_server().await;
	let data_proxy = Arc::new(data_proxy(Some(rpc.url("")), Some(CHAIN_ID)));
	let handle = start_proxy_server_with_health(
		Arc::new(config),
		data_proxy.clone(),
		ModuleRegistry::new(),
		ProxyServerOptions {
			port: 0,
			disable_proof: true,
		},
		SocketHealthRegistry::new(),
	)
	.await
	.expect("proxy to start");
	Proxy {
		handle,
		data_proxy,
		_rpc: rpc,
	}
}

fn client() -> reqwest::Client {
	reqwest::Client::builder().no_proxy().build().unwrap()
}

#[tokio::test]
async fn forwards_a_body_without_modifying_it() {
	let upstream = MockServer::start(|request| {
		let mut body = data_proxy::js::json::Object::new();
		body.insert("receivedBody", Json::from(request.body.as_str()));
		MockResponse::json(data_proxy::js::json::stringify(&Json::object(body)))
	})
	.await;
	let proxy = start(base_config(vec![upstream_route(
		"POST",
		"/test-post-body",
		&upstream.url("/test-post-body"),
	)]))
	.await;

	let response = client()
		.post(proxy.url("/test-post-body"))
		.header("content-type", "application/json")
		.body(r#"{"key": "value"}"#)
		.send()
		.await
		.unwrap();
	assert_eq!(response.text().await.unwrap(), r#"{"receivedBody":"{\"key\": \"value\"}"}"#);
}

#[tokio::test]
async fn forwards_requests_without_params() {
	let upstream = MockServer::start(|_| MockResponse::json(r#"{"receivedParams":{}}"#)).await;
	let proxy = start(base_config(vec![upstream_route("GET", "/echo", &upstream.url("/echo"))])).await;

	let response = client().get(proxy.url("/echo")).send().await.unwrap();
	assert_eq!(response.text().await.unwrap(), r#"{"receivedParams":{}}"#);
	assert_eq!(upstream.requests()[0].path(), "/echo");
}

async fn assert_signed_for(proxy: &Proxy, path: &str, signed_url: &str) {
	let response = client().get(proxy.url(path)).send().await.unwrap();
	let signature = response.headers()["x-seda-signature"].to_str().unwrap().to_string();
	let public_key = response.headers()["x-seda-publickey"].to_str().unwrap().to_string();
	let body = response.text().await.unwrap();
	let expected = proxy.data_proxy.sign_data(signed_url, "GET", b"", body.as_bytes());
	assert_eq!(public_key, TEST_PUBLIC_KEY);
	assert_eq!(signature, expected.signature, "Signature verification failed");
}

#[tokio::test]
async fn rewrites_the_protocol_and_host_at_the_root_level() {
	let upstream = MockServer::start(|_| MockResponse::json(r#"{"data":"hello"}"#)).await;
	let mut config = base_config(vec![upstream_route(
		"GET",
		"/root-public-endpoint",
		&upstream.url("/root-public-endpoint"),
	)]);
	config.base_url = Some("https://seda-data-proxy.com".into());
	let proxy = start(config).await;

	assert_signed_for(&proxy, "/root-public-endpoint", "https://seda-data-proxy.com/root-public-endpoint").await;
}

#[tokio::test]
async fn rewrites_the_protocol_and_host_at_the_route_level() {
	let upstream = MockServer::start(|_| MockResponse::json(r#"{"data":"hello"}"#)).await;
	let mut route = upstream_route("GET", "/route-public-endpoint", &upstream.url("/route-public-endpoint"));
	route.base.base_url = Some("https://different-subdomain.seda-data-proxy.com".into());
	let mut config = base_config(vec![route]);
	config.base_url = Some("https://seda-data-proxy.com".into());
	let proxy = start(config).await;

	assert_signed_for(
		&proxy,
		"/route-public-endpoint",
		"https://different-subdomain.seda-data-proxy.com/route-public-endpoint",
	)
	.await;
}

#[tokio::test]
async fn options_returns_the_public_key_and_version() {
	let upstream = MockServer::start(|_| MockResponse::json(r#"{"data":"info"}"#)).await;
	let mut route = upstream_route("GET", "/test", &upstream.url("/test"));
	route.base.json_path = Some("$.data".into());
	let proxy = start(base_config(vec![route])).await;

	let response = client().request(reqwest::Method::OPTIONS, proxy.url("/test")).send().await.unwrap();
	assert_eq!(response.headers()["x-seda-version"], "0.1.0");
	assert_eq!(response.headers()["x-seda-publickey"], TEST_PUBLIC_KEY);
	assert!(upstream.requests().is_empty());
}

#[tokio::test]
async fn query_json_errors_do_not_leak_the_upstream_body() {
	let sensitive = "SENSITIVE_DATA_FROM_THE_UPSTREAM";
	let pad = "x".repeat(20);
	let body = format!(r#"{{"padHead":"{pad}","sensitiveData":"{sensitive}","padTail":"{pad}"}}"#);
	let upstream = MockServer::start(move |_| MockResponse::json(body.clone())).await;
	let mut route = upstream_route("GET", "/query-json-privacy", &upstream.url("/query-json-privacy"));
	route.base.json_path = Some("$.noSuchProperty".into());
	let proxy = start(base_config(vec![route])).await;

	let response = client().get(proxy.url("/query-json-privacy")).send().await.unwrap();
	assert_eq!(response.status(), 500);
	let raw = response.text().await.unwrap();
	let parsed = serde_json_free::parse(&raw);
	assert!(parsed.get("data").is_none());
	assert_eq!(parsed.get("_tag").and_then(Json::as_str), Some("QueryJsonError"));
	assert!(!raw.contains(sensitive));
}

const JSON_PATH_UPSTREAM: &str =
	r#"[{"universe":[{"name":"A"},{"name":"B"},{"name":"C"}]},[{"markPx":"100"},{"markPx":"200"},{"markPx":"300"}]]"#;

async fn json_path_params_proxy() -> (Proxy, MockServer) {
	let upstream = MockServer::start(|_| MockResponse::json(JSON_PATH_UPSTREAM)).await;
	let mut route = upstream_route("POST", "/mainnet/:index", &upstream.url("/jsonpath-params"));
	route.base.json_path = Some("$.[1][{:index}]".into());
	(start(base_config(vec![route])).await, upstream)
}

#[tokio::test]
async fn substitutes_path_params_before_applying_json_path() {
	let (proxy, _upstream) = json_path_params_proxy().await;
	let response = client()
		.post(proxy.url("/mainnet/1"))
		.header("content-type", "application/json")
		.body(r#"{"type":"metaAndAssetCtxs","dex":"xyz"}"#)
		.send()
		.await
		.unwrap();
	assert_eq!(response.status(), 200);
	assert_eq!(response.text().await.unwrap(), r#"{"markPx":"200"}"#);
}

#[tokio::test]
async fn includes_the_substituted_json_path_in_query_json_errors() {
	let (proxy, _upstream) = json_path_params_proxy().await;
	let response = client()
		.post(proxy.url("/mainnet/99"))
		.header("content-type", "application/json")
		.body(r#"{"type":"metaAndAssetCtxs","dex":"xyz"}"#)
		.send()
		.await
		.unwrap();
	assert_eq!(response.status(), 500);
	let raw = response.text().await.unwrap();
	assert!(raw.contains("Query JSON (originator: config) error: JSONPath $.[1][99] returned null"), "{raw}");
	assert!(!raw.contains("originator: unknown"));
	assert!(!raw.contains("{:index}"));
}

#[tokio::test]
async fn invalid_user_json_path_returns_the_operator_json_path_result_with_400() {
	let picked = "PICKED_BY_OPERATOR_SUPPLIED_JSON_PATH";
	let not_picked = "NOT_PICKED_BY_OPERATOR_SUPPLIED_JSON_PATH";
	let body = format!(r#"{{"picked":"{picked}","notPicked":"{not_picked}"}}"#);
	let upstream = MockServer::start(move |_| MockResponse::json(body.clone())).await;
	let mut route = upstream_route("GET", "/query-json-privacy", &upstream.url("/query-json-privacy"));
	route.base.json_path = Some("$.picked".into());
	let proxy = start(base_config(vec![route])).await;

	let response = client()
		.get(proxy.url("/query-json-privacy"))
		.header("x-seda-json-path", "$.invalidPath")
		.send()
		.await
		.unwrap();
	assert_eq!(response.status(), 400);
	let raw = response.text().await.unwrap();
	let parsed = serde_json_free::parse(&raw);
	assert!(parsed.get("data").is_none());
	assert_eq!(parsed.get("_tag").and_then(Json::as_str), Some("QueryJsonError"));
	assert!(raw.contains("Query JSON (originator: header) error: JSONPath $.invalidPath returned null"));
	assert!(!raw.contains("originator: unknown"));
	assert!(raw.contains(picked));
	assert!(!raw.contains(not_picked));
}

async fn health(proxy: &Proxy) -> (u16, Json) {
	let response = client().get(proxy.url("/status/health")).send().await.unwrap();
	let status = response.status().as_u16();
	(status, serde_json_free::parse(&response.text().await.unwrap()))
}

fn metrics(body: &Json) -> (String, f64, f64) {
	let metrics = body.get("metrics").unwrap();
	assert!(metrics.get("uptime").and_then(Json::as_str).is_some());
	(
		body.get("status").and_then(Json::as_str).unwrap().to_string(),
		metrics.get("requests").and_then(Json::as_f64).unwrap(),
		metrics.get("errors").and_then(Json::as_f64).unwrap(),
	)
}

#[tokio::test]
async fn status_health_counts_proxy_requests_and_errors() {
	let upstream = MockServer::start(|request| {
		if request.query().contains("fail=true") {
			MockResponse::json(r#"{"noDataKey":"error"}"#)
		} else {
			MockResponse::json(r#"{"data":"hello"}"#)
		}
	})
	.await;
	let mut route = upstream_route("GET", "", &upstream.url(""));
	route.base.json_path = Some("$.data".into());
	let proxy = start(base_config(vec![route])).await;

	let (status, body) = health(&proxy).await;
	assert_eq!(status, 200);
	assert_eq!(metrics(&body), ("healthy".into(), 0.0, 0.0));

	client().get(proxy.url("")).send().await.unwrap();
	let (status, body) = health(&proxy).await;
	assert_eq!(status, 200);
	assert_eq!(metrics(&body), ("healthy".into(), 1.0, 0.0));

	client().get(proxy.url("?fail=true")).send().await.unwrap();
	let (status, body) = health(&proxy).await;
	assert_eq!(status, 200);
	assert_eq!(metrics(&body), ("healthy".into(), 2.0, 1.0));
}

fn expected_info() -> String {
	serde_json_free::canonical(&format!(
		r#"{{"pubKey":"{TEST_PUBLIC_KEY}","fastConfig":{{"enable":true,"allowedClients":[],"maxProofAgeMs":1000}},"version":"{}","chainId":"{CHAIN_ID}","rpcChainId":"{CHAIN_ID}"}}"#,
		env!("CARGO_PKG_VERSION")
	))
}

#[tokio::test]
async fn status_info_returns_the_public_key() {
	let upstream = MockServer::start(|_| MockResponse::json("{}")).await;
	let proxy = start(base_config(vec![upstream_route("GET", "", &upstream.url(""))])).await;

	let response = client().get(proxy.url("/status/info")).send().await.unwrap();
	assert_eq!(response.text().await.unwrap(), expected_info());
}

#[tokio::test]
async fn status_endpoints_can_be_secured_with_an_api_key() {
	let upstream = MockServer::start(|_| MockResponse::json("{}")).await;
	let mut config = base_config(vec![upstream_route("GET", "", &upstream.url(""))]);
	config.status_endpoints.api_key = Some(StatusApiKey {
		header: "X-API-Key".into(),
		secret: "secret".into(),
	});
	let proxy = start(config).await;

	for path in ["/status/info", "/status/health"] {
		let response = client().get(proxy.url(path)).send().await.unwrap();
		assert_eq!(response.status(), 401);
		assert_eq!(response.text().await.unwrap(), "Unauthorized");
	}

	let info = client()
		.get(proxy.url("/status/info"))
		.header("X-API-Key", "secret")
		.send()
		.await
		.unwrap();
	assert_eq!(info.text().await.unwrap(), expected_info());

	let response = client()
		.get(proxy.url("/status/health"))
		.header("X-API-Key", "secret")
		.send()
		.await
		.unwrap();
	let body = serde_json_free::parse(&response.text().await.unwrap());
	assert_eq!(metrics(&body), ("healthy".into(), 0.0, 0.0));
}

#[tokio::test]
async fn multi_fans_out_to_configured_upstream_routes_by_path() {
	let upstream = MockServer::start(|request| match request.path() {
		"/prices/a" => MockResponse::json(r#"{"venue":"a","price":1}"#),
		_ => MockResponse::json(r#"{"venue":"b","price":2}"#),
	})
	.await;
	let mut config = base_config(vec![
		upstream_route("GET", "/prices/a", &upstream.url("/prices/a")),
		upstream_route("GET", "/prices/b", &upstream.url("/prices/b")),
	]);
	config.multi_endpoint.enable = true;
	let proxy = start(config).await;

	let response = client()
		.post(proxy.url("/multi"))
		.header("content-type", "application/json")
		.body(r#"{"a":{"path":"/prices/a"},"b":{"path":"/prices/b"}}"#)
		.send()
		.await
		.unwrap();
	assert_eq!(response.status(), 200);
	assert!(response.headers().contains_key("x-seda-signature"));
	assert_eq!(
		response.text().await.unwrap(),
		r#"{"a":{"venue":"a","price":1},"b":{"venue":"b","price":2}}"#
	);
}

#[tokio::test]
async fn multi_fans_out_to_a_trailing_wildcard_upstream_route() {
	let upstream = MockServer::start(|request| {
		assert_eq!(request.path(), "/api/coffee/hot");
		MockResponse::json(r#"{"title":"latte"}"#)
	})
	.await;
	let mut config = base_config(vec![upstream_route("GET", "/api/*", &upstream.url("/api/{*}"))]);
	config.multi_endpoint.enable = true;
	let proxy = start(config).await;

	let response = client()
		.post(proxy.url("/multi"))
		.header("content-type", "application/json")
		.body(r#"{"coffee":{"path":"/api/coffee/hot"}}"#)
		.send()
		.await
		.unwrap();
	assert_eq!(response.status(), 200);
	assert_eq!(response.text().await.unwrap(), r#"{"coffee":{"title":"latte"}}"#);
}

#[tokio::test]
async fn unmatched_routes_and_methods_follow_elysia() {
	let upstream = MockServer::start(|_| MockResponse::json(r#"{"ok":true}"#)).await;
	let proxy = start(base_config(vec![upstream_route("GET", "/only-get/:id", &upstream.url("/x/{:id}"))])).await;

	let response = client().get(proxy.url("/nope")).send().await.unwrap();
	assert_eq!(response.status(), 404);
	assert_eq!(response.headers()["content-type"], "text/plain;charset=UTF-8");
	assert_eq!(response.text().await.unwrap(), "NOT_FOUND");

	let response = client().post(proxy.url("/only-get/1")).send().await.unwrap();
	assert_eq!(response.status(), 404);

	let response = client().head(proxy.url("/only-get/1")).send().await.unwrap();
	assert_eq!(response.status(), 200);
	// The upstream is asked with HEAD too, so the proxied body is empty.
	assert_eq!(response.headers()["content-length"], "0");
	assert_eq!(upstream.requests().last().unwrap().method, "HEAD");

	let info = client().get(proxy.url("/status/info")).send().await.unwrap().text().await.unwrap();
	let response = client().head(proxy.url("/status/info")).send().await.unwrap();
	assert_eq!(response.headers()["content-length"], info.len().to_string().as_str());

	let response = client().get(proxy.url("/only-get/a%20b/")).send().await.unwrap();
	assert_eq!(response.status(), 200);
	assert_eq!(upstream.requests().last().unwrap().path(), "/x/a%20b");
}
