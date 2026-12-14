//! `ResilientWebSocket` from `@pythnetwork/pyth-lazer-sdk`: one socket that
//! reconnects with exponential backoff and treats 5s without a message or
//! ping as a dead connection.

use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use parking_lot::Mutex;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::transport::{PoolSocketEvents, PoolTransport};
use crate::modules::pyth_lazer::errors::LazerError;
use crate::modules::shared::ws_transport::{WsEvents, WsSocket, OPEN};

pub const DEFAULT_HEARTBEAT_TIMEOUT_DURATION_MS: u64 = 5000;
pub const DEFAULT_MAX_RETRY_DELAY_MS: f64 = 1000.0;
pub const DEFAULT_LOG_AFTER_RETRY_COUNT: u32 = 10;

pub type ErrorCallback = Arc<dyn Fn(&LazerError) + Send + Sync>;

pub struct ResilientWebSocketCallbacks {
	pub on_error: Option<ErrorCallback>,
	pub on_message: Arc<dyn Fn(&str) + Send + Sync>,
	pub on_reconnect: Arc<dyn Fn() + Send + Sync>,
	pub on_timeout: Arc<dyn Fn() + Send + Sync>,
}

#[derive(Default)]
struct State {
	ws_client: Option<Arc<dyn WsSocket>>,
	ws_user_closed: bool,
	ws_failed_attempts: u32,
	heartbeat_deadline: Option<Instant>,
	heartbeat_task: Option<JoinHandle<()>>,
	retry_timeout: Option<JoinHandle<()>>,
	is_reconnecting: bool,
}

struct Inner {
	endpoint: String,
	transport: Arc<dyn PoolTransport>,
	heartbeat_timeout: Duration,
	max_retry_delay_ms: f64,
	log_after_retry_count: u32,
	callbacks: OnceLock<ResilientWebSocketCallbacks>,
	state: Mutex<State>,
}

#[derive(Clone)]
pub struct ResilientWebSocket {
	inner: Arc<Inner>,
}

impl ResilientWebSocket {
	pub fn new(endpoint: &str, transport: Arc<dyn PoolTransport>) -> Self {
		ResilientWebSocket {
			inner: Arc::new(Inner {
				endpoint: endpoint.to_string(),
				transport,
				heartbeat_timeout: Duration::from_millis(DEFAULT_HEARTBEAT_TIMEOUT_DURATION_MS),
				max_retry_delay_ms: DEFAULT_MAX_RETRY_DELAY_MS,
				log_after_retry_count: DEFAULT_LOG_AFTER_RETRY_COUNT,
				callbacks: OnceLock::new(),
				state: Mutex::new(State::default()),
			}),
		}
	}

	pub fn endpoint(&self) -> &str {
		&self.inner.endpoint
	}

	/// Sets `onError`/`onMessage`/`onReconnect`/`onTimeout`. Call once, before `start_web_socket`.
	pub fn set_callbacks(&self, callbacks: ResilientWebSocketCallbacks) {
		let _ = self.inner.callbacks.set(callbacks);
	}

	pub fn is_reconnecting(&self) -> bool {
		self.inner.state.lock().is_reconnecting
	}

	pub fn is_connected(&self) -> bool {
		self.inner.state.lock().ws_client.as_ref().is_some_and(|client| client.ready_state() == OPEN)
	}

	pub fn ws_user_closed(&self) -> bool {
		self.inner.state.lock().ws_user_closed
	}

	/// Sends when connected, otherwise drops the message. `Err` is what `ws.send` threw.
	pub fn send(&self, data: &str) -> Result<(), String> {
		let client = {
			let state = self.inner.state.lock();
			state.ws_client.clone().filter(|client| client.ready_state() == OPEN)
		};
		match client {
			Some(client) => client.send(data),
			None => {
				tracing::debug!(_name = "pyth-lazer", endpoint = %self.inner.endpoint, "WebSocket is not connected. Cannot send message.");
				Ok(())
			}
		}
	}

	pub fn start_web_socket(&self) {
		self.inner.start_web_socket();
	}

	pub fn close_web_socket(&self) {
		let client = {
			let mut state = self.inner.state.lock();
			state.ws_user_closed = true;
			Inner::clear_heartbeat(&mut state);
			state.ws_client.take()
		};
		if let Some(client) = client {
			client.close();
		}
	}

	/// `retryDelayMs()` for the current failure count.
	pub fn retry_delay_ms(&self) -> f64 {
		self.inner.retry_delay_ms(self.inner.state.lock().ws_failed_attempts)
	}
}

impl Inner {
	fn callbacks(&self) -> Option<&ResilientWebSocketCallbacks> {
		self.callbacks.get()
	}

	fn retry_delay_ms(&self, failed_attempts: u32) -> f64 {
		if failed_attempts >= 10 {
			return self.max_retry_delay_ms;
		}
		(2f64.powi(failed_attempts as i32) * 10.0).min(self.max_retry_delay_ms)
	}

