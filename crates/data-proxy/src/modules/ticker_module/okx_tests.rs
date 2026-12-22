//! Port of `okx.test.ts`.

use super::okx::okx_module_service;
use super::test_support::{assert_json_eq, fake_deps, handle, j, json_eq, params, route, ticker_base};
use crate::config::config_parser::Route;
use crate::config::okx_module_config::OkxModuleConfig;
use crate::js::duration::Duration;
use crate::js::json::{stringify, Value};
use crate::modules::module::ModuleHandlers;
use crate::modules::shared::fake_websocket::{wait_for, FakeWebSocket};
use crate::modules::shared::ws_transport::WsSocket;
use crate::services::socket_health::SocketHealthRegistry;

const BTC_TICKER: &str =
	r#"{"instType":"SPOT","instId":"BTC-USDT","last":"9999.99","askPx":"9999.99","bidPx":"8888.88","ts":"1597026383085"}"#;

const ETH_TICKER: &str =
	r#"{"instType":"SPOT","instId":"ETH-USDT","last":"3500.10","askPx":"3500.20","bidPx":"3500.00","ts":"1597026383086"}"#;

fn ticker_message(frame: &str) -> String {
	let frame = j(frame);
	let inst_id = frame.get("instId").cloned().unwrap_or(Value::Null);
	stringify(&Value::object(crate::js_object! {
		"arg" => Value::object(crate::js_object! { "channel" => "tickers", "instId" => inst_id }),
		"data" => Value::array(vec![frame]),
	}))
}

/// `{ ...frame, instId, __sedaHasPrice: true }`.
fn with_price(frame: &str, inst_id: &str) -> String {
	let mut object = crate::modules::shared::json::spread_object(&j(frame));
	object.insert("instId", Value::from(inst_id));
	object.insert("__sedaHasPrice", Value::Bool(true));
	stringify(&Value::object(object))
}

fn base_config() -> OkxModuleConfig {
	OkxModuleConfig {
		base: ticker_base("okx", "wss://ws.okx.test/ws/v5/public"),
		keepalive_interval: Duration::minutes(10.0),
	}
}

fn build_route() -> Route {
	route("okx", "okx", "/price/:symbols", "{:symbols}")
}

fn control_op(raw: &str) -> Option<String> {
	crate::js::json::parse(raw).ok()?.get("op")?.as_str().map(str::to_string)
}

#[track_caller]
fn assert_args(raw: &str, inst_ids: &[&str]) {
	let expected = Value::array(
		inst_ids
			.iter()
			.map(|inst_id| Value::object(crate::js_object! { "channel" => "tickers", "instId" => *inst_id }))
			.collect(),
	);
	let actual = j(raw).get("args").cloned().unwrap_or(Value::Null);
	assert!(json_eq(&actual, &expected), "args mismatch: {}", stringify(&actual));
}

fn subscribe_frames(ws: &FakeWebSocket) -> Vec<String> {
	ws.sent().into_iter().filter(|raw| control_op(raw).as_deref() == Some("subscribe")).collect()
}

// describe("OkxModuleService.handleRequest")

#[tokio::test(start_paused = true)]
async fn subscribes_new_symbols_returns_seeded_prices_and_flags_unseeded_ones() {
	let (deps, transport) = fake_deps();
	let svc = okx_module_service(&base_config(), &SocketHealthRegistry::new(), deps);

	let result = tokio::spawn({
		let svc = svc.clone();
		async move {
			svc.start().await;
			handle(&*svc, &build_route(), &params(&[("symbols", "ETH-USDT,BTC-USDT,DOGE-USDT")])).await
		}
	});

	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	wait_for(|| !ws.sent().is_empty(), "subscribe frame").await;
	assert_args(&ws.sent()[0], &["ETH-USDT", "BTC-USDT", "DOGE-USDT"]);

	ws.trigger_message(&ticker_message(ETH_TICKER));
	ws.trigger_message(&ticker_message(BTC_TICKER));

	let response = result.await.unwrap();
	assert_eq!(response.status, 200);
	assert_json_eq(
		&response.body,
		&format!(
			r#"[{}, {}, {{"instId":"DOGE-USDT","__sedaHasPrice":false}}]"#,
			with_price(ETH_TICKER, "ETH-USDT"),
			with_price(BTC_TICKER, "BTC-USDT"),
		),
	);
}

