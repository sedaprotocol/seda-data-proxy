//! The parts of `@dxfeed/dxlink-websocket-client` and `@dxfeed/dxlink-feed`
//! (0.8.1) the dxFeed module uses: `DXLinkWebSocketClient`, its channels, the
//! default connector and scheduler, and `DXLinkFeed`.
//!
//! The JS classes call their listeners synchronously. Here the client is a
//! plain state machine owned by one task: socket events and timer fires come
//! back to that task as [`ClientInput`]s, and listener calls are queued as
//! [`ClientEvent`]s (with the state the JS listeners read captured at emit
//! time) for the owner to drain after each call.

use std::collections::VecDeque;
use std::sync::Arc;

use ahash::HashMap;
use indexmap::{IndexMap, IndexSet};
use tokio::task::JoinHandle;

use crate::js::json::{parse, stringify, Object, Value};
use crate::js::number::{number_to_string, string_to_number};
use crate::modules::shared::json::spread_object;
use crate::modules::shared::now_millis;
use crate::modules::shared::ws_transport::{WsEvents, WsSocket, WsTransport};

/// `DXLINK_WS_PROTOCOL_VERSION`.
pub const DXLINK_WS_PROTOCOL_VERSION: &str = "0.1";
pub const CLIENT_VERSION: &str = "DXF-JS/0.8.1";

const SCHEDULER_KEY_RECONNECT: &str = "DXLWS_RECONNECT";
const SCHEDULER_KEY_SETUP_TIMEOUT: &str = "DXLWS_SETUP_TIMEOUT";
const SCHEDULER_KEY_AUTH_STATE_TIMEOUT: &str = "DXLWS_AUTH_STATE_TIMEOUT";
const SCHEDULER_KEY_TIMEOUT: &str = "DXLWS_TIMEOUT";
const SCHEDULER_KEY_KEEPALIVE: &str = "DXLWS_KEEPALIVE";

const FEED_SERVICE_NAME: &str = "FEED";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionState {
	NotConnected,
	Connecting,
	Connected,
}

impl ConnectionState {
	pub fn as_str(self) -> &'static str {
		match self {
			ConnectionState::NotConnected => "NOT_CONNECTED",
			ConnectionState::Connecting => "CONNECTING",
			ConnectionState::Connected => "CONNECTED",
		}
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthState {
	Unauthorized,
	Authorizing,
	Authorized,
	/// `DXLinkAuthState[state]` for an `AUTH_STATE` the enum does not know (`undefined`).
	Unknown,
}

impl AuthState {
	pub fn as_str(self) -> &'static str {
		match self {
			AuthState::Unauthorized => "UNAUTHORIZED",
			AuthState::Authorizing => "AUTHORIZING",
			AuthState::Authorized => "AUTHORIZED",
			AuthState::Unknown => "undefined",
		}
	}

	fn from_server(state: Option<&Value>) -> AuthState {
		match state.and_then(Value::as_str) {
			Some("UNAUTHORIZED") => AuthState::Unauthorized,
			Some("AUTHORIZING") => AuthState::Authorizing,
			Some("AUTHORIZED") => AuthState::Authorized,
			_ => AuthState::Unknown,
		}
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelState {
	Requested,
	Opened,
	Closed,
}

impl ChannelState {
	pub fn as_str(self) -> &'static str {
		match self {
			ChannelState::Requested => "REQUESTED",
			ChannelState::Opened => "OPENED",
			ChannelState::Closed => "CLOSED",
		}
	}
}

/// `DXLinkError`: `type` and `message` as received (absent when the server omitted them).
#[derive(Clone, Debug)]
pub struct DxLinkError {
	pub kind: Option<Value>,
	pub message: Option<Value>,
}

impl DxLinkError {
	fn local(kind: &str, message: impl Into<String>) -> Self {
		DxLinkError {
			kind: Some(Value::from(kind)),
			message: Some(Value::from(message.into())),
		}
	}

	pub fn to_value(&self) -> Value {
		let mut object = Object::with_capacity(2);
		if let Some(kind) = &self.kind {
			object.insert("type", kind.clone());
		}
		if let Some(message) = &self.message {
			object.insert("message", message.clone());
		}
		Value::object(object)
	}
}

/// `DXLinkConnectionDetails`.
#[derive(Clone, Debug)]
pub struct ConnectionDetails {
	pub protocol_version: &'static str,
	pub client_version: &'static str,
	pub server_version: Option<Value>,
	pub client_keepalive_timeout: Option<f64>,
	pub server_keepalive_timeout: Option<Value>,
}

impl Default for ConnectionDetails {
	fn default() -> Self {
		ConnectionDetails {
			protocol_version: DXLINK_WS_PROTOCOL_VERSION,
			client_version: CLIENT_VERSION,
			server_version: None,
			client_keepalive_timeout: None,
			server_keepalive_timeout: None,
		}
	}
}

/// `DXLinkWebSocketClientConfig` (without logger/scheduler/connector factory).
#[derive(Clone, Debug)]
pub struct DxLinkClientConfig {
	/// Seconds.
	pub keepalive_interval: f64,
	pub keepalive_timeout: f64,
	pub accept_keepalive_timeout: f64,
	pub action_timeout: f64,
	/// `-1` retries forever.
	pub max_reconnect_attempts: f64,
}

impl Default for DxLinkClientConfig {
	fn default() -> Self {
		DxLinkClientConfig {
			keepalive_interval: 30.0,
			keepalive_timeout: 60.0,
			accept_keepalive_timeout: 60.0,
			action_timeout: 10.0,
			max_reconnect_attempts: -1.0,
		}
	}
}

/// What arrives back at the owning task.
#[derive(Debug)]
pub enum ClientInput {
	Socket { id: u64, event: SocketEvent },
	/// Some scheduled timer is due; see [`DxLinkClient::run_next_due_timer`].
	Timer,
}

/// Result of [`DxLinkClient::run_next_due_timer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimerOutcome {
	Idle,
	Ran,
	/// A feed's pending-subscriptions flush, which the feed owner runs.
	FeedProcessPendings(u64),
}

