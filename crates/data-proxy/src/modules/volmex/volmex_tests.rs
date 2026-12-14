//! Port of `volmex.test.ts`. A local Socket.IO server replaces the mocked
//! `socket.io-client`, and a local HTTP server the mocked `fetch`.

use std::time::Duration;

use super::fake_socket_io::{FakeConnection, FakeServerOptions, FakeSocketIoServer};
use super::volmex::volmex_module_service;
use crate::config::config_parser::{Route, RouteKind, VolmexRouteSource};
use crate::config::route_config::RouteBase;
use crate::config::volmex_module_config::VolmexModuleConfig;
use crate::js::duration::Duration as JsDuration;
use crate::js::json::{stringify, Value};
use crate::modules::chainlink_streams::mock_http::{MockResponse, MockServer};
use crate::modules::module::{ModuleHandlers, ModuleRequest, ModuleResponse};
use crate::modules::shared::fake_websocket::wait_for;
use crate::modules::shared::price_cache::default_price_cache_ttl;
use crate::modules::ticker_module::test_support::{assert_json_eq, j, params};
use crate::services::socket_health::{now_millis, SocketHealthRegistry, WS_DISCONNECT_GRACE_MS};
use crate::utils::search_params::UrlSearchParams;

const BVIV_PRICE: &str = r#"{"symbol":"BVIV","price":42.57,"timestamp":1783951338255}"#;
const EVIV_PRICE: &str = r#"{"symbol":"EVIV","price":54.22,"timestamp":1783951338838}"#;

fn base_config(ws_base_url: &str, rest_base_url: &str) -> VolmexModuleConfig {
	VolmexModuleConfig {
		name: "volmex".into(),
		ws_base_url: ws_base_url.into(),
		rest_base_url: rest_base_url.into(),
		max_symbols_per_request: 100.0,
		volmex_api_key_env_key: "VOLMEX_API_KEY".into(),
		reconnect_delay_ms: 60_000.0,
		rest_fetch_timeout: JsDuration::seconds(15.0),
		price_cache_ttl: default_price_cache_ttl(),
		volmex_api_key: "test.jwt.token".into(),
	}
}

