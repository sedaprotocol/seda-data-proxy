use std::sync::Arc;

use async_trait::async_trait;

use super::errors::FailedToHandleHydromancerRequestError;
use super::rest_fallback::{execute_hydromancer_rest_request, fetch_asset_contexts_from_rest};
use super::ws_client::{create_hydromancer_ws, CreateHydromancerWsOptions, HydromancerChannel, HydromancerWs, VENUE};
use crate::config::config_parser::{Route, RouteKind};
use crate::config::hydromancer_module_config::{parse_hydromancer_body, HydromancerModuleConfig};
use crate::js::json::{stringify, Object, Value};
use crate::js::number::{js_trim, number_to_string};
use crate::modules::module::{FailedToHandleRequest, ModuleHandlers, ModuleRequest, ModuleResponse};
use crate::modules::shared::freshness_cache::{create_freshness_cache, FreshnessCache};
use crate::modules::shared::now_millis;
use crate::modules::shared::price_cache::{create_price_cache, PriceCache, PriceCacheApply, PriceCacheOptions};
use crate::modules::shared::venue_ws::{ReconnectSchedule, StartHandle};
use crate::modules::shared::ws_transport::{TungsteniteTransport, WsTransport};
use crate::services::socket_health::SocketHealthRegistry;
use crate::utils::idle_cleanup::{fork_idle_cleanup, ForkIdleCleanupOptions, LastRequest};
use crate::utils::match_route_path::Params;

/// Trades whose execution time is inside the window. `None` when every trade
/// is kept (the TS function returned the same array).
pub fn retain_trades_within_window(trades: &[Value], keep_millis: f64, now: f64) -> Option<Vec<Value>> {
	let cutoff = now - keep_millis;
	let in_window = |trade: &Value| trade.get("time").and_then(Value::as_f64).is_some_and(|time| time >= cutoff);
	if trades.iter().all(in_window) {
		return None;
	}
	Some(trades.iter().filter(|trade| in_window(trade)).cloned().collect())
}

/// The trades cache `apply`: appends the incoming trades and drops those
/// outside `keep_millis` of the clock.
pub fn trades_cache_apply(keep_millis: f64) -> PriceCacheApply<Value> {
	Arc::new(move |prev: Option<&Value>, next: Value| {
		let combined: Vec<Value> = match prev.and_then(Value::as_array) {
			None => next.as_array().cloned().unwrap_or_default(),
			Some(prev) => prev.iter().chain(next.as_array().into_iter().flatten()).cloned().collect(),
		};
		Value::array(retain_trades_within_window(&combined, keep_millis, now_millis()).unwrap_or(combined))
	})
}

/// What the WS client is built with. Tests swap in a fake transport.
#[derive(Clone)]
pub struct HydromancerDeps {
	pub transport: Arc<dyn WsTransport>,
	pub reconnect_schedule: Option<ReconnectSchedule>,
}

impl Default for HydromancerDeps {
	fn default() -> Self {
		HydromancerDeps {
			transport: TungsteniteTransport::shared(),
			reconnect_schedule: None,
		}
	}
}

pub fn create(config: &HydromancerModuleConfig, health: &SocketHealthRegistry) -> Arc<dyn ModuleHandlers> {
	hydromancer_module_service(config, health, HydromancerDeps::default())
}

pub struct HydromancerModule {
	config: HydromancerModuleConfig,
	cache: Arc<FreshnessCache<String, Value>>,
	book_cache: Arc<PriceCache<String, Value>>,
	trades_cache: Arc<PriceCache<String, Value>>,
	ws: Arc<HydromancerWs>,
	trades_keep_millis: f64,
	asset_ctx_stale_after_millis: f64,
	last_request_to_coin: LastRequest<String>,
	last_request_to_book_coin: LastRequest<String>,
	last_request_to_trades_coin: LastRequest<String>,
	tasks: StartHandle,
}

