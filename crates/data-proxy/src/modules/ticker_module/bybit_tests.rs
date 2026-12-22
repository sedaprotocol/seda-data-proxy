//! Port of `bybit.test.ts`.

use std::sync::Arc;

use super::bybit::{bybit_module_service, BybitPriceFrame};
use super::test_support::{assert_json_eq, fake_deps, handle, j, params, route, ticker_base, Response};
use super::ticker_module::TickerModuleService;
use crate::config::bybit_module_config::BybitModuleConfig;
use crate::config::config_parser::Route;
use crate::config::ticker_module_config::TickerModuleBase;
use crate::js::duration::Duration;
use crate::js::json::Value;
use crate::modules::module::ModuleHandlers;
use crate::modules::shared::fake_websocket::{wait_for, FakeTransport, FakeWebSocket};
use crate::modules::shared::ws_transport::WsSocket;
use crate::services::socket_health::SocketHealthRegistry;

const BTC_TICKER: &str = r#"{"symbol":"BTCUSDT","lastPrice":"76173.9","highPrice24h":"78232.5","lowPrice24h":"76000","prevPrice24h":"77328.9","volume24h":"83.489642","turnover24h":"6455446.89570903","price24hPcnt":"-0.0149","usdIndexPrice":"75828.089011"}"#;
const ETH_TICKER: &str =
	r#"{"symbol":"ETHUSDT","lastPrice":"3500.10","highPrice24h":"3600.00","lowPrice24h":"3400.00"}"#;

