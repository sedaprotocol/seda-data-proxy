use super::price_cache_ttl_config::price_cache_ttl_field;
use super::route_config::route_entries;
use super::{duration_field, Fields};
use crate::js::duration::Duration;
use crate::js::json::{Object, Value};
use crate::js::schema::{self, Schema};

pub const LO_TECH_DATA_TYPE_PRICE: &str = "PRICE";
pub const LO_TECH_EXCHANGE_PATH_PARAM: &str = "exchange";
pub const LO_TECH_EXCHANGE_US_EQUITIES: &str = "us_equities";
pub const LO_TECH_EXCHANGE_FUTURES: &str = "futures";
pub const LO_TECH_COMPUTE_INDEX: &str = "compute_index";

pub const DEFAULT_LO_TECH_SUPPORTED_EXCHANGES: [&str; 3] =
	[LO_TECH_EXCHANGE_US_EQUITIES, LO_TECH_EXCHANGE_FUTURES, LO_TECH_COMPUTE_INDEX];

pub fn lo_tech_data_type_schema() -> Schema {
	schema::picklist(&[LO_TECH_DATA_TYPE_PRICE])
}

/// `LoTechModulePriceFeedSchema`.
pub fn lo_tech_module_price_feed_schema() -> Schema {
	schema::object(vec![
		// LO:TECH normalized symbol, e.g. BTC-USDT:SPOT.
		("symbol", schema::string()),
		// LO:TECH exchange, e.g. us_equities or futures.
		("exchange", schema::string()),
		("dataType", schema::optional_default(lo_tech_data_type_schema(), LO_TECH_DATA_TYPE_PRICE)),
	])
}

/// `LoTechModuleConfigSchema`.
pub fn lo_tech_module_config_schema() -> Schema {
	schema::strict_object(
		vec![
			("name", schema::string()),
			("baseUrl", schema::string()),
			(
				"supportedExchanges",
				schema::optional_default(
					schema::array(schema::string()),
					Value::array(DEFAULT_LO_TECH_SUPPORTED_EXCHANGES.iter().map(|e| Value::from(*e)).collect()),
				),
			),
			("priceFeeds", schema::array(lo_tech_module_price_feed_schema())),
			("maxFeedsPerRequest", schema::optional_default(schema::number(), 100.0)),
			("loTechApiKeyEnvKey", schema::string()),
			("priceFeedsCleanupTtl", duration_field("1 hour", "Invalid price feed cleanup TTL")),
			("priceFeedsCleanupInterval", duration_field("30 seconds", "Invalid price feed cleanup interval")),
			("priceCacheTtl", price_cache_ttl_field()),
			("reconnectDelayMs", schema::optional_default(schema::number(), 1000.0)),
			("type", schema::literal("lo-tech")),
		],
		None,
	)
}

/// `LoTechModuleRouteSchema`.
pub fn lo_tech_module_route_schema() -> Schema {
	let mut entries = route_entries();
	entries.extend([
		("moduleName", schema::string()),
		("fetchFromModule", schema::string()),
		("type", schema::literal("lo-tech")),
	]);
	schema::strict_object(entries, None)
}

/// `assertSupportedLoTechExchange`.
pub fn assert_supported_lo_tech_exchange(exchange: &str, supported_exchanges: &[String]) -> Result<(), String> {
	if supported_exchanges.iter().any(|e| e == exchange) {
		Ok(())
	} else {
		Err(format!(
			"Unsupported LO:TECH exchange \"{exchange}\". Supported exchanges: {}",
			supported_exchanges.join(", ")
		))
	}
}

/// `resolveLoTechModule`: checks every feed's exchange and rebuilds the feeds
/// as `{ symbol, dataType, exchange }`.
pub fn resolve_lo_tech_module(module: &Value) -> Result<Value, String> {
	let fields = Fields(module);
	let supported_exchanges = fields.strs("supportedExchanges");
	let mut price_feeds = Vec::new();
	for feed in fields.value("priceFeeds").and_then(Value::as_array).into_iter().flatten() {
		let Some(exchange) = feed.get("exchange").and_then(Value::as_str) else {
			return Err("Module lo-tech requires \"exchange\" on each priceFeed".into());
		};
		assert_supported_lo_tech_exchange(exchange, &supported_exchanges)?;
		let mut resolved = Object::new();
		resolved.insert("symbol", feed.get("symbol").cloned().unwrap_or(Value::Null));
		if let Some(data_type) = feed.get("dataType") {
			resolved.insert("dataType", data_type.clone());
		}
		resolved.insert("exchange", Value::from(exchange));
		price_feeds.push(Value::object(resolved));
	}
	let mut out = module.as_object().cloned().unwrap_or_default();
	out.insert("priceFeeds", Value::array(price_feeds));
	Ok(Value::object(out))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoTechPriceFeed {
	pub symbol: String,
	pub exchange: String,
	pub data_type: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LoTechModuleConfig {
	pub name: String,
	pub base_url: String,
	pub supported_exchanges: Vec<String>,
	pub price_feeds: Vec<LoTechPriceFeed>,
	pub max_feeds_per_request: f64,
	pub lo_tech_api_key_env_key: String,
	pub price_feeds_cleanup_ttl: Duration,
	pub price_feeds_cleanup_interval: Duration,
	pub price_cache_ttl: Duration,
	pub reconnect_delay_ms: f64,
	pub lo_tech_api_key: String,
}

impl LoTechModuleConfig {
	pub(crate) fn from_value(value: &Value, lo_tech_api_key: String) -> Self {
		let fields = Fields(value);
		let price_feeds = fields
			.value("priceFeeds")
			.and_then(Value::as_array)
			.into_iter()
			.flatten()
			.map(|feed| {
				let feed = Fields(feed);
				LoTechPriceFeed {
					symbol: feed.str("symbol"),
					exchange: feed.str("exchange"),
					data_type: feed.str("dataType"),
				}
			})
			.collect();
		LoTechModuleConfig {
			name: fields.str("name"),
			base_url: fields.str("baseUrl"),
			supported_exchanges: fields.strs("supportedExchanges"),
			price_feeds,
			max_feeds_per_request: fields.num("maxFeedsPerRequest"),
			lo_tech_api_key_env_key: fields.str("loTechApiKeyEnvKey"),
			price_feeds_cleanup_ttl: fields.duration("priceFeedsCleanupTtl"),
			price_feeds_cleanup_interval: fields.duration("priceFeedsCleanupInterval"),
			price_cache_ttl: fields.duration("priceCacheTtl"),
			reconnect_delay_ms: fields.num("reconnectDelayMs"),
			lo_tech_api_key,
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn asserts_supported_exchanges() {
		let supported: Vec<String> = DEFAULT_LO_TECH_SUPPORTED_EXCHANGES.iter().map(|e| e.to_string()).collect();
		assert!(assert_supported_lo_tech_exchange("futures", &supported).is_ok());
		assert_eq!(
			assert_supported_lo_tech_exchange("binance", &supported).unwrap_err(),
			"Unsupported LO:TECH exchange \"binance\". Supported exchanges: us_equities, futures, compute_index"
		);
	}
}
