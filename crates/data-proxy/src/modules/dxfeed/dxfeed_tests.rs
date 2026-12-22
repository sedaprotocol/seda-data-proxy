use std::time::Duration as StdDuration;

use super::*;
use crate::config::config_parser::{Route, RouteKind};
use crate::config::dxfeed_module_config::DxFeedSubscription;
use crate::config::route_config::RouteBase;
use crate::js::duration::Duration;
use crate::js::json::parse;
use crate::modules::shared::fake_websocket::{FakeTransport, FakeWebSocket};
use crate::modules::ticker_module::test_support::{dummy_request, params};

const URL: &str = "wss://dxlink.test/dxlink-ws";
const CLIENT_SETUP: &str =
	r#"{"type":"SETUP","channel":0,"version":"0.1-DXF-JS/0.8.1","keepaliveTimeout":60,"acceptKeepaliveTimeout":60}"#;
/// A long server keepalive timeout keeps tests that advance minutes connected.
const SERVER_SETUP: &str =
	r#"{"type":"SETUP","channel":0,"version":"1.0-test","keepaliveTimeout":3600,"acceptKeepaliveTimeout":60}"#;
const AUTHORIZED: &str = r#"{"type":"AUTH_STATE","channel":0,"state":"AUTHORIZED"}"#;
const UNAUTHORIZED: &str = r#"{"type":"AUTH_STATE","channel":0,"state":"UNAUTHORIZED"}"#;
const CHANNEL_REQUEST_1: &str =
	r#"{"type":"CHANNEL_REQUEST","channel":1,"service":"FEED","parameters":{"contract":"AUTO"}}"#;
const CHANNEL_OPENED_1: &str =
	r#"{"type":"CHANNEL_OPENED","channel":1,"service":"FEED","parameters":{"contract":"AUTO"}}"#;
const FEED_SETUP_1: &str = r#"{"type":"FEED_SETUP","channel":1,"acceptDataFormat":"FULL"}"#;

fn config() -> DxFeedModuleConfig {
	DxFeedModuleConfig {
		name: "dx".into(),
		dxfeed_auth_token_env_key: None,
		web_socket_url: URL.into(),
		accept_aggregation_period: None,
		subscriptions: Vec::new(),
		max_feeds_per_request: 100.0,
		subscriptions_cleanup_ttl: Duration::hours(1.0),
		subscriptions_cleanup_interval: Duration::seconds(30.0),
		price_cache_ttl: Duration::hours(1.0),
		price_wait_timeout: Duration::seconds(3.0),
		keepalive_interval: Duration::seconds(30.0),
		dxfeed_auth_token: None,
	}
}

fn quote(symbol: &str) -> DxFeedSubscription {
	DxFeedSubscription {
		symbol: symbol.into(),
		event_type: "Quote".into(),
	}
}

fn route(event_type: &str) -> Route {
	let value = parse(&format!(
		r#"{{"type":"dxfeed","moduleName":"dx","path":"/dx/:symbols","fetchFromModule":"{{:symbols}}","eventType":"{event_type}","method":["GET"]}}"#
	))
	.unwrap();
	Route {
		base: RouteBase::from_value(&value),
		kind: RouteKind::DxFeed {
			fetch_from_module: "{:symbols}".into(),
			event_type: event_type.into(),
		},
	}
}

struct Setup {
	module: Arc<DxFeedModule>,
	transport: Arc<FakeTransport>,
	health: SocketHealthRegistry,
}

async fn start(config: DxFeedModuleConfig) -> Setup {
	let transport = FakeTransport::new();
	let health = SocketHealthRegistry::new();
	let module = dxfeed_module_service(
		&config,
		&health,
		DxFeedDeps {
			transport: transport.clone(),
		},
	);
	module.start().await;
	settle().await;
	Setup {
		module,
		transport,
		health,
	}
}

/// Lets spawned tasks run without moving the paused clock.
async fn settle() {
	for _ in 0..30 {
		tokio::task::yield_now().await;
	}
}

