use std::fmt;
use std::future::Future;
use std::str::FromStr;
use std::sync::{Arc, LazyLock, OnceLock, Weak};

use ahash::HashMap;
use async_trait::async_trait;
use futures_util::future::{join_all, try_join_all};
use indexmap::{IndexMap, IndexSet};
use metrics::Histogram;
use num_bigint::BigInt;
use parking_lot::Mutex;

use super::errors::{
	extract_price_feed_id_from_error_message, pyth_lazer_error_message, redact_pyth_lazer_secrets,
	FailedToGetSymbolPriceIdError, FailedToHandlePythLazerRequestError, LazerError,
};
use super::get_symbol_price_id::get_price_id_by_symbol;
use super::sdk::client::{PythLazerClient, PythLazerClientConfig};
use super::sdk::js_string;
use super::sdk::resilient_websocket::ErrorCallback;
use super::sdk::transport::{PoolTransport, TungstenitePoolTransport};
use super::sdk::websocket_pool::{ConnectionListener, Listener, MessageListener, WebSocketPoolConfig};
use crate::config::config_parser::{Route, RouteKind};
use crate::config::pyth_lazer_module_config::{pyth_lazer_channel_schema, PythLazerModuleConfig};
use crate::constants::HAS_PRICE_KEY;
use crate::errors::TaggedError;
use crate::js::json::{self, stringify, Object, Value};
use crate::js::number::{js_trim, number_to_string, parse_int, string_to_number};
use crate::js::schema::{self, check, msg, safe_parse, Schema};
use crate::modules::module::{FailedToHandleRequest, ModuleHandlers, ModuleRequest, ModuleResponse};
use crate::modules::shared::inbound_control::{fork_inbound_control, InboundControl};
use crate::modules::shared::json::spread_object;
use crate::modules::shared::now_millis;
use crate::modules::shared::price_cache::{create_price_cache, PriceCache, PriceCacheOptions};
use crate::modules::shared::tick_metrics::TickMetrics;
use crate::services::socket_health::SocketHealthRegistry;
use crate::utils::idle_cleanup::{fork_idle_cleanup, ForkIdleCleanupOptions, LastRequest};
use crate::utils::match_route_path::Params;
use crate::utils::number::is_u32;
use crate::utils::replace_params::replace_params;

const LOG_NAME: &str = "pyth-lazer";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailedToCreateLazerClientError {
	pub error: String,
}

impl fmt::Display for FailedToCreateLazerClientError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "Failed to create Pyth Lazer client: {}", self.error)
	}
}

impl std::error::Error for FailedToCreateLazerClientError {}

impl TaggedError for FailedToCreateLazerClientError {
	fn tag(&self) -> &'static str {
		"FailedToCreateLazerClientError"
	}
}

type PriceFeedId = u32;
type Channel = String;

/// `${channel}:${priceFeedId}`.
pub fn price_feed_subscription_key(price_feed_id: PriceFeedId, channel: &str) -> String {
	format!("{channel}:{price_feed_id}")
}

/// JS `key.slice(0, key.lastIndexOf(":"))`.
fn before_last_colon(key: &str) -> &str {
	match key.rfind(':') {
		Some(index) => &key[..index],
		None => key.char_indices().last().map_or("", |(index, _)| &key[..index]),
	}
}

fn price_feed_id_from_subscription_key(key: &str) -> f64 {
	string_to_number(key.rfind(':').map_or(key, |index| &key[index + 1..]))
}

pub fn channel_from_subscription_key(key: &str) -> &str {
	before_last_colon(key)
}

#[derive(Clone, Debug)]
pub struct CachedPriceFeed {
	pub price_feed: Arc<Object>,
	/// The update's `timestampUs`; `None` when the message had none.
	pub timestamp_us: Option<Value>,
}

pub const PYTH_LAZER_SUBSCRIBE_PROPERTIES: [&str; 13] = [
	"bestAskPrice",
	"bestBidPrice",
	"confidence",
	"emaConfidence",
	"emaPrice",
	"exponent",
	"feedUpdateTimestamp",
	"fundingRate",
	"fundingRateInterval",
	"fundingTimestamp",
	"marketSession",
	"price",
	"publisherCount",
];

fn non_empty_array(body: &Value, key: &str) -> bool {
	body.get(key).and_then(Value::as_array).is_some_and(|items| !items.is_empty())
}

static LATEST_PRICE_REQUEST_BODY_SCHEMA: LazyLock<Schema> = LazyLock::new(|| {
	schema::pipe(
		schema::loose_object(vec![
			("priceFeedIds", schema::optional(schema::array(schema::number()))),
			("priceFeedSymbols", schema::optional(schema::array(schema::string()))),
			("channel", schema::optional(pyth_lazer_channel_schema())),
		]),
		vec![check(
			|body| non_empty_array(body, "priceFeedIds") || non_empty_array(body, "priceFeedSymbols"),
			msg("Request body must include a non-empty priceFeedIds or priceFeedSymbols array"),
		)],
	)
});