	fn start_web_socket(self: &Arc<Self>) {
		let mut state = self.state.lock();
		if state.ws_user_closed || state.ws_client.is_some() {
			return;
		}
		if let Some(retry) = state.retry_timeout.take() {
			retry.abort();
		}
		let listener = Arc::new(SocketListener {
			rws: Arc::downgrade(self),
		});
		// Stored under the lock so socket events, which take it too, see the new client.
		state.ws_client = Some(self.transport.open(&self.endpoint, listener));
	}

	fn clear_heartbeat(state: &mut State) {
		state.heartbeat_deadline = None;
		if let Some(task) = state.heartbeat_task.take() {
			task.abort();
		}
	}

	fn reset_heartbeat(self: &Arc<Self>, state: &mut State) {
		state.heartbeat_deadline = Some(Instant::now() + self.heartbeat_timeout);
		if state.heartbeat_task.is_some() {
			return;
		}
		let rws = Arc::downgrade(self);
		state.heartbeat_task = Some(tokio::spawn(async move {
			loop {
				let deadline = {
					let Some(rws) = rws.upgrade() else { return };
					let Some(deadline) = rws.state.lock().heartbeat_deadline else { return };
					deadline
				};
				tokio::time::sleep_until(deadline).await;
				let Some(rws) = rws.upgrade() else { return };
				let client = {
					let mut state = rws.state.lock();
					match state.heartbeat_deadline {
						Some(current) if current > Instant::now() => continue,
						None => return,
						Some(_) => {}
					}
					state.heartbeat_deadline = None;
					state.heartbeat_task = None;
					state.ws_client.clone()
				};
				rws.on_heartbeat_timeout(client);
				return;
			}
		}));
	}

	fn on_heartbeat_timeout(&self, client: Option<Arc<dyn WsSocket>>) {
		tracing::debug!(_name = "pyth-lazer", endpoint = %self.endpoint, "Connection timed out. Reconnecting...");
		if let Some(callbacks) = self.callbacks() {
			(callbacks.on_timeout)();
		}
		// The close event triggers the reconnect.
		if let Some(client) = client {
			client.close();
		}
	}

	fn handle_reconnect(self: &Arc<Self>, state: &mut State) {
		if state.ws_user_closed {
			return;
		}
		Self::clear_heartbeat(state);
		if let Some(retry) = state.retry_timeout.take() {
			retry.abort();
		}
		state.ws_failed_attempts += 1;
		state.ws_client = None;
		state.is_reconnecting = true;
		let delay = self.retry_delay_ms(state.ws_failed_attempts);
		if state.ws_failed_attempts % self.log_after_retry_count == 0 {
			tracing::debug!(
				_name = "pyth-lazer",
				endpoint = %self.endpoint,
				"Connection closed unexpectedly or because of timeout. Reconnecting after {delay}ms."
			);
		}
		let rws = Arc::downgrade(self);
		state.retry_timeout = Some(tokio::spawn(async move {
			tokio::time::sleep(Duration::from_secs_f64(delay / 1000.0)).await;
			if let Some(rws) = rws.upgrade() {
				rws.state.lock().retry_timeout = None;
				rws.start_web_socket();
			}
		}));
	}
}

struct SocketListener {
	rws: Weak<Inner>,
}

impl WsEvents for SocketListener {
	fn on_open(&self) {
		let Some(rws) = self.rws.upgrade() else { return };
		{
			let mut state = rws.state.lock();
			state.ws_failed_attempts = 0;
			state.is_reconnecting = false;
			rws.reset_heartbeat(&mut state);
		}
		if let Some(callbacks) = rws.callbacks() {
			(callbacks.on_reconnect)();
		}
	}

	fn on_message(&self, raw: &str) {
		let Some(rws) = self.rws.upgrade() else { return };
		rws.reset_heartbeat(&mut rws.state.lock());
		if let Some(callbacks) = rws.callbacks() {
			(callbacks.on_message)(raw);
		}
	}

	fn on_error(&self) {
		self.on_error_event("WebSocket error");
	}

	fn on_close(&self, code: u16, _reason: &str, _was_clean: bool) {
		let Some(rws) = self.rws.upgrade() else { return };
		let mut state = rws.state.lock();
		if state.ws_user_closed {
			return;
		}
		if state.ws_failed_attempts % rws.log_after_retry_count == 0 {
			tracing::debug!(_name = "pyth-lazer", endpoint = %rws.endpoint, "WebSocket connection closed unexpectedly: Code: {code}");
		}
		rws.handle_reconnect(&mut state);
	}
}

impl PoolSocketEvents for SocketListener {
	fn on_ping(&self) {
		let Some(rws) = self.rws.upgrade() else { return };
		rws.reset_heartbeat(&mut rws.state.lock());
	}

	fn on_error_event(&self, message: &str) {
		let Some(rws) = self.rws.upgrade() else { return };
		if let Some(on_error) = rws.callbacks().and_then(|callbacks| callbacks.on_error.clone()) {
			on_error(&LazerError::new(message));
		}
	}
}
