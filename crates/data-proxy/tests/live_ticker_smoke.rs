//! Live smoke test against the real Binance and OKX endpoints.
//!
//! `cargo test -p seda-data-proxy --test live_ticker_smoke -- --ignored --nocapture`

use std::sync::Arc;
use std::time::Duration;

use data_proxy::config::config_parser::{parse_config, Route};
use data_proxy::config::module_config::Module;
use data_proxy::js::json::{self, Value};
use data_proxy::modules::module::{ModuleHandlers, ModuleRequest};
use data_proxy::modules::ticker_module::{binance, okx};
use data_proxy::services::socket_health::SocketHealthRegistry;
use data_proxy::utils::match_route_path::Params;

const CONFIG: &str = r#"{
	"routes": [
		{ "type": "binance", "moduleName": "bin", "path": "/binance/:symbols", "fetchFromModule": "{:symbols}" },
		{ "type": "binance", "moduleName": "bindepth", "path": "/binance-depth/:symbols", "fetchFromModule": "{:symbols}" },
		{ "type": "okx", "moduleName": "okx", "path": "/okx/:symbols", "fetchFromModule": "{:symbols}" }
	],
	"modules": [
		{ "name": "bin", "type": "binance" },
		{ "name": "bindepth", "type": "binance", "streamType": "depth@100ms" },
		{ "name": "okx", "type": "okx" }
	]
}"#;

fn request(path: &str) -> ModuleRequest {
	ModuleRequest {
		method: "GET".into(),
		url: format!("http://proxy.local{path}"),
		body: None,
	}
}

/// Shortens depth books to the top 3 levels per side for printing.
fn summarize(body: &Value) -> String {
	let Some(items) = body.as_array() else {
		return json::stringify(body);
	};
	let summarized: Vec<Value> = items
		.iter()
		.map(|item| {
			let Some(object) = item.as_object() else {
				return item.clone();
			};
			let mut object = object.clone();
			for side in ["bids", "asks"] {
				if let Some(levels) = object.get(side).and_then(Value::as_array) {
					let top: Vec<Value> = levels.iter().take(3).cloned().collect();
					let total = levels.len();
					object.insert(side, Value::array(top));
					object.insert(format!("{side}Levels"), Value::Number(total as f64));
				}
			}
			Value::object(object)
		})
		.collect();
	json::stringify(&Value::array(summarized))
}

