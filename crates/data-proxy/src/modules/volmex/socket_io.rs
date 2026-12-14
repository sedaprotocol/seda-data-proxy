//! The parts of `socket.io-client` v4 the Volmex module uses: one namespace,
//! Engine.IO v4 over the `websocket` transport only, Manager reconnection with
//! randomized exponential backoff, no acks and no binary packets.

use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

use crate::js::json::{self, stringify, Value};

/// `encodeURIComponent`.
const URI_COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
	.remove(b'-')
	.remove(b'_')
	.remove(b'.')
	.remove(b'!')
	.remove(b'~')
	.remove(b'*')
	.remove(b'\'')
	.remove(b'(')
	.remove(b')');

pub const RECONNECTION_DELAY_MAX_MS: f64 = 5_000.0;
pub const RANDOMIZATION_FACTOR: f64 = 0.5;
/// Manager `timeout`: the Engine.IO handshake must complete within this.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

const V2_SERVER_ERROR: &str = "It seems you are trying to reach a Socket.IO server in v2.x with a v3.x client, but they are not compatible (more information here: https://socket.io/docs/v3/migrating-from-2-x-to-3-0/)";

/// Where `io(uri, { path: "/socket.io", transports: ["websocket"], query })` connects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineIoEndpoint {
	pub url: String,
	pub namespace: String,
}

/// The Engine.IO websocket URL and namespace for `uri`.
pub fn engine_io_endpoint(uri: &str, query: &[(&str, &str)]) -> Result<EngineIoEndpoint, String> {
	let parsed = url::Url::parse(uri).map_err(|error| format!("TypeError: Invalid URL: {error}"))?;
	let secure = matches!(parsed.scheme(), "https" | "wss");
	let host = parsed.host_str().ok_or_else(|| "TypeError: Invalid URL".to_string())?;
	let port = parsed.port().map(|port| format!(":{port}")).unwrap_or_default();
	let mut search: Vec<String> = query
		.iter()
		.map(|(key, value)| {
			format!("{}={}", utf8_percent_encode(key, URI_COMPONENT), utf8_percent_encode(value, URI_COMPONENT))
		})
		.collect();
	search.push("EIO=4".into());
	search.push("transport=websocket".into());
	Ok(EngineIoEndpoint {
		url: format!(
			"{}://{host}{port}/socket.io/?{}",
			if secure { "wss" } else { "ws" },
			search.join("&")
		),
		namespace: parsed.path().to_string(),
	})
}

/// The `backo2` backoff socket.io-client's Manager uses.
#[derive(Clone, Debug)]
pub struct Backoff {
	pub min_ms: f64,
	pub max_ms: f64,
	pub jitter: f64,
	pub attempts: u32,
}

impl Backoff {
	pub fn new(min_ms: f64) -> Self {
		Backoff {
			min_ms,
			max_ms: RECONNECTION_DELAY_MAX_MS,
			jitter: RANDOMIZATION_FACTOR,
			attempts: 0,
		}
	}

	/// The next delay in milliseconds; `rand` is `Math.random()`.
	pub fn duration(&mut self, rand: f64) -> f64 {
		let mut ms = self.min_ms * 2f64.powi(self.attempts as i32);
		self.attempts = self.attempts.saturating_add(1);
		if self.jitter > 0.0 {
			let deviation = (rand * self.jitter * ms).floor();
			ms = if ((rand * 10.0).floor() as i64) & 1 == 0 {
				ms - deviation
			} else {
				ms + deviation
			};
		}
		// `Math.min(ms, max) | 0`
		let ms = ms.min(self.max_ms);
		if ms.is_finite() {
			(ms.trunc() as i64 as i32) as f64
		} else {
			0.0
		}
	}

	pub fn reset(&mut self) {
		self.attempts = 0;
	}
}

/// `socket.emit(event, payload)` while connected.
pub struct SocketIoEmitter {
	prefix: String,
	outbound: mpsc::UnboundedSender<String>,
}

impl SocketIoEmitter {
	pub fn emit(&self, event: &str, payload: &Value) {
		let frame = format!(
			"42{}{}",
			self.prefix,
			stringify(&Value::array(vec![Value::from(event), payload.clone()]))
		);
		let _ = self.outbound.send(frame);
	}
}

