//! `WebSocketPool` from `@pythnetwork/pyth-lazer-sdk`: N redundant
//! [`ResilientWebSocket`]s whose messages are deduplicated before reaching the
//! listeners.

use std::collections::VecDeque;
use std::sync::{Arc, Weak};
use std::time::Duration;

use ahash::HashSet;
use indexmap::IndexMap;
use parking_lot::Mutex;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::js_string;
use super::resilient_websocket::{ErrorCallback, ResilientWebSocket, ResilientWebSocketCallbacks};
use super::transport::PoolTransport;
use super::url_util::add_auth_token_to_web_socket_url;
use crate::js::json::{parse, stringify, Object, Value};
use crate::js::number::number_to_string;
use crate::modules::pyth_lazer::errors::LazerError;

pub const DEFAULT_NUM_CONNECTIONS: usize = 4;
pub const DEFAULT_STREAM_SERVICE_0_URL: &str = "wss://pyth-lazer-0.dourolabs.app/v1/stream";
pub const DEFAULT_STREAM_SERVICE_1_URL: &str = "wss://pyth-lazer-1.dourolabs.app/v1/stream";
pub const DEDUPE_TTL: Duration = Duration::from_secs(10);
pub const CHECK_CONNECTION_STATES_INTERVAL: Duration = Duration::from_millis(100);

/// Receives every deduplicated JSON message. `Err` is a thrown error's message.
pub type MessageListener = Arc<dyn Fn(&Value) -> Result<(), String> + Send + Sync>;
pub type Listener = Arc<dyn Fn() + Send + Sync>;
/// `(connectionIndex, endpoint)`.
pub type ConnectionListener = Arc<dyn Fn(usize, &str) + Send + Sync>;

#[derive(Clone, Default)]
pub struct WebSocketPoolConfig {
	pub urls: Option<Vec<String>>,
	pub num_connections: Option<usize>,
	pub on_web_socket_pool_error: Option<ErrorCallback>,
	pub on_web_socket_error: Option<ErrorCallback>,
}

/// `TTLCache({ ttl: 10s })` of message texts. Entries share one TTL, so
/// insertion order is expiry order.
#[derive(Default)]
struct DedupeCache {
	seen: HashSet<Arc<str>>,
	order: VecDeque<(Instant, Arc<str>)>,
}

impl DedupeCache {
	/// `false` when `key` was seen within the TTL; otherwise records it.
	fn insert(&mut self, key: &str, now: Instant) -> bool {
		while let Some((expires, _)) = self.order.front() {
			if *expires > now {
				break;
			}
			if let Some((_, expired)) = self.order.pop_front() {
				self.seen.remove(&expired);
			}
		}
		if self.seen.contains(key) {
			return false;
		}
		let key: Arc<str> = Arc::from(key);
		self.seen.insert(key.clone());
		self.order.push_back((now + DEDUPE_TTL, key));
		true
	}
}

#[derive(Default)]
struct PoolState {
	rws_pool: Vec<ResilientWebSocket>,
	/// subscriptionId -> serialised subscribe request, in insertion order.
	subscriptions: IndexMap<String, String>,
	all_connections_down_listeners: Vec<Listener>,
	connection_restored_listeners: Vec<Listener>,
	connection_timeout_listeners: Vec<ConnectionListener>,
	connection_reconnect_listeners: Vec<ConnectionListener>,
	error_handler: Option<ErrorCallback>,
	was_all_down: bool,
	is_shutdown: bool,
}

pub struct WebSocketPool {
	state: Mutex<PoolState>,
	message_listeners: Mutex<Arc<Vec<MessageListener>>>,
	cache: Mutex<DedupeCache>,
	check_connection_states_interval: Mutex<Option<JoinHandle<()>>>,
}

impl WebSocketPool {
	fn new() -> Arc<WebSocketPool> {
		let pool = Arc::new(WebSocketPool {
			state: Mutex::new(PoolState {
				was_all_down: true,
				..PoolState::default()
			}),
			message_listeners: Mutex::new(Arc::new(Vec::new())),
			cache: Mutex::new(DedupeCache::default()),
			check_connection_states_interval: Mutex::new(None),
		});
		let weak = Arc::downgrade(&pool);
		*pool.check_connection_states_interval.lock() = Some(tokio::spawn(async move {
			let mut interval = tokio::time::interval_at(
				Instant::now() + CHECK_CONNECTION_STATES_INTERVAL,
				CHECK_CONNECTION_STATES_INTERVAL,
			);
			loop {
				interval.tick().await;
				match weak.upgrade() {
					Some(pool) => pool.check_connection_states(),
					None => return,
				}
			}
		}));
		pool
	}

