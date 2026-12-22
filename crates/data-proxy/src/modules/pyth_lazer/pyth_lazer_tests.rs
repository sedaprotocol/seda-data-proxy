//! `pyth-lazer.test.ts`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::future::BoxFuture;
use parking_lot::Mutex;
use tokio::task::JoinHandle;

use super::errors::{pyth_lazer_error_message, redact_pyth_lazer_secrets, LazerError};
use super::pyth_lazer::{
	channel_from_subscription_key, lag_ms_from_timestamp_us, price_feed_subscription_key, pyth_lazer_module_service,
	LazerClient, PythLazerModule,
};
use super::sdk::client::PythLazerClientConfig;
use super::sdk::websocket_pool::{ConnectionListener, Listener, MessageListener};
use crate::config::config_parser::{Route, RouteKind};
use crate::config::pyth_lazer_module_config::{
	pyth_lazer_module_config_schema, pyth_lazer_module_route_schema, PythLazerModuleConfig,
};
use crate::config::route_config::RouteBase;
use crate::constants::HAS_PRICE_KEY;
use crate::js::json::{stringify, Object, Value};
use crate::js::schema::safe_parse;
use crate::modules::module::{ModuleHandlers, ModuleRequest, ModuleResponse};
use crate::modules::shared::fake_websocket::flush;
use crate::modules::ticker_module::test_support::{assert_json_eq, j};
use crate::services::socket_health::SocketHealthRegistry;
use crate::utils::match_route_path::Params;

type GetSymbols = Arc<dyn Fn(String) -> BoxFuture<'static, Result<Value, String>> + Send + Sync>;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct SubscribeCall {
	pub subscription_id: u64,
	pub channel: String,
	pub price_feed_ids: Vec<u32>,
}

/// `makeFakeLazerClient(options)`.
#[derive(Default)]
pub(super) struct FakeLazerClient {
	/// Push a price for every feed id as soon as it is subscribed.
	auto_deliver: bool,
	pub subscribe_calls: Mutex<Vec<SubscribeCall>>,
	pub unsubscribe_calls: Mutex<Vec<u64>>,
	message_listener: Mutex<Option<MessageListener>>,
	get_symbols: Mutex<Option<GetSymbols>>,
	pub client_config: Mutex<Option<PythLazerClientConfig>>,
}

impl FakeLazerClient {
	pub fn new() -> Arc<FakeLazerClient> {
		Arc::new(FakeLazerClient::default())
	}

	pub fn auto_delivering() -> Arc<FakeLazerClient> {
		Arc::new(FakeLazerClient {
			auto_deliver: true,
			..FakeLazerClient::default()
		})
	}

	pub fn set_get_symbols(&self, get_symbols: GetSymbols) {
		*self.get_symbols.lock() = Some(get_symbols);
	}

	pub fn emit_json(&self, value: Value) {
		let listener = self.message_listener.lock().clone();
		if let Some(listener) = listener {
			listener(&value).expect("message listener failed");
		}
	}

