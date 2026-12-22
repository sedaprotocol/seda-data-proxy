//! Port of `hydromancer.test.ts`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration as StdDuration;

use super::hydromancer::{hydromancer_module_service, HydromancerDeps, HydromancerModule};
use super::rest_fallback::REST_MAX_COINS_PER_REQUEST;
use super::test_support::{base_config, read, request, route, strings, MockRest, Response, RestReply};
use super::ws_client::{build_subscribe_frame, build_unsubscribe_frame, HydromancerChannel};
use crate::config::config_parser::Route;
use crate::config::hydromancer_module_config::HydromancerModuleConfig;
use crate::js::duration::Duration;
use crate::js::json::{stringify, Value};
use crate::modules::module::ModuleHandlers;
use crate::modules::shared::fake_websocket::{flush, FakeTransport};
use crate::modules::shared::now_millis;
use crate::modules::shared::ws_transport::WsSocket;
use crate::modules::ticker_module::test_support::{assert_json_eq, j};
use crate::services::socket_health::SocketHealthRegistry;

const WS_URL: &str = "wss://api.hydromancer.test/ws";

const BTC_CTX: &str =
	r#"{"oraclePx":"96500.50","markPx":"96485.25","midPx":"96490.50","impactPxs":["96490","96491"],"openInterest":"25401.1214"}"#;
const ETH_CTX: &str =
	r#"{"oraclePx":"3450.10","markPx":"3448.75","midPx":"3449.50","impactPxs":["3449","3450"],"openInterest":"192841.521"}"#;
const BTC_SNAPSHOT: &str =
	r#"{"coin":"BTC","levels":[[{"px":"96000","sz":"1.5","n":3}],[{"px":"96100","sz":"2.0","n":5}]],"time":1700000000000}"#;

fn btc_trade(coin: &str, side: &str, tid: f64, time: f64) -> Value {
	j(&format!(
		r#"{{"coin":"{coin}","side":"{side}","px":"62541.0","sz":"0.0006","hash":"0xabc","time":{time},"tid":{tid},"users":["0xf83fc34248744a304872e1ed40b9b10f54a64f6f","0x2ca4927174ba283d8a57f60ef3589844035a2930"]}}"#
	))
}

fn coins_json(coins: &[&str]) -> String {
	stringify(&Value::array(coins.iter().map(|coin| Value::from(*coin)).collect()))
}