async fn advance(ms: u64) {
	tokio::time::advance(StdDuration::from_millis(ms)).await;
	settle().await;
}

async fn server(socket: &FakeWebSocket, frame: &str) {
	socket.trigger_message(frame);
	settle().await;
}

impl Setup {
	fn socket(&self, index: usize) -> Arc<FakeWebSocket> {
		self.transport.instance(index)
	}

	/// SETUP, AUTH_STATE and CHANNEL_OPENED on socket `index`, then clears what was sent.
	async fn open_feed(&self, index: usize, channel_opened: &str) {
		let socket = self.socket(index);
		socket.trigger_open();
		settle().await;
		server(&socket, SERVER_SETUP).await;
		server(&socket, AUTHORIZED).await;
		server(&socket, channel_opened).await;
		socket.clear_sent();
	}

	async fn request(&self, symbols: &str) -> ModuleResponse {
		self.request_route(&route("Quote"), symbols).await
	}

	async fn request_route(&self, route: &Route, symbols: &str) -> ModuleResponse {
		self.module.handle_request(route, &params(&[("symbols", symbols)]), &dummy_request()).await
	}

	fn spawn_request(&self, symbols: &str) -> tokio::task::JoinHandle<ModuleResponse> {
		let module = self.module.clone();
		let symbols = symbols.to_string();
		tokio::spawn(async move {
			module.handle_request(&route("Quote"), &params(&[("symbols", &symbols)]), &dummy_request()).await
		})
	}
}

fn frames_of_type(socket: &FakeWebSocket, message_type: &str) -> Vec<String> {
	socket
		.sent()
		.into_iter()
		.filter(|frame| parse(frame).unwrap().get("type").and_then(Value::as_str) == Some(message_type))
		.collect()
}

#[track_caller]
fn assert_text(response: &ModuleResponse, status: u16, body: &str) {
	assert_eq!(response.status, status);
	assert_eq!(response.header("content-type"), Some("text/plain;charset=UTF-8"));
	assert_eq!(response.body, body);
}

