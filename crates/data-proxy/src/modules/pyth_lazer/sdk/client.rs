//! `PythLazerClient` from `@pythnetwork/pyth-lazer-sdk`.

use std::sync::Arc;

use super::transport::PoolTransport;
use super::url_util::{parse_url, search_params_set};
use super::websocket_pool::{ConnectionListener, Listener, MessageListener, WebSocketPool, WebSocketPoolConfig};
use crate::js::json::{parse, Value};
use crate::server::Headers;
use crate::services::http_client::{self, RequestInit};

pub const DEFAULT_METADATA_SERVICE_URL: &str = "https://pyth.dourolabs.app";

pub struct PythLazerClientConfig {
	pub token: String,
	pub metadata_service_url: Option<String>,
	pub web_socket_pool_config: WebSocketPoolConfig,
}

pub struct PythLazerClient {
	metadata_service_url: String,
	token: String,
	wsp: Arc<WebSocketPool>,
}

/// The `message` of a `"TypeError: ..."` style error string.
fn error_message(error: &str) -> &str {
	error.strip_prefix("TypeError: ").unwrap_or(error)
}

impl PythLazerClient {
	/// `PythLazerClient.create(config)`: resolves once one pool connection is
	/// open. `Err` is the thrown error as `${error}`.
	pub async fn create(config: PythLazerClientConfig, transport: Arc<dyn PoolTransport>) -> Result<PythLazerClient, String> {
		let metadata_service_url = config
			.metadata_service_url
			.unwrap_or_else(|| DEFAULT_METADATA_SERVICE_URL.to_string())
			.trim_end_matches('/')
			.to_string();
		let wsp = WebSocketPool::create(config.web_socket_pool_config, &config.token, transport).await?;
		Ok(PythLazerClient {
			metadata_service_url,
			token: config.token,
			wsp,
		})
	}

	pub fn pool(&self) -> &Arc<WebSocketPool> {
		&self.wsp
	}

	/// Messages deduplicated across the redundant connections.
	pub fn add_message_listener(&self, handler: MessageListener) {
		self.wsp.add_message_listener(handler);
	}

	/// `Err` is the thrown error's message.
	pub fn subscribe(&self, request: &Value) -> Result<(), String> {
		if request.get("type").and_then(Value::as_str) != Some("subscribe") {
			return Err("Request must be a subscribe request".to_string());
		}
		self.wsp.add_subscription(request);
		Ok(())
	}

	pub fn unsubscribe(&self, subscription_id: f64) {
		self.wsp.remove_subscription(subscription_id);
	}

	pub fn add_all_connections_down_listener(&self, handler: Listener) {
		self.wsp.add_all_connections_down_listener(handler);
	}

	pub fn add_connection_restored_listener(&self, handler: Listener) {
		self.wsp.add_connection_restored_listener(handler);
	}

	pub fn add_connection_timeout_listener(&self, handler: ConnectionListener) {
		self.wsp.add_connection_timeout_listener(handler);
	}

	pub fn add_connection_reconnect_listener(&self, handler: ConnectionListener) {
		self.wsp.add_connection_reconnect_listener(handler);
	}

	pub fn shutdown(&self) {
		self.wsp.shutdown();
	}

	/// `getSymbols({ query })`: `GET {metadataServiceUrl}/v1/symbols?query=...`
	/// with the Bearer token. `Err` is the thrown error as `${error}`.
	pub async fn get_symbols(&self, query: Option<&str>) -> Result<Value, String> {
		let mut url = parse_url(&format!("{}/v1/symbols", self.metadata_service_url))?;
		if let Some(query) = query.filter(|query| !query.is_empty()) {
			search_params_set(&mut url, "query", query);
		}
		self.fetch_symbols(url.as_str())
			.await
			.map_err(|message| format!("Error: Failed to fetch symbols: {message}"))
	}

	async fn fetch_symbols(&self, url: &str) -> Result<Value, String> {
		let mut headers = Headers::new();
		headers.set("authorization", &format!("Bearer {}", self.token));
		let init = RequestInit {
			method: "GET".to_string(),
			headers,
			body: None,
		};
		let response = http_client::request(url, init)
			.await
			.map_err(|error| error_message(&error.error).to_string())?;
		if !response.ok() {
			let status = response.status;
			let text = response.text().await.map_err(|error| error_message(&error).to_string())?;
			return Err(format!("HTTP error! status: {status} - {text}"));
		}
		let text = response.text().await.map_err(|error| error_message(&error).to_string())?;
		parse(&text).map_err(|error| error.message)
	}
}
