use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use super::binance_depth::{create_depth_sync, default_depth_snapshot_fetcher, DepthSnapshotFetcher, DepthSync};
use super::ticker_module::{
	create_ticker_module_service, parse_uppercase_symbol, CreateTickerModuleServiceParams, TickerDeps, TickerModuleService,
};
use crate::config::binance_module_config::BinanceModuleConfig;
use crate::js::json::{stringify, Object, Value};
use crate::modules::module::ModuleHandlers;
use crate::modules::shared::json::{parse_json_record, same_ref};
use crate::modules::shared::price_cache::PriceCache;
use crate::modules::shared::sharded_venue_ws::{create_sharded_venue_ws, CreateShardedVenueWsParams};
use crate::modules::shared::venue_ws::{
	create_venue_ws, CreateVenueWsParams, ErrorCode, ParsedTickersFrame, VenueParsedInbound, VenueWs, VenueWsConfig,
};
use crate::services::socket_health::SocketHealthRegistry;

pub fn create(config: &BinanceModuleConfig, health: &SocketHealthRegistry) -> Arc<dyn ModuleHandlers> {
	binance_module_service(config, health, TickerDeps::default(), default_depth_snapshot_fetcher())
}

/// `BinanceModuleService(config, health)`.
pub fn binance_module_service(
	config: &BinanceModuleConfig,
	health: &SocketHealthRegistry,
	deps: TickerDeps,
	fetch: DepthSnapshotFetcher,
) -> Arc<TickerModuleService<String, Value>> {
	let ws_config = config.clone();
	let health = health.clone();
	let mut params = CreateTickerModuleServiceParams {
		venue: "binance",
		route_type: "binance",
		identity_field: "symbol",
		config: config.base.clone(),
		parse_key: parse_uppercase_symbol,
		create_ws: Box::new(move |cache| create_binance_ws(&ws_config, cache, &health, &deps, fetch)),
		cache_apply: None,
		cache_post_read_update: None,
		stream_type: Some(config.stream_type.clone()),
	};

	if config.stream_type == "trade" {
		let keep_millis = config.trades_keep_seconds * 1000.0;
		params.cache_apply = Some(Arc::new(move |prev: Option<&Value>, next: Value, now: f64| {
			apply_binance_trade_frame(prev, next, keep_millis, now)
		}));
		params.cache_post_read_update = Some(Arc::new(move |cache_hit: &Value, now: f64| {
			let mut empty = Object::with_capacity(2);
			empty.insert("s", cache_hit.get("s").cloned().unwrap_or(Value::Null));
			empty.insert("trades", Value::array(Vec::new()));
			let kept = apply_binance_trade_frame(Some(cache_hit), Value::object(empty), keep_millis, now);
			(!same_ref(&kept, cache_hit)).then_some(kept)
		}));
	}

	create_ticker_module_service(params)
}

/// `buildStreamName(symbol, streamType)`.
pub fn build_stream_name(symbol: &str, stream_type: &str) -> String {
	format!("{}@{}", symbol.to_lowercase(), stream_type)
}

fn control_frame(method: &str, stream_names: &[String], id: f64) -> String {
	let mut object = Object::with_capacity(3);
	object.insert("method", Value::from(method));
	object.insert(
		"params",
		Value::array(stream_names.iter().map(|name| Value::from(name.as_str())).collect()),
	);
	object.insert("id", Value::Number(id));
	stringify(&Value::object(object))
}

pub fn build_subscribe_frame(stream_names: &[String], id: f64) -> String {
	control_frame("SUBSCRIBE", stream_names, id)
}

pub fn build_unsubscribe_frame(stream_names: &[String], id: f64) -> String {
	control_frame("UNSUBSCRIBE", stream_names, id)
}

fn trade_time(trade: &Value) -> Option<f64> {
	match trade.as_object()?.get("T")? {
		Value::Number(time) if time.is_finite() => Some(*time),
		_ => None,
	}
}

fn trade_list(value: Option<&Value>) -> Option<&Arc<Vec<Value>>> {
	match value {
		Some(Value::Array(items)) => Some(items),
		_ => None,
	}
}

/// Drops trades whose `time_of` (ms) is outside the window. Returns the same
/// list when nothing was dropped.
pub(super) fn retain_trades_within_window(
	trades: &Arc<Vec<Value>>,
	keep_millis: f64,
	now: f64,
	time_of: fn(&Value) -> Option<f64>,
) -> Arc<Vec<Value>> {
	let cutoff = now - keep_millis;
	let within = |trade: &Value| time_of(trade).is_some_and(|time| time >= cutoff);
	if trades.iter().all(within) {
		return trades.clone();
	}
	Arc::new(trades.iter().filter(|trade| within(trade)).cloned().collect())
}

pub(super) fn combine_trades(previous: Option<&Arc<Vec<Value>>>, incoming: &Arc<Vec<Value>>) -> Arc<Vec<Value>> {
	let Some(previous) = previous else {
		return incoming.clone();
	};
	if incoming.is_empty() {
		return previous.clone();
	}
	let mut combined = Vec::with_capacity(previous.len() + incoming.len());
	combined.extend(previous.iter().cloned());
	combined.extend(incoming.iter().cloned());
	Arc::new(combined)
}