#[tokio::test(start_paused = true)]
async fn scripted_conversation_subscribes_configured_symbols_and_serves_full_events() {
	let setup = start(DxFeedModuleConfig {
		subscriptions: vec![quote("AAPL")],
		accept_aggregation_period: Some(0.0),
		..config()
	})
	.await;
	let wall_now = crate::services::socket_health::now_millis();
	assert_eq!(setup.health.stale_sockets(wall_now + 60_000.0, 30_000.0).len(), 1);

	assert_eq!(setup.transport.len(), 1);
	let socket = setup.socket(0);
	assert_eq!(socket.url, URL);
	advance(100).await;
	assert!(socket.sent().is_empty());

	socket.trigger_open();
	settle().await;
	assert_eq!(socket.sent(), vec![CLIENT_SETUP.to_string()]);

	server(&socket, SERVER_SETUP).await;
	server(&socket, AUTHORIZED).await;
	assert_eq!(socket.sent()[1..], [CHANNEL_REQUEST_1.to_string()]);
	assert!(setup.health.stale_sockets(wall_now + 60_000.0, 30_000.0).is_empty());
	socket.clear_sent();

	server(&socket, CHANNEL_OPENED_1).await;
	assert_eq!(
		socket.sent(),
		vec![
			r#"{"type":"FEED_SETUP","channel":1,"acceptAggregationPeriod":0,"acceptDataFormat":"FULL"}"#.to_string(),
			r#"{"type":"FEED_SUBSCRIPTION","channel":1,"reset":true,"add":[{"type":"Quote","symbol":"AAPL"}]}"#
				.to_string(),
		]
	);

	server(&socket, r#"{"type":"FEED_CONFIG","channel":1,"aggregationPeriod":0,"dataFormat":"FULL"}"#).await;
	server(
		&socket,
		r#"{"type":"FEED_DATA","channel":1,"data":[{"eventType":"Quote","eventSymbol":"AAPL","bidPrice":189.5,"askPrice":189.6,"bidSize":100}]}"#,
	)
	.await;

	let response = setup.request("AAPL").await;
	assert_text(
		&response,
		200,
		r#"[{"eventType":"Quote","eventSymbol":"AAPL","bidPrice":189.5,"askPrice":189.6,"bidSize":100,"symbol":"AAPL","type":"Quote","__sedaHasPrice":true}]"#,
	);

	let snapshot = setup.module.debug_snapshot().await;
	assert_eq!(snapshot.connection_state, ConnectionState::Connected);
	assert_eq!(snapshot.auth_state, AuthState::Authorized);
	assert_eq!(snapshot.feed_channel_state, Some(ChannelState::Opened));
	assert_eq!(snapshot.subscriptions, vec!["Quote-AAPL".to_string()]);
	assert!(!snapshot.revive_pending);
}

#[tokio::test(start_paused = true)]
async fn a_request_subscribes_new_symbols_in_one_batch_and_waits_for_their_events() {
	let setup = start(config()).await;
	setup.open_feed(0, CHANNEL_OPENED_1).await;
	let socket = setup.socket(0);

	let pending = setup.spawn_request(" MSFT , TSLA,,");
	settle().await;
	assert!(socket.sent().is_empty());
	advance(100).await;
	assert_eq!(
		socket.sent(),
		vec![r#"{"type":"FEED_SUBSCRIPTION","channel":1,"add":[{"type":"Quote","symbol":"MSFT"},{"type":"Quote","symbol":"TSLA"}]}"#.to_string()]
	);

	server(
		&socket,
		r#"{"type":"FEED_DATA","channel":1,"data":[{"eventType":"Quote","eventSymbol":"TSLA","bidPrice":2},{"eventType":"Quote","eventSymbol":"MSFT","bidPrice":1}]}"#,
	)
	.await;
	let response = pending.await.unwrap();
	assert_text(
		&response,
		200,
		r#"[{"eventType":"Quote","eventSymbol":"MSFT","bidPrice":1,"symbol":"MSFT","type":"Quote","__sedaHasPrice":true},{"eventType":"Quote","eventSymbol":"TSLA","bidPrice":2,"symbol":"TSLA","type":"Quote","__sedaHasPrice":true}]"#,
	);

	// Already requested symbols are not subscribed again.
	socket.clear_sent();
	setup.request("MSFT").await;
	advance(200).await;
	assert!(frames_of_type(&socket, "FEED_SUBSCRIPTION").is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_route_event_type_selects_the_subscription_type() {
	let setup = start(config()).await;
	setup.open_feed(0, CHANNEL_OPENED_1).await;
	let socket = setup.socket(0);
	let module = setup.module.clone();
	let pending = tokio::spawn(async move {
		module.handle_request(&route("Trade"), &params(&[("symbols", "AAPL")]), &dummy_request()).await
	});
	settle().await;
	advance(100).await;
	assert_eq!(
		socket.sent(),
		vec![r#"{"type":"FEED_SUBSCRIPTION","channel":1,"add":[{"type":"Trade","symbol":"AAPL"}]}"#.to_string()]
	);
	server(&socket, r#"{"type":"FEED_DATA","channel":1,"data":[{"eventType":"Trade","eventSymbol":"AAPL","price":3}]}"#)
		.await;
	assert_text(
		&pending.await.unwrap(),
		200,
		r#"[{"eventType":"Trade","eventSymbol":"AAPL","price":3,"symbol":"AAPL","type":"Trade","__sedaHasPrice":true}]"#,
	);
}

#[tokio::test(start_paused = true)]
async fn returns_has_price_false_after_the_price_wait_timeout() {
	let setup = start(config()).await;
	setup.open_feed(0, CHANNEL_OPENED_1).await;
	let pending = setup.spawn_request("NOPE");
	advance(2_999).await;
	assert!(!pending.is_finished());
	advance(1).await;
	assert_text(&pending.await.unwrap(), 200, r#"[{"symbol":"NOPE","__sedaHasPrice":false,"type":"Quote"}]"#);
}

#[tokio::test(start_paused = true)]
async fn rejects_requests_with_too_many_symbols() {
	let setup = start(DxFeedModuleConfig {
		max_feeds_per_request: 2.0,
		..config()
	})
	.await;
	let response = setup.request("A,B,C").await;
	assert_eq!(response.status, 400);
	assert_eq!(response.header("content-type"), Some("application/json"));
	assert_eq!(
		response.body,
		r#"{"data_proxy_error":"Failed to handle dxFeed request: Too many symbols requested, max is 2 but got 3","_tag":"FailedToHandleDxFeedRequestError","status":400}"#
	);
	advance(200).await;
	assert!(setup.module.debug_snapshot().await.subscriptions.is_empty());
}

#[tokio::test(start_paused = true)]
async fn rejects_routes_of_other_modules() {
	let setup = start(config()).await;
	let mut other = route("Quote");
	other.kind = RouteKind::Binance {
		fetch_from_module: "{:symbols}".into(),
	};
	let response = setup.request_route(&other, "AAPL").await;
	assert_eq!(response.status, 500);
	assert_eq!(
		response.body,
		r#"{"data_proxy_error":"Failed to handle request: Route is not a dxFeed module","msg":"Route is not a dxFeed module","_tag":"FailedToHandleRequest","status":500}"#
	);
}

#[tokio::test(start_paused = true)]
async fn events_for_unsubscribed_keys_and_invalid_events_are_not_cached() {
	let setup = start(DxFeedModuleConfig {
		subscriptions: vec![quote("AAPL")],
		..config()
	})
	.await;
	setup.open_feed(0, CHANNEL_OPENED_1).await;
	server(
		&setup.socket(0),
		r#"{"type":"FEED_DATA","channel":1,"data":[{"eventType":"Quote","eventSymbol":"ZZZ"},{"eventType":"Candle","eventSymbol":"AAPL"},{"eventType":"Trade","eventSymbol":"AAPL"},{"eventSymbol":"AAPL"},{"eventType":"Quote","eventSymbol":"AAPL","bidPrice":1}]}"#,
	)
	.await;
	let cache = setup.module.cache();
	assert_eq!(cache.size(), 1);
	assert!(cache.get_cached(&"Quote-AAPL".to_string()).is_some());
}

#[tokio::test(start_paused = true)]
async fn reconnects_by_itself_while_authorized_and_resubscribes_with_reset() {
	let setup = start(DxFeedModuleConfig {
		subscriptions: vec![quote("AAPL")],
		..config()
	})
	.await;
	setup.open_feed(0, CHANNEL_OPENED_1).await;

	setup.socket(0).trigger_close(1006, "", false);
	settle().await;
	let snapshot = setup.module.debug_snapshot().await;
	assert_eq!(snapshot.connection_state, ConnectionState::Connecting);
	assert_eq!(snapshot.feed_channel_state, Some(ChannelState::Requested));
	assert!(!snapshot.revive_pending);

	advance(999).await;
	assert_eq!(setup.transport.len(), 1);
	advance(1).await;
	assert_eq!(setup.transport.len(), 2);

	let socket = setup.socket(1);
	socket.trigger_open();
	settle().await;
	server(&socket, SERVER_SETUP).await;
	server(&socket, AUTHORIZED).await;
	assert_eq!(socket.sent(), vec![CLIENT_SETUP.to_string(), CHANNEL_REQUEST_1.to_string()]);
	socket.clear_sent();
	server(&socket, CHANNEL_OPENED_1).await;
	assert_eq!(
		socket.sent(),
		vec![
			FEED_SETUP_1.to_string(),
			r#"{"type":"FEED_SUBSCRIPTION","channel":1,"reset":true,"add":[{"type":"Quote","symbol":"AAPL"}]}"#
				.to_string(),
		]
	);
}

#[tokio::test(start_paused = true)]
async fn revives_a_disconnected_client_with_exponential_backoff_reset_by_an_opened_channel() {
	let setup = start(config()).await;

	// Closed before any AUTH_STATE: the client gives up (NOT_CONNECTED).
	setup.socket(0).trigger_close(1006, "", false);
	settle().await;
	let snapshot = setup.module.debug_snapshot().await;
	assert_eq!(snapshot.connection_state, ConnectionState::NotConnected);
	assert!(snapshot.revive_pending);

	advance(999).await;
	assert_eq!(setup.transport.len(), 1);
	advance(1).await;
	assert_eq!(setup.transport.len(), 2);

	setup.socket(1).trigger_error();
	settle().await;
	advance(1_999).await;
	assert_eq!(setup.transport.len(), 2);
	advance(1).await;
	assert_eq!(setup.transport.len(), 3);

	setup.socket(2).trigger_close(1006, "", false);
	settle().await;
	advance(3_999).await;
	assert_eq!(setup.transport.len(), 3);
	advance(1).await;
	assert_eq!(setup.transport.len(), 4);

	// The channel was never closed, so the same channel is re-requested.
	setup.open_feed(3, CHANNEL_OPENED_1).await;
	assert_eq!(setup.module.debug_snapshot().await.feed_id, 1);

	// A later UNAUTHORIZED, then a close: disconnected again, backoff back to 1s.
	server(&setup.socket(3), UNAUTHORIZED).await;
	setup.socket(3).trigger_close(1000, "", true);
	settle().await;
	assert_eq!(setup.module.debug_snapshot().await.connection_state, ConnectionState::NotConnected);
	advance(1_000).await;
	assert_eq!(setup.transport.len(), 5);
}

#[tokio::test(start_paused = true)]
async fn a_rejected_token_disconnects_and_the_revive_sends_the_token_again() {
	let setup = start(DxFeedModuleConfig {
		dxfeed_auth_token: Some("secret".into()),
		dxfeed_auth_token_env_key: Some("DX_TOKEN".into()),
		..config()
	})
	.await;
	let auth = r#"{"type":"AUTH","channel":0,"token":"secret"}"#.to_string();
	let socket = setup.socket(0);
	socket.trigger_open();
	settle().await;
	assert_eq!(socket.sent(), vec![CLIENT_SETUP.to_string(), auth.clone()]);

	server(&socket, SERVER_SETUP).await;
	server(&socket, UNAUTHORIZED).await;
	assert_eq!(setup.module.debug_snapshot().await.connection_state, ConnectionState::Connecting);
	server(&socket, UNAUTHORIZED).await;
	socket.trigger_close(1000, "unauthorized", true);
	settle().await;
	assert_eq!(setup.module.debug_snapshot().await.connection_state, ConnectionState::NotConnected);

	advance(1_000).await;
	let socket = setup.socket(1);
	socket.trigger_open();
	settle().await;
	assert_eq!(socket.sent(), vec![CLIENT_SETUP.to_string(), auth]);
	server(&socket, SERVER_SETUP).await;
	server(&socket, UNAUTHORIZED).await;
	server(&socket, AUTHORIZED).await;
	assert_eq!(socket.sent().last().unwrap(), CHANNEL_REQUEST_1);
	assert_eq!(setup.module.debug_snapshot().await.connection_state, ConnectionState::Connected);
}

#[tokio::test(start_paused = true)]
async fn a_server_closed_feed_channel_is_reopened_with_all_subscriptions() {
	let setup = start(DxFeedModuleConfig {
		subscriptions: vec![quote("AAPL"), quote("MSFT")],
		..config()
	})
	.await;
	setup.open_feed(0, CHANNEL_OPENED_1).await;
	let socket = setup.socket(0);

	server(&socket, r#"{"type":"CHANNEL_CLOSED","channel":1}"#).await;
	assert!(setup.module.debug_snapshot().await.revive_pending);
	advance(999).await;
	assert!(socket.sent().is_empty());
	advance(1).await;
	assert_eq!(
		socket.sent(),
		vec![r#"{"type":"CHANNEL_REQUEST","channel":3,"service":"FEED","parameters":{"contract":"AUTO"}}"#.to_string()]
	);
	advance(100).await;
	assert_eq!(socket.sent().len(), 1);
	socket.clear_sent();

	server(&socket, r#"{"type":"CHANNEL_OPENED","channel":3,"service":"FEED","parameters":{"contract":"AUTO"}}"#)
		.await;
	assert_eq!(
		socket.sent(),
		vec![
			r#"{"type":"FEED_SETUP","channel":3,"acceptDataFormat":"FULL"}"#.to_string(),
			r#"{"type":"FEED_SUBSCRIPTION","channel":3,"reset":true,"add":[{"type":"Quote","symbol":"AAPL"},{"type":"Quote","symbol":"MSFT"}]}"#.to_string(),
		]
	);

	// Data on the old channel is dropped; the new one feeds the cache.
	server(&socket, r#"{"type":"FEED_DATA","channel":1,"data":[{"eventType":"Quote","eventSymbol":"AAPL","bidPrice":1}]}"#)
		.await;
	assert_eq!(setup.module.cache().size(), 0);
	server(&socket, r#"{"type":"FEED_DATA","channel":3,"data":[{"eventType":"Quote","eventSymbol":"AAPL","bidPrice":2}]}"#)
		.await;
	assert_text(
		&setup.request("AAPL").await,
		200,
		r#"[{"eventType":"Quote","eventSymbol":"AAPL","bidPrice":2,"symbol":"AAPL","type":"Quote","__sedaHasPrice":true}]"#,
	);
	let snapshot = setup.module.debug_snapshot().await;
	assert_eq!(snapshot.feed_id, 3);
	assert!(!snapshot.revive_pending);
}

#[tokio::test(start_paused = true)]
async fn idle_requested_subscriptions_are_removed_after_the_cleanup_ttl() {
	let setup = start(DxFeedModuleConfig {
		subscriptions_cleanup_ttl: Duration::seconds(60.0),
		subscriptions_cleanup_interval: Duration::seconds(30.0),
		..config()
	})
	.await;
	setup.open_feed(0, CHANNEL_OPENED_1).await;
	let socket = setup.socket(0);

	let pending = setup.spawn_request("MSFT");
	settle().await;
	advance(100).await;
	server(&socket, r#"{"type":"FEED_DATA","channel":1,"data":[{"eventType":"Quote","eventSymbol":"MSFT","bidPrice":1}]}"#)
		.await;
	pending.await.unwrap();
	assert_eq!(setup.module.debug_snapshot().await.subscriptions, vec!["Quote-MSFT".to_string()]);
	socket.clear_sent();

	advance(91_000).await;
	advance(100).await;
	assert_eq!(
		frames_of_type(&socket, "FEED_SUBSCRIPTION"),
		vec![r#"{"type":"FEED_SUBSCRIPTION","channel":1,"remove":[{"type":"Quote","symbol":"MSFT"}]}"#.to_string()]
	);
	assert!(setup.module.debug_snapshot().await.subscriptions.is_empty());
	assert!(setup.module.cache().get_cached(&"Quote-MSFT".to_string()).is_none());

	// Events for the dropped key are no longer cached.
	server(&socket, r#"{"type":"FEED_DATA","channel":1,"data":[{"eventType":"Quote","eventSymbol":"MSFT","bidPrice":1}]}"#)
		.await;
	assert_eq!(setup.module.cache().size(), 0);
}

#[tokio::test(start_paused = true)]
async fn configured_subscriptions_expire_once_requested() {
	let setup = start(DxFeedModuleConfig {
		subscriptions: vec![quote("AAPL")],
		subscriptions_cleanup_ttl: Duration::seconds(60.0),
		..config()
	})
	.await;
	setup.open_feed(0, CHANNEL_OPENED_1).await;
	server(&setup.socket(0), r#"{"type":"FEED_DATA","channel":1,"data":[{"eventType":"Quote","eventSymbol":"AAPL"}]}"#)
		.await;
	setup.request("AAPL").await;
	settle().await;
	advance(91_000).await;
	advance(100).await;
	assert!(setup.module.debug_snapshot().await.subscriptions.is_empty());
}

#[tokio::test(start_paused = true)]
async fn configured_subscriptions_never_requested_are_kept() {
	let setup = start(DxFeedModuleConfig {
		subscriptions: vec![quote("AAPL")],
		subscriptions_cleanup_ttl: Duration::seconds(60.0),
		..config()
	})
	.await;
	setup.open_feed(0, CHANNEL_OPENED_1).await;
	advance(91_000).await;
	assert_eq!(setup.module.debug_snapshot().await.subscriptions, vec!["Quote-AAPL".to_string()]);
}

/// Prints every frame of the real transport.
struct PrintingTransport(Arc<dyn WsTransport>);

struct PrintingSocket(Arc<dyn crate::modules::shared::ws_transport::WsSocket>);

struct PrintingEvents(Arc<dyn crate::modules::shared::ws_transport::WsEvents>);

impl WsTransport for PrintingTransport {
	fn connect(&self, url: &str) -> Arc<dyn crate::modules::shared::ws_transport::WsSocket> {
		println!("connect {url}");
		Arc::new(PrintingSocket(self.0.connect(url)))
	}
}

impl crate::modules::shared::ws_transport::WsSocket for PrintingSocket {
	fn ready_state(&self) -> u8 {
		self.0.ready_state()
	}

	fn send(&self, frame: &str) -> Result<(), String> {
		println!("> {frame}");
		self.0.send(frame)
	}

	fn close(&self) {
		println!("close");
		self.0.close()
	}

	fn listen(&self, events: Arc<dyn crate::modules::shared::ws_transport::WsEvents>) {
		self.0.listen(Arc::new(PrintingEvents(events)))
	}
}

impl crate::modules::shared::ws_transport::WsEvents for PrintingEvents {
	fn on_open(&self) {
		println!("open");
		self.0.on_open()
	}

	fn on_message(&self, raw: &str) {
		println!("< {}", raw.chars().take(300).collect::<String>());
		self.0.on_message(raw)
	}

	fn on_error(&self) {
		println!("error");
		self.0.on_error()
	}

	fn on_close(&self, code: u16, reason: &str, was_clean: bool) {
		println!("closed {code} {reason} {was_clean}");
		self.0.on_close(code, reason, was_clean)
	}
}

/// `cargo test -p seda-data-proxy dxfeed_demo -- --ignored --nocapture`
#[tokio::test]
#[ignore = "talks to wss://demo.dxfeed.com"]
async fn dxfeed_demo_smoke_test() {
	let module = dxfeed_module_service(
		&DxFeedModuleConfig {
			web_socket_url: "wss://demo.dxfeed.com/dxlink-ws".into(),
			subscriptions: vec![quote("AAPL")],
			price_wait_timeout: Duration::seconds(10.0),
			..config()
		},
		&SocketHealthRegistry::new(),
		DxFeedDeps {
			transport: Arc::new(PrintingTransport(TungsteniteTransport::shared())),
		},
	);
	module.start().await;
	for _ in 0..10 {
		let response = module.handle_request(&route("Quote"), &params(&[("symbols", "AAPL")]), &dummy_request()).await;
		println!("{} {}", response.status, response.body);
		if response.body.contains(r#""__sedaHasPrice":true"#) {
			let body = parse(&response.body).unwrap();
			let event = &body.as_array().unwrap()[0];
			assert_eq!(event.get("eventSymbol").and_then(Value::as_str), Some("AAPL"));
			assert_eq!(event.get("type").and_then(Value::as_str), Some("Quote"));
			return;
		}
	}
	panic!("no AAPL quote from the dxFeed demo endpoint");
}