/// Socket listeners (`socket.on(...)`).
pub trait SocketIoHandler: Send + Sync {
	fn on_connect(&self, socket: &SocketIoEmitter);
	/// Server events; `args` excludes the event name.
	fn on_event(&self, event: &str, args: &[Value]);
	fn on_disconnect(&self, reason: &str);
	fn on_connect_error(&self, error: &str);
}

#[derive(Debug)]
pub enum Packet {
	Connect(Option<Value>),
	Disconnect,
	Event(Vec<Value>),
	Ack,
	ConnectError(Option<Value>),
	Binary,
}

/// `socket.io-parser` decoding of a string packet: `(namespace, packet)`.
/// `Err` is a packet the decoder rejects.
pub fn decode_packet(raw: &str) -> Result<(&str, Packet), ()> {
	let bytes = raw.as_bytes();
	let packet_type = match bytes.first() {
		Some(byte @ b'0'..=b'6') => byte - b'0',
		_ => return Err(()),
	};
	if packet_type == 5 || packet_type == 6 {
		return Ok(("/", Packet::Binary));
	}
	let mut index = 1;
	let mut namespace = "/";
	if bytes.get(index) == Some(&b'/') {
		let end = raw[index..].find(',').map(|offset| index + offset).unwrap_or(raw.len());
		namespace = &raw[index..end];
		index = (end + 1).min(raw.len());
	}
	while bytes.get(index).is_some_and(u8::is_ascii_digit) {
		index += 1;
	}
	let data = match &raw[index..] {
		"" => None,
		payload => Some(json::parse(payload).map_err(|_| ())?),
	};
	let packet = match packet_type {
		0 => match &data {
			Some(Value::Object(_)) => Packet::Connect(data),
			_ => return Err(()),
		},
		1 => match data {
			None => Packet::Disconnect,
			Some(_) => return Err(()),
		},
		2 => match data {
			Some(Value::Array(items)) if matches!(items.first(), Some(Value::String(_) | Value::Number(_))) => {
				Packet::Event(items.iter().cloned().collect())
			}
			_ => return Err(()),
		},
		3 => match data {
			Some(Value::Array(_)) => Packet::Ack,
			_ => return Err(()),
		},
		_ => match &data {
			Some(Value::String(_) | Value::Object(_)) => Packet::ConnectError(data),
			_ => return Err(()),
		},
	};
	Ok((namespace, packet))
}

fn is_truthy(value: &Value) -> bool {
	match value {
		Value::Null | Value::Bool(false) => false,
		Value::Number(n) => *n != 0.0 && !n.is_nan(),
		Value::String(s) => !s.is_empty(),
		_ => true,
	}
}

