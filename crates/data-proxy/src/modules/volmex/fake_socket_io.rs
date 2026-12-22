//! A local Engine.IO v4 / Socket.IO v4 websocket server for tests, standing
//! in for the TS tests' mocked `socket.io-client`.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::Message;

#[derive(Clone)]
pub struct FakeServerOptions {
	pub ping_interval_ms: u64,
	pub ping_timeout_ms: u64,
	/// Answer the client's namespace CONNECT (`40`) with `40{"sid":...}`.
	pub auto_connect: bool,
}

impl Default for FakeServerOptions {
	fn default() -> Self {
		FakeServerOptions {
			ping_interval_ms: 25_000,
			ping_timeout_ms: 20_000,
			auto_connect: true,
		}
	}
}

pub struct FakeConnection {
	/// Request target of the websocket upgrade.
	pub uri: String,
	received: Mutex<Vec<String>>,
	commands: mpsc::UnboundedSender<Option<String>>,
}

impl FakeConnection {
	pub fn received(&self) -> Vec<String> {
		self.received.lock().clone()
	}

	pub fn send(&self, frame: &str) {
		let _ = self.commands.send(Some(frame.to_string()));
	}

	/// Closes the websocket (a transport close for the client).
	pub fn close(&self) {
		let _ = self.commands.send(None);
	}
}

pub struct FakeSocketIoServer {
	pub addr: SocketAddr,
	connections: Arc<Mutex<Vec<Arc<FakeConnection>>>>,
	task: tokio::task::JoinHandle<()>,
}

impl Drop for FakeSocketIoServer {
	fn drop(&mut self) {
		self.task.abort();
	}
}

impl FakeSocketIoServer {
	pub async fn start(options: FakeServerOptions) -> FakeSocketIoServer {
		let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
		let addr = listener.local_addr().unwrap();
		let connections: Arc<Mutex<Vec<Arc<FakeConnection>>>> = Default::default();
		let registered = connections.clone();
		let task = tokio::spawn(async move {
			let mut sid = 0;
			while let Ok((stream, _)) = listener.accept().await {
				sid += 1;
				let options = options.clone();
				let registered = registered.clone();
				tokio::spawn(async move {
					let uri = Arc::new(Mutex::new(String::new()));
					let captured = uri.clone();
					let callback = move |request: &Request, response: Response| -> Result<Response, ErrorResponse> {
						*captured.lock() = request.uri().to_string();
						Ok(response)
					};
					let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(stream, callback).await else {
						return;
					};
					let (commands, mut pending) = mpsc::unbounded_channel();
					let connection = Arc::new(FakeConnection {
						uri: uri.lock().clone(),
						received: Mutex::new(Vec::new()),
						commands,
					});
					registered.lock().push(connection.clone());
					let open = format!(
						r#"0{{"sid":"engine-{sid}","upgrades":[],"pingInterval":{},"pingTimeout":{},"maxPayload":1000000}}"#,
						options.ping_interval_ms, options.ping_timeout_ms
					);
					if ws.send(Message::Text(open)).await.is_err() {
						return;
					}
					loop {
						tokio::select! {
							message = ws.next() => match message {
								Some(Ok(Message::Text(text))) => {
									connection.received.lock().push(text.clone());
									if options.auto_connect && text.starts_with("40") {
										let namespace = text[2..].to_string();
										let reply = format!(r#"40{namespace}{{"sid":"socket-{sid}"}}"#);
										let _ = ws.send(Message::Text(reply)).await;
									}
								}
								Some(Ok(_)) => {}
								_ => return,
							},
							command = pending.recv() => match command {
								Some(Some(frame)) => {
									let _ = ws.send(Message::Text(frame)).await;
								}
								_ => {
									let _ = ws.close(None).await;
									return;
								}
							},
						}
					}
				});
			}
		});
		FakeSocketIoServer { addr, connections, task }
	}

	pub fn url(&self) -> String {
		format!("ws://{}", self.addr)
	}

	pub fn connection_count(&self) -> usize {
		self.connections.lock().len()
	}

	pub async fn wait_for_connection(&self, index: usize) -> Arc<FakeConnection> {
		for _ in 0..2000 {
			if let Some(connection) = self.connections.lock().get(index).cloned() {
				return connection;
			}
			tokio::time::sleep(Duration::from_millis(1)).await;
		}
		panic!("Socket.IO connection #{index} never arrived");
	}
}
