use super::price_cache_ttl_config::price_cache_ttl_field;
use super::route_config::route_entries;
use super::{duration_field, Fields};
use crate::js::duration::Duration;
use crate::js::json::Value;
use crate::js::schema::{self, check, min_length, min_value, msg, Schema};
use crate::js_object;
use crate::utils::number::is_u32;

pub const PYTH_LAZER_DEFAULT_CHANNEL: &str = "fixed_rate@200ms";

pub const PYTH_LAZER_CHANNELS: [&str; 4] = ["real_time", "fixed_rate@50ms", "fixed_rate@200ms", "fixed_rate@1000ms"];

pub fn pyth_lazer_channel_schema() -> Schema {
	schema::picklist(&PYTH_LAZER_CHANNELS)
}

fn price_feed_entry_schema() -> Schema {
	schema::object(vec![
		("name", schema::string()),
		(
			"id",
			schema::pipe(
				schema::number(),
				vec![check(
					|id| id.as_f64().is_some_and(is_u32),
					msg("Price feed ID must be a u32 (0 through 2^32 - 1)"),
				)],
			),
		),
		("channel", schema::optional_default(pyth_lazer_channel_schema(), PYTH_LAZER_DEFAULT_CHANNEL)),
	])
}

/// Subscribed on start when `priceFeedIds` is omitted from config.
pub fn pyth_lazer_default_price_feed_ids() -> Value {
	Value::array(vec![Value::object(js_object! {
		"name" => "BTC/USD",
		"id" => 1.0,
		"channel" => PYTH_LAZER_DEFAULT_CHANNEL,
	})])
}

/// `PythLazerModuleConfigSchema`.
pub fn pyth_lazer_module_config_schema() -> Schema {
	let default_stream_urls = Value::array(
		[
			"wss://pyth-lazer-0.dourolabs.app/v1/stream",
			"wss://pyth-lazer-1.dourolabs.app/v1/stream",
			"wss://pyth-lazer-2.dourolabs.app/v1/stream",
		]
		.into_iter()
		.map(Value::from)
		.collect(),
	);
	schema::strict_object(
		vec![
			("name", schema::string()),
			(
				"priceFeedIds",
				schema::optional_default(
					schema::pipe(
						schema::array(price_feed_entry_schema()),
						vec![min_length(1, msg("priceFeedIds must contain at least one feed"))],
					),
					pyth_lazer_default_price_feed_ids(),
				),
			),
			("maxFeedsPerRequest", schema::optional_default(schema::number(), 100.0)),
			("pythLazerApiKeyEnvKey", schema::string()),
			("streamUrls", schema::optional_default(schema::array(schema::string()), default_stream_urls)),
			("metadataServiceUrl", schema::optional_default(schema::string(), "https://pyth.dourolabs.app")),
			(
				"numConnections",
				schema::optional_default(
					schema::pipe(schema::number(), vec![min_value(1.0, msg("numConnections must be at least 1"))]),
					3.0,
				),
			),
			("priceFeedsCleanupTtl", duration_field("1 hour", "Invalid price feed cleanup TTL")),
			("priceFeedsCleanupInterval", duration_field("30 seconds", "Invalid price feed cleanup interval")),
			("priceCacheTtl", price_cache_ttl_field()),
			("type", schema::literal("pyth-lazer")),
		],
		None,
	)
}

/// `PythLazerModuleRouteSchema`.
pub fn pyth_lazer_module_route_schema() -> Schema {
	let mut entries = route_entries();
	entries.extend([
		("moduleName", schema::string()),
		// Present: path template. Omitted: POST body is expected instead.
		("fetchFromModule", schema::optional(schema::string())),
		("channel", schema::optional_default(pyth_lazer_channel_schema(), PYTH_LAZER_DEFAULT_CHANNEL)),
		("type", schema::literal("pyth-lazer")),
	]);
	schema::strict_object(entries, None)
}

#[derive(Clone, Debug, PartialEq)]
pub struct PythLazerPriceFeed {
	pub name: String,
	pub id: u32,
	pub channel: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PythLazerModuleConfig {
	pub name: String,
	pub price_feed_ids: Vec<PythLazerPriceFeed>,
	pub max_feeds_per_request: f64,
	pub pyth_lazer_api_key_env_key: String,
	pub stream_urls: Vec<String>,
	pub metadata_service_url: String,
	pub num_connections: f64,
	pub price_feeds_cleanup_ttl: Duration,
	pub price_feeds_cleanup_interval: Duration,
	pub price_cache_ttl: Duration,
	pub pyth_lazer_api_key: String,
}

impl PythLazerModuleConfig {
	pub(crate) fn from_value(value: &Value, pyth_lazer_api_key: String) -> Self {
		let fields = Fields(value);
		let price_feed_ids = fields
			.value("priceFeedIds")
			.and_then(Value::as_array)
			.into_iter()
			.flatten()
			.map(|feed| {
				let feed = Fields(feed);
				PythLazerPriceFeed {
					name: feed.str("name"),
					id: feed.num("id") as u32,
					channel: feed.str("channel"),
				}
			})
			.collect();
		PythLazerModuleConfig {
			name: fields.str("name"),
			price_feed_ids,
			max_feeds_per_request: fields.num("maxFeedsPerRequest"),
			pyth_lazer_api_key_env_key: fields.str("pythLazerApiKeyEnvKey"),
			stream_urls: fields.strs("streamUrls"),
			metadata_service_url: fields.str("metadataServiceUrl"),
			num_connections: fields.num("numConnections"),
			price_feeds_cleanup_ttl: fields.duration("priceFeedsCleanupTtl"),
			price_feeds_cleanup_interval: fields.duration("priceFeedsCleanupInterval"),
			price_cache_ttl: fields.duration("priceCacheTtl"),
			pyth_lazer_api_key,
		}
	}
}
