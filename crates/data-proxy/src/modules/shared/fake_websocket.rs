//! Test double for the WebSocket transport (`fake-websocket.test-helpers.ts`).

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;

use super::ws_transport::{WsEvents, WsSocket, WsTransport, CLOSED, CONNECTING, OPEN};

pub type SendImpl = Arc<dyn Fn(&FakeWebSocket, &str) -> Result<(), String> + Send + Sync>;

#[derive(Default)]
pub struct FakeTransport {
	instances: Mutex<Vec<Arc<FakeWebSocket>>>,
	send_impl: Arc<Mutex<Option<SendImpl>>>,
}

impl FakeTransport {
	pub fn new() -> Arc<FakeTransport> {
		Arc::new(FakeTransport::default())
	}

	pub fn instances(&self) -> Vec<Arc<FakeWebSocket>> {
		self.instances.lock().clone()
	}

	pub fn len(&self) -> usize {
		self.instances.lock().len()
	}

	pub fn instance(&self, index: usize) -> Arc<FakeWebSocket> {
		self.instances.lock()[index].clone()
	}

	pub fn set_send_impl(&self, send: impl Fn(&FakeWebSocket, &str) -> Result<(), String> + Send + Sync + 'static) {
		*self.send_impl.lock() = Some(Arc::new(send));
	}

	/// `waitForSocket(index)`: the socket once the client has attached its listeners.
	pub async fn wait_for_socket(&self, index: usize) -> Arc<FakeWebSocket> {
		for _ in 0..200 {
			let socket = self.instances.lock().get(index).cloned();
			if let Some(socket) = socket.filter(|socket| socket.has_listener()) {
				return socket;
			}
			tokio::time::sleep(Duration::from_millis(5)).await;
		}
		panic!("WebSocket #{index} was never created and listened to");
	}
}

impl WsTransport for FakeTransport {
	fn connect(&self, url: &str) -> Arc<dyn WsSocket> {
		let mut instances = self.instances.lock();
		let socket = Arc::new(FakeWebSocket {
			url: url.to_string(),
			index: instances.len(),
			ready_state: AtomicU8::new(CONNECTING),
			sent: Mutex::new(Vec::new()),
			events: Mutex::new(None),
			send_impl: self.send_impl.clone(),
		});
		instances.push(socket.clone());
		socket
	}
}

pub struct FakeWebSocket {
	pub url: String,
	pub index: usize,
	ready_state: AtomicU8,
	sent: Mutex<Vec<String>>,
	events: Mutex<Option<Arc<dyn WsEvents>>>,
	send_impl: Arc<Mutex<Option<SendImpl>>>,
}

impl FakeWebSocket {
	fn events(&self) -> Option<Arc<dyn WsEvents>> {
		self.events.lock().clone()
	}

	pub fn sent(&self) -> Vec<String> {
		self.sent.lock().clone()
	}

	pub fn clear_sent(&self) {
		self.sent.lock().clear();
	}

	pub fn push_sent(&self, frame: &str) {
		self.sent.lock().push(frame.to_string());
	}

	pub fn has_listener(&self) -> bool {
		self.events.lock().is_some()
	}

	pub fn trigger_open(&self) {
		self.ready_state.store(OPEN, Ordering::SeqCst);
		if let Some(events) = self.events() {
			events.on_open();
		}
	}

	pub fn trigger_message(&self, data: &str) {
		if let Some(events) = self.events() {
			events.on_message(data);
		}
	}

	pub fn trigger_close(&self, code: u16, reason: &str, was_clean: bool) {
		if self.ready_state.swap(CLOSED, Ordering::SeqCst) == CLOSED {
			return;
		}
		if let Some(events) = self.events() {
			events.on_close(code, reason, was_clean);
		}
	}

	pub fn trigger_error(&self) {
		if let Some(events) = self.events() {
			events.on_error();
		}
	}
}

impl WsSocket for FakeWebSocket {
	fn ready_state(&self) -> u8 {
		self.ready_state.load(Ordering::SeqCst)
	}

	fn send(&self, frame: &str) -> Result<(), String> {
		let send_impl = self.send_impl.lock().clone();
		match send_impl {
			Some(send) => send(self, frame),
			None => {
				self.push_sent(frame);
				Ok(())
			}
		}
	}

	fn close(&self) {
		self.trigger_close(1000, "", true);
	}

	fn listen(&self, events: Arc<dyn WsEvents>) {
		*self.events.lock() = Some(events);
	}
}

/// `setTimeout(r, 0)`: lets spawned tasks and due timers run.
pub async fn flush() {
	for _ in 0..5 {
		tokio::task::yield_now().await;
	}
	tokio::time::sleep(Duration::from_millis(1)).await;
	for _ in 0..5 {
		tokio::task::yield_now().await;
	}
}

/// Polls `predicate` every millisecond, like the TS `waitFor` helpers.
pub async fn wait_for(mut predicate: impl FnMut() -> bool, label: &str) {
	for _ in 0..2000 {
		if predicate() {
			return;
		}
		tokio::time::sleep(Duration::from_millis(1)).await;
	}
	panic!("Timed out waiting for {label}");
}
