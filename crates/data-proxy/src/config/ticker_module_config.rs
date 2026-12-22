use super::price_cache_ttl_config::price_cache_ttl_field;
use super::route_config::route_entries;
use super::{decode_duration, duration_field, Fields};
use crate::js::duration::Duration;
use crate::js::json::Value;
use crate::js::schema::{self, min_value, msg, transform, Schema};

pub struct TickerDefaults {
	pub ws_url: &'static str,
	pub max_messages: f64,
	pub max_messages_window: &'static str,
	/// Short-window cap on top of maxMessages. `None` for no burst cap.
	pub max_burst: Option<f64>,
	pub max_burst_window: Option<&'static str>,
}

/// `v.optional(schema, default)` where `default` may be `undefined`.
fn optional_maybe_default(wrapped: Schema, default: Option<Value>) -> Schema {
	match default {
		Some(default) => schema::optional_default(wrapped, default),
		None => schema::optional(wrapped),
	}
}

/// `optionalDurationField(default, message)`: like `durationField`, but an
/// absent value with no default stays `undefined`.
fn optional_duration_field(default: Option<&str>, invalid_message: &'static str) -> Schema {
	schema::pipe(
		optional_maybe_default(
			schema::union(vec![schema::number(), schema::string()]),
			default.map(Value::from),
		),
		vec![transform(move |value| match value {
			None => Ok(None),
			Some(value) => decode_duration(Some(value), invalid_message),
		})],
	)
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
		(
			"maxBurst",
			optional_maybe_default(
				schema::pipe(schema::number(), vec![min_value(1.0, msg("maxBurst must be at least 1"))]),
				defaults.max_burst.map(Value::from),
			),
		),
		("maxBurstWindow", optional_duration_field(defaults.max_burst_window, "Invalid maxBurstWindow duration")),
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
	pub max_burst: Option<f64>,
	pub max_burst_window: Option<Duration>,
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
			max_burst: fields.opt_num("maxBurst"),
			max_burst_window: fields.value("maxBurstWindow").and_then(Duration::from_json),
			reconnect_max_backoff: fields.duration("reconnectMaxBackoff"),
			reconnect_stable_threshold: fields.duration("reconnectStableThreshold"),
			symbols_cleanup_ttl: fields.duration("symbolsCleanupTtl"),
			symbols_cleanup_interval: fields.duration("symbolsCleanupInterval"),
			price_cache_ttl: fields.duration("priceCacheTtl"),
			price_wait_timeout: fields.duration("priceWaitTimeout"),
		}
	}
}
