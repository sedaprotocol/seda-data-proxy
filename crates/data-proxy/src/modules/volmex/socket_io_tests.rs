//! The Socket.IO client against a local Engine.IO server.

use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;

use super::fake_socket_io::{FakeServerOptions, FakeSocketIoServer};
use super::socket_io::{decode_packet, engine_io_endpoint, run_socket_io, Backoff, Packet, SocketIoEmitter, SocketIoHandler};
use crate::js::json::{stringify, Value};
use crate::modules::shared::fake_websocket::wait_for;

#[test]
fn builds_the_engine_io_url() {
	let endpoint = engine_io_endpoint("wss://ws-8jh89.volmex.finance", &[("jwtToken", "a.b.c")]).unwrap();
	assert_eq!(endpoint.url, "wss://ws-8jh89.volmex.finance/socket.io/?jwtToken=a.b.c&EIO=4&transport=websocket");
	assert_eq!(endpoint.namespace, "/");

	let endpoint = engine_io_endpoint("https://host:8443/admin", &[("jwtToken", "a b&c=d/é")]).unwrap();
	assert_eq!(
		endpoint.url,
		"wss://host:8443/socket.io/?jwtToken=a%20b%26c%3Dd%2F%C3%A9&EIO=4&transport=websocket"
	);
	assert_eq!(endpoint.namespace, "/admin");

	let endpoint = engine_io_endpoint("http://127.0.0.1:80", &[]).unwrap();
	assert_eq!(endpoint.url, "ws://127.0.0.1/socket.io/?EIO=4&transport=websocket");
	assert!(engine_io_endpoint("not a url", &[]).is_err());
}

#[test]
fn backoff_doubles_with_jitter_and_caps_at_5000ms() {
	let mut backoff = Backoff::new(1000.0);
	// rand 0: even branch, no deviation.
	assert_eq!(backoff.duration(0.0), 1000.0);
	assert_eq!(backoff.duration(0.0), 2000.0);
	assert_eq!(backoff.duration(0.0), 4000.0);
	assert_eq!(backoff.duration(0.0), 5000.0);
	backoff.reset();
	// floor(1.5) is odd: + floor(0.15 * 0.5 * 1000)
	assert_eq!(backoff.duration(0.15), 1075.0);
	backoff.reset();
	// floor(2.5) is even: - floor(0.25 * 0.5 * 1000)
	assert_eq!(backoff.duration(0.25), 875.0);
	// A delay above the max is capped from the first attempt.
	assert_eq!(Backoff::new(60_000.0).duration(0.0), 5000.0);
}

