use super::ticker_module_config::{
	keepalive_interval_field, ticker_module_base_fields, ticker_module_route_schema, TickerDefaults, TickerModuleBase,
};
use super::Fields;
use crate::js::duration::Duration;
use crate::js::json::Value;
use crate::js::schema::{self, Schema};

/// `BybitModuleConfigSchema`.
pub fn bybit_module_config_schema() -> Schema {
	let mut entries = vec![("type", schema::literal("bybit"))];
	entries.extend(ticker_module_base_fields(TickerDefaults {
		ws_url: "wss://stream.bybit.com/v5/public/spot",
		max_messages: 10.0,
		max_messages_window: "1 second",
		max_burst: None,
		max_burst_window: None,
	}));
	entries.extend([
		("maxSymbolsPerRequest", schema::optional_default(schema::number(), 100.0)),
		// Bybit drops the socket if no ping is sent for ~20 seconds.
		("keepaliveInterval", keepalive_interval_field("15 seconds")),
	]);
	schema::strict_object(entries, None)
}

pub fn bybit_module_route_schema() -> Schema {
	ticker_module_route_schema("bybit")
}

#[derive(Clone, Debug, PartialEq)]
pub struct BybitModuleConfig {
	pub base: TickerModuleBase,
	pub keepalive_interval: Duration,
}

impl BybitModuleConfig {
	pub(crate) fn from_value(value: &Value) -> Self {
		BybitModuleConfig {
			base: TickerModuleBase::from_value(value),
			keepalive_interval: Fields(value).duration("keepaliveInterval"),
		}
	}
}