#[derive(Debug)]
pub enum SocketEvent {
	Open,
	Message(String),
	Error,
	Close { reason: String },
}

pub type InputSink = Arc<dyn Fn(ClientInput) + Send + Sync>;

/// A listener call of the JS client.
#[derive(Clone, Debug)]
pub enum ClientEvent {
	/// Connection state listener; `details` is `getConnectionDetails()` at emit time.
	ConnectionState {
		state: ConnectionState,
		prev: ConnectionState,
		details: ConnectionDetails,
	},
	/// Auth state listener; `connection_state` is `getConnectionState()` at emit time.
	AuthState {
		state: AuthState,
		prev: AuthState,
		connection_state: ConnectionState,
	},
	Error(DxLinkError),
	ChannelState {
		channel: u64,
		state: ChannelState,
		prev: ChannelState,
	},
	ChannelMessage {
		channel: u64,
		message: Arc<Object>,
	},
	ChannelError {
		channel: u64,
		error: DxLinkError,
	},
}

/// `setTimeout` delay coercion: anything outside `[1, 2^31 - 1]` (or NaN) becomes 1ms.
fn node_timeout(ms: f64) -> std::time::Duration {
	let ms = if (1.0..=2_147_483_647.0).contains(&ms) { ms } else { 1.0 };
	std::time::Duration::from_secs_f64(ms / 1000.0)
}

/// `Math.max(a, b)`.
fn js_max(a: f64, b: f64) -> f64 {
	if a.is_nan() || b.is_nan() {
		f64::NAN
	} else {
		a.max(b)
	}
}