/// `HydromancerModuleService(config, health)`.
pub fn hydromancer_module_service(
	config: &HydromancerModuleConfig,
	health: &SocketHealthRegistry,
	deps: HydromancerDeps,
) -> Arc<HydromancerModule> {
	tracing::info!(
		_name = VENUE,
		name = %config.name,
		wsUrl = %config.ws_url,
		restBaseUrl = %config.rest_base_url,
		"Initializing Hydromancer module"
	);

	// Three caches with deliberately different shapes.
	// assetContext is freshness-keyed: a stale read falls back to a REST fetch.
	// l2Book is waiter-keyed: a request waits briefly and returns null on timeout.
	// trades is waiter-keyed too, and each coin keeps trades executed inside tradesKeepSeconds.
	let cache = Arc::new(create_freshness_cache::<String, Value>());
	let book_cache = create_price_cache(PriceCacheOptions {
		timeout: Some(config.l2_book_wait_timeout),
		ttl: Some(config.price_cache_ttl),
		apply: None,
	});
	let trades_keep_millis = config.trades_keep_seconds * 1000.0;
	let trades_cache = create_price_cache(PriceCacheOptions {
		timeout: Some(config.trades_wait_timeout),
		ttl: Some(config.price_cache_ttl),
		apply: Some(trades_cache_apply(trades_keep_millis)),
	});
	let ws = create_hydromancer_ws(
		config,
		cache.clone(),
		book_cache.clone(),
		trades_cache.clone(),
		health,
		CreateHydromancerWsOptions {
			reconnect_schedule: deps.reconnect_schedule,
			transport: deps.transport,
		},
	);
	Arc::new(HydromancerModule {
		config: config.clone(),
		cache,
		book_cache,
		trades_cache,
		ws,
		trades_keep_millis,
		asset_ctx_stale_after_millis: config.stale_after.to_millis(),
		last_request_to_coin: Default::default(),
		last_request_to_book_coin: Default::default(),
		last_request_to_trades_coin: Default::default(),
		tasks: StartHandle::default(),
	})
}

/// Normalizes coins and expands comma-separated values
/// (e.g. `"BTC,ETH"` or `["BTC,ETH"]` from multi-route path params).
fn expand_coins(tokens: &Value) -> Vec<String> {
	let tokens: Vec<&str> = match tokens {
		Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
		other => other.as_str().into_iter().collect(),
	};
	tokens
		.into_iter()
		.flat_map(|token| token.split(','))
		.map(js_trim)
		.filter(|coin| !coin.is_empty())
		.map(str::to_string)
		.collect()
}

fn json_response(value: &Value) -> ModuleResponse {
	ModuleResponse::json(stringify(value))
}

impl HydromancerModule {
	pub fn ws(&self) -> &Arc<HydromancerWs> {
		&self.ws
	}

	fn prepare_request(
		&self,
		coins: &[String],
		max: f64,
		channel: HydromancerChannel,
		last_request: &LastRequest<String>,
	) -> Result<(f64, Object), FailedToHandleHydromancerRequestError> {
		if coins.len() as f64 > max {
			return Err(FailedToHandleHydromancerRequestError::new(
				format!("Too many coins, max is {} but got {}", number_to_string(max), coins.len()),
				400,
			));
		}

		let now = now_millis();
		for coin in coins {
			self.ws.subscribe(channel, coin);
			last_request.lock().insert(coin.clone(), now);
		}

		// Pre-seed the response so the shape matches Hydromancer's native /info (one key per coin)
		let mut resolved = Object::with_capacity(coins.len());
		for coin in coins {
			resolved.insert(coin.as_str(), Value::Null);
		}
		Ok((now, resolved))
	}

