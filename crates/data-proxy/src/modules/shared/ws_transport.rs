//! The `WebSocket` the venue clients talk to, behind a trait so tests can drive
//! open/message/close like `fake-websocket.test-helpers.ts`.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::Message;

pub const CONNECTING: u8 = 0;
pub const OPEN: u8 = 1;
pub const CLOSING: u8 = 2;
pub const CLOSED: u8 = 3;

/// Listener side of a socket (`addEventListener` for open/message/error/close).
pub trait WsEvents: Send + Sync {
	fn on_open(&self);
	/// Text frames only; binary frames are not delivered.
	fn on_message(&self, raw: &str);
	fn on_error(&self);
	fn on_close(&self, code: u16, reason: &str, was_clean: bool);
}

pub trait WsSocket: Send + Sync {
	fn ready_state(&self) -> u8;
	/// `ws.send(frame)`; `Err` is the thrown error's string.
	fn send(&self, frame: &str) -> Result<(), String>;
	fn close(&self);
	/// Attaches the listeners. Called once, right after `connect`.
	fn listen(&self, events: Arc<dyn WsEvents>);
}

/// `new WebSocket(url)`.
pub trait WsTransport: Send + Sync {
	fn connect(&self, url: &str) -> Arc<dyn WsSocket>;
}

/// tokio-tungstenite with rustls. Protocol pings are answered by tungstenite
/// while the read half is polled.
#[derive(Default)]
pub struct TungsteniteTransport;

impl TungsteniteTransport {
	pub fn shared() -> Arc<dyn WsTransport> {
		Arc::new(TungsteniteTransport)
	}
}

enum Command {
	Text(String),
	Close,
}

struct TungsteniteSocket {
	url: String,
	state: Arc<AtomicU8>,
	commands: mpsc::UnboundedSender<Command>,
	pending: Mutex<Option<mpsc::UnboundedReceiver<Command>>>,
}

impl WsTransport for TungsteniteTransport {
	fn connect(&self, url: &str) -> Arc<dyn WsSocket> {
		let (commands, pending) = mpsc::unbounded_channel();
		Arc::new(TungsteniteSocket {
			url: url.to_string(),
			state: Arc::new(AtomicU8::new(CONNECTING)),
			commands,
			pending: Mutex::new(Some(pending)),
		})
	}
}

impl WsSocket for TungsteniteSocket {
	fn ready_state(&self) -> u8 {
		self.state.load(Ordering::Acquire)
	}

	fn send(&self, frame: &str) -> Result<(), String> {
		match self.ready_state() {
			CONNECTING => Err("InvalidStateError: Failed to execute 'send' on 'WebSocket': Still in CONNECTING state.".into()),
			OPEN => self
				.commands
				.send(Command::Text(frame.to_string()))
				.map_err(|_| "Error: WebSocket is not open".to_string()),
			// Like the WHATWG WebSocket, a send while closing is silently discarded.
			_ => Ok(()),
		}
	}

	fn close(&self) {
		let previous = self
			.state
			.fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| (state < CLOSING).then_some(CLOSING));
		if previous.is_ok() {
			let _ = self.commands.send(Command::Close);
		}
	}

	fn listen(&self, events: Arc<dyn WsEvents>) {
		let Some(commands) = self.pending.lock().take() else {
			return;
		};
		tokio::spawn(run_socket(self.url.clone(), self.state.clone(), commands, events));
	}
}

async fn run_socket(
	url: String,
	state: Arc<AtomicU8>,
	mut commands: mpsc::UnboundedReceiver<Command>,
	events: Arc<dyn WsEvents>,
) {
	let stream = match crate::services::tls::connect_ws(url.as_str()).await {
		Ok((stream, _response)) => stream,
		Err(_) => {
			state.store(CLOSED, Ordering::Release);
			events.on_error();
			events.on_close(1006, "", false);
			return;
		}
	};
	let (mut write, mut read) = stream.split();
	if state.compare_exchange(CONNECTING, OPEN, Ordering::AcqRel, Ordering::Acquire).is_err() {
		// `close()` was called while connecting.
		let _ = write.send(Message::Close(None)).await;
		state.store(CLOSED, Ordering::Release);
		events.on_close(1006, "", false);
		return;
	}
	events.on_open();

	let mut close: Option<(u16, String)> = None;
	let mut errored = false;
	let mut closing = false;
	// A peer that never answers our close frame is dropped after this.
	let close_deadline = tokio::time::sleep(std::time::Duration::MAX);
	tokio::pin!(close_deadline);
	loop {
		tokio::select! {
			_ = &mut close_deadline, if closing => break,
			message = read.next() => match message {
				Some(Ok(Message::Text(text))) => events.on_message(&text),
				Some(Ok(Message::Close(frame))) => {
					close = Some(match frame {
						Some(frame) => (u16::from(frame.code), frame.reason.to_string()),
						None => (u16::from(CloseCode::Status), String::new()),
					});
				}
				Some(Ok(_)) => {}
				Some(Err(_)) => {
					errored = true;
					break;
				}
				None => break,
			},
			command = commands.recv(), if !closing => match command {
				Some(Command::Text(text)) => {
					if write.send(Message::Text(text)).await.is_err() {
						errored = true;
						break;
					}
				}
				Some(Command::Close) | None => {
					closing = true;
					close_deadline.as_mut().reset(tokio::time::Instant::now() + std::time::Duration::from_secs(5));
					if write.send(Message::Close(None)).await.is_err() {
						break;
					}
				}
			},
		}
	}
	state.store(CLOSED, Ordering::Release);
	if errored && close.is_none() {
		events.on_error();
	}
	match close {
		Some((code, reason)) => events.on_close(code, &reason, true),
		None => events.on_close(1006, "", false),
	}
}
