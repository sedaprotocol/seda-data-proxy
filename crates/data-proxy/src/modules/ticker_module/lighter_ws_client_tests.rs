//! Port of `lighter-ws-client.test.ts`.

use std::sync::Arc;
use std::time::Duration as StdDuration;

use super::lighter::{
	build_subscribe_frame, build_unsubscribe_frame, create_lighter_ws, parse_inbound_frame, MarketId, PING_FRAME,
	PONG_FRAME,
};
use super::test_support::{assert_json_eq, fake_deps_spaced, j, ticker_base};
use crate::config::lighter_module_config::LighterModuleConfig;
use crate::js::duration::Duration;
use crate::js::json::{stringify, Object, Value};
use crate::modules::shared::fake_websocket::{flush, FakeTransport};
use crate::modules::shared::price_cache::{create_price_cache, PriceCache, PriceCacheOptions};
use crate::modules::shared::venue_ws::{StartHandle, VenueParsedInbound, VenueWs};
use crate::services::socket_health::SocketHealthRegistry;

type Cache = Arc<PriceCache<MarketId, Value>>;

fn id(id: f64) -> MarketId {
	MarketId::new(id)
}

fn inner_ticker(symbol: &str) -> String {
	format!(
		r#"{{"s":{},"a":{{"price":"63327.1","size":"0.05874"}},"b":{{"price":"63327.0","size":"0.28342"}},"last_updated_at":1780940152376949}}"#,
		stringify(&Value::from(symbol))
	)
}

fn ticker_message_typed(market_id: u32, symbol: &str, kind: &str) -> String {
	format!(
		r#"{{"channel":"ticker:{market_id}","last_updated_at":1780940152376949,"nonce":14176467251,"ticker":{},"timestamp":1780940152623,"type":"{kind}"}}"#,
		inner_ticker(symbol)
	)
}

fn ticker_message(market_id: u32, symbol: &str) -> String {
	ticker_message_typed(market_id, symbol, "update/ticker")
}

const SNAPSHOT_BOOK: &str = r#"{"code":0,"asks":[{"price":"10","size":"1"},{"price":"11","size":"2"}],"bids":[{"price":"9","size":"3"},{"price":"8","size":"4"}],"nonce":10,"begin_nonce":1,"offset":1}"#;

fn inbound_cache() -> Cache {
	create_price_cache(PriceCacheOptions::default())
}

/// The TS shape of a `VenueParsedInbound`, so results compare with `toEqual`.
fn inbound_to_json(parsed: Option<VenueParsedInbound<MarketId, Value>>) -> Value {
	let Some(parsed) = parsed else {
		return Value::Null;
	};
	let mut object = Object::new();
	match parsed {
		VenueParsedInbound::Ping => object.insert("kind", Value::from("ping")),
		VenueParsedInbound::Pong => object.insert("kind", Value::from("pong")),
		VenueParsedInbound::Error { code, message } => {
			object.insert("kind", Value::from("error"));
			object.insert("code", code.to_value());
			object.insert("message", message.map(Value::from).unwrap_or(Value::Null));
		}
		VenueParsedInbound::Tickers(frames) => {
			object.insert("kind", Value::from("tickers"));
			let frames = frames
				.into_iter()
				.map(|parsed| {
					let mut frame = Object::new();
					frame.insert("key", Value::Number(parsed.key.value()));
					frame.insert("frame", parsed.frame);
					if let Some(action) = parsed.action {
						frame.insert("action", Value::from(action.as_str()));
					}
					Value::object(frame)
				})
				.collect();
			object.insert("frames", Value::array(frames));
		}
	}
	Value::object(object)
}

fn parse(raw: &str, stream_type: &str, cache: &Cache) -> Value {
	inbound_to_json(parse_inbound_frame(raw, stream_type, cache))
}

