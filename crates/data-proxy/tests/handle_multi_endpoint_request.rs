//! Port of `controllers/proxy/handle-multi-endpoint-request.test.ts`.

mod common;

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use common::{base_config, data_proxy, route, upstream_route, MockResponse, MockServer};
use data_proxy::config::config_parser::{Route, RouteKind};
use data_proxy::config::multi_endpoint_config::MultiEndpoint;
use data_proxy::controllers::proxy::handle_multi_endpoint_request::handle_multi_endpoint_request;
use data_proxy::controllers::proxy::ProxyContext;
use data_proxy::js::json::{self, Object, Value};
use data_proxy::modules::module::{FailedToHandleRequest, ModuleHandlers, ModuleRequest, ModuleResponse};
use data_proxy::modules::ModuleRegistry;
use data_proxy::proxy_server::ProxyServerOptions;
use data_proxy::server::{RequestContext, Response};
use data_proxy::utils::match_route_path::Params;
use indexmap::IndexMap;
use parking_lot::Mutex;

type Respond = Box<dyn Fn(&Route, &Params, &ModuleRequest) -> ModuleResponse + Send + Sync>;

struct TestModule(Respond);

#[async_trait]
impl ModuleHandlers for TestModule {
	async fn start(&self) {}

	async fn handle_request(&self, route: &Route, params: &Params, request: &ModuleRequest) -> ModuleResponse {
		(self.0)(route, params, request)
	}
}

fn module(respond: impl Fn(&Route, &Params, &ModuleRequest) -> ModuleResponse + Send + Sync + 'static) -> Arc<dyn ModuleHandlers> {
	Arc::new(TestModule(Box::new(respond)))
}

fn fetch_from_module(route: &Route) -> Option<&str> {
	match &route.kind {
		RouteKind::Binance { fetch_from_module } | RouteKind::Lighter { fetch_from_module } => Some(fetch_from_module),
		_ => None,
	}
}

/// Echoes `{type, params, fetchFromModule, body}` (`undefined`s dropped).
fn echo() -> Arc<dyn ModuleHandlers> {
	module(|route, params, request| {
		let mut body = Object::new();
		body.insert("type", Value::from(route.type_name()));
		let mut param_object = Object::new();
		for (key, value) in params {
			param_object.insert(key.as_str(), Value::from(value.as_str()));
		}
		body.insert("params", Value::object(param_object));
		if let Some(fetch) = fetch_from_module(route) {
			body.insert("fetchFromModule", Value::from(fetch));
		}
		if let Some(request_body) = &request.body {
			body.insert("body", Value::from(request_body.as_str()));
		}
		ModuleResponse::text(200, json::stringify(&Value::object(body)))
	})
}

