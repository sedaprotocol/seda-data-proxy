use super::ticker_module_config::{
	keepalive_interval_field, ticker_module_base_fields, ticker_module_route_schema, TickerDefaults, TickerModuleBase,
};
use super::Fields;
use crate::js::duration::Duration;
use crate::js::json::Value;
use crate::js::schema::{self, Schema};

pub const LIGHTER_STREAM_TYPES: [&str; 3] = ["ticker", "order_book", "trade"];

/// `LighterModuleConfigSchema`.
pub fn lighter_module_config_schema() -> Schema {
	let mut entries = vec![("type", schema::literal("lighter"))];
	entries.extend(ticker_module_base_fields(TickerDefaults {
		// ?readonly=true avoids geo-restriction on the public stream.
		ws_url: "wss://mainnet.zklighter.elliot.ai/stream?readonly=true",
		// Lighter allows 200 client WS messages per minute and 50 in flight,
		// counted per IP. Every proxy pod behind the same egress IP shares this
		// budget. 30 leaves room for six pods; a single instance with its own IP
		// can raise maxMessages to 180 to subscribe to many markets faster.
		max_messages: 30.0,
		max_messages_window: "1 minute",
		// Spread the subscribes sent on (re)connect so they never pile up past
		// the in-flight cap.
		max_burst: Some(20.0),
		max_burst_window: Some("1 second"),
	}));
	entries.extend([
		// Lighter closes a connection with no client frames for 2 minutes.
		("keepaliveInterval", keepalive_interval_field("60 seconds")),
		("streamType", schema::optional_default(schema::picklist(&LIGHTER_STREAM_TYPES), "ticker")),
		// Used only for the streamType "trade" to drop trades older than this.
		("tradesKeepSeconds", schema::optional_default(schema::number(), 60.0)),
	]);
	schema::strict_object(entries, None)
}

pub fn lighter_module_route_schema() -> Schema {
	ticker_module_route_schema("lighter")
}

#[derive(Clone, Debug, PartialEq)]
pub struct LighterModuleConfig {
	pub base: TickerModuleBase,
	pub keepalive_interval: Duration,
	pub stream_type: String,
	pub trades_keep_seconds: f64,
}

impl LighterModuleConfig {
	pub(crate) fn from_value(value: &Value) -> Self {
		let fields = Fields(value);
		LighterModuleConfig {
			base: TickerModuleBase::from_value(value),
			keepalive_interval: fields.duration("keepaliveInterval"),
			stream_type: fields.str("streamType"),
			trades_keep_seconds: fields.num("tradesKeepSeconds"),
		}
	}
}