/// Concatenates a trade batch onto the cached window.
pub fn apply_binance_trade_frame(prev: Option<&Value>, next: Value, keep_millis: f64, now: f64) -> Value {
	let prev_trades = trade_list(prev.and_then(|prev| prev.get("trades")));
	let next_trades = trade_list(next.get("trades"));
	let incoming = next_trades.cloned().unwrap_or_default();
	let trades = retain_trades_within_window(&combine_trades(prev_trades, &incoming), keep_millis, now, trade_time);

	if let Some(prev) = prev {
		if prev_trades.is_some_and(|prev_trades| Arc::ptr_eq(prev_trades, &trades)) {
			return prev.clone();
		}
	} else if next_trades.is_some_and(|next_trades| Arc::ptr_eq(next_trades, &trades)) {
		return next;
	}

	let symbol = match next.get("s") {
		Some(Value::String(s)) if !s.is_empty() => Value::String(s.clone()),
		_ => prev.and_then(|prev| prev.get("s")).cloned().unwrap_or_else(|| Value::from("")),
	};
	let mut frame = Object::with_capacity(2);
	frame.insert("s", symbol);
	frame.insert("trades", Value::Array(trades));
	Value::object(frame)
}

/// `parseInboundFrame(raw, streamType, depth)`.
pub fn parse_inbound_frame(
	raw: &str,
	stream_type: &str,
	depth: Option<&DepthSync>,
) -> Option<VenueParsedInbound<String, Value>> {
	let json = parse_json_record(raw)?;

	if let Some(Value::Object(error)) = json.get("error") {
		return Some(VenueParsedInbound::Error {
			code: match error.get("code") {
				Some(Value::Number(code)) => ErrorCode::Number(*code),
				_ => ErrorCode::Null,
			},
			message: error.get("msg").and_then(Value::as_str).map(str::to_string),
		});
	}

	let payload = match (json.get("stream"), json.get("data")) {
		(Some(Value::String(_)), Some(Value::Object(data))) => data.clone(),
		_ => json,
	};
	let symbol = match payload.get("s") {
		Some(Value::String(symbol)) if !symbol.is_empty() => symbol.to_lossy().into_owned(),
		_ => return None,
	};

	let frames = match stream_type {
		"bookTicker" => vec![ParsedTickersFrame::write(symbol.to_uppercase(), Value::Object(payload))],
		"trade" => {
			let key = symbol.to_uppercase();
			let mut frame = Object::with_capacity(2);
			frame.insert("s", Value::from(symbol));
			frame.insert("trades", Value::array(vec![Value::Object(payload)]));
			vec![ParsedTickersFrame::write(key, Value::object(frame))]
		}
		"depth@100ms" | "depth@1000ms" => depth?.ingest(&payload, &symbol)?,
		_ => return None,
	};
	Some(VenueParsedInbound::Tickers(frames))
}

/// `createBinanceWS(config, cache, health, reconnectSchedule)`.
pub fn create_binance_ws(
	config: &BinanceModuleConfig,
	cache: Arc<PriceCache<String, Value>>,
	health: &SocketHealthRegistry,
	deps: &TickerDeps,
	fetch: DepthSnapshotFetcher,
) -> Arc<dyn VenueWs<String>> {
	let control_id = Arc::new(AtomicU64::new(0));
	let stream_type: Arc<str> = config.stream_type.as_str().into();
	let batch_size = (config.subscribe_batch_size.floor() as usize).max(1);

	let depth = (config.stream_type.split('@').next() == Some("depth")).then(|| create_depth_sync(cache.clone(), fetch));

	let base = config.base.clone();
	let health = health.clone();
	let deps = deps.clone();
	create_sharded_venue_ws(CreateShardedVenueWsParams {
		max_keys_per_shard: config.max_streams_per_connection.floor() as usize,
		stagger: config.connection_stagger,
		create_shard: Box::new(move |index| {
			let mut ws_config = VenueWsConfig::from_ticker_base(&base);
			ws_config.name = format!("{}#{}", base.name, index + 1);

			let frames = |method: &'static str| {
				let control_id = control_id.clone();
				let stream_type = stream_type.clone();
				Box::new(move |keys: &[String]| {
					keys.chunks(batch_size)
						.map(|group| {
							let names: Vec<String> =
								group.iter().map(|symbol| build_stream_name(symbol, &stream_type)).collect();
							let id = control_id.fetch_add(1, Ordering::Relaxed) + 1;
							control_frame(method, &names, id as f64)
						})
						.collect()
				}) as Box<dyn Fn(&[String]) -> Vec<String> + Send + Sync>
			};

			let parse_stream_type = stream_type.clone();
			let parse_depth = depth.clone();
			create_venue_ws(CreateVenueWsParams {
				venue: "binance".to_string(),
				config: ws_config,
				cache: cache.clone(),
				health: health.clone(),
				reconnect_schedule: deps.reconnect_schedule.clone(),
				keepalive: None,
				build_subscribe_frame: frames("SUBSCRIBE"),
				build_unsubscribe_frame: frames("UNSUBSCRIBE"),
				parse_inbound_frame: Box::new(move |raw| parse_inbound_frame(raw, &parse_stream_type, parse_depth.as_deref())),
				seed: depth.clone().map(|depth| depth as Arc<dyn crate::modules::shared::venue_ws::Seed<String>>),
				transport: deps.transport.clone(),
				is_rate_limited: None,
				created_in_start: true,
			}) as Arc<dyn VenueWs<String>>
		}),
	})
}
