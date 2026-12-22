use super::price_cache_ttl_config::price_cache_ttl_field;
use super::route_config::route_entries;
use super::{duration_field, Fields};
use crate::js::duration::Duration;
use crate::js::json::Value;
use crate::js::schema::{self, Schema};

/// `VolmexModuleConfigSchema`.
pub fn volmex_module_config_schema() -> Schema {
	schema::strict_object(
		vec![
			("name", schema::string()),
			("wsBaseUrl", schema::optional_default(schema::string(), "wss://ws-8jh89.volmex.finance")),
			(
				"restBaseUrl",
				schema::optional_default(schema::string(), "https://private-multiregion-8jh89.volmex.finance"),
			),
			("maxSymbolsPerRequest", schema::optional_default(schema::number(), 100.0)),
			("volmexApiKeyEnvKey", schema::string()),
			("reconnectDelayMs", schema::optional_default(schema::number(), 1000.0)),
			("restFetchTimeout", duration_field("15 seconds", "Invalid restFetchTimeout duration")),
			("priceCacheTtl", price_cache_ttl_field()),
			("type", schema::literal("volmex")),
		],
		None,
	)
}

fn volmex_route_schema(source: &str, extra: (&'static str, Schema)) -> Schema {
	let mut entries = route_entries();
	entries.extend([
		("moduleName", schema::string()),
		("type", schema::literal("volmex")),
		("source", schema::literal(source)),
		extra,
	]);
	schema::strict_object(entries, None)
}

/// `VolmexModuleRouteSchema`: REST first so `source: "rest"` does not fall
/// through to the WS schema.
pub fn volmex_module_route_schema() -> Schema {
	schema::variant(
		"source",
		vec![
			volmex_route_schema("rest", ("upstreamPath", schema::string())),
			volmex_route_schema("ws", ("fetchFromModule", schema::string())),
		],
	)
}

#[derive(Clone, Debug, PartialEq)]
pub struct VolmexModuleConfig {
	pub name: String,
	pub ws_base_url: String,
	pub rest_base_url: String,
	pub max_symbols_per_request: f64,
	pub volmex_api_key_env_key: String,
	pub reconnect_delay_ms: f64,
	pub rest_fetch_timeout: Duration,
	pub price_cache_ttl: Duration,
	/// `Redacted` in TS: serialises as `"<redacted>"`.
	pub volmex_api_key: String,
}

impl VolmexModuleConfig {
	pub(crate) fn from_value(value: &Value, volmex_api_key: String) -> Self {
		let fields = Fields(value);
		VolmexModuleConfig {
			name: fields.str("name"),
			ws_base_url: fields.str("wsBaseUrl"),
			rest_base_url: fields.str("restBaseUrl"),
			max_symbols_per_request: fields.num("maxSymbolsPerRequest"),
			volmex_api_key_env_key: fields.str("volmexApiKeyEnvKey"),
			reconnect_delay_ms: fields.num("reconnectDelayMs"),
			rest_fetch_timeout: fields.duration("restFetchTimeout"),
			price_cache_ttl: fields.duration("priceCacheTtl"),
			volmex_api_key,
		}
	}
}
