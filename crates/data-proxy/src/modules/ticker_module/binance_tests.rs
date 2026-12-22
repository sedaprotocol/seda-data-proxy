//! Port of `binance.test.ts`.

use std::sync::Arc;

use super::binance::binance_module_service;
use super::binance_depth::DepthSnapshotFetcher;
use super::test_support::{assert_json_eq, fake_deps, handle, params, route, ticker_base};
use super::ticker_module::TickerModuleService;
use crate::config::binance_module_config::BinanceModuleConfig;
use crate::config::config_parser::Route;
use crate::js::duration::Duration;
use crate::js::json::{parse, stringify, Value};
use crate::modules::module::ModuleHandlers;
use crate::modules::shared::fake_websocket::{flush, wait_for, FakeTransport, FakeWebSocket};
use crate::modules::shared::now_millis;
use crate::modules::shared::ws_transport::WsSocket;
use crate::services::socket_health::SocketHealthRegistry;

const BTC_BOOK: &str = r#"{"u":400900217,"s":"BTCUSDT","b":"67123.44","B":"1.2","a":"67123.46","A":"0.8"}"#;
const ETH_BOOK: &str = r#"{"u":400900218,"s":"ETHUSDT","b":"3500.10","B":"5.0","a":"3500.20","A":"4.1"}"#;
const BTC_PRICE: &str =
	r#"{"symbol":"BTCUSDT","u":400900217,"s":"BTCUSDT","b":"67123.44","B":"1.2","a":"67123.46","A":"0.8","__sedaHasPrice":true}"#;
const ETH_PRICE: &str =
	r#"{"symbol":"ETHUSDT","u":400900218,"s":"ETHUSDT","b":"3500.10","B":"5.0","a":"3500.20","A":"4.1","__sedaHasPrice":true}"#;

fn base_config() -> BinanceModuleConfig {
	BinanceModuleConfig {
		base: ticker_base("binance", "wss://stream.binance.test/stream"),
		stream_type: "bookTicker".into(),
		trades_keep_seconds: 60.0,
		max_streams_per_connection: 1024.0,
		subscribe_batch_size: 100.0,
		connection_stagger: Duration::ZERO,
	}
}

fn build_route() -> Route {
	route("binance", "binance", "/price/:symbols", "{:symbols}")
}

fn unused_fetcher() -> DepthSnapshotFetcher {
	Arc::new(|symbol| Box::pin(async move { panic!("unexpected depth snapshot fetch for {symbol}") }))
}

type Service = Arc<TickerModuleService<String, Value>>;

fn service(config: &BinanceModuleConfig) -> (Service, Arc<FakeTransport>) {
	let (deps, transport) = fake_deps();
	let svc = binance_module_service(config, &SocketHealthRegistry::new(), deps, unused_fetcher());
	(svc, transport)
}

