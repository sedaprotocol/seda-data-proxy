use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use super::binance::{combine_trades, retain_trades_within_window};
use super::ticker_module::{create_ticker_module_service, CreateTickerModuleServiceParams, TickerDeps, TickerModuleService};
use crate::config::lighter_module_config::LighterModuleConfig;
use crate::js::json::{stringify, Object, Value};
use crate::js::number::{is_integer, number_to_string, string_to_number};
use crate::modules::module::ModuleHandlers;
use crate::modules::shared::json::parse_json_record;
use crate::modules::shared::price_cache::PriceCache;
use crate::modules::shared::venue_ws::{
	create_venue_ws, CreateVenueWsParams, ErrorCode, InboundFrameAction, Keepalive, ParsedTickerFrames,
	ParsedTickersFrame, VenueParsedInbound, VenueWs, VenueWsConfig,
};
use crate::services::socket_health::SocketHealthRegistry;

pub const PING_FRAME: &str = r#"{"type":"ping"}"#;
pub const PONG_FRAME: &str = r#"{"type":"pong"}"#;

/// A Lighter market id: an integer JS number. `-0` and `0` are the same key
/// (`Map` SameValueZero).
#[derive(Clone, Copy)]
pub struct MarketId(f64);

impl MarketId {
	pub fn new(id: f64) -> Self {
		MarketId(if id == 0.0 { 0.0 } else { id })
	}

	pub fn value(self) -> f64 {
		self.0
	}
}

impl PartialEq for MarketId {
	fn eq(&self, other: &Self) -> bool {
		self.0 == other.0
	}
}

impl Eq for MarketId {}

impl Hash for MarketId {
	fn hash<H: Hasher>(&self, state: &mut H) {
		self.0.to_bits().hash(state);
	}
}

impl fmt::Display for MarketId {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(&number_to_string(self.0))
	}
}

impl fmt::Debug for MarketId {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		fmt::Display::fmt(self, f)
	}
}

fn trade_timestamp(trade: &Value) -> Option<f64> {
	match trade.as_object()?.get("timestamp")? {
		Value::Number(timestamp) if timestamp.is_finite() => Some(*timestamp),
		_ => None,
	}
}

fn trade_list(value: Option<&Value>) -> Option<&Arc<Vec<Value>>> {
	match value {
		Some(Value::Array(items)) => Some(items),
		_ => None,
	}
}

fn window_trades(
	previous: Option<&Arc<Vec<Value>>>,
	incoming: &Arc<Vec<Value>>,
	keep_millis: f64,
	now: f64,
) -> Arc<Vec<Value>> {
	retain_trades_within_window(&combine_trades(previous, incoming), keep_millis, now, trade_timestamp)
}

fn same_list(list: Option<&Arc<Vec<Value>>>, other: &Arc<Vec<Value>>) -> bool {
	list.is_some_and(|list| Arc::ptr_eq(list, other))
}

/// Concatenates a trade batch onto the cached window.
pub fn apply_lighter_trade_frame(prev: Option<&Value>, next: Value, keep_millis: f64, now: f64) -> Value {
	let prev_trades = trade_list(prev.and_then(|prev| prev.get("trades")));
	let prev_liquidations = trade_list(prev.and_then(|prev| prev.get("liquidation_trades")));
	let next_trades = trade_list(next.get("trades"));
	let next_liquidations = trade_list(next.get("liquidation_trades"));

	let trades = window_trades(prev_trades, &next_trades.cloned().unwrap_or_default(), keep_millis, now);
	let liquidation_trades = window_trades(
		prev_liquidations,
		&next_liquidations.cloned().unwrap_or_default(),
		keep_millis,
		now,
	);

	if let Some(prev) = prev {
		if same_list(prev_trades, &trades) && same_list(prev_liquidations, &liquidation_trades) {
			return prev.clone();
		}
	} else if same_list(next_trades, &trades) && same_list(next_liquidations, &liquidation_trades) {
		return next;
	}

	let mut frame = Object::with_capacity(2);
	frame.insert("trades", Value::Array(trades));
	frame.insert("liquidation_trades", Value::Array(liquidation_trades));
	Value::object(frame)
}

