//! Port of `bybit-ws-client.test.ts`.

use std::sync::Arc;

use super::bybit::{
	build_subscribe_frame, build_unsubscribe_frame, create_bybit_ws, parse_inbound_frame, BybitPriceFrame, PING_FRAME,
};
use super::test_support::{assert_json_eq, fake_deps_spaced, j, json_eq, ticker_base};
use crate::config::bybit_module_config::BybitModuleConfig;
use crate::config::ticker_module_config::TickerModuleBase;
use crate::js::duration::Duration;
use crate::js::json::{stringify, Value};
use crate::modules::shared::fake_websocket::{flush, FakeTransport};
use crate::modules::shared::price_cache::{create_price_cache, PriceCache, PriceCacheOptions};
use crate::modules::shared::venue_ws::{ErrorCode, StartHandle, VenueParsedInbound, VenueWs};
use crate::services::socket_health::SocketHealthRegistry;

const BTC_TICKER: &str = r#"{"symbol":"BTCUSDT","lastPrice":"76173.9","highPrice24h":"78232.5","lowPrice24h":"76000","prevPrice24h":"77328.9","volume24h":"83.489642","turnover24h":"6455446.89570903","price24hPcnt":"-0.0149","usdIndexPrice":"75828.089011"}"#;
const ETH_TICKER: &str =
	r#"{"symbol":"ETHUSDT","lastPrice":"3500.10","highPrice24h":"3600.00","lowPrice24h":"3400.00"}"#;

