//! Port of `ws-client.test.ts`.

use std::sync::Arc;

use super::hydromancer::trades_cache_apply;
use super::test_support::base_config;
use super::ws_client::{
	build_subscribe_frame, build_unsubscribe_frame, create_hydromancer_ws, parse_inbound_frame, CreateHydromancerWsOptions,
	HydromancerChannel, HydromancerWs, ParsedInboundFrame,
};
use crate::config::hydromancer_module_config::HydromancerModuleConfig;
use crate::js::duration::Duration;
use crate::js::json::{stringify, Value};
use crate::modules::shared::fake_websocket::{flush, FakeTransport};
use crate::modules::shared::freshness_cache::FreshnessCache;
use crate::modules::shared::now_millis;
use crate::modules::shared::price_cache::{create_price_cache, PriceCache, PriceCacheOptions};
use crate::modules::shared::venue_ws::{ReconnectSchedule, StartHandle};
use crate::modules::ticker_module::test_support::{assert_json_eq, j, json_eq};
use crate::services::socket_health::{self, SocketHealthRegistry, StaleSocket, WS_DISCONNECT_GRACE_MS};

use HydromancerChannel::{ActiveAssetCtx, L2Book, Trades};

const VALID_CTX: &str = r#"{"oraclePx":"1","markPx":"2","midPx":"3","impactPxs":["4","5"],"openInterest":"6"}"#;
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

fn json(raw: &str) -> Value {
	j(raw)
}

/// `parseInboundFrame` result as the TS `{ kind, ... }` object.
fn parsed(raw: &str) -> Option<Value> {
	let frame = parse_inbound_frame(raw)?;
	let value = match frame {
		ParsedInboundFrame::ActiveAssetCtx { coin, ctx } => {
			crate::js_object! { "kind" => "activeAssetCtx", "coin" => coin.as_str(), "ctx" => ctx }
		}
		ParsedInboundFrame::L2Book { snapshot } => crate::js_object! { "kind" => "l2Book", "snapshot" => snapshot },
		ParsedInboundFrame::Trades { trades } => crate::js_object! { "kind" => "trades", "trades" => Value::array(trades) },
	};
	Some(Value::object(value))
}

#[track_caller]
fn assert_parsed(raw: &str, expected: &str) {
	let actual = parsed(raw).unwrap_or_else(|| panic!("frame did not parse: {raw}"));
	assert_json_eq(&actual, expected);
}

// describe("buildSubscribeFrame / buildUnsubscribeFrame")

#[test]
fn produces_the_documented_active_asset_ctx_subscribe_shape() {
	assert_json_eq(
		&json(&build_subscribe_frame(ActiveAssetCtx, "BTC", None)),
		r#"{"method":"subscribe","subscription":{"type":"activeAssetCtx","coin":"BTC"}}"#,
	);
}

#[test]
fn produces_the_documented_active_asset_ctx_unsubscribe_shape() {
	assert_json_eq(
		&json(&build_unsubscribe_frame(ActiveAssetCtx, "ETH")),
		r#"{"method":"unsubscribe","subscription":{"type":"activeAssetCtx","coin":"ETH"}}"#,
	);
}

#[test]
fn produces_the_documented_l2_book_subscribe_shape() {
	assert_json_eq(
		&json(&build_subscribe_frame(L2Book, "BTC", None)),
		r#"{"method":"subscribe","subscription":{"type":"l2Book","coin":"BTC"}}"#,
	);
}

#[test]
fn produces_the_documented_trades_subscribe_shape() {
	assert_json_eq(
		&json(&build_subscribe_frame(Trades, "BTC", None)),
		r#"{"method":"subscribe","subscription":{"type":"trades","coin":"BTC"}}"#,
	);
}

#[test]
fn produces_the_documented_trades_unsubscribe_shape() {
	assert_json_eq(
		&json(&build_unsubscribe_frame(Trades, "ETH")),
		r#"{"method":"unsubscribe","subscription":{"type":"trades","coin":"ETH"}}"#,
	);
}

#[test]
fn serialises_frames_byte_for_byte_with_n_sig_figs_last() {
	assert_eq!(
		build_subscribe_frame(L2Book, "BTC", Some(5.0)),
		r#"{"method":"subscribe","subscription":{"type":"l2Book","coin":"BTC","nSigFigs":5}}"#
	);
	assert_eq!(
		build_unsubscribe_frame(ActiveAssetCtx, "BTC"),
		r#"{"method":"unsubscribe","subscription":{"type":"activeAssetCtx","coin":"BTC"}}"#
	);
}

