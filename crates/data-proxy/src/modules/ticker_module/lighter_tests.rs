//! Port of `lighter.test.ts`.

use std::time::Duration as StdDuration;

use super::lighter::{build_subscribe_frame, lighter_module_service, MarketId};
use super::test_support::{assert_json_eq, fake_deps, handle, params, route, ticker_base};
use crate::config::config_parser::Route;
use crate::config::lighter_module_config::LighterModuleConfig;
use crate::js::duration::Duration;
use crate::js::json::{stringify, Value};
use crate::modules::module::ModuleHandlers;
use crate::modules::shared::fake_websocket::flush;
use crate::modules::shared::now_millis;
use crate::modules::shared::ws_transport::WsSocket;
use crate::services::socket_health::SocketHealthRegistry;

fn inner_ticker(symbol: &str) -> String {
	format!(
		r#""s":{},"a":{{"price":"63327.1","size":"0.05874"}},"b":{{"price":"63327.0","size":"0.28342"}},"last_updated_at":1780940152376949"#,
		stringify(&Value::from(symbol))
	)
}

fn ticker_message(market_id: u32, symbol: &str) -> String {
	format!(
		r#"{{"channel":"ticker:{market_id}","ticker":{{{}}},"timestamp":1780940152623,"type":"update/ticker"}}"#,
		inner_ticker(symbol)
	)
}

fn route_for(fetch_from_module: &str) -> Route {
	route("lighter", "lighter", "/price/:markets", fetch_from_module)
}