/// `x * 1000` with JS `ToNumber` for the server's `keepaliveTimeout ?? 60`.
fn keepalive_timeout_millis(value: Option<&Value>) -> f64 {
	let seconds = match value {
		None | Some(Value::Null) => 60.0,
		Some(Value::Number(n)) => *n,
		Some(Value::Bool(b)) => f64::from(u8::from(*b)),
		Some(Value::String(s)) => string_to_number(&s.to_lossy()),
		Some(Value::Array(_)) | Some(Value::Object(_)) => f64::NAN,
	};
	seconds * 1000.0
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum TimerAction {
	Reconnect,
	SetupTimeout,
	AuthStateTimeout,
	Timeout(f64),
	Keepalive,
	FeedProcessPendings(u64),
}

struct ScheduledTask {
	generation: u64,
	deadline: tokio::time::Instant,
	action: TimerAction,
	handle: JoinHandle<()>,
}

/// `DefaultDXLinkScheduler`: one timer per key, rescheduling replaces it.
struct Scheduler {
	tasks: HashMap<String, ScheduledTask>,
	next_generation: u64,
	sink: InputSink,
}

impl Scheduler {
	fn schedule(&mut self, key: &str, action: TimerAction, delay_ms: f64) {
		self.cancel(key);
		self.next_generation += 1;
		let generation = self.next_generation;
		let sink = self.sink.clone();
		let deadline = tokio::time::Instant::now() + node_timeout(delay_ms);
		let handle = tokio::spawn(async move {
			tokio::time::sleep_until(deadline).await;
			sink(ClientInput::Timer);
		});
		self.tasks.insert(
			key.to_string(),
			ScheduledTask {
				generation,
				deadline,
				action,
				handle,
			},
		);
	}

	fn cancel(&mut self, key: &str) {
		if let Some(task) = self.tasks.remove(key) {
			task.handle.abort();
		}
	}

	fn clear(&mut self) {
		for (_, task) in self.tasks.drain() {
			task.handle.abort();
		}
	}

	fn has(&self, key: &str) -> bool {
		self.tasks.contains_key(key)
	}

	/// The earliest due timer, ties broken by scheduling order like Node's timer lists.
	fn take_next_due(&mut self) -> Option<TimerAction> {
		let now = tokio::time::Instant::now();
		let key = self
			.tasks
			.iter()
			.filter(|(_, task)| task.deadline <= now)
			.min_by_key(|(_, task)| (task.deadline, task.generation))
			.map(|(key, _)| key.clone())?;
		self.tasks.remove(&key).map(|task| task.action)
	}
}

impl Drop for Scheduler {
	fn drop(&mut self) {
		self.clear();
	}
}

struct SocketEvents {
	id: u64,
	sink: InputSink,
}

impl WsEvents for SocketEvents {
	fn on_open(&self) {
		(self.sink)(ClientInput::Socket {
			id: self.id,
			event: SocketEvent::Open,
		});
	}

	fn on_message(&self, raw: &str) {
		(self.sink)(ClientInput::Socket {
			id: self.id,
			event: SocketEvent::Message(raw.to_string()),
		});
	}

	fn on_error(&self) {
		(self.sink)(ClientInput::Socket {
			id: self.id,
			event: SocketEvent::Error,
		});
	}

	fn on_close(&self, _code: u16, reason: &str, _was_clean: bool) {
		(self.sink)(ClientInput::Socket {
			id: self.id,
			event: SocketEvent::Close {
				reason: reason.to_string(),
			},
		});
	}
}

/// `DefaultDXLinkWebSocketConnector`. Events of a socket the connector has
/// stopped are ignored, like the removed JS listeners.
struct Connector {
	url: String,
	socket: Option<(u64, Arc<dyn WsSocket>)>,
	is_available: bool,
}

/// `DXLinkWebSocketChannel`. `listening` is false once `clear()` dropped the
/// message and state listeners.
struct Channel {
	id: u64,
	service: String,
	parameters: Object,
	reconnect: bool,
	status: ChannelState,
	listening: bool,
}

/// `DXLinkWebSocketClient`.
pub struct DxLinkClient {
	config: DxLinkClientConfig,
	transport: Arc<dyn WsTransport>,
	sink: InputSink,
	scheduler: Scheduler,
	connector: Option<Connector>,
	next_socket_id: u64,
	connection_state: ConnectionState,
	connection_details: ConnectionDetails,
	auth_state: AuthState,
	is_first_auth_state: bool,
	last_setted_auth_token: Option<String>,
	last_received_millis: f64,
	last_sent_millis: f64,
	reconnect_attempts: f64,
	global_channel_id: u64,
	channels: IndexMap<u64, Channel>,
	events: VecDeque<ClientEvent>,
}

impl DxLinkClient {
	pub fn new(config: DxLinkClientConfig, transport: Arc<dyn WsTransport>, sink: InputSink) -> Self {
		DxLinkClient {
			config,
			transport,
			scheduler: Scheduler {
				tasks: HashMap::default(),
				next_generation: 0,
				sink: sink.clone(),
			},
			sink,
			connector: None,
			next_socket_id: 0,
			connection_state: ConnectionState::NotConnected,
			connection_details: ConnectionDetails::default(),
			auth_state: AuthState::Unauthorized,
			is_first_auth_state: true,
			last_setted_auth_token: None,
			last_received_millis: 0.0,
			last_sent_millis: 0.0,
			reconnect_attempts: 0.0,
			global_channel_id: 1,
			channels: IndexMap::new(),
			events: VecDeque::new(),
		}
	}

	/// Next queued listener call.
	pub fn next_event(&mut self) -> Option<ClientEvent> {
		self.events.pop_front()
	}

	pub fn connection_state(&self) -> ConnectionState {
		self.connection_state
	}

	pub fn connection_details(&self) -> &ConnectionDetails {
		&self.connection_details
	}

	pub fn auth_state(&self) -> AuthState {
		self.auth_state
	}

	pub fn channel_state(&self, channel: u64) -> Option<ChannelState> {
		self.channels.get(&channel).map(|channel| channel.status)
	}

	pub fn connect(&mut self, url: &str) {
		if self.connector.as_ref().is_some_and(|connector| connector.url == url) {
			return;
		}
		self.disconnect();
		self.set_connection_state(ConnectionState::Connecting);
		self.connector = Some(Connector {
			url: url.to_string(),
			socket: None,
			is_available: false,
		});
		self.connector_start();
	}

	pub fn reconnect(&mut self) {
		if self.config.max_reconnect_attempts >= 0.0 && self.reconnect_attempts >= self.config.max_reconnect_attempts {
			tracing::warn!(_name = "dxfeed", "[DXLinkWebSocketClient] Max reconnect attempts reached");
			self.disconnect();
			return;
		}
		if self.connection_state == ConnectionState::NotConnected || self.connector.is_none() {
			return;
		}
		self.connector_stop();
		self.scheduler.clear();
		self.connection_details = ConnectionDetails::default();
		self.last_received_millis = 0.0;
		self.last_sent_millis = 0.0;
		self.is_first_auth_state = true;
		self.reconnect_attempts += 1.0;

		self.set_connection_state(ConnectionState::Connecting);
		let ids: Vec<u64> = self.channels.keys().copied().collect();
		for id in ids {
			let channel = &self.channels[&id];
			if channel.status == ChannelState::Closed {
				continue;
			}
			if !channel.reconnect {
				self.channel_process_status_closed(id);
				continue;
			}
			self.channel_set_status(id, ChannelState::Requested);
		}

		self.scheduler.schedule(SCHEDULER_KEY_RECONNECT, TimerAction::Reconnect, self.reconnect_attempts * 1000.0);
	}

	pub fn disconnect(&mut self) {
		if self.connection_state == ConnectionState::NotConnected {
			return;
		}
		self.connector_stop();
		self.connector = None;
		self.scheduler.clear();
		self.connection_details = ConnectionDetails::default();
		self.last_received_millis = 0.0;
		self.last_sent_millis = 0.0;
		self.is_first_auth_state = true;
		self.reconnect_attempts = 0.0;

		self.set_connection_state(ConnectionState::NotConnected);
		self.set_auth_state(AuthState::Unauthorized);
	}

	pub fn set_auth_token(&mut self, token: &str) {
		self.last_setted_auth_token = Some(token.to_string());
		if self.connection_state == ConnectionState::Connected {
			self.send_auth_message(token.to_string());
		}
	}

	/// `openChannel(service, parameters)` with `reconnect: true`; returns the channel id.
	pub fn open_channel(&mut self, service: &str, parameters: Object) -> u64 {
		let id = self.global_channel_id;
		self.global_channel_id += 2;
		self.channels.insert(
			id,
			Channel {
				id,
				service: service.to_string(),
				parameters,
				reconnect: true,
				status: ChannelState::Requested,
				listening: true,
			},
		);
		if self.connection_state == ConnectionState::Connected && self.auth_state == AuthState::Authorized {
			self.channel_request(id);
		}
		id
	}

	/// `channel.send({ type, ...payload })`.
	pub fn channel_send(&mut self, channel: u64, message_type: &str, payload: &Object) -> Result<(), &'static str> {
		if self.channel_state(channel) != Some(ChannelState::Opened) {
			return Err("Channel is not ready");
		}
		let mut message = Object::with_capacity(payload.len() + 2);
		message.insert("type", Value::from(message_type));
		message.insert("channel", Value::Number(channel as f64));
		message.extend_from(payload);
		self.send_message(message);
		Ok(())
	}

	/// `channel.close()`.
	pub fn channel_close(&mut self, channel: u64) {
		match self.channel_state(channel) {
			None | Some(ChannelState::Closed) => return,
			Some(_) => {}
		}
		self.channel_set_status(channel, ChannelState::Closed);
		if let Some(channel) = self.channels.get_mut(&channel) {
			channel.listening = false;
		}
		let mut message = Object::with_capacity(2);
		message.insert("type", Value::from("CHANNEL_CANCEL"));
		message.insert("channel", Value::Number(channel as f64));
		self.send_message(message);
	}

	fn schedule_feed_pendings(&mut self, key: &str, channel: u64, delay_ms: f64) {
		self.scheduler.schedule(key, TimerAction::FeedProcessPendings(channel), delay_ms);
	}

	fn scheduler_cancel(&mut self, key: &str) {
		self.scheduler.cancel(key);
	}

	fn scheduler_has(&self, key: &str) -> bool {
		self.scheduler.has(key)
	}

	/// Handles a socket event. Returns nothing; listener calls are queued.
	pub fn handle_socket(&mut self, id: u64, event: SocketEvent) {
		let current = self
			.connector
			.as_ref()
			.and_then(|connector| connector.socket.as_ref())
			.is_some_and(|(socket_id, _)| *socket_id == id);
		if !current {
			return;
		}
		match event {
			SocketEvent::Open => {
				if let Some(connector) = self.connector.as_mut() {
					connector.is_available = true;
				}
				self.process_transport_open();
			}
			SocketEvent::Message(raw) => {
				if !self.connector.as_ref().is_some_and(|connector| connector.is_available) {
					return;
				}
				match parse_message(&raw) {
					Ok(message) => self.process_message(message),
					Err(error) => tracing::error!(_name = "dxfeed", error = %error, "dxLink message parsing failed"),
				}
			}
			SocketEvent::Error => {
				self.connector_stop();
				self.process_transport_close("Unable to connect".to_string(), true);
			}
			SocketEvent::Close { reason } => {
				self.connector_stop();
				self.process_transport_close(reason, false);
			}
		}
	}

	/// Runs the earliest due timer. Call until it returns `Idle`, draining
	/// events in between.
	pub fn run_next_due_timer(&mut self) -> TimerOutcome {
		let Some(action) = self.scheduler.take_next_due() else {
			return TimerOutcome::Idle;
		};
		match action {
			TimerAction::FeedProcessPendings(channel) => return TimerOutcome::FeedProcessPendings(channel),
			TimerAction::Reconnect => self.connector_start(),
			TimerAction::SetupTimeout => self.action_timeout("No setup message received for "),
			TimerAction::AuthStateTimeout => self.action_timeout("No auth state message received for "),
			TimerAction::Timeout(timeout_millis) => self.timeout_check(timeout_millis),
			TimerAction::Keepalive => {
				self.send_message(control_message("KEEPALIVE"));
				self.schedule_keepalive();
			}
		}
		TimerOutcome::Ran
	}

	fn connector_start(&mut self) {
		let Some(connector) = self.connector.as_mut() else {
			return;
		};
		if connector.socket.is_some() {
			return;
		}
		self.next_socket_id += 1;
		let id = self.next_socket_id;
		let socket = self.transport.connect(&connector.url);
		connector.socket = Some((id, socket.clone()));
		socket.listen(Arc::new(SocketEvents {
			id,
			sink: self.sink.clone(),
		}));
	}

	fn connector_stop(&mut self) {
		let Some(connector) = self.connector.as_mut() else {
			return;
		};
		let Some((_, socket)) = connector.socket.take() else {
			return;
		};
		connector.is_available = false;
		socket.close();
	}

	fn connector_send(&self, message: &Object) {
		let Some(connector) = self.connector.as_ref() else {
			return;
		};
		let Some((_, socket)) = connector.socket.as_ref() else {
			return;
		};
		if !connector.is_available {
			return;
		}
		let _ = socket.send(&stringify(&Value::object(message.clone())));
	}

	fn set_connection_state(&mut self, state: ConnectionState) {
		let prev = self.connection_state;
		if prev == state {
			return;
		}
		self.connection_state = state;
		self.events.push_back(ClientEvent::ConnectionState {
			state,
			prev,
			details: self.connection_details.clone(),
		});
	}

	fn set_auth_state(&mut self, state: AuthState) {
		let prev = self.auth_state;
		self.auth_state = state;
		self.events.push_back(ClientEvent::AuthState {
			state,
			prev,
			connection_state: self.connection_state,
		});
	}

	fn send_message(&mut self, message: Object) {
		self.connector_send(&message);
		self.schedule_keepalive();
		self.last_sent_millis = now_millis();
	}

	fn send_auth_message(&mut self, token: String) {
		self.set_auth_state(AuthState::Authorizing);
		let mut message = control_message("AUTH");
		message.insert("token", Value::from(token));
		self.send_message(message);
	}

	fn publish_error(&mut self, error: DxLinkError) {
		self.events.push_back(ClientEvent::Error(error));
	}

	fn process_message(&mut self, message: Arc<Object>) {
		self.last_received_millis = now_millis();
		if self.last_received_millis - self.last_sent_millis >= self.config.keepalive_interval * 1000.0 {
			self.send_message(control_message("KEEPALIVE"));
		}

		let message_type = message.get("type").and_then(Value::as_str).unwrap_or_default().to_string();
		let channel = message.get("channel").and_then(Value::as_f64).unwrap_or(f64::NAN);
		if channel == 0.0 && matches!(message_type.as_str(), "SETUP" | "KEEPALIVE" | "AUTH" | "AUTH_STATE" | "ERROR") {
			match message_type.as_str() {
				"SETUP" => return self.process_setup_message(&message),
				"AUTH_STATE" => return self.process_auth_state_message(&message),
				"ERROR" => {
					return self.publish_error(DxLinkError {
						kind: message.get("error").cloned(),
						message: message.get("message").cloned(),
					})
				}
				"KEEPALIVE" => return,
				_ => {}
			}
		} else if channel != 0.0 {
			let id = (channel >= 1.0 && channel.fract() == 0.0 && channel < 9_007_199_254_740_992.0).then_some(channel as u64);
			let Some(id) = id.filter(|id| self.channels.contains_key(id)) else {
				let message = stringify(&Value::Object(message));
				tracing::warn!(
					_name = "dxfeed",
					frame = %message,
					"[DXLinkWebSocketClient] Received lifecycle message for unknown channel"
				);
				return;
			};
			match message_type.as_str() {
				"CHANNEL_OPENED" => self.channel_set_status(id, ChannelState::Opened),
				"CHANNEL_CLOSED" => self.channel_process_status_closed(id),
				"ERROR" => self.events.push_back(ClientEvent::ChannelError {
					channel: id,
					error: DxLinkError {
						kind: message.get("error").cloned(),
						message: message.get("message").cloned(),
					},
				}),
				"CHANNEL_REQUEST" | "CHANNEL_CANCEL" => {}
				_ => {
					if self.channels[&id].listening {
						self.events.push_back(ClientEvent::ChannelMessage { channel: id, message });
					}
				}
			}
			return;
		}

		tracing::warn!(_name = "dxfeed", r#type = %message_type, "[DXLinkWebSocketClient] Unhandeled message");
	}

	fn process_setup_message(&mut self, setup: &Object) {
		self.scheduler.cancel(SCHEDULER_KEY_SETUP_TIMEOUT);

		if matches!(self.connection_state, ConnectionState::Connecting | ConnectionState::Connected) {
			self.connection_details = ConnectionDetails {
				server_version: setup.get("version").cloned(),
				client_keepalive_timeout: Some(self.config.keepalive_timeout),
				server_keepalive_timeout: setup.get("keepaliveTimeout").cloned(),
				..self.connection_details.clone()
			};
			self.reconnect_attempts = 0.0;
			if self.last_setted_auth_token.is_none() {
				self.set_connection_state(ConnectionState::Connected);
			}
		}

		let timeout_millis = keepalive_timeout_millis(setup.get("keepaliveTimeout"));
		self.schedule_timeout_check(timeout_millis, timeout_millis);
	}

	fn process_auth_state_message(&mut self, message: &Object) {
		self.scheduler.cancel(SCHEDULER_KEY_AUTH_STATE_TIMEOUT);
		let state = message.get("state");
		let state_str = state.and_then(Value::as_str);

		if self.is_first_auth_state {
			self.is_first_auth_state = false;
		} else if state_str == Some("UNAUTHORIZED") {
			self.last_setted_auth_token = None;
		}

		if state_str == Some("AUTHORIZED") {
			self.set_connection_state(ConnectionState::Connected);
			self.request_active_channels();
		}

		self.set_auth_state(AuthState::from_server(state));
	}

	fn request_active_channels(&mut self) {
		let ids: Vec<u64> = self.channels.keys().copied().collect();
		for id in ids {
			if self.channels[&id].status == ChannelState::Closed {
				self.channels.shift_remove(&id);
				continue;
			}
			self.channel_request(id);
		}
	}

	fn process_transport_open(&mut self) {
		let mut setup = control_message("SETUP");
		setup.insert(
			"version",
			Value::from(format!(
				"{}-{}",
				self.connection_details.protocol_version, self.connection_details.client_version
			)),
		);
		setup.insert("keepaliveTimeout", Value::Number(self.config.keepalive_timeout));
		setup.insert("acceptKeepaliveTimeout", Value::Number(self.config.accept_keepalive_timeout));

		let action_timeout_ms = self.config.action_timeout * 1000.0;
		self.scheduler.schedule(SCHEDULER_KEY_SETUP_TIMEOUT, TimerAction::SetupTimeout, action_timeout_ms);
		self.send_message(setup);
		self.scheduler.schedule(SCHEDULER_KEY_AUTH_STATE_TIMEOUT, TimerAction::AuthStateTimeout, action_timeout_ms);

		if let Some(token) = self.last_setted_auth_token.clone() {
			self.send_auth_message(token);
		}
	}

	fn action_timeout(&mut self, prefix: &str) {
		let message_text = format!("{prefix}{}s", number_to_string(self.config.action_timeout));
		let mut message = control_message("ERROR");
		message.insert("error", Value::from("TIMEOUT"));
		message.insert("message", Value::from(message_text.as_str()));
		self.send_message(message);
		self.publish_error(DxLinkError::local("TIMEOUT", format!("{message_text} from server")));
		self.reconnect();
	}

	/// The connector reports every close with an `error` flag, so the
	/// `UNKNOWN` error is always published.
	fn process_transport_close(&mut self, reason: String, _error: bool) {
		self.publish_error(DxLinkError::local("UNKNOWN", reason));

		if self.auth_state == AuthState::Unauthorized {
			self.last_setted_auth_token = None;
			self.disconnect();
			return;
		}
		self.reconnect();
	}

	fn schedule_timeout_check(&mut self, timeout_millis: f64, delay_ms: f64) {
		self.scheduler.schedule(SCHEDULER_KEY_TIMEOUT, TimerAction::Timeout(timeout_millis), delay_ms);
	}

	fn timeout_check(&mut self, timeout_millis: f64) {
		let no_keepalive_duration = now_millis() - self.last_received_millis;
		if no_keepalive_duration >= timeout_millis {
			let mut message = control_message("ERROR");
			message.insert("error", Value::from("TIMEOUT"));
			message.insert(
				"message",
				Value::from(format!("No keepalive received for {}ms", number_to_string(no_keepalive_duration))),
			);
			self.send_message(message);
			self.reconnect();
			return;
		}
		let next_timeout = js_max(200.0, timeout_millis - no_keepalive_duration);
		self.schedule_timeout_check(timeout_millis, next_timeout);
	}

	fn schedule_keepalive(&mut self) {
		self.scheduler.schedule(
			SCHEDULER_KEY_KEEPALIVE,
			TimerAction::Keepalive,
			self.config.keepalive_interval * 1000.0,
		);
	}

	fn channel_request(&mut self, id: u64) {
		let Some(channel) = self.channels.get(&id) else {
			return;
		};
		let mut message = Object::with_capacity(4);
		message.insert("type", Value::from("CHANNEL_REQUEST"));
		message.insert("channel", Value::Number(channel.id as f64));
		message.insert("service", Value::from(channel.service.as_str()));
		message.insert("parameters", Value::object(channel.parameters.clone()));
		self.send_message(message);
		self.channel_set_status(id, ChannelState::Requested);
	}

	fn channel_process_status_closed(&mut self, id: u64) {
		self.channel_set_status(id, ChannelState::Closed);
		if let Some(channel) = self.channels.get_mut(&id) {
			channel.listening = false;
		}
	}

	fn channel_set_status(&mut self, id: u64, state: ChannelState) {
		let Some(channel) = self.channels.get_mut(&id) else {
			return;
		};
		if channel.status == state {
			return;
		}
		let prev = channel.status;
		channel.status = state;
		if channel.listening {
			self.events.push_back(ClientEvent::ChannelState { channel: id, state, prev });
		}
	}
}

fn control_message(message_type: &str) -> Object {
	let mut message = Object::with_capacity(4);
	message.insert("type", Value::from(message_type));
	message.insert("channel", Value::Number(0.0));
	message
}

/// The connector's `handleMessage` checks.
fn parse_message(raw: &str) -> Result<Arc<Object>, String> {
	let message = parse(raw).map_err(|error| format!("SyntaxError: {error}"))?;
	let object = match message {
		Value::Object(object) => object,
		Value::Null => return Err("TypeError: Cannot read properties of null (reading 'type')".into()),
		Value::Array(_) => return Err("Error: Unexpected message type: undefined".into()),
		other => return Err(format!("Error: Unexpected message: {}", other.type_of())),
	};
	match object.get("type") {
		Some(Value::String(_)) => {}
		other => {
			return Err(format!(
				"Error: Unexpected message type: {}",
				other.map(Value::type_of).unwrap_or("undefined")
			))
		}
	}
	match object.get("channel") {
		Some(Value::Number(_)) => Ok(object),
		other => Err(format!(
			"Error: Unexpected message channel: {}",
			other.map(Value::type_of).unwrap_or("undefined")
		)),
	}
}

// ---------------------------------------------------------------------------
// FEED service
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeedContract {
	Auto,
	Ticker,
	History,
	Stream,
}

impl FeedContract {
	pub fn as_str(self) -> &'static str {
		match self {
			FeedContract::Auto => "AUTO",
			FeedContract::Ticker => "TICKER",
			FeedContract::History => "HISTORY",
			FeedContract::Stream => "STREAM",
		}
	}
}