// describe("parseInboundFrame")

#[test]
fn extracts_coin_ctx_from_a_valid_active_asset_ctx_frame() {
	let frame = format!(r#"{{"channel":"activeAssetCtx","seq":1,"cursor":"x","data":{{"coin":"ETH","ctx":{VALID_CTX}}}}}"#);
	assert_parsed(&frame, &format!(r#"{{"kind":"activeAssetCtx","coin":"ETH","ctx":{VALID_CTX}}}"#));
}

#[test]
fn returns_null_for_a_non_active_asset_ctx_channel() {
	assert!(parsed(r#"{"channel":"pong"}"#).is_none());
}

#[test]
fn returns_null_for_malformed_json() {
	assert!(parsed("not json").is_none());
}

#[test]
fn returns_null_when_data_is_missing() {
	assert!(parsed(r#"{"channel":"activeAssetCtx"}"#).is_none());
}

#[test]
fn returns_null_when_ctx_fields_have_the_wrong_types() {
	assert!(parsed(r#"{"channel":"activeAssetCtx","data":{"coin":"BTC","ctx":{"oraclePx":123}}}"#).is_none());
}

#[test]
fn accepts_null_open_interest_testnet_returns_it() {
	let ctx = r#"{"oraclePx":"1","markPx":"2","midPx":"3","impactPxs":["4","5"],"openInterest":null}"#;
	let frame = format!(r#"{{"channel":"activeAssetCtx","data":{{"coin":"BTC","ctx":{ctx}}}}}"#);
	assert_parsed(&frame, &format!(r#"{{"kind":"activeAssetCtx","coin":"BTC","ctx":{ctx}}}"#));
}

#[test]
fn accepts_null_mid_px_and_impact_pxs_some_non_perp_assets_return_them() {
	let ctx = r#"{"oraclePx":"151.81","markPx":"374.5","midPx":null,"impactPxs":null,"openInterest":null}"#;
	let frame = format!(r#"{{"channel":"activeAssetCtx","data":{{"coin":"bmx:TSLA","ctx":{ctx}}}}}"#);
	assert_parsed(&frame, &format!(r#"{{"kind":"activeAssetCtx","coin":"bmx:TSLA","ctx":{ctx}}}"#));
}

#[test]
fn extracts_an_l2_book_snapshot_from_a_valid_l2_book_frame() {
	let snapshot = r#"{"coin":"BTC","levels":[[{"px":"100","sz":"1","n":1}],[{"px":"101","sz":"2","n":2}]],"time":1700000000000}"#;
	assert_parsed(
		&format!(r#"{{"channel":"l2Book","data":{snapshot}}}"#),
		&format!(r#"{{"kind":"l2Book","snapshot":{snapshot}}}"#),
	);
}

#[test]
fn returns_null_for_an_l2_book_frame_missing_required_fields() {
	assert!(parsed(r#"{"channel":"l2Book","data":{"coin":"BTC","levels":[[]]}}"#).is_none());
}

#[test]
fn extracts_trades_from_a_valid_trades_frame() {
	let trades = r#"[{"coin":"BTC","side":"B","px":"62541.0","sz":"0.0006","hash":"0xabc","time":1782203279565,"tid":414334974001319,"users":["0xf83fc34248744a304872e1ed40b9b10f54a64f6f","0x2ca4927174ba283d8a57f60ef3589844035a2930"]}]"#;
	let frame = format!(r#"{{"type":"trades","channel":"trades","seq":1,"cursor":"500:1704067200000:0","trades":{trades}}}"#);
	assert_parsed(&frame, &format!(r#"{{"kind":"trades","trades":{trades}}}"#));
}

#[test]
fn returns_null_for_a_trades_frame_with_a_malformed_trade() {
	assert!(parsed(r#"{"channel":"trades","trades":[{"coin":"BTC","side":"B","px":"1"}]}"#).is_none());
}

#[test]
fn projects_frames_to_schema_key_order_and_drops_unknown_keys() {
	let Some(ParsedInboundFrame::ActiveAssetCtx { ctx, .. }) = parse_inbound_frame(
		r#"{"channel":"activeAssetCtx","data":{"ctx":{"openInterest":"6","extra":1,"impactPxs":["4","5"],"midPx":"3","markPx":"2","oraclePx":"1"},"coin":"BTC"}}"#,
	) else {
		panic!("expected an activeAssetCtx frame");
	};
	assert_eq!(stringify(&ctx), VALID_CTX);

	let Some(ParsedInboundFrame::L2Book { snapshot }) = parse_inbound_frame(
		r#"{"channel":"l2Book","data":{"time":1,"x":0,"levels":[[{"n":1,"sz":"1","px":"100","y":0}],[],[]],"coin":"BTC"}}"#,
	) else {
		panic!("expected an l2Book frame");
	};
	assert_eq!(stringify(&snapshot), r#"{"coin":"BTC","levels":[[{"px":"100","sz":"1","n":1}],[]],"time":1}"#);

	let Some(ParsedInboundFrame::Trades { trades }) = parse_inbound_frame(
		r#"{"channel":"trades","trades":[{"users":["a","b"],"tid":2,"time":1,"hash":"h","sz":"1","px":"2","side":"A","coin":"ETH","z":1}]}"#,
	) else {
		panic!("expected a trades frame");
	};
	assert_eq!(
		stringify(&Value::array(trades)),
		r#"[{"coin":"ETH","side":"A","px":"2","sz":"1","hash":"h","time":1,"tid":2,"users":["a","b"]}]"#
	);
}

// describe("createHydromancerWS")

fn ws_base_config() -> HydromancerModuleConfig {
	HydromancerModuleConfig {
		subscription_coins: vec!["BTC".into(), "ETH".into()],
		..base_config("wss://wsclient.test/ws")
	}
}

struct Service {
	cache: Arc<FreshnessCache<String, Value>>,
	book_cache: Arc<PriceCache<String, Value>>,
	trades_cache: Arc<PriceCache<String, Value>>,
	ws: Arc<HydromancerWs>,
	handle: StartHandle,
	transport: Arc<FakeTransport>,
}

impl Drop for Service {
	fn drop(&mut self) {
		self.handle.abort();
	}
}

/// `startService(config, preSubscribed, options, health)`.
fn start_service(
	config: &HydromancerModuleConfig,
	pre_subscribed: &[&str],
	reconnect_schedule: Option<ReconnectSchedule>,
	health: Option<&SocketHealthRegistry>,
) -> Service {
	let transport = FakeTransport::new();
	let cache = Arc::new(FreshnessCache::new());
	let book_cache = create_price_cache(PriceCacheOptions::default());
	let trades_cache = create_price_cache(PriceCacheOptions {
		apply: Some(trades_cache_apply(config.trades_keep_seconds * 1000.0)),
		..Default::default()
	});
	let default_health = SocketHealthRegistry::new();
	let ws = create_hydromancer_ws(
		config,
		cache.clone(),
		book_cache.clone(),
		trades_cache.clone(),
		health.unwrap_or(&default_health),
		CreateHydromancerWsOptions {
			reconnect_schedule: Some(
				reconnect_schedule.unwrap_or(ReconnectSchedule::Spaced(Duration::minutes(10.0))),
			),
			transport: transport.clone(),
		},
	);
	for coin in pre_subscribed {
		ws.subscribe(ActiveAssetCtx, coin);
	}
	let handle = ws.start();
	Service {
		cache,
		book_cache,
		trades_cache,
		ws,
		handle,
		transport,
	}
}

fn fast_schedule() -> Option<ReconnectSchedule> {
	Some(ReconnectSchedule::Spaced(Duration::millis(10.0)))
}

fn sub(channel: HydromancerChannel, coin: &str) -> String {
	build_subscribe_frame(channel, coin, None)
}

fn trade(coin: &str, side: &str, tid: f64, time: f64) -> Value {
	j(&format!(
		r#"{{"coin":"{coin}","side":"{side}","px":"100","sz":"1","hash":"0x1","time":{time},"tid":{tid},"users":["0xbuyer","0xseller"]}}"#
	))
}

fn trades_frame(trades: &[&Value]) -> String {
	format!(
		r#"{{"channel":"trades","trades":{}}}"#,
		stringify(&Value::array(trades.iter().map(|trade| (*trade).clone()).collect()))
	)
}

#[track_caller]
fn assert_values(actual: &Value, expected: &[&Value]) {
	let expected = Value::array(expected.iter().map(|value| (*value).clone()).collect());
	assert!(
		json_eq(actual, &expected),
		"JSON mismatch\n  actual: {}\nexpected: {}",
		stringify(actual),
		stringify(&expected)
	);
}

#[tokio::test(start_paused = true)]
async fn opens_the_ws_with_the_token_query_and_sends_subscribe_frames_on_open() {
	let config = ws_base_config();
	let service = start_service(&config, &["BTC", "ETH"], None, None);
	let ws = service.transport.wait_for_socket(0).await;

	assert_eq!(service.transport.len(), 1);
	assert_eq!(ws.url, "wss://wsclient.test/ws?token=test-api-key");

	ws.trigger_open();
	flush().await;

	assert_eq!(ws.sent(), vec![sub(ActiveAssetCtx, "BTC"), sub(ActiveAssetCtx, "ETH")]);
	assert!(!service.ws.has_error());
}

#[tokio::test(start_paused = true)]
async fn percent_encodes_the_api_key_in_the_token_query() {
	let config = HydromancerModuleConfig {
		hydromancer_api_key: "a b/c?d&é".into(),
		..ws_base_config()
	};
	let service = start_service(&config, &[], None, None);
	let ws = service.transport.wait_for_socket(0).await;
	assert_eq!(ws.url, "wss://wsclient.test/ws?token=a%20b%2Fc%3Fd%26%C3%A9");
}

#[tokio::test(start_paused = true)]
async fn writes_inbound_frames_for_desired_coins_into_the_cache() {
	let config = ws_base_config();
	let service = start_service(&config, &["BTC", "ETH"], None, None);
	let ws = service.transport.wait_for_socket(0).await;
	ws.trigger_open();

	ws.trigger_message(&format!(r#"{{"channel":"activeAssetCtx","seq":1,"data":{{"coin":"BTC","ctx":{VALID_CTX}}}}}"#));

	let entry = service.cache.get(&"BTC".to_string(), MAX_SAFE_INTEGER, now_millis());
	assert_json_eq(&entry.expect("BTC is cached"), VALID_CTX);
}

#[tokio::test(start_paused = true)]
async fn drops_inbound_frames_for_coins_not_in_the_desired_set() {
	let config = ws_base_config();
	let service = start_service(&config, &["BTC"], None, None);
	let ws = service.transport.wait_for_socket(0).await;
	ws.trigger_open();

	ws.trigger_message(&format!(r#"{{"channel":"activeAssetCtx","seq":1,"data":{{"coin":"ETH","ctx":{VALID_CTX}}}}}"#));

	assert!(service.cache.get(&"ETH".to_string(), MAX_SAFE_INTEGER, now_millis()).is_none());
}

#[tokio::test(start_paused = true)]
async fn routes_l2_book_frames_to_the_book_cache_and_leaves_the_asset_cache_untouched() {
	let config = ws_base_config();
	let service = start_service(&config, &[], None, None);
	let ws = service.transport.wait_for_socket(0).await;
	ws.trigger_open();

	service.ws.subscribe(L2Book, "BTC");

	let snapshot = r#"{"coin":"BTC","levels":[[{"px":"100","sz":"1","n":1}],[{"px":"101","sz":"2","n":2}]],"time":1700000000000}"#;
	ws.trigger_message(&format!(r#"{{"channel":"l2Book","data":{snapshot}}}"#));

	let from_book = service.book_cache.get_or_wait_price(&"BTC".to_string()).await;
	assert_json_eq(&from_book.expect("BTC snapshot"), snapshot);

	assert!(service.cache.get(&"BTC".to_string(), MAX_SAFE_INTEGER, now_millis()).is_none());
}

#[tokio::test(start_paused = true)]
async fn routes_trades_frames_to_the_trades_cache_split_by_coin() {
	let now = now_millis();
	let btc = trade("BTC", "B", 1.0, now);
	let eth = trade("ETH", "B", 2.0, now);
	let btc_next = trade("BTC", "B", 3.0, now + 1.0);

	let config = ws_base_config();
	let service = start_service(&config, &[], None, None);
	let ws = service.transport.wait_for_socket(0).await;
	ws.trigger_open();

	service.ws.subscribe(Trades, "BTC");

	ws.trigger_message(&trades_frame(&[&btc, &eth]));
	ws.trigger_message(&trades_frame(&[&btc_next]));

	let cached = service.trades_cache.get_or_wait_price(&"BTC".to_string()).await.unwrap();
	assert_values(&cached, &[&btc, &btc_next]);
	assert_eq!(service.trades_cache.size(), 1);
	assert_eq!(service.book_cache.size(), 0);
}

#[tokio::test(start_paused = true)]
async fn drops_trades_executed_outside_trades_keep_seconds_regardless_of_order() {
	let now = now_millis();
	let fresh = trade("BTC", "A", 1.0, now - 1_000.0);
	let stale = trade("BTC", "A", 2.0, now - 120_000.0);
	let fresh_later = trade("BTC", "A", 3.0, now - 500.0);

	let config = HydromancerModuleConfig {
		trades_keep_seconds: 60.0,
		..ws_base_config()
	};
	let service = start_service(&config, &[], None, None);
	let ws = service.transport.wait_for_socket(0).await;
	ws.trigger_open();
	service.ws.subscribe(Trades, "BTC");

	ws.trigger_message(&trades_frame(&[&stale, &fresh]));
	ws.trigger_message(&trades_frame(&[&fresh_later, &stale]));

	let cached = service.trades_cache.get_or_wait_price(&"BTC".to_string()).await.unwrap();
	assert_values(&cached, &[&fresh, &fresh_later]);
}

#[tokio::test(start_paused = true)]
async fn marks_has_error_after_the_socket_closes() {
	let config = ws_base_config();
	let service = start_service(&config, &["BTC", "ETH"], None, None);
	let ws = service.transport.wait_for_socket(0).await;
	ws.trigger_open();
	assert!(!service.ws.has_error());

	ws.trigger_close(1000, "", true);
	flush().await;

	assert!(service.ws.has_error());
}

#[tokio::test(start_paused = true)]
async fn ignores_frames_whose_channel_is_not_active_asset_ctx() {
	let config = ws_base_config();
	let service = start_service(&config, &["BTC", "ETH"], None, None);
	let ws = service.transport.wait_for_socket(0).await;
	ws.trigger_open();

	ws.trigger_message(r#"{"channel":"pong"}"#);
	ws.trigger_message("not json");

	assert!(service.cache.get(&"BTC".to_string(), MAX_SAFE_INTEGER, now_millis()).is_none());
}

#[tokio::test(start_paused = true)]
async fn subscribe_is_idempotent_a_duplicate_call_sends_no_extra_frame() {
	let config = ws_base_config();
	let service = start_service(&config, &["BTC"], None, None);
	let ws = service.transport.wait_for_socket(0).await;
	ws.trigger_open();
	assert_eq!(ws.sent(), vec![sub(ActiveAssetCtx, "BTC")]);

	service.ws.subscribe(ActiveAssetCtx, "BTC");
	service.ws.subscribe(ActiveAssetCtx, "BTC");

	assert_eq!(ws.sent(), vec![sub(ActiveAssetCtx, "BTC")]);
}

#[tokio::test(start_paused = true)]
async fn unsubscribe_is_idempotent_a_call_for_an_unknown_coin_sends_no_frame() {
	let config = ws_base_config();
	let service = start_service(&config, &["BTC"], None, None);
	let ws = service.transport.wait_for_socket(0).await;
	ws.trigger_open();

	service.ws.unsubscribe(ActiveAssetCtx, "ETH");
	assert_eq!(ws.sent(), vec![sub(ActiveAssetCtx, "BTC")]);

	service.ws.unsubscribe(ActiveAssetCtx, "BTC");
	let expected = vec![sub(ActiveAssetCtx, "BTC"), build_unsubscribe_frame(ActiveAssetCtx, "BTC")];
	assert_eq!(ws.sent(), expected);

	service.ws.unsubscribe(ActiveAssetCtx, "BTC");
	assert_eq!(ws.sent(), expected);
}

#[tokio::test(start_paused = true)]
async fn reconnects_after_a_close_producing_a_second_web_socket_instance() {
	let config = ws_base_config();
	let service = start_service(&config, &["BTC", "ETH"], fast_schedule(), None);
	let ws1 = service.transport.wait_for_socket(0).await;

	assert_eq!(service.transport.len(), 1);
	ws1.trigger_open();

	ws1.trigger_close(1000, "", true);
	flush().await;
	tokio::time::sleep(std::time::Duration::from_millis(10)).await;
	let ws2 = service.transport.wait_for_socket(1).await;

	assert!(service.transport.len() >= 2);
	assert!(!Arc::ptr_eq(&ws1, &ws2));

	ws2.trigger_open();
	assert!(!service.ws.has_error());
}

#[tokio::test(start_paused = true)]
async fn reports_the_socket_to_health_only_after_it_stays_down_for_the_grace() {
	let registry = SocketHealthRegistry::new();
	let config = ws_base_config();
	let service = start_service(&config, &["BTC", "ETH"], fast_schedule(), Some(&registry));
	let stale_in_a_minute = || registry.stale_sockets(socket_health::now_millis() + 60_000.0, WS_DISCONNECT_GRACE_MS);
	let ws1 = service.transport.wait_for_socket(0).await;

	ws1.trigger_open();
	flush().await;
	assert_eq!(stale_in_a_minute(), vec![]);

	ws1.trigger_close(1000, "", true);
	flush().await;
	let stale = stale_in_a_minute();
	assert_eq!(stale.len(), 1);
	let StaleSocket { module, venue, .. } = &stale[0];
	assert_eq!((module.as_str(), venue.as_str()), ("hydromancer", "hydromancer"));

	tokio::time::sleep(std::time::Duration::from_millis(10)).await;
	service.transport.wait_for_socket(1).await.trigger_open();
	flush().await;
	assert_eq!(stale_in_a_minute(), vec![]);
}

#[tokio::test(start_paused = true)]
async fn re_subscribes_every_desired_coin_after_reconnect() {
	let config = ws_base_config();
	let service = start_service(&config, &["BTC", "ETH"], fast_schedule(), None);
	let ws1 = service.transport.wait_for_socket(0).await;

	ws1.trigger_open();
	assert_eq!(ws1.sent(), vec![sub(ActiveAssetCtx, "BTC"), sub(ActiveAssetCtx, "ETH")]);

	ws1.trigger_close(1000, "", true);
	flush().await;
	tokio::time::sleep(std::time::Duration::from_millis(10)).await;
	let ws2 = service.transport.wait_for_socket(1).await;

	ws2.trigger_open();
	assert_eq!(ws2.sent(), vec![sub(ActiveAssetCtx, "BTC"), sub(ActiveAssetCtx, "ETH")]);
}

#[tokio::test(start_paused = true)]
async fn re_subscribes_every_channel_with_n_sig_figs_for_l2_book_after_reconnect() {
	let config = HydromancerModuleConfig {
		l2_book_n_sig_figs: Some(5.0),
		..ws_base_config()
	};
	let service = start_service(&config, &["BTC"], fast_schedule(), None);
	service.ws.subscribe(L2Book, "ETH");
	service.ws.subscribe(Trades, "SOL");
	let ws1 = service.transport.wait_for_socket(0).await;
	ws1.trigger_close(1006, "", false);
	flush().await;
	tokio::time::sleep(std::time::Duration::from_millis(10)).await;
	let ws2 = service.transport.wait_for_socket(1).await;

	ws2.trigger_open();
	assert_eq!(
		ws2.sent(),
		vec![
			sub(ActiveAssetCtx, "BTC"),
			build_subscribe_frame(L2Book, "ETH", Some(5.0)),
			sub(Trades, "SOL"),
		]
	);
}

#[tokio::test(start_paused = true)]
async fn recovers_from_a_send_error_by_closing_the_socket_and_reconnecting() {
	let config = ws_base_config();
	let service = start_service(&config, &["BTC"], fast_schedule(), None);
	// First instance throws on send; second instance accepts normally.
	service.transport.set_send_impl(|instance, data| {
		if instance.index == 0 {
			return Err("send-blew-up".into());
		}
		instance.push_sent(data);
		Ok(())
	});
	let ws1 = service.transport.wait_for_socket(0).await;

	ws1.trigger_open();
	flush().await;
	tokio::time::sleep(std::time::Duration::from_millis(10)).await;
	let ws2 = service.transport.wait_for_socket(1).await;

	assert!(service.transport.len() >= 2);
	ws2.trigger_open();

	assert_eq!(ws2.sent(), vec![sub(ActiveAssetCtx, "BTC")]);
	assert!(!service.ws.has_error());
}
