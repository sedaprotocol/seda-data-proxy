use super::price_cache_ttl_config::price_cache_ttl_field;
use super::route_config::route_entries;
use super::{duration_field, Fields};
use crate::js::duration::Duration;
use crate::js::json::Value;
use crate::js::schema::{self, min_value, msg, Schema};

pub struct TickerDefaults {
	pub ws_url: &'static str,
	pub max_messages: f64,
	pub max_messages_window: &'static str,
}

/// `tickerModuleBaseFields(defaults)`: shared fields of public ticker modules.
pub fn ticker_module_base_fields(defaults: TickerDefaults) -> Vec<(&'static str, Schema)> {
	vec![
		("name", schema::string()),
		("wsUrl", schema::optional_default(schema::string(), defaults.ws_url)),
		("subscriptionSymbols", schema::optional_default(schema::array(schema::string()), Value::array(Vec::new()))),
		("maxSymbolsPerRequest", schema::optional_default(schema::number(), 100.0)),
		(
			"maxMessages",
			schema::optional_default(
				schema::pipe(schema::number(), vec![min_value(1.0, msg("maxMessages must be at least 1"))]),
				defaults.max_messages,
			),
		),
		("maxMessagesWindow", duration_field(defaults.max_messages_window, "Invalid maxMessagesWindow duration")),
		("reconnectMaxBackoff", duration_field("30 seconds", "Invalid reconnectMaxBackoff duration")),
		("reconnectStableThreshold", duration_field("30 seconds", "Invalid reconnectStableThreshold duration")),
		("symbolsCleanupTtl", duration_field("1 hour", "Invalid symbols cleanup TTL")),
		("symbolsCleanupInterval", duration_field("30 seconds", "Invalid symbols cleanup interval")),
		("priceCacheTtl", price_cache_ttl_field()),
		("priceWaitTimeout", duration_field("3 seconds", "Invalid priceWaitTimeout duration")),
	]
}

pub fn keepalive_interval_field(default: &str) -> Schema {
	duration_field(default, "Invalid keepaliveInterval duration")
}

pub fn connection_stagger_field(default: &str) -> Schema {
	duration_field(default, "Invalid connectionStagger duration")
}

/// `tickerModuleRouteSchema(type)`.
pub fn ticker_module_route_schema(type_: &str) -> Schema {
	let mut entries = route_entries();
	entries.extend([
		("moduleName", schema::string()),
		("fetchFromModule", schema::string()),
		("type", schema::literal(type_)),
	]);
	schema::strict_object(entries, None)
}

/// The values of [`ticker_module_base_fields`].
#[derive(Clone, Debug, PartialEq)]
pub struct TickerModuleBase {
	pub name: String,
	pub ws_url: String,
	pub subscription_symbols: Vec<String>,
	pub max_symbols_per_request: f64,
	pub max_messages: f64,
	pub max_messages_window: Duration,
	pub reconnect_max_backoff: Duration,
	pub reconnect_stable_threshold: Duration,
	pub symbols_cleanup_ttl: Duration,
	pub symbols_cleanup_interval: Duration,
	pub price_cache_ttl: Duration,
	pub price_wait_timeout: Duration,
}

impl TickerModuleBase {
	pub(crate) fn from_value(value: &Value) -> TickerModuleBase {
		let fields = Fields(value);
		TickerModuleBase {
			name: fields.str("name"),
			ws_url: fields.str("wsUrl"),
			subscription_symbols: fields.strs("subscriptionSymbols"),
			max_symbols_per_request: fields.num("maxSymbolsPerRequest"),
			max_messages: fields.num("maxMessages"),
			max_messages_window: fields.duration("maxMessagesWindow"),
			reconnect_max_backoff: fields.duration("reconnectMaxBackoff"),
			reconnect_stable_threshold: fields.duration("reconnectStableThreshold"),
			symbols_cleanup_ttl: fields.duration("symbolsCleanupTtl"),
			symbols_cleanup_interval: fields.duration("symbolsCleanupInterval"),
			price_cache_ttl: fields.duration("priceCacheTtl"),
			price_wait_timeout: fields.duration("priceWaitTimeout"),
		}
	}
}