/// Pyth Lazer timestamps are Unix microseconds; returns lag in ms, or `None` if missing/invalid.
pub fn lag_ms_from_timestamp_us(now_ms: f64, timestamp_us: Option<&Value>) -> Option<f64> {
	let us = match timestamp_us? {
		Value::String(s) => string_to_number(&s.to_lossy()),
		Value::Number(n) => *n,
		_ => return None,
	};
	if !us.is_finite() {
		return None;
	}
	Some(now_ms - us / 1000.0)
}

fn describe_metrics() {
	static DESCRIBED: OnceLock<()> = OnceLock::new();
	DESCRIBED.get_or_init(|| {
		metrics::describe_histogram!(
			"pyth_lazer_message_lag_ms",
			"Lag in ms between Pyth Lazer update timestampUs and local receive time"
		);
		metrics::describe_gauge!("pyth_lazer_desired_feeds", "Number of desired price feeds per channel");
	});
}

fn set_desired_feeds(channel: &str, count: usize) {
	metrics::gauge!("pyth_lazer_desired_feeds", "channel" => channel.to_string()).set(count as f64);
}

/// JS truthiness of a property value.
fn truthy(value: Option<&Value>) -> bool {
	match value {
		None | Some(Value::Null) => false,
		Some(Value::Bool(b)) => *b,
		Some(Value::Number(n)) => *n != 0.0 && !n.is_nan(),
		Some(Value::String(s)) => !s.is_empty(),
		Some(Value::Array(_) | Value::Object(_)) => true,
	}
}

/// A numeric `subscriptionId` usable as a map key.
fn subscription_id_of(value: &Value) -> Option<u64> {
	let id = value.get("subscriptionId")?.as_f64()?;
	(id >= 0.0 && id <= 9_007_199_254_740_991.0 && id.fract() == 0.0).then_some(id as u64)
}

fn feed_id_of(value: f64) -> Option<PriceFeedId> {
	is_u32(value).then_some(value as PriceFeedId)
}

/// `BigInt(value)`; `Err` is the thrown error as `${error}`.
fn js_bigint(value: Option<&Value>) -> Result<BigInt, String> {
	match value {
		Some(Value::Number(n)) if n.fract() == 0.0 && n.is_finite() => {
			BigInt::from_str(&format!("{n:.0}")).map_err(|error| error.to_string())
		}
		Some(Value::Number(n)) => Err(format!(
			"RangeError: The number {} cannot be converted to a BigInt because it is not an integer",
			number_to_string(*n)
		)),
		Some(Value::String(s)) => {
			let text = s.to_lossy();
			let trimmed = js_trim(&text);
			if trimmed.is_empty() {
				return Ok(BigInt::from(0));
			}
			let unsigned = trimmed.strip_prefix(['+', '-']).unwrap_or(trimmed);
			if unsigned.is_empty() || !unsigned.bytes().all(|b| b.is_ascii_digit()) {
				return Err(format!("SyntaxError: Cannot convert {text} to a BigInt"));
			}
			BigInt::from_str(trimmed.strip_prefix('+').unwrap_or(trimmed))
				.map_err(|_| format!("SyntaxError: Cannot convert {text} to a BigInt"))
		}
		Some(Value::Bool(b)) => Ok(BigInt::from(u8::from(*b))),
		other => Err(format!("TypeError: Cannot convert {} to a BigInt", js_string(other))),
	}
}

/// What the module needs from `PythLazerClient`; tests swap in a fake.
#[async_trait]
pub trait LazerClient: Send + Sync {
	fn subscribe(&self, request: &Value);
	fn unsubscribe(&self, subscription_id: f64);
	/// `getSymbols({ query })`. `Err` is the rejection as `${error}`.
	async fn get_symbols(&self, query: &str) -> Result<Value, String>;
	fn add_message_listener(&self, handler: MessageListener);
	fn add_all_connections_down_listener(&self, handler: Listener);
	fn add_connection_restored_listener(&self, handler: Listener);
	fn add_connection_timeout_listener(&self, handler: ConnectionListener);
}

#[async_trait]
impl LazerClient for PythLazerClient {
	fn subscribe(&self, request: &Value) {
		if let Err(error) = PythLazerClient::subscribe(self, request) {
			tracing::error!(_name = LOG_NAME, %error, "Failed to subscribe");
		}
	}

	fn unsubscribe(&self, subscription_id: f64) {
		PythLazerClient::unsubscribe(self, subscription_id);
	}

