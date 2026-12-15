use super::ticker_module_config::{
	connection_stagger_field, ticker_module_base_fields, ticker_module_route_schema, TickerDefaults, TickerModuleBase,
};
use super::Fields;
use crate::js::duration::Duration;
use crate::js::json::Value;
use crate::js::schema::{self, integer, max_value, min_value, Schema};

pub const BINANCE_STREAM_TYPES: [&str; 4] = ["bookTicker", "trade", "depth@100ms", "depth@1000ms"];

/// `BinanceModuleConfigSchema`.
pub fn binance_module_config_schema() -> Schema {
	let mut entries = vec![("type", schema::literal("binance"))];
	entries.extend(ticker_module_base_fields(TickerDefaults {
		ws_url: "wss://stream.binance.com:9443/stream",
		// Leave room for automatic pong replies within Binance's 5 messages/second.
		max_messages: 4.0,
		max_messages_window: "1 second",
		max_burst: None,
		max_burst_window: None,
	}));
	entries.extend([
		("streamType", schema::optional_default(schema::picklist(&BINANCE_STREAM_TYPES), "bookTicker")),
		// Drop trades older than this when streamType is "trade".
		("tradesKeepSeconds", schema::optional_default(schema::number(), 10.0)),
		(
			"maxStreamsPerConnection",
			schema::optional_default(
				schema::pipe(
					schema::number(),
					vec![integer(None), min_value(1.0, None), max_value(1024.0, None)],
				),
				20.0,
			),
		),
		(
			"subscribeBatchSize",
			schema::optional_default(schema::pipe(schema::number(), vec![integer(None), min_value(1.0, None)]), 10.0),
		),
		("connectionStagger", connection_stagger_field("500 millis")),
	]);
	schema::strict_object(entries, None)
}

pub fn binance_module_route_schema() -> Schema {
	ticker_module_route_schema("binance")
}

#[derive(Clone, Debug, PartialEq)]
pub struct BinanceModuleConfig {
	pub base: TickerModuleBase,
	pub stream_type: String,
	pub trades_keep_seconds: f64,
	pub max_streams_per_connection: f64,
	pub subscribe_batch_size: f64,
	pub connection_stagger: Duration,
}

impl BinanceModuleConfig {
	pub(crate) fn from_value(value: &Value) -> Self {
		let fields = Fields(value);
		BinanceModuleConfig {
			base: TickerModuleBase::from_value(value),
			stream_type: fields.str("streamType"),
			trades_keep_seconds: fields.num("tradesKeepSeconds"),
			max_streams_per_connection: fields.num("maxStreamsPerConnection"),
			subscribe_batch_size: fields.num("subscribeBatchSize"),
			connection_stagger: fields.duration("connectionStagger"),
		}
	}
}