	/// `WebSocketPool.create(config, token)`: starts every connection and
	/// resolves once one of them is open. `Err` is the thrown error as `${error}`.
	pub async fn create(
		config: WebSocketPoolConfig,
		token: &str,
		transport: Arc<dyn PoolTransport>,
	) -> Result<Arc<WebSocketPool>, String> {
		let urls = config
			.urls
			.unwrap_or_else(|| vec![DEFAULT_STREAM_SERVICE_0_URL.to_string(), DEFAULT_STREAM_SERVICE_1_URL.to_string()]);
		let pool = WebSocketPool::new();
		pool.state.lock().error_handler = config.on_web_socket_pool_error.clone();

		let num_connections = config.num_connections.unwrap_or(DEFAULT_NUM_CONNECTIONS);
		for connection_index in 0..num_connections {
			let base_url = if urls.is_empty() { None } else { urls.get(connection_index % urls.len()) };
			let url = match base_url.map(|base_url| add_auth_token_to_web_socket_url(base_url, token)) {
				Some(Ok(url)) if !url.is_empty() => url,
				Some(Err(error)) => {
					pool.shutdown();
					return Err(error);
				}
				_ => {
					pool.shutdown();
					return Err("Error: URLs must not be null or empty".to_string());
				}
			};
			let rws = ResilientWebSocket::new(&url, transport.clone());
			pool.attach(&rws, connection_index, &url, config.on_web_socket_error.clone());
			pool.state.lock().rws_pool.push(rws.clone());
			rws.start_web_socket();
		}

		tracing::debug!(
			_name = "pyth-lazer",
			"Started WebSocketPool with {num_connections} connections. Waiting for at least one to connect..."
		);
		while !pool.is_any_connection_established() && !pool.is_shutdown() {
			tokio::time::sleep(Duration::from_millis(100)).await;
		}
		tracing::debug!(_name = "pyth-lazer", "At least one WebSocket connection is established. WebSocketPool is ready.");
		Ok(pool)
	}

	fn attach(self: &Arc<Self>, rws: &ResilientWebSocket, connection_index: usize, endpoint: &str, on_error: Option<ErrorCallback>) {
		let pool = Arc::downgrade(self);
		let socket = rws.clone();
		let reconnect_endpoint = endpoint.to_string();
		let on_reconnect = move || {
			let Some(pool) = pool.upgrade() else { return };
			let (listeners, requests) = {
				let state = pool.state.lock();
				if socket.ws_user_closed() || state.is_shutdown {
					return;
				}
				let requests: Vec<String> = state.subscriptions.values().cloned().collect();
				(state.connection_reconnect_listeners.clone(), requests)
			};
			for listener in listeners {
				listener(connection_index, &reconnect_endpoint);
			}
			for request in requests {
				if let Err(error) = socket.send(&request) {
					tracing::debug!(_name = "pyth-lazer", %error, "Failed to resend subscription on reconnect");
				}
			}
		};

		let pool = Arc::downgrade(self);
		let timeout_endpoint = endpoint.to_string();
		let on_timeout = move || {
			let Some(pool) = pool.upgrade() else { return };
			let listeners = pool.state.lock().connection_timeout_listeners.clone();
			for listener in listeners {
				listener(connection_index, &timeout_endpoint);
			}
		};

		let pool: Weak<WebSocketPool> = Arc::downgrade(self);
		let on_message = move |raw: &str| {
			if let Some(pool) = pool.upgrade() {
				pool.dedupe_handler(raw);
			}
		};

		rws.set_callbacks(ResilientWebSocketCallbacks {
			on_error,
			on_message: Arc::new(on_message),
			on_reconnect: Arc::new(on_reconnect),
			on_timeout: Arc::new(on_timeout),
		});
	}

	fn emit_pool_error(&self, message: &str, context: &str) {
		tracing::debug!(_name = "pyth-lazer", error = %message, "{context}");
		let handler = self.state.lock().error_handler.clone();
		if let Some(handler) = handler {
			handler(&LazerError::new(message));
		}
	}

	/// `handleErrorMessages`: the parsed message, or the error it is turned into.
	fn handle_error_messages(data: &str) -> Result<Value, String> {
		let message = parse(data).map_err(|error| error.message)?;
		match &message {
			Value::Null => Err("Cannot read properties of null (reading 'type')".to_string()),
			Value::Object(object) => match object.get("type").and_then(Value::as_str) {
				Some("subscriptionError") => Err(format!(
					"Error occurred for subscription ID {}: {}",
					js_string(object.get("subscriptionId")),
					js_string(object.get("error"))
				)),
				Some("error") => Err(format!("Error: {}", js_string(object.get("error")))),
				_ => Ok(message),
			},
			_ => Ok(message),
		}
	}