	async fn get_symbols(&self, query: &str) -> Result<Value, String> {
		PythLazerClient::get_symbols(self, Some(query)).await
	}

	fn add_message_listener(&self, handler: MessageListener) {
		PythLazerClient::add_message_listener(self, handler);
	}

	fn add_all_connections_down_listener(&self, handler: Listener) {
		PythLazerClient::add_all_connections_down_listener(self, handler);
	}

	fn add_connection_restored_listener(&self, handler: Listener) {
		PythLazerClient::add_connection_restored_listener(self, handler);
	}

	fn add_connection_timeout_listener(&self, handler: ConnectionListener) {
		PythLazerClient::add_connection_timeout_listener(self, handler);
	}
}

#[derive(Default)]
struct State {
	/// Desired feeds per channel. Grows on startup and requests, shrinks only
	/// in idle cleanup. Matches the latest subscribe sent on that channel, not
	/// necessarily the acked active subscription yet.
	subscriptions: IndexMap<Channel, IndexSet<PriceFeedId>>,
	/// subscription id -> channel, used to route incoming updates to the correct cache.
	subscription_channels: HashMap<u64, Channel>,
	/// Highest successfully acked subscription id per channel.
	active_subscription_by_channel: HashMap<Channel, u64>,
	/// Subscription ids sent for a channel that are still awaiting ack or are
	/// the current active subscription.
	outstanding_ids_by_channel: HashMap<Channel, IndexSet<u64>>,
	/// symbol -> price feed id, to support requests with symbols.
	symbol_to_feed_id: IndexMap<String, PriceFeedId>,
	next_subscription_id: u64,
}

impl State {
	fn has_desired_feed(&self, channel: &str, price_feed_id: PriceFeedId) -> bool {
		self.subscriptions.get(channel).is_some_and(|feeds| feeds.contains(&price_feed_id))
	}

	fn add_desired_feed(&mut self, channel: &str, price_feed_id: PriceFeedId) -> bool {
		let feeds = self.subscriptions.entry(channel.to_string()).or_default();
		if !feeds.insert(price_feed_id) {
			return false;
		}
		set_desired_feeds(channel, feeds.len());
		true
	}

	fn remove_desired_feed(&mut self, channel: &str, price_feed_id: PriceFeedId) {
		let Some(feeds) = self.subscriptions.get_mut(channel) else {
			return;
		};
		if !feeds.shift_remove(&price_feed_id) {
			return;
		}
		let remaining = feeds.len();
		if remaining == 0 {
			self.subscriptions.shift_remove(channel);
		}
		set_desired_feeds(channel, remaining);
	}

	fn outstanding_for(&mut self, channel: &str) -> &mut IndexSet<u64> {
		self.outstanding_ids_by_channel.entry(channel.to_string()).or_default()
	}

	fn symbol_by_price_feed_id(&self, price_feed_id: PriceFeedId) -> Option<&String> {
		self.symbol_to_feed_id
			.iter()
			.find(|(_, id)| **id == price_feed_id)
			.map(|(symbol, _)| symbol)
	}
}

/// State the client callbacks need before the client exists.
struct Shared {
	config: PythLazerModuleConfig,
	price_cache: Arc<PriceCache<String, CachedPriceFeed>>,
	last_request_to_price_feed: LastRequest<String>,
	state: Mutex<State>,
	tick_metrics: TickMetrics,
	message_lag_ms: Histogram,
}

impl Shared {
	fn on_web_socket_pool_error(&self, error: &LazerError) {
		let safe_message = redact_pyth_lazer_secrets(&pyth_lazer_error_message(error));
		tracing::error!(_name = LOG_NAME, field_message = %safe_message, "Error in Pyth Lazer client web socket pool");

		// If a price feed id is given, fail the pending waits of every
		// subscription to it.
		let Some(price_feed_id) = extract_price_feed_id_from_error_message(&safe_message).and_then(feed_id_of) else {
			return;
		};
		let (symbol, keys) = {
			let state = self.state.lock();
			let symbol = state.symbol_by_price_feed_id(price_feed_id).cloned();
			let keys: Vec<String> = state
				.subscriptions
				.keys()
				.filter(|channel| state.has_desired_feed(channel, price_feed_id))
				.map(|channel| price_feed_subscription_key(price_feed_id, channel))
				.collect();
			(symbol, keys)
		};
		let symbol = symbol.as_deref().unwrap_or("Unknown/Symbol");
		for key in keys {
			self.price_cache.set_price_to_error(&key, format!("({symbol}) {safe_message}"));
		}
	}

	fn on_web_socket_error(&self, error: &LazerError) {
		let safe_message = redact_pyth_lazer_secrets(&pyth_lazer_error_message(error));
		tracing::error!(_name = LOG_NAME, field_message = %safe_message, "Error in Pyth Lazer client web socket");
	}
}

