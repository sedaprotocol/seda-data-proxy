use std::sync::{Arc, Weak};
use std::time::Instant;

use ahash::HashMap;
use async_trait::async_trait;
use futures_util::future::join_all;
use parking_lot::Mutex;
use tokio::sync::mpsc;

use super::errors::FailedToHandleLoTechRequestError;
use super::schema::LO_TECH_SUBSCRIPTION_FAILURE_CODE;
use super::ws_client::{make_lo_tech_web_socket_service, LoTechWebSocketService, LoTechWebSocketServiceDeps, LoTechWsConfig};
use crate::config::config_parser::{Route, RouteKind};
use crate::config::lo_tech_module_config::{
	assert_supported_lo_tech_exchange, LoTechModuleConfig, LO_TECH_EXCHANGE_PATH_PARAM,
};
use crate::constants::HAS_PRICE_KEY;
use crate::js::json::{stringify, Object, Value};
use crate::js::number::number_to_string;
use crate::modules::module::{FailedToHandleRequest, ModuleHandlers, ModuleRequest, ModuleResponse};
use crate::modules::shared::json::spread_object;
use crate::modules::shared::now_millis;
use crate::modules::shared::price_cache::{create_price_cache, PriceCache, PriceCacheOptions};
use crate::modules::shared::tick_metrics::TickMetrics;
use crate::services::socket_health::SocketHealthRegistry;
use crate::utils::idle_cleanup::{fork_idle_cleanup, ForkIdleCleanupOptions, LastRequest};
use crate::utils::match_route_path::Params;
use crate::utils::replace_params::replace_params;

/// `${exchange}:${symbol}`.
pub type PriceFeedKey = String;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PriceFeedSubscription {
	pub symbol: String,
	pub exchange: String,
}

pub fn price_feed_key(exchange: &str, symbol: &str) -> PriceFeedKey {
	format!("{exchange}:{symbol}")
}

/// `parsePriceFeedKey(key)`: splits at the first `:`.
pub fn parse_price_feed_key(key: &str) -> PriceFeedSubscription {
	match key.find(':') {
		Some(index) => PriceFeedSubscription {
			exchange: key[..index].to_string(),
			symbol: key[index + 1..].to_string(),
		},
		// `indexOf` is -1: `slice(0, -1)` and `slice(0)`.
		None => {
			let mut exchange = key.to_string();
			exchange.pop();
			PriceFeedSubscription {
				exchange,
				symbol: key.to_string(),
			}
		}
	}
}

/// `resolveLoTechExchange`: the exchange from the required path parameter.
pub fn resolve_lo_tech_exchange(
	exchange: Option<&str>,
	supported_exchanges: &[String],
) -> Result<String, FailedToHandleLoTechRequestError> {
	let exchange = match exchange {
		None | Some("") => {
			return Err(FailedToHandleLoTechRequestError {
				error: format!("Missing required \"{LO_TECH_EXCHANGE_PATH_PARAM}\" path parameter"),
			})
		}
		Some(exchange) => exchange,
	};
	assert_supported_lo_tech_exchange(exchange, supported_exchanges)
		.map_err(|error| FailedToHandleLoTechRequestError { error })?;
	Ok(exchange.to_string())
}

/// Price feed id that a JSON number refers to, if any.
fn feed_id(id: f64) -> Option<u64> {
	(id >= 0.0 && id.fract() == 0.0 && id <= 9_007_199_254_740_991.0).then_some(id as u64)
}

#[derive(Default)]
struct Feeds {
	/// Monotonically increasing counter for price feed IDs.
	latest_price_feed_id: u64,
	/// Price feed IDs to cache keys. (Used to process acks)
	price_feed_ids: HashMap<u64, PriceFeedKey>,
	/// Subscribed price feed keys to price feed IDs.
	price_feeds: HashMap<PriceFeedKey, u64>,
}

impl Feeds {
	fn next_id(&mut self, key: PriceFeedKey) -> u64 {
		let id = self.latest_price_feed_id;
		self.latest_price_feed_id += 1;
		self.price_feed_ids.insert(id, key);
		id
	}
}

struct Shared {
	config: LoTechModuleConfig,
	health: SocketHealthRegistry,
	feeds: Mutex<Feeds>,
	new_price_feeds: mpsc::UnboundedSender<PriceFeedSubscription>,
	/// Timestamp of the last request to the price feed. (Used for cleanup)
	last_request_to_price_feed: LastRequest<PriceFeedKey>,
	price_cache: Arc<PriceCache<PriceFeedKey, Value>>,
	ws_by_exchange: Mutex<HashMap<String, LoTechWebSocketService>>,
	tick_metrics: TickMetrics,
	this: Weak<Shared>,
}

