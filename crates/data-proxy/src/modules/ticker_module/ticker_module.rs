use std::fmt::Debug;
use std::hash::Hash;
use std::sync::Arc;

use async_trait::async_trait;
use futures_util::future::join_all;

use super::errors::FailedToHandleTickerRequestError;
use crate::config::config_parser::{Route, RouteKind};
use crate::config::ticker_module_config::TickerModuleBase;
use crate::constants::HAS_PRICE_KEY;
use crate::js::json::{stringify, Object, Value};
use crate::js::number::{js_trim, number_to_string};
use crate::modules::module::{FailedToHandleRequest, ModuleHandlers, ModuleRequest, ModuleResponse};
use crate::modules::shared::json::spread_object;
use crate::modules::shared::now_millis;
use crate::modules::shared::price_cache::{create_price_cache, PriceCache, PriceCacheApply, PriceCacheOptions};
use crate::modules::shared::venue_ws::{ReconnectSchedule, VenueWs};
use crate::modules::shared::ws_transport::{TungsteniteTransport, WsTransport};
use crate::utils::idle_cleanup::{fork_idle_cleanup, ForkIdleCleanupOptions, LastRequest};
use crate::utils::match_route_path::Params;
use crate::utils::replace_params::replace_params;

/// A cached ticker frame; responses spread its JSON value.
pub trait TickerFrame: Clone + Send + Sync + 'static {
	fn as_value(&self) -> &Value;
}

impl TickerFrame for Value {
	fn as_value(&self) -> &Value {
		self
	}
}

/// What the WS clients of a ticker module are built with. Tests swap in a fake transport.
#[derive(Clone)]
pub struct TickerDeps {
	pub transport: Arc<dyn WsTransport>,
	pub reconnect_schedule: Option<ReconnectSchedule>,
}

impl Default for TickerDeps {
	fn default() -> Self {
		TickerDeps {
			transport: TungsteniteTransport::shared(),
			reconnect_schedule: None,
		}
	}
}

/// `parseUppercaseSymbol`.
pub fn parse_uppercase_symbol(token: &str) -> Option<String> {
	Some(token.to_uppercase())
}

/// `(prev, next, now)`, where `now` is the clock in milliseconds read on each write.
pub type TickerModuleCacheApply<F> = Arc<dyn Fn(Option<&F>, F, f64) -> F + Send + Sync>;

/// On a cache hit, produces the value to return and store. `None` keeps the
/// cached frame as it is (the TS function returned the same object).
pub type TickerModuleCachePostReadUpdate<F> = Arc<dyn Fn(&F, f64) -> Option<F> + Send + Sync>;

pub type CreateWs<K, F> = Box<dyn FnOnce(Arc<PriceCache<K, F>>) -> Arc<dyn VenueWs<K>> + Send>;

pub struct CreateTickerModuleServiceParams<K, F> {
	pub venue: &'static str,
	/// The route `type` this module serves.
	pub route_type: &'static str,
	pub identity_field: &'static str,
	pub config: TickerModuleBase,
	pub parse_key: fn(&str) -> Option<K>,
	pub create_ws: CreateWs<K, F>,
	/// Custom cache apply, used when replacing the cached frame with the incoming one is not enough.
	pub cache_apply: Option<TickerModuleCacheApply<F>>,
	pub cache_post_read_update: Option<TickerModuleCachePostReadUpdate<F>>,
	/// `extraInitLog: { streamType }`.
	pub stream_type: Option<String>,
}

fn title_case(venue: &str) -> String {
	let mut chars = venue.chars();
	match chars.next() {
		Some(first) => first.to_uppercase().chain(chars).collect(),
		None => String::new(),
	}
}