	pub fn deliver_tick(&self, subscription_id: u64, price_feed_ids: &[u32], timestamp_us: &str) {
		let price_feeds: Vec<String> = price_feed_ids
			.iter()
			.map(|id| format!(r#"{{"priceFeedId":{id},"price":"{}"}}"#, id * 100))
			.collect();
		self.emit_json(j(&format!(
			r#"{{"type":"streamUpdated","subscriptionId":{subscription_id},"parsed":{{"timestampUs":"{timestamp_us}","priceFeeds":[{}]}}}}"#,
			price_feeds.join(",")
		)));
	}

	pub fn deliver_parsed(&self, subscription_id: u64, timestamp_us: &str, price_feeds: &str) {
		self.emit_json(j(&format!(
			r#"{{"type":"streamUpdated","subscriptionId":{subscription_id},"parsed":{{"timestampUs":"{timestamp_us}","priceFeeds":{price_feeds}}}}}"#
		)));
	}

	pub fn ack(&self, subscription_id: u64) {
		self.emit_json(j(&format!(r#"{{"type":"subscribed","subscriptionId":{subscription_id}}}"#)));
	}

	pub fn ack_with_invalid_ignored(&self, subscription_id: u64) {
		self.emit_json(j(&format!(
			r#"{{"type":"subscribedWithInvalidFeedIdsIgnored","subscriptionId":{subscription_id},"subscribedFeedIds":[],"ignoredInvalidFeedIds":[]}}"#
		)));
	}

	pub fn ack_error(&self, subscription_id: u64) {
		self.emit_json(j(&format!(
			r#"{{"type":"subscriptionError","subscriptionId":{subscription_id},"error":"rejected"}}"#
		)));
	}

	pub fn calls(&self) -> Vec<SubscribeCall> {
		self.subscribe_calls.lock().clone()
	}

	pub fn call(&self, index: usize) -> SubscribeCall {
		self.subscribe_calls.lock()[index].clone()
	}

	pub fn unsubscribes(&self) -> Vec<u64> {
		self.unsubscribe_calls.lock().clone()
	}

	pub fn channel_id(&self, channel: &str) -> Option<u64> {
		self.calls().into_iter().find(|call| call.channel == channel).map(|call| call.subscription_id)
	}
}

#[async_trait]
impl LazerClient for FakeLazerClient {
	fn subscribe(&self, request: &Value) {
		if request.get("type").and_then(Value::as_str) != Some("subscribe") {
			return;
		}
		let price_feed_ids: Vec<u32> = request
			.get("priceFeedIds")
			.and_then(Value::as_array)
			.map(|ids| ids.iter().filter_map(Value::as_f64).map(|id| id as u32).collect())
			.unwrap_or_default();
		let subscription_id = request.get("subscriptionId").and_then(Value::as_f64).unwrap() as u64;
		self.subscribe_calls.lock().push(SubscribeCall {
			subscription_id,
			channel: request.get("channel").and_then(Value::as_str).unwrap().to_string(),
			price_feed_ids: price_feed_ids.clone(),
		});
		if self.auto_deliver {
			self.deliver_tick(subscription_id, &price_feed_ids, "0");
		}
	}

	fn unsubscribe(&self, subscription_id: f64) {
		self.unsubscribe_calls.lock().push(subscription_id as u64);
	}

	async fn get_symbols(&self, query: &str) -> Result<Value, String> {
		let custom = self.get_symbols.lock().clone();
		if let Some(get_symbols) = custom {
			return get_symbols(query.to_string()).await;
		}
		let symbols = [("Crypto.BTC/USD", 1.0)];
		Ok(Value::array(
			symbols
				.iter()
				.filter(|(symbol, _)| *symbol == query)
				.map(|(symbol, id)| {
					let mut entry = Object::new();
					entry.insert("symbol", Value::from(*symbol));
					entry.insert("pyth_lazer_id", Value::Number(*id));
					Value::object(entry)
				})
				.collect(),
		))
	}

	fn add_message_listener(&self, handler: MessageListener) {
		*self.message_listener.lock() = Some(handler);
	}

	fn add_all_connections_down_listener(&self, _handler: Listener) {}

	fn add_connection_restored_listener(&self, _handler: Listener) {}

	fn add_connection_timeout_listener(&self, _handler: ConnectionListener) {}
}

/// `makeConfig(overrides)`: `overrides` is a JSON object merged over the base config.
pub(super) fn make_config(overrides: &str) -> PythLazerModuleConfig {
	let mut input = j(r#"{
		"name": "pyth",
		"type": "pyth-lazer",
		"priceFeedIds": [{ "name": "BTC/USD", "id": 1 }],
		"pythLazerApiKeyEnvKey": "PYTH_LAZER_API_KEY"
	}"#)
	.as_object()
	.unwrap()
	.clone();
	for (key, value) in j(overrides).as_object().unwrap().iter() {
		input.insert(key.clone(), value.clone());
	}
	let parsed = safe_parse(&pyth_lazer_module_config_schema(), Some(&Value::object(input))).unwrap();
	assert!(parsed.success(), "invalid test config: {:?}", parsed.issues);
	PythLazerModuleConfig::from_value(&parsed.output.unwrap(), "test-api-key".to_string())
}

pub(super) fn make_route(input: &str) -> Route {
	let parsed = safe_parse(&pyth_lazer_module_route_schema(), Some(&j(input))).unwrap();
	assert!(parsed.success(), "invalid test route: {:?}", parsed.issues);
	let value = parsed.output.unwrap();
	Route {
		base: RouteBase::from_value(&value),
		kind: RouteKind::PythLazer {
			fetch_from_module: value.get("fetchFromModule").and_then(Value::as_str).map(str::to_string),
			channel: value.get("channel").and_then(Value::as_str).unwrap().to_string(),
		},
	}
}

pub(super) fn route_200ms() -> Route {
	make_route(
		r#"{"type":"pyth-lazer","moduleName":"pyth","path":"/price/:symbols","method":["GET"],"fetchFromModule":"{:symbols}"}"#,
	)
}

fn route_realtime() -> Route {
	make_route(
		r#"{"type":"pyth-lazer","moduleName":"pyth","path":"/realtime/:symbols","method":["GET"],"fetchFromModule":"{:symbols}","channel":"real_time"}"#,
	)
}

fn latest_price_route() -> Route {
	make_route(
		r#"{"type":"pyth-lazer","moduleName":"pyth","path":"/v1/latest_price","method":["POST"],"channel":"fixed_rate@200ms"}"#,
	)
}

/// `latestPriceBody(feeds)`: `feeds` is JSON object members spread over the Pro defaults.
fn latest_price_body(feeds: &str) -> String {
	format!(
		r#"{{"formats":[],"jsonBinaryEncoding":"base64","parsed":true,"properties":["price","exponent","feedUpdateTimestamp"],{feeds}}}"#
	)
}

fn symbols_params(symbols: &str) -> Params {
	[("symbols".to_string(), symbols.to_string())].into_iter().collect()
}

fn get_request() -> ModuleRequest {
	ModuleRequest {
		method: "GET".into(),
		url: "http://localhost/".into(),
		body: None,
	}
}

fn post_request(body: &str) -> ModuleRequest {
	ModuleRequest {
		method: "POST".into(),
		url: "http://proxy.local/v1/latest_price".into(),
		body: Some(body.to_string()),
	}
}

pub(super) async fn create_module(fake: &Arc<FakeLazerClient>, config: PythLazerModuleConfig) -> Arc<PythLazerModule> {
	let client = fake.clone();
	pyth_lazer_module_service(&config, &SocketHealthRegistry::new(), move |client_config| async move {
		*client.client_config.lock() = Some(client_config);
		Ok(client as Arc<dyn LazerClient>)
	})
	.await
	.unwrap()
}

/// `module.handleRequest(...requestOn(route, symbols))`.
async fn request_on(module: &PythLazerModule, route: &Route, symbols: &str) -> ModuleResponse {
	module.handle_request(route, &symbols_params(symbols), &get_request()).await
}

/// `Effect.fork(module.handleRequest(...requestOn(route, symbols)))`.
fn fork_request_on(module: &Arc<PythLazerModule>, route: &Route, symbols: &str) -> JoinHandle<ModuleResponse> {
	let (module, route, params) = (module.clone(), route.clone(), symbols_params(symbols));
	tokio::spawn(async move { module.handle_request(&route, &params, &get_request()).await })
}

fn fork_post(module: &Arc<PythLazerModule>, route: &Route, body: String) -> JoinHandle<ModuleResponse> {
	let (module, route) = (module.clone(), route.clone());
	tokio::spawn(async move { module.handle_request(&route, &Params::new(), &post_request(&body)).await })
}

pub(super) fn json_body(response: &ModuleResponse) -> Value {
	j(&response.body)
}

fn sorted(ids: &[u32]) -> Vec<u32> {
	let mut ids = ids.to_vec();
	ids.sort_unstable();
	ids
}

/// `TestClock.adjust(duration)`: timers due on the way fire in order.
pub(super) async fn adjust(duration: Duration) {
	tokio::time::sleep(duration).await;
	flush().await;
}

mod lag_ms_from_timestamp_us {
	use super::*;

	#[test]
	fn returns_lag_in_ms_from_a_microsecond_timestamp() {
		let now_ms = 1_700_000_000_500.0;
		let timestamp_us = (now_ms - 250.0) * 1000.0;
		assert_eq!(lag_ms_from_timestamp_us(now_ms, Some(&Value::Number(timestamp_us))), Some(250.0));
	}

	#[test]
	fn accepts_string_timestamps() {
		let now_ms: f64 = 1_700_000_000_500.0;
		let timestamp_us = format!("{}", ((now_ms - 100.0) * 1000.0) as u64);
		assert_eq!(lag_ms_from_timestamp_us(now_ms, Some(&Value::from(timestamp_us))), Some(100.0));
	}

	#[test]
	fn returns_undefined_for_missing_or_invalid_timestamps() {
		assert_eq!(lag_ms_from_timestamp_us(1_000.0, None), None);
		assert_eq!(lag_ms_from_timestamp_us(1_000.0, Some(&Value::from("not-a-number"))), None);
	}
}

mod price_feed_subscription_key {
	use super::*;

	#[test]
	fn formats_as_channel_feed_id() {
		assert_eq!(price_feed_subscription_key(1, "fixed_rate@200ms"), "fixed_rate@200ms:1");
	}

	#[test]
	fn isolates_the_same_feed_across_different_channels() {
		assert_ne!(price_feed_subscription_key(1, "fixed_rate@50ms"), price_feed_subscription_key(1, "fixed_rate@200ms"));
	}

	#[test]
	fn isolates_different_feeds_on_the_same_channel() {
		assert_ne!(price_feed_subscription_key(1, "real_time"), price_feed_subscription_key(2, "real_time"));
	}
}

mod channel_from_subscription_key {
	use super::*;

	#[test]
	fn reads_the_channel_from_a_subscription_key() {
		assert_eq!(channel_from_subscription_key("fixed_rate@200ms:12"), "fixed_rate@200ms");
	}
}

mod redact_pyth_lazer_secrets {
	use super::*;

	#[test]
	fn keeps_the_websocket_host_path_and_redacts_access_token() {
		let message = "WebSocket connection to 'wss://pyth-lazer-x.dourolabs.app/v1/stream?ACCESS_TOKEN=secret-token' failed: Failed to connect";
		assert_eq!(
			redact_pyth_lazer_secrets(message),
			"WebSocket connection to 'wss://pyth-lazer-x.dourolabs.app/v1/stream?ACCESS_TOKEN=<redacted>' failed: Failed to connect"
		);
	}

	#[test]
	fn redacts_bearer_tokens_and_raw_api_key_values() {
		let api_key = "raw-api-key-value";
		assert_eq!(
			redact_pyth_lazer_secrets(&format!("Authorization: Bearer {api_key}")),
			"Authorization: Bearer <redacted>"
		);
	}
}

mod pyth_lazer_error_message {
	use super::*;

	#[test]
	fn reads_message_from_error_event_like_objects() {
		let error = LazerError::new("WebSocket connection to 'wss://example/v1/stream' failed: Failed to connect");
		assert_eq!(
			pyth_lazer_error_message(&error),
			"WebSocket connection to 'wss://example/v1/stream' failed: Failed to connect"
		);
	}
}

mod bulk_subscriptions {
	use super::*;

	#[tokio::test(start_paused = true)]
	async fn subscribes_once_per_channel_on_start_with_the_full_desired_set() {
		let fake = FakeLazerClient::new();
		let module = create_module(
			&fake,
			make_config(
				r#"{"priceFeedIds":[
					{"name":"BTC/USD","id":1},
					{"name":"ETH/USD","id":2,"channel":"real_time"},
					{"name":"SOL/USD","id":3,"channel":"real_time"}
				]}"#,
			),
		)
		.await;
		module.start().await;

		let calls = fake.calls();
		assert_eq!(calls.len(), 2);
		let by_channel = |channel: &str| sorted(&calls.iter().find(|call| call.channel == channel).unwrap().price_feed_ids);
		assert_eq!(by_channel("fixed_rate@200ms"), vec![1]);
		assert_eq!(by_channel("real_time"), vec![2, 3]);
	}

	#[tokio::test(start_paused = true)]
	async fn sends_a_full_set_bulk_when_a_request_adds_a_new_feed() {
		let fake = FakeLazerClient::new();
		let module = create_module(&fake, make_config(r#"{"priceFeedIds":[{"name":"BTC/USD","id":1}]}"#)).await;
		module.start().await;
		assert_eq!(fake.calls().len(), 1);
		assert_eq!(sorted(&fake.call(0).price_feed_ids), vec![1]);

		let response = fork_request_on(&module, &route_200ms(), "1,2");
		adjust(Duration::ZERO).await;
		assert_eq!(fake.calls().len(), 2);
		assert_eq!(sorted(&fake.call(1).price_feed_ids), vec![1, 2]);

		fake.deliver_tick(fake.call(1).subscription_id, &[1, 2], "0");
		let response = response.await.unwrap();
		assert_json_eq(
			&json_body(&response),
			&format!(
				r#"[
					{{"priceFeedId":1,"price":"100","symbol":"1","{HAS_PRICE_KEY}":true}},
					{{"priceFeedId":2,"price":"200","symbol":"2","{HAS_PRICE_KEY}":true}}
				]"#
			),
		);
	}

	#[tokio::test(start_paused = true)]
	async fn does_not_resubscribe_when_every_requested_feed_is_already_desired() {
		let fake = FakeLazerClient::new();
		let module = create_module(&fake, make_config(r#"{"priceFeedIds":[{"name":"BTC/USD","id":1}]}"#)).await;
		module.start().await;
		fake.deliver_tick(fake.call(0).subscription_id, &[1], "0");

		request_on(&module, &route_200ms(), "1").await;
		assert_eq!(fake.calls().len(), 1);
	}

	#[tokio::test(start_paused = true)]
	async fn promotes_a_higher_ack_and_unsubscribes_older_ids_on_the_same_channel_only() {
		let fake = FakeLazerClient::new();
		let module = create_module(
			&fake,
			make_config(r#"{"priceFeedIds":[{"name":"BTC/USD","id":1},{"name":"ETH/USD","id":2,"channel":"real_time"}]}"#),
		)
		.await;
		module.start().await;

		let realtime_id = fake.channel_id("real_time").expect("realtime subscription");
		let first_200ms = fake.channel_id("fixed_rate@200ms").expect("200ms subscription");

		let response = fork_request_on(&module, &route_200ms(), "2");
		adjust(Duration::ZERO).await;
		let second_200ms = fake
			.calls()
			.into_iter()
			.find(|call| call.channel == "fixed_rate@200ms" && call.subscription_id != first_200ms)
			.map(|call| call.subscription_id)
			.expect("second 200ms subscription");
		assert_ne!(second_200ms, first_200ms);

		fake.ack(second_200ms);
		assert_eq!(fake.unsubscribes(), vec![first_200ms]);
		assert!(!fake.unsubscribes().contains(&realtime_id));

		fake.deliver_tick(second_200ms, &[1, 2], "0");
		response.await.unwrap();
	}

	#[tokio::test(start_paused = true)]
	async fn ignores_a_late_lower_id_ack_after_a_higher_id_is_already_active() {
		let fake = FakeLazerClient::new();
		let module = create_module(&fake, make_config(r#"{"priceFeedIds":[{"name":"BTC/USD","id":1}]}"#)).await;
		module.start().await;
		let first = fake.call(0).subscription_id;

		let response = fork_request_on(&module, &route_200ms(), "2");
		adjust(Duration::ZERO).await;
		let second = fake.call(1).subscription_id;

		fake.ack(second);
		assert_eq!(fake.unsubscribes(), vec![first]);

		fake.ack(first);
		assert_eq!(fake.unsubscribes(), vec![first]);

		fake.deliver_tick(second, &[1, 2], "0");
		response.await.unwrap();
	}

	#[tokio::test(start_paused = true)]
	async fn ignores_duplicate_ack_for_the_already_active_subscription() {
		let fake = FakeLazerClient::new();
		let module = create_module(&fake, make_config(r#"{"priceFeedIds":[{"name":"BTC/USD","id":1}]}"#)).await;
		module.start().await;
		let first = fake.call(0).subscription_id;

		fake.ack(first);
		fake.ack_with_invalid_ignored(first);
		assert_eq!(fake.unsubscribes(), Vec::<u64>::new());
	}

	#[tokio::test(start_paused = true)]
	async fn treats_subscribed_with_invalid_feed_ids_ignored_as_a_successful_ack() {
		let fake = FakeLazerClient::new();
		let module = create_module(&fake, make_config(r#"{"priceFeedIds":[{"name":"BTC/USD","id":1}]}"#)).await;
		module.start().await;
		let first = fake.call(0).subscription_id;

		let response = fork_request_on(&module, &route_200ms(), "2");
		adjust(Duration::ZERO).await;
		let second = fake.call(1).subscription_id;

		fake.ack_with_invalid_ignored(second);
		assert_eq!(fake.unsubscribes(), vec![first]);

		fake.deliver_tick(second, &[1, 2], "0");
		response.await.unwrap();
	}

	#[tokio::test(start_paused = true)]
	async fn does_not_unsubscribe_or_switch_active_id_on_subscription_error() {
		let fake = FakeLazerClient::new();
		let module = create_module(&fake, make_config(r#"{"priceFeedIds":[{"name":"BTC/USD","id":1}]}"#)).await;
		module.start().await;
		let first = fake.call(0).subscription_id;

		let response = fork_request_on(&module, &route_200ms(), "2");
		adjust(Duration::ZERO).await;
		let second = fake.call(1).subscription_id;

		fake.ack_error(second);
		assert_eq!(fake.unsubscribes(), Vec::<u64>::new());

		fake.ack(second);
		assert_eq!(fake.unsubscribes(), Vec::<u64>::new());

		fake.ack(first);
		assert_eq!(fake.unsubscribes(), Vec::<u64>::new());

		response.abort();
	}

	#[tokio::test(start_paused = true)]
	async fn does_not_resubscribe_on_idle_cleanup_next_grow_omits_the_idle_feed() {
		let fake = FakeLazerClient::new();
		let module = create_module(
			&fake,
			make_config(
				r#"{
					"priceFeedIds":[{"name":"FRESH/USD","id":1},{"name":"IDLE/USD","id":2}],
					"priceFeedsCleanupTtl":"2 minutes",
					"priceFeedsCleanupInterval":"30 seconds"
				}"#,
			),
		)
		.await;
		module.start().await;
		let first = fake.call(0).subscription_id;
		fake.ack(first);
		fake.deliver_tick(first, &[1, 2], "0");

		adjust(Duration::from_secs(30)).await;
		request_on(&module, &route_200ms(), "1").await;

		adjust(Duration::from_secs(120)).await;
		assert_eq!(fake.calls().len(), 1);
		assert_eq!(fake.unsubscribes(), Vec::<u64>::new());

		let response = fork_request_on(&module, &route_200ms(), "1,3");
		adjust(Duration::ZERO).await;
		let rebuilt = fake.calls().last().cloned().unwrap();
		assert_eq!(sorted(&rebuilt.price_feed_ids), vec![1, 3]);
		assert_eq!(fake.unsubscribes(), Vec::<u64>::new());

		fake.ack(rebuilt.subscription_id);
		assert_eq!(fake.unsubscribes(), vec![first]);

		fake.deliver_tick(rebuilt.subscription_id, &[1, 3], "0");
		response.await.unwrap();
	}

	#[tokio::test(start_paused = true)]
	async fn does_not_unsubscribe_when_the_last_feed_idles_out() {
		let fake = FakeLazerClient::new();
		let module = create_module(
			&fake,
			make_config(
				r#"{
					"priceFeedIds":[{"name":"BTC/USD","id":1}],
					"priceFeedsCleanupTtl":"1 minute",
					"priceFeedsCleanupInterval":"30 seconds"
				}"#,
			),
		)
		.await;
		module.start().await;
		let first = fake.call(0).subscription_id;
		fake.ack(first);

		adjust(Duration::from_secs(90)).await;
		assert_eq!(fake.unsubscribes(), Vec::<u64>::new());
		assert_eq!(fake.calls().len(), 1);
		assert_eq!(fake.call(0).subscription_id, first);
	}

	#[tokio::test(start_paused = true)]
	async fn rejects_a_non_u32_numeric_id_with_400_and_does_not_subscribe() {
		let fake = FakeLazerClient::new();
		let module = create_module(&fake, make_config(r#"{"priceFeedIds":[{"name":"BTC/USD","id":1}]}"#)).await;
		module.start().await;
		assert_eq!(fake.calls().len(), 1);

		for token in ["-1", "1.5", "4294967296"] {
			let response = request_on(&module, &route_200ms(), &format!("1,{token}")).await;
			assert_eq!(response.status, 400);
			let body = json_body(&response);
			let error = body.get("data_proxy_error").and_then(Value::as_str).unwrap();
			assert!(error.contains("not a u32"), "{error}");
			assert!(error.contains(token), "{error}");
		}

		assert_eq!(fake.calls().len(), 1);
		assert_eq!(sorted(&fake.call(0).price_feed_ids), vec![1]);
	}

	#[tokio::test(start_paused = true)]
	async fn resolves_a_non_numeric_symbol_via_metadata() {
		let fake = FakeLazerClient::new();
		let module = create_module(&fake, make_config(r#"{"priceFeedIds":[{"name":"BTC/USD","id":1}]}"#)).await;
		module.start().await;
		fake.deliver_tick(fake.call(0).subscription_id, &[1], "0");

		let response = request_on(&module, &route_200ms(), "Crypto.BTC/USD").await;
		let body = json_body(&response);
		assert_eq!(body.as_array().unwrap()[0].get("priceFeedId").and_then(Value::as_f64), Some(1.0));
		assert_eq!(body.as_array().unwrap()[0].get(HAS_PRICE_KEY).and_then(Value::as_bool), Some(true));
	}

	#[tokio::test(start_paused = true)]
	async fn keeps_realtime_and_200ms_bulks_independent() {
		let fake = FakeLazerClient::new();
		let module = create_module(
			&fake,
			make_config(r#"{"priceFeedIds":[{"name":"SEED/USD","id":99,"channel":"fixed_rate@1000ms"}]}"#),
		)
		.await;
		module.start().await;
		// Seed feed is on a third channel so 200ms/realtime start empty.
		assert_eq!(fake.calls().len(), 1);
		assert_eq!(fake.call(0).channel, "fixed_rate@1000ms");

		let realtime = fork_request_on(&module, &route_realtime(), "1");
		adjust(Duration::ZERO).await;
		assert_eq!(fake.call(1).channel, "real_time");
		assert_eq!(fake.call(1).price_feed_ids, vec![1]);

		let ms = fork_request_on(&module, &route_200ms(), "1");
		adjust(Duration::ZERO).await;
		assert_eq!(fake.call(2).channel, "fixed_rate@200ms");
		assert_eq!(fake.call(2).price_feed_ids, vec![1]);

		fake.deliver_tick(fake.call(1).subscription_id, &[1], "0");
		fake.deliver_tick(fake.call(2).subscription_id, &[1], "0");
		realtime.await.unwrap();
		ms.await.unwrap();
	}
}

mod handle_request_symbol_resolution {
	use super::*;

	#[tokio::test(start_paused = true)]
	async fn resolves_unknown_symbols_concurrently() {
		let in_flight = Arc::new(AtomicUsize::new(0));
		let max_in_flight = Arc::new(AtomicUsize::new(0));
		let fake = FakeLazerClient::auto_delivering();
		{
			let (in_flight, max_in_flight) = (in_flight.clone(), max_in_flight.clone());
			fake.set_get_symbols(Arc::new(move |query: String| {
				let (in_flight, max_in_flight) = (in_flight.clone(), max_in_flight.clone());
				Box::pin(async move {
					let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
					max_in_flight.fetch_max(now, Ordering::SeqCst);
					tokio::time::sleep(Duration::from_millis(40)).await;
					in_flight.fetch_sub(1, Ordering::SeqCst);
					let pyth_lazer_id = if query == "Crypto.BTC/USD" { 1 } else { 2 };
					Ok(j(&format!(r#"[{{"symbol":{},"pyth_lazer_id":{pyth_lazer_id}}}]"#, stringify(&Value::from(query)))))
				})
			}));
		}
		let module = create_module(&fake, make_config("{}")).await;
		module.start().await;

		let response = request_on(&module, &route_200ms(), "Crypto.BTC/USD,Crypto.ETH/USD").await;
		assert_eq!(response.status, 200);
		assert_eq!(max_in_flight.load(Ordering::SeqCst), 2);
	}
}

mod handle_request_latest_price_surface_post_body {
	use super::*;

	#[tokio::test(start_paused = true)]
	async fn returns_the_parsed_pro_shape_with_null_filled_optional_fields() {
		let fake = FakeLazerClient::new();
		let module = create_module(&fake, make_config(r#"{"priceFeedIds":[{"name":"BTC/USD","id":1}]}"#)).await;
		module.start().await;
		fake.deliver_parsed(
			fake.call(0).subscription_id,
			"100",
			r#"[{"priceFeedId":1,"price":"111","exponent":-8,"feedUpdateTimestamp":1700000000000000}]"#,
		);

		let response = module
			.handle_request(
				&latest_price_route(),
				&Params::new(),
				&post_request(&latest_price_body(r#""priceFeedIds":[1]"#)),
			)
			.await;

		assert_eq!(response.status, 200);
		let body = json_body(&response);
		assert_eq!(body.get("parsed").and_then(|parsed| parsed.get("timestampUs")).and_then(Value::as_str), Some("100"));
		assert_json_eq(
			&body.get("parsed").unwrap().get("priceFeeds").unwrap().as_array().unwrap()[0],
			r#"{
				"priceFeedId": 1,
				"exponent": -8,
				"feedUpdateTimestamp": 1700000000000000,
				"bestAskPrice": null,
				"bestBidPrice": null,
				"confidence": null,
				"emaConfidence": null,
				"emaPrice": null,
				"fundingRate": null,
				"fundingRateInterval": null,
				"fundingTimestamp": null,
				"marketSession": null,
				"price": "111",
				"publisherCount": null
			}"#,
		);
		assert!(!stringify(&body).contains(HAS_PRICE_KEY));
	}

	#[tokio::test(start_paused = true)]
	async fn uses_the_channel_from_the_request_body_when_provided() {
		let fake = FakeLazerClient::new();
		let module = create_module(&fake, make_config(r#"{"priceFeedIds":[{"name":"BTC/USD","id":1}]}"#)).await;
		module.start().await;
		assert_eq!(fake.call(0).channel, "fixed_rate@200ms");

		let response = fork_post(
			&module,
			&latest_price_route(),
			latest_price_body(r#""priceFeedIds":[1],"channel":"real_time""#),
		);
		adjust(Duration::ZERO).await;

		let realtime_id = fake.channel_id("real_time").expect("expected real_time subscription id");
		fake.deliver_tick(realtime_id, &[1], "200");

		let response = response.await.unwrap();
		assert_eq!(response.status, 200);
		let body = json_body(&response);
		let parsed = body.get("parsed").unwrap();
		assert_eq!(parsed.get("timestampUs").and_then(Value::as_str), Some("200"));
		assert_eq!(parsed.get("priceFeeds").unwrap().as_array().unwrap()[0].get("price").and_then(Value::as_str), Some("100"));
	}

	#[tokio::test(start_paused = true)]
	async fn does_not_serve_a_real_time_price_for_a_fixed_rate_200ms_body_request() {
		let fake = FakeLazerClient::new();
		let module = create_module(&fake, make_config(r#"{"priceFeedIds":[{"name":"BTC/USD","id":1}]}"#)).await;
		module.start().await;
		fake.deliver_tick(fake.call(0).subscription_id, &[1], "111");

		let response = fork_post(
			&module,
			&latest_price_route(),
			latest_price_body(r#""priceFeedIds":[1],"channel":"real_time""#),
		);
		adjust(Duration::ZERO).await;

		let realtime_id = fake.channel_id("real_time").expect("expected real_time subscription id");
		fake.deliver_tick(realtime_id, &[1], "999");

		let body = json_body(&response.await.unwrap());
		let parsed = body.get("parsed").unwrap();
		assert_eq!(parsed.get("timestampUs").and_then(Value::as_str), Some("999"));
		assert_eq!(parsed.get("priceFeeds").unwrap().as_array().unwrap()[0].get("price").and_then(Value::as_str), Some("100"));
	}

	#[tokio::test(start_paused = true)]
	async fn falls_back_to_the_route_channel_when_the_body_omits_one() {
		let fake = FakeLazerClient::new();
		let module = create_module(&fake, make_config(r#"{"priceFeedIds":[{"name":"BTC/USD","id":1}]}"#)).await;
		module.start().await;
		fake.deliver_tick(fake.call(0).subscription_id, &[1], "50");

		let response = module
			.handle_request(&latest_price_route(), &Params::new(), &post_request(r#"{"priceFeedIds":[1]}"#))
			.await;

		assert_eq!(response.status, 200);
		assert!(fake.calls().iter().all(|call| call.channel == "fixed_rate@200ms"));
	}

	#[tokio::test(start_paused = true)]
	async fn fails_a_wait_timeout_with_the_missing_feed_id() {
		let fake = FakeLazerClient::new();
		let module = create_module(&fake, make_config(r#"{"priceFeedIds":[{"name":"BTC/USD","id":1}]}"#)).await;
		module.start().await;
		fake.deliver_tick(fake.call(0).subscription_id, &[1], "100");

		let response = fork_post(&module, &latest_price_route(), latest_price_body(r#""priceFeedIds":[1,999]"#));
		adjust(Duration::ZERO).await;
		adjust(Duration::from_secs(3)).await;

		let response = response.await.unwrap();
		assert_eq!(response.status, 400);
		let body = json_body(&response);
		let error = body.get("data_proxy_error").and_then(Value::as_str).unwrap();
		assert!(error.contains("Price feed not found: 999"), "{error}");
	}

	#[tokio::test(start_paused = true)]
	async fn rejects_a_body_with_neither_price_feed_ids_nor_price_feed_symbols() {
		let fake = FakeLazerClient::new();
		let module = create_module(&fake, make_config("{}")).await;
		let response = module
			.handle_request(&latest_price_route(), &Params::new(), &post_request(r#"{"channel":"real_time"}"#))
			.await;
		assert_eq!(response.status, 400);
	}

	#[tokio::test(start_paused = true)]
	async fn rejects_an_invalid_channel_in_the_body() {
		let fake = FakeLazerClient::new();
		let module = create_module(&fake, make_config("{}")).await;
		let response = module
			.handle_request(
				&latest_price_route(),
				&Params::new(),
				&post_request(r#"{"priceFeedIds":[1],"channel":"fixed_rate@9999ms"}"#),
			)
			.await;
		assert_eq!(response.status, 400);
	}
}
