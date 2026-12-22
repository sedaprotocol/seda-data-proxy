//! Pyth SDK port (pool, resilient socket, `getSymbols`, URL auth) and the
//! module running on top of it, plus exact response shapes.

use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::errors::LazerError;
use super::pyth_lazer::{pyth_lazer_module_service, LazerClient, PythLazerModule};
use super::pyth_lazer_tests::{adjust, create_module, json_body, make_config, make_route, route_200ms, FakeLazerClient};
use super::sdk::client::{PythLazerClient, PythLazerClientConfig};
use super::sdk::resilient_websocket::ErrorCallback;
use super::sdk::transport::{PoolSocketEvents, PoolTransport};
use super::sdk::url_util::add_auth_token_to_web_socket_url;
use super::sdk::websocket_pool::{WebSocketPool, WebSocketPoolConfig};
use crate::config::config_parser::{Route, RouteKind};
use crate::js::json::Value;
use crate::modules::module::{ModuleHandlers, ModuleRequest, ModuleResponse};
use crate::modules::shared::fake_websocket::{flush, FakeTransport, FakeWebSocket};
use crate::modules::shared::ws_transport::{WsSocket, WsTransport, CLOSED};
use crate::modules::ticker_module::test_support::j;
use crate::services::socket_health::SocketHealthRegistry;
use crate::utils::match_route_path::Params;

struct FakePoolTransport(Arc<FakeTransport>);

impl PoolTransport for FakePoolTransport {
	fn open(&self, url: &str, events: Arc<dyn PoolSocketEvents>) -> Arc<dyn WsSocket> {
		let socket = self.0.connect(url);
		socket.listen(events);
		socket
	}
}

type Recorded = Arc<Mutex<Vec<String>>>;

fn recorder(recorded: &Recorded) -> ErrorCallback {
	let recorded = recorded.clone();
	Arc::new(move |error: &LazerError| recorded.lock().push(error.message.clone()))
}

fn pool_config(urls: &[&str], num_connections: usize, pool_errors: &Recorded) -> WebSocketPoolConfig {
	WebSocketPoolConfig {
		urls: Some(urls.iter().map(|url| url.to_string()).collect()),
		num_connections: Some(num_connections),
		on_web_socket_pool_error: Some(recorder(pool_errors)),
		on_web_socket_error: None,
	}
}

/// Creates the pool and opens socket #0 so `create` resolves.
async fn open_pool(transport: &Arc<FakeTransport>, config: WebSocketPoolConfig) -> Arc<WebSocketPool> {
	let pool_transport: Arc<dyn PoolTransport> = Arc::new(FakePoolTransport(transport.clone()));
	let create = tokio::spawn(async move { WebSocketPool::create(config, "tok", pool_transport).await });
	transport.wait_for_socket(0).await.trigger_open();
	create.await.unwrap().expect("pool to be created")
}

fn record_messages(pool: &WebSocketPool) -> Recorded {
	let messages: Recorded = Default::default();
	let sink = messages.clone();
	pool.add_message_listener(Arc::new(move |value: &Value| {
		sink.lock().push(crate::js::json::stringify(value));
		Ok(())
	}));
	messages
}

mod add_auth_token_to_web_socket_url {
	use super::*;

	#[test]
	fn puts_the_token_in_the_access_token_query_param() {
		assert_eq!(
			add_auth_token_to_web_socket_url("wss://pyth-lazer-0.dourolabs.app/v1/stream", "k").unwrap(),
			"wss://pyth-lazer-0.dourolabs.app/v1/stream?ACCESS_TOKEN=k"
		);
		assert_eq!(
			add_auth_token_to_web_socket_url("wss://h/s?a=1&ACCESS_TOKEN=old&ACCESS_TOKEN=x", "a b/+").unwrap(),
			"wss://h/s?a=1&ACCESS_TOKEN=a+b%2F%2B"
		);
		assert_eq!(add_auth_token_to_web_socket_url("wss://h", "k").unwrap(), "wss://h/?ACCESS_TOKEN=k");
	}