pub fn create(config: &LighterModuleConfig, health: &SocketHealthRegistry) -> Arc<dyn ModuleHandlers> {
	lighter_module_service(config, health, TickerDeps::default())
}

/// `LighterModuleService(config, health)`.
pub fn lighter_module_service(
	config: &LighterModuleConfig,
	health: &SocketHealthRegistry,
	deps: TickerDeps,
) -> Arc<TickerModuleService<MarketId, Value>> {
	let ws_config = config.clone();
	let health = health.clone();
	let mut params = CreateTickerModuleServiceParams {
		venue: "lighter",
		route_type: "lighter",
		identity_field: "marketId",
		config: config.base.clone(),
		parse_key: parse_market_id,
		create_ws: Box::new(move |cache| create_lighter_ws(&ws_config, cache, &health, &deps)),
		cache_apply: None,
		cache_post_read_update: None,
		stream_type: Some(config.stream_type.clone()),
	};

	if config.stream_type == "trade" {
		let keep_millis = config.trades_keep_seconds * 1000.0;
		params.cache_apply = Some(Arc::new(move |prev: Option<&Value>, next: Value, now: f64| {
			apply_lighter_trade_frame(prev, next, keep_millis, now)
		}));
		params.cache_post_read_update = Some(Arc::new(move |cache_hit: &Value, now: f64| {
			let mut empty = Object::with_capacity(2);
			empty.insert("trades", Value::array(Vec::new()));
			empty.insert("liquidation_trades", Value::array(Vec::new()));
			let kept = apply_lighter_trade_frame(Some(cache_hit), Value::object(empty), keep_millis, now);
			(!crate::modules::shared::json::same_ref(&kept, cache_hit)).then_some(kept)
		}));
	}
	create_ticker_module_service(params)
}

fn channel_frame(kind: &str, market_id: MarketId, stream_type: &str) -> String {
	let mut object = Object::with_capacity(2);
	object.insert("type", Value::from(kind));
	object.insert("channel", Value::from(format!("{stream_type}/{market_id}")));
	stringify(&Value::object(object))
}

pub fn build_subscribe_frame(market_id: MarketId, stream_type: &str) -> String {
	channel_frame("subscribe", market_id, stream_type)
}

pub fn build_unsubscribe_frame(market_id: MarketId, stream_type: &str) -> String {
	channel_frame("unsubscribe", market_id, stream_type)
}

/// `parseMarketId(token)`: `Number(token)` when it is an integer `>= 0`.
pub fn parse_market_id(token: &str) -> Option<MarketId> {
	let id = string_to_number(token);
	(is_integer(id) && id >= 0.0).then(|| MarketId::new(id))
}

/// The inbound `channel` is `{streamType}:{id}` even though subscribe sends
/// `{streamType}/{id}`. Accept either separator.
fn parse_market_id_from_channel(channel: Option<&Value>, stream_type: &str) -> Option<MarketId> {
	let channel = channel?.as_str()?;
	let mut parts = channel.split([':', '/']);
	let prefix = parts.next()?;
	let id_part = parts.next()?;
	if parts.next().is_some() || prefix != stream_type {
		return None;
	}
	let id = string_to_number(id_part);
	is_integer(id).then(|| MarketId::new(id))
}

fn read_trade_frame(json: &Object, market_id: MarketId) -> Option<ParsedTickerFrames<MarketId, Value>> {
	let trades = json.get("trades").filter(|trades| matches!(trades, Value::Array(_)))?;
	let mut frame = Object::with_capacity(2);
	frame.insert("trades", trades.clone());
	if let Some(liquidations @ Value::Array(_)) = json.get("liquidation_trades") {
		frame.insert("liquidation_trades", liquidations.clone());
	}
	Some(vec![ParsedTickersFrame::write(market_id, Value::object(frame))])
}