impl Shared {
	fn handle_data_message(&self, exchange: &str, data: Value) {
		let started = Instant::now();
		let Some(symbol) = data.get("symbol").and_then(Value::as_str) else {
			return;
		};
		let key = price_feed_key(exchange, symbol);
		if !self.feeds.lock().price_feeds.contains_key(&key) {
			return;
		}
		self.price_cache.set_price_sync(key, data);
		self.tick_metrics.record(started.elapsed().as_secs_f64() * 1000.0, 1);
	}

	fn handle_ack_message(&self, msg: Value) {
		tracing::debug!(_name = "lo-tech", msg = %stringify(&msg), "handling ack");
		let id = msg.get("ack").and_then(|ack| ack.get("id")).and_then(Value::as_f64).and_then(feed_id);
		let mut feeds = self.feeds.lock();
		let Some(key) = id.and_then(|id| feeds.price_feed_ids.get(&id).cloned()) else {
			drop(feeds);
			tracing::warn!(_name = "lo-tech", msg = %stringify(&msg), "Received ack for unknown price feed ID");
			return;
		};
		feeds.price_feeds.insert(key.clone(), id.unwrap_or_default());
		drop(feeds);
		self.last_request_to_price_feed.lock().insert(key, now_millis());
	}

	fn handle_error_message(&self, msg: Value) {
		let error = msg.get("error");
		let code = error.and_then(|error| error.get("code")).and_then(Value::as_f64);
		if code == Some(LO_TECH_SUBSCRIPTION_FAILURE_CODE) {
			let id = error.and_then(|error| error.get("id")).cloned().unwrap_or(Value::Null);
			let failures = error
				.and_then(|error| error.get("info"))
				.and_then(|info| info.get("failures"))
				.cloned()
				.unwrap_or(Value::Null);
			tracing::info!(_name = "lo-tech", id = %stringify(&id), failures = %stringify(&failures), "Subscription request failed");
			// Unsubscribe requests carry no id, so their failures have none either.
			if let Some(id) = id.as_f64().and_then(feed_id) {
				self.feeds.lock().price_feed_ids.remove(&id);
			}
			return;
		}
		tracing::warn!(_name = "lo-tech", msg = %stringify(&msg), "Unexpected LO:TECH error message");
	}

	/// LO:TECH forgets subscriptions when the socket closes. Forget them here too and
	/// queue a resubscribe so the new socket subscribes again. Cached prices are kept
	/// and keep being served until the resubscribed feeds deliver fresh ones.
	fn handle_disconnect(&self, exchange: &str) {
		let mut feeds = self.feeds.lock();
		let dropped: Vec<(PriceFeedKey, u64)> = feeds
			.price_feeds
			.iter()
			.filter(|(key, _)| parse_price_feed_key(key).exchange == exchange)
			.map(|(key, id)| (key.clone(), *id))
			.collect();
		for (_, id) in &dropped {
			feeds.price_feed_ids.remove(id);
		}
		if dropped.is_empty() {
			return;
		}
		for (key, _) in &dropped {
			feeds.price_feeds.remove(key);
		}
		drop(feeds);

		tracing::error!(
			_name = "lo-tech",
			fatal = true,
			exchange = %exchange,
			count = dropped.len(),
			"LO:TECH websocket closed; serving cached prices and resubscribing price feeds"
		);
		for (key, _) in dropped {
			let _ = self.new_price_feeds.send(parse_price_feed_key(&key));
		}
	}

