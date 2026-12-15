use super::ticker_module_config::{
	keepalive_interval_field, ticker_module_base_fields, ticker_module_route_schema, TickerDefaults, TickerModuleBase,
};
use super::Fields;
use crate::js::duration::Duration;
use crate::js::json::Value;
use crate::js::schema::{self, Schema};

/// `OkxModuleConfigSchema`.
pub fn okx_module_config_schema() -> Schema {
	let mut entries = vec![("type", schema::literal("okx"))];
	entries.extend(ticker_module_base_fields(TickerDefaults {
		ws_url: "wss://ws.okx.com/ws/v5/public",
		// OKX allows 480 requests per connection per hour.
		max_messages: 480.0,
		max_messages_window: "1 hour",
		max_burst: None,
		max_burst_window: None,
	}));
	// OKX drops the socket if no data is pushed for 30 seconds; ping sooner.
	entries.push(("keepaliveInterval", keepalive_interval_field("20 seconds")));
	schema::strict_object(entries, None)
}

pub fn okx_module_route_schema() -> Schema {
	ticker_module_route_schema("okx")
}

#[derive(Clone, Debug, PartialEq)]
pub struct OkxModuleConfig {
	pub base: TickerModuleBase,
	pub keepalive_interval: Duration,
}

impl OkxModuleConfig {
	pub(crate) fn from_value(value: &Value) -> Self {
		OkxModuleConfig {
			base: TickerModuleBase::from_value(value),
			keepalive_interval: Fields(value).duration("keepaliveInterval"),
		}
	}
}