fn fetch_from_module<'a>(route: &'a Route, route_type: &str) -> Option<&'a str> {
	if route.type_name() != route_type {
		return None;
	}
	match &route.kind {
		RouteKind::Binance { fetch_from_module }
		| RouteKind::Bybit { fetch_from_module }
		| RouteKind::Lighter { fetch_from_module }
		| RouteKind::Okx { fetch_from_module } => Some(fetch_from_module),
		_ => None,
	}
}

/// HTTP + cache + idle-cleanup loop shared by public ticker modules. Venue
/// protocol stays in each `create_ws`; `parse_key` turns request tokens into
/// cache/subscribe keys.
pub struct TickerModuleService<K, F> {
	venue: &'static str,
	route_type: &'static str,
	identity_field: &'static str,
	config: TickerModuleBase,
	parse_key: fn(&str) -> Option<K>,
	cache_post_read_update: Option<TickerModuleCachePostReadUpdate<F>>,
	cache: Arc<PriceCache<K, F>>,
	ws: Arc<dyn VenueWs<K>>,
	last_request_to_key: LastRequest<K>,
}

/// `createTickerModuleService(params)`.
pub fn create_ticker_module_service<K, F>(params: CreateTickerModuleServiceParams<K, F>) -> Arc<TickerModuleService<K, F>>
where
	K: Eq + Hash + Clone + Debug + Send + Sync + 'static,
	F: TickerFrame,
{
	let CreateTickerModuleServiceParams {
		venue,
		route_type,
		identity_field,
		config,
		parse_key,
		create_ws,
		cache_apply,
		cache_post_read_update,
		stream_type,
	} = params;

	match &stream_type {
		// Logged before `start()`'s `annotateLogs("_name", venue)` scope.
		Some(stream_type) => tracing::info!(
			name = %config.name,
			wsUrl = %config.ws_url,
			streamType = %stream_type,
			"Initializing {venue} module"
		),
		None => tracing::info!(name = %config.name, wsUrl = %config.ws_url, "Initializing {venue} module"),
	}

	let apply: Option<PriceCacheApply<F>> = cache_apply.map(|cache_apply| -> PriceCacheApply<F> {
		Arc::new(move |prev: Option<&F>, next: F| cache_apply(prev, next, now_millis()))
	});
	let cache = create_price_cache(PriceCacheOptions {
		apply,
		ttl: Some(config.price_cache_ttl),
		timeout: Some(config.price_wait_timeout),
	});
	let ws = create_ws(cache.clone());
	Arc::new(TickerModuleService {
		venue,
		route_type,
		identity_field,
		config,
		parse_key,
		cache_post_read_update,
		cache,
		ws,
		last_request_to_key: Default::default(),
	})
}

