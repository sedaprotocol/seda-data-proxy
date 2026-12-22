//! Port of `okx-ws-client.test.ts`.

use std::sync::Arc;
use std::time::Duration as StdDuration;

use super::okx::{build_subscribe_frame, build_unsubscribe_frame, create_okx_ws, parse_inbound_frame, PING_FRAME};
use super::test_support::{assert_json_eq, assert_json_matches, fake_deps_spaced, j, json_eq, ticker_base};
use crate::config::okx_module_config::OkxModuleConfig;
use crate::js::duration::Duration;
use crate::js::json::{stringify, Object, Value};
use crate::modules::shared::fake_websocket::{flush, FakeTransport};
use crate::modules::shared::price_cache::{create_price_cache, PriceCache, PriceCacheOptions};
use crate::modules::shared::venue_ws::{StartHandle, VenueParsedInbound, VenueWs};
use crate::services::socket_health::SocketHealthRegistry;

const BTC_TICKER: &str = r#"{"instType":"SPOT","instId":"BTC-USDT","last":"9999.99","lastSz":"0.1","askPx":"9999.99","askSz":"11","bidPx":"8888.88","bidSz":"5","ts":"1597026383085"}"#;

const ETH_TICKER: &str = r#"{"instType":"SPOT","instId":"ETH-USDT","last":"3500.10","askPx":"3500.20","bidPx":"3500.00","ts":"1597026383086"}"#;

fn ticker_message(frame: &str) -> String {
	let frame = j(frame);
	let inst_id = frame.get("instId").cloned().unwrap_or(Value::Null);
	stringify(&Value::object(crate::js_object! {
		"arg" => Value::object(crate::js_object! { "channel" => "tickers", "instId" => inst_id }),
		"data" => Value::array(vec![frame]),
	}))
}

fn strings(values: &[&str]) -> Vec<String> {
	values.iter().map(|value| value.to_string()).collect()
}

/// The TS shape of a `VenueParsedInbound`, for `toEqual` / `toMatchObject`.
fn inbound_value(parsed: &VenueParsedInbound<String, Value>) -> Value {
	let mut object = Object::new();
	match parsed {
		VenueParsedInbound::Ping => object.insert("kind", Value::from("ping")),
		VenueParsedInbound::Pong => object.insert("kind", Value::from("pong")),
		VenueParsedInbound::Error { code, message } => {
			object.insert("kind", Value::from("error"));
			object.insert("code", code.to_value());
			object.insert("message", message.as_deref().map_or(Value::Null, Value::from));
		}
		VenueParsedInbound::Tickers(frames) => {
			object.insert("kind", Value::from("tickers"));
			let frames = frames
				.iter()
				.map(|frame| {
					let mut item = Object::new();
					item.insert("key", Value::from(frame.key.as_str()));
					item.insert("frame", frame.frame.clone());
					if let Some(action) = frame.action {
						item.insert("action", Value::from(action.as_str()));
					}
					Value::object(item)
				})
				.collect();
			object.insert("frames", Value::array(frames));
		}
	}
	Value::object(object)
}

#[track_caller]
fn parse_value(raw: &str) -> Value {
	inbound_value(&parse_inbound_frame(raw).expect("expected a parsed frame"))
}

// describe("buildSubscribeFrame / buildUnsubscribeFrame")

#[test]
fn produces_the_documented_subscribe_control_frame() {
	assert_json_eq(
		&j(&build_subscribe_frame(&strings(&["BTC-USDT"]), "1")),
		r#"{"id":"1","op":"subscribe","args":[{"channel":"tickers","instId":"BTC-USDT"}]}"#,
	);
}

#[test]
fn batches_multiple_symbols_into_one_subscribe_frame() {
	assert_json_eq(
		&j(&build_subscribe_frame(&strings(&["BTC-USDT", "ETH-USDT"]), "2")),
		r#"{"id":"2","op":"subscribe","args":[{"channel":"tickers","instId":"BTC-USDT"},{"channel":"tickers","instId":"ETH-USDT"}]}"#,
	);
}