fn ok_module(seen: Arc<Mutex<Vec<ModuleRequest>>>) -> Arc<dyn ModuleHandlers> {
	module(move |_, _, request| {
		seen.lock().push(request.clone());
		ModuleResponse::text(200, r#"{"ok":true}"#)
	})
}

fn binance_route() -> Route {
	route(
		RouteKind::Binance {
			fetch_from_module: "{:symbols}".into(),
		},
		"GET",
		"/binance/:symbols",
		"bin",
	)
}

fn lighter_route() -> Route {
	route(
		RouteKind::Lighter {
			fetch_from_module: "{:markets}".into(),
		},
		"GET",
		"/lighter/:markets",
		"lig",
	)
}

fn hydromancer_route() -> Route {
	route(RouteKind::Hydromancer, "POST", "/hydromancer/asset-context", "hydro")
}

fn default_multi() -> MultiEndpoint {
	MultiEndpoint {
		enable: true,
		path: "multi".into(),
		max_sub_requests: 20.0,
		concurrency: 5.0,
	}
}

async fn run_multi(
	body: &str,
	modules: Vec<(&str, Arc<dyn ModuleHandlers>)>,
	routes: Vec<Route>,
	multi: MultiEndpoint,
	headers: &[(&str, &str)],
	request_url: &str,
) -> Response {
	let mut config = base_config(routes);
	config.fast_only = true;
	let registry: ModuleRegistry = modules.into_iter().map(|(name, handlers)| (name.to_string(), handlers)).collect::<HashMap<_, _>>();
	let ctx = ProxyContext {
		config: Arc::new(config),
		data_proxy: Arc::new(data_proxy(None, None)),
		modules: Arc::new(registry),
		server_options: ProxyServerOptions {
			port: 0,
			disable_proof: true,
		},
	};
	let mut request_headers: IndexMap<String, String> = IndexMap::new();
	request_headers.insert("content-type".into(), "application/json".into());
	request_headers.insert("content-length".into(), body.len().to_string());
	for (name, value) in headers {
		request_headers.insert(name.to_string(), value.to_string());
	}
	let request = RequestContext {
		method: "POST".into(),
		url: request_url.into(),
		path: "/multi".into(),
		headers: request_headers,
		params: Default::default(),
		body: Some(body.into()),
		request_id: "test".into(),
	};
	handle_multi_endpoint_request(&ctx, &multi, &request).await.expect("no defect")
}

async fn run(body: &str, modules: Vec<(&str, Arc<dyn ModuleHandlers>)>, routes: Vec<Route>) -> Response {
	run_multi(body, modules, routes, default_multi(), &[], "http://localhost/proxy/multi").await
}

fn parse(response: &Response) -> Value {
	json::parse(&response.body_text()).unwrap()
}

#[tokio::test]
async fn fans_out_to_matching_routes_and_keys_results_by_id() {
	let response = run(
		r#"{"binance":{"path":"/binance/BTC,ETH"},"lighter":{"path":"/lighter/1,2"}}"#,
		vec![("bin", echo()), ("lig", echo())],
		vec![binance_route(), lighter_route()],
	)
	.await;
	assert_eq!(response.status, 200);
	assert_eq!(
		response.body_text(),
		r#"{"binance":{"type":"binance","params":{"symbols":"BTC,ETH"},"fetchFromModule":"{:symbols}"},"lighter":{"type":"lighter","params":{"markets":"1,2"},"fetchFromModule":"{:markets}"}}"#
	);
}

#[tokio::test]
async fn forwards_a_json_body_to_a_post_module_route() {
	let response = run(
		r#"{"hydro":{"path":"/hydromancer/asset-context","method":"POST","body":{"type":"assetContext","coins":"BTC,ETH"}}}"#,
		vec![("hydro", echo())],
		vec![hydromancer_route()],
	)
	.await;
	assert_eq!(
		response.body_text(),
		r#"{"hydro":{"type":"hydromancer","params":{},"body":"{\"type\":\"assetContext\",\"coins\":\"BTC,ETH\"}"}}"#
	);
}

#[tokio::test]
async fn returns_a_per_id_404_when_no_route_matches() {
	let response = run(r#"{"missing":{"path":"/nope/1"}}"#, vec![], vec![binance_route()]).await;
	assert_eq!(
		response.body_text(),
		r#"{"missing":{"error":"No configured route matches GET /nope/1","status":404}}"#
	);
}

#[tokio::test]
async fn captures_a_module_handler_failure_as_a_sub_request_error() {
	let failing = module(|_, _, _| {
		ModuleResponse::error(
			&FailedToHandleRequest {
				msg: "boom".into(),
			},
			500,
		)
	});
	let response = run(
		r#"{"binance":{"path":"/binance/BTC"},"lighter":{"path":"/lighter/1"}}"#,
		vec![("bin", echo()), ("lig", failing)],
		vec![binance_route(), lighter_route()],
	)
	.await;
	let body = parse(&response);
	assert_eq!(
		json::stringify(body.get("binance").unwrap()),
		r#"{"type":"binance","params":{"symbols":"BTC"},"fetchFromModule":"{:symbols}"}"#
	);
	let lighter = body.get("lighter").unwrap();
	assert_eq!(lighter.get("status").and_then(Value::as_f64), Some(500.0));
	assert!(lighter.get("error").and_then(Value::as_str).unwrap().contains("Failed to handle request: boom"));
}

#[tokio::test]
async fn rejects_requests_that_exceed_max_sub_requests() {
	let response = run_multi(
		r#"{"a":{"path":"/binance/BTC"},"b":{"path":"/binance/ETH"}}"#,
		vec![("bin", echo())],
		vec![binance_route()],
		MultiEndpoint {
			enable: true,
			path: "multi".into(),
			max_sub_requests: 1.0,
			concurrency: 1.0,
		},
		&[],
		"http://localhost/proxy/multi",
	)
	.await;
	assert_eq!(response.status, 400);
	assert!(parse(&response).get("error").and_then(Value::as_str).unwrap().contains("maxSubRequests"));
}

#[tokio::test]
async fn rejects_invalid_json_with_400() {
	let response = run("{not-json", vec![], vec![]).await;
	assert_eq!(response.status, 400);
	assert_eq!(response.body_text(), r#"{"error":"Multi endpoint request body must be valid JSON"}"#);
}

#[tokio::test]
async fn uses_sub_request_headers_and_ignores_parent_request_headers() {
	// Module requests carry no headers in the Rust port, so this observes them
	// on an upstream route instead.
	let upstream = MockServer::start(|_| MockResponse::json(r#"{"ok":true}"#)).await;
	let response = run_multi(
		r#"{"binance":{"path":"/binance/BTC","headers":{"x-custom":"from-body"}}}"#,
		vec![],
		vec![upstream_route("GET", "/binance/:symbols", &upstream.url("/prices/{:symbols}"))],
		default_multi(),
		&[("x-custom", "from-parent"), ("user-agent", "curl/8.7.1")],
		"http://localhost/proxy/multi",
	)
	.await;
	assert_eq!(response.status, 200);
	let seen = &upstream.requests()[0];
	assert_eq!(seen.header("content-length"), None);
	assert_eq!(seen.header("content-type"), None);
	assert_eq!(seen.header("user-agent"), Some("node"));
	assert_eq!(seen.header("x-custom"), Some("from-body"));
}

fn search(request: &ModuleRequest) -> Vec<(String, String)> {
	url::Url::parse(&request.url).unwrap().query_pairs().into_owned().collect()
}

fn get<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
	pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

#[tokio::test]
async fn forwards_parent_query_params_to_every_sub_request() {
	let seen = Arc::new(Mutex::new(Vec::new()));
	let response = run_multi(
		r#"{"binance":{"path":"/binance/BTC"},"lighter":{"path":"/lighter/1"}}"#,
		vec![("bin", ok_module(seen.clone())), ("lig", ok_module(seen.clone()))],
		vec![binance_route(), lighter_route()],
		default_multi(),
		&[],
		"http://localhost/proxy/multi?skipPriceErrors=true&foo=bar",
	)
	.await;
	assert_eq!(response.status, 200);
	let seen = seen.lock();
	assert_eq!(seen.len(), 2);
	for request in seen.iter() {
		let pairs = search(request);
		assert_eq!(get(&pairs, "skipPriceErrors"), Some("true"));
		assert_eq!(get(&pairs, "foo"), Some("bar"));
	}
}

#[tokio::test]
async fn lets_sub_request_query_params_override_parent_query_params() {
	let seen = Arc::new(Mutex::new(Vec::new()));
	let response = run_multi(
		r#"{"binance":{"path":"/binance/BTC","query":{"foo":"from-body","extra":"1"}}}"#,
		vec![("bin", ok_module(seen.clone()))],
		vec![binance_route()],
		default_multi(),
		&[],
		"http://localhost/proxy/multi?foo=from-parent&keep=yes",
	)
	.await;
	assert_eq!(response.status, 200);
	let pairs = search(&seen.lock()[0]);
	assert_eq!(get(&pairs, "foo"), Some("from-body"));
	assert_eq!(get(&pairs, "keep"), Some("yes"));
	assert_eq!(get(&pairs, "extra"), Some("1"));
}

#[tokio::test]
async fn lets_sub_request_query_params_remove_parent_query_params() {
	let seen: Arc<Mutex<HashMap<String, ModuleRequest>>> = Arc::new(Mutex::new(HashMap::new()));
	let capture = |name: &'static str| {
		let seen = seen.clone();
		module(move |_, _, request| {
			seen.lock().insert(name.to_string(), request.clone());
			ModuleResponse::text(200, r#"{"ok":true}"#)
		})
	};
	let response = run_multi(
		r#"{"binance":{"path":"/binance/BTC","query":{"source":"from-body","delete":null}},"lighter":{"path":"/lighter/1","query":{"keep":"no"}}}"#,
		vec![("bin", capture("binance")), ("lig", capture("lighter"))],
		vec![binance_route(), lighter_route()],
		default_multi(),
		&[],
		"http://localhost/proxy/multi?source=from-parent&keep=yes&delete=me",
	)
	.await;
	assert_eq!(response.status, 200);
	let seen = seen.lock();
	let binance = search(&seen["binance"]);
	assert_eq!(get(&binance, "source"), Some("from-body"), "Binance search source was not overridden");
	assert_eq!(get(&binance, "keep"), Some("yes"), "Binance search keep was not preserved");
	assert_eq!(get(&binance, "delete"), None, "Binance search delete was not removed");
	let lighter = search(&seen["lighter"]);
	assert_eq!(get(&lighter, "source"), Some("from-parent"), "Lighter search source was overridden");
	assert_eq!(get(&lighter, "keep"), Some("no"), "Lighter search keep was not overridden");
	assert_eq!(get(&lighter, "delete"), Some("me"), "Lighter search delete was removed");
}