	/// Drops messages already received on another connection within the TTL,
	/// then hands the parsed message to every listener.
	pub fn dedupe_handler(&self, data: &str) {
		if !self.cache.lock().insert(data, Instant::now()) {
			return;
		}
		let message = match Self::handle_error_messages(data) {
			Ok(message) => message,
			Err(error) => {
				self.emit_pool_error(&error, "Error in WebSocketPool dedupeHandler");
				return;
			}
		};
		let listeners = self.message_listeners.lock().clone();
		let mut first_error = None;
		for listener in listeners.iter() {
			if let Err(error) = listener(&message) {
				first_error.get_or_insert(error);
			}
		}
		if let Some(error) = first_error {
			self.emit_pool_error(&error, "Error in WebSocketPool message handler");
		}
	}

	pub fn send_request(&self, request: &str) {
		let rws_pool = {
			let state = self.state.lock();
			if state.is_shutdown {
				return;
			}
			state.rws_pool.clone()
		};
		for rws in rws_pool {
			if let Err(error) = rws.send(request) {
				self.emit_pool_error(&error, "Failed to send WebSocket request");
			}
		}
	}

	pub fn add_subscription(&self, request: &Value) {
		if self.is_shutdown() {
			return;
		}
		if request.get("type").and_then(Value::as_str) != Some("subscribe") {
			self.emit_pool_error("Request must be a subscribe request", "WebSocketPool error");
			return;
		}
		let serialized = stringify(request);
		let key = js_string(request.get("subscriptionId"));
		self.state.lock().subscriptions.insert(key, serialized.clone());
		self.send_request(&serialized);
	}

	pub fn remove_subscription(&self, subscription_id: f64) {
		{
			let mut state = self.state.lock();
			if state.is_shutdown {
				return;
			}
			state.subscriptions.shift_remove(&number_to_string(subscription_id));
		}
		let mut request = Object::with_capacity(2);
		request.insert("subscriptionId", Value::Number(subscription_id));
		request.insert("type", Value::from("unsubscribe"));
		self.send_request(&stringify(&Value::object(request)));
	}

	pub fn add_message_listener(&self, handler: MessageListener) {
		let mut listeners = self.message_listeners.lock();
		let mut next = Vec::clone(&listeners);
		next.push(handler);
		*listeners = Arc::new(next);
	}

	pub fn add_all_connections_down_listener(&self, handler: Listener) {
		self.state.lock().all_connections_down_listeners.push(handler);
	}

	pub fn add_connection_restored_listener(&self, handler: Listener) {
		self.state.lock().connection_restored_listeners.push(handler);
	}

	pub fn add_connection_timeout_listener(&self, handler: ConnectionListener) {
		self.state.lock().connection_timeout_listeners.push(handler);
	}

	pub fn add_connection_reconnect_listener(&self, handler: ConnectionListener) {
		self.state.lock().connection_reconnect_listeners.push(handler);
	}

	fn rws_pool(&self) -> Vec<ResilientWebSocket> {
		self.state.lock().rws_pool.clone()
	}

	pub fn are_all_connections_down(&self) -> bool {
		self.rws_pool().iter().all(|ws| !ws.is_connected() || ws.is_reconnecting())
	}

	pub fn is_any_connection_established(&self) -> bool {
		self.rws_pool().iter().any(ResilientWebSocket::is_connected)
	}

	pub fn is_shutdown(&self) -> bool {
		self.state.lock().is_shutdown
	}

	fn check_connection_states(&self) {
		if self.is_shutdown() {
			return;
		}
		let all_down = self.are_all_connections_down();
		let (down, restored) = {
			let mut state = self.state.lock();
			if all_down && !state.was_all_down {
				state.was_all_down = true;
				(state.all_connections_down_listeners.clone(), Vec::new())
			} else if !all_down && state.was_all_down {
				state.was_all_down = false;
				(Vec::new(), state.connection_restored_listeners.clone())
			} else {
				(Vec::new(), Vec::new())
			}
		};
		for listener in down.iter().chain(&restored) {
			listener();
		}
	}

	pub fn shutdown(&self) {
		let rws_pool = {
			let mut state = self.state.lock();
			if state.is_shutdown {
				return;
			}
			state.is_shutdown = true;
			state.subscriptions.clear();
			state.all_connections_down_listeners.clear();
			state.connection_restored_listeners.clear();
			state.connection_timeout_listeners.clear();
			state.connection_reconnect_listeners.clear();
			state.error_handler = None;
			std::mem::take(&mut state.rws_pool)
		};
		*self.message_listeners.lock() = Arc::new(Vec::new());
		for rws in rws_pool {
			rws.close_web_socket();
		}
		if let Some(interval) = self.check_connection_states_interval.lock().take() {
			interval.abort();
		}
	}
}