enum RequestError {
	Handle(FailedToHandlePythLazerRequestError),
	Symbol(FailedToGetSymbolPriceIdError),
	/// An exception the TS handler does not catch.
	Defect(String),
}

impl RequestError {
	fn handle(error: impl Into<String>) -> Self {
		RequestError::Handle(FailedToHandlePythLazerRequestError::new(error))
	}

	fn into_response(self) -> ModuleResponse {
		match self {
			RequestError::Handle(error) => ModuleResponse::error(&error, FailedToHandlePythLazerRequestError::STATUS),
			RequestError::Symbol(error) => ModuleResponse::error(&error, FailedToGetSymbolPriceIdError::STATUS),
			RequestError::Defect(message) => ModuleResponse::text(500, message),
		}
	}
}

enum SubscriptionPlan {
	Unsubscribe(Vec<u64>),
	Subscribe(u64, Value),
}

struct Inner {
	shared: Arc<Shared>,
	client: Arc<dyn LazerClient>,
}

pub struct PythLazerModule {
	inner: Arc<Inner>,
}

impl Inner {
	fn unsubscribe_subscriptions(&self, subscription_ids: &[u64]) {
		for subscription_id in subscription_ids {
			tracing::info!(_name = LOG_NAME, subscriptionId = subscription_id, "Unsubscribing subscription");
			self.client.unsubscribe(*subscription_id as f64);
		}
	}

	fn send_subscription_for_channel(&self, channel: &str) {
		let plan = {
			let mut state = self.shared.state.lock();
			let has_feeds = state.subscriptions.get(channel).is_some_and(|feeds| !feeds.is_empty());
			if !has_feeds {
				let outstanding: Vec<u64> = state.outstanding_for(channel).drain(..).collect();
				for subscription_id in &outstanding {
					state.subscription_channels.remove(subscription_id);
				}
				state.active_subscription_by_channel.remove(channel);
				SubscriptionPlan::Unsubscribe(outstanding)
			} else {
				let new_subscription_id = state.next_subscription_id;
				state.next_subscription_id += 1;
				state.outstanding_for(channel).insert(new_subscription_id);
				state.subscription_channels.insert(new_subscription_id, channel.to_string());
				let price_feed_ids: Vec<Value> = state.subscriptions[channel]
					.iter()
					.map(|id| Value::Number(f64::from(*id)))
					.collect();
				let mut request = Object::with_capacity(7);
				request.insert("type", Value::from("subscribe"));
				request.insert("channel", Value::from(channel));
				request.insert("formats", Value::array(Vec::new()));
				request.insert(
					"properties",
					Value::array(PYTH_LAZER_SUBSCRIBE_PROPERTIES.iter().map(|property| Value::from(*property)).collect()),
				);
				request.insert("subscriptionId", Value::Number(new_subscription_id as f64));
				request.insert("priceFeedIds", Value::array(price_feed_ids));
				// Recommended by Pyth in case a previously valid feed id becomes invalid (delisting, id changed, etc.)
				request.insert("ignoreInvalidFeedIds", Value::Bool(true));
				SubscriptionPlan::Subscribe(new_subscription_id, Value::object(request))
			}
		};
		match plan {
			SubscriptionPlan::Unsubscribe(subscription_ids) => self.unsubscribe_subscriptions(&subscription_ids),
			SubscriptionPlan::Subscribe(subscription_id, request) => {
				tracing::info!(_name = LOG_NAME, subscriptionId = subscription_id, channel, "Sending subscription request");
				self.client.subscribe(&request);
			}
		}
	}

	fn handle_successful_subscription_ack(&self, subscription_id: u64) {
		let (unsubscribe, promoted) = {
			let mut state = self.shared.state.lock();
			let Some(channel) = state.subscription_channels.get(&subscription_id).cloned() else {
				return;
			};
			let active = state.active_subscription_by_channel.get(&channel).copied();

			// Unsubscribe if its ID is lower than the currently active subscription's.
			if active.is_some_and(|active| subscription_id < active) {
				state.subscription_channels.remove(&subscription_id);
				state.outstanding_for(&channel).shift_remove(&subscription_id);
				(vec![subscription_id], None)
			} else if active == Some(subscription_id) {
				// Duplicate ack for the already-active subscription.
				return;
			} else {
				// Promote to active and unsubscribe any lower outstanding IDs on
				// this channel as a precaution for acks that never arrive.
				let outstanding = state.outstanding_for(&channel);
				let lower: Vec<u64> = outstanding.iter().copied().filter(|id| *id < subscription_id).collect();
				for id in &lower {
					outstanding.shift_remove(id);
				}
				for id in &lower {
					state.subscription_channels.remove(id);
				}
				state.active_subscription_by_channel.insert(channel.clone(), subscription_id);
				(lower, Some((channel, active)))
			}
		};
		self.unsubscribe_subscriptions(&unsubscribe);
		if let Some((channel, current_active_id)) = promoted {
			tracing::info!(
				_name = LOG_NAME,
				channel = %channel,
				currentActiveId = current_active_id,
				newActiveId = subscription_id,
				"Promoting subscription to active"
			);
		}
	}