fn read_ticker_frame(json: &Object, market_id: MarketId) -> Option<ParsedTickerFrames<MarketId, Value>> {
	match json.get("ticker") {
		Some(payload @ Value::Object(_)) => Some(vec![ParsedTickersFrame::write(market_id, payload.clone())]),
		_ => None,
	}
}

fn is_nonce(value: Option<&Value>) -> Option<f64> {
	match value {
		Some(Value::Number(n)) if is_integer(*n) => Some(*n),
		_ => None,
	}
}

fn is_level(value: &Value) -> bool {
	match value {
		Value::Object(level) => {
			matches!(level.get("price"), Some(Value::String(_))) && matches!(level.get("size"), Some(Value::String(_)))
		}
		_ => false,
	}
}

fn read_levels(value: Option<&Value>) -> Option<&Arc<Vec<Value>>> {
	match value {
		Some(Value::Array(levels)) if levels.iter().all(is_level) => Some(levels),
		_ => None,
	}
}

fn is_zero_size(size: Option<&Value>) -> bool {
	match size {
		Some(Value::String(size)) => string_to_number(&size.to_lossy()) == 0.0,
		_ => false,
	}
}

fn level_is_zero(level: &Value) -> bool {
	is_zero_size(level.get("size"))
}

/// Size `"0"` removes the price. New prices append.
fn merge_levels(existing: &[Value], incoming: &[Value]) -> Vec<Value> {
	let mut levels: Vec<Value> = existing.to_vec();
	for next in incoming {
		let price = next.get("price").and_then(Value::as_jstr);
		let index = levels
			.iter()
			.position(|level| level.get("price").and_then(Value::as_jstr) == price);
		if level_is_zero(next) {
			if let Some(index) = index {
				levels.remove(index);
			}
			continue;
		}
		match index {
			Some(index) => levels[index] = next.clone(),
			None => levels.push(next.clone()),
		}
	}
	levels.retain(|level| !level_is_zero(level));
	levels
}

fn book_fields(frame: &Object, asks: Vec<Value>, bids: Vec<Value>) -> Value {
	let mut book = Object::with_capacity(frame.len());
	for (key, value) in frame.iter() {
		if key.as_str() == Some("asks") || key.as_str() == Some("bids") {
			continue;
		}
		book.insert(key.clone(), value.clone());
	}
	book.insert("asks", Value::array(asks));
	book.insert("bids", Value::array(bids));
	Value::object(book)
}

fn nonzero(levels: &[Value]) -> Vec<Value> {
	levels.iter().filter(|level| !level_is_zero(level)).cloned().collect()
}

/// `subscribed/order_book` replaces the book. `update/order_book` merges when
/// `begin_nonce` equals the previous `nonce`, otherwise asks for a fresh snapshot.
fn read_order_book_frame(
	json: &Object,
	cache: &PriceCache<MarketId, Value>,
	market_id: MarketId,
) -> Option<ParsedTickerFrames<MarketId, Value>> {
	let update = match json.get("type").and_then(Value::as_str) {
		Some("subscribed/order_book") => false,
		Some("update/order_book") => true,
		_ => return None,
	};

	let payload = match json.get("order_book") {
		Some(Value::Object(payload)) => payload,
		_ => return None,
	};
	let frame = || Value::Object(payload.clone());
	let asks = read_levels(payload.get("asks"));
	let bids = read_levels(payload.get("bids"));
	let nonce = is_nonce(payload.get("nonce"));
	let prev = cache.get_cached(&market_id);

	let (Some(asks), Some(bids), Some(_)) = (asks, bids, nonce) else {
		let action = if update && prev.is_some() {
			InboundFrameAction::Resubscribe
		} else {
			InboundFrameAction::Ignore
		};
		return Some(vec![ParsedTickersFrame::with_action(market_id, frame(), action)]);
	};

	if !update {
		return Some(vec![ParsedTickersFrame::with_action(
			market_id,
			book_fields(payload, nonzero(asks), nonzero(bids)),
			InboundFrameAction::Write,
		)]);
	}

	let Some(prev) = prev else {
		return Some(vec![ParsedTickersFrame::with_action(market_id, frame(), InboundFrameAction::Ignore)]);
	};
	let resubscribe = || Some(vec![ParsedTickersFrame::with_action(market_id, frame(), InboundFrameAction::Resubscribe)]);
	match is_nonce(payload.get("begin_nonce")) {
		Some(begin_nonce) if prev.get("nonce").and_then(Value::as_f64) == Some(begin_nonce) => {}
		_ => return resubscribe(),
	}
	let (Some(prev_asks), Some(prev_bids)) = (read_levels(prev.get("asks")), read_levels(prev.get("bids"))) else {
		return resubscribe();
	};
	Some(vec![ParsedTickersFrame::with_action(
		market_id,
		book_fields(payload, merge_levels(prev_asks, asks), merge_levels(prev_bids, bids)),
		InboundFrameAction::Write,
	)])
}