fn ticker_message(frame: &str) -> String {
	let symbol = j(frame).get("symbol").and_then(Value::as_str).unwrap().to_string();
	format!(r#"{{"topic":"tickers.{symbol}","ts":1789503838121,"type":"snapshot","cs":2190093576,"data":{frame}}}"#)
}

fn parse_frames(frames: &[String]) -> Value {
	Value::array(frames.iter().map(|frame| j(frame)).collect())
}

fn strings(values: &[&str]) -> Vec<String> {
	values.iter().map(|value| value.to_string()).collect()
}

/// Asserts a `{ kind: "tickers", frames }` result with exactly these `(key, frame)` pairs.
#[track_caller]
fn assert_tickers(parsed: Option<VenueParsedInbound<String, BybitPriceFrame>>, expected: &[(&str, &str)]) {
	let Some(VenueParsedInbound::Tickers(frames)) = parsed else {
		panic!("expected a tickers frame, got {parsed:?}");
	};
	assert_eq!(frames.len(), expected.len());
	for (frame, (key, value)) in frames.iter().zip(expected) {
		assert_eq!(frame.key, *key);
		assert!(frame.action.is_none());
		assert_json_eq(&frame.frame.value, value);
	}
}

// buildSubscribeFrame / buildUnsubscribeFrame

#[test]
fn produces_the_documented_subscribe_message() {
	assert_json_eq(
		&parse_frames(&build_subscribe_frame(&strings(&["BTCUSDT"]))),
		r#"[{"op":"subscribe","args":["tickers.BTCUSDT"]}]"#,
	);
}

#[test]
fn sends_one_subscribe_frame_per_symbol() {
	assert_json_eq(
		&parse_frames(&build_subscribe_frame(&strings(&["BTCUSDT", "ETHUSDT"]))),
		r#"[{"op":"subscribe","args":["tickers.BTCUSDT"]},{"op":"subscribe","args":["tickers.ETHUSDT"]}]"#,
	);
}

#[test]
fn sends_one_unsubscribe_frame_per_symbol() {
	assert_json_eq(
		&parse_frames(&build_unsubscribe_frame(&strings(&["BTCUSDT", "ETHUSDT"]))),
		r#"[{"op":"unsubscribe","args":["tickers.BTCUSDT"]},{"op":"unsubscribe","args":["tickers.ETHUSDT"]}]"#,
	);
}

// parseInboundFrame

#[test]
fn extracts_tickers_from_a_snapshot_payload() {
	assert_tickers(parse_inbound_frame(&ticker_message(BTC_TICKER)), &[("BTCUSDT", BTC_TICKER)]);
}

#[test]
fn uppercases_symbol_so_cache_keys_stay_consistent() {
	let mut frame = j(BTC_TICKER).as_object().unwrap().clone();
	frame.insert("symbol", Value::from("btcusdt"));
	let parsed = parse_inbound_frame(&ticker_message(&stringify(&Value::object(frame))));
	let Some(VenueParsedInbound::Tickers(frames)) = parsed else {
		panic!("expected a tickers frame");
	};
	assert_eq!(frames.len(), 1);
	assert_eq!(frames[0].key, "BTCUSDT");
}

#[test]
fn extracts_every_item_when_data_is_an_array() {
	let raw = format!(r#"{{"topic":"tickers.BTCUSDT","ts":1,"type":"snapshot","data":[{BTC_TICKER},{ETH_TICKER}]}}"#);
	assert_tickers(parse_inbound_frame(&raw), &[("BTCUSDT", BTC_TICKER), ("ETHUSDT", ETH_TICKER)]);
}

#[test]
fn falls_back_to_the_topic_symbol_when_data_has_no_symbol_field() {
	let mut rest = j(BTC_TICKER).as_object().unwrap().clone();
	rest.remove("symbol");
	let rest = stringify(&Value::object(rest));
	let raw = format!(r#"{{"topic":"tickers.BTCUSDT","ts":1,"type":"snapshot","data":{rest}}}"#);
	assert_tickers(parse_inbound_frame(&raw), &[("BTCUSDT", BTC_TICKER)]);
}

#[test]
fn extracts_a_delta_payload() {
	let parsed =
		parse_inbound_frame(r#"{"topic":"tickers.BTCUSDT","type":"delta","data":{"symbol":"BTCUSDT","lastPrice":"77000"}}"#);
	assert_tickers(parsed.clone(), &[("BTCUSDT", r#"{"symbol":"BTCUSDT","lastPrice":"77000"}"#)]);
	let Some(VenueParsedInbound::Tickers(frames)) = parsed else {
		panic!("expected a tickers frame");
	};
	assert!(frames[0].frame.delta);
}

#[test]
fn classifies_a_keepalive_pong() {
	let parsed = parse_inbound_frame(r#"{"success":true,"ret_msg":"pong","conn_id":"abc","op":"ping"}"#);
	assert!(matches!(parsed, Some(VenueParsedInbound::Pong)), "{parsed:?}");
}

#[test]
fn classifies_an_op_pong_frame() {
	let parsed = parse_inbound_frame(r#"{"op":"pong"}"#);
	assert!(matches!(parsed, Some(VenueParsedInbound::Pong)), "{parsed:?}");
}

#[test]
fn returns_null_for_a_subscribe_ack() {
	let parsed = parse_inbound_frame(
		r#"{"success":true,"ret_msg":"subscribe","conn_id":"dakbc1jboassme3cpgcg-5ie","op":"subscribe"}"#,
	);
	assert!(parsed.is_none(), "{parsed:?}");
}

#[test]
fn classifies_a_venue_error_frame() {
	let parsed = parse_inbound_frame(
		r#"{"success":false,"ret_msg":"error:handler not found","conn_id":"abc","ret_code":10001,"op":""}"#,
	);
	let Some(VenueParsedInbound::Error { code, message }) = parsed else {
		panic!("expected an error frame, got {parsed:?}");
	};
	assert_eq!(code, ErrorCode::String("10001".into()));
	assert_eq!(message.as_deref(), Some("error:handler not found"));
}

#[test]
fn returns_null_for_malformed_json() {
	assert!(parse_inbound_frame("not json").is_none());
}

#[test]
fn returns_null_when_the_topic_is_not_a_tickers_topic() {
	assert!(parse_inbound_frame(r#"{"topic":"orderbook.1.BTCUSDT","data":{"symbol":"BTCUSDT"}}"#).is_none());
}

// createBybitWS

fn base_config() -> BybitModuleConfig {
	BybitModuleConfig {
		base: TickerModuleBase {
			subscription_symbols: strings(&["BTCUSDT", "ETHUSDT"]),
			..ticker_base("bybit", "wss://stream.bybit.test/v5/public/spot")
		},
		keepalive_interval: Duration::minutes(10.0),
	}
}

struct Started {
	cache: Arc<PriceCache<String, BybitPriceFrame>>,
	ws: Arc<dyn VenueWs<String>>,
	handle: StartHandle,
	transport: Arc<FakeTransport>,
}

/// `startService(config, preSubscribed)` with the default `Schedule.spaced(10 minutes)`.
fn start_service(config: &BybitModuleConfig, pre_subscribed: Option<&[&str]>) -> Started {
	let (deps, transport) = fake_deps_spaced(Duration::minutes(10.0));
	let cache = create_price_cache(PriceCacheOptions::default());
	let ws = create_bybit_ws(config, cache.clone(), &SocketHealthRegistry::new(), &deps);
	let pre_subscribed = match pre_subscribed {
		Some(keys) => strings(keys),
		None => config.base.subscription_symbols.clone(),
	};
	ws.subscribe(&pre_subscribed);
	let handle = ws.start();
	Started {
		cache,
		ws,
		handle,
		transport,
	}
}

#[tokio::test(start_paused = true)]
async fn opens_the_ws_at_the_configured_url_and_subscribes_each_symbol_on_open() {
	let started = start_service(&base_config(), None);
	flush().await;

	assert_eq!(started.transport.len(), 1);
	let ws = started.transport.instance(0);
	assert_eq!(ws.url, "wss://stream.bybit.test/v5/public/spot");

	ws.trigger_open();
	flush().await;

	assert_json_eq(
		&parse_frames(&ws.sent()),
		r#"[{"op":"subscribe","args":["tickers.BTCUSDT"]},{"op":"subscribe","args":["tickers.ETHUSDT"]}]"#,
	);
	assert!(!started.ws.has_error());

	started.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn writes_inbound_frames_for_desired_symbols_into_the_cache() {
	let started = start_service(&base_config(), None);
	flush().await;
	let ws = started.transport.instance(0);
	ws.trigger_open();
	flush().await;

	ws.trigger_message(&ticker_message(BTC_TICKER));
	flush().await;

	let price = started.cache.get_or_wait_price(&"BTCUSDT".to_string()).await.expect("a cached price");
	assert!(json_eq(&price.value, &j(BTC_TICKER)), "{}", stringify(&price.value));

	started.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn drops_inbound_frames_for_symbols_not_in_the_desired_set() {
	let started = start_service(&base_config(), Some(&["BTCUSDT"]));
	flush().await;
	let ws = started.transport.instance(0);
	ws.trigger_open();
	flush().await;

	ws.trigger_message(&ticker_message(ETH_TICKER));
	flush().await;

	assert_eq!(started.cache.size(), 0);

	started.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn ignores_control_acks_pongs_and_non_json_frames() {
	let started = start_service(&base_config(), None);
	flush().await;
	let ws = started.transport.instance(0);
	ws.trigger_open();
	flush().await;

	ws.trigger_message(r#"{"success":true,"ret_msg":"subscribe","op":"subscribe"}"#);
	ws.trigger_message(r#"{"success":true,"ret_msg":"pong","op":"ping"}"#);
	ws.trigger_message("not json");
	flush().await;

	assert_eq!(started.cache.size(), 0);

	started.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn subscribes_each_new_symbol_in_its_own_frame() {
	let started = start_service(&base_config(), Some(&[]));
	flush().await;
	let ws = started.transport.instance(0);
	ws.trigger_open();
	flush().await;
	assert_eq!(ws.sent().len(), 0);

	started.ws.subscribe(&strings(&["BTCUSDT", "ETHUSDT", "SOLUSDT"]));
	flush().await;

	assert_json_eq(
		&parse_frames(&ws.sent()),
		r#"[{"op":"subscribe","args":["tickers.BTCUSDT"]},{"op":"subscribe","args":["tickers.ETHUSDT"]},{"op":"subscribe","args":["tickers.SOLUSDT"]}]"#,
	);

	started.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn unsubscribe_removes_the_symbol_and_sends_an_unsubscribe_frame() {
	let started = start_service(&base_config(), Some(&["BTCUSDT"]));
	flush().await;
	let ws = started.transport.instance(0);
	ws.trigger_open();
	flush().await;
	assert_eq!(ws.sent().len(), 1);

	started.ws.unsubscribe(&strings(&["ETHUSDT"]));
	flush().await;
	assert_eq!(ws.sent().len(), 1);

	started.ws.unsubscribe(&strings(&["BTCUSDT"]));
	flush().await;
	let sent = ws.sent();
	assert_eq!(sent.len(), 2);
	let frame = j(&sent[1]);
	assert_eq!(frame.get("op").and_then(Value::as_str), Some("unsubscribe"));
	assert_json_eq(frame.get("args").unwrap(), r#"["tickers.BTCUSDT"]"#);

	started.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn sends_a_json_ping_keepalive_on_the_configured_interval() {
	let config = BybitModuleConfig {
		keepalive_interval: Duration::millis(30.0),
		..base_config()
	};
	let started = start_service(&config, Some(&[]));
	flush().await;
	let ws = started.transport.instance(0);
	ws.trigger_open();
	flush().await;

	tokio::time::sleep(std::time::Duration::from_millis(80)).await;
	assert!(ws.sent().iter().any(|raw| raw == PING_FRAME));

	started.handle.abort();
}