fn trade_at(trade_id: u32, timestamp: f64) -> String {
	format!(r#"{{"trade_id":{trade_id},"price":"2181.83","size":"0.1336","timestamp":{}}}"#, stringify(&Value::Number(timestamp)))
}

fn base_config() -> LighterModuleConfig {
	let mut base = ticker_base("lighter", "wss://lighter.test/stream");
	base.max_messages = 180.0;
	base.max_messages_window = Duration::minutes(1.0);
	base.symbols_cleanup_ttl = Duration::hours(1.0);
	LighterModuleConfig {
		base,
		keepalive_interval: Duration::seconds(60.0),
		stream_type: "ticker".into(),
		trades_keep_seconds: 60.0,
	}
}

fn with_symbols(symbols: &[&str]) -> LighterModuleConfig {
	let mut config = base_config();
	config.base.subscription_symbols = symbols.iter().map(|symbol| symbol.to_string()).collect();
	config
}

#[tokio::test(start_paused = true)]
async fn subscribes_seeded_markets_caches_a_delivered_ticker_and_serves_it_in_request_order() {
	let (deps, transport) = fake_deps();
	let service = lighter_module_service(&with_symbols(&["1"]), &SocketHealthRegistry::new(), deps);
	service.start().await;
	flush().await;

	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	flush().await;

	assert!(ws.sent().contains(&build_subscribe_frame(MarketId::new(1.0), "ticker")));

	ws.trigger_message(&ticker_message(1, "BTC"));
	flush().await;

	let response = handle(&*service, &route_for("1,NOPE"), &params(&[])).await;
	assert_eq!(response.status, 200);
	assert_json_eq(
		&response.body,
		&format!(
			r#"[{{"marketId":"1",{},"__sedaHasPrice":true}},{{"marketId":"NOPE","__sedaHasPrice":false}}]"#,
			inner_ticker("BTC")
		),
	);
}

#[tokio::test(start_paused = true)]
async fn subscribes_a_market_requested_for_the_first_time_and_resolves_once_its_ticker_lands() {
	let (deps, transport) = fake_deps();
	let service = lighter_module_service(&base_config(), &SocketHealthRegistry::new(), deps);
	service.start().await;
	flush().await;
	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	flush().await;

	let request_service = service.clone();
	let response = tokio::spawn(async move { handle(&*request_service, &route_for("2"), &params(&[])).await });
	flush().await;
	assert!(ws.sent().contains(&build_subscribe_frame(MarketId::new(2.0), "ticker")));

	ws.trigger_message(&ticker_message(2, "ETH"));
	let response = response.await.unwrap();

	assert_json_eq(
		&response.body,
		&format!(r#"[{{"marketId":"2",{},"__sedaHasPrice":true}}]"#, inner_ticker("ETH")),
	);
}

#[tokio::test(start_paused = true)]
async fn stops_vouching_for_cached_prices_once_the_socket_has_errored() {
	let (deps, transport) = fake_deps();
	let service = lighter_module_service(&with_symbols(&["1"]), &SocketHealthRegistry::new(), deps);
	service.start().await;
	flush().await;
	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	flush().await;
	ws.trigger_message(&ticker_message(1, "BTC"));
	flush().await;

	let fresh = handle(&*service, &route_for("1"), &params(&[])).await;
	let first = fresh.body.as_array().and_then(|prices| prices.first());
	assert_eq!(first.and_then(|price| price.get("__sedaHasPrice")).and_then(Value::as_bool), Some(true));

	ws.close();
	flush().await;

	let after_error = handle(&*service, &route_for("1"), &params(&[])).await;
	assert_json_eq(&after_error.body, r#"[{"marketId":"1","__sedaHasPrice":false}]"#);
}

#[tokio::test(start_paused = true)]
async fn keeps_a_trade_window_and_drops_aged_trades_when_the_request_is_served() {
	let config = LighterModuleConfig {
		stream_type: "trade".into(),
		trades_keep_seconds: 60.0,
		..with_symbols(&["0"])
	};

	let now = now_millis();
	let early = trade_at(1, now - 50_000.0);
	let mid = trade_at(2, now - 5_000.0);
	let fresh = trade_at(4, now - 1_000.0);
	let liquidation = trade_at(9, now - 5_000.0);

	let (deps, transport) = fake_deps();
	let service = lighter_module_service(&config, &SocketHealthRegistry::new(), deps);
	service.start().await;
	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	tokio::task::yield_now().await;

	ws.trigger_message(&format!(
		r#"{{"channel":"trade:0","type":"update/trade","trades":[{early},{{"trade_id":7,"price":"7","size":"1"}},{mid}],"liquidation_trades":[{},{liquidation}]}}"#,
		trade_at(8, now - 90_000.0)
	));
	ws.trigger_message(&format!(
		r#"{{"channel":"trade:0","type":"update/trade","trades":[{},{fresh}],"liquidation_trades":[]}}"#,
		trade_at(3, now - 70_000.0)
	));

	let within_window = handle(&*service, &route_for("0"), &params(&[])).await.body;
	tokio::time::sleep(StdDuration::from_secs(50)).await;
	let partly_aged = handle(&*service, &route_for("0"), &params(&[])).await.body;
	tokio::time::sleep(StdDuration::from_secs(20)).await;
	let aged_out = handle(&*service, &route_for("0"), &params(&[])).await.body;

	assert_json_eq(
		&within_window,
		&format!(
			r#"[{{"marketId":"0","trades":[{early},{mid},{fresh}],"liquidation_trades":[{liquidation}],"__sedaHasPrice":true}}]"#
		),
	);
	assert_json_eq(
		&partly_aged,
		&format!(
			r#"[{{"marketId":"0","trades":[{mid},{fresh}],"liquidation_trades":[{liquidation}],"__sedaHasPrice":true}}]"#
		),
	);
	assert_json_eq(&aged_out, r#"[{"marketId":"0","trades":[],"liquidation_trades":[],"__sedaHasPrice":true}]"#);
}

#[tokio::test(start_paused = true)]
async fn rejects_a_request_over_max_symbols_per_request_with_400() {
	let mut config = base_config();
	config.base.max_symbols_per_request = 1.0;
	let (deps, _transport) = fake_deps();
	let service = lighter_module_service(&config, &SocketHealthRegistry::new(), deps);

	let response = handle(&*service, &route_for("1,2"), &params(&[])).await;

	assert_eq!(response.status, 400);
}