	fn handle_subscription_error(&self, subscription_id: u64) {
		let mut state = self.shared.state.lock();
		if let Some(channel) = state.subscription_channels.remove(&subscription_id) {
			state.outstanding_for(&channel).shift_remove(&subscription_id);
		}
	}

	/// `Err` is what the TS listener would throw (reported as a pool error).
	fn handle_stream_updated_message(&self, subscription_id: u64, message: &Value) -> Result<(), String> {
		let started = std::time::Instant::now();
		let shared = &self.shared;
		let state = shared.state.lock();
		let Some(channel) = state.subscription_channels.get(&subscription_id) else {
			return Ok(());
		};

		let timestamp_us = message.get("timestampUs");
		if let Some(lag_ms) = lag_ms_from_timestamp_us(crate::services::socket_health::now_millis(), timestamp_us) {
			shared.message_lag_ms.record(lag_ms);
		}

		let price_feeds: &[Value] = match message.get("priceFeeds") {
			Some(Value::Array(price_feeds)) => price_feeds,
			Some(Value::String(_)) => &[],
			_ => return Err("message.priceFeeds is not iterable".to_string()),
		};
		let mut applied = 0;
		for price_feed in price_feeds {
			let price_feed = match price_feed {
				Value::Object(price_feed) => price_feed,
				Value::Null => return Err("Cannot read properties of null (reading 'priceFeedId')".to_string()),
				_ => continue,
			};
			let Some(price_feed_id) = price_feed.get("priceFeedId").and_then(Value::as_f64).and_then(feed_id_of) else {
				continue;
			};
			if !state.has_desired_feed(channel, price_feed_id) {
				continue;
			}
			shared.price_cache.set_price_sync(
				price_feed_subscription_key(price_feed_id, channel),
				CachedPriceFeed {
					price_feed: price_feed.clone(),
					timestamp_us: timestamp_us.cloned(),
				},
			);
			applied += 1;
		}
		drop(state);
		shared.tick_metrics.record(started.elapsed().as_secs_f64() * 1000.0, applied);
		Ok(())
	}

	fn on_message(&self, value: &Value, inbound_control: &InboundControl<Value>) -> Result<(), String> {
		let message_type = value.get("type").and_then(Value::as_str);
		if message_type == Some("streamUpdated") && truthy(value.get("parsed")) {
			let Some(subscription_id) = subscription_id_of(value) else {
				return Ok(());
			};
			let parsed = value.get("parsed").unwrap_or(&Value::Null);
			return self.handle_stream_updated_message(subscription_id, parsed);
		}

		match message_type {
			Some("subscribed" | "subscribedWithInvalidFeedIdsIgnored") => {
				if let Some(subscription_id) = subscription_id_of(value) {
					self.handle_successful_subscription_ack(subscription_id);
				}
			}
			Some("subscriptionError") => {
				if let Some(subscription_id) = subscription_id_of(value) {
					self.handle_subscription_error(subscription_id);
				}
			}
			_ => {}
		}

		if matches!(
			message_type,
			Some("streamUpdated" | "subscribed" | "subscribedWithInvalidFeedIdsIgnored" | "subscriptionError" | "error")
		) {
			inbound_control.offer(value.clone());
		}
		Ok(())
	}