	async fn handle_asset_context_request(
		&self,
		single: bool,
		coins: Vec<String>,
	) -> Result<ModuleResponse, FailedToHandleHydromancerRequestError> {
		let (now, mut resolved) = self.prepare_request(
			&coins,
			self.config.max_coins_per_request,
			HydromancerChannel::ActiveAssetCtx,
			&self.last_request_to_coin,
		)?;
		let socket_healthy = !self.ws.has_error();

		let mut to_fetch: Vec<String> = Vec::new();
		for coin in &coins {
			if socket_healthy {
				if let Some(fresh) = self.cache.get(coin, self.asset_ctx_stale_after_millis, now) {
					resolved.insert(coin.as_str(), fresh);
					continue;
				}
			}
			to_fetch.push(coin.clone());
		}

		if !to_fetch.is_empty() {
			tracing::debug!(
				_name = VENUE,
				restFallbackReason = if socket_healthy { "stale-cache" } else { "socket-error" },
				"Hydromancer assetContext REST fallback"
			);
			let rest_batch = fetch_asset_contexts_from_rest(&self.config, &to_fetch).await?;
			for coin in &to_fetch {
				let Some(ctx) = rest_batch.get(coin).filter(|ctx| !ctx.is_null()) else {
					continue;
				};
				self.cache.set(coin.clone(), ctx.clone(), now);
				resolved.insert(coin.as_str(), ctx.clone());
			}
		}

		if single {
			return Ok(json_response(resolved.get(&coins[0]).unwrap_or(&Value::Null)));
		}
		Ok(json_response(&Value::object(resolved)))
	}

	async fn handle_l2_book_request(&self, coins: Vec<String>) -> Result<ModuleResponse, FailedToHandleHydromancerRequestError> {
		let (_, mut resolved) = self.prepare_request(
			&coins,
			self.config.l2_book_max_coins_per_request,
			HydromancerChannel::L2Book,
			&self.last_request_to_book_coin,
		)?;

		for coin in &coins {
			let snapshot = self.book_cache.get_or_wait_price(coin).await;
			resolved.insert(coin.as_str(), snapshot.unwrap_or(Value::Null));
		}

		Ok(json_response(&Value::object(resolved)))
	}

	async fn handle_trades_request(&self, coins: Vec<String>) -> Result<ModuleResponse, FailedToHandleHydromancerRequestError> {
		let (_, mut resolved) = self.prepare_request(
			&coins,
			self.config.trades_max_coins_per_request,
			HydromancerChannel::Trades,
			&self.last_request_to_trades_coin,
		)?;

		for coin in &coins {
			let Some(trades) = self.trades_cache.get_or_wait_price(coin).await else {
				continue;
			};
			let all = trades.as_array().map(Vec::as_slice).unwrap_or_default();
			let kept = match retain_trades_within_window(all, self.trades_keep_millis, now_millis()) {
				None => trades,
				Some(kept) => {
					let kept = Value::array(kept);
					self.trades_cache.replace_cached(coin, kept.clone());
					kept
				}
			};
			resolved.insert(coin.as_str(), kept);
		}

		Ok(json_response(&Value::object(resolved)))
	}

	async fn respond(&self, request: &ModuleRequest) -> Result<ModuleResponse, FailedToHandleHydromancerRequestError> {
		let Some(body) = &request.body else {
			return Err(FailedToHandleHydromancerRequestError::new("Missing request body", 400));
		};

		let Some(parsed_body) = parse_hydromancer_body(body) else {
			tracing::debug!(
				_name = VENUE,
				restFallbackReason = "unsupported-body",
				"Hydromancer module received unsupported body, forwarding to REST"
			);
			return Ok(execute_hydromancer_rest_request(&self.config, body).await?.into_module_response());
		};

		let body_type = parsed_body.get("type").and_then(Value::as_str).unwrap_or_default();
		match (body_type, parsed_body.get("coins"), parsed_body.get("coin")) {
			("assetContext", Some(coins), _) => self.handle_asset_context_request(false, expand_coins(coins)).await,
			("assetContext", None, Some(coin)) => {
				let coin = coin.as_str().unwrap_or_default().to_string();
				self.handle_asset_context_request(true, vec![coin]).await
			}
			("l2Book", Some(coins), _) => self.handle_l2_book_request(expand_coins(coins)).await,
			("trades", Some(coins), _) => self.handle_trades_request(expand_coins(coins)).await,
			_ => unreachable!("parse_hydromancer_body only accepts the shapes above"),
		}
	}