	fn get_or_create_ws(&self, exchange: &str) -> LoTechWebSocketService {
		let mut ws_by_exchange = self.ws_by_exchange.lock();
		if let Some(existing) = ws_by_exchange.get(exchange) {
			return existing.clone();
		}
		tracing::info!(_name = "lo-tech", exchange = %exchange, "Creating LO:TECH websocket connection for exchange");

		let handler = |f: fn(&Shared, &str, Value)| {
			let this = self.this.clone();
			let exchange = exchange.to_string();
			Box::new(move |value: Value| {
				if let Some(this) = this.upgrade() {
					f(&this, &exchange, value);
				}
			}) as Box<dyn Fn(Value) + Send + Sync>
		};
		let on_disconnected = {
			let this = self.this.clone();
			let exchange = exchange.to_string();
			Box::new(move || {
				if let Some(this) = this.upgrade() {
					this.handle_disconnect(&exchange);
				}
			}) as Box<dyn Fn() + Send + Sync>
		};
		let ws = make_lo_tech_web_socket_service(LoTechWebSocketServiceDeps {
			config: LoTechWsConfig {
				name: self.config.name.clone(),
				base_url: self.config.base_url.clone(),
				lo_tech_api_key: self.config.lo_tech_api_key.clone(),
				reconnect_delay_ms: self.config.reconnect_delay_ms,
			},
			exchange: exchange.to_string(),
			socket_health: self.health.clone(),
			on_disconnected: Some(on_disconnected),
			handle_data_message: handler(|this, exchange, data| this.handle_data_message(exchange, data)),
			handle_ack_message: handler(|this, _, msg| this.handle_ack_message(msg)),
			handle_error_message: handler(|this, _, msg| this.handle_error_message(msg)),
		});
		ws_by_exchange.insert(exchange.to_string(), ws.clone());
		ws
	}

	fn subscribe_price_on_exchange(&self, exchange: &str, symbol: &str, price_feed_id: u64) {
		self.get_or_create_ws(exchange).subscribe_price(symbol, price_feed_id);
	}

	fn unsubscribe_price_on_exchange(&self, exchange: &str, symbol: &str) {
		let ws = self.ws_by_exchange.lock().get(exchange).cloned();
		match ws {
			Some(ws) => ws.unsubscribe_price(symbol),
			None => tracing::error!(
				_name = "lo-tech",
				exchange = %exchange,
				symbol = %symbol,
				"No LO:TECH websocket connection for exchange"
			),
		}
	}

	fn subscribe_new_price_feed(&self, subscription: &PriceFeedSubscription) {
		let PriceFeedSubscription { symbol, exchange } = subscription;
		tracing::info!(_name = "lo-tech", "Subscribing to price feed {symbol} on {exchange}");
		let id = self.feeds.lock().next_id(price_feed_key(exchange, symbol));
		self.subscribe_price_on_exchange(exchange, symbol, id);
	}
}

pub struct LoTechModuleService {
	shared: Arc<Shared>,
	new_price_feed_queue: Mutex<Option<mpsc::UnboundedReceiver<PriceFeedSubscription>>>,
}

pub fn create(config: &LoTechModuleConfig, health: &SocketHealthRegistry) -> Arc<dyn ModuleHandlers> {
	lo_tech_module_service(config, health)
}

/// `LoTechModuleService(config, health)`. Opens a socket for every exchange in
/// `priceFeeds` and queues their subscriptions.
pub fn lo_tech_module_service(config: &LoTechModuleConfig, health: &SocketHealthRegistry) -> Arc<LoTechModuleService> {
	tracing::info!(_name = "lo-tech", "Initializing LO:TECH module");
	let (new_price_feeds, queue) = mpsc::unbounded_channel();
	let shared = Arc::new_cyclic(|this| Shared {
		config: config.clone(),
		health: health.clone(),
		feeds: Mutex::new(Feeds::default()),
		new_price_feeds,
		last_request_to_price_feed: Default::default(),
		price_cache: create_price_cache(PriceCacheOptions {
			ttl: Some(config.price_cache_ttl),
			..Default::default()
		}),
		ws_by_exchange: Mutex::new(HashMap::default()),
		tick_metrics: TickMetrics::new("lo-tech", &config.name),
		this: this.clone(),
	});

	for price_feed in &config.price_feeds {
		let id = shared.feeds.lock().next_id(price_feed_key(&price_feed.exchange, &price_feed.symbol));
		tracing::info!(
			_name = "lo-tech",
			"Subscribing to price feed {} on {}",
			price_feed.symbol,
			price_feed.exchange
		);
		shared.subscribe_price_on_exchange(&price_feed.exchange, &price_feed.symbol, id);
	}

	Arc::new(LoTechModuleService {
		shared,
		new_price_feed_queue: Mutex::new(Some(queue)),
	})
}

impl LoTechModuleService {
	pub fn price_cache(&self) -> &Arc<PriceCache<PriceFeedKey, Value>> {
		&self.shared.price_cache
	}