pub const FEED_DATA_FORMAT_FULL: &str = "FULL";
pub const FEED_DATA_FORMAT_COMPACT: &str = "COMPACT";

/// A `{ type, symbol }` subscription.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Subscription {
	pub event_type: String,
	pub symbol: String,
}

impl Subscription {
	/// `getSubscriptionKey`.
	pub fn key(&self) -> String {
		format!("{}:{}", self.event_type, self.symbol)
	}

	fn to_value(&self) -> Value {
		let mut object = Object::with_capacity(2);
		object.insert("type", Value::from(self.event_type.as_str()));
		object.insert("symbol", Value::from(self.symbol.as_str()));
		Value::object(object)
	}
}

/// `FeedAcceptConfig`.
#[derive(Clone, Debug, Default)]
pub struct FeedAcceptConfig {
	pub accept_aggregation_period: Option<f64>,
	pub accept_data_format: Option<&'static str>,
	pub accept_event_fields: Option<Object>,
}

/// `FeedConfig` as last received in `FEED_CONFIG`.
#[derive(Clone, Debug)]
pub struct FeedConfig {
	pub aggregation_period: Value,
	pub data_format: Value,
	pub event_fields: Object,
}

impl FeedConfig {
	pub fn to_value(&self) -> Value {
		let mut object = Object::with_capacity(3);
		object.insert("aggregationPeriod", self.aggregation_period.clone());
		object.insert("dataFormat", self.data_format.clone());
		object.insert("eventFields", Value::object(self.event_fields.clone()));
		Value::object(object)
	}
}