	/// Shared pipeline: resolve tokens, grow subscriptions, wait on the cache.
	/// Returns one result per feed so callers choose soft-miss vs all-or-fail.
	async fn resolve_and_fetch(
		&self,
		tokens: &[String],
		channel: &str,
	) -> Result<(Vec<PriceFeedId>, Vec<Option<CachedPriceFeed>>), RequestError> {
		let config = &self.shared.config;
		if tokens.len() as f64 > config.max_feeds_per_request {
			return Err(RequestError::handle(format!(
				"Too many price feeds, max is {} but got {}",
				number_to_string(config.max_feeds_per_request),
				tokens.len()
			)));
		}

		let price_feed_ids = try_join_all(tokens.iter().map(|symbol_or_id| async move {
			let parsed_id = string_to_number(symbol_or_id);
			if !parsed_id.is_nan() {
				return feed_id_of(parsed_id)
					.ok_or_else(|| RequestError::handle(format!("Price feed ID is not a u32: {symbol_or_id}")));
			}
			let cached = self.shared.state.lock().symbol_to_feed_id.get(symbol_or_id).copied();
			if let Some(price_feed_id) = cached {
				return Ok(price_feed_id);
			}
			let price_feed_id = get_price_id_by_symbol(symbol_or_id, &*self.client)
				.await
				.map_err(RequestError::Symbol)?;
			self.shared.state.lock().symbol_to_feed_id.insert(symbol_or_id.clone(), price_feed_id);
			Ok(price_feed_id)
		}))
		.await?;

		let now = now_millis();
		let mut desired_set_grew = false;
		{
			let mut state = self.shared.state.lock();
			let mut last_request = self.shared.last_request_to_price_feed.lock();
			for price_feed_id in &price_feed_ids {
				if state.add_desired_feed(channel, *price_feed_id) {
					desired_set_grew = true;
				}
				last_request.insert(price_feed_subscription_key(*price_feed_id, channel), now);
			}
		}

		if desired_set_grew {
			self.send_subscription_for_channel(channel);
		}

		let price_cache = &self.shared.price_cache;
		let results = join_all(price_feed_ids.iter().map(|price_feed_id| async move {
			price_cache.get_or_wait_price(&price_feed_subscription_key(*price_feed_id, channel)).await
		}))
		.await;

		Ok((price_feed_ids, results))
	}

	/// Standard request: the latest cached price per requested token.
	async fn handle_path_request(&self, fetch_from_module: &str, channel: &str, params: &Params) -> Result<ModuleResponse, RequestError> {
		let price_feed_ids_raw: Vec<String> =
			replace_params(fetch_from_module, Some(params)).split(',').map(str::to_string).collect();

		let (price_feed_ids, results) = self.resolve_and_fetch(&price_feed_ids_raw, channel).await?;

		let mut prices = Vec::with_capacity(price_feed_ids.len());
		for ((price_feed_id, result), symbol) in price_feed_ids.iter().zip(results).zip(&price_feed_ids_raw) {
			let price = match result {
				None => {
					let mut price = Object::with_capacity(3);
					price.insert("priceFeedId", Value::Number(f64::from(*price_feed_id)));
					price.insert("symbol", Value::from(symbol.as_str()));
					price.insert(HAS_PRICE_KEY, Value::Bool(false));
					price
				}
				Some(cached) => {
					let mut price = spread_object(&Value::Object(cached.price_feed));
					price.insert("symbol", Value::from(symbol.as_str()));
					price.insert(HAS_PRICE_KEY, Value::Bool(true));
					price
				}
			};
			prices.push(Value::object(price));
		}

		Ok(ModuleResponse::text(200, stringify(&Value::array(prices))))
	}

	/// POST body-based request (latest price request).
	async fn handle_latest_price_request(&self, route_channel: &str, body: Option<&str>) -> Result<ModuleResponse, RequestError> {
		let body = body.filter(|body| !body.is_empty()).unwrap_or("{}");
		let parsed_json = json::parse(body).map_err(|_| RequestError::handle("Request body must be valid JSON"))?;

		let parsed_request = safe_parse(&LATEST_PRICE_REQUEST_BODY_SCHEMA, Some(&parsed_json))
			.map_err(|thrown| RequestError::Defect(thrown.0))?;
		if !parsed_request.success() {
			let messages: Vec<&str> = parsed_request.issues.iter().map(|issue| issue.message.as_str()).collect();
			return Err(RequestError::handle(messages.join(", ")));
		}
		let request_body = parsed_request.output.unwrap_or(Value::Null);

		let requested_feeds: Vec<String> = match request_body.get("priceFeedIds").and_then(Value::as_array) {
			Some(ids) if !ids.is_empty() => ids.iter().map(|id| js_string(Some(id))).collect(),
			_ => request_body
				.get("priceFeedSymbols")
				.and_then(Value::as_array)
				.map(|symbols| symbols.iter().map(|symbol| js_string(Some(symbol))).collect())
				.unwrap_or_default(),
		};
		let channel = request_body.get("channel").and_then(Value::as_str).unwrap_or(route_channel);

		let (price_feed_ids, results) = self.resolve_and_fetch(&requested_feeds, channel).await?;

		let mut cached_feeds = Vec::with_capacity(results.len());
		for (price_feed_id, result) in price_feed_ids.iter().zip(results) {
			match result {
				Some(cached) => cached_feeds.push(cached),
				None => return Err(RequestError::handle(format!("Price feed not found: {price_feed_id}"))),
			}
		}

		let mut timestamp_us = cached_feeds.first().and_then(|feed| feed.timestamp_us.clone());
		for feed in cached_feeds.iter().skip(1) {
			let candidate = js_bigint(feed.timestamp_us.as_ref()).map_err(RequestError::Defect)?;
			let latest = js_bigint(timestamp_us.as_ref()).map_err(RequestError::Defect)?;
			if candidate > latest {
				timestamp_us = feed.timestamp_us.clone();
			}
		}

		let price_feeds: Vec<Value> = cached_feeds
			.iter()
			.map(|CachedPriceFeed { price_feed, timestamp_us: ts }| {
				let mut out = Object::with_capacity(PYTH_LAZER_SUBSCRIBE_PROPERTIES.len() + 1);
				out.insert("priceFeedId", price_feed.get("priceFeedId").cloned().unwrap_or(Value::Null));
				let feed_update_timestamp = match price_feed.get("feedUpdateTimestamp") {
					Some(value) if !value.is_null() => value.clone(),
					_ => Value::Number(parse_int(&js_string(ts.as_ref()), Some(10))),
				};
				out.insert("feedUpdateTimestamp", feed_update_timestamp);
				for field in PYTH_LAZER_SUBSCRIBE_PROPERTIES {
					if field == "feedUpdateTimestamp" {
						continue;
					}
					out.insert(field, price_feed.get(field).cloned().unwrap_or(Value::Null));
				}
				Value::object(out)
			})
			.collect();

		let mut parsed = Object::with_capacity(2);
		if let Some(timestamp_us) = timestamp_us {
			parsed.insert("timestampUs", timestamp_us);
		}
		parsed.insert("priceFeeds", Value::array(price_feeds));
		let mut response = Object::with_capacity(1);
		response.insert("parsed", Value::object(parsed));
		Ok(ModuleResponse::text(200, stringify(&Value::object(response))))
	}
}

