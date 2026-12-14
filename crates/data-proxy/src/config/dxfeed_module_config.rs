use super::price_cache_ttl_config::price_cache_ttl_field;
use super::route_config::route_entries;
use super::{duration_field, Fields};
use crate::js::duration::Duration;
use crate::js::json::Value;
use crate::js::schema::{self, Schema};

/// Orders (`Quote`, `Order`, `SpreadOrder`), transactions (`Trade` through
/// `Summary`) and instrument information (`Profile`).
pub const DXFEED_EVENT_TYPES: [&str; 8] =
	["Quote", "Order", "SpreadOrder", "Trade", "TradeETH", "TimeAndSale", "Summary", "Profile"];

fn subscription_schema() -> Schema {
	schema::union(vec![schema::strict_object(
		vec![("symbol", schema::string()), ("type", schema::picklist(&DXFEED_EVENT_TYPES))],
		None,
	)])
}

/// `DxFeedModuleConfigSchema`.
pub fn dxfeed_module_config_schema() -> Schema {
	schema::strict_object(
		vec![
			("name", schema::string()),
			("dxfeedAuthTokenEnvKey", schema::optional(schema::string())),
			("webSocketUrl", schema::string()),
			// Aggregation period in seconds; 0 asks the channel not to aggregate.
			("acceptAggregationPeriod", schema::optional(schema::number())),
			("subscriptions", schema::optional_default(schema::array(subscription_schema()), Value::array(Vec::new()))),
			("maxFeedsPerRequest", schema::optional_default(schema::number(), 100.0)),
			("subscriptionsCleanupTtl", duration_field("1 hour", "Invalid subscription cleanup TTL")),
			("subscriptionsCleanupInterval", duration_field("30 seconds", "Invalid subscription cleanup interval")),
			("priceCacheTtl", price_cache_ttl_field()),
			// How long a request waits for a symbol's first event before returning `__sedaHasPrice: false`.
			("priceWaitTimeout", duration_field("3 seconds", "Invalid priceWaitTimeout duration")),
			// Interval between dxLink keepalive frames. Matches the client default.
			("keepaliveInterval", duration_field("30 seconds", "Invalid keepaliveInterval duration")),
			("type", schema::literal("dxfeed")),
		],
		None,
	)
}

/// The `eventType-symbol` key identifying a subscription.
pub fn dxfeed_key(symbol: &str, event_type: &str) -> String {
	format!("{event_type}-{symbol}")
}

/// `DxFeedModuleRouteSchema`.
pub fn dxfeed_module_route_schema() -> Schema {
	let mut entries = route_entries();
	entries.extend([
		("moduleName", schema::string()),
		("fetchFromModule", schema::string()),
		("eventType", schema::picklist(&DXFEED_EVENT_TYPES)),
		("type", schema::literal("dxfeed")),
	]);
	schema::strict_object(entries, None)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DxFeedSubscription {
	pub symbol: String,
	pub event_type: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DxFeedModuleConfig {
	pub name: String,
	pub dxfeed_auth_token_env_key: Option<String>,
	pub web_socket_url: String,
	pub accept_aggregation_period: Option<f64>,
	pub subscriptions: Vec<DxFeedSubscription>,
	pub max_feeds_per_request: f64,
	pub subscriptions_cleanup_ttl: Duration,
	pub subscriptions_cleanup_interval: Duration,
	pub price_cache_ttl: Duration,
	pub price_wait_timeout: Duration,
	pub keepalive_interval: Duration,
	pub dxfeed_auth_token: Option<String>,
}

impl DxFeedModuleConfig {
	pub(crate) fn from_value(value: &Value, dxfeed_auth_token: Option<String>) -> Self {
		let fields = Fields(value);
		let subscriptions = fields
			.value("subscriptions")
			.and_then(Value::as_array)
			.into_iter()
			.flatten()
			.map(|subscription| {
				let subscription = Fields(subscription);
				DxFeedSubscription {
					symbol: subscription.str("symbol"),
					event_type: subscription.str("type"),
				}
			})
			.collect();
		DxFeedModuleConfig {
			name: fields.str("name"),
			dxfeed_auth_token_env_key: fields.opt_str("dxfeedAuthTokenEnvKey"),
			web_socket_url: fields.str("webSocketUrl"),
			accept_aggregation_period: fields.opt_num("acceptAggregationPeriod"),
			subscriptions,
			max_feeds_per_request: fields.num("maxFeedsPerRequest"),
			subscriptions_cleanup_ttl: fields.duration("subscriptionsCleanupTtl"),
			subscriptions_cleanup_interval: fields.duration("subscriptionsCleanupInterval"),
			price_cache_ttl: fields.duration("priceCacheTtl"),
			price_wait_timeout: fields.duration("priceWaitTimeout"),
			keepalive_interval: fields.duration("keepaliveInterval"),
			dxfeed_auth_token,
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn dxfeed_key_prefixes_the_event_type() {
		assert_eq!(dxfeed_key("AAPL", "Quote"), "Quote-AAPL");
	}
}