/// `parseInboundFrame(raw, streamType, cache)`.
pub fn parse_inbound_frame(
	raw: &str,
	stream_type: &str,
	cache: &PriceCache<MarketId, Value>,
) -> Option<VenueParsedInbound<MarketId, Value>> {
	let json = parse_json_record(raw)?;
	if json.get("type").and_then(Value::as_str) == Some("ping") {
		return Some(VenueParsedInbound::Ping);
	}

	if let Some(Value::Object(error)) = json.get("error") {
		return Some(VenueParsedInbound::Error {
			code: match error.get("code") {
				Some(Value::Number(code)) => ErrorCode::Number(*code),
				_ => ErrorCode::Null,
			},
			message: error.get("message").and_then(Value::as_str).map(str::to_string),
		});
	}

	let market_id = parse_market_id_from_channel(json.get("channel"), stream_type)?;
	let frames = match stream_type {
		"trade" => read_trade_frame(&json, market_id),
		"ticker" => read_ticker_frame(&json, market_id),
		"order_book" => read_order_book_frame(&json, cache, market_id),
		_ => None,
	}?;
	Some(VenueParsedInbound::Tickers(frames))
}

/// `Too Many Websocket Messages!` and `Too Many Inflight Messages!`. Lighter
/// drops the message but keeps the connection open.
fn is_rate_limited(code: &ErrorCode) -> bool {
	matches!(code, ErrorCode::Number(code) if *code == 30009.0 || *code == 30010.0)
}

/// `createLighterWS(config, cache, health, reconnectSchedule)`.
pub fn create_lighter_ws(
	config: &LighterModuleConfig,
	cache: Arc<PriceCache<MarketId, Value>>,
	health: &SocketHealthRegistry,
	deps: &TickerDeps,
) -> Arc<dyn VenueWs<MarketId>> {
	let subscribe_stream: Arc<str> = config.stream_type.as_str().into();
	let unsubscribe_stream = subscribe_stream.clone();
	let parse_stream = subscribe_stream.clone();
	let parse_cache = cache.clone();
	create_venue_ws(CreateVenueWsParams {
		venue: "lighter".to_string(),
		config: VenueWsConfig::from_ticker_base(&config.base),
		cache,
		health: health.clone(),
		reconnect_schedule: deps.reconnect_schedule.clone(),
		keepalive: Some(Keepalive {
			interval: config.keepalive_interval,
			ping_frame: PING_FRAME.to_string(),
			pong_frame: Some(PONG_FRAME.to_string()),
		}),
		build_subscribe_frame: Box::new(move |keys: &[MarketId]| {
			keys.iter().map(|id| build_subscribe_frame(*id, &subscribe_stream)).collect()
		}),
		build_unsubscribe_frame: Box::new(move |keys: &[MarketId]| {
			keys.iter().map(|id| build_unsubscribe_frame(*id, &unsubscribe_stream)).collect()
		}),
		parse_inbound_frame: Box::new(move |raw| parse_inbound_frame(raw, &parse_stream, &parse_cache)),
		seed: None,
		transport: deps.transport.clone(),
		is_rate_limited: Some(is_rate_limited),
		created_in_start: false,
	})
}
