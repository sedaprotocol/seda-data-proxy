use std::sync::Arc;

use super::ticker_module::{
	create_ticker_module_service, parse_uppercase_symbol, CreateTickerModuleServiceParams, TickerDeps, TickerFrame,
	TickerModuleService,
};
use crate::config::bybit_module_config::BybitModuleConfig;
use crate::js::json::{stringify, Object, Value};
use crate::modules::module::ModuleHandlers;
use crate::modules::shared::json::{map_data_items, parse_json_record};
use crate::modules::shared::price_cache::PriceCache;
use crate::modules::shared::venue_ws::{
	create_venue_ws, CreateVenueWsParams, ErrorCode, Keepalive, ParsedTickersFrame, VenueParsedInbound, VenueWs,
	VenueWsConfig,
};
use crate::services::socket_health::SocketHealthRegistry;

pub const TICKERS_TOPIC_PREFIX: &str = "tickers.";
pub const PING_FRAME: &str = r#"{"op":"ping"}"#;

/// A Bybit ticker. `delta` is the TS non-enumerable `frameType` marker: it
/// steers the cache merge and never shows up in the cached ticker.
#[derive(Clone, Debug)]
pub struct BybitPriceFrame {
	pub value: Value,
	pub delta: bool,
}

impl TickerFrame for BybitPriceFrame {
	fn as_value(&self) -> &Value {
		&self.value
	}
}

/// A snapshot replaces the cached ticker. A delta copies changed fields onto it.
pub fn apply_bybit_frame(prev: Option<&BybitPriceFrame>, next: BybitPriceFrame) -> BybitPriceFrame {
	let value = match (prev, next.delta) {
		(Some(prev), true) => {
			let mut merged = match &prev.value {
				Value::Object(prev) => (**prev).clone(),
				_ => Object::new(),
			};
			if let Value::Object(next) = &next.value {
				merged.extend_from(next);
			}
			Value::object(merged)
		}
		_ => next.value,
	};
	BybitPriceFrame { value, delta: false }
}

pub fn create(config: &BybitModuleConfig, health: &SocketHealthRegistry) -> Arc<dyn ModuleHandlers> {
	bybit_module_service(config, health, TickerDeps::default())
}

/// `BybitModuleService(config, health)`.
pub fn bybit_module_service(
	config: &BybitModuleConfig,
	health: &SocketHealthRegistry,
	deps: TickerDeps,
) -> Arc<TickerModuleService<String, BybitPriceFrame>> {
	let ws_config = config.clone();
	let health = health.clone();
	create_ticker_module_service(CreateTickerModuleServiceParams {
		venue: "bybit",
		route_type: "bybit",
		identity_field: "symbol",
		config: config.base.clone(),
		parse_key: parse_uppercase_symbol,
		create_ws: Box::new(move |cache| create_bybit_ws(&ws_config, cache, &health, &deps)),
		cache_apply: Some(Arc::new(|prev: Option<&BybitPriceFrame>, next: BybitPriceFrame, _now: f64| {
			apply_bybit_frame(prev, next)
		})),
		cache_post_read_update: None,
		stream_type: None,
	})
}

fn topic_frame(op: &str, symbol: &str) -> String {
	let mut object = Object::with_capacity(2);
	object.insert("op", Value::from(op));
	object.insert("args", Value::array(vec![Value::from(format!("{TICKERS_TOPIC_PREFIX}{symbol}"))]));
	stringify(&Value::object(object))
}

/// One message per symbol. Bybit rejects every symbol in the argument when one symbol is invalid.
pub fn build_subscribe_frame(symbols: &[String]) -> Vec<String> {
	symbols.iter().map(|symbol| topic_frame("subscribe", symbol)).collect()
}

pub fn build_unsubscribe_frame(symbols: &[String]) -> Vec<String> {
	symbols.iter().map(|symbol| topic_frame("unsubscribe", symbol)).collect()
}

fn code_from_json(json: &Object) -> ErrorCode {
	match json.get("ret_code") {
		Some(Value::String(code)) => ErrorCode::String(code.to_lossy().into_owned()),
		Some(Value::Number(code)) => ErrorCode::String(crate::js::number::number_to_string(*code)),
		_ => ErrorCode::Null,
	}
}

/// `parseInboundFrame(raw)`.
pub fn parse_inbound_frame(raw: &str) -> Option<VenueParsedInbound<String, BybitPriceFrame>> {
	let json = parse_json_record(raw)?;

	if json.get("op").and_then(Value::as_str) == Some("pong") || json.get("ret_msg").and_then(Value::as_str) == Some("pong")
	{
		return Some(VenueParsedInbound::Pong);
	}

	if let Some(Value::Bool(false)) = json.get("success") {
		return Some(VenueParsedInbound::Error {
			code: code_from_json(&json),
			message: json.get("ret_msg").and_then(Value::as_str).map(str::to_string),
		});
	}

	let topic = json.get("topic").and_then(Value::as_str)?;
	let topic_symbol = topic.strip_prefix(TICKERS_TOPIC_PREFIX)?.to_uppercase();
	let delta = json.get("type").and_then(Value::as_str) == Some("delta");

	let frames = map_data_items(json.get("data"), |item| {
		let symbol = match item.get("symbol") {
			Some(Value::String(symbol)) => symbol.to_lossy().to_uppercase(),
			_ => topic_symbol.clone(),
		};
		if symbol.is_empty() {
			return None;
		}
		let mut frame = (**item).clone();
		frame.insert("symbol", Value::from(symbol.as_str()));
		Some(ParsedTickersFrame::write(
			symbol,
			BybitPriceFrame {
				value: Value::object(frame),
				delta,
			},
		))
	});
	if frames.is_empty() {
		return None;
	}
	Some(VenueParsedInbound::Tickers(frames))
}

/// `createBybitWS(config, cache, health, reconnectSchedule)`.
pub fn create_bybit_ws(
	config: &BybitModuleConfig,
	cache: Arc<PriceCache<String, BybitPriceFrame>>,
	health: &SocketHealthRegistry,
	deps: &TickerDeps,
) -> Arc<dyn VenueWs<String>> {
	create_venue_ws(CreateVenueWsParams {
		venue: "bybit".to_string(),
		config: VenueWsConfig::from_ticker_base(&config.base),
		cache,
		health: health.clone(),
		reconnect_schedule: deps.reconnect_schedule.clone(),
		keepalive: Some(Keepalive {
			interval: config.keepalive_interval,
			ping_frame: PING_FRAME.to_string(),
			pong_frame: None,
		}),
		build_subscribe_frame: Box::new(build_subscribe_frame),
		build_unsubscribe_frame: Box::new(build_unsubscribe_frame),
		parse_inbound_frame: Box::new(parse_inbound_frame),
		seed: None,
		transport: deps.transport.clone(),
		is_rate_limited: None,
		created_in_start: false,
	})
}