	#[test]
	fn leaves_the_url_alone_without_a_token_and_rejects_invalid_urls() {
		assert_eq!(add_auth_token_to_web_socket_url("wss://h/s", "").unwrap(), "wss://h/s");
		assert_eq!(add_auth_token_to_web_socket_url("not a url", "k").unwrap_err(), "TypeError: Invalid URL");
	}
}

mod web_socket_pool {
	use super::*;

	#[tokio::test(start_paused = true)]
	async fn create_waits_for_one_open_connection_and_assigns_urls_round_robin() {
		let transport = FakeTransport::new();
		let errors: Recorded = Default::default();
		let pool_transport: Arc<dyn PoolTransport> = Arc::new(FakePoolTransport(transport.clone()));
		let config = pool_config(&["wss://a.test/v1/stream", "wss://b.test/v1/stream"], 3, &errors);
		let create = tokio::spawn(async move { WebSocketPool::create(config, "tok", pool_transport).await });

		transport.wait_for_socket(2).await;
		let urls: Vec<String> = transport.instances().iter().map(|socket| socket.url.clone()).collect();
		assert_eq!(
			urls,
			vec![
				"wss://a.test/v1/stream?ACCESS_TOKEN=tok",
				"wss://b.test/v1/stream?ACCESS_TOKEN=tok",
				"wss://a.test/v1/stream?ACCESS_TOKEN=tok",
			]
		);
		adjust(Duration::from_millis(500)).await;
		assert!(!create.is_finished());

		transport.instance(1).trigger_open();
		adjust(Duration::from_millis(100)).await;
		assert!(create.is_finished());
		assert!(create.await.unwrap().is_ok());
	}

	#[tokio::test(start_paused = true)]
	async fn create_fails_without_urls() {
		let errors: Recorded = Default::default();
		let transport: Arc<dyn PoolTransport> = Arc::new(FakePoolTransport(FakeTransport::new()));
		let result = WebSocketPool::create(pool_config(&[], 1, &errors), "tok", transport.clone()).await;
		assert_eq!(result.err().unwrap(), "Error: URLs must not be null or empty");
		let result = WebSocketPool::create(pool_config(&["::nope"], 1, &errors), "tok", transport).await;
		assert_eq!(result.err().unwrap(), "TypeError: Invalid URL");
	}