/// Module bodies captured from the TS proxy (the `body` of its upstream error
/// wrapper) for the same config.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "connects to live Binance and OKX endpoints"]
async fn live_module_responses_match_the_ts_proxy() {
	let input = json::parse(
		r#"{
		"routes": [
			{ "type": "binance", "moduleName": "bin", "path": "/binance/:symbols", "fetchFromModule": "{:symbols}" },
			{ "type": "okx", "moduleName": "okx", "path": "/okx/:symbols", "fetchFromModule": "{:symbols}" },
			{ "type": "bybit", "moduleName": "okx", "path": "/wrongtype/:symbols", "fetchFromModule": "{:symbols}" }
		],
		"modules": [
			{ "name": "bin", "type": "binance", "maxSymbolsPerRequest": 3 },
			{ "name": "okx", "type": "okx" }
		]
	}"#,
	)
	.unwrap();
	let parsed = parse_config(&input, &|_| None).0.expect("config parses");
	let health = SocketHealthRegistry::new();
	let (Module::Binance(bin), Module::Okx(okx_config)) = (&parsed.config.modules[0], &parsed.config.modules[1]) else {
		panic!("unexpected modules");
	};
	let bin = binance::create(bin, &health);
	let okx = okx::create(okx_config, &health);
	bin.start().await;
	okx.start().await;
	let routes = &parsed.config.routes;
	let call = |service: &Arc<dyn ModuleHandlers>, route: &Route, symbols: &str| {
		let service = service.clone();
		let route = route.clone();
		let symbols = symbols.to_string();
		async move {
			let mut params = Params::new();
			params.insert("symbols".into(), symbols);
			service.handle_request(&route, &params, &request("/")).await
		}
	};

	let too_many = call(&bin, &routes[0], "A,B,C,D").await;
	assert_eq!(too_many.status, 400);
	assert_eq!(
		too_many.body,
		r#"{"data_proxy_error":"Ticker error (bin): Too many symbols, max is 3 but got 4","status":400,"moduleName":"bin","_tag":"FailedToHandleTickerRequestError"}"#
	);

	let wrong_type = call(&okx, &routes[2], "BTC-USDT").await;
	assert_eq!(wrong_type.status, 500);
	assert_eq!(
		wrong_type.body,
		r#"{"data_proxy_error":"Failed to handle request: Route is not a Okx module","msg":"Route is not a Okx module","_tag":"FailedToHandleRequest","status":500}"#
	);

	let mixed = call(&bin, &routes[0], "BTCUSDT,NOPEUSDT").await;
	assert_eq!(mixed.status, 200);
	assert_eq!(mixed.header("content-type"), Some("application/json"));
	let mixed = json::parse(&mixed.body).unwrap();
	let keys: Vec<String> = mixed.as_array().unwrap()[0]
		.as_object()
		.unwrap()
		.keys()
		.map(|key| key.to_lossy().into_owned())
		.collect();
	assert_eq!(keys, ["u", "s", "b", "B", "a", "A", "symbol", "__sedaHasPrice"]);
	assert_eq!(json::stringify(&mixed.as_array().unwrap()[1]), r#"{"symbol":"NOPEUSDT","__sedaHasPrice":false}"#);

	let trimmed = call(&okx, &routes[1], " ,btc-usdt,").await;
	let trimmed = json::parse(&trimmed.body).unwrap();
	let item = &trimmed.as_array().unwrap()[0];
	assert_eq!(item.get("instId").and_then(Value::as_str), Some("btc-usdt"));
	assert_eq!(item.get("instType").and_then(Value::as_str), Some("SPOT"));
	assert_eq!(item.get("__sedaHasPrice").and_then(Value::as_bool), Some(true));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "connects to live Binance and OKX endpoints"]
async fn live_binance_and_okx_prices() {
	let input = json::parse(CONFIG).unwrap();
	let parsed = parse_config(&input, &|_| None).0.expect("config parses");
	let health = SocketHealthRegistry::new();

	let mut services: Vec<(String, Arc<dyn ModuleHandlers>)> = Vec::new();
	for module in &parsed.config.modules {
		let service = match module {
			Module::Binance(config) => binance::create(config, &health),
			Module::Okx(config) => okx::create(config, &health),
			other => panic!("unexpected module {}", other.type_name()),
		};
		service.start().await;
		services.push((module.name().to_string(), service));
	}

	let lookups: Vec<(&Route, &str, &str)> = parsed
		.config
		.routes
		.iter()
		.map(|route| {
			let symbol = if route.type_name() == "okx" { "BTC-USDT" } else { "BTCUSDT" };
			(route, route.base.module_name.as_str(), symbol)
		})
		.collect();

	let run = |pass: &'static str| {
		let services = &services;
		let lookups = &lookups;
		async move {
			let mut results = Vec::new();
			for (route, module_name, symbol) in lookups {
				let service = &services.iter().find(|(name, _)| name == module_name).unwrap().1;
				let mut params = Params::new();
				params.insert("symbols".into(), symbol.to_string());
				let response = service
					.handle_request(route, &params, &request(&format!("/{module_name}/{symbol}")))
					.await;
				let body = json::parse(&response.body).expect("JSON body");
				println!("[{pass}] {module_name} {symbol} -> {} {}", response.status, summarize(&body));
				results.push((response.status, body));
			}
			results
		}
	};

	// The first pass subscribes; the second reads warmed caches.
	run("first").await;
	tokio::time::sleep(Duration::from_secs(10)).await;
	for (status, body) in run("after 10s").await {
		assert_eq!(status, 200);
		let item = &body.as_array().expect("array body")[0];
		assert_eq!(item.get("__sedaHasPrice").and_then(Value::as_bool), Some(true), "{}", json::stringify(&body));
	}
}