/// `PythLazerModuleService(config, health)`. `create_client` plays
/// `PythLazerClient.create` and resolves once one pool connection is open.
pub async fn pyth_lazer_module_service<F, Fut>(
	config: &PythLazerModuleConfig,
	health: &SocketHealthRegistry,
	create_client: F,
) -> Result<Arc<PythLazerModule>, FailedToCreateLazerClientError>
where
	F: FnOnce(PythLazerClientConfig) -> Fut,
	Fut: Future<Output = Result<Arc<dyn LazerClient>, String>>,
{
	tracing::info!(_name = LOG_NAME, "Initializing Pyth Lazer module");
	describe_metrics();
	let shared = Arc::new(Shared {
		config: config.clone(),
		price_cache: create_price_cache(PriceCacheOptions {
			ttl: Some(config.price_cache_ttl),
			..PriceCacheOptions::default()
		}),
		last_request_to_price_feed: Default::default(),
		state: Mutex::new(State::default()),
		tick_metrics: TickMetrics::new("pyth", &config.name),
		message_lag_ms: metrics::histogram!("pyth_lazer_message_lag_ms"),
	});

	let socket_watch = health.track_module_socket(&config.name, "pyth-lazer");

	let on_pool_error: ErrorCallback = {
		let shared = shared.clone();
		Arc::new(move |error: &LazerError| shared.on_web_socket_pool_error(error))
	};
	let on_ws_error: ErrorCallback = {
		let shared = shared.clone();
		Arc::new(move |error: &LazerError| shared.on_web_socket_error(error))
	};
	let client = create_client(PythLazerClientConfig {
		token: config.pyth_lazer_api_key.clone(),
		metadata_service_url: Some(config.metadata_service_url.clone()),
		web_socket_pool_config: WebSocketPoolConfig {
			urls: Some(config.stream_urls.clone()),
			num_connections: Some(config.num_connections.max(0.0).ceil() as usize),
			on_web_socket_pool_error: Some(on_pool_error),
			on_web_socket_error: Some(on_ws_error),
		},
	})
	.await
	.map_err(|error| FailedToCreateLazerClientError { error })?;

	// create() returns only after one pool connection is up. Later, the
	// module is down only when every connection is down.
	socket_watch.connected();

	let down_watch = socket_watch.clone();
	client.add_all_connections_down_listener(Arc::new(move || {
		down_watch.disconnected();
		tracing::error!(_name = LOG_NAME, "All connections are down for Pyth Lazer client");
	}));
	client.add_connection_restored_listener(Arc::new(move || {
		socket_watch.connected();
		tracing::info!(_name = LOG_NAME, "Pyth Lazer connection restored");
	}));
	client.add_connection_timeout_listener(Arc::new(|connection_index: usize, endpoint: &str| {
		tracing::warn!(
			_name = LOG_NAME,
			connectionIndex = connection_index,
			endpoint = %redact_pyth_lazer_secrets(endpoint),
			"Connection timeout for Pyth Lazer client"
		);
	}));

	let inbound_control = fork_inbound_control(|message: Value| {
		match message.get("type").and_then(Value::as_str) {
			Some("streamUpdated") => {
				tracing::warn!(_name = LOG_NAME, field_message = %stringify(&message), "No parsed message found");
			}
			Some("subscribed" | "subscribedWithInvalidFeedIdsIgnored") => {
				tracing::info!(_name = LOG_NAME, field_message = %stringify(&message), "Pyth Lazer successfully subscribed");
			}
			Some("subscriptionError") => {
				tracing::warn!(
					_name = LOG_NAME,
					subscriptionId = %js_string(message.get("subscriptionId")),
					error = %js_string(message.get("error")),
					"Pyth Lazer subscription error; leaving the active subscription in place"
				);
			}
			Some("error") => {
				tracing::warn!(_name = LOG_NAME, error = %js_string(message.get("error")), "Pyth Lazer error");
			}
			_ => {}
		}
	});

	let inner = Arc::new(Inner {
		shared,
		client: client.clone(),
	});
	let weak: Weak<Inner> = Arc::downgrade(&inner);
	client.add_message_listener(Arc::new(move |value: &Value| match weak.upgrade() {
		Some(inner) => inner.on_message(value, &inbound_control),
		None => Ok(()),
	}));

	Ok(Arc::new(PythLazerModule { inner }))
}