fn ticker_message(frame: &str, kind: &str) -> String {
	let symbol = j(frame).get("symbol").and_then(Value::as_str).unwrap().to_string();
	format!(r#"{{"topic":"tickers.{symbol}","ts":1789503838121,"type":"{kind}","cs":2190093576,"data":{frame}}}"#)
}

fn base_config() -> BybitModuleConfig {
	BybitModuleConfig {
		base: ticker_base("bybit", "wss://stream.bybit.test/v5/public/spot"),
		keepalive_interval: Duration::minutes(10.0),
	}
}

fn build_route() -> Route {
	route("bybit", "bybit", "/price/:symbols", "{:symbols}")
}

fn op(raw: &str) -> Option<String> {
	crate::js::json::parse(raw).ok()?.get("op")?.as_str().map(str::to_string)
}

fn subscribe_frames(ws: &FakeWebSocket) -> Vec<String> {
	ws.sent().into_iter().filter(|raw| op(raw).as_deref() == Some("subscribe")).collect()
}

fn parse_frames(frames: &[String]) -> Value {
	Value::array(frames.iter().map(|frame| j(frame)).collect())
}

type Service = Arc<TickerModuleService<String, BybitPriceFrame>>;

fn service(config: &BybitModuleConfig) -> (Service, Arc<FakeTransport>) {
	let (deps, transport) = fake_deps();
	(bybit_module_service(config, &SocketHealthRegistry::new(), deps), transport)
}

/// Runs `svc.start()` and then `count` sequential `handleRequest`s in the background.
fn spawn_requests(svc: &Service, symbols: &'static str, count: usize) -> tokio::task::JoinHandle<Vec<Response>> {
	let svc = svc.clone();
	tokio::spawn(async move {
		svc.start().await;
		let route = build_route();
		let params = params(&[("symbols", symbols)]);
		let mut responses = Vec::with_capacity(count);
		for _ in 0..count {
			responses.push(handle(&*svc, &route, &params).await);
		}
		responses
	})
}

// BybitModuleService.handleRequest

#[tokio::test(start_paused = true)]
async fn subscribes_new_symbols_returns_seeded_prices_and_flags_unseeded_ones() {
	let (svc, transport) = service(&base_config());
	let result = spawn_requests(&svc, "ETHUSDT,BTCUSDT,DOGEUSDT", 1);

	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	wait_for(|| subscribe_frames(&ws).len() >= 3, "subscribe frames").await;
	assert_json_eq(
		&parse_frames(&subscribe_frames(&ws)),
		r#"[{"op":"subscribe","args":["tickers.ETHUSDT"]},{"op":"subscribe","args":["tickers.BTCUSDT"]},{"op":"subscribe","args":["tickers.DOGEUSDT"]}]"#,
	);

	ws.trigger_message(&ticker_message(ETH_TICKER, "snapshot"));
	ws.trigger_message(&ticker_message(BTC_TICKER, "snapshot"));

	let response = result.await.unwrap().remove(0);
	assert_eq!(response.status, 200);
	assert_json_eq(
		&response.body,
		&format!(
			r#"[{},{},{{"symbol":"DOGEUSDT","__sedaHasPrice":false}}]"#,
			ETH_TICKER.replacen('{', r#"{"__sedaHasPrice":true,"#, 1),
			BTC_TICKER.replacen('{', r#"{"__sedaHasPrice":true,"#, 1),
		),
	);
}

#[tokio::test(start_paused = true)]
async fn keeps_unchanged_ticker_fields_when_a_later_frame_only_carries_changes() {
	let (svc, transport) = service(&base_config());
	let result = spawn_requests(&svc, "BTCUSDT", 2);

	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	wait_for(|| !ws.sent().is_empty(), "subscribe frame").await;
	ws.trigger_message(&ticker_message(BTC_TICKER, "snapshot"));
	ws.trigger_message(&ticker_message(r#"{"symbol":"BTCUSDT","lastPrice":"77000"}"#, "delta"));

	let responses = result.await.unwrap();
	assert_eq!(responses[0].status, 200);
	let body = &responses[1].body.as_array().unwrap()[0];
	assert_eq!(body.get("lastPrice").and_then(Value::as_str), Some("77000"));
	assert_eq!(body.get("highPrice24h").and_then(Value::as_str), Some("78232.5"));
	assert!(matches!(body.get("__sedaHasPrice"), Some(Value::Bool(true))));
}

#[tokio::test(start_paused = true)]
async fn does_not_re_subscribe_an_symbol_already_requested() {
	let (svc, transport) = service(&base_config());
	let result = spawn_requests(&svc, "BTCUSDT", 2);

	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	wait_for(|| !ws.sent().is_empty(), "subscribe frame").await;
	ws.trigger_message(&ticker_message(BTC_TICKER, "snapshot"));

	let responses = result.await.unwrap();
	assert_eq!(responses[0].status, 200);
	assert_eq!(responses[1].status, 200);
	assert_eq!(subscribe_frames(&ws).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn stops_vouching_for_cached_prices_once_the_socket_has_errored() {
	let (svc, transport) = service(&base_config());
	let result = {
		let svc = svc.clone();
		let transport = transport.clone();
		tokio::spawn(async move {
			svc.start().await;
			let route = build_route();
			let params = params(&[("symbols", "BTCUSDT")]);
			let fresh = handle(&*svc, &route, &params).await;
			transport.instance(0).close();
			let after_error = handle(&*svc, &route, &params).await;
			(fresh, after_error)
		})
	};

	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	wait_for(|| !ws.sent().is_empty(), "subscribe frame").await;
	ws.trigger_message(&ticker_message(BTC_TICKER, "snapshot"));

	let (fresh, after_error) = result.await.unwrap();
	let fresh_body = &fresh.body.as_array().unwrap()[0];
	assert!(matches!(fresh_body.get("__sedaHasPrice"), Some(Value::Bool(true))));
	assert_json_eq(&after_error.body, r#"[{"symbol":"BTCUSDT","__sedaHasPrice":false}]"#);
}

#[tokio::test(start_paused = true)]
async fn rejects_when_more_symbols_than_max_symbols_per_request_are_requested() {
	let config = BybitModuleConfig {
		base: TickerModuleBase {
			max_symbols_per_request: 2.0,
			..base_config().base
		},
		..base_config()
	};
	let (svc, _transport) = service(&config);

	let response = handle(&*svc, &build_route(), &params(&[("symbols", "BTCUSDT,ETHUSDT,SOLUSDT")])).await;
	assert_eq!(response.status, 400);
	assert_eq!(response.body.get("moduleName").and_then(Value::as_str), Some("bybit"));
	let error = response.body.get("data_proxy_error").and_then(Value::as_str).unwrap();
	assert!(error.contains("bybit"), "{error}");
	assert!(error.contains("max is 2"), "{error}");
	assert!(error.contains("got 3"), "{error}");
}

// BybitModuleService lifecycle

#[tokio::test(start_paused = true)]
async fn seeds_subscription_symbols_on_start() {
	let config = BybitModuleConfig {
		base: TickerModuleBase {
			subscription_symbols: vec!["BTCUSDT".into(), "ETHUSDT".into()],
			..base_config().base
		},
		..base_config()
	};
	let (svc, transport) = service(&config);
	svc.start().await;

	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	wait_for(|| subscribe_frames(&ws).len() >= 2, "subscribe frames").await;

	let subscribes: Vec<Value> = subscribe_frames(&ws).iter().map(|raw| j(raw)).collect();
	assert!(subscribes.iter().all(|frame| frame.get("args").and_then(Value::as_array).unwrap().len() == 1));
	let mut topics: Vec<String> = subscribes
		.iter()
		.map(|frame| frame.get("args").unwrap().as_array().unwrap()[0].as_str().unwrap().to_string())
		.collect();
	topics.sort();
	topics.dedup();
	assert_eq!(topics, vec!["tickers.BTCUSDT", "tickers.ETHUSDT"]);
}

#[tokio::test(start_paused = true)]
async fn unsubscribes_an_symbol_once_it_has_been_idle_past_symbols_cleanup_ttl() {
	let config = BybitModuleConfig {
		base: TickerModuleBase {
			subscription_symbols: vec!["BTCUSDT".into()],
			symbols_cleanup_ttl: Duration::millis(150.0),
			symbols_cleanup_interval: Duration::millis(20.0),
			..base_config().base
		},
		..base_config()
	};
	let (svc, transport) = service(&config);
	svc.start().await;

	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	wait_for(|| !ws.sent().is_empty(), "subscribe frame").await;

	wait_for(|| ws.sent().iter().any(|raw| op(raw).as_deref() == Some("unsubscribe")), "unsubscribe frame").await;
	let sent = ws.sent();
	let unsubscribe = sent.iter().find(|raw| op(raw).as_deref() == Some("unsubscribe")).unwrap();
	assert_json_eq(j(unsubscribe).get("args").unwrap(), r#"["tickers.BTCUSDT"]"#);
}