enum SessionEnd {
	/// The Engine.IO connection never opened.
	OpenFailed(&'static str),
	/// The open connection closed; the Manager reconnects.
	Closed(&'static str),
	/// The socket was destroyed by the server; no reconnection.
	Destroyed,
}

struct Handshake {
	ping_interval: Duration,
	ping_timeout: Duration,
}

fn parse_handshake(raw: &str) -> Option<Handshake> {
	let data = json::parse(raw.strip_prefix('0')?).ok()?;
	let millis = |key: &str| data.get(key).and_then(Value::as_f64).filter(|ms| *ms >= 0.0).unwrap_or(0.0);
	Some(Handshake {
		ping_interval: Duration::from_secs_f64(millis("pingInterval") / 1000.0),
		ping_timeout: Duration::from_secs_f64(millis("pingTimeout") / 1000.0),
	})
}

/// Runs the Manager: connects, and reconnects after every close until the
/// server disconnects the namespace or rejects the connection.
pub async fn run_socket_io(endpoint: EngineIoEndpoint, reconnection_delay_ms: f64, handler: Arc<dyn SocketIoHandler>) {
	let mut backoff = Backoff::new(reconnection_delay_ms);
	loop {
		match run_session(&endpoint, handler.as_ref()).await {
			SessionEnd::OpenFailed(error) => handler.on_connect_error(error),
			SessionEnd::Closed(reason) => {
				backoff.reset();
				handler.on_disconnect(reason);
			}
			SessionEnd::Destroyed => return,
		}
		let delay = backoff.duration(rand::random::<f64>());
		tokio::time::sleep(Duration::from_secs_f64(delay.max(0.0) / 1000.0)).await;
	}
}

async fn run_session(endpoint: &EngineIoEndpoint, handler: &dyn SocketIoHandler) -> SessionEnd {
	let open = async {
		let (stream, _response) = crate::services::tls::connect_ws(endpoint.url.as_str())
			.await
			.map_err(|_| "websocket error")?;
		let (write, mut read) = stream.split();
		loop {
			match read.next().await {
				Some(Ok(Message::Text(text))) if text.starts_with('0') => {
					let handshake = parse_handshake(&text).ok_or("websocket error")?;
					return Ok((write, read, handshake));
				}
				Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return Err("websocket error"),
				Some(Ok(_)) => {}
			}
		}
	};
	let (mut write, mut read, handshake) = match tokio::time::timeout(CONNECT_TIMEOUT, open).await {
		Err(_) => return SessionEnd::OpenFailed("timeout"),
		Ok(Err(error)) => return SessionEnd::OpenFailed(error),
		Ok(Ok(opened)) => opened,
	};

	let prefix = if endpoint.namespace == "/" {
		String::new()
	} else {
		format!("{},", endpoint.namespace)
	};
	if write.send(Message::Text(format!("40{prefix}"))).await.is_err() {
		return SessionEnd::Closed("transport error");
	}
	let (outbound, mut outbound_frames) = mpsc::unbounded_channel();
	let emitter = SocketIoEmitter {
		prefix: prefix.clone(),
		outbound,
	};

	let ping_window = handshake.ping_interval + handshake.ping_timeout;
	let ping_deadline = tokio::time::sleep(ping_window);
	tokio::pin!(ping_deadline);
	let mut connected = false;
	let mut receive_buffer: Vec<Vec<Value>> = Vec::new();
	let emit_event = |args: &[Value]| {
		let event = match &args[0] {
			Value::String(event) => event.to_lossy().into_owned(),
			other => stringify(other),
		};
		handler.on_event(&event, &args[1..]);
	};

	loop {
		tokio::select! {
			message = read.next() => {
				let text = match message {
					Some(Ok(Message::Text(text))) => text,
					Some(Ok(Message::Close(_))) | None => return SessionEnd::Closed("transport close"),
					Some(Err(_)) => return SessionEnd::Closed("transport error"),
					Some(Ok(_)) => continue,
				};
				match text.as_bytes().first() {
					Some(b'2') => {
						if write.send(Message::Text(format!("3{}", &text[1..]))).await.is_err() {
							return SessionEnd::Closed("transport error");
						}
						ping_deadline.as_mut().reset(Instant::now() + ping_window);
					}
					Some(b'1') => return SessionEnd::Closed("transport close"),
					Some(b'4') => {
						let Ok((namespace, packet)) = decode_packet(&text[1..]) else {
							return SessionEnd::Closed("parse error");
						};
						if namespace != endpoint.namespace {
							continue;
						}
						match packet {
							Packet::Connect(data) => {
								if data.as_ref().and_then(|data| data.get("sid")).is_some_and(is_truthy) {
									connected = true;
									for args in receive_buffer.drain(..) {
										emit_event(&args);
									}
									handler.on_connect(&emitter);
								} else {
									handler.on_connect_error(V2_SERVER_ERROR);
								}
							}
							Packet::Event(args) => {
								if connected {
									emit_event(&args);
								} else {
									receive_buffer.push(args);
								}
							}
							Packet::Disconnect => {
								handler.on_disconnect("io server disconnect");
								let _ = write.send(Message::Close(None)).await;
								return SessionEnd::Destroyed;
							}
							Packet::ConnectError(data) => {
								let message = data
									.as_ref()
									.and_then(|data| data.get("message"))
									.map(|message| match message {
										Value::String(message) => message.to_lossy().into_owned(),
										other => stringify(other),
									})
									.unwrap_or_default();
								handler.on_connect_error(&message);
								let _ = write.send(Message::Close(None)).await;
								return SessionEnd::Destroyed;
							}
							Packet::Ack | Packet::Binary => {}
						}
					}
					_ => {}
				}
			}
			Some(frame) = outbound_frames.recv() => {
				if write.send(Message::Text(frame)).await.is_err() {
					return SessionEnd::Closed("transport error");
				}
			}
			_ = &mut ping_deadline => return SessionEnd::Closed("ping timeout"),
		}
	}
}