#[test]
fn decodes_packets() {
	assert!(matches!(decode_packet(r#"0{"sid":"x"}"#), Ok(("/", Packet::Connect(Some(_))))));
	assert!(matches!(decode_packet("1"), Ok(("/", Packet::Disconnect))));
	let Ok(("/", Packet::Event(args))) = decode_packet(r#"2["ev",{"a":1},2]"#) else {
		panic!("expected an event");
	};
	assert_eq!(stringify(&Value::array(args)), r#"["ev",{"a":1},2]"#);
	assert!(matches!(decode_packet(r#"2/admin,12["ev"]"#), Ok(("/admin", Packet::Event(_)))));
	assert!(matches!(decode_packet(r#"4{"message":"nope"}"#), Ok(("/", Packet::ConnectError(Some(_))))));
	assert!(matches!(decode_packet(r#"3[]"#), Ok(("/", Packet::Ack))));
	assert!(matches!(decode_packet(r#"51-["ev",{"_placeholder":true,"num":0}]"#), Ok((_, Packet::Binary))));
	// Payloads the socket.io-parser decoder rejects.
	assert!(decode_packet("0").is_err());
	assert!(decode_packet(r#"1{"a":1}"#).is_err());
	assert!(decode_packet(r#"2{"a":1}"#).is_err());
	assert!(decode_packet(r#"2[{"a":1}]"#).is_err());
	assert!(decode_packet("2[").is_err());
	assert!(decode_packet("9").is_err());
}

#[derive(Default)]
struct Recorder {
	events: Mutex<Vec<String>>,
	emit_on_connect: bool,
}

impl Recorder {
	fn events(&self) -> Vec<String> {
		self.events.lock().clone()
	}

	fn count(&self, prefix: &str) -> usize {
		self.events().iter().filter(|event| event.starts_with(prefix)).count()
	}
}

impl SocketIoHandler for Recorder {
	fn on_connect(&self, socket: &SocketIoEmitter) {
		self.events.lock().push("connect".into());
		if self.emit_on_connect {
			socket.emit("hello", &Value::from("world"));
		}
	}

	fn on_event(&self, event: &str, args: &[Value]) {
		self.events.lock().push(format!("event {event} {}", stringify(&Value::array(args.to_vec()))));
	}

	fn on_disconnect(&self, reason: &str) {
		self.events.lock().push(format!("disconnect {reason}"));
	}

	fn on_connect_error(&self, error: &str) {
		self.events.lock().push(format!("connect_error {error}"));
	}
}

fn spawn_client(server: &FakeSocketIoServer, path: &str, recorder: &Arc<Recorder>) -> tokio::task::JoinHandle<()> {
	let endpoint = engine_io_endpoint(&format!("{}{path}", server.url()), &[("jwtToken", "t")]).unwrap();
	let handler: Arc<dyn SocketIoHandler> = recorder.clone();
	tokio::spawn(run_socket_io(endpoint, 10.0, handler))
}

#[tokio::test]
async fn connects_the_namespace_answers_pings_and_emits() {
	let server = FakeSocketIoServer::start(FakeServerOptions::default()).await;
	let recorder = Arc::new(Recorder {
		emit_on_connect: true,
		..Default::default()
	});
	let client = spawn_client(&server, "", &recorder);

	let connection = server.wait_for_connection(0).await;
	assert_eq!(connection.uri, "/socket.io/?jwtToken=t&EIO=4&transport=websocket");
	wait_for(|| connection.received().len() >= 2, "CONNECT and emit").await;
	assert_eq!(connection.received(), vec!["40".to_string(), r#"42["hello","world"]"#.to_string()]);

	connection.send("2");
	wait_for(|| connection.received().contains(&"3".to_string()), "pong").await;

	connection.send(r#"42["prices",{"a":1}]"#);
	wait_for(|| recorder.count("event") == 1, "event").await;
	assert_eq!(recorder.events(), vec!["connect".to_string(), r#"event prices [{"a":1}]"#.to_string()]);
	client.abort();
}

#[tokio::test]
async fn delivers_events_received_before_connect_first() {
	let server = FakeSocketIoServer::start(FakeServerOptions {
		auto_connect: false,
		..Default::default()
	})
	.await;
	let recorder = Arc::new(Recorder::default());
	let client = spawn_client(&server, "/admin", &recorder);

	let connection = server.wait_for_connection(0).await;
	wait_for(|| !connection.received().is_empty(), "CONNECT").await;
	assert_eq!(connection.received(), vec!["40/admin,".to_string()]);
	connection.send(r#"42/admin,["early",1]"#);
	connection.send(r#"42["other-namespace",1]"#);
	connection.send(r#"40/admin,{"sid":"s"}"#);
	wait_for(|| recorder.count("connect") == 1, "connect").await;
	assert_eq!(recorder.events(), vec!["event early [1]".to_string(), "connect".to_string()]);
	client.abort();
}

#[tokio::test]
async fn reconnects_after_a_transport_close() {
	let server = FakeSocketIoServer::start(FakeServerOptions::default()).await;
	let recorder = Arc::new(Recorder::default());
	let client = spawn_client(&server, "", &recorder);

	let first = server.wait_for_connection(0).await;
	wait_for(|| recorder.count("connect") == 1, "connect").await;
	first.close();
	server.wait_for_connection(1).await;
	wait_for(|| recorder.count("connect") == 2, "reconnect").await;
	assert_eq!(
		recorder.events(),
		vec!["connect".to_string(), "disconnect transport close".to_string(), "connect".to_string()]
	);
	client.abort();
}

#[tokio::test]
async fn reconnects_after_a_ping_timeout() {
	let server = FakeSocketIoServer::start(FakeServerOptions {
		ping_interval_ms: 20,
		ping_timeout_ms: 20,
		auto_connect: true,
	})
	.await;
	let recorder = Arc::new(Recorder::default());
	let client = spawn_client(&server, "", &recorder);

	wait_for(|| recorder.count("disconnect ping timeout") >= 1, "ping timeout").await;
	server.wait_for_connection(1).await;
	client.abort();
}

#[tokio::test]
async fn stops_after_a_server_side_namespace_disconnect() {
	let server = FakeSocketIoServer::start(FakeServerOptions::default()).await;
	let recorder = Arc::new(Recorder::default());
	let client = spawn_client(&server, "", &recorder);

	let connection = server.wait_for_connection(0).await;
	wait_for(|| recorder.count("connect") == 1, "connect").await;
	connection.send("41");
	wait_for(|| client.is_finished(), "client stops").await;
	tokio::time::sleep(Duration::from_millis(50)).await;
	assert_eq!(server.connection_count(), 1);
	assert_eq!(recorder.events(), vec!["connect".to_string(), "disconnect io server disconnect".to_string()]);
}

#[tokio::test]
async fn stops_after_a_connect_error_packet() {
	let server = FakeSocketIoServer::start(FakeServerOptions {
		auto_connect: false,
		..Default::default()
	})
	.await;
	let recorder = Arc::new(Recorder::default());
	let client = spawn_client(&server, "", &recorder);

	let connection = server.wait_for_connection(0).await;
	connection.send(r#"44{"message":"Not authorized"}"#);
	wait_for(|| client.is_finished(), "client stops").await;
	assert_eq!(recorder.events(), vec!["connect_error Not authorized".to_string()]);
}

#[tokio::test]
async fn retries_when_the_server_is_unreachable() {
	let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
	let port = listener.local_addr().unwrap().port();
	drop(listener);
	let recorder = Arc::new(Recorder::default());
	let endpoint = engine_io_endpoint(&format!("ws://127.0.0.1:{port}"), &[]).unwrap();
	let handler: Arc<dyn SocketIoHandler> = recorder.clone();
	let client = tokio::spawn(run_socket_io(endpoint, 1.0, handler));

	wait_for(|| recorder.count("connect_error websocket error") >= 3, "retries").await;
	client.abort();
}