#[tokio::test(start_paused = true)]
async fn does_not_re_subscribe_an_symbol_already_requested() {
	let (deps, transport) = fake_deps();
	let svc = okx_module_service(&base_config(), &SocketHealthRegistry::new(), deps);

	let result = tokio::spawn({
		let svc = svc.clone();
		async move {
			svc.start().await;
			let route = build_route();
			let params = params(&[("symbols", "BTC-USDT")]);
			let r1 = handle(&*svc, &route, &params).await;
			let r2 = handle(&*svc, &route, &params).await;
			(r1, r2)
		}
	});

	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	wait_for(|| !ws.sent().is_empty(), "subscribe frame").await;
	ws.trigger_message(&ticker_message(BTC_TICKER));

	let (r1, r2) = result.await.unwrap();
	assert_eq!(r1.status, 200);
	assert_eq!(r2.status, 200);
	assert_eq!(subscribe_frames(&ws).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn stops_vouching_for_cached_prices_once_the_socket_has_errored() {
	let (deps, transport) = fake_deps();
	let svc = okx_module_service(&base_config(), &SocketHealthRegistry::new(), deps);

	let result = tokio::spawn({
		let svc = svc.clone();
		let transport = transport.clone();
		async move {
			svc.start().await;
			let route = build_route();
			let params = params(&[("symbols", "BTC-USDT")]);
			let fresh = handle(&*svc, &route, &params).await;
			transport.instance(0).close();
			let after_error = handle(&*svc, &route, &params).await;
			(fresh, after_error)
		}
	});

	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	wait_for(|| !ws.sent().is_empty(), "subscribe frame").await;
	ws.trigger_message(&ticker_message(BTC_TICKER));

	let (fresh, after_error) = result.await.unwrap();
	assert!(matches!(fresh.body.as_array().and_then(|items| items.first()).and_then(|item| item.get("__sedaHasPrice")), Some(Value::Bool(true))));
	assert_json_eq(&after_error.body, r#"[{"instId":"BTC-USDT","__sedaHasPrice":false}]"#);
}

#[tokio::test(start_paused = true)]
async fn rejects_when_more_symbols_than_max_symbols_per_request_are_requested() {
	let mut config = base_config();
	config.base.max_symbols_per_request = 2.0;
	let (deps, _transport) = fake_deps();
	let svc = okx_module_service(&config, &SocketHealthRegistry::new(), deps);

	let response = handle(&*svc, &build_route(), &params(&[("symbols", "BTC-USDT,ETH-USDT,SOL-USDT")])).await;
	assert_eq!(response.status, 400);
	assert_eq!(response.body.get("moduleName").and_then(Value::as_str), Some("okx"));
	let error = response.body.get("data_proxy_error").and_then(Value::as_str).unwrap_or_default().to_string();
	assert!(error.contains("okx"), "{error}");
	assert!(error.contains("max is 2"), "{error}");
	assert!(error.contains("got 3"), "{error}");
}

// describe("OkxModuleService lifecycle")

#[tokio::test(start_paused = true)]
async fn seeds_subscription_symbols_on_start() {
	let mut config = base_config();
	config.base.subscription_symbols = vec!["BTC-USDT".into(), "ETH-USDT".into()];
	let (deps, transport) = fake_deps();
	let svc = okx_module_service(&config, &SocketHealthRegistry::new(), deps);

	svc.start().await;

	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	wait_for(|| !ws.sent().is_empty(), "subscribe frame").await;

	let sent = ws.sent();
	assert_eq!(control_op(&sent[0]).as_deref(), Some("subscribe"));
	assert_args(&sent[0], &["BTC-USDT", "ETH-USDT"]);
}

#[tokio::test(start_paused = true)]
async fn unsubscribes_an_symbol_once_it_has_been_idle_past_symbols_cleanup_ttl() {
	let mut config = base_config();
	config.base.subscription_symbols = vec!["BTC-USDT".into()];
	config.base.symbols_cleanup_ttl = Duration::millis(150.0);
	config.base.symbols_cleanup_interval = Duration::millis(20.0);
	let (deps, transport) = fake_deps();
	let svc = okx_module_service(&config, &SocketHealthRegistry::new(), deps);

	svc.start().await;

	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	wait_for(|| !ws.sent().is_empty(), "subscribe frame").await;

	let is_unsubscribe = |raw: &String| control_op(raw).as_deref() == Some("unsubscribe");
	wait_for(|| ws.sent().iter().any(is_unsubscribe), "unsubscribe frame").await;
	let unsubscribe = ws.sent().into_iter().find(is_unsubscribe).unwrap();
	assert_args(&unsubscribe, &["BTC-USDT"]);
}
