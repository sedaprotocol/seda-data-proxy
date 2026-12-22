use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use super::ticker_module::{
	create_ticker_module_service, parse_uppercase_symbol, CreateTickerModuleServiceParams, TickerDeps, TickerModuleService,
};
use crate::config::okx_module_config::OkxModuleConfig;
use crate::js::json::{stringify, Object, Value};
use crate::modules::module::ModuleHandlers;
use crate::modules::shared::json::{map_data_items, parse_json_record};
use crate::modules::shared::price_cache::PriceCache;
use crate::modules::shared::venue_ws::{
	create_venue_ws, CreateVenueWsParams, ErrorCode, Keepalive, ParsedTickersFrame, VenueParsedInbound, VenueWs,
	VenueWsConfig,
};
use crate::services::socket_health::SocketHealthRegistry;

pub const TICKERS_CHANNEL: &str = "tickers";
pub const PING_FRAME: &str = "ping";
pub const PONG_FRAME: &str = "pong";

pub fn create(config: &OkxModuleConfig, health: &SocketHealthRegistry) -> Arc<dyn ModuleHandlers> {
	okx_module_service(config, health, TickerDeps::default())
}

/// `OkxModuleService(config, health)`.
pub fn okx_module_service(
	config: &OkxModuleConfig,
	health: &SocketHealthRegistry,
	deps: TickerDeps,
) -> Arc<TickerModuleService<String, Value>> {
	let ws_config = config.clone();
	let health = health.clone();
	create_ticker_module_service(CreateTickerModuleServiceParams {
		venue: "okx",
		route_type: "okx",
		identity_field: "instId",
		config: config.base.clone(),
		parse_key: parse_uppercase_symbol,
		create_ws: Box::new(move |cache| create_okx_ws(&ws_config, cache, &health, &deps)),
		cache_apply: None,
		cache_post_read_update: None,
		stream_type: None,
	})
}

fn control_frame(op: &str, inst_ids: &[String], id: &str) -> String {
	let mut object = Object::with_capacity(3);
	object.insert("id", Value::from(id));
	object.insert("op", Value::from(op));
	object.insert(
		"args",
		Value::array(
			inst_ids
				.iter()
				.map(|inst_id| {
					let mut arg = Object::with_capacity(2);
					arg.insert("channel", Value::from(TICKERS_CHANNEL));
					arg.insert("instId", Value::from(inst_id.as_str()));
					Value::object(arg)
				})
				.collect(),
		),
	);
	stringify(&Value::object(object))
}

pub fn build_subscribe_frame(inst_ids: &[String], id: &str) -> String {
	control_frame("subscribe", inst_ids, id)
}

pub fn build_unsubscribe_frame(inst_ids: &[String], id: &str) -> String {
	control_frame("unsubscribe", inst_ids, id)
}

/// `parseInboundFrame(raw)`.
pub fn parse_inbound_frame(raw: &str) -> Option<VenueParsedInbound<String, Value>> {
	if raw == PONG_FRAME {
		return Some(VenueParsedInbound::Pong);
	}

	let json = parse_json_record(raw)?;

	let event = json.get("event").and_then(Value::as_str);
	if event == Some("error") || event == Some("notice") {
		return Some(VenueParsedInbound::Error {
			code: match json.get("code") {
				Some(Value::String(code)) => ErrorCode::String(code.to_lossy().into_owned()),
				_ => ErrorCode::Null,
			},
			message: json.get("msg").and_then(Value::as_str).map(str::to_string),
		});
	}

	let channel_ok = match json.get("arg") {
		Some(Value::Object(arg)) => arg.get("channel").and_then(Value::as_str) == Some(TICKERS_CHANNEL),
		_ => false,
	};
	let data = json.get("data");
	if !channel_ok || !matches!(data, Some(Value::Array(_))) {
		return None;
	}

	let frames = map_data_items(data, |item| match item.get("instId") {
		Some(Value::String(inst_id)) => Some(ParsedTickersFrame::write(
			inst_id.to_lossy().to_uppercase(),
			Value::Object(item.clone()),
		)),
		_ => None,
	});
	if frames.is_empty() {
		return None;
	}
	Some(VenueParsedInbound::Tickers(frames))
}

/// `createOkxWS(config, cache, health, reconnectSchedule)`.
pub fn create_okx_ws(
	config: &OkxModuleConfig,
	cache: Arc<PriceCache<String, Value>>,
	health: &SocketHealthRegistry,
	deps: &TickerDeps,
) -> Arc<dyn VenueWs<String>> {
	let control_id = Arc::new(AtomicU64::new(0));
	let next_control_id = move || (control_id.fetch_add(1, Ordering::Relaxed) + 1).to_string();
	let next_unsubscribe_id = next_control_id.clone();

	create_venue_ws(CreateVenueWsParams {
		venue: "okx".to_string(),
		config: VenueWsConfig::from_ticker_base(&config.base),
		cache,
		health: health.clone(),
		reconnect_schedule: deps.reconnect_schedule.clone(),
		keepalive: Some(Keepalive {
			interval: config.keepalive_interval,
			ping_frame: PING_FRAME.to_string(),
			pong_frame: None,
		}),
		build_subscribe_frame: Box::new(move |keys| vec![build_subscribe_frame(keys, &next_control_id())]),
		build_unsubscribe_frame: Box::new(move |keys| vec![build_unsubscribe_frame(keys, &next_unsubscribe_id())]),
		parse_inbound_frame: Box::new(parse_inbound_frame),
		seed: None,
		transport: deps.transport.clone(),
		is_rate_limited: None,
		created_in_start: false,
	})
}
