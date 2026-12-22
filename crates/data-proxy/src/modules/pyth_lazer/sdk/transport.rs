//! The `ws` socket the Pyth SDK opens. Besides the shared [`WsEvents`] it
//! surfaces protocol pings (they reset the heartbeat) and error event
//! messages, and `close()` terminates the connection like `ws.terminate()`.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};

use crate::modules::shared::ws_transport::{WsEvents, WsSocket, CLOSED, CLOSING, CONNECTING, OPEN};

pub trait PoolSocketEvents: WsEvents {
	fn on_ping(&self);
	/// The `error` event with the `ErrorEvent.message`.
	fn on_error_event(&self, message: &str);
}

/// `new WebSocket(url)` with the listeners attached.
pub trait PoolTransport: Send + Sync {
	fn open(&self, url: &str, events: Arc<dyn PoolSocketEvents>) -> Arc<dyn WsSocket>;
}

#[derive(Default)]
pub struct TungstenitePoolTransport;

enum Command {
	Text(String),
	Terminate,
}

struct TungsteniteSocket {
	state: Arc<AtomicU8>,
	commands: mpsc::UnboundedSender<Command>,
}

impl PoolTransport for TungstenitePoolTransport {
	fn open(&self, url: &str, events: Arc<dyn PoolSocketEvents>) -> Arc<dyn WsSocket> {
		let (commands, receiver) = mpsc::unbounded_channel();
		let state = Arc::new(AtomicU8::new(CONNECTING));
		tokio::spawn(run_socket(url.to_string(), state.clone(), receiver, events));
		Arc::new(TungsteniteSocket { state, commands })
	}
}

impl WsSocket for TungsteniteSocket {
	fn ready_state(&self) -> u8 {
		self.state.load(Ordering::Acquire)
	}

	fn send(&self, frame: &str) -> Result<(), String> {
		match self.ready_state() {
			CONNECTING => Err("WebSocket is not open: readyState 0 (CONNECTING)".into()),
			OPEN => {
				let _ = self.commands.send(Command::Text(frame.to_string()));
				Ok(())
			}
			// `ws` drops sends after close without throwing.
			_ => Ok(()),
		}
	}

	fn close(&self) {
		let previous = self
			.state
			.fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| (state < CLOSING).then_some(CLOSING));
		if previous.is_ok() {
			let _ = self.commands.send(Command::Terminate);
		}
	}

	fn listen(&self, _events: Arc<dyn WsEvents>) {}
}

/// `ws` error event messages for the failures it reports the same way.
fn error_message(error: &WsError) -> String {
	match error {
		WsError::Http(response) => format!("Unexpected server response: {}", response.status().as_u16()),
		other => other.to_string(),
	}
}

async fn run_socket(
	url: String,
	state: Arc<AtomicU8>,
	mut commands: mpsc::UnboundedReceiver<Command>,
	events: Arc<dyn PoolSocketEvents>,
) {
	let connect = crate::services::tls::connect_ws(url.as_str());
	tokio::pin!(connect);
	let stream = loop {
		tokio::select! {
			result = &mut connect => match result {
				Ok((stream, _response)) => break stream,
				Err(error) => {
					state.store(CLOSED, Ordering::Release);
					events.on_error_event(&error_message(&error));
					events.on_close(1006, "", false);
					return;
				}
			},
			command = commands.recv() => {
				if matches!(command, Some(Command::Terminate) | None) {
					state.store(CLOSED, Ordering::Release);
					events.on_close(1006, "", false);
					return;
				}
			}
		}
	};
	let (mut write, mut read) = stream.split();
	if state.compare_exchange(CONNECTING, OPEN, Ordering::AcqRel, Ordering::Acquire).is_err() {
		state.store(CLOSED, Ordering::Release);
		events.on_close(1006, "", false);
		return;
	}
	events.on_open();

	let mut close: Option<(u16, String)> = None;
	loop {
		tokio::select! {
			message = read.next() => match message {
				Some(Ok(Message::Text(text))) => events.on_message(&text),
				Some(Ok(Message::Ping(_))) => events.on_ping(),
				Some(Ok(Message::Close(frame))) => {
					close = Some(match frame {
						Some(frame) => (u16::from(frame.code), frame.reason.to_string()),
						None => (u16::from(CloseCode::Status), String::new()),
					});
				}
				Some(Ok(_)) => {}
				Some(Err(error)) => {
					if close.is_none() && !matches!(error, WsError::ConnectionClosed | WsError::AlreadyClosed) {
						events.on_error_event(&error_message(&error));
					}
					break;
				}
				None => break,
			},
			command = commands.recv() => match command {
				Some(Command::Text(text)) => {
					if let Err(error) = write.send(Message::Text(text)).await {
						events.on_error_event(&error_message(&error));
						break;
					}
				}
				Some(Command::Terminate) | None => break,
			},
		}
	}
	state.store(CLOSED, Ordering::Release);
	match close {
		Some((code, reason)) => events.on_close(code, &reason, true),
		None => events.on_close(1006, "", false),
	}
}
