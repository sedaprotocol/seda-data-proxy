//! `statusPlugin`: `/{root}`, `/{root}/health` and `/{root}/info`.

use std::sync::Arc;

use data_proxy_sdk::DataProxy;

use super::status_context::StatusContext;
use crate::config::config_parser::Config;
use crate::js::json::{stringify, Object, Value};
use crate::server::{App, Handler, RequestContext, Response};
use crate::services::get_rpc_chain_id::get_rpc_chain_id;
use crate::services::socket_health::{now_millis, SocketHealthRegistry, WS_DISCONNECT_GRACE_MS};

pub struct StatusPlugin {
	pub context: Arc<StatusContext>,
	pub data_proxy: Arc<DataProxy>,
	pub config: Arc<Config>,
	pub socket_health: SocketHealthRegistry,
}

impl StatusPlugin {
	fn authorized(&self, request: &RequestContext) -> bool {
		match &self.config.status_endpoints.api_key {
			Some(api_key) => request.header(&api_key.header) == Some(api_key.secret.as_str()),
			None => true,
		}
	}

	pub fn endpoints(&self) -> Response {
		let root = &self.config.status_endpoints.root;
		let mut body = Object::new();
		body.insert(
			"endpoints",
			Value::array(vec![Value::from(format!("{root}/health")), Value::from(format!("{root}/info"))]),
		);
		Response::json(200, stringify(&Value::object(body)))
	}

	pub async fn health(&self) -> Response {
		let report = self.socket_health.read(now_millis(), WS_DISCONNECT_GRACE_MS);
		for socket in &report.newly_stale {
			tracing::error!(
				fatal = true,
				module = %socket.module,
				venue = %socket.venue,
				disconnectedForMs = socket.disconnected_for_ms,
				"Websocket disconnected past health grace"
			);
		}

		let max_unhealthy = self.config.status_endpoints.max_unhealthy.unwrap_or(0.0);
		let mut healthy = report.stale.len() as f64 <= max_unhealthy;

		if !self.config.fast_only {
			let chain_id = get_rpc_chain_id(&self.data_proxy.options.rpc_url).await;
			let has_correct_chain_id = match (&chain_id, &self.data_proxy.options.chain_id) {
				(Ok(Some(network)), Some(expected)) => network.as_str() == Some(expected.as_str()),
				(Ok(None), None) => true,
				_ => false,
			};
			healthy = healthy && has_correct_chain_id;
		}

		let mut body = Object::new();
		body.insert("status", Value::from(if healthy { "healthy" } else { "unhealthy" }));
		body.insert("metrics", self.context.metrics());
		if !report.stale.is_empty() {
			let sockets = report
				.stale
				.iter()
				.map(|socket| {
					let mut entry = Object::new();
					entry.insert("module", Value::from(socket.module.as_str()));
					entry.insert("venue", Value::from(socket.venue.as_str()));
					entry.insert("disconnectedForMs", Value::Number(socket.disconnected_for_ms));
					Value::object(entry)
				})
				.collect();
			body.insert("sockets", Value::array(sockets));
		}
		Response::json(if healthy { 200 } else { 500 }, stringify(&Value::object(body)))
	}

	pub async fn info(&self) -> Response {
		let rpc_url = &self.data_proxy.options.rpc_url;
		// `None` is an `undefined` network, which drops the key.
		let rpc_chain_id = if rpc_url.is_empty() {
			Some(Value::Null)
		} else {
			get_rpc_chain_id(rpc_url).await.unwrap_or(Some(Value::Null))
		};
		let mut body = Object::new();
		body.insert("pubKey", Value::from(self.context.public_key()));
		body.insert("fastConfig", self.context.fast_config());
		body.insert("version", Value::from(env!("CARGO_PKG_VERSION")));
		if let Some(chain_id) = &self.data_proxy.options.chain_id {
			body.insert("chainId", Value::from(chain_id.as_str()));
		}
		if let Some(rpc_chain_id) = rpc_chain_id {
			body.insert("rpcChainId", rpc_chain_id);
		}
		Response::json(200, stringify(&Value::object(body)))
	}

	/// Registers the routes on `app` and logs where they are.
	pub fn register(self: Arc<Self>, app: &mut App) {
		let root = self.config.status_endpoints.root.clone();
		let route = |plugin: Arc<Self>, endpoint: &'static str| -> Handler {
			Arc::new(move |request: RequestContext| {
				let plugin = plugin.clone();
				Box::pin(async move {
					if !plugin.authorized(&request) {
						return Ok(Response::text(401, "Unauthorized"));
					}
					Ok(match endpoint {
						"health" => plugin.health().await,
						"info" => plugin.info().await,
						_ => plugin.endpoints(),
					})
				})
			})
		};
		app.add_grouped(&root, "GET", "", route(self.clone(), ""));
		app.add_grouped(&root, "GET", "health", route(self.clone(), "health"));
		app.add_grouped(&root, "GET", "info", route(self, "info"));
		tracing::info!("Status endpoints: /{root}/health, /{root}/info");
	}
}