#[test]
fn produces_the_documented_unsubscribe_control_frame() {
	assert_json_eq(
		&j(&build_unsubscribe_frame(&strings(&["BTC-USDT", "ETH-USDT"]), "7")),
		r#"{"id":"7","op":"unsubscribe","args":[{"channel":"tickers","instId":"BTC-USDT"},{"channel":"tickers","instId":"ETH-USDT"}]}"#,
	);
}

// describe("parseInboundFrame")

#[test]
fn extracts_tickers_from_a_push_payload() {
	assert_json_eq(
		&parse_value(&ticker_message(BTC_TICKER)),
		&format!(r#"{{"kind":"tickers","frames":[{{"key":"BTC-USDT","frame":{BTC_TICKER}}}]}}"#),
	);
}

#[test]
fn uppercases_inst_id_so_cache_keys_stay_consistent() {
	let lower = BTC_TICKER.replace("\"BTC-USDT\"", "\"btc-usdt\"");
	assert_json_matches(
		&parse_value(&ticker_message(&lower)),
		r#"{"kind":"tickers","frames":[{"key":"BTC-USDT"}]}"#,
	);
}

#[test]
fn extracts_every_item_in_a_data_array() {
	let raw = format!(r#"{{"arg":{{"channel":"tickers","instId":"BTC-USDT"}},"data":[{BTC_TICKER},{ETH_TICKER}]}}"#);
	assert_json_eq(
		&parse_value(&raw),
		&format!(
			r#"{{"kind":"tickers","frames":[{{"key":"BTC-USDT","frame":{BTC_TICKER}}},{{"key":"ETH-USDT","frame":{ETH_TICKER}}}]}}"#
		),
	);
}

#[test]
fn classifies_a_keepalive_pong() {
	assert_json_eq(&parse_value("pong"), r#"{"kind":"pong"}"#);
}

#[test]
fn returns_null_for_a_subscribe_ack() {
	assert!(parse_inbound_frame(
		r#"{"id":"1512","event":"subscribe","arg":{"channel":"tickers","instId":"BTC-USDT"},"connId":"a4d3ae55"}"#
	)
	.is_none());
}

#[test]
fn classifies_a_venue_error_frame() {
	assert_json_eq(
		&parse_value(r#"{"id":"1512","event":"error","code":"60012","msg":"Invalid request","connId":"a4d3ae55"}"#),
		r#"{"kind":"error","code":"60012","message":"Invalid request"}"#,
	);
}

#[test]
fn classifies_a_service_upgrade_notice_as_an_error() {
	assert_json_eq(
		&parse_value(
			r#"{"event":"notice","code":"64008","msg":"The connection will soon be closed for a service upgrade. Please reconnect.","connId":"a4d3ae55"}"#,
		),
		r#"{"kind":"error","code":"64008","message":"The connection will soon be closed for a service upgrade. Please reconnect."}"#,
	);
}

#[test]
fn returns_null_for_malformed_json() {
	assert!(parse_inbound_frame("not json").is_none());
}

#[test]
fn returns_null_when_data_items_have_no_inst_id() {
	assert!(parse_inbound_frame(r#"{"arg":{"channel":"tickers"},"data":[{"last":"1"}]}"#).is_none());
}

// describe("createOkxWS")

fn base_config() -> OkxModuleConfig {
	let mut base = ticker_base("okx", "wss://ws.okx.test/ws/v5/public");
	base.subscription_symbols = strings(&["BTC-USDT", "ETH-USDT"]);
	OkxModuleConfig {
		base,
		keepalive_interval: Duration::minutes(10.0),
	}
}

struct Started {
	cache: Arc<PriceCache<String, Value>>,
	ws: Arc<dyn VenueWs<String>>,
	handle: StartHandle,
	transport: Arc<FakeTransport>,
}

/// `startService(config, preSubscribed)` with `Schedule.spaced(10 minutes)` reconnects.
fn start_service(config: &OkxModuleConfig, pre_subscribed: Option<&[&str]>) -> Started {
	let (deps, transport) = fake_deps_spaced(Duration::minutes(10.0));
	let cache = create_price_cache(PriceCacheOptions::default());
	let ws = create_okx_ws(config, cache.clone(), &SocketHealthRegistry::new(), &deps);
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

#[track_caller]
fn assert_control(raw: &str, op: &str, inst_ids: &[&str]) {
	let frame = j(raw);
	assert_eq!(frame.get("op").and_then(Value::as_str), Some(op));
	let args = Value::array(
		inst_ids
			.iter()
			.map(|inst_id| Value::object(crate::js_object! { "channel" => "tickers", "instId" => *inst_id }))
			.collect(),
	);
	let actual = frame.get("args").cloned().unwrap_or(Value::Null);
	assert!(json_eq(&actual, &args), "args mismatch: {}", stringify(&actual));
}

#[tokio::test(start_paused = true)]
async fn opens_the_ws_at_the_configured_url_and_batches_the_subscribe_on_open() {
	let started = start_service(&base_config(), None);
	flush().await;

	assert_eq!(started.transport.len(), 1);
	let ws = started.transport.instance(0);
	assert_eq!(ws.url, "wss://ws.okx.test/ws/v5/public");

	ws.trigger_open();
	flush().await;

	let sent = ws.sent();
	assert_eq!(sent.len(), 1);
	assert_control(&sent[0], "subscribe", &["BTC-USDT", "ETH-USDT"]);
	assert!(matches!(j(&sent[0]).get("id"), Some(Value::String(_))));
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

	let price = started.cache.get_or_wait_price(&"BTC-USDT".to_string()).await.expect("price");
	assert_json_eq(&price, BTC_TICKER);

	started.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn drops_inbound_frames_for_symbols_not_in_the_desired_set() {
	let started = start_service(&base_config(), Some(&["BTC-USDT"]));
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

	ws.trigger_message(r#"{"event":"subscribe","arg":{"channel":"tickers","instId":"BTC-USDT"}}"#);
	ws.trigger_message("pong");
	ws.trigger_message("not json");
	flush().await;

	assert_eq!(started.cache.size(), 0);

	started.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn subscribe_batches_multiple_new_symbols_into_one_frame() {
	let started = start_service(&base_config(), Some(&[]));
	flush().await;
	let ws = started.transport.instance(0);
	ws.trigger_open();
	flush().await;
	assert_eq!(ws.sent().len(), 0);

	started.ws.subscribe(&strings(&["BTC-USDT", "ETH-USDT", "SOL-USDT"]));
	flush().await;

	let sent = ws.sent();
	assert_eq!(sent.len(), 1);
	assert_control(&sent[0], "subscribe", &["BTC-USDT", "ETH-USDT", "SOL-USDT"]);

	started.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn unsubscribe_removes_the_symbol_and_sends_an_unsubscribe_frame() {
	let started = start_service(&base_config(), Some(&["BTC-USDT"]));
	flush().await;
	let ws = started.transport.instance(0);
	ws.trigger_open();
	flush().await;
	assert_eq!(ws.sent().len(), 1);

	started.ws.unsubscribe(&strings(&["ETH-USDT"]));
	flush().await;
	assert_eq!(ws.sent().len(), 1);

	started.ws.unsubscribe(&strings(&["BTC-USDT"]));
	flush().await;
	let sent = ws.sent();
	assert_eq!(sent.len(), 2);
	assert_control(&sent[1], "unsubscribe", &["BTC-USDT"]);

	started.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn sends_a_ping_keepalive_on_the_configured_interval() {
	let config = OkxModuleConfig {
		keepalive_interval: Duration::millis(30.0),
		..base_config()
	};
	let started = start_service(&config, Some(&[]));
	flush().await;
	let ws = started.transport.instance(0);
	ws.trigger_open();
	flush().await;

	tokio::time::sleep(StdDuration::from_millis(80)).await;
	assert!(ws.sent().iter().any(|raw| raw == PING_FRAME));

	started.handle.abort();
}
