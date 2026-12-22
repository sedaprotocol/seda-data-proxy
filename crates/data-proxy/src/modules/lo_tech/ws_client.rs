use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;

use super::schema::{parse_lo_tech_data_message, ACK_SCHEMA, DATA_MESSAGE_SCHEMA, ERROR_MESSAGE_SCHEMA};
use crate::js::json::{self, stringify, Object, Value};
use crate::js::schema::{safe_parse, Issue, Schema};
use crate::modules::shared::inbound_control::{fork_inbound_control, InboundControl};
use crate::services::socket_health::{SocketHealthRegistry, SocketWatch};

// LO:TECH expects a ping every ~60 seconds to keep the connection alive.
pub const LO_TECH_PING_INTERVAL: Duration = Duration::from_secs(30);

fn topics(symbol: &str) -> Value {
	Value::array(vec![Value::object(crate::js_object! { "symbol" => symbol, "type" => "PRICE" })])
}

pub fn subscribe_price_payload(symbol: &str, price_feed_id: u64) -> String {
	let mut object = Object::with_capacity(3);
	object.insert("op", Value::from("SUBSCRIBE"));
	object.insert("topics", topics(symbol));
	object.insert("id", Value::Number(price_feed_id as f64));
	stringify(&Value::object(object))
}

pub fn unsubscribe_price_payload(symbol: &str) -> String {
	let mut object = Object::with_capacity(2);
	object.insert("op", Value::from("UNSUBSCRIBE"));
	object.insert("topics", topics(symbol));
	stringify(&Value::object(object))
}

/// Inbound frames other than price data, handled off the tick path.
#[derive(Clone, Debug)]
pub enum LoTechInboundControl {
	/// The parsed `LoTechAck`.
	Ack(Value),
	/// The parsed `LoTechErrorMessage`.
	Error(Value),
	Pong,
	Unexpected(Value),
	InvalidJson { error: String, text: String },
	BadFormat(Value),
	Schema { label: &'static str, issues: Vec<Issue>, raw: Value },
}

#[derive(Clone, Debug)]
pub enum ParsedInbound {
	/// The parsed `LoTechParsedData`.
	Data(Value),
	Control(LoTechInboundControl),
}

/// `raw.slice(0, 500)` in UTF-16 code units.
fn js_slice_prefix(raw: &str, units: usize) -> String {
	let mut count = 0;
	for (index, c) in raw.char_indices() {
		count += c.len_utf16();
		if count > units {
			return raw[..index].to_string();
		}
	}
	raw.to_string()
}

fn parse_with_schema(
	schema: &Schema,
	label: &'static str,
	raw: Value,
	on_ok: impl FnOnce(Value) -> ParsedInbound,
) -> ParsedInbound {
	match safe_parse(schema, Some(&raw)) {
		Ok(result) if result.success() => on_ok(result.output.unwrap_or(Value::Null)),
		Ok(result) => ParsedInbound::Control(LoTechInboundControl::Schema {
			label,
			issues: result.issues,
			raw,
		}),
		Err(thrown) => panic!("LO:TECH schemas have no transforms: {}", thrown.0),
	}
}

/// `parseInboundFrame(raw)`.
pub fn parse_inbound_frame(raw: &str) -> ParsedInbound {
	let parsed = match json::parse(raw) {
		Ok(parsed) => parsed,
		Err(error) => {
			return ParsedInbound::Control(LoTechInboundControl::InvalidJson {
				error: error.to_string(),
				text: js_slice_prefix(raw, 500),
			})
		}
	};

	let has = |key: &str| matches!(&parsed, Value::Object(object) if object.contains_key(key));
	match &parsed {
		Value::Object(_) | Value::Array(_) => {}
		_ => return ParsedInbound::Control(LoTechInboundControl::BadFormat(parsed)),
	}

	if has("data") {
		if let Value::Object(message) = &parsed {
			if let Some(data) = parse_lo_tech_data_message(message) {
				return ParsedInbound::Data(data);
			}
		}
		return parse_with_schema(&DATA_MESSAGE_SCHEMA, "data", parsed, |message| {
			ParsedInbound::Data(message.get("data").cloned().unwrap_or(Value::Null))
		});
	}
	if has("ack") {
		return parse_with_schema(&ACK_SCHEMA, "ack", parsed, |msg| {
			ParsedInbound::Control(LoTechInboundControl::Ack(msg))
		});
	}
	if has("error") {
		return parse_with_schema(&ERROR_MESSAGE_SCHEMA, "error", parsed, |msg| {
			ParsedInbound::Control(LoTechInboundControl::Error(msg))
		});
	}
	if has("pong") {
		return ParsedInbound::Control(LoTechInboundControl::Pong);
	}
	ParsedInbound::Control(LoTechInboundControl::Unexpected(parsed))
}

/// `v.flatten(issues)`-style summary for logs.
pub fn format_issues(issues: &[Issue]) -> String {
	issues
		.iter()
		.map(|issue| format!("{}: {}", issue.dotted_path(), issue.message))
		.collect::<Vec<_>>()
		.join("; ")
}

/// The config fields the socket needs.
#[derive(Clone, Debug)]
pub struct LoTechWsConfig {
	pub name: String,
	pub base_url: String,
	pub lo_tech_api_key: String,
	pub reconnect_delay_ms: f64,
}

pub type DataHandler = Box<dyn Fn(Value) + Send + Sync>;
pub type ControlHandler = Box<dyn Fn(Value) + Send + Sync>;

pub struct LoTechWebSocketServiceDeps {
	pub config: LoTechWsConfig,
	pub exchange: String,
	/// Passed in because this socket is opened later, from a background task.
	pub socket_health: SocketHealthRegistry,
	/// Runs on every socket close. LO:TECH drops all subscriptions with the socket.
	pub on_disconnected: Option<Box<dyn Fn() + Send + Sync>>,
	pub handle_data_message: DataHandler,
	pub handle_ack_message: ControlHandler,
	pub handle_error_message: ControlHandler,
}

struct Outbound {
	/// Set while a socket is open.
	active: Option<mpsc::UnboundedSender<String>>,
	pending: VecDeque<String>,
}

struct Shared {
	config: LoTechWsConfig,
	exchange: String,
	socket_watch: SocketWatch,
	outbound: Mutex<Outbound>,
	inbound_control: InboundControl<LoTechInboundControl>,
	on_disconnected: Option<Box<dyn Fn() + Send + Sync>>,
	handle_data_message: DataHandler,
	handle_ack_message: ControlHandler,
}

/// `LoTechWebSocketServiceApi`.
#[derive(Clone)]
pub struct LoTechWebSocketService {
	shared: Arc<Shared>,
}

impl LoTechWebSocketService {
	fn send(&self, text: String) {
		let mut outbound = self.shared.outbound.lock();
		if let Some(active) = &outbound.active {
			tracing::debug!(_name = "lo-tech", text = %text, "Sending message to LO:TECH");
			match active.send(text) {
				Ok(()) => return,
				Err(mpsc::error::SendError(text)) => outbound.pending.push_back(text),
			}
		} else {
			outbound.pending.push_back(text);
		}
	}