impl<K, F> TickerModuleService<K, F>
where
	K: Eq + Hash + Clone + Debug + Send + Sync + 'static,
	F: TickerFrame,
{
	pub fn cache(&self) -> &Arc<PriceCache<K, F>> {
		&self.cache
	}

	pub fn ws(&self) -> &Arc<dyn VenueWs<K>> {
		&self.ws
	}

	async fn lookup(&self, key: &K, healthy: bool) -> Option<F> {
		let post_read = match &self.cache_post_read_update {
			Some(post_read) if healthy => post_read,
			_ => return self.cache.get_or_wait_price(key).await,
		};
		let cached = self.cache.get_or_wait_price(key).await?;
		match post_read(&cached, now_millis()) {
			None => Some(cached),
			Some(kept) => {
				self.cache.replace_cached(key, kept.clone());
				Some(kept)
			}
		}
	}

	async fn respond(&self, route: &Route, params: &Params) -> ModuleResponse {
		let Some(fetch_from_module) = fetch_from_module(route, self.route_type) else {
			let error = FailedToHandleRequest {
				msg: format!("Route is not a {} module", title_case(self.venue)),
			};
			return ModuleResponse::error(&error, 500);
		};

		let replaced = replace_params(fetch_from_module, Some(params));
		let requested_tokens: Vec<&str> =
			replaced.split(',').map(js_trim).filter(|token| !token.is_empty()).collect();

		if requested_tokens.len() as f64 > self.config.max_symbols_per_request {
			let error = FailedToHandleTickerRequestError {
				error: format!(
					"Too many symbols, max is {} but got {}",
					number_to_string(self.config.max_symbols_per_request),
					requested_tokens.len()
				),
				status: 400.0,
				module_name: self.config.name.clone(),
			};
			return ModuleResponse::error(&error, 400);
		}

		let requested: Vec<(&str, Option<K>)> =
			requested_tokens.iter().map(|token| (*token, (self.parse_key)(token))).collect();

		let now = now_millis();
		let healthy: Vec<bool> = if self.ws.tracks_key_health() {
			requested
				.iter()
				.map(|(_, key)| match key {
					None => true,
					Some(key) => !self.ws.key_has_error(key),
				})
				.collect()
		} else {
			vec![!self.ws.has_error(); requested.len()]
		};

		let mut new_keys: Vec<K> = Vec::new();
		{
			let mut last_request = self.last_request_to_key.lock();
			for (_, key) in &requested {
				let Some(key) = key else {
					continue;
				};
				if last_request.insert(key.clone(), now).is_none() {
					new_keys.push(key.clone());
				}
			}
		}
		if !new_keys.is_empty() {
			self.ws.subscribe(&new_keys);
		}

		let results = join_all(requested.iter().zip(&healthy).map(|((_, key), healthy)| async move {
			match key {
				None => None,
				Some(key) => self.lookup(key, *healthy).await,
			}
		}))
		.await;

		let mut prices = Vec::with_capacity(requested.len());
		for (((token, _), result), healthy) in requested.iter().zip(results).zip(&healthy) {
			let price = match result {
				Some(frame) if *healthy => {
					let mut price = spread_object(frame.as_value());
					price.insert(self.identity_field, Value::from(*token));
					price.insert(HAS_PRICE_KEY, Value::Bool(true));
					price
				}
				_ => {
					let mut price = Object::with_capacity(2);
					price.insert(self.identity_field, Value::from(*token));
					price.insert(HAS_PRICE_KEY, Value::Bool(false));
					price
				}
			};
			prices.push(Value::object(price));
		}
		ModuleResponse::json(stringify(&Value::array(prices)))
	}
}

#[async_trait]
impl<K, F> ModuleHandlers for TickerModuleService<K, F>
where
	K: Eq + Hash + Clone + Debug + Send + Sync + 'static,
	F: TickerFrame,
{
	async fn start(&self) {
		tracing::info!(_name = self.venue, name = %self.config.name, "Starting {} module", self.venue);
		self.ws.start();

		if !self.config.subscription_symbols.is_empty() {
			let now = now_millis();
			let mut seeded = Vec::new();
			{
				let mut last_request = self.last_request_to_key.lock();
				for token in &self.config.subscription_symbols {
					let Some(key) = (self.parse_key)(token) else {
						continue;
					};
					if last_request.insert(key.clone(), now).is_none() {
						seeded.push(key);
					}
				}
			}
			if !seeded.is_empty() {
				self.ws.subscribe(&seeded);
			}
		}

		let venue = self.venue;
		let cache = self.cache.clone();
		let ws = self.ws.clone();
		fork_idle_cleanup(ForkIdleCleanupOptions {
			last_request: self.last_request_to_key.clone(),
			ttl: self.config.symbols_cleanup_ttl,
			interval: self.config.symbols_cleanup_interval,
			on_expire: move |key: K| {
				tracing::info!(_name = venue, key = ?key, "Cleaning up idle key");
				cache.delete_price(&key);
				ws.unsubscribe(std::slice::from_ref(&key));
				std::future::ready(Ok(()))
			},
		});
	}

	async fn handle_request(&self, route: &Route, params: &Params, _request: &ModuleRequest) -> ModuleResponse {
		self.respond(route, params).await
	}
}