/// `buildRequestBody(coins)`.
fn asset_context_body(coins: &[&str]) -> String {
	format!(r#"{{"type":"assetContext","coins":{}}}"#, coins_json(coins))
}

fn l2_book_body(coins: &[&str]) -> String {
	format!(r#"{{"type":"l2Book","coins":{}}}"#, coins_json(coins))
}

fn trades_body(coins: &[&str]) -> String {
	format!(r#"{{"type":"trades","coins":{}}}"#, coins_json(coins))
}

/// A module whose WS (if started) goes to a fake socket.
fn module(config: &HydromancerModuleConfig) -> (Arc<HydromancerModule>, Arc<FakeTransport>) {
	let transport = FakeTransport::new();
	let deps = HydromancerDeps {
		transport: transport.clone(),
		reconnect_schedule: None,
	};
	(hydromancer_module_service(config, &SocketHealthRegistry::new(), deps), transport)
}

async fn handle(module: &HydromancerModule, body: Option<&str>) -> Response {
	handle_route(module, &route(), body).await
}

async fn handle_route(module: &HydromancerModule, route: &Route, body: Option<&str>) -> Response {
	read(module.handle_request(route, &Default::default(), &request(body)).await)
}

/// `callHandle(config, coins, buildBody)` on a fresh module.
async fn call_handle(config: &HydromancerModuleConfig, body: &str) -> Response {
	let (module, _) = module(config);
	handle(&module, Some(body)).await
}

#[track_caller]
fn assert_body(response: &Response, expected: &str) {
	assert_eq!(response.content_type.as_deref(), Some("application/json"));
	assert_json_eq(&response.json(), expected);
}

fn ctx_batch(coins: &[&str]) -> String {
	let entries: Vec<String> = coins
		.iter()
		.map(|coin| {
			let ctx = match *coin {
				"BTC" => BTC_CTX,
				"ETH" => ETH_CTX,
				_ => "null",
			};
			format!("{}:{ctx}", stringify(&Value::from(*coin)))
		})
		.collect();
	format!("{{{}}}", entries.join(","))
}

/// Answers each `assetContext` request with the known contexts of its coins.
async fn ctx_server() -> MockRest {
	MockRest::start(|request, _| async move {
		let body = request.json();
		let coins: Vec<String> = body
			.get("coins")
			.and_then(Value::as_array)
			.map(|coins| coins.iter().filter_map(Value::as_str).map(str::to_string).collect())
			.unwrap_or_default();
		let coins: Vec<&str> = coins.iter().map(String::as_str).collect();
		RestReply::ok(ctx_batch(&coins))
	})
	.await
}

// describe("HydromancerModuleService.handleRequest (REST batch path)")

#[tokio::test]
async fn issues_a_single_batch_post_and_returns_one_entry_per_resolved_coin() {
	let rest = MockRest::fixed(200, &ctx_batch(&["BTC", "ETH"])).await;

	let response = call_handle(&rest.config(WS_URL), &asset_context_body(&["BTC", "ETH"])).await;
	assert_eq!(response.status, 200);
	assert_eq!(rest.calls(), 1);
	let sent = &rest.requests()[0];
	assert_eq!(sent.path, "/info");
	assert_eq!(sent.method, "POST");
	assert_json_eq(&sent.json(), r#"{"type":"assetContext","coins":["BTC","ETH"]}"#);
	assert_eq!(sent.header("authorization"), Some("Bearer test-api-key"));
	assert_body(&response, &format!(r#"{{"BTC":{BTC_CTX},"ETH":{ETH_CTX}}}"#));
}

#[tokio::test]
async fn supports_single_coin_asset_context_requests() {
	let rest = MockRest::fixed(200, &ctx_batch(&["BTC"])).await;

	let response = call_handle(&rest.config(WS_URL), r#"{"type":"assetContext","coin":"BTC"}"#).await;
	assert_eq!(response.status, 200);
	assert_eq!(rest.calls(), 1);
	let sent = &rest.requests()[0];
	assert_eq!(sent.path, "/info");
	assert_eq!(sent.method, "POST");
	assert_json_eq(&sent.json(), r#"{"type":"assetContext","coins":["BTC"]}"#);
	assert_eq!(sent.header("authorization"), Some("Bearer test-api-key"));
	assert_body(&response, BTC_CTX);
}

#[tokio::test]
async fn expands_a_comma_separated_coins_entry_in_request_body() {
	let rest = MockRest::fixed(200, &ctx_batch(&["BTC", "ETH"])).await;

	let response = call_handle(&rest.config(WS_URL), &asset_context_body(&["BTC,ETH"])).await;
	assert_eq!(response.status, 200);
	assert_eq!(rest.calls(), 1);
	assert_json_eq(&rest.requests()[0].json(), r#"{"type":"assetContext","coins":["BTC","ETH"]}"#);
	assert_body(&response, &format!(r#"{{"BTC":{BTC_CTX},"ETH":{ETH_CTX}}}"#));
}

#[tokio::test]
async fn expands_a_comma_delimited_coins_string_in_request_body() {
	let rest = MockRest::fixed(200, &ctx_batch(&["BTC", "ETH"])).await;

	let response = call_handle(&rest.config(WS_URL), r#"{"type":"assetContext","coins":"BTC,ETH"}"#).await;
	assert_eq!(response.status, 200);
	assert_eq!(rest.calls(), 1);
	assert_json_eq(&rest.requests()[0].json(), r#"{"type":"assetContext","coins":["BTC","ETH"]}"#);
	assert_body(&response, &format!(r#"{{"BTC":{BTC_CTX},"ETH":{ETH_CTX}}}"#));
}

#[tokio::test]
async fn does_not_expand_a_comma_separated_coin_entry_in_request_body() {
	// Upstream treats "BTC,ETH" as an unknown symbol.
	let rest = MockRest::fixed(200, r#"{"BTC,ETH":null}"#).await;

	let response = call_handle(&rest.config(WS_URL), r#"{"type":"assetContext","coin":"BTC,ETH"}"#).await;
	assert_eq!(response.status, 200);
	assert_eq!(rest.calls(), 1);
	// Singular `coin` is kept as one literal ticker.
	assert_json_eq(&rest.requests()[0].json(), r#"{"type":"assetContext","coins":["BTC,ETH"]}"#);
	assert_eq!(response.text, "null");
}

#[tokio::test]
async fn keeps_null_entries_for_coins_that_come_back_null() {
	let rest = MockRest::fixed(200, &format!(r#"{{"BTC":{BTC_CTX},"ZZZ":null}}"#)).await;

	let response = call_handle(&rest.config(WS_URL), &asset_context_body(&["BTC", "ZZZ"])).await;
	assert_eq!(response.status, 200);
	assert_body(&response, &format!(r#"{{"BTC":{BTC_CTX},"ZZZ":null}}"#));
}

#[tokio::test]
async fn returns_null_for_every_requested_coin_when_none_resolve() {
	let rest = MockRest::fixed(200, r#"{"ZZZ":null}"#).await;

	let response = call_handle(&rest.config(WS_URL), &asset_context_body(&["ZZZ"])).await;
	assert_eq!(response.status, 200);
	assert_body(&response, r#"{"ZZZ":null}"#);
}

#[tokio::test]
async fn passes_through_a_4xx_upstream_status() {
	let rest = MockRest::fixed(400, "Bad request").await;

	let response = call_handle(&rest.config(WS_URL), &asset_context_body(&["BTC"])).await;
	assert_eq!(response.status, 400);
	assert_body(
		&response,
		r#"{"data_proxy_error":"Hydromancer error: Hydromancer responded 400: Bad request","status":400,"_tag":"FailedToHandleHydromancerRequestError"}"#,
	);
}

#[tokio::test]
async fn retries_a_transient_503_and_returns_the_recovered_response() {
	let rest = MockRest::start(|_, call| async move {
		if call < 3 {
			return RestReply::new(
				503,
				"upstream connect error or disconnect/reset before headers. reset reason: remote connection failure",
			);
		}
		RestReply::ok(ctx_batch(&["BTC"]))
	})
	.await;

	let response = call_handle(&rest.config(WS_URL), &asset_context_body(&["BTC"])).await;
	assert_eq!(response.status, 200);
	assert_eq!(rest.calls(), 3);
	assert_body(&response, &format!(r#"{{"BTC":{BTC_CTX}}}"#));
}

#[tokio::test]
async fn retries_a_connection_error_and_returns_the_recovered_response() {
	let rest = MockRest::start(|_, call| async move {
		if call == 1 {
			return RestReply::Drop;
		}
		RestReply::ok(ctx_batch(&["BTC"]))
	})
	.await;

	let response = call_handle(&rest.config(WS_URL), &asset_context_body(&["BTC"])).await;
	assert_eq!(response.status, 200);
	assert_eq!(rest.calls(), 2);
}

#[tokio::test]
async fn gives_up_after_3_retries_and_surfaces_the_upstream_error() {
	let rest = MockRest::fixed(503, "upstream down").await;

	let response = call_handle(&rest.config(WS_URL), &asset_context_body(&["BTC"])).await;
	assert_eq!(response.status, 502);
	// 1 initial attempt + 3 retries.
	assert_eq!(rest.calls(), 4);
	assert_body(
		&response,
		r#"{"data_proxy_error":"Hydromancer error: Hydromancer responded 503: upstream down","status":502,"_tag":"FailedToHandleHydromancerRequestError"}"#,
	);
}

async fn hanging_server() -> MockRest {
	MockRest::start(|_, _| async {
		tokio::time::sleep(StdDuration::from_millis(500)).await;
		RestReply::ok("{}")
	})
	.await
}

fn short_timeout(rest: &MockRest) -> HydromancerModuleConfig {
	HydromancerModuleConfig {
		rest_fetch_timeout: Duration::millis(50.0),
		..rest.config(WS_URL)
	}
}

#[tokio::test]
async fn does_not_retry_a_timeout() {
	let rest = hanging_server().await;

	let response = call_handle(&short_timeout(&rest), &asset_context_body(&["BTC"])).await;
	assert_eq!(response.status, 504);
	assert_eq!(rest.calls(), 1);
}

#[tokio::test]
async fn returns_504_when_the_fetch_times_out() {
	let rest = hanging_server().await;

	let response = call_handle(&short_timeout(&rest), &asset_context_body(&["BTC"])).await;
	assert_eq!(response.status, 504);
	assert_body(
		&response,
		r#"{"data_proxy_error":"Hydromancer error: Hydromancer REST timed out after 50ms","status":504,"_tag":"FailedToHandleHydromancerRequestError"}"#,
	);
}

#[tokio::test]
async fn returns_502_when_the_response_shape_is_invalid() {
	let rest = MockRest::fixed(200, r#"{"BTC":{"oraclePx":1}}"#).await;

	let response = call_handle(&rest.config(WS_URL), &asset_context_body(&["BTC"])).await;
	assert_eq!(response.status, 502);
	let message = response.json().get("data_proxy_error").and_then(Value::as_str).unwrap().to_string();
	assert!(message.starts_with("Hydromancer error: Invalid Hydromancer response shape: "), "{message}");
}

#[tokio::test]
async fn returns_502_when_the_response_is_not_json() {
	let rest = MockRest::fixed(200, "not json").await;

	let response = call_handle(&rest.config(WS_URL), &asset_context_body(&["BTC"])).await;
	assert_eq!(response.status, 502);
	let message = response.json().get("data_proxy_error").and_then(Value::as_str).unwrap().to_string();
	assert!(message.starts_with("Hydromancer error: Hydromancer returned non-JSON body: "), "{message}");
}

#[tokio::test]
async fn rejects_when_more_coins_than_max_coins_per_request_are_requested() {
	let rest = MockRest::fixed(200, "{}").await;
	let tight_config = HydromancerModuleConfig {
		max_coins_per_request: 2.0,
		..rest.config(WS_URL)
	};

	let response = call_handle(&tight_config, &asset_context_body(&["BTC", "ETH", "SOL"])).await;
	assert_eq!(response.status, 400);
	assert_body(
		&response,
		r#"{"data_proxy_error":"Hydromancer error: Too many coins, max is 2 but got 3","status":400,"_tag":"FailedToHandleHydromancerRequestError"}"#,
	);
	assert_eq!(rest.calls(), 0);
}

#[tokio::test]
async fn chunks_rest_fallback_into_groups_of_20_coins_and_fetches_them_concurrently() {
	let coins: Vec<String> = (0..REST_MAX_COINS_PER_REQUEST * 3 + 7).map(|i| format!("C{i}")).collect();
	let expected_batches: Vec<Vec<String>> = coins.chunks(REST_MAX_COINS_PER_REQUEST).map(<[String]>::to_vec).collect();
	let in_flight = Arc::new(AtomicUsize::new(0));
	let max_in_flight = Arc::new(AtomicUsize::new(0));
	let rest = MockRest::start({
		let (in_flight, max_in_flight) = (in_flight.clone(), max_in_flight.clone());
		move |request, _| {
			let (in_flight, max_in_flight) = (in_flight.clone(), max_in_flight.clone());
			async move {
				let current = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
				max_in_flight.fetch_max(current, Ordering::SeqCst);
				tokio::time::sleep(StdDuration::from_millis(20)).await;
				in_flight.fetch_sub(1, Ordering::SeqCst);
				let body = request.json();
				let entries: Vec<String> = body
					.get("coins")
					.and_then(Value::as_array)
					.unwrap()
					.iter()
					.map(|coin| format!("{}:{BTC_CTX}", stringify(coin)))
					.collect();
				RestReply::ok(format!("{{{}}}", entries.join(",")))
			}
		}
	})
	.await;
	let config = HydromancerModuleConfig {
		max_coins_per_request: 100.0,
		..rest.config(WS_URL)
	};

	let coin_refs: Vec<&str> = coins.iter().map(String::as_str).collect();
	let response = call_handle(&config, &asset_context_body(&coin_refs)).await;

	assert_eq!(response.status, 200);
	let fetched_batches = rest.coin_batches();
	assert_eq!(fetched_batches.len(), expected_batches.len());
	for batch in &expected_batches {
		assert!(fetched_batches.contains(batch), "missing batch {batch:?}");
	}
	assert_eq!(max_in_flight.load(Ordering::SeqCst), expected_batches.len());
	let body = response.json();
	let keys: Vec<String> = body.as_object().unwrap().keys().map(|key| key.to_lossy().into_owned()).collect();
	assert_eq!(keys, coins);
	// Sample a random coin and check the content.
	let sample = &coins[rand::random::<usize>() % coins.len()];
	assert_json_eq(body.get(sample).unwrap(), BTC_CTX);
}

// describe("HydromancerModuleService.handleRequest (non-assetContext)")

#[tokio::test]
async fn forwards_the_body_to_the_upstream_rest_endpoint() {
	let rest = MockRest::fixed(200, "{}").await;
	let (module, _) = module(&rest.config(WS_URL));

	let body = r#"{"type":"fundingHistory","coin":"BTC"}"#;
	let response = handle(&module, Some(body)).await;
	assert_eq!(response.status, 200);
	assert_eq!(rest.calls(), 1);
	let sent = &rest.requests()[0];
	assert_eq!(sent.path, "/info");
	assert_eq!(sent.method, "POST");
	assert_eq!(sent.header("content-type"), Some("application/json"));
	assert_eq!(sent.header("authorization"), Some("Bearer test-api-key"));
	assert_eq!(sent.body, body);
}

#[tokio::test]
async fn retries_a_transient_503_on_the_forwarded_rest_path() {
	let rest = MockRest::start(|_, call| async move {
		if call == 1 {
			RestReply::new(503, "upstream connect error")
		} else {
			RestReply::ok(r#"{"ok":true}"#)
		}
	})
	.await;
	let (module, _) = module(&rest.config(WS_URL));

	let response = handle(&module, Some(r#"{"type":"fundingHistory","coin":"BTC"}"#)).await;
	assert_eq!(response.status, 200);
	assert_eq!(response.text, r#"{"ok":true}"#);
	assert_eq!(rest.calls(), 2);
}

#[tokio::test]
async fn passes_the_upstream_status_and_body_of_a_forwarded_request_through() {
	let rest = MockRest::fixed(422, "unknown type").await;
	let (module, _) = module(&rest.config(WS_URL));

	let response = handle(&module, Some("not json at all")).await;
	assert_eq!(response.status, 422);
	assert_eq!(response.text, "unknown type");
	assert_eq!(rest.requests()[0].body, "not json at all");
}

#[tokio::test]
async fn returns_400_when_no_body_is_given() {
	let rest = MockRest::fixed(200, "{}").await;
	let (module, _) = module(&rest.config(WS_URL));

	let response = handle(&module, None).await;
	assert_eq!(response.status, 400);
	assert_body(
		&response,
		r#"{"data_proxy_error":"Hydromancer error: Missing request body","status":400,"_tag":"FailedToHandleHydromancerRequestError"}"#,
	);
	assert_eq!(rest.calls(), 0);
}

#[tokio::test]
async fn rejects_a_route_that_is_not_a_hydromancer_module() {
	let (module, _) = module(&base_config(WS_URL));
	let mut other = route();
	other.kind = crate::config::config_parser::RouteKind::Upstream {
		upstream_url: "https://example.test".into(),
	};

	let response = handle_route(&module, &other, Some(&asset_context_body(&["BTC"]))).await;
	assert_eq!(response.status, 500);
	assert_body(
		&response,
		r#"{"data_proxy_error":"Failed to handle request: Route is not a Hydromancer module","msg":"Route is not a Hydromancer module","_tag":"FailedToHandleRequest","status":500}"#,
	);
}

// describe("HydromancerModuleService cache behavior")

#[tokio::test]
async fn serves_a_repeat_request_from_cache_without_hitting_rest() {
	let rest = MockRest::fixed(200, &ctx_batch(&["BTC"])).await;
	let (module, _) = module(&rest.config(WS_URL));

	let r1 = handle(&module, Some(&asset_context_body(&["BTC"]))).await;
	let r2 = handle(&module, Some(&asset_context_body(&["BTC"]))).await;

	assert_eq!(r1.status, 200);
	assert_eq!(r2.status, 200);
	assert_eq!(rest.calls(), 1);
	assert_body(&r1, &format!(r#"{{"BTC":{BTC_CTX}}}"#));
	assert_body(&r2, &format!(r#"{{"BTC":{BTC_CTX}}}"#));
}

#[tokio::test]
async fn refetches_via_rest_once_the_entry_is_older_than_stale_after() {
	let rest = MockRest::fixed(200, &ctx_batch(&["BTC"])).await;
	let tight_config = HydromancerModuleConfig {
		stale_after: Duration::millis(20.0),
		..rest.config(WS_URL)
	};
	let (module, _) = module(&tight_config);

	handle(&module, Some(&asset_context_body(&["BTC"]))).await;
	tokio::time::sleep(StdDuration::from_millis(60)).await;
	handle(&module, Some(&asset_context_body(&["BTC"]))).await;

	assert_eq!(rest.calls(), 2);
}

#[tokio::test]
async fn only_batches_the_coins_that_need_rest_leaving_cached_coins_untouched() {
	let rest = ctx_server().await;
	let (module, _) = module(&rest.config(WS_URL));

	let r1 = handle(&module, Some(&asset_context_body(&["BTC"]))).await;
	let r2 = handle(&module, Some(&asset_context_body(&["BTC", "ETH"]))).await;

	assert_eq!(r1.status, 200);
	assert_eq!(r2.status, 200);
	assert_eq!(rest.coin_batches(), vec![strings(&["BTC"]), strings(&["ETH"])]);
	assert_body(&r2, &format!(r#"{{"BTC":{BTC_CTX},"ETH":{ETH_CTX}}}"#));
}

// describe("HydromancerModuleService demand-driven subscriptions")

#[tokio::test]
async fn subscribes_via_ws_for_a_coin_first_seen_via_handle_request() {
	let rest = MockRest::fixed(200, &ctx_batch(&["BTC"])).await;
	let (module, transport) = module(&rest.config(WS_URL));
	module.start().await;

	let response = handle(&module, Some(&asset_context_body(&["BTC"]))).await;
	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	flush().await;

	assert_eq!(response.status, 200);
	assert_eq!(transport.len(), 1);
	assert_eq!(ws.sent(), vec![build_subscribe_frame(HydromancerChannel::ActiveAssetCtx, "BTC", None)]);
}

#[tokio::test]
async fn does_not_enqueue_a_coin_a_second_time_on_a_repeat_handle_request() {
	let rest = MockRest::fixed(200, &ctx_batch(&["BTC"])).await;
	let (module, transport) = module(&rest.config(WS_URL));
	module.start().await;

	handle(&module, Some(&asset_context_body(&["BTC"]))).await;
	handle(&module, Some(&asset_context_body(&["BTC"]))).await;

	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	flush().await;

	// Only one subscribe frame, even though handleRequest was called twice.
	assert_eq!(ws.sent(), vec![build_subscribe_frame(HydromancerChannel::ActiveAssetCtx, "BTC", None)]);
}

#[tokio::test]
async fn unsubscribes_a_coin_once_it_has_been_idle_past_coins_cleanup_ttl() {
	let rest = MockRest::fixed(200, &ctx_batch(&["BTC"])).await;
	let config = HydromancerModuleConfig {
		coins_cleanup_ttl: Duration::millis(150.0),
		coins_cleanup_interval: Duration::millis(20.0),
		..rest.config(WS_URL)
	};
	let (module, transport) = module(&config);
	module.start().await;

	handle(&module, Some(&asset_context_body(&["BTC"]))).await;

	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	flush().await;
	let after_subscribe = ws.sent();

	// Wait past the TTL plus at least one cleanup tick.
	tokio::time::sleep(StdDuration::from_millis(250)).await;

	assert_eq!(after_subscribe, vec![build_subscribe_frame(HydromancerChannel::ActiveAssetCtx, "BTC", None)]);
	assert_eq!(
		ws.sent(),
		vec![
			build_subscribe_frame(HydromancerChannel::ActiveAssetCtx, "BTC", None),
			build_unsubscribe_frame(HydromancerChannel::ActiveAssetCtx, "BTC"),
		]
	);
}

#[tokio::test(start_paused = true)]
async fn idle_l2_book_cleanup_fails_an_in_flight_waiter_and_unsubscribes() {
	let config = HydromancerModuleConfig {
		l2_book_wait_timeout: Duration::minutes(10.0),
		l2_book_cleanup_ttl: Duration::millis(150.0),
		l2_book_cleanup_interval: Duration::millis(20.0),
		..base_config(WS_URL)
	};
	let (module, transport) = module(&config);
	module.start().await;
	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();

	let started = tokio::time::Instant::now();
	let response = handle(&module, Some(&l2_book_body(&["BTC"]))).await;

	assert!(started.elapsed() < StdDuration::from_secs(1));
	assert_body(&response, r#"{"BTC":null}"#);
	assert_eq!(
		ws.sent(),
		vec![
			build_subscribe_frame(HydromancerChannel::L2Book, "BTC", None),
			build_unsubscribe_frame(HydromancerChannel::L2Book, "BTC"),
		]
	);
}

// describe("HydromancerModuleService REST fallback when WS is errored")

#[tokio::test]
async fn falls_through_to_rest_when_the_ws_has_been_marked_errored_even_with_a_fresh_cache_entry() {
	let rest = MockRest::fixed(200, &ctx_batch(&["BTC"])).await;
	let (module, transport) = module(&rest.config(WS_URL));
	module.start().await;

	// Let the WS daemon construct a FakeWebSocket and then bring it up.
	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	flush().await;

	// Request 1: cache miss, REST populates BTC.
	handle(&module, Some(&asset_context_body(&["BTC"]))).await;

	// Drop the socket: the client marks itself unhealthy.
	ws.close();
	flush().await;

	// Request 2: BTC is fresh in cache but unhealthy socket forces another REST.
	handle(&module, Some(&asset_context_body(&["BTC"]))).await;

	assert_eq!(rest.coin_batches(), vec![strings(&["BTC"]), strings(&["BTC"])]);
}

// describe("HydromancerModuleService l2Book flow")

#[tokio::test(start_paused = true)]
async fn subscribes_the_pre_seeded_coin_on_open_and_returns_its_snapshot() {
	let config = HydromancerModuleConfig {
		l2_book_subscription_coins: strings(&["BTC"]),
		..base_config(WS_URL)
	};
	let (module, transport) = module(&config);
	module.start().await;
	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	flush().await;
	let sent_on_open = ws.sent();

	ws.trigger_message(&format!(r#"{{"channel":"l2Book","data":{BTC_SNAPSHOT}}}"#));
	flush().await;

	let response = handle(&module, Some(&l2_book_body(&["BTC"]))).await;

	assert_eq!(sent_on_open, vec![build_subscribe_frame(HydromancerChannel::L2Book, "BTC", None)]);
	assert_eq!(response.status, 200);
	assert_body(&response, &format!(r#"{{"BTC":{BTC_SNAPSHOT}}}"#));
}

#[tokio::test(start_paused = true)]
async fn returns_null_for_an_unseeded_coin_once_l2_book_wait_timeout_elapses() {
	let config = HydromancerModuleConfig {
		l2_book_wait_timeout: Duration::millis(50.0),
		..base_config(WS_URL)
	};
	let (module, transport) = module(&config);
	module.start().await;
	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	flush().await;

	let response = handle(&module, Some(&l2_book_body(&["BTC"]))).await;

	assert_eq!(response.status, 200);
	assert_body(&response, r#"{"BTC":null}"#);
}

#[tokio::test(start_paused = true)]
async fn returns_a_mixed_batch_of_seeded_snapshot_and_null_on_the_same_call() {
	let config = HydromancerModuleConfig {
		l2_book_subscription_coins: strings(&["BTC", "ETH"]),
		l2_book_wait_timeout: Duration::millis(50.0),
		..base_config(WS_URL)
	};
	let (module, transport) = module(&config);
	module.start().await;
	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	flush().await;

	ws.trigger_message(&format!(r#"{{"channel":"l2Book","data":{BTC_SNAPSHOT}}}"#));
	flush().await;

	let response = handle(&module, Some(&l2_book_body(&["BTC", "ETH"]))).await;

	assert_eq!(response.status, 200);
	assert_body(&response, &format!(r#"{{"BTC":{BTC_SNAPSHOT},"ETH":null}}"#));
}

#[tokio::test(start_paused = true)]
async fn rejects_an_l2_book_batch_larger_than_l2_book_max_coins_per_request() {
	let config = HydromancerModuleConfig {
		l2_book_max_coins_per_request: 1.0,
		..base_config(WS_URL)
	};
	let (module, transport) = module(&config);
	module.start().await;
	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	flush().await;

	let response = handle(&module, Some(&l2_book_body(&["BTC", "ETH"]))).await;

	assert_eq!(response.status, 400);
}

// describe("HydromancerModuleService trades flow")

fn trades_frame(trades: &[&Value]) -> String {
	format!(
		r#"{{"channel":"trades","trades":{}}}"#,
		stringify(&Value::array(trades.iter().map(|trade| (*trade).clone()).collect()))
	)
}

fn values(items: &[&Value]) -> String {
	stringify(&Value::array(items.iter().map(|item| (*item).clone()).collect()))
}

#[tokio::test(start_paused = true)]
async fn subscribes_the_pre_seeded_coin_on_open_and_returns_its_trades() {
	let trade = btc_trade("BTC", "B", 1.0, now_millis());
	let config = HydromancerModuleConfig {
		trades_subscription_coins: strings(&["BTC"]),
		..base_config(WS_URL)
	};
	let (module, transport) = module(&config);
	module.start().await;
	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	flush().await;
	let sent_on_open = ws.sent();

	ws.trigger_message(&trades_frame(&[&trade]));
	flush().await;

	let response = handle(&module, Some(&trades_body(&["BTC"]))).await;

	assert_eq!(sent_on_open, vec![build_subscribe_frame(HydromancerChannel::Trades, "BTC", None)]);
	assert_eq!(response.status, 200);
	assert_body(&response, &format!(r#"{{"BTC":{}}}"#, values(&[&trade])));
}

#[tokio::test(start_paused = true)]
async fn returns_null_for_an_unseeded_coin_once_trades_wait_timeout_elapses() {
	let config = HydromancerModuleConfig {
		trades_wait_timeout: Duration::millis(50.0),
		..base_config(WS_URL)
	};
	let (module, transport) = module(&config);
	module.start().await;
	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	flush().await;

	let response = handle(&module, Some(&trades_body(&["BTC"]))).await;

	assert_eq!(response.status, 200);
	assert_body(&response, r#"{"BTC":null}"#);
}

#[tokio::test(start_paused = true)]
async fn splits_a_mixed_trades_frame_into_one_list_per_coin() {
	let now = now_millis();
	let btc = btc_trade("BTC", "B", 1.0, now);
	let eth = btc_trade("ETH", "B", 2.0, now);
	let config = HydromancerModuleConfig {
		trades_subscription_coins: strings(&["BTC", "ETH"]),
		..base_config(WS_URL)
	};
	let (module, transport) = module(&config);
	module.start().await;
	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	flush().await;

	ws.trigger_message(&trades_frame(&[&btc, &eth]));
	flush().await;

	let response = handle(&module, Some(&trades_body(&["BTC", "ETH"]))).await;

	assert_eq!(response.status, 200);
	assert_body(&response, &format!(r#"{{"BTC":{},"ETH":{}}}"#, values(&[&btc]), values(&[&eth])));
}

#[tokio::test(start_paused = true)]
async fn drops_cached_trades_that_fall_outside_trades_keep_seconds_before_the_request() {
	let config = HydromancerModuleConfig {
		// so we can send frames without sending a request first
		trades_subscription_coins: strings(&["BTC", "ETH"]),
		trades_keep_seconds: 60.0,
		..base_config(WS_URL)
	};

	let now = now_millis();
	let eth_early = btc_trade("ETH", "B", 1.0, now - 50_000.0);
	let btc_early = btc_trade("BTC", "B", 2.0, now - 45_000.0);
	let btc_batch = [
		btc_trade("BTC", "A", 3.0, now - 15_000.0),
		btc_trade("BTC", "A", 4.0, now - 15_000.0),
		btc_trade("BTC", "A", 5.0, now - 15_000.0),
	];
	let eth_later = btc_trade("ETH", "B", 6.0, now - 5_000.0);
	let btc_later = btc_trade("BTC", "A", 7.0, now - 1_000.0);

	let (module, transport) = module(&config);
	module.start().await;
	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	flush().await;

	for frame in [
		trades_frame(&[&eth_early]),
		trades_frame(&[&btc_early]),
		r#"{"type":"ping"}"#.to_string(),
		trades_frame(&btc_batch.iter().collect::<Vec<_>>()),
		trades_frame(&[&eth_later]),
		trades_frame(&[&btc_later]),
	] {
		ws.trigger_message(&frame);
	}
	flush().await;

	tokio::time::advance(StdDuration::from_secs(40)).await;
	let within_window = handle(&module, Some(&trades_body(&["BTC", "ETH"]))).await;

	tokio::time::advance(StdDuration::from_secs(30)).await;
	let aged_out = handle(&module, Some(&trades_body(&["BTC", "ETH"]))).await;

	assert_body(
		&within_window,
		&format!(
			r#"{{"BTC":{},"ETH":{}}}"#,
			values(&[&btc_batch[0], &btc_batch[1], &btc_batch[2], &btc_later]),
			values(&[&eth_later])
		),
	);
	assert_body(&aged_out, r#"{"BTC":[],"ETH":[]}"#);
}

#[tokio::test(start_paused = true)]
async fn rejects_a_trades_batch_larger_than_trades_max_coins_per_request() {
	let config = HydromancerModuleConfig {
		trades_max_coins_per_request: 1.0,
		..base_config(WS_URL)
	};
	let (module, transport) = module(&config);
	module.start().await;
	let ws = transport.wait_for_socket(0).await;
	ws.trigger_open();
	flush().await;

	let response = handle(&module, Some(&trades_body(&["BTC", "ETH"]))).await;

	assert_eq!(response.status, 400);
}
