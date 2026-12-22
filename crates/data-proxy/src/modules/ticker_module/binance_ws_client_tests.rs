//! Port of `binance-ws-client.test.ts`.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;
use tokio::sync::oneshot;

use super::binance::{build_stream_name, build_subscribe_frame, build_unsubscribe_frame, create_binance_ws, parse_inbound_frame};
use super::binance_depth::DepthSnapshotFetcher;
use super::test_support::{assert_json_eq, assert_json_matches, fake_deps_spaced, j, ticker_base};
use crate::config::binance_module_config::BinanceModuleConfig;
use crate::js::duration::Duration;
use crate::js::json::{parse, stringify, Value};
use crate::modules::shared::fake_websocket::{flush, FakeTransport};
use crate::modules::shared::price_cache::{create_price_cache, PriceCache, PriceCacheOptions};
use crate::modules::shared::venue_ws::{ErrorCode, StartHandle, VenueParsedInbound, VenueWs};
use crate::services::socket_health::SocketHealthRegistry;

const BTC_BOOK: &str = r#"{"u":400900217,"s":"BTCUSDT","b":"67123.44","B":"1.2","a":"67123.46","A":"0.8"}"#;
const ETH_BOOK: &str = r#"{"u":400900218,"s":"ETHUSDT","b":"3500.10","B":"5.0","a":"3500.20","A":"4.1"}"#;

fn strings(items: &[&str]) -> Vec<String> {
	items.iter().map(|item| item.to_string()).collect()
}