/// What the feed's config and event listeners receive.
#[derive(Clone, Debug)]
pub enum FeedOutput {
	Config(FeedConfig),
	Events(Arc<Vec<Value>>),
}

#[derive(Default)]
struct SubscriptionChunk {
	add: Option<Vec<Value>>,
	remove: Option<Vec<Value>>,
	reset: bool,
}

/// `DXLinkFeed`. Methods take the client the feed's channel lives on.
pub struct DxLinkFeed {
	pub id: u64,
	pub contract: FeedContract,
	batch_subscriptions_time: f64,
	max_send_subscription_chunk_size: usize,
	accept_config: FeedAcceptConfig,
	config: FeedConfig,
	/// False once `close()` dropped the config and event listeners.
	listening: bool,
	pending_add: IndexMap<String, Subscription>,
	pending_remove: IndexMap<String, Subscription>,
	pending_reset: bool,
	subscriptions: IndexMap<String, Subscription>,
	touched_events: IndexSet<String>,
	process_pendings_key: String,
}

impl DxLinkFeed {
	pub fn new(client: &mut DxLinkClient, contract: FeedContract) -> Self {
		let mut parameters = Object::with_capacity(1);
		parameters.insert("contract", Value::from(contract.as_str()));
		let id = client.open_channel(FEED_SERVICE_NAME, parameters);
		DxLinkFeed {
			id,
			contract,
			batch_subscriptions_time: 100.0,
			max_send_subscription_chunk_size: 4096 * 2,
			accept_config: FeedAcceptConfig::default(),
			config: FeedConfig {
				aggregation_period: Value::Number(f64::NAN),
				data_format: Value::from(FEED_DATA_FORMAT_FULL),
				event_fields: Object::new(),
			},
			listening: true,
			pending_add: IndexMap::new(),
			pending_remove: IndexMap::new(),
			pending_reset: false,
			subscriptions: IndexMap::new(),
			touched_events: IndexSet::new(),
			process_pendings_key: format!("{FEED_SERVICE_NAME}#{id}:PROCESS_PENDINGS"),
		}
	}

