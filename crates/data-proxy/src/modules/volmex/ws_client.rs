use std::sync::Arc;

use parking_lot::Mutex;
use tokio::task::JoinHandle;

use super::schema::{parse_volmex_data_price, DATA_PRICE_SCHEMA};
use super::socket_io::{engine_io_endpoint, run_socket_io, SocketIoEmitter, SocketIoHandler};
use crate::js::json::{stringify, Object, Value};
use crate::js::schema::{safe_parse, Issue};
use crate::modules::shared::inbound_control::{fork_inbound_control, InboundControl};
use crate::services::socket_health::{SocketHealthRegistry, SocketWatch};

pub const FETCH_INDICES_EVENT: &str = "fetch-indices-messages-private";
pub const INDICES_STREAM_EVENT: &str = "indices-messages-stream-private";

#[derive(Clone, Debug)]
pub enum ParsedInbound {
	/// The parsed `VolmexDataPrice`.
	Price(Value),
	/// `payload` is `None` when the event carried no argument.
	InvalidPayload { issues: Vec<Issue>, payload: Option<Value> },
}

/// `parseInboundFrame(payload)`.
pub fn parse_inbound_frame(payload: Option<&Value>) -> ParsedInbound {
	if let Some(price) = payload.and_then(parse_volmex_data_price) {
		return ParsedInbound::Price(price);
	}
	match safe_parse(&DATA_PRICE_SCHEMA, payload) {
		Ok(result) if result.success() => ParsedInbound::Price(result.output.unwrap_or(Value::Null)),
		Ok(result) => ParsedInbound::InvalidPayload {
			issues: result.issues,
			payload: payload.cloned(),
		},
		Err(thrown) => panic!("the Volmex schema has no transforms: {}", thrown.0),
	}
}

fn format_issues(issues: &[Issue]) -> String {
	issues
		.iter()
		.map(|issue| format!("{}: {}", issue.dotted_path(), issue.message))
		.collect::<Vec<_>>()
		.join("; ")
}

/// The config fields the socket needs.
#[derive(Clone, Debug)]
pub struct VolmexWsConfig {
	pub name: String,
	pub ws_base_url: String,
	pub volmex_api_key: String,
	pub reconnect_delay_ms: f64,
}

pub struct VolmexWebSocketServiceDeps {
	pub config: VolmexWsConfig,
	pub on_price: Box<dyn Fn(Value) + Send + Sync>,
	pub health: SocketHealthRegistry,
}

struct Handler {
	config: VolmexWsConfig,
	socket_watch: SocketWatch,
	on_price: Box<dyn Fn(Value) + Send + Sync>,
	inbound_control: InboundControl<(Vec<Issue>, Option<Value>)>,
}

impl SocketIoHandler for Handler {
	fn on_connect(&self, socket: &SocketIoEmitter) {
		self.socket_watch.connected();
		tracing::info!(_name = "volmex", url = %self.config.ws_base_url, "Volmex Socket.IO connected");
		socket.emit(FETCH_INDICES_EVENT, &Value::object(Object::new()));
	}

	fn on_event(&self, event: &str, args: &[Value]) {
		if event != INDICES_STREAM_EVENT {
			return;
		}
		match parse_inbound_frame(args.first()) {
			ParsedInbound::Price(price) => (self.on_price)(price),
			ParsedInbound::InvalidPayload { issues, payload } => self.inbound_control.offer((issues, payload)),
		}
	}

	fn on_disconnect(&self, reason: &str) {
		self.socket_watch.disconnected();
		tracing::warn!(
			_name = "volmex",
			reason = %reason,
			reconnectDelayMs = self.config.reconnect_delay_ms,
			"Volmex Socket.IO disconnected; will reconnect"
		);
	}

	fn on_connect_error(&self, error: &str) {
		tracing::error!(_name = "volmex", error = %error, "Volmex Socket.IO connect error");
	}
}

/// `VolmexWS`.
pub struct VolmexWebSocketService {
	handler: Arc<Handler>,
	task: Mutex<Option<JoinHandle<()>>>,
}

impl VolmexWebSocketService {
	/// Starts the Socket.IO connection. Idempotent across repeated calls.
	pub fn start(&self) {
		let mut task = self.task.lock();
		if task.is_some() {
			return;
		}
		let config = &self.handler.config;
		let base = config.ws_base_url.strip_suffix('/').unwrap_or(&config.ws_base_url);
		let endpoint = match engine_io_endpoint(base, &[("jwtToken", &config.volmex_api_key)]) {
			Ok(endpoint) => endpoint,
			Err(error) => {
				tracing::error!(_name = "volmex", error = %error, "Volmex Socket.IO constructor failed");
				*task = Some(tokio::spawn(async {}));
				return;
			}
		};
		let handler: Arc<dyn SocketIoHandler> = self.handler.clone();
		let reconnect_delay_ms = config.reconnect_delay_ms;
		*task = Some(tokio::spawn(run_socket_io(endpoint, reconnect_delay_ms, handler)));
	}
}

impl Drop for VolmexWebSocketService {
	fn drop(&mut self) {
		if let Some(task) = self.task.lock().take() {
			task.abort();
		}
	}
}

/// `makeVolmexWebSocketService(deps)`.
pub fn make_volmex_web_socket_service(deps: VolmexWebSocketServiceDeps) -> VolmexWebSocketService {
	let VolmexWebSocketServiceDeps { config, on_price, health } = deps;
	let socket_watch = health.track_module_socket(&config.name, "volmex");
	let inbound_control = fork_inbound_control(|(issues, payload): (Vec<Issue>, Option<Value>)| {
		tracing::warn!(
			_name = "volmex",
			issues = %format_issues(&issues),
			payload = %payload.as_ref().map(stringify).unwrap_or_else(|| "undefined".into()),
			"Unexpected Volmex indices message"
		);
	});
	VolmexWebSocketService {
		handler: Arc::new(Handler {
			config,
			socket_watch,
			on_price,
			inbound_control,
		}),
		task: Mutex::new(None),
	}
}