	fn handle(&self, route: &Route, params: &Params) -> Result<(Vec<String>, String), ModuleResponse> {
		let RouteKind::LoTech { fetch_from_module } = &route.kind else {
			let error = FailedToHandleRequest {
				msg: "Route is not a LO:TECH module".into(),
			};
			return Err(ModuleResponse::error(&error, 500));
		};
		tracing::debug!(_name = "lo-tech", route = %route.base.path, params = ?params, "Handling LO:TECH request");

		let symbols: Vec<String> = replace_params(fetch_from_module, Some(params)).split(',').map(str::to_string).collect();
		let config = &self.shared.config;
		if symbols.len() as f64 > config.max_feeds_per_request {
			let error = FailedToHandleLoTechRequestError {
				error: format!(
					"Too many symbols requested, max is {} but got {}",
					number_to_string(config.max_feeds_per_request),
					symbols.len()
				),
			};
			return Err(ModuleResponse::error(&error, 400));
		}

		let exchange =
			resolve_lo_tech_exchange(params.get(LO_TECH_EXCHANGE_PATH_PARAM).map(String::as_str), &config.supported_exchanges)
				.map_err(|error| ModuleResponse::error(&error, FailedToHandleLoTechRequestError::STATUS))?;
		Ok((symbols, exchange))
	}

	async fn respond(&self, route: &Route, params: &Params) -> ModuleResponse {
		let (symbols, exchange) = match self.handle(route, params) {
			Ok(request) => request,
			Err(response) => return response,
		};
		let shared = &self.shared;
		let now = now_millis();
		let keys: Vec<PriceFeedKey> = symbols.iter().map(|symbol| price_feed_key(&exchange, symbol)).collect();

		// Subscribe to the symbols that we have not subscribed to yet.
		for (symbol, key) in symbols.iter().zip(&keys) {
			if !shared.feeds.lock().price_feeds.contains_key(key) {
				let _ = shared.new_price_feeds.send(PriceFeedSubscription {
					symbol: symbol.clone(),
					exchange: exchange.clone(),
				});
			}
			shared.last_request_to_price_feed.lock().insert(key.clone(), now);
		}

		let prices = join_all(keys.iter().map(|key| shared.price_cache.get_or_wait_price(key))).await;

		let responses = symbols
			.iter()
			.zip(prices)
			.map(|(symbol, price)| match price {
				None => {
					let mut response = Object::with_capacity(2);
					response.insert("symbol", Value::from(symbol.as_str()));
					response.insert(HAS_PRICE_KEY, Value::Bool(false));
					Value::object(response)
				}
				Some(price) => {
					let mut response = spread_object(&price);
					response.insert(HAS_PRICE_KEY, Value::Bool(true));
					Value::object(response)
				}
			})
			.collect();
		ModuleResponse::text(200, stringify(&Value::array(responses)))
	}
}

#[async_trait]
impl ModuleHandlers for LoTechModuleService {
	async fn start(&self) {
		tracing::info!(_name = "lo-tech", "Starting LO:TECH module");

		// Background task for handling new price feed subscriptions
		if let Some(mut queue) = self.new_price_feed_queue.lock().take() {
			let this = Arc::downgrade(&self.shared);
			tokio::spawn(async move {
				while let Some(subscription) = queue.recv().await {
					let Some(shared) = this.upgrade() else {
						return;
					};
					shared.subscribe_new_price_feed(&subscription);
				}
			});
		}

		let this = Arc::downgrade(&self.shared);
		fork_idle_cleanup(ForkIdleCleanupOptions {
			last_request: self.shared.last_request_to_price_feed.clone(),
			ttl: self.shared.config.price_feeds_cleanup_ttl,
			interval: self.shared.config.price_feeds_cleanup_interval,
			on_expire: move |key: PriceFeedKey| {
				if let Some(shared) = this.upgrade() {
					let PriceFeedSubscription { exchange, symbol } = parse_price_feed_key(&key);
					tracing::info!(_name = "lo-tech", symbol = %symbol, exchange = %exchange, "Cleaning up idle price feed");
					shared.price_cache.delete_price(&key);

					let price_feed_id = shared.feeds.lock().price_feeds.get(&key).copied();
					match price_feed_id {
						Some(price_feed_id) => {
							shared.unsubscribe_price_on_exchange(&exchange, &symbol);
							let mut feeds = shared.feeds.lock();
							feeds.price_feeds.remove(&key);
							feeds.price_feed_ids.remove(&price_feed_id);
						}
						None => tracing::error!(
							_name = "lo-tech",
							symbol = %symbol,
							exchange = %exchange,
							"Failed to find price feed ID for symbol"
						),
					}
				}
				std::future::ready(Ok(()))
			},
		});
	}

	async fn handle_request(&self, route: &Route, params: &Params, _request: &ModuleRequest) -> ModuleResponse {
		self.respond(route, params).await
	}
}