	pub fn config(&self) -> &FeedConfig {
		&self.config
	}

	pub fn subscriptions(&self) -> impl Iterator<Item = &Subscription> {
		self.subscriptions.values()
	}

	pub fn close(&mut self, client: &mut DxLinkClient) {
		self.accept_config = FeedAcceptConfig::default();
		self.listening = false;
		self.pending_add.clear();
		self.pending_remove.clear();
		self.touched_events.clear();
		self.subscriptions.clear();
		client.scheduler_cancel(&self.process_pendings_key);
		client.channel_close(self.id);
	}

	pub fn configure(&mut self, client: &mut DxLinkClient, accept_config: FeedAcceptConfig) {
		self.accept_config = accept_config;
		if client.channel_state(self.id) == Some(ChannelState::Opened) {
			let touched = self.touched_events.clone();
			self.send_accept_config(client, &touched, false);
		}
	}

	pub fn add_subscriptions(&mut self, client: &mut DxLinkClient, subscriptions: &[Subscription]) {
		for subscription in subscriptions {
			self.pending_add.insert(subscription.key(), subscription.clone());
		}
		self.schedule_process_pendings(client);
	}

	pub fn remove_subscriptions(&mut self, client: &mut DxLinkClient, subscriptions: &[Subscription]) {
		for subscription in subscriptions {
			let key = subscription.key();
			self.pending_add.shift_remove(&key);
			self.pending_remove.insert(key, subscription.clone());
		}
		self.schedule_process_pendings(client);
	}