	fn fork_cleanup(
		&self,
		kind: &'static str,
		channel: HydromancerChannel,
		last_request: &LastRequest<String>,
		ttl: crate::js::duration::Duration,
		interval: crate::js::duration::Duration,
		on_evict: impl Fn(&String) + Send + Sync + 'static,
	) {
		let ws = self.ws.clone();
		let task = fork_idle_cleanup(ForkIdleCleanupOptions {
			last_request: last_request.clone(),
			ttl,
			interval,
			on_expire: move |coin: String| {
				tracing::info!(_name = VENUE, coin = %coin, "Cleaning up idle {kind} coin");
				on_evict(&coin);
				ws.unsubscribe(channel, &coin);
				std::future::ready(Ok(()))
			},
		});
		self.tasks.push_task(task.abort_handle());
	}
}

impl Drop for HydromancerModule {
	/// Like releasing the layer scope: stops the WS daemon and cleanup loops.
	fn drop(&mut self) {
		self.tasks.abort();
	}
}

#[async_trait]
impl ModuleHandlers for HydromancerModule {
	async fn start(&self) {
		tracing::info!(_name = VENUE, name = %self.config.name, "Hydromancer module started");

		self.tasks.push_child(self.ws.start());

		for coin in &self.config.subscription_coins {
			self.ws.subscribe(HydromancerChannel::ActiveAssetCtx, coin);
		}
		for coin in &self.config.l2_book_subscription_coins {
			self.ws.subscribe(HydromancerChannel::L2Book, coin);
		}
		for coin in &self.config.trades_subscription_coins {
			self.ws.subscribe(HydromancerChannel::Trades, coin);
		}

		let cache = self.cache.clone();
		self.fork_cleanup(
			"assetContext",
			HydromancerChannel::ActiveAssetCtx,
			&self.last_request_to_coin,
			self.config.coins_cleanup_ttl,
			self.config.coins_cleanup_interval,
			move |coin| cache.remove(coin),
		);
		// Fail an in-flight waiter before dropping the entry so a concurrent
		// request resolves now instead of hanging until its own timeout fires.
		let book_cache = self.book_cache.clone();
		self.fork_cleanup(
			"l2Book",
			HydromancerChannel::L2Book,
			&self.last_request_to_book_coin,
			self.config.l2_book_cleanup_ttl,
			self.config.l2_book_cleanup_interval,
			move |coin| {
				book_cache.set_price_to_error(coin, "unsubscribed");
				book_cache.delete_price(coin);
			},
		);
		let trades_cache = self.trades_cache.clone();
		self.fork_cleanup(
			"trades",
			HydromancerChannel::Trades,
			&self.last_request_to_trades_coin,
			self.config.trades_cleanup_ttl,
			self.config.trades_cleanup_interval,
			move |coin| {
				trades_cache.set_price_to_error(coin, "unsubscribed");
				trades_cache.delete_price(coin);
			},
		);
	}

	async fn handle_request(&self, route: &Route, _params: &Params, request: &ModuleRequest) -> ModuleResponse {
		if !matches!(route.kind, RouteKind::Hydromancer) {
			let error = FailedToHandleRequest {
				msg: "Route is not a Hydromancer module".into(),
			};
			return ModuleResponse::error(&error, 500);
		}
		match self.respond(request).await {
			Ok(response) => response,
			Err(error) => ModuleResponse::error(&error, error.status),
		}
	}
}