fn envelope(stream: &str, data: &str) -> String {
	format!(r#"{{"stream":{},"data":{data}}}"#, stringify(&Value::from(stream)))
}

fn control(raw: &str) -> (String, Vec<String>) {
	let frame = parse(raw).expect("control frame");
	let method = frame.get("method").and_then(Value::as_str).expect("method").to_string();
	let params = frame
		.get("params")
		.and_then(Value::as_array)
		.expect("params")
		.iter()
		.map(|param| param.as_str().expect("param").to_string())
		.collect();
	(method, params)
}

fn subscribe_frames(ws: &FakeWebSocket) -> Vec<String> {
	ws.sent().into_iter().filter(|raw| control(raw).0 == "SUBSCRIBE").collect()
}

fn strings(items: &[&str]) -> Vec<String> {
	items.iter().map(|item| item.to_string()).collect()
}

// describe("BinanceModuleService.handleRequest")

#[tokio::test(start_paused = true)]
async fn subscribes_new_symbols_returns_seeded_prices_and_flags_unseeded_ones() {
	let (svc, transport) = service(&base_config());
	svc.start().await;
	let request = tokio::spawn({
		let svc = svc.clone();
		async move { handle(svc.as_ref(), &build_route(), &params(&[("symbols", "ETHUSDT,BTCUSDT,DOGEUSDT")])).await }
	});

	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	// A subscribe frame proves all three symbols reached the desired set.
	wait_for(|| !ws.sent().is_empty(), "subscribe frame").await;
	assert_eq!(
		control(&ws.sent()[0]).1,
		strings(&["ethusdt@bookTicker", "btcusdt@bookTicker", "dogeusdt@bookTicker"])
	);

	ws.trigger_message(&envelope("ethusdt@bookTicker", ETH_BOOK));
	ws.trigger_message(&envelope("btcusdt@bookTicker", BTC_BOOK));

	let response = request.await.expect("request task");
	assert_eq!(response.status, 200);
	assert_json_eq(
		&response.body,
		&format!(r#"[{ETH_PRICE},{BTC_PRICE},{{"symbol":"DOGEUSDT","__sedaHasPrice":false}}]"#),
	);
}

#[tokio::test(start_paused = true)]
async fn does_not_re_subscribe_a_symbol_already_requested() {
	let (svc, transport) = service(&base_config());
	svc.start().await;
	let request = tokio::spawn({
		let svc = svc.clone();
		async move {
			let route = build_route();
			let params = params(&[("symbols", "BTCUSDT")]);
			let r1 = handle(svc.as_ref(), &route, &params).await;
			let r2 = handle(svc.as_ref(), &route, &params).await;
			(r1, r2)
		}
	});

	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	wait_for(|| !ws.sent().is_empty(), "subscribe frame").await;
	ws.trigger_message(&envelope("btcusdt@bookTicker", BTC_BOOK));

	let (r1, r2) = request.await.expect("request task");
	assert_eq!(r1.status, 200);
	assert_eq!(r2.status, 200);
	// Only the first request subscribes; the repeat is served from cache.
	assert_eq!(subscribe_frames(&ws).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn stops_vouching_for_cached_prices_once_the_socket_has_errored() {
	let (svc, transport) = service(&base_config());
	svc.start().await;
	let request = tokio::spawn({
		let svc = svc.clone();
		let transport = transport.clone();
		async move {
			let route = build_route();
			let params = params(&[("symbols", "BTCUSDT")]);
			let fresh = handle(svc.as_ref(), &route, &params).await;
			// Socket drops; the ws-client flags hasError until it reconnects.
			transport.instance(0).close();
			let after_error = handle(svc.as_ref(), &route, &params).await;
			(fresh, after_error)
		}
	});

	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	wait_for(|| !ws.sent().is_empty(), "subscribe frame").await;
	ws.trigger_message(&envelope("btcusdt@bookTicker", BTC_BOOK));

	let (fresh, after_error) = request.await.expect("request task");
	let fresh_has_price = fresh.body.as_array().expect("array")[0].get("__sedaHasPrice").and_then(Value::as_bool);
	assert_eq!(fresh_has_price, Some(true));
	// Same symbol is still cached, but the unhealthy socket means it is no
	// longer presented as a live price.
	assert_json_eq(&after_error.body, r#"[{"symbol":"BTCUSDT","__sedaHasPrice":false}]"#);
}

#[tokio::test(start_paused = true)]
async fn waits_up_to_price_wait_timeout_for_a_first_price() {
	let mut config = base_config();
	config.base.price_wait_timeout = Duration::seconds(5.0);
	let (svc, transport) = service(&config);
	svc.start().await;
	let pending = tokio::spawn({
		let svc = svc.clone();
		async move { handle(svc.as_ref(), &build_route(), &params(&[("symbols", "ETHUSDT")])).await }
	});

	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	tokio::time::advance(Duration::seconds(4.0).to_std()).await;
	ws.trigger_message(&envelope("ethusdt@bookTicker", ETH_BOOK));
	let response = pending.await.expect("request task");

	assert_json_eq(&response.body, &format!("[{ETH_PRICE}]"));
}

#[tokio::test(start_paused = true)]
async fn keeps_a_trade_window_and_drops_aged_trades_when_the_request_is_served() {
	let route = build_route();
	let mut config = base_config();
	config.stream_type = "trade".into();
	config.trades_keep_seconds = 60.0;
	config.base.subscription_symbols = strings(&["BTCUSDT"]);
	let trade_at = |id: f64, time: f64| {
		format!(
			r#"{{"e":"trade","E":{time},"s":"BTCUSDT","t":{id},"p":"67123.44","q":"0.01","T":{time},"m":false,"M":true}}"#
		)
	};

	let (svc, transport) = service(&config);
	svc.start().await;
	let ws = transport.wait_for_socket(0).await;

	let now = now_millis();
	let early = trade_at(1.0, now - 50_000.0);
	let mid = trade_at(2.0, now - 5_000.0);
	let fresh = trade_at(4.0, now - 1_000.0);

	ws.trigger_open();
	flush().await;
	ws.trigger_message(&envelope("btcusdt@trade", &early));
	ws.trigger_message(&envelope("btcusdt@trade", r#"{"e":"trade","s":"BTCUSDT","t":7,"p":"1","q":"1"}"#));
	ws.trigger_message(&envelope("btcusdt@trade", &mid));
	ws.trigger_message(&envelope("btcusdt@trade", &trade_at(3.0, now - 70_000.0)));
	ws.trigger_message(&envelope("btcusdt@trade", &fresh));

	let symbols = params(&[("symbols", "BTCUSDT")]);
	let within_window = handle(svc.as_ref(), &route, &symbols).await;
	tokio::time::advance(Duration::seconds(50.0).to_std()).await;
	let partly_aged = handle(svc.as_ref(), &route, &symbols).await;
	tokio::time::advance(Duration::seconds(20.0).to_std()).await;
	let aged_out = handle(svc.as_ref(), &route, &symbols).await;

	assert_json_eq(
		&within_window.body,
		&format!(r#"[{{"s":"BTCUSDT","trades":[{early},{mid},{fresh}],"symbol":"BTCUSDT","__sedaHasPrice":true}}]"#),
	);
	assert_json_eq(
		&partly_aged.body,
		&format!(r#"[{{"s":"BTCUSDT","trades":[{mid},{fresh}],"symbol":"BTCUSDT","__sedaHasPrice":true}}]"#),
	);
	assert_json_eq(
		&aged_out.body,
		r#"[{"s":"BTCUSDT","trades":[],"symbol":"BTCUSDT","__sedaHasPrice":true}]"#,
	);
}

#[tokio::test(start_paused = true)]
async fn rejects_when_more_symbols_than_max_symbols_per_request_are_requested() {
	let mut config = base_config();
	config.base.max_symbols_per_request = 2.0;
	let (svc, _transport) = service(&config);

	let response = handle(svc.as_ref(), &build_route(), &params(&[("symbols", "BTCUSDT,ETHUSDT,SOLUSDT")])).await;
	assert_eq!(response.status, 400);
	assert_eq!(response.body.get("moduleName").and_then(Value::as_str), Some("binance"));
	let error = response.body.get("data_proxy_error").and_then(Value::as_str).expect("data_proxy_error");
	assert!(error.contains("binance"), "{error}");
	assert!(error.contains("max is 2"), "{error}");
	assert!(error.contains("got 3"), "{error}");
}

// describe("BinanceModuleService lifecycle")

#[tokio::test(start_paused = true)]
async fn seeds_subscription_symbols_on_start() {
	let mut config = base_config();
	config.base.subscription_symbols = strings(&["BTCUSDT", "ETHUSDT"]);
	let (svc, transport) = service(&config);
	svc.start().await;

	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	wait_for(|| !ws.sent().is_empty(), "subscribe frame").await;

	let (method, params) = control(&ws.sent()[0]);
	assert_eq!(method, "SUBSCRIBE");
	assert_eq!(params, strings(&["btcusdt@bookTicker", "ethusdt@bookTicker"]));
}

#[tokio::test(start_paused = true)]
async fn unsubscribes_a_symbol_once_it_has_been_idle_past_symbols_cleanup_ttl() {
	let mut config = base_config();
	config.base.subscription_symbols = strings(&["BTCUSDT"]);
	// TTL is long enough that the socket opens first, short enough to keep the test fast.
	config.base.symbols_cleanup_ttl = Duration::millis(150.0);
	config.base.symbols_cleanup_interval = Duration::millis(20.0);
	let (svc, transport) = service(&config);
	svc.start().await;

	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	wait_for(|| !ws.sent().is_empty(), "subscribe frame").await;

	wait_for(|| ws.sent().iter().any(|raw| control(raw).0 == "UNSUBSCRIBE"), "unsubscribe frame").await;
	let unsubscribe = ws.sent().into_iter().find(|raw| control(raw).0 == "UNSUBSCRIBE").expect("unsubscribe");
	assert_eq!(control(&unsubscribe).1, strings(&["btcusdt@bookTicker"]));
}