	pub fn clear_subscriptions(&mut self, client: &mut DxLinkClient) {
		self.pending_add.clear();
		self.pending_remove.clear();
		self.pending_reset = true;
		self.schedule_process_pendings(client);
	}

	/// The channel's message listener; returns what the feed's listeners get.
	pub fn process_message(&mut self, message: &Object) -> Option<FeedOutput> {
		match message.get("type").and_then(Value::as_str) {
			Some("FEED_CONFIG") => return self.process_config(message),
			Some("FEED_DATA") => return self.process_data(message.get("data")),
			_ => {}
		}
		let frame = stringify(&Value::object(message.clone()));
		tracing::warn!(
			_name = "dxfeed",
			frame = %frame,
			"[DXLinkFeed#{}] Unknown message",
			self.id
		);
		None
	}

	fn process_config(&mut self, message: &Object) -> Option<FeedOutput> {
		let or_current = |key: &str, current: &Value| match message.get(key) {
			None | Some(Value::Null) => current.clone(),
			Some(value) => value.clone(),
		};
		let mut event_fields = self.config.event_fields.clone();
		if let Some(incoming) = message.get("eventFields").filter(|value| !value.is_null()) {
			event_fields.extend_from(&spread_object(incoming));
		}
		self.config = FeedConfig {
			aggregation_period: or_current("aggregationPeriod", &self.config.aggregation_period),
			data_format: or_current("dataFormat", &self.config.data_format),
			event_fields,
		};
		self.listening.then(|| FeedOutput::Config(self.config.clone()))
	}

	fn parse_event_data(&self, data: Option<&Value>) -> Result<Arc<Vec<Value>>, String> {
		let Some(data) = data else {
			return Err("TypeError: Cannot read properties of undefined (reading '0')".into());
		};
		if self.config.data_format.as_str() == Some(FEED_DATA_FORMAT_FULL) {
			if let Value::Array(events) = data {
				if events.first().is_some_and(|first| first.type_of() == "object") {
					return Ok(events.clone());
				}
			}
		} else if let Some((event_type, values)) = compact_data(data) {
			let fields = match self.config.event_fields.get(event_type) {
				None => return Err("Cannot find event fields for event type in the config".into()),
				Some(Value::Array(fields)) => fields,
				Some(_) => return Err("TypeError: eventFieldsForType is not iterable".into()),
			};
			let mut events = Vec::new();
			let mut cursor = 0;
			// An empty field list never advances the cursor; the JS loop spins forever.
			while cursor < values.len() && !fields.is_empty() {
				let mut event = Object::with_capacity(fields.len() + 1);
				event.insert("eventType", Value::from(event_type));
				for field in fields.iter() {
					let Some(value) = values.get(cursor) else {
						return Err("Not enough values in compact event".into());
					};
					event.insert(property_key(field), value.clone());
					cursor += 1;
				}
				events.push(Value::object(event));
			}
			return Ok(Arc::new(events));
		}
		Err("Incoming data does not match the format specified in the config".into())
	}

	fn process_data(&mut self, data: Option<&Value>) -> Option<FeedOutput> {
		match self.parse_event_data(data) {
			Ok(events) => self.listening.then_some(FeedOutput::Events(events)),
			Err(error) => {
				tracing::error!(_name = "dxfeed", error = %error, "[DXLinkFeed#{}] Cannot parse data", self.id);
				None
			}
		}
	}

	/// The channel's state listener.
	pub fn process_status(&mut self, client: &mut DxLinkClient, state: ChannelState) {
		match state {
			ChannelState::Opened => {
				let touched = self.touched_events.clone();
				self.send_accept_config(client, &touched, true);
				self.resubscribe(client);
			}
			ChannelState::Requested => client.scheduler_cancel(&self.process_pendings_key),
			ChannelState::Closed => self.close(client),
		}
	}

	/// The channel's error listener.
	pub fn process_error(&self, error: &DxLinkError) {
		tracing::error!(
			_name = "dxfeed",
			error = %stringify(&error.to_value()),
			"[DXLinkFeed#{}] Error in channel",
			self.id
		);
	}

