use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use futures_util::future::join_all;

use super::errors::FailedToHandleVolmexRequestError;
use super::rest_client::{proxy_volmex_rest_request, VolmexRestProxyDeps};
use super::ws_client::{make_volmex_web_socket_service, VolmexWebSocketService, VolmexWebSocketServiceDeps, VolmexWsConfig};
use crate::config::config_parser::{Route, RouteKind, VolmexRouteSource};
use crate::config::volmex_module_config::VolmexModuleConfig;
use crate::constants::HAS_PRICE_KEY;
use crate::js::json::{stringify, Object, Value};
use crate::js::number::{js_trim, number_to_string};
use crate::modules::module::{FailedToHandleRequest, ModuleHandlers, ModuleRequest, ModuleResponse};
use crate::modules::shared::json::spread_object;
use crate::modules::shared::price_cache::{create_price_cache, PriceCache, PriceCacheOptions};
use crate::modules::shared::tick_metrics::TickMetrics;
use crate::services::socket_health::SocketHealthRegistry;
use crate::utils::match_route_path::Params;
use crate::utils::replace_params::replace_params;

pub struct VolmexModuleService {
	config: VolmexModuleConfig,
	price_cache: Arc<PriceCache<String, Value>>,
	ws: VolmexWebSocketService,
}

pub fn create(config: &VolmexModuleConfig, health: &SocketHealthRegistry) -> Arc<dyn ModuleHandlers> {
	volmex_module_service(config, health)
}

/// `VolmexModuleService(config, health)`.
pub fn volmex_module_service(config: &VolmexModuleConfig, health: &SocketHealthRegistry) -> Arc<VolmexModuleService> {
	tracing::info!(_name = "volmex", "Initializing Volmex module");
	let price_cache: Arc<PriceCache<String, Value>> = create_price_cache(PriceCacheOptions {
		ttl: Some(config.price_cache_ttl),
		..Default::default()
	});

	let cache = price_cache.clone();
	let tick_metrics = TickMetrics::new("volmex", &config.name);
	let update_price = move |data: Value| {
		let started = Instant::now();
		let Some(symbol) = data.get("symbol").and_then(Value::as_jstr).map(|symbol| symbol.to_lossy().into_owned()) else {
			return;
		};
		cache.set_price_sync(symbol, data);
		tick_metrics.record(started.elapsed().as_secs_f64() * 1000.0, 1);
	};

	let ws = make_volmex_web_socket_service(VolmexWebSocketServiceDeps {
		config: VolmexWsConfig {
			name: config.name.clone(),
			ws_base_url: config.ws_base_url.clone(),
			volmex_api_key: config.volmex_api_key.clone(),
			reconnect_delay_ms: config.reconnect_delay_ms,
		},
		on_price: Box::new(update_price),
		health: health.clone(),
	});

	Arc::new(VolmexModuleService {
		config: config.clone(),
		price_cache,
		ws,
	})
}

fn status_response(error: &FailedToHandleVolmexRequestError) -> ModuleResponse {
	ModuleResponse::error(error, error.status)
}

impl VolmexModuleService {
	pub fn price_cache(&self) -> &Arc<PriceCache<String, Value>> {
		&self.price_cache
	}

	async fn respond(&self, route: &Route, params: &Params, request: &ModuleRequest) -> ModuleResponse {
		let RouteKind::Volmex(source) = &route.kind else {
			let error = FailedToHandleRequest {
				msg: "Route is not a Volmex module".into(),
			};
			return ModuleResponse::error(&error, 500);
		};

		let fetch_from_module = match source {
			VolmexRouteSource::Rest { upstream_path } => {
				let deps = VolmexRestProxyDeps {
					config: &self.config,
					upstream_path_template: upstream_path,
					params,
					request,
					allowed_query_params: route.base.allowed_query_params.as_deref(),
				};
				return match proxy_volmex_rest_request(deps).await {
					Ok(response) => response,
					Err(error) => status_response(&error),
				};
			}
			VolmexRouteSource::Ws { fetch_from_module } => fetch_from_module,
		};

		tracing::debug!(_name = "volmex", route = %route.base.path, params = ?params, "Handling Volmex WS request");

		let replaced = replace_params(fetch_from_module, Some(params));
		let symbols: Vec<&str> = replaced.split(',').map(js_trim).filter(|symbol| !symbol.is_empty()).collect();

		if symbols.len() as f64 > self.config.max_symbols_per_request {
			let error = FailedToHandleVolmexRequestError {
				error: format!(
					"Too many symbols requested, max is {} but got {}",
					number_to_string(self.config.max_symbols_per_request),
					symbols.len()
				),
				status: 400,
			};
			return ModuleResponse::error(&error, 400);
		}

		let keys: Vec<String> = symbols.iter().map(|symbol| symbol.to_string()).collect();
		let prices = join_all(keys.iter().map(|key| self.price_cache.get_or_wait_price(key))).await;

		let responses = symbols
			.iter()
			.zip(prices)
			.map(|(symbol, price)| match price {
				None => {
					let mut response = Object::with_capacity(2);
					response.insert("symbol", Value::from(*symbol));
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
impl ModuleHandlers for VolmexModuleService {
	async fn start(&self) {
		tracing::info!(_name = "volmex", "Starting Volmex module");
		self.ws.start();
	}

	async fn handle_request(&self, route: &Route, params: &Params, request: &ModuleRequest) -> ModuleResponse {
		self.respond(route, params, request).await
	}
}
