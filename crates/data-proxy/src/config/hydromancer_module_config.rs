use super::price_cache_ttl_config::price_cache_ttl_field;
use super::route_config::route_entries;
use super::{duration_field, Fields};
use crate::js::duration::Duration;
use crate::js::json::{self, Value};
use crate::js::schema::{self, safe_parse, Schema};

/// `HydromancerModuleConfigSchema`.
pub fn hydromancer_module_config_schema() -> Schema {
	let empty = || Value::array(Vec::new());
	schema::strict_object(
		vec![
			("name", schema::string()),
			("type", schema::literal("hydromancer")),
			("wsUrl", schema::string()),
			("restBaseUrl", schema::string()),
			("hydromancerApiKeyEnvKey", schema::string()),
			("staleAfter", duration_field("10 seconds", "Invalid staleAfter duration")),
			("subscriptionCoins", schema::optional_default(schema::array(schema::string()), empty())),
			("maxCoinsPerRequest", schema::optional_default(schema::number(), 100.0)),
			("reconnectMaxBackoff", duration_field("30 seconds", "Invalid reconnectMaxBackoff duration")),
			("reconnectStableThreshold", duration_field("30 seconds", "Invalid reconnectStableThreshold duration")),
			("coinsCleanupTtl", duration_field("1 hour", "Invalid coin cleanup TTL")),
			("coinsCleanupInterval", duration_field("30 seconds", "Invalid coin cleanup interval")),
			("restFetchTimeout", duration_field("15 seconds", "Invalid restFetchTimeout duration")),
			// Base delay for REST retries. The next two waits are 2x and 4x this value.
			("restRetryBaseDelay", duration_field("200 millis", "Invalid restRetryBaseDelay duration")),
			("l2BookSubscriptionCoins", schema::optional_default(schema::array(schema::string()), empty())),
			("l2BookMaxCoinsPerRequest", schema::optional_default(schema::number(), 10.0)),
			("l2BookNSigFigs", schema::optional(schema::number())),
			("l2BookWaitTimeout", duration_field("1 second", "Invalid l2BookWaitTimeout duration")),
			("l2BookCleanupTtl", duration_field("2 minutes", "Invalid l2BookCleanupTtl duration")),
			("l2BookCleanupInterval", duration_field("30 seconds", "Invalid l2BookCleanupInterval duration")),
			("tradesSubscriptionCoins", schema::optional_default(schema::array(schema::string()), empty())),
			("tradesMaxCoinsPerRequest", schema::optional_default(schema::number(), 20.0)),
			("tradesKeepSeconds", schema::optional_default(schema::number(), 60.0)),
			("tradesWaitTimeout", duration_field("1 second", "Invalid tradesWaitTimeout duration")),
			("tradesCleanupTtl", duration_field("2 minutes", "Invalid tradesCleanupTtl duration")),
			("tradesCleanupInterval", duration_field("30 seconds", "Invalid tradesCleanupInterval duration")),
			("priceCacheTtl", price_cache_ttl_field()),
		],
		None,
	)
}

/// `HydromancerModuleRouteSchema`.
pub fn hydromancer_module_route_schema() -> Schema {
	let mut entries = route_entries();
	entries.extend([("type", schema::literal("hydromancer")), ("moduleName", schema::string())]);
	schema::strict_object(entries, None)
}

/// `AssetCtxSchema`.
pub fn asset_ctx_schema() -> Schema {
	schema::object(vec![
		("oraclePx", schema::nullable(schema::string())),
		("markPx", schema::nullable(schema::string())),
		("midPx", schema::nullable(schema::string())),
		("impactPxs", schema::nullable(schema::array(schema::string()))),
		("openInterest", schema::nullable(schema::string())),
	])
}

/// Array of tickers, or a single comma-delimited string (e.g. `"BTC,ETH"`).
fn coins_schema() -> Schema {
	schema::union(vec![schema::string(), schema::array(schema::string())])
}

fn asset_context_request_body_schema() -> Schema {
	schema::variant(
		"type",
		vec![
			schema::object(vec![("type", schema::literal("assetContext")), ("coin", schema::string())]),
			schema::object(vec![("type", schema::literal("assetContext")), ("coins", coins_schema())]),
		],
	)
}

/// `BookLevelSchema`.
pub fn book_level_schema() -> Schema {
	schema::object(vec![("px", schema::string()), ("sz", schema::string()), ("n", schema::number())])
}

/// `BookSnapshotSchema`.
pub fn book_snapshot_schema() -> Schema {
	schema::object(vec![
		("coin", schema::string()),
		("levels", schema::tuple(vec![schema::array(book_level_schema()), schema::array(book_level_schema())])),
		("time", schema::number()),
	])
}

/// `L2BookRequestBodySchema`.
pub fn l2_book_request_body_schema() -> Schema {
	schema::object(vec![("type", schema::literal("l2Book")), ("coins", coins_schema())])
}

/// `TradeSchema`.
pub fn trade_schema() -> Schema {
	schema::object(vec![
		("coin", schema::string()),
		("side", schema::union(vec![schema::literal("B"), schema::literal("A")])),
		("px", schema::string()),
		("sz", schema::string()),
		("hash", schema::string()),
		("time", schema::number()),
		("tid", schema::number()),
		("users", schema::tuple(vec![schema::string(), schema::string()])),
	])
}

/// `TradesRequestBodySchema`.
pub fn trades_request_body_schema() -> Schema {
	schema::object(vec![("type", schema::literal("trades")), ("coins", coins_schema())])
}