/// Production entry point used by `create_modules`.
pub async fn create(config: &PythLazerModuleConfig, health: &SocketHealthRegistry) -> Result<Arc<dyn ModuleHandlers>, String> {
	let transport: Arc<dyn PoolTransport> = Arc::new(TungstenitePoolTransport);
	let module = pyth_lazer_module_service(config, health, move |client_config| async move {
		let client = PythLazerClient::create(client_config, transport).await?;
		Ok(Arc::new(client) as Arc<dyn LazerClient>)
	})
	.await
	.map_err(|error| error.to_string())?;
	Ok(module)
}

impl PythLazerModule {
	pub fn price_cache(&self) -> &Arc<PriceCache<String, CachedPriceFeed>> {
		&self.inner.shared.price_cache
	}
}

#[async_trait]
impl ModuleHandlers for PythLazerModule {
	async fn start(&self) {
		tracing::info!(_name = LOG_NAME, "Starting Pyth Lazer module");
		let shared = self.inner.shared.clone();

		let now = now_millis();
		let channels: Vec<(Channel, usize)> = {
			let mut state = shared.state.lock();
			let mut last_request = shared.last_request_to_price_feed.lock();
			for price_feed in &shared.config.price_feed_ids {
				state.add_desired_feed(&price_feed.channel, price_feed.id);
				last_request.insert(price_feed_subscription_key(price_feed.id, &price_feed.channel), now);
			}
			state
				.subscriptions
				.iter()
				.filter(|(_, feeds)| !feeds.is_empty())
				.map(|(channel, feeds)| (channel.clone(), feeds.len()))
				.collect()
		};

		for (channel, size) in channels {
			tracing::info!(_name = LOG_NAME, "Subscribing to {size} price feed(s) on {channel}");
			self.inner.send_subscription_for_channel(&channel);
		}

		let cleanup = shared.clone();
		fork_idle_cleanup(ForkIdleCleanupOptions {
			last_request: shared.last_request_to_price_feed.clone(),
			ttl: shared.config.price_feeds_cleanup_ttl,
			interval: shared.config.price_feeds_cleanup_interval,
			on_expire: move |key: String| {
				let channel = channel_from_subscription_key(&key);
				if let Some(price_feed_id) = feed_id_of(price_feed_id_from_subscription_key(&key)) {
					// Note we wait until the next request that grows the desired set
					// to re-subscribe without this price feed.
					let mut state = cleanup.state.lock();
					state.remove_desired_feed(channel, price_feed_id);
					let has_other_rate =
						state.subscriptions.keys().any(|other| state.has_desired_feed(other, price_feed_id));
					if !has_other_rate {
						if let Some(symbol) = state.symbol_by_price_feed_id(price_feed_id).cloned() {
							state.symbol_to_feed_id.shift_remove(&symbol);
						}
					}
				}
				tracing::info!(_name = LOG_NAME, "Cleaning up price feed {key}");
				cleanup.price_cache.delete_price(&key);
				std::future::ready(Ok(()))
			},
		});
	}

	async fn handle_request(&self, route: &Route, params: &Params, request: &ModuleRequest) -> ModuleResponse {
		let RouteKind::PythLazer { fetch_from_module, channel } = &route.kind else {
			let error = FailedToHandleRequest {
				msg: "Route is not a Pyth Lazer module".to_string(),
			};
			return ModuleResponse::error(&error, 500);
		};

		let result = match fetch_from_module {
			Some(fetch_from_module) => self.inner.handle_path_request(fetch_from_module, channel, params).await,
			None => self.inner.handle_latest_price_request(channel, request.body.as_deref()).await,
		};
		result.unwrap_or_else(RequestError::into_response)
	}
}