fn order_book_message(kind: &str, order_book: &str) -> String {
	format!(r#"{{"channel":"order_book:0","order_book":{order_book},"type":"{kind}"}}"#)
}

#[test]
fn sends_the_ticker_channel_with_a_slash_separator() {
	assert_json_eq(&j(&build_subscribe_frame(id(1.0), "ticker")), r#"{"type":"subscribe","channel":"ticker/1"}"#);
	assert_json_eq(
		&j(&build_unsubscribe_frame(id(42.0), "ticker")),
		r#"{"type":"unsubscribe","channel":"ticker/42"}"#,
	);
}

#[test]
fn uses_the_configured_stream_type_in_the_channel() {
	assert_json_eq(
		&j(&build_subscribe_frame(id(0.0), "order_book")),
		r#"{"type":"subscribe","channel":"order_book/0"}"#,
	);
	assert_json_eq(&j(&build_unsubscribe_frame(id(0.0), "trade")), r#"{"type":"unsubscribe","channel":"trade/0"}"#);
}

#[test]
fn extracts_market_id_and_verbatim_frame_from_an_update_ticker() {
	assert_json_eq(
		&parse(&ticker_message(1, "BTC"), "ticker", &inbound_cache()),
		&format!(r#"{{"kind":"tickers","frames":[{{"key":1,"frame":{}}}]}}"#, inner_ticker("BTC")),
	);
}

#[test]
fn treats_the_subscribed_ticker_snapshot_the_same_as_an_update() {
	let parsed = parse(&ticker_message_typed(2, "ETH", "subscribed/ticker"), "ticker", &inbound_cache());
	assert_json_eq(&parsed, &format!(r#"{{"kind":"tickers","frames":[{{"key":2,"frame":{}}}]}}"#, inner_ticker("ETH")));
}

#[test]
fn classifies_a_keepalive_ping() {
	assert_json_eq(&parse(r#"{"type":"ping"}"#, "ticker", &inbound_cache()), r#"{"kind":"ping"}"#);
}

#[test]
fn returns_null_for_the_connected_control_frame() {
	assert!(parse_inbound_frame(r#"{"session_id":"x","type":"connected"}"#, "ticker", &inbound_cache()).is_none());
}

#[test]
fn classifies_a_venue_error_frame() {
	assert_json_eq(
		&parse(r#"{"error":{"code":30005,"message":"Invalid Channel"}}"#, "ticker", &inbound_cache()),
		r#"{"kind":"error","code":30005,"message":"Invalid Channel"}"#,
	);
}

#[test]
fn classifies_rate_limit_error_frames() {
	assert_json_eq(
		&parse(r#"{"error":{"code":30010,"message":"Too Many Inflight Messages!"}}"#, "ticker", &inbound_cache()),
		r#"{"kind":"error","code":30010,"message":"Too Many Inflight Messages!"}"#,
	);
}

#[test]
fn returns_null_for_malformed_json() {
	assert!(parse_inbound_frame("not json", "ticker", &inbound_cache()).is_none());
}

#[test]
fn ignores_an_order_book_diff_when_no_book_is_cached() {
	let order_book =
		r#"{"code":0,"asks":[{"price":"2064.54","size":"0.3285"}],"bids":[{"price":"2064.53","size":"1.0"}],"nonce":11,"begin_nonce":10}"#;
	assert_json_eq(
		&parse(&order_book_message("update/order_book", order_book), "order_book", &inbound_cache()),
		&format!(r#"{{"kind":"tickers","frames":[{{"key":0,"frame":{order_book},"action":"ignore"}}]}}"#),
	);
}

#[test]
fn extracts_a_subscribed_order_book_snapshot() {
	let order_book =
		r#"{"code":0,"asks":[{"price":"10","size":"1"}],"bids":[{"price":"9","size":"2"}],"nonce":10,"begin_nonce":1}"#;
	assert_json_eq(
		&parse(&order_book_message("subscribed/order_book", order_book), "order_book", &inbound_cache()),
		&format!(r#"{{"kind":"tickers","frames":[{{"key":0,"frame":{order_book},"action":"write"}}]}}"#),
	);
}

#[test]
fn returns_null_for_an_order_book_frame_with_no_snapshot_or_update_type() {
	assert!(parse_inbound_frame(
		r#"{"channel":"order_book:0","order_book":{"asks":[],"bids":[],"nonce":1}}"#,
		"order_book",
		&inbound_cache()
	)
	.is_none());
}

#[test]
fn extracts_trade_arrays_when_that_stream_is_configured() {
	let trades = r#"[{"trade_id":1,"price":"2181.83","size":"0.1336"}]"#;
	assert_json_eq(
		&parse(
			&format!(r#"{{"channel":"trade:0","trades":{trades},"liquidation_trades":[],"type":"update/trade"}}"#),
			"trade",
			&inbound_cache(),
		),
		&format!(r#"{{"kind":"tickers","frames":[{{"key":0,"frame":{{"trades":{trades},"liquidation_trades":[]}}}}]}}"#),
	);
}

#[test]
fn returns_null_when_the_channel_prefix_does_not_match_the_stream_type() {
	assert!(parse_inbound_frame(&ticker_message(1, "BTC"), "order_book", &inbound_cache()).is_none());
}

#[test]
fn replaces_the_book_on_a_snapshot_and_drops_zero_size_levels() {
	let order_book = r#"{"code":0,"asks":[{"price":"10","size":"1"},{"price":"11","size":"0"}],"bids":[{"price":"9","size":"3"},{"price":"8","size":"4"}],"nonce":10,"begin_nonce":1,"offset":1}"#;
	let expected_book = r#"{"code":0,"asks":[{"price":"10","size":"1"}],"bids":[{"price":"9","size":"3"},{"price":"8","size":"4"}],"nonce":10,"begin_nonce":1,"offset":1}"#;
	assert_json_eq(
		&parse(&order_book_message("subscribed/order_book", order_book), "order_book", &inbound_cache()),
		&format!(r#"{{"kind":"tickers","frames":[{{"key":0,"action":"write","frame":{expected_book}}}]}}"#),
	);
}

#[test]
fn merges_a_continuous_diff_and_removes_a_price_when_size_is_0() {
	let cache = inbound_cache();
	cache.set_price_sync(id(0.0), j(SNAPSHOT_BOOK));
	let order_book = r#"{"code":0,"asks":[{"price":"11","size":"0.0000"},{"price":"12","size":"5"}],"bids":[{"price":"9","size":"1.7387"}],"nonce":11,"begin_nonce":10,"offset":2}"#;
	let expected_book = r#"{"code":0,"asks":[{"price":"10","size":"1"},{"price":"12","size":"5"}],"bids":[{"price":"9","size":"1.7387"},{"price":"8","size":"4"}],"nonce":11,"begin_nonce":10,"offset":2}"#;
	assert_json_eq(
		&parse(&order_book_message("update/order_book", order_book), "order_book", &cache),
		&format!(r#"{{"kind":"tickers","frames":[{{"key":0,"action":"write","frame":{expected_book}}}]}}"#),
	);
}

#[test]
fn asks_for_a_resubscribe_when_begin_nonce_does_not_match() {
	let cache = inbound_cache();
	cache.set_price_sync(id(0.0), j(SNAPSHOT_BOOK));
	let order_book = r#"{"asks":[],"bids":[],"nonce":100,"begin_nonce":99}"#;
	assert_json_eq(
		&parse(&order_book_message("update/order_book", order_book), "order_book", &cache),
		&format!(r#"{{"kind":"tickers","frames":[{{"key":0,"frame":{order_book},"action":"resubscribe"}}]}}"#),
	);
}

fn base_config() -> LighterModuleConfig {
	let mut base = ticker_base("lighter", "wss://lighter.test/stream");
	base.max_messages = 180.0;
	base.max_messages_window = Duration::minutes(1.0);
	base.symbols_cleanup_ttl = Duration::hours(1.0);
	LighterModuleConfig {
		base,
		keepalive_interval: Duration::seconds(60.0),
		stream_type: "ticker".into(),
		trades_keep_seconds: 60.0,
	}
}

struct Service {
	cache: Cache,
	ws: Arc<dyn VenueWs<MarketId>>,
	handle: StartHandle,
	transport: Arc<FakeTransport>,
}

fn start_service_with(
	config: &LighterModuleConfig,
	pre_subscribed: &[f64],
	reconnect_delay: Duration,
	setup: impl FnOnce(&FakeTransport),
) -> Service {
	let (deps, transport) = fake_deps_spaced(reconnect_delay);
	setup(&transport);
	let cache = inbound_cache();
	let ws = create_lighter_ws(config, cache.clone(), &SocketHealthRegistry::new(), &deps);
	let keys: Vec<MarketId> = pre_subscribed.iter().map(|key| id(*key)).collect();
	if !keys.is_empty() {
		ws.subscribe(&keys);
	}
	let handle = ws.start();
	Service {
		cache,
		ws,
		handle,
		transport,
	}
}

fn start_service(config: &LighterModuleConfig, pre_subscribed: &[f64]) -> Service {
	start_service_with(config, pre_subscribed, Duration::minutes(10.0), |_| {})
}

fn subscribe_frames(ids: &[f64], stream_type: &str) -> Vec<String> {
	ids.iter().map(|key| build_subscribe_frame(id(*key), stream_type)).collect()
}

#[tokio::test(start_paused = true)]
async fn opens_the_configured_ws_and_subscribes_desired_markets_on_open() {
	let service = start_service(&base_config(), &[1.0, 2.0]);
	flush().await;

	assert_eq!(service.transport.len(), 1);
	let ws = service.transport.instance(0);
	assert_eq!(ws.url, "wss://lighter.test/stream");

	ws.trigger_open();
	flush().await;

	assert_eq!(ws.sent(), subscribe_frames(&[1.0, 2.0], "ticker"));

	service.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn writes_an_inbound_ticker_into_the_cache_keyed_by_market_id() {
	let service = start_service(&base_config(), &[1.0]);
	flush().await;
	let ws = service.transport.instance(0);
	ws.trigger_open();
	flush().await;

	ws.trigger_message(&ticker_message(1, "BTC"));
	flush().await;

	assert_eq!(service.cache.size(), 1);
	let price = service.cache.get_or_wait_price(&id(1.0)).await.expect("price");
	assert_json_eq(&price, &inner_ticker("BTC"));

	service.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn drops_an_inbound_ticker_for_a_market_not_in_the_desired_set() {
	let service = start_service(&base_config(), &[1.0]);
	flush().await;
	let ws = service.transport.instance(0);
	ws.trigger_open();
	flush().await;

	ws.trigger_message(&ticker_message(2, "ETH"));
	flush().await;

	assert_eq!(service.cache.size(), 0);

	service.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn replies_pong_to_a_server_ping() {
	let service = start_service(&base_config(), &[1.0]);
	flush().await;
	let ws = service.transport.instance(0);
	ws.trigger_open();
	flush().await;
	ws.clear_sent();

	ws.trigger_message(r#"{"type":"ping"}"#);
	flush().await;

	assert_eq!(ws.sent(), vec![PONG_FRAME.to_string()]);

	service.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn sends_keepalive_pings_on_the_configured_interval() {
	let config = LighterModuleConfig {
		keepalive_interval: Duration::millis(10.0),
		..base_config()
	};
	let service = start_service(&config, &[1.0]);
	flush().await;
	let ws = service.transport.instance(0);
	ws.trigger_open();
	flush().await;
	ws.clear_sent();

	tokio::time::sleep(StdDuration::from_millis(50)).await;

	assert!(ws.sent().iter().filter(|frame| *frame == PING_FRAME).count() > 0);

	service.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn subscribe_is_idempotent_a_duplicate_market_id_sends_no_extra_frame() {
	let service = start_service(&base_config(), &[1.0]);
	flush().await;
	let ws = service.transport.instance(0);
	ws.trigger_open();
	flush().await;
	assert_eq!(ws.sent(), subscribe_frames(&[1.0], "ticker"));

	service.ws.subscribe(&[id(1.0)]);
	service.ws.subscribe(&[id(1.0)]);
	flush().await;

	assert_eq!(ws.sent(), subscribe_frames(&[1.0], "ticker"));

	service.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn unsubscribe_is_idempotent_and_removes_from_the_desired_set() {
	let service = start_service(&base_config(), &[1.0]);
	flush().await;
	let ws = service.transport.instance(0);
	ws.trigger_open();
	flush().await;

	service.ws.unsubscribe(&[id(2.0)]);
	flush().await;
	assert_eq!(ws.sent(), subscribe_frames(&[1.0], "ticker"));

	let subscribed_then_unsubscribed =
		vec![build_subscribe_frame(id(1.0), "ticker"), build_unsubscribe_frame(id(1.0), "ticker")];
	service.ws.unsubscribe(&[id(1.0)]);
	flush().await;
	assert_eq!(ws.sent(), subscribed_then_unsubscribed);

	service.ws.unsubscribe(&[id(1.0)]);
	flush().await;
	assert_eq!(ws.sent(), subscribed_then_unsubscribed);

	service.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn reconnects_after_a_close_and_re_subscribes_every_desired_market() {
	let service = start_service_with(&base_config(), &[1.0, 2.0], Duration::millis(10.0), |_| {});
	flush().await;
	let ws1 = service.transport.instance(0);
	ws1.trigger_open();
	flush().await;
	assert_eq!(ws1.sent(), subscribe_frames(&[1.0, 2.0], "ticker"));

	ws1.trigger_close(1000, "", true);
	tokio::time::sleep(StdDuration::from_millis(40)).await;

	assert!(service.transport.len() >= 2);
	let ws2 = service.transport.wait_for_socket(1).await;
	assert!(!Arc::ptr_eq(&ws1, &ws2));
	ws2.trigger_open();
	flush().await;

	assert_eq!(ws2.sent(), subscribe_frames(&[1.0, 2.0], "ticker"));

	service.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn recovers_from_a_send_error_by_closing_the_socket_and_reconnecting() {
	let service = start_service_with(&base_config(), &[1.0], Duration::millis(10.0), |transport| {
		transport.set_send_impl(|socket, data| {
			if socket.index == 0 {
				return Err("Error: send-blew-up".into());
			}
			socket.push_sent(data);
			Ok(())
		});
	});
	flush().await;
	let ws1 = service.transport.instance(0);
	ws1.trigger_open();
	flush().await;

	tokio::time::sleep(StdDuration::from_millis(40)).await;
	assert!(service.transport.len() >= 2);
	let ws2 = service.transport.wait_for_socket(1).await;
	ws2.trigger_open();
	flush().await;

	assert_eq!(ws2.sent(), subscribe_frames(&[1.0], "ticker"));

	service.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn keeps_a_local_order_book_and_resubscribes_when_begin_nonce_gaps() {
	let config = LighterModuleConfig {
		stream_type: "order_book".into(),
		..base_config()
	};
	let service = start_service(&config, &[0.0]);
	flush().await;
	let ws = service.transport.instance(0);
	ws.trigger_open();
	flush().await;

	ws.trigger_message(&order_book_message(
		"update/order_book",
		r#"{"asks":[{"price":"11","size":"0"}],"bids":[],"nonce":11,"begin_nonce":10}"#,
	));
	flush().await;
	assert_eq!(service.cache.size(), 0);
	assert_eq!(ws.sent(), subscribe_frames(&[0.0], "order_book"));

	ws.trigger_message(&order_book_message("subscribed/order_book", SNAPSHOT_BOOK));
	ws.trigger_message(&order_book_message(
		"update/order_book",
		r#"{"code":0,"asks":[{"price":"11","size":"0"},{"price":"12","size":"5"}],"bids":[{"price":"9","size":"7"}],"nonce":11,"begin_nonce":10,"offset":2}"#,
	));
	flush().await;

	assert_json_eq(
		&service.cache.get_or_wait_price(&id(0.0)).await.expect("book"),
		r#"{"code":0,"asks":[{"price":"10","size":"1"},{"price":"12","size":"5"}],"bids":[{"price":"9","size":"7"},{"price":"8","size":"4"}],"nonce":11,"begin_nonce":10,"offset":2}"#,
	);

	ws.trigger_message(&order_book_message(
		"update/order_book",
		r#"{"asks":[],"bids":[],"nonce":100,"begin_nonce":99}"#,
	));
	flush().await;

	assert_eq!(service.cache.size(), 0);
	let sent = ws.sent();
	assert_eq!(
		sent[sent.len() - 2..].to_vec(),
		vec![build_unsubscribe_frame(id(0.0), "order_book"), build_subscribe_frame(id(0.0), "order_book")]
	);

	service.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn spreads_subscribes_on_open_over_the_burst_window() {
	let mut config = base_config();
	config.base.max_burst = Some(3.0);
	config.base.max_burst_window = Some(Duration::millis(60.0));
	let service = start_service(&config, &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0]);
	flush().await;
	let ws = service.transport.instance(0);
	ws.trigger_open();
	flush().await;
	assert_eq!(ws.sent(), subscribe_frames(&[1.0, 2.0, 3.0], "ticker"));

	tokio::time::sleep(StdDuration::from_millis(150)).await;
	assert_eq!(ws.sent(), subscribe_frames(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0], "ticker"));

	service.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn counts_pong_replies_against_the_message_budget() {
	let mut config = base_config();
	config.base.max_messages = 2.0;
	config.base.max_messages_window = Duration::millis(100.0);
	let service = start_service(&config, &[]);
	flush().await;
	let ws = service.transport.instance(0);
	ws.trigger_open();
	flush().await;

	ws.trigger_message(r#"{"type":"ping"}"#);
	ws.trigger_message(r#"{"type":"ping"}"#);
	service.ws.subscribe(&[id(1.0)]);
	flush().await;
	assert_eq!(ws.sent(), vec![PONG_FRAME.to_string(), PONG_FRAME.to_string()]);

	tokio::time::sleep(StdDuration::from_millis(130)).await;
	assert_eq!(
		ws.sent(),
		vec![
			PONG_FRAME.to_string(),
			PONG_FRAME.to_string(),
			build_subscribe_frame(id(1.0), "ticker"),
		]
	);

	service.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn paces_outbound_frames_to_stay_under_max_messages_per_max_messages_window() {
	let mut config = base_config();
	config.base.max_messages = 6.0;
	let service = start_service(&config, &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0]);
	flush().await;
	let ws = service.transport.instance(0);
	ws.trigger_open();
	flush().await;

	let first_six = subscribe_frames(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0], "ticker");
	assert_eq!(ws.sent(), first_six);
	tokio::time::sleep(StdDuration::from_millis(50)).await;
	assert_eq!(ws.sent(), first_six);

	service.handle.abort();
}

const TOO_MANY_MESSAGES: &str = r#"{"error":{"code":30009,"message":"Too Many Websocket Messages!"}}"#;
const TOO_MANY_INFLIGHT: &str = r#"{"error":{"code":30010,"message":"Too Many Inflight Messages!"}}"#;

fn without_pings(sent: Vec<String>) -> Vec<String> {
	sent.into_iter().filter(|frame| frame != PING_FRAME).collect()
}

#[tokio::test(start_paused = true)]
async fn subscribes_again_to_unanswered_markets_after_a_rate_limit_error() {
	for error in [TOO_MANY_MESSAGES, TOO_MANY_INFLIGHT] {
		let service = start_service(&base_config(), &[1.0, 2.0, 3.0]);
		flush().await;
		let ws = service.transport.instance(0);
		ws.trigger_open();
		flush().await;
		ws.trigger_message(&ticker_message(1, "BTC"));
		ws.trigger_message(error);
		flush().await;
		ws.clear_sent();

		// Lighter still counts the messages that went over the limit.
		tokio::time::sleep(StdDuration::from_secs(59)).await;
		assert!(ws.sent().is_empty());
		tokio::time::sleep(StdDuration::from_secs(2)).await;
		flush().await;
		assert_eq!(without_pings(ws.sent()), subscribe_frames(&[2.0, 3.0], "ticker"));

		// Rejected again: only the market that is still missing is retried.
		ws.trigger_message(&ticker_message(2, "ETH"));
		ws.trigger_message(error);
		flush().await;
		ws.clear_sent();
		tokio::time::sleep(StdDuration::from_secs(61)).await;
		flush().await;
		let sent = without_pings(ws.sent());
		assert_eq!(sent, subscribe_frames(&[3.0], "ticker"));

		// No further error, no further retry.
		ws.clear_sent();
		tokio::time::sleep(StdDuration::from_secs(600)).await;
		flush().await;
		assert!(without_pings(ws.sent()).is_empty());
		service.handle.abort();
	}
}

#[tokio::test(start_paused = true)]
async fn does_not_subscribe_again_after_other_errors_or_to_removed_markets() {
	let service = start_service(&base_config(), &[1.0, 2.0]);
	flush().await;
	let ws = service.transport.instance(0);
	ws.trigger_open();
	flush().await;
	ws.clear_sent();
	ws.trigger_message(r#"{"error":{"code":30005,"message":"Invalid Channel"}}"#);
	tokio::time::sleep(StdDuration::from_secs(130)).await;
	assert!(without_pings(ws.sent()).is_empty());

	ws.trigger_message(TOO_MANY_MESSAGES);
	service.ws.unsubscribe(&[id(1.0)]);
	flush().await;
	ws.clear_sent();
	tokio::time::sleep(StdDuration::from_secs(61)).await;
	flush().await;
	let sent = without_pings(ws.sent());
	assert_eq!(sent, subscribe_frames(&[2.0], "ticker"));
	service.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn sends_queued_markets_once_before_retrying() {
	let mut config = base_config();
	config.base.max_messages = 2.0;
	let service = start_service(&config, &[1.0, 2.0, 3.0, 4.0, 5.0]);
	flush().await;
	let ws = service.transport.instance(0);
	ws.trigger_open();
	flush().await;
	ws.trigger_message(TOO_MANY_MESSAGES);
	tokio::time::sleep(StdDuration::from_secs(600)).await;
	flush().await;
	let sent = without_pings(ws.sent());
	assert_eq!(sent[..5], subscribe_frames(&[1.0, 2.0, 3.0, 4.0, 5.0], "ticker"));
	assert_eq!(sent[5..], subscribe_frames(&[1.0, 2.0, 3.0, 4.0, 5.0], "ticker"));
	service.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn a_reconnect_replaces_a_pending_retry() {
	let service = start_service_with(&base_config(), &[1.0, 2.0], Duration::millis(10.0), |_| {});
	flush().await;
	let first = service.transport.instance(0);
	first.trigger_open();
	flush().await;
	first.trigger_message(TOO_MANY_MESSAGES);
	first.trigger_close(1006, "", false);
	let second = service.transport.wait_for_socket(1).await;
	second.trigger_open();
	flush().await;
	assert_eq!(second.sent(), subscribe_frames(&[1.0, 2.0], "ticker"));
	second.trigger_message(&ticker_message(1, "BTC"));
	second.trigger_message(&ticker_message(2, "ETH"));
	flush().await;
	second.clear_sent();
	tokio::time::sleep(StdDuration::from_secs(130)).await;
	flush().await;
	assert!(without_pings(second.sent()).is_empty());
	service.handle.abort();
}
