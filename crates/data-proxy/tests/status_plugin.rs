//! Port of `status-plugin/status-plugin.test.ts`.

mod common;

use std::sync::Arc;

use common::{base_config, data_proxy, MockResponse, MockServer, TEST_PUBLIC_KEY};
use data_proxy::js::json::{self, Value};
use data_proxy::services::socket_health::{now_millis, SocketHealthRegistry};
use data_proxy::status_plugin::status_context::StatusContext;
use data_proxy::status_plugin::status_plugin::StatusPlugin;
use data_proxy_sdk::DataProxy;

const CHAIN_ID: &str = "seda-1-devnet";

async fn chain(network: &'static str) -> MockServer {
	MockServer::start(move |_| MockResponse::json(format!(r#"{{"result":{{"node_info":{{"network":"{network}"}}}}}}"#))).await
}

async fn health(registry: &SocketHealthRegistry, fast_only: bool, max_unhealthy: Option<f64>, data_proxy: DataProxy) -> (u16, Value) {
	let mut config = base_config(vec![]);
	config.fast_only = fast_only;
	config.status_endpoints.max_unhealthy = max_unhealthy;
	let plugin = StatusPlugin {
		context: Arc::new(StatusContext::new(TEST_PUBLIC_KEY.into(), None)),
		data_proxy: Arc::new(data_proxy),
		config: Arc::new(config),
		socket_health: registry.clone(),
	};
	let response = plugin.health().await;
	(response.status, json::parse(&response.body_text()).unwrap())
}

fn sockets(body: &Value) -> Vec<(String, String)> {
	let Some(Value::Array(sockets)) = body.get("sockets") else { panic!("no sockets in {}", json::stringify(body)) };
	sockets
		.iter()
		.map(|socket| {
			assert!(socket.get("disconnectedForMs").and_then(Value::as_f64).is_some());
			(
				socket.get("module").and_then(Value::as_str).unwrap().to_string(),
				socket.get("venue").and_then(Value::as_str).unwrap().to_string(),
			)
		})
		.collect()
}

fn status(body: &Value) -> &str {
	body.get("status").and_then(Value::as_str).unwrap()
}

#[tokio::test]
async fn returns_200_when_fast_only_and_no_socket_is_past_the_grace() {
	let registry = SocketHealthRegistry::new();
	registry.track("okx", "okx", Arc::new(now_millis));

	let (code, body) = health(&registry, true, None, data_proxy(None, None)).await;

	assert_eq!(code, 200);
	assert_eq!(status(&body), "healthy");
	assert!(body.get("sockets").is_none());
}

#[tokio::test]
async fn returns_a_non_200_status_when_a_socket_has_been_down_for_the_grace() {
	let registry = SocketHealthRegistry::new();
	registry.track("binance-main", "binance", Arc::new(|| 0.0));

	let (code, body) = health(&registry, true, None, data_proxy(None, None)).await;

	assert_eq!(code, 500);
	assert_eq!(status(&body), "unhealthy");
	assert_eq!(sockets(&body), vec![("binance-main".to_string(), "binance".to_string())]);
}

#[tokio::test]
async fn keeps_the_rpc_check_when_fast_only_is_off() {
	let rpc = chain(CHAIN_ID).await;
	let (code, _) = health(&SocketHealthRegistry::new(), false, None, data_proxy(Some(rpc.url("")), Some(CHAIN_ID))).await;
	assert_eq!(code, 200);

	let wrong = chain("wrong-chain").await;
	let (code, body) = health(&SocketHealthRegistry::new(), false, None, data_proxy(Some(wrong.url("")), Some(CHAIN_ID))).await;
	assert_eq!(code, 500);
	assert_eq!(status(&body), "unhealthy");
	assert!(body.get("sockets").is_none());
}

#[tokio::test]
async fn stays_up_while_stale_sockets_are_within_max_unhealthy() {
	let registry = SocketHealthRegistry::new();
	registry.track("binance", "binance", Arc::new(|| 0.0));

	let (code, body) = health(&registry, true, Some(1.0), data_proxy(None, None)).await;
	assert_eq!(code, 200);
	assert_eq!(status(&body), "healthy");
	assert_eq!(sockets(&body), vec![("binance".to_string(), "binance".to_string())]);

	registry.track("okx", "okx", Arc::new(|| 0.0));
	let (code, body) = health(&registry, true, Some(1.0), data_proxy(None, None)).await;
	assert_eq!(code, 500);
	assert_eq!(status(&body), "unhealthy");
	assert_eq!(sockets(&body).len(), 2);
}