	fn send_subscription_chunk_and_schema(
		&mut self,
		client: &mut DxLinkClient,
		chunk: SubscriptionChunk,
		new_touched_events: Option<&IndexSet<String>>,
	) {
		if client.channel_state(self.id) != Some(ChannelState::Opened) {
			return;
		}
		if let Some(touched) = new_touched_events.filter(|touched| !touched.is_empty()) {
			self.send_accept_config(client, touched, false);
		}
		let mut payload = Object::with_capacity(3);
		if chunk.reset {
			payload.insert("reset", Value::Bool(true));
		}
		if let Some(remove) = chunk.remove {
			payload.insert("remove", Value::array(remove));
		}
		if let Some(add) = chunk.add {
			payload.insert("add", Value::array(add));
		}
		let _ = client.channel_send(self.id, "FEED_SUBSCRIPTION", &payload);
	}

	fn resubscribe(&mut self, client: &mut DxLinkClient) {
		for (key, subscription) in &self.subscriptions {
			self.pending_add.insert(key.clone(), subscription.clone());
		}
		if self.pending_add.is_empty() {
			return;
		}
		self.pending_remove.clear();
		self.pending_reset = true;
		self.process_pendings(client);
	}

	fn schedule_process_pendings(&mut self, client: &mut DxLinkClient) {
		if client.scheduler_has(&self.process_pendings_key) {
			return;
		}
		client.schedule_feed_pendings(&self.process_pendings_key, self.id, self.batch_subscriptions_time);
	}

	/// Sends pending subscriptions, in chunks of about `maxSendSubscriptionChunkSize` bytes.
	pub fn process_pendings(&mut self, client: &mut DxLinkClient) {
		let mut new_touched_events = IndexSet::new();
		let mut chunk = SubscriptionChunk::default();
		let mut chunk_size = 0usize;

		if self.pending_reset {
			chunk.reset = true;
			chunk_size += 13;
			self.pending_reset = false;
		}

		let pending_remove = std::mem::take(&mut self.pending_remove);
		for (key, subscription) in pending_remove {
			chunk.remove.get_or_insert_with(Vec::new).push(subscription.to_value());
			chunk_size += js_length(&key) + 21;
			self.subscriptions.shift_remove(&subscription.key());
			if chunk_size >= self.max_send_subscription_chunk_size {
				self.send_subscription_chunk_and_schema(client, std::mem::take(&mut chunk), None);
				chunk_size = 0;
			}
		}

		let pending_add = std::mem::take(&mut self.pending_add);
		for (key, subscription) in pending_add {
			chunk.add.get_or_insert_with(Vec::new).push(subscription.to_value());
			chunk_size += js_length(&key) + 21;
			if !self.touched_events.contains(&subscription.event_type) {
				new_touched_events.insert(subscription.event_type.clone());
				self.touched_events.insert(subscription.event_type.clone());
			}
			self.subscriptions.insert(key, subscription);
			if chunk_size >= self.max_send_subscription_chunk_size {
				self.send_subscription_chunk_and_schema(client, std::mem::take(&mut chunk), Some(&new_touched_events));
				new_touched_events.clear();
				chunk_size = 0;
			}
		}

		if chunk_size > 0 {
			self.send_subscription_chunk_and_schema(client, chunk, Some(&new_touched_events));
		}
	}

	fn send_accept_config(&mut self, client: &mut DxLinkClient, event_types: &IndexSet<String>, force: bool) {
		let mut accept_event_fields: Option<Object> = None;
		if let Some(all_fields) = &self.accept_config.accept_event_fields {
			for event_type in event_types {
				if let Some(fields) = all_fields.get(event_type) {
					accept_event_fields.get_or_insert_with(Object::new).insert(event_type.as_str(), fields.clone());
				}
			}
		}
		let accept_aggregation_period = self.accept_config.accept_aggregation_period;
		let accept_data_format = self.accept_config.accept_data_format;

		if accept_event_fields.is_none() && accept_aggregation_period.is_none() && accept_data_format.is_none() {
			return;
		}

		let aggregation_changed = accept_aggregation_period
			.is_some_and(|period| !matches!(self.config.aggregation_period, Value::Number(current) if current == period));
		let format_changed =
			accept_data_format.is_some_and(|format| self.config.data_format.as_str() != Some(format));
		if force || accept_event_fields.is_some() || aggregation_changed || format_changed {
			let mut payload = Object::with_capacity(3);
			if let Some(period) = accept_aggregation_period {
				payload.insert("acceptAggregationPeriod", Value::Number(period));
			}
			if let Some(format) = accept_data_format {
				payload.insert("acceptDataFormat", Value::from(format));
			}
			if let Some(fields) = accept_event_fields {
				payload.insert("acceptEventFields", Value::object(fields));
			}
			let _ = client.channel_send(self.id, "FEED_SETUP", &payload);
		}
	}
}

/// `isFeedCompactData`.
fn compact_data(data: &Value) -> Option<(&str, &Vec<Value>)> {
	let items = data.as_array()?;
	if items.len() < 2 {
		return None;
	}
	let event_type = items[0].as_str()?;
	let values = items[1].as_array()?;
	Some((event_type, values))
}

/// `String(field)` used as a property key.
fn property_key(field: &Value) -> String {
	match field {
		Value::String(s) => s.to_lossy().into_owned(),
		Value::Number(n) => number_to_string(*n),
		Value::Bool(b) => b.to_string(),
		Value::Null => "null".into(),
		Value::Array(_) | Value::Object(_) => stringify(field),
	}
}

/// JS `string.length` (UTF-16 code units).
fn js_length(s: &str) -> usize {
	s.encode_utf16().count()
}

#[cfg(test)]
#[path = "dxlink_tests.rs"]
mod tests;