fn build_route() -> Route {
	let value = j(r#"{"type":"volmex","moduleName":"volmex","source":"ws","path":"/price/:symbols","fetchFromModule":"{:symbols}","method":["GET"]}"#);
	Route {
		base: RouteBase::from_value(&value),
		kind: RouteKind::Volmex(VolmexRouteSource::Ws {
			fetch_from_module: "{:symbols}".into(),
		}),
	}
}

fn build_rest_route(path: &str, upstream_path: &str, allowed_query_params: Option<&[&str]>) -> Route {
	let mut object = crate::js_object! {
		"type" => "volmex",
		"moduleName" => "volmex",
		"source" => "rest",
		"path" => path,
		"upstreamPath" => upstream_path,
		"method" => Value::array(vec![Value::from("GET")]),
	};
	if let Some(allowed) = allowed_query_params {
		object.insert("allowedQueryParams", Value::array(allowed.iter().map(|p| Value::from(*p)).collect()));
	}
	Route {
		base: RouteBase::from_value(&Value::object(object)),
		kind: RouteKind::Volmex(VolmexRouteSource::Rest {
			upstream_path: upstream_path.into(),
		}),
	}
}

fn get(url: &str) -> ModuleRequest {
	ModuleRequest {
		method: "GET".into(),
		url: url.into(),
		body: None,
	}
}

fn dummy_request() -> ModuleRequest {
	get("http://proxy.local/price/x")
}

fn stream_frame(price: &str) -> String {
	format!(r#"42["indices-messages-stream-private",{price}]"#)
}

async fn complete_handshake(connection: &FakeConnection) {
	wait_for(
		|| {
			connection
				.received()
				.iter()
				.any(|frame| frame == r#"42["fetch-indices-messages-private",{}]"#)
		},
		"indices subscribe",
	)
	.await;
}

fn with_price(price: &str) -> String {
	let mut object = crate::modules::shared::json::spread_object(&j(price));
	object.insert("__sedaHasPrice", Value::Bool(true));
	stringify(&Value::object(object))
}

fn body(response: &ModuleResponse) -> Value {
	j(&response.body)
}

// describe("VolmexModuleService.handleRequest")

#[tokio::test]
async fn serves_streamed_prices_and_flags_symbols_that_never_arrive() {
	let server = FakeSocketIoServer::start(FakeServerOptions::default()).await;
	let service = volmex_module_service(&base_config(&format!("{}/", server.url()), "https://rest.volmex.test"), &SocketHealthRegistry::new());
	service.start().await;
	let request = {
		let service = service.clone();
		tokio::spawn(async move {
			service
				.handle_request(&build_route(), &params(&[("symbols", "EVIV,BVIV,UNKNOWN")]), &dummy_request())
				.await
		})
	};

	let connection = server.wait_for_connection(0).await;
	// The trailing slash of wsBaseUrl is stripped; the JWT rides in the query.
	assert_eq!(connection.uri, "/socket.io/?jwtToken=test.jwt.token&EIO=4&transport=websocket");
	complete_handshake(&connection).await;
	connection.send(&stream_frame(EVIV_PRICE));
	connection.send(&stream_frame(BVIV_PRICE));

	let response = request.await.unwrap();
	assert_eq!(response.status, 200);
	assert_eq!(response.header("content-type"), Some("text/plain;charset=UTF-8"));
	assert_json_eq(
		&body(&response),
		&format!(
			r#"[{},{},{{"symbol":"UNKNOWN","__sedaHasPrice":false}}]"#,
			with_price(EVIV_PRICE),
			with_price(BVIV_PRICE)
		),
	);
}

#[tokio::test]
async fn serves_a_previously_cached_price_on_a_later_request() {
	let server = FakeSocketIoServer::start(FakeServerOptions::default()).await;
	let service = volmex_module_service(&base_config(&server.url(), "https://rest.volmex.test"), &SocketHealthRegistry::new());
	service.start().await;
	let requests = {
		let service = service.clone();
		tokio::spawn(async move {
			let params = params(&[("symbols", "BVIV")]);
			let first = service.handle_request(&build_route(), &params, &dummy_request()).await;
			let second = service.handle_request(&build_route(), &params, &dummy_request()).await;
			(first, second)
		})
	};

	let connection = server.wait_for_connection(0).await;
	complete_handshake(&connection).await;
	connection.send(&stream_frame(BVIV_PRICE));

	let (first, second) = requests.await.unwrap();
	assert_eq!(first.status, 200);
	assert_eq!(second.status, 200);
	assert_json_eq(&body(&first), &format!("[{}]", with_price(BVIV_PRICE)));
	assert_json_eq(&body(&second), &format!("[{}]", with_price(BVIV_PRICE)));
	// `{ ...price, __sedaHasPrice }` keeps the schema key order.
	assert_eq!(
		second.body,
		r#"[{"symbol":"BVIV","price":42.57,"timestamp":1783951338255,"__sedaHasPrice":true}]"#
	);
}

#[tokio::test]
async fn rejects_when_more_symbols_than_max_symbols_per_request_are_requested() {
	let config = VolmexModuleConfig {
		max_symbols_per_request: 2.0,
		..base_config("ws://127.0.0.1:1", "https://rest.volmex.test")
	};
	let service = volmex_module_service(&config, &SocketHealthRegistry::new());

	let response = service
		.handle_request(&build_route(), &params(&[("symbols", "BVIV,EVIV,SVIV")]), &dummy_request())
		.await;
	assert_eq!(response.status, 400);
	assert_eq!(
		response.body,
		r#"{"data_proxy_error":"Failed to handle Volmex request: Too many symbols requested, max is 2 but got 3","status":400,"_tag":"FailedToHandleVolmexRequestError"}"#
	);
}

// describe("VolmexModuleService.handleRequest (REST)")

#[tokio::test]
async fn proxies_to_rest_base_url_plus_upstream_path_with_jwt_and_forwards_query_params() {
	let rest = MockServer::start(|_| MockResponse::json(r#"{"s":"ok","t":[1],"c":[42]}"#)).await;
	let service = volmex_module_service(&base_config("ws://127.0.0.1:1", &rest.url("")), &SocketHealthRegistry::new());
	let route = build_rest_route("/history", "/v2/history", Some(&["symbol", "resolution", "from", "to"]));

	let response = service
		.handle_request(
			&route,
			&params(&[]),
			&get("http://proxy.local/history?symbol=BVIV&resolution=D&from=1&to=2&ignored=x"),
		)
		.await;
	assert_eq!(response.status, 200);
	assert_json_eq(&body(&response), r#"{"s":"ok","t":[1],"c":[42]}"#);

	let requests = rest.requests();
	assert_eq!(requests.len(), 1);
	let sent = &requests[0];
	let (path, query) = sent.target.split_once('?').unwrap();
	assert_eq!(path, "/v2/history");
	let query = UrlSearchParams::parse(query);
	assert_eq!(query.get("symbol"), Some("BVIV"));
	assert_eq!(query.get("resolution"), Some("D"));
	assert_eq!(query.get("from"), Some("1"));
	assert_eq!(query.get("to"), Some("2"));
	assert_eq!(query.get("ignored"), None);
	assert_eq!(sent.method, "GET");
	assert_eq!(sent.header("authorization"), Some("Bearer test.jwt.token"));
	assert_eq!(sent.header("accept"), Some("application/json"));
}

#[tokio::test]
async fn substitutes_path_params_in_upstream_path() {
	let rest = MockServer::start(|_| MockResponse::new(200, "{}")).await;
	let service = volmex_module_service(&base_config("ws://127.0.0.1:1", &rest.url("/")), &SocketHealthRegistry::new());
	let route = build_rest_route("/history/:symbol", "/v2/history/{:symbol}", None);

	let response = service
		.handle_request(&route, &params(&[("symbol", "BVIV")]), &get("http://proxy.local/history/BVIV"))
		.await;
	assert_eq!(response.status, 200);
	let requests = rest.requests();
	assert_eq!(requests.len(), 1);
	assert_eq!(requests[0].target, "/v2/history/BVIV");
}

#[tokio::test]
async fn passes_through_upstream_4xx_status() {
	let rest = MockServer::start(|_| MockResponse::new(400, "bad symbol")).await;
	let service = volmex_module_service(&base_config("ws://127.0.0.1:1", &rest.url("")), &SocketHealthRegistry::new());

	let response = service
		.handle_request(&build_rest_route("/history", "/v2/history", None), &params(&[]), &get("http://proxy.local/history"))
		.await;
	assert_eq!(response.status, 400);
	assert_eq!(response.body, "bad symbol");
	assert_eq!(response.header("content-type"), Some("application/json"));
}

#[tokio::test]
async fn returns_504_when_the_upstream_fetch_times_out() {
	let rest = MockServer::start_async(|_| {
		Box::pin(async {
			tokio::time::sleep(Duration::from_secs(60)).await;
			MockResponse::new(200, "late")
		})
	})
	.await;
	let config = VolmexModuleConfig {
		rest_fetch_timeout: JsDuration::millis(20.0),
		..base_config("ws://127.0.0.1:1", &rest.url(""))
	};
	let service = volmex_module_service(&config, &SocketHealthRegistry::new());

	let response = service
		.handle_request(&build_rest_route("/history", "/v2/history", None), &params(&[]), &get("http://proxy.local/history"))
		.await;
	assert_eq!(response.status, 504);
	assert_eq!(
		response.body,
		r#"{"data_proxy_error":"Failed to handle Volmex request: Volmex REST timed out after 20ms","status":504,"_tag":"FailedToHandleVolmexRequestError"}"#
	);
}

// describe("VolmexModuleService socket health")

#[tokio::test]
async fn reports_the_socket_to_health_only_after_it_stays_down_for_the_grace() {
	let server = FakeSocketIoServer::start(FakeServerOptions::default()).await;
	let registry = SocketHealthRegistry::new();
	let stale_later = || registry.stale_sockets(now_millis() + 60_000.0, WS_DISCONNECT_GRACE_MS);
	let config = VolmexModuleConfig {
		reconnect_delay_ms: 200.0,
		..base_config(&server.url(), "https://rest.volmex.test")
	};
	let service = volmex_module_service(&config, &registry);
	service.start().await;
	// `start` is idempotent.
	service.start().await;

	let connection = server.wait_for_connection(0).await;
	complete_handshake(&connection).await;
	assert_eq!(stale_later(), Vec::new());

	connection.close();
	wait_for(
		|| {
			let stale = stale_later();
			stale.len() == 1 && stale[0].module == "volmex" && stale[0].venue == "volmex"
		},
		"socket reported down",
	)
	.await;

	let reconnected = server.wait_for_connection(1).await;
	complete_handshake(&reconnected).await;
	assert_eq!(stale_later(), Vec::new());
	assert_eq!(server.connection_count(), 2);
}