fn envelope(stream: &str, data: &str) -> String {
	format!(r#"{{"stream":{},"data":{data}}}"#, stringify(&Value::from(stream)))
}

/// `parseInboundFrame` result as the TS `{ kind, ... }` object.
fn inbound_value(parsed: Option<VenueParsedInbound<String, Value>>) -> Option<Value> {
	let value = match parsed? {
		VenueParsedInbound::Ping => crate::js_object! { "kind" => "ping" },
		VenueParsedInbound::Pong => crate::js_object! { "kind" => "pong" },
		VenueParsedInbound::Error { code, message } => crate::js_object! {
			"kind" => "error",
			"code" => code.to_value(),
			"message" => message.map_or(Value::Null, |message| Value::from(message.as_str())),
		},
		VenueParsedInbound::Tickers(frames) => {
			let frames = frames
				.into_iter()
				.map(|frame| {
					let mut object = crate::js_object! { "key" => frame.key.as_str(), "frame" => frame.frame };
					if let Some(action) = frame.action {
						object.insert("action", Value::from(action.as_str()));
					}
					Value::object(object)
				})
				.collect();
			crate::js_object! { "kind" => "tickers", "frames" => Value::array(frames) }
		}
	};
	Some(Value::object(value))
}

fn control_params(raw: &str) -> Vec<String> {
	parse(raw)
		.expect("control frame")
		.get("params")
		.and_then(Value::as_array)
		.expect("params")
		.iter()
		.map(|param| param.as_str().expect("param").to_string())
		.collect()
}

fn control_method(raw: &str) -> String {
	parse(raw)
		.expect("control frame")
		.get("method")
		.and_then(Value::as_str)
		.expect("method")
		.to_string()
}

// describe("buildStreamName")

#[test]
fn lowercases_the_symbol_and_appends_the_stream_type() {
	assert_eq!(build_stream_name("BTCUSDT", "bookTicker"), "btcusdt@bookTicker");
	assert_eq!(build_stream_name("ethusdt", "trade"), "ethusdt@trade");
	assert_eq!(build_stream_name("BTCUSDT", "depth@100ms"), "btcusdt@depth@100ms");
	assert_eq!(build_stream_name("BTCUSDT", "depth@1000ms"), "btcusdt@depth@1000ms");
}

// describe("buildSubscribeFrame / buildUnsubscribeFrame")

#[test]
fn produces_the_documented_subscribe_control_frame() {
	assert_json_eq(
		&j(&build_subscribe_frame(&strings(&["btcusdt@bookTicker"]), 1.0)),
		r#"{"method":"SUBSCRIBE","params":["btcusdt@bookTicker"],"id":1}"#,
	);
}

#[test]
fn produces_the_documented_unsubscribe_control_frame() {
	assert_json_eq(
		&j(&build_unsubscribe_frame(&strings(&["btcusdt@bookTicker", "ethusdt@bookTicker"]), 7.0)),
		r#"{"method":"UNSUBSCRIBE","params":["btcusdt@bookTicker","ethusdt@bookTicker"],"id":7}"#,
	);
}

// describe("parseInboundFrame")

#[test]
fn unwraps_a_combined_stream_envelope() {
	let raw = envelope("btcusdt@bookTicker", BTC_BOOK);
	let parsed = inbound_value(parse_inbound_frame(&raw, "bookTicker", None)).expect("parsed");
	assert_json_eq(&parsed, &format!(r#"{{"kind":"tickers","frames":[{{"key":"BTCUSDT","frame":{BTC_BOOK}}}]}}"#));
}

#[test]
fn accepts_a_bare_raw_stream_payload() {
	let parsed = inbound_value(parse_inbound_frame(ETH_BOOK, "bookTicker", None)).expect("parsed");
	assert_json_eq(&parsed, &format!(r#"{{"kind":"tickers","frames":[{{"key":"ETHUSDT","frame":{ETH_BOOK}}}]}}"#));
}

#[test]
fn uppercases_the_symbol_so_cache_keys_stay_consistent() {
	let parsed = inbound_value(parse_inbound_frame(r#"{"s":"btcusdt","b":"1"}"#, "bookTicker", None)).expect("parsed");
	assert_json_matches(&parsed, r#"{"kind":"tickers","frames":[{"key":"BTCUSDT"}]}"#);
}

#[test]
fn returns_null_for_a_control_ack_with_no_symbol() {
	assert!(parse_inbound_frame(r#"{"result":null,"id":1}"#, "bookTicker", None).is_none());
}

#[test]
fn classifies_a_venue_error_frame() {
	let raw = r#"{"error":{"code":3,"msg":"Invalid JSON: key must be a string at line 1 column 2"}}"#;
	match parse_inbound_frame(raw, "bookTicker", None) {
		Some(VenueParsedInbound::Error { code, message }) => {
			assert_eq!(code, ErrorCode::Number(3.0));
			assert_eq!(message.as_deref(), Some("Invalid JSON: key must be a string at line 1 column 2"));
		}
		other => panic!("expected an error frame, got {:?}", inbound_value(other).map(|value| stringify(&value))),
	}
}

#[test]
fn returns_null_for_malformed_json() {
	assert!(parse_inbound_frame("not json", "bookTicker", None).is_none());
}

#[test]
fn returns_null_when_the_payload_has_no_string_symbol() {
	assert!(parse_inbound_frame(r#"{"b":"1","a":"2"}"#, "bookTicker", None).is_none());
}

fn base_config() -> BinanceModuleConfig {
	let mut base = ticker_base("binance", "wss://stream.binance.test/stream");
	base.subscription_symbols = strings(&["BTCUSDT", "ETHUSDT"]);
	BinanceModuleConfig {
		base,
		stream_type: "bookTicker".into(),
		trades_keep_seconds: 60.0,
		max_streams_per_connection: 1024.0,
		subscribe_batch_size: 100.0,
		connection_stagger: Duration::ZERO,
	}
}

type Cache = Arc<PriceCache<String, Value>>;

struct Started {
	cache: Cache,
	ws: Arc<dyn VenueWs<String>>,
	handle: StartHandle,
	transport: Arc<FakeTransport>,
}

fn unused_fetcher() -> DepthSnapshotFetcher {
	Arc::new(|symbol| Box::pin(async move { panic!("unexpected depth snapshot fetch for {symbol}") }))
}

fn start_with(config: &BinanceModuleConfig, pre_subscribed: &[&str], fetcher: DepthSnapshotFetcher) -> Started {
	let (deps, transport) = fake_deps_spaced(Duration::minutes(10.0));
	let cache: Cache = create_price_cache(PriceCacheOptions::default());
	let ws = create_binance_ws(config, cache.clone(), &SocketHealthRegistry::new(), &deps, fetcher);
	ws.subscribe(&strings(pre_subscribed));
	let handle = ws.start();
	Started {
		cache,
		ws,
		handle,
		transport,
	}
}

fn start_service(config: &BinanceModuleConfig, pre_subscribed: &[&str]) -> Started {
	start_with(config, pre_subscribed, unused_fetcher())
}

// describe("createBinanceWS")

#[tokio::test(start_paused = true)]
async fn opens_the_ws_at_the_configured_url_and_batches_the_subscribe_on_open() {
	let config = base_config();
	let started = start_service(&config, &["BTCUSDT", "ETHUSDT"]);
	flush().await;

	assert_eq!(started.transport.len(), 1);
	let ws = started.transport.instance(0);
	assert_eq!(ws.url, "wss://stream.binance.test/stream");

	ws.trigger_open();
	flush().await;

	let sent = ws.sent();
	assert_eq!(sent.len(), 1);
	let frame = j(&sent[0]);
	assert_eq!(control_method(&sent[0]), "SUBSCRIBE");
	assert_eq!(control_params(&sent[0]), strings(&["btcusdt@bookTicker", "ethusdt@bookTicker"]));
	assert!(matches!(frame.get("id"), Some(Value::Number(_))));
	assert!(!started.ws.has_error());

	started.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn writes_inbound_frames_for_desired_symbols_into_the_cache() {
	let config = base_config();
	let started = start_service(&config, &["BTCUSDT", "ETHUSDT"]);
	flush().await;
	let ws = started.transport.instance(0);
	ws.trigger_open();
	flush().await;

	ws.trigger_message(&envelope("btcusdt@bookTicker", BTC_BOOK));
	flush().await;

	let price = started.cache.get_or_wait_price(&"BTCUSDT".to_string()).await.expect("price");
	assert_json_eq(&price, BTC_BOOK);

	started.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn drops_inbound_frames_for_symbols_not_in_the_desired_set() {
	let config = base_config();
	let started = start_service(&config, &["BTCUSDT"]);
	flush().await;
	let ws = started.transport.instance(0);
	ws.trigger_open();
	flush().await;

	ws.trigger_message(&envelope("ethusdt@bookTicker", ETH_BOOK));
	flush().await;

	assert_eq!(started.cache.size(), 0);

	started.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn ignores_control_acks_and_non_json_frames() {
	let config = base_config();
	let started = start_service(&config, &["BTCUSDT", "ETHUSDT"]);
	flush().await;
	let ws = started.transport.instance(0);
	ws.trigger_open();
	flush().await;

	ws.trigger_message(r#"{"result":null,"id":1}"#);
	ws.trigger_message("not json");
	flush().await;

	assert_eq!(started.cache.size(), 0);

	started.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn subscribe_batches_multiple_new_symbols_into_one_frame() {
	let config = base_config();
	let started = start_service(&config, &[]);
	flush().await;
	assert_eq!(started.transport.len(), 0);

	started.ws.subscribe(&strings(&["BTCUSDT", "ETHUSDT", "SOLUSDT"]));
	flush().await;
	let ws = started.transport.instance(0);
	ws.trigger_open();
	flush().await;

	let sent = ws.sent();
	assert_eq!(sent.len(), 1);
	assert_eq!(control_method(&sent[0]), "SUBSCRIBE");
	assert_eq!(
		control_params(&sent[0]),
		strings(&["btcusdt@bookTicker", "ethusdt@bookTicker", "solusdt@bookTicker"])
	);

	started.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn spreads_symbols_over_connections_and_only_flags_the_ones_on_a_dropped_connection() {
	let config = BinanceModuleConfig {
		max_streams_per_connection: 2.0,
		..base_config()
	};
	let started = start_service(&config, &["BTCUSDT", "ETHUSDT", "SOLUSDT"]);
	flush().await;

	assert_eq!(started.transport.len(), 2);
	let first = started.transport.instance(0);
	let second = started.transport.instance(1);
	first.trigger_open();
	second.trigger_open();
	flush().await;
	assert_eq!(control_params(&first.sent()[0]), strings(&["btcusdt@bookTicker", "ethusdt@bookTicker"]));
	assert_eq!(control_params(&second.sent()[0]), strings(&["solusdt@bookTicker"]));

	second.trigger_close(1006, "", false);
	flush().await;

	assert!(started.ws.tracks_key_health(), "keyHasError missing");
	assert!(!started.ws.key_has_error(&"BTCUSDT".to_string()));
	assert!(started.ws.key_has_error(&"SOLUSDT".to_string()));
	assert!(started.ws.has_error());

	started.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn sends_a_subscribe_frame_per_subscribe_batch_size_streams() {
	let config = BinanceModuleConfig {
		subscribe_batch_size: 1.0,
		..base_config()
	};
	let started = start_service(&config, &["BTCUSDT", "ETHUSDT"]);
	flush().await;
	let ws = started.transport.instance(0);
	ws.trigger_open();
	flush().await;

	let params: Vec<Vec<String>> = ws.sent().iter().map(|raw| control_params(raw)).collect();
	assert_eq!(params, vec![strings(&["btcusdt@bookTicker"]), strings(&["ethusdt@bookTicker"])]);

	started.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn unsubscribe_removes_the_symbol_and_sends_an_unsubscribe_frame() {
	let config = base_config();
	let started = start_service(&config, &["BTCUSDT"]);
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
	assert_eq!(control_method(&sent[1]), "UNSUBSCRIBE");
	assert_eq!(control_params(&sent[1]), strings(&["btcusdt@bookTicker"]));

	started.handle.abort();
}

fn depth_update(symbol: &str, first_update_id: f64, u: f64, b: &str, a: &str) -> String {
	let data = format!(
		r#"{{"e":"depthUpdate","s":{},"U":{first_update_id},"u":{u},"b":{b},"a":{a}}}"#,
		stringify(&Value::from(symbol))
	);
	envelope(&format!("{}@depth@100ms", symbol.to_lowercase()), &data)
}

#[derive(Default)]
struct FeedState {
	pending: VecDeque<oneshot::Sender<Value>>,
	queued: VecDeque<Value>,
}

/// Stands in for the mocked `fetch`: each snapshot request waits until a
/// book is delivered; an aborted request drops out of the waiting list.
#[derive(Clone, Default)]
struct SnapshotFeed {
	state: Arc<Mutex<FeedState>>,
	calls: Arc<AtomicUsize>,
}

impl SnapshotFeed {
	fn fetcher(&self) -> DepthSnapshotFetcher {
		let feed = self.clone();
		Arc::new(move |_symbol| {
			let feed = feed.clone();
			Box::pin(async move {
				feed.calls.fetch_add(1, Ordering::SeqCst);
				let receiver = {
					let mut state = feed.state.lock();
					if let Some(book) = state.queued.pop_front() {
						return Ok(book);
					}
					let (sender, receiver) = oneshot::channel();
					state.pending.push_back(sender);
					receiver
				};
				receiver
					.await
					.map_err(|_| "AbortError: The operation was aborted".to_string())
			})
		})
	}

	fn deliver(&self, book: &str) {
		let mut book = j(book);
		let mut state = self.state.lock();
		while let Some(waiter) = state.pending.pop_front() {
			match waiter.send(book) {
				Ok(()) => return,
				Err(returned) => book = returned,
			}
		}
		state.queued.push_back(book);
	}

	fn calls(&self) -> usize {
		self.calls.load(Ordering::SeqCst)
	}
}

fn depth_config() -> BinanceModuleConfig {
	let mut config = BinanceModuleConfig {
		stream_type: "depth@100ms".into(),
		..base_config()
	};
	config.base.subscription_symbols = strings(&["BTCUSDT"]);
	config
}

fn start_depth(feed: &SnapshotFeed) -> Started {
	start_with(&depth_config(), &["BTCUSDT"], feed.fetcher())
}

// describe("createBinanceWS depth")

#[tokio::test(start_paused = true)]
async fn subscribes_to_the_depth_stream_and_waits_to_publish_until_a_diff_bridges_the_snapshot() {
	let feed = SnapshotFeed::default();
	let started = start_depth(&feed);
	let btc = "BTCUSDT".to_string();
	flush().await;
	let ws = started.transport.instance(0);
	ws.trigger_open();
	flush().await;

	assert_eq!(control_params(&ws.sent()[0]), strings(&["btcusdt@depth@100ms"]));
	assert_eq!(feed.calls(), 1);
	assert_eq!(started.cache.size(), 0);

	ws.trigger_message(&depth_update("BTCUSDT", 101.0, 102.0, r#"[["1","0"],["3","1"]]"#, "[]"));
	flush().await;
	assert_eq!(started.cache.size(), 0);

	feed.deliver(r#"{"lastUpdateId":100,"bids":[["1","5"],["3","1"]],"asks":[["2","5"]]}"#);
	flush().await;

	assert_json_eq(
		&started.cache.get_or_wait_price(&btc).await.expect("price"),
		r#"{"s":"BTCUSDT","lastUpdateId":102,"bids":[["3","1"]],"asks":[["2","5"]]}"#,
	);

	ws.trigger_message(&depth_update("BTCUSDT", 103.0, 103.0, "[]", r#"[["2","9"]]"#));
	flush().await;
	assert_eq!(feed.calls(), 1);
	assert_json_eq(
		&started.cache.get_or_wait_price(&btc).await.expect("price"),
		r#"{"s":"BTCUSDT","lastUpdateId":103,"bids":[["3","1"]],"asks":[["2","9"]]}"#,
	);

	started.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn refetches_the_snapshot_after_a_sequence_gap_and_keeps_the_gapped_diff() {
	let feed = SnapshotFeed::default();
	let started = start_depth(&feed);
	let btc = "BTCUSDT".to_string();
	flush().await;
	let ws = started.transport.instance(0);
	ws.trigger_open();
	flush().await;

	feed.deliver(r#"{"lastUpdateId":100,"bids":[["1","5"]],"asks":[]}"#);
	flush().await;
	ws.trigger_message(&depth_update("BTCUSDT", 101.0, 101.0, r#"[["1","8"]]"#, "[]"));
	flush().await;
	assert_json_matches(&started.cache.get_cached(&btc).expect("cached"), r#"{"lastUpdateId":101}"#);

	ws.trigger_message(&depth_update("BTCUSDT", 110.0, 111.0, r#"[["8","1"]]"#, "[]"));
	flush().await;
	assert!(started.cache.get_cached(&btc).is_none());
	assert_eq!(feed.calls(), 2);

	feed.deliver(r#"{"lastUpdateId":109,"bids":[["1","8"]],"asks":[]}"#);
	flush().await;
	assert_json_eq(
		&started.cache.get_or_wait_price(&btc).await.expect("price"),
		r#"{"s":"BTCUSDT","lastUpdateId":111,"bids":[["8","1"],["1","8"]],"asks":[]}"#,
	);

	started.handle.abort();
}

#[tokio::test(start_paused = true)]
async fn drops_a_snapshot_that_arrives_after_unsubscribe() {
	let feed = SnapshotFeed::default();
	let started = start_depth(&feed);
	flush().await;
	let ws = started.transport.instance(0);
	ws.trigger_open();
	flush().await;
	assert_eq!(feed.calls(), 1);

	started.ws.unsubscribe(&strings(&["BTCUSDT"]));
	flush().await;
	feed.deliver(r#"{"lastUpdateId":100,"bids":[["1","5"]],"asks":[]}"#);
	flush().await;
	ws.trigger_message(&depth_update("BTCUSDT", 101.0, 101.0, r#"[["1","8"]]"#, "[]"));
	flush().await;

	assert_eq!(started.cache.size(), 0);

	started.handle.abort();
}