	#[tokio::test(start_paused = true)]
	async fn dedupes_identical_message_text_across_connections_for_10_seconds() {
		let transport = FakeTransport::new();
		let errors: Recorded = Default::default();
		let pool = open_pool(&transport, pool_config(&["wss://a.test/s"], 2, &errors)).await;
		transport.instance(1).trigger_open();
		let messages = record_messages(&pool);

		let frame = r#"{"type":"streamUpdated","subscriptionId":0}"#;
		transport.instance(0).trigger_message(frame);
		transport.instance(1).trigger_message(frame);
		transport.instance(1).trigger_message(r#"{"type":"streamUpdated", "subscriptionId":0}"#);
		assert_eq!(messages.lock().len(), 2);

		adjust(Duration::from_millis(9_900)).await;
		transport.instance(0).trigger_message(frame);
		assert_eq!(messages.lock().len(), 2);

		adjust(Duration::from_millis(200)).await;
		transport.instance(0).trigger_message(frame);
		assert_eq!(messages.lock().len(), 3);
		assert!(errors.lock().is_empty());
	}

	#[tokio::test(start_paused = true)]
	async fn turns_error_frames_into_pool_errors_instead_of_messages() {
		let transport = FakeTransport::new();
		let errors: Recorded = Default::default();
		let pool = open_pool(&transport, pool_config(&["wss://a.test/s"], 1, &errors)).await;
		let messages = record_messages(&pool);
		let socket = transport.instance(0);

		socket.trigger_message(
			r#"{"type":"subscriptionError","subscriptionId":3,"error":"Feeds are not stable: 2701 (coming_soon)"}"#,
		);
		socket.trigger_message(r#"{"type":"error","error":"bad request"}"#);
		socket.trigger_message("null");
		socket.trigger_message("not json");

		assert!(messages.lock().is_empty());
		let errors = errors.lock().clone();
		assert_eq!(errors[0], "Error occurred for subscription ID 3: Feeds are not stable: 2701 (coming_soon)");
		assert_eq!(errors[1], "Error: bad request");
		assert_eq!(errors[2], "Cannot read properties of null (reading 'type')");
		assert!(errors[3].starts_with("Unexpected token"), "{}", errors[3]);
	}

	#[tokio::test(start_paused = true)]
	async fn reports_message_listener_failures_as_pool_errors() {
		let transport = FakeTransport::new();
		let errors: Recorded = Default::default();
		let pool = open_pool(&transport, pool_config(&["wss://a.test/s"], 1, &errors)).await;
		pool.add_message_listener(Arc::new(|_: &Value| Err("boom".to_string())));
		transport.instance(0).trigger_message(r#"{"type":"subscribed","subscriptionId":1}"#);
		assert_eq!(*errors.lock(), vec!["boom".to_string()]);
	}

	#[tokio::test(start_paused = true)]
	async fn sends_to_open_sockets_and_resends_remaining_subscriptions_in_order_on_open() {
		let transport = FakeTransport::new();
		let errors: Recorded = Default::default();
		let pool = open_pool(&transport, pool_config(&["wss://a.test/s"], 2, &errors)).await;
		let first = j(r#"{"type":"subscribe","subscriptionId":1,"channel":"real_time"}"#);
		let second = j(r#"{"type":"subscribe","subscriptionId":2,"channel":"real_time"}"#);
		pool.add_subscription(&first);
		pool.add_subscription(&second);
		pool.remove_subscription(1.0);

		assert_eq!(
			transport.instance(0).sent(),
			vec![
				r#"{"type":"subscribe","subscriptionId":1,"channel":"real_time"}"#,
				r#"{"type":"subscribe","subscriptionId":2,"channel":"real_time"}"#,
				r#"{"subscriptionId":1,"type":"unsubscribe"}"#,
			]
		);
		assert!(transport.instance(1).sent().is_empty());

		transport.instance(1).trigger_open();
		assert_eq!(transport.instance(1).sent(), vec![r#"{"type":"subscribe","subscriptionId":2,"channel":"real_time"}"#]);

		transport.instance(0).trigger_close(1006, "", false);
		adjust(Duration::from_millis(20)).await;
		let reconnected = transport.wait_for_socket(2).await;
		reconnected.trigger_open();
		assert_eq!(reconnected.sent(), vec![r#"{"type":"subscribe","subscriptionId":2,"channel":"real_time"}"#]);
	}

	#[tokio::test(start_paused = true)]
	async fn reconnects_after_5_seconds_without_a_message() {
		let transport = FakeTransport::new();
		let errors: Recorded = Default::default();
		let pool = open_pool(&transport, pool_config(&["wss://a.test/s"], 1, &errors)).await;
		let timeouts: Arc<Mutex<Vec<(usize, String)>>> = Default::default();
		{
			let timeouts = timeouts.clone();
			pool.add_connection_timeout_listener(Arc::new(move |index, endpoint: &str| {
				timeouts.lock().push((index, endpoint.to_string()));
			}));
		}

		adjust(Duration::from_millis(4_000)).await;
		transport.instance(0).trigger_message(r#"{"n":1}"#);
		adjust(Duration::from_millis(4_000)).await;
		assert!(timeouts.lock().is_empty());

		adjust(Duration::from_millis(1_100)).await;
		assert_eq!(*timeouts.lock(), vec![(0, "wss://a.test/s?ACCESS_TOKEN=tok".to_string())]);
		assert_eq!(transport.instance(0).ready_state(), CLOSED);

		adjust(Duration::from_millis(25)).await;
		assert_eq!(transport.len(), 2);
	}

	#[tokio::test(start_paused = true)]
	async fn backs_off_exponentially_between_failed_attempts() {
		let transport = FakeTransport::new();
		let errors: Recorded = Default::default();
		let _pool = open_pool(&transport, pool_config(&["wss://a.test/s"], 1, &errors)).await;
		let close_and_wait = |index: usize| {
			let socket: Arc<FakeWebSocket> = transport.instance(index);
			socket.trigger_close(1006, "", false);
		};

		for (attempt, delay) in [(1, 20), (2, 40), (3, 80), (4, 160)] {
			close_and_wait(attempt - 1);
			adjust(Duration::from_millis(delay - 2)).await;
			assert_eq!(transport.len(), attempt, "attempt {attempt} reconnected too early");
			adjust(Duration::from_millis(3)).await;
			assert_eq!(transport.len(), attempt + 1, "attempt {attempt} did not reconnect after {delay}ms");
		}
	}

	#[tokio::test(start_paused = true)]
	async fn reports_all_down_and_restored_by_polling_every_100ms() {
		let transport = FakeTransport::new();
		let errors: Recorded = Default::default();
		let pool = open_pool(&transport, pool_config(&["wss://a.test/s"], 1, &errors)).await;
		adjust(Duration::from_millis(200)).await;
		let events: Recorded = Default::default();
		{
			let events = events.clone();
			pool.add_all_connections_down_listener(Arc::new(move || events.lock().push("down".into())));
		}
		{
			let events = events.clone();
			pool.add_connection_restored_listener(Arc::new(move || events.lock().push("restored".into())));
		}

		transport.instance(0).trigger_close(1006, "", false);
		adjust(Duration::from_millis(100)).await;
		assert_eq!(*events.lock(), vec!["down".to_string()]);

		transport.wait_for_socket(1).await.trigger_open();
		adjust(Duration::from_millis(100)).await;
		assert_eq!(*events.lock(), vec!["down".to_string(), "restored".to_string()]);
	}
}

/// A one-shot HTTP server answering with `status` and `body`; returns its base
/// URL and the raw request it received.
async fn serve_once(status: u16, body: &'static str) -> (String, tokio::task::JoinHandle<String>) {
	let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
	let address = listener.local_addr().unwrap();
	let handle = tokio::spawn(async move {
		let (mut stream, _) = listener.accept().await.unwrap();
		let mut request = Vec::new();
		let mut buffer = [0u8; 4096];
		while !request.ends_with(b"\r\n\r\n") {
			let read = stream.read(&mut buffer).await.unwrap();
			if read == 0 {
				break;
			}
			request.extend_from_slice(&buffer[..read]);
		}
		let response = format!(
			"HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
			body.len()
		);
		stream.write_all(response.as_bytes()).await.unwrap();
		String::from_utf8_lossy(&request).into_owned()
	});
	(format!("http://{address}"), handle)
}

async fn client_with_metadata(metadata_service_url: &str) -> PythLazerClient {
	let transport = FakeTransport::new();
	let pool_transport: Arc<dyn PoolTransport> = Arc::new(FakePoolTransport(transport.clone()));
	let config = PythLazerClientConfig {
		token: "tok".into(),
		metadata_service_url: Some(metadata_service_url.to_string()),
		web_socket_pool_config: WebSocketPoolConfig {
			urls: Some(vec!["wss://a.test/s".into()]),
			num_connections: Some(1),
			..WebSocketPoolConfig::default()
		},
	};
	let create = tokio::spawn(async move { PythLazerClient::create(config, pool_transport).await });
	transport.wait_for_socket(0).await.trigger_open();
	create.await.unwrap().unwrap()
}

mod get_symbols {
	use super::*;

	#[tokio::test]
	async fn queries_the_metadata_service_with_the_bearer_token() {
		let (base, request) = serve_once(200, r#"[{"symbol":"Crypto.BTC/USD","pyth_lazer_id":1}]"#).await;
		let client = client_with_metadata(&format!("{base}//")).await;
		let symbols = client.get_symbols(Some("Crypto.BTC/USD")).await.unwrap();
		assert_eq!(crate::js::json::stringify(&symbols), r#"[{"symbol":"Crypto.BTC/USD","pyth_lazer_id":1}]"#);
		let request = request.await.unwrap();
		assert!(request.starts_with("GET /v1/symbols?query=Crypto.BTC%2FUSD HTTP/1.1\r\n"), "{request}");
		assert!(request.to_lowercase().contains("\r\nauthorization: bearer tok\r\n"), "{request}");
		client.shutdown();
	}

	#[tokio::test]
	async fn wraps_failures_in_the_sdk_error_text() {
		let (base, _request) = serve_once(401, "nope").await;
		let client = client_with_metadata(&base).await;
		assert_eq!(
			client.get_symbols(Some("X")).await.unwrap_err(),
			"Error: Failed to fetch symbols: HTTP error! status: 401 - nope"
		);

		let (base, _request) = serve_once(200, "<html>").await;
		let client = client_with_metadata(&base).await;
		let error = client.get_symbols(Some("X")).await.unwrap_err();
		assert!(error.starts_with("Error: Failed to fetch symbols: Unexpected token '<'"), "{error}");

		let unused = TcpListener::bind("127.0.0.1:0").await.unwrap();
		let base = format!("http://{}", unused.local_addr().unwrap());
		drop(unused);
		let client = client_with_metadata(&base).await;
		assert_eq!(client.get_symbols(Some("X")).await.unwrap_err(), "Error: Failed to fetch symbols: fetch failed");
	}
}

mod tungstenite_pool_transport {
	use futures_util::{SinkExt, StreamExt};
	use tokio_tungstenite::tungstenite::Message;

	use super::*;
	use crate::modules::pyth_lazer::sdk::transport::TungstenitePoolTransport;
	use crate::modules::shared::fake_websocket::wait_for;
	use crate::modules::shared::ws_transport::{WsEvents, OPEN};

	#[derive(Default)]
	struct Events(Mutex<Vec<String>>);

	impl Events {
		fn has(&self, event: &str) -> bool {
			self.0.lock().iter().any(|recorded| recorded == event)
		}
	}

	impl WsEvents for Events {
		fn on_open(&self) {
			self.0.lock().push("open".into());
		}

		fn on_message(&self, raw: &str) {
			self.0.lock().push(format!("message {raw}"));
		}

		fn on_error(&self) {
			self.0.lock().push("error".into());
		}

		fn on_close(&self, code: u16, _reason: &str, _was_clean: bool) {
			self.0.lock().push(format!("close {code}"));
		}
	}

	impl PoolSocketEvents for Events {
		fn on_ping(&self) {
			self.0.lock().push("ping".into());
		}

		fn on_error_event(&self, message: &str) {
			self.0.lock().push(format!("error {message}"));
		}
	}

	#[tokio::test]
	async fn surfaces_pings_messages_and_terminates() {
		let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
		let address = listener.local_addr().unwrap();
		let received: Recorded = Default::default();
		let server_received = received.clone();
		tokio::spawn(async move {
			let (stream, _) = listener.accept().await.unwrap();
			let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
			ws.send(Message::Ping(Vec::new().into())).await.unwrap();
			ws.send(Message::Text("hi".into())).await.unwrap();
			while let Some(Ok(message)) = ws.next().await {
				if let Message::Text(text) = message {
					server_received.lock().push(text.to_string());
				}
			}
		});

		let events = Arc::new(Events::default());
		let socket = TungstenitePoolTransport.open(&format!("ws://{address}/v1/stream?ACCESS_TOKEN=k"), events.clone());
		wait_for(|| events.has("message hi"), "message").await;
		assert_eq!(socket.ready_state(), OPEN);
		assert_eq!(events.0.lock()[..3], ["open".to_string(), "ping".to_string(), "message hi".to_string()]);

		socket.send(r#"{"type":"subscribe"}"#).unwrap();
		wait_for(|| !received.lock().is_empty(), "server to receive").await;
		assert_eq!(*received.lock(), vec![r#"{"type":"subscribe"}"#.to_string()]);

		socket.close();
		wait_for(|| events.has("close 1006"), "close").await;
		assert_eq!(socket.ready_state(), CLOSED);
	}

	#[tokio::test]
	async fn reports_rejected_handshakes_like_ws() {
		let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
		let address = listener.local_addr().unwrap();
		tokio::spawn(async move {
			let (mut stream, _) = listener.accept().await.unwrap();
			let mut buffer = [0u8; 4096];
			let _ = stream.read(&mut buffer).await;
			let _ = stream.write_all(b"HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\n\r\n").await;
		});

		let events = Arc::new(Events::default());
		let _socket = TungstenitePoolTransport.open(&format!("ws://{address}/v1/stream"), events.clone());
		wait_for(|| events.has("close 1006"), "close").await;
		assert_eq!(
			*events.0.lock(),
			vec!["error Unexpected server response: 401".to_string(), "close 1006".to_string()]
		);
	}
}

mod module_over_pool {
	use super::*;

	async fn module_over_fake_sockets(transport: &Arc<FakeTransport>) -> Arc<PythLazerModule> {
		let config = make_config(r#"{"streamUrls":["wss://stream.test/v1/stream"],"numConnections":2}"#);
		let pool_transport: Arc<dyn PoolTransport> = Arc::new(FakePoolTransport(transport.clone()));
		let create = tokio::spawn(async move {
			pyth_lazer_module_service(&config, &SocketHealthRegistry::new(), move |client_config| async move {
				let client = PythLazerClient::create(client_config, pool_transport).await?;
				Ok(Arc::new(client) as Arc<dyn LazerClient>)
			})
			.await
		});
		transport.wait_for_socket(0).await.trigger_open();
		transport.wait_for_socket(1).await.trigger_open();
		let module = create.await.unwrap().unwrap();
		module.start().await;
		module
	}

	fn both(transport: &FakeTransport, frame: &str) {
		transport.instance(0).trigger_message(frame);
		transport.instance(1).trigger_message(frame);
	}

	fn get(symbols: &str) -> (Params, ModuleRequest) {
		(
			[("symbols".to_string(), symbols.to_string())].into_iter().collect(),
			ModuleRequest {
				method: "GET".into(),
				url: "http://localhost/".into(),
				body: None,
			},
		)
	}

	#[tokio::test(start_paused = true)]
	async fn authenticates_via_url_and_sends_the_subscribe_frame() {
		let transport = FakeTransport::new();
		let _module = module_over_fake_sockets(&transport).await;
		assert_eq!(transport.instance(0).url, "wss://stream.test/v1/stream?ACCESS_TOKEN=test-api-key");
		let expected = r#"{"type":"subscribe","channel":"fixed_rate@200ms","formats":[],"properties":["bestAskPrice","bestBidPrice","confidence","emaConfidence","emaPrice","exponent","feedUpdateTimestamp","fundingRate","fundingRateInterval","fundingTimestamp","marketSession","price","publisherCount"],"subscriptionId":0,"priceFeedIds":[1],"ignoreInvalidFeedIds":true}"#;
		assert_eq!(transport.instance(0).sent(), vec![expected]);
		assert_eq!(transport.instance(1).sent(), vec![expected]);
	}

	#[tokio::test(start_paused = true)]
	async fn serves_deduplicated_updates_as_text_responses() {
		let transport = FakeTransport::new();
		let module = module_over_fake_sockets(&transport).await;
		both(
			&transport,
			r#"{"type":"streamUpdated","subscriptionId":0,"parsed":{"timestampUs":"1","priceFeeds":[{"priceFeedId":1,"price":"100","exponent":-8}]}}"#,
		);

		let (params, request) = get("1");
		let response = module.handle_request(&route_200ms(), &params, &request).await;
		assert_eq!(response.status, 200);
		assert_eq!(response.header("content-type"), Some("text/plain;charset=UTF-8"));
		assert_eq!(response.body, r#"[{"priceFeedId":1,"price":"100","exponent":-8,"symbol":"1","__sedaHasPrice":true}]"#);
	}

	#[tokio::test(start_paused = true)]
	async fn fails_waits_for_an_unstable_feed_and_unsubscribes_after_the_next_ack() {
		let transport = FakeTransport::new();
		let module = module_over_fake_sockets(&transport).await;

		let pending = {
			let module = module.clone();
			let (params, request) = get("2");
			tokio::spawn(async move { module.handle_request(&route_200ms(), &params, &request).await })
		};
		flush().await;
		assert_eq!(transport.instance(0).sent().len(), 2);

		both(
			&transport,
			r#"{"type":"subscriptionError","subscriptionId":1,"error":"API key has insufficient access for the following reasons: Feeds are not stable: 2 (coming_soon)"}"#,
		);
		flush().await;
		assert!(pending.is_finished(), "the error should fail the wait before the 3s timeout");
		let response = pending.await.unwrap();
		assert_eq!(response.body, r#"[{"priceFeedId":2,"symbol":"2","__sedaHasPrice":false}]"#);

		// The SDK never hands subscriptionError frames to listeners, so id 1 is still outstanding.
		both(&transport, r#"{"type":"subscribed","subscriptionId":1}"#);
		assert_eq!(transport.instance(0).sent().last().unwrap(), r#"{"subscriptionId":0,"type":"unsubscribe"}"#);
	}
}

mod response_shapes {
	use super::*;

	fn params(symbols: &str) -> Params {
		[("symbols".to_string(), symbols.to_string())].into_iter().collect()
	}

	fn request(body: Option<&str>) -> ModuleRequest {
		ModuleRequest {
			method: if body.is_some() { "POST" } else { "GET" }.into(),
			url: "http://localhost/".into(),
			body: body.map(str::to_string),
		}
	}

	fn latest_price_route() -> Route {
		make_route(r#"{"type":"pyth-lazer","moduleName":"pyth","path":"/v1/latest_price","method":["POST"]}"#)
	}

	fn assert_error(response: &ModuleResponse, status: u16, body: &str) {
		assert_eq!(response.status, status);
		assert_eq!(response.header("content-type"), Some("application/json"));
		assert_eq!(response.body, body);
	}

	#[tokio::test(start_paused = true)]
	async fn request_errors_serialise_like_create_error_response() {
		let fake = FakeLazerClient::new();
		let module = create_module(&fake, make_config(r#"{"maxFeedsPerRequest":2}"#)).await;
		module.start().await;

		let response = module.handle_request(&route_200ms(), &params("-1"), &request(None)).await;
		assert_error(
			&response,
			400,
			r#"{"data_proxy_error":"Failed to handle Pyth Lazer request: Price feed ID is not a u32: -1","_tag":"FailedToHandlePythLazerRequestError","status":400}"#,
		);

		let response = module.handle_request(&route_200ms(), &params("1,2,3"), &request(None)).await;
		assert_error(
			&response,
			400,
			r#"{"data_proxy_error":"Failed to handle Pyth Lazer request: Too many price feeds, max is 2 but got 3","_tag":"FailedToHandlePythLazerRequestError","status":400}"#,
		);

		let response = module.handle_request(&route_200ms(), &params("Crypto.NOPE/USD"), &request(None)).await;
		assert_error(
			&response,
			400,
			r#"{"data_proxy_error":"Failed to get price ID by symbol: Symbol not found: Crypto.NOPE/USD","_tag":"FailedToGetSymbolPriceIdError","status":400}"#,
		);

		let response = module.handle_request(&latest_price_route(), &Params::new(), &request(Some("{nope"))).await;
		assert_error(
			&response,
			400,
			r#"{"data_proxy_error":"Failed to handle Pyth Lazer request: Request body must be valid JSON","_tag":"FailedToHandlePythLazerRequestError","status":400}"#,
		);

		let response = module.handle_request(&latest_price_route(), &Params::new(), &request(None)).await;
		assert_error(
			&response,
			400,
			r#"{"data_proxy_error":"Failed to handle Pyth Lazer request: Request body must include a non-empty priceFeedIds or priceFeedSymbols array","_tag":"FailedToHandlePythLazerRequestError","status":400}"#,
		);

		let mut other = route_200ms();
		other.kind = RouteKind::Hydromancer;
		let response = module.handle_request(&other, &params("1"), &request(None)).await;
		assert_error(
			&response,
			500,
			r#"{"data_proxy_error":"Failed to handle request: Route is not a Pyth Lazer module","msg":"Route is not a Pyth Lazer module","_tag":"FailedToHandleRequest","status":500}"#,
		);
	}

	#[tokio::test(start_paused = true)]
	async fn path_misses_keep_the_raw_token_after_the_wait_timeout() {
		let fake = FakeLazerClient::new();
		let module = create_module(&fake, make_config("{}")).await;
		module.start().await;
		let pending = {
			let module = module.clone();
			tokio::spawn(async move { module.handle_request(&route_200ms(), &params("77777, 1"), &request(None)).await })
		};
		flush().await;
		fake.deliver_tick(fake.call(1).subscription_id, &[1], "0");
		adjust(Duration::from_secs(3)).await;
		let response = pending.await.unwrap();
		assert_eq!(response.status, 200);
		assert_eq!(
			response.body,
			r#"[{"priceFeedId":77777,"symbol":"77777","__sedaHasPrice":false},{"priceFeedId":1,"price":"100","symbol":" 1","__sedaHasPrice":true}]"#
		);
	}

	#[tokio::test(start_paused = true)]
	async fn latest_price_uses_the_newest_timestamp_and_pro_key_order() {
		let fake = FakeLazerClient::new();
		let module = create_module(&fake, make_config(r#"{"priceFeedIds":[{"name":"A","id":1},{"name":"B","id":2}]}"#)).await;
		module.start().await;
		let id = fake.call(0).subscription_id;
		fake.deliver_parsed(id, "250", r#"[{"priceFeedId":2,"price":"2","marketSession":"regular"}]"#);
		fake.deliver_parsed(id, "1000", r#"[{"priceFeedId":1,"price":"1","feedUpdateTimestamp":null}]"#);
		fake.deliver_parsed(id, "999", r#"[{"priceFeedId":3,"price":"3"}]"#);

		let response = module
			.handle_request(&latest_price_route(), &Params::new(), &request(Some(r#"{"priceFeedIds":[2,1]}"#)))
			.await;
		assert_eq!(response.status, 200);
		assert_eq!(response.header("content-type"), Some("text/plain;charset=UTF-8"));
		assert_eq!(
			response.body,
			concat!(
				r#"{"parsed":{"timestampUs":"1000","priceFeeds":["#,
				r#"{"priceFeedId":2,"feedUpdateTimestamp":250,"bestAskPrice":null,"bestBidPrice":null,"confidence":null,"emaConfidence":null,"emaPrice":null,"exponent":null,"fundingRate":null,"fundingRateInterval":null,"fundingTimestamp":null,"marketSession":"regular","price":"2","publisherCount":null},"#,
				r#"{"priceFeedId":1,"feedUpdateTimestamp":1000,"bestAskPrice":null,"bestBidPrice":null,"confidence":null,"emaConfidence":null,"emaPrice":null,"exponent":null,"fundingRate":null,"fundingRateInterval":null,"fundingTimestamp":null,"marketSession":null,"price":"1","publisherCount":null}"#,
				r#"]}}"#
			)
		);
		assert!(module.price_cache().get_cached(&"fixed_rate@200ms:3".to_string()).is_none());
	}

	#[tokio::test(start_paused = true)]
	async fn caches_symbol_lookups_until_the_feed_idles_out() {
		let fake = FakeLazerClient::auto_delivering();
		let lookups: Recorded = Default::default();
		{
			let lookups = lookups.clone();
			fake.set_get_symbols(Arc::new(move |query: String| {
				lookups.lock().push(query.clone());
				Box::pin(async move { Ok(j(r#"[{"symbol":"Crypto.ETH/USD","pyth_lazer_id":2}]"#)) })
			}));
		}
		let module = create_module(
			&fake,
			make_config(r#"{"priceFeedsCleanupTtl":"1 minute","priceFeedsCleanupInterval":"30 seconds"}"#),
		)
		.await;
		module.start().await;

		for _ in 0..2 {
			let response = module.handle_request(&route_200ms(), &params("Crypto.ETH/USD"), &request(None)).await;
			assert_eq!(json_body(&response).as_array().unwrap()[0].get("priceFeedId").and_then(Value::as_f64), Some(2.0));
		}
		assert_eq!(lookups.lock().len(), 1);

		adjust(Duration::from_secs(91)).await;
		module.handle_request(&route_200ms(), &params("Crypto.ETH/USD"), &request(None)).await;
		assert_eq!(lookups.lock().len(), 2);
	}
}