/// `HydromancerRequestBodySchema`: request bodies the module answers itself,
/// discriminated on `type`. Any other shape is forwarded to upstream REST.
pub fn hydromancer_request_body_schema() -> Schema {
	schema::variant(
		"type",
		vec![asset_context_request_body_schema(), l2_book_request_body_schema(), trades_request_body_schema()],
	)
}

/// `parseHydromancerBody`: the validated body, or `None` when `raw` is not
/// JSON or does not match [`hydromancer_request_body_schema`].
pub fn parse_hydromancer_body(raw: &str) -> Option<Value> {
	let json = json::parse(raw).ok()?;
	let result = safe_parse(&hydromancer_request_body_schema(), Some(&json)).ok()?;
	if result.success() {
		result.output
	} else {
		None
	}
}

#[derive(Clone, Debug, PartialEq)]
pub struct HydromancerModuleConfig {
	pub name: String,
	pub ws_url: String,
	pub rest_base_url: String,
	pub hydromancer_api_key_env_key: String,
	pub stale_after: Duration,
	pub subscription_coins: Vec<String>,
	pub max_coins_per_request: f64,
	pub reconnect_max_backoff: Duration,
	pub reconnect_stable_threshold: Duration,
	pub coins_cleanup_ttl: Duration,
	pub coins_cleanup_interval: Duration,
	pub rest_fetch_timeout: Duration,
	pub rest_retry_base_delay: Duration,
	pub l2_book_subscription_coins: Vec<String>,
	pub l2_book_max_coins_per_request: f64,
	pub l2_book_n_sig_figs: Option<f64>,
	pub l2_book_wait_timeout: Duration,
	pub l2_book_cleanup_ttl: Duration,
	pub l2_book_cleanup_interval: Duration,
	pub trades_subscription_coins: Vec<String>,
	pub trades_max_coins_per_request: f64,
	pub trades_keep_seconds: f64,
	pub trades_wait_timeout: Duration,
	pub trades_cleanup_ttl: Duration,
	pub trades_cleanup_interval: Duration,
	pub price_cache_ttl: Duration,
	pub hydromancer_api_key: String,
}

impl HydromancerModuleConfig {
	pub(crate) fn from_value(value: &Value, hydromancer_api_key: String) -> Self {
		let f = Fields(value);
		HydromancerModuleConfig {
			name: f.str("name"),
			ws_url: f.str("wsUrl"),
			rest_base_url: f.str("restBaseUrl"),
			hydromancer_api_key_env_key: f.str("hydromancerApiKeyEnvKey"),
			stale_after: f.duration("staleAfter"),
			subscription_coins: f.strs("subscriptionCoins"),
			max_coins_per_request: f.num("maxCoinsPerRequest"),
			reconnect_max_backoff: f.duration("reconnectMaxBackoff"),
			reconnect_stable_threshold: f.duration("reconnectStableThreshold"),
			coins_cleanup_ttl: f.duration("coinsCleanupTtl"),
			coins_cleanup_interval: f.duration("coinsCleanupInterval"),
			rest_fetch_timeout: f.duration("restFetchTimeout"),
			rest_retry_base_delay: f.duration("restRetryBaseDelay"),
			l2_book_subscription_coins: f.strs("l2BookSubscriptionCoins"),
			l2_book_max_coins_per_request: f.num("l2BookMaxCoinsPerRequest"),
			l2_book_n_sig_figs: f.opt_num("l2BookNSigFigs"),
			l2_book_wait_timeout: f.duration("l2BookWaitTimeout"),
			l2_book_cleanup_ttl: f.duration("l2BookCleanupTtl"),
			l2_book_cleanup_interval: f.duration("l2BookCleanupInterval"),
			trades_subscription_coins: f.strs("tradesSubscriptionCoins"),
			trades_max_coins_per_request: f.num("tradesMaxCoinsPerRequest"),
			trades_keep_seconds: f.num("tradesKeepSeconds"),
			trades_wait_timeout: f.duration("tradesWaitTimeout"),
			trades_cleanup_ttl: f.duration("tradesCleanupTtl"),
			trades_cleanup_interval: f.duration("tradesCleanupInterval"),
			price_cache_ttl: f.duration("priceCacheTtl"),
			hydromancer_api_key,
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_supported_request_bodies() {
		let single = parse_hydromancer_body(r#"{"type":"assetContext","coin":"BTC","extra":1}"#).unwrap();
		assert_eq!(json::stringify(&single), r#"{"type":"assetContext","coin":"BTC"}"#);
		let batch = parse_hydromancer_body(r#"{"type":"assetContext","coins":["BTC","ETH"]}"#).unwrap();
		assert_eq!(json::stringify(&batch), r#"{"type":"assetContext","coins":["BTC","ETH"]}"#);
		let book = parse_hydromancer_body(r#"{"type":"l2Book","coins":"BTC,ETH"}"#).unwrap();
		assert_eq!(json::stringify(&book), r#"{"type":"l2Book","coins":"BTC,ETH"}"#);
		assert!(parse_hydromancer_body(r#"{"type":"trades","coins":["BTC"]}"#).is_some());
	}

	#[test]
	fn rejects_other_bodies() {
		assert!(parse_hydromancer_body("not json").is_none());
		assert!(parse_hydromancer_body(r#"{"type":"metaAndAssetCtxs"}"#).is_none());
		assert!(parse_hydromancer_body(r#"{"type":"assetContext"}"#).is_none());
		assert!(parse_hydromancer_body(r#"{"type":"l2Book","coins":1}"#).is_none());
	}
}
