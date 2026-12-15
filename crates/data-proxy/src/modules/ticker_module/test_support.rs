//! Helpers shared by the ticker module tests.

use std::sync::Arc;

use crate::config::config_parser::{Route, RouteKind};
use crate::config::route_config::RouteBase;
use crate::config::ticker_module_config::TickerModuleBase;
use crate::js::duration::Duration;
use crate::js::json::{parse, stringify, Value};
use crate::modules::module::{ModuleHandlers, ModuleRequest, ModuleResponse};
use crate::modules::shared::fake_websocket::FakeTransport;
use crate::modules::shared::price_cache::default_price_cache_ttl;
use crate::modules::shared::venue_ws::ReconnectSchedule;
use crate::utils::match_route_path::Params;

use super::ticker_module::TickerDeps;

/// Parses a JSON literal.
pub fn j(raw: &str) -> Value {
	parse(raw).unwrap_or_else(|error| panic!("invalid JSON in test: {error}: {raw}"))
}

/// `toEqual`: deep equality where object key order does not matter.
pub fn json_eq(left: &Value, right: &Value) -> bool {
	match (left, right) {
		(Value::Null, Value::Null) => true,
		(Value::Bool(a), Value::Bool(b)) => a == b,
		(Value::Number(a), Value::Number(b)) => a == b || (a.is_nan() && b.is_nan()),
		(Value::String(a), Value::String(b)) => a == b,
		(Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b.iter()).all(|(a, b)| json_eq(a, b)),
		(Value::Object(a), Value::Object(b)) => {
			a.len() == b.len() && a.iter().all(|(key, value)| b.get_key(key).is_some_and(|other| json_eq(value, other)))
		}
		_ => false,
	}
}

/// `toMatchObject`: every key of `expected` is present in `actual` with a
/// matching value; arrays must have the same length.
pub fn json_matches(actual: &Value, expected: &Value) -> bool {
	match (actual, expected) {
		(Value::Object(a), Value::Object(b)) => {
			b.iter().all(|(key, value)| a.get_key(key).is_some_and(|other| json_matches(other, value)))
		}
		(Value::Array(a), Value::Array(b)) => {
			a.len() == b.len() && a.iter().zip(b.iter()).all(|(a, b)| json_matches(a, b))
		}
		_ => json_eq(actual, expected),
	}
}

#[track_caller]
pub fn assert_json_eq(actual: &Value, expected: &str) {
	let expected = j(expected);
	assert!(
		json_eq(actual, &expected),
		"JSON mismatch\n  actual: {}\nexpected: {}",
		stringify(actual),
		stringify(&expected)
	);
}

#[track_caller]
pub fn assert_json_matches(actual: &Value, expected: &str) {
	let expected = j(expected);
	assert!(
		json_matches(actual, &expected),
		"JSON does not match\n  actual: {}\nexpected subset: {}",
		stringify(actual),
		stringify(&expected)
	);
}

/// The ticker fields every TS test config spells out; `priceCacheTtl` and
/// `priceWaitTimeout` are left at the price cache defaults.
pub fn ticker_base(name: &str, ws_url: &str) -> TickerModuleBase {
	TickerModuleBase {
		name: name.to_string(),
		ws_url: ws_url.to_string(),
		subscription_symbols: Vec::new(),
		max_symbols_per_request: 100.0,
		max_messages: 5.0,
		max_messages_window: Duration::seconds(1.0),
		max_burst: None,
		max_burst_window: None,
		reconnect_max_backoff: Duration::seconds(30.0),
		reconnect_stable_threshold: Duration::seconds(30.0),
		symbols_cleanup_ttl: Duration::minutes(2.0),
		symbols_cleanup_interval: Duration::seconds(30.0),
		price_cache_ttl: default_price_cache_ttl(),
		price_wait_timeout: Duration::seconds(3.0),
	}
}

/// A parsed route of `route_type` with `fetchFromModule`.
pub fn route(route_type: &str, module_name: &str, path: &str, fetch_from_module: &str) -> Route {
	let value = j(&format!(
		r#"{{"type":{},"moduleName":{},"path":{},"fetchFromModule":{},"method":["GET"]}}"#,
		stringify(&Value::from(route_type)),
		stringify(&Value::from(module_name)),
		stringify(&Value::from(path)),
		stringify(&Value::from(fetch_from_module)),
	));
	let fetch_from_module = fetch_from_module.to_string();
	let kind = match route_type {
		"binance" => RouteKind::Binance { fetch_from_module },
		"bybit" => RouteKind::Bybit { fetch_from_module },
		"lighter" => RouteKind::Lighter { fetch_from_module },
		"okx" => RouteKind::Okx { fetch_from_module },
		"lo-tech" => RouteKind::LoTech { fetch_from_module },
		_ => RouteKind::Upstream {
			upstream_url: "https://example.test".into(),
		},
	};
	Route {
		base: RouteBase::from_value(&value),
		kind,
	}
}

pub fn params(entries: &[(&str, &str)]) -> Params {
	entries.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect()
}

pub fn dummy_request() -> ModuleRequest {
	ModuleRequest {
		method: "GET".into(),
		url: "http://proxy.local/price/x".into(),
		body: None,
	}
}

/// Deps with a fake socket and the default reconnect schedule.
pub fn fake_deps() -> (TickerDeps, Arc<FakeTransport>) {
	let transport = FakeTransport::new();
	(
		TickerDeps {
			transport: transport.clone(),
			reconnect_schedule: None,
		},
		transport,
	)
}

/// Deps with a fake socket and a fixed reconnect delay.
pub fn fake_deps_spaced(delay: Duration) -> (TickerDeps, Arc<FakeTransport>) {
	let transport = FakeTransport::new();
	(
		TickerDeps {
			transport: transport.clone(),
			reconnect_schedule: Some(ReconnectSchedule::Spaced(delay)),
		},
		transport,
	)
}

pub struct Response {
	pub status: u16,
	pub body: Value,
}

pub fn read_response(response: ModuleResponse) -> Response {
	assert_eq!(response.header("content-type"), Some("application/json"));
	Response {
		status: response.status,
		body: j(&response.body),
	}
}

/// `svc.handleRequest(route, params, dummyRequest)`.
pub async fn handle(service: &dyn ModuleHandlers, route: &Route, params: &Params) -> Response {
	read_response(service.handle_request(route, params, &dummy_request()).await)
}