	pub fn subscribe_price(&self, symbol: &str, price_feed_id: u64) {
		self.send(subscribe_price_payload(symbol, price_feed_id));
	}

	pub fn unsubscribe_price(&self, symbol: &str) {
		self.send(unsubscribe_price_payload(symbol));
	}

	/// Frames queued while no socket is open.
	pub fn pending_outbound(&self) -> Vec<String> {
		self.shared.outbound.lock().pending.iter().cloned().collect()
	}
}

fn handle_control(event: LoTechInboundControl, error: &ControlHandler) {
	match event {
		LoTechInboundControl::Ack(_) => {}
		LoTechInboundControl::Error(msg) => error(msg),
		LoTechInboundControl::Pong => tracing::info!(_name = "lo-tech", "Received pong from LO:TECH"),
		LoTechInboundControl::Unexpected(parsed) => {
			tracing::warn!(_name = "lo-tech", parsed = %stringify(&parsed), "Unexpected LO:TECH message received")
		}
		LoTechInboundControl::InvalidJson { error, text } => {
			tracing::warn!(_name = "lo-tech", error = %error, text = %text, "LO:TECH invalid JSON message")
		}
		LoTechInboundControl::BadFormat(parsed) => {
			tracing::error!(_name = "lo-tech", parsed = %stringify(&parsed), "Unexpected LO:TECH message format")
		}
		LoTechInboundControl::Schema { label, issues, raw } => tracing::error!(
			_name = "lo-tech",
			issues = %format_issues(&issues),
			raw = %stringify(&raw),
			"Unexpected LO:TECH {label} message (schema)"
		),
	}
}

/// `makeLoTechWebSocketService(deps)`: opens `${baseUrl}/${exchange}` in a
/// background task and reopens it `reconnectDelayMs` after every close.
pub fn make_lo_tech_web_socket_service(deps: LoTechWebSocketServiceDeps) -> LoTechWebSocketService {
	let LoTechWebSocketServiceDeps {
		config,
		exchange,
		socket_health,
		on_disconnected,
		handle_data_message,
		handle_ack_message,
		handle_error_message,
	} = deps;
	let socket_watch = socket_health.track_module_socket(&config.name, &format!("lo-tech:{exchange}"));
	let inbound_control = fork_inbound_control(move |event| handle_control(event, &handle_error_message));
	let shared = Arc::new(Shared {
		config,
		exchange,
		socket_watch,
		outbound: Mutex::new(Outbound {
			active: None,
			pending: VecDeque::new(),
		}),
		inbound_control,
		on_disconnected,
		handle_data_message,
		handle_ack_message,
	});

	let reconnect_delay = Duration::from_secs_f64(shared.config.reconnect_delay_ms.max(0.0) / 1000.0);
	let session_shared = shared.clone();
	tokio::spawn(async move {
		loop {
			run_web_socket_session(&session_shared).await;
			tokio::time::sleep(reconnect_delay).await;
		}
	});

	LoTechWebSocketService { shared }
}

fn handle_inbound_message(shared: &Shared, raw: &str) {
	match parse_inbound_frame(raw) {
		ParsedInbound::Data(data) => (shared.handle_data_message)(data),
		// Acks register the feed that the very next data frame is checked
		// against, so they are applied in frame order.
		ParsedInbound::Control(LoTechInboundControl::Ack(msg)) => (shared.handle_ack_message)(msg),
		ParsedInbound::Control(event) => shared.inbound_control.offer(event),
	}
}

fn on_close(shared: &Shared) {
	shared.socket_watch.disconnected();
	tracing::warn!(_name = "lo-tech", exchange = %shared.exchange, "LO:TECH websocket closed; reconnecting after delay");
	shared.outbound.lock().active = None;
	if let Some(on_disconnected) = &shared.on_disconnected {
		on_disconnected();
	}
}

async fn run_web_socket_session(shared: &Shared) {
	let url = format!("{}/{}", shared.config.base_url, shared.exchange);
	let request = url.as_str().into_client_request().and_then(|mut request| {
		let api_key = HeaderValue::from_str(&shared.config.lo_tech_api_key)
			.map_err(|error| tokio_tungstenite::tungstenite::Error::HttpFormat(error.into()))?;
		request.headers_mut().insert("X-API-KEY", api_key);
		Ok(request)
	});
	let request = match request {
		Ok(request) => request,
		Err(error) => {
			tracing::error!(_name = "lo-tech", error = %error, "LO:TECH WebSocket constructor failed");
			return;
		}
	};

	let stream = match crate::services::tls::connect_ws(request).await {
		Ok((stream, _response)) => stream,
		Err(error) => {
			tracing::error!(_name = "lo-tech", error = %error, "LO:TECH websocket error");
			on_close(shared);
			return;
		}
	};
	let (mut write, mut read) = stream.split();

	shared.socket_watch.connected();
	let (active, mut outbound) = mpsc::unbounded_channel::<String>();
	{
		let mut state = shared.outbound.lock();
		while let Some(text) = state.pending.pop_front() {
			tracing::debug!(_name = "lo-tech", text = %text, "Flushing pending outbound message to LO:TECH");
			let _ = active.send(text);
		}
		state.active = Some(active);
	}

	let mut ping = tokio::time::interval_at(tokio::time::Instant::now() + LO_TECH_PING_INTERVAL, LO_TECH_PING_INTERVAL);
	loop {
		tokio::select! {
			message = read.next() => match message {
				Some(Ok(Message::Text(text))) => handle_inbound_message(shared, &text),
				Some(Ok(Message::Binary(bytes))) => handle_inbound_message(shared, &String::from_utf8_lossy(&bytes)),
				Some(Ok(Message::Close(_))) | None => break,
				Some(Ok(_)) => {}
				Some(Err(error)) => {
					tracing::error!(_name = "lo-tech", error = %error, "LO:TECH websocket error");
					break;
				}
			},
			Some(text) = outbound.recv() => {
				if let Err(error) = write.send(Message::Text(text)).await {
					tracing::error!(_name = "lo-tech", error = %error, "LO:TECH websocket error");
					break;
				}
			}
			_ = ping.tick() => {
				let _ = write.send(Message::Ping(Vec::new())).await;
			}
		}
	}
	on_close(shared);
}
