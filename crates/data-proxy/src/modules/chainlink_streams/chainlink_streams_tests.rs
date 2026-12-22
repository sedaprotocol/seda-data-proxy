//! Port of `chainlink-streams.test.ts`, plus handler tests against a local upstream.

use std::time::Duration;

use super::chainlink_streams::chainlink_streams_module_service;
use super::errors::FailedToHandleChainlinkStreamsRequestError;
use super::hmac_auth::generate_hmac_auth;
use super::mock_http::{MockResponse, MockServer};
use crate::config::chainlink_streams_module_config::{chainlink_streams_module_config_schema, ChainlinkStreamsModuleConfig};
use crate::config::config_parser::{Route, RouteKind};
use crate::config::route_config::RouteBase;
use crate::errors::TaggedError;
use crate::js::json::stringify;
use crate::js::schema::safe_parse;
use crate::modules::module::{ModuleHandlers, ModuleRequest};
use crate::modules::ticker_module::test_support::{j, params};

fn is_hex_64(signature: &str) -> bool {
	signature.len() == 64 && signature.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

// describe("generateHmacAuth")

#[test]
fn produces_a_deterministic_sha256_hmac_for_a_known_get_request() {
	let api_key = "test-api-key-uuid";
	let api_secret = "test-api-secret";
	let method = "GET";
	let path = "/api/v1/reports/latest?feedID=0xabc";
	let body = "";
	let timestamp = "1700000000000";

	let result = generate_hmac_auth(api_key, api_secret, method, path, body, timestamp);

	assert!(is_hex_64(&result.signature));
	assert_eq!(result.authorization, api_key);
	assert_eq!(result.timestamp, timestamp);

	let second = generate_hmac_auth(api_key, api_secret, method, path, body, timestamp);
	assert_eq!(second.signature, result.signature);
	// node:crypto reference value.
	assert_eq!(result.signature, "64026d23894e76bbdca816ec47986626996cefa2d433defc1eb99fa89368e6a5");
}

#[test]
fn produces_different_signatures_when_the_timestamp_changes() {
	let base = generate_hmac_auth("k", "s", "GET", "/x", "", "1700000000000");
	let shifted = generate_hmac_auth("k", "s", "GET", "/x", "", "1700000000001");
	assert_ne!(base.signature, shifted.signature);
}

#[test]
fn produces_different_signatures_when_the_path_changes() {
	let base = generate_hmac_auth("k", "s", "GET", "/x", "", "1700000000000");
	let shifted = generate_hmac_auth("k", "s", "GET", "/y", "", "1700000000000");
	assert_ne!(base.signature, shifted.signature);
}

#[test]
fn hashes_the_body_for_post_requests() {
	let empty = generate_hmac_auth("k", "s", "POST", "/x", "", "1700000000000");
	let with_body = generate_hmac_auth("k", "s", "POST", "/x", r#"{"a":1}"#, "1700000000000");
	assert_ne!(empty.signature, with_body.signature);
	assert_eq!(with_body.signature, "60dcf657201b210c4099e0c7fd983f1dd0192962b22c0d69db36103406823bfe");
}

// describe("chainlink-streams module config schema")

fn parse_config(raw: &str) -> crate::js::schema::ParseResult {
	safe_parse(&chainlink_streams_module_config_schema(), Some(&j(raw))).unwrap()
}

#[test]
fn accepts_a_valid_config() {
	let parsed = parse_config(
		r#"{"name":"chainlinkStreams","type":"chainlink-streams","chainlinkKeyEnvKey":"CHAINLINK_KEY","chainlinkApiSecretEnvKey":"CHAINLINK_API_SECRET","baseUrl":"https://api.dataengine.chain.link"}"#,
	);
	assert!(parsed.success());
	let output = parsed.output.unwrap();
	assert_eq!(output.get("name").and_then(|v| v.as_str()), Some("chainlinkStreams"));
	assert_eq!(output.get("chainlinkKeyEnvKey").and_then(|v| v.as_str()), Some("CHAINLINK_KEY"));
	assert_eq!(output.get("chainlinkApiSecretEnvKey").and_then(|v| v.as_str()), Some("CHAINLINK_API_SECRET"));
	assert_eq!(output.get("baseUrl").and_then(|v| v.as_str()), Some("https://api.dataengine.chain.link"));
}

#[test]
fn rejects_a_config_missing_chainlink_key_env_key() {
	let parsed = parse_config(
		r#"{"name":"chainlinkStreams","type":"chainlink-streams","chainlinkApiSecretEnvKey":"CHAINLINK_API_SECRET","baseUrl":"https://api.dataengine.chain.link"}"#,
	);
	assert!(!parsed.success());
}

#[test]
fn rejects_a_config_missing_chainlink_api_secret_env_key() {
	let parsed = parse_config(
		r#"{"name":"chainlinkStreams","type":"chainlink-streams","chainlinkKeyEnvKey":"CHAINLINK_KEY","baseUrl":"https://api.dataengine.chain.link"}"#,
	);
	assert!(!parsed.success());
}

#[test]
fn rejects_a_config_missing_base_url() {
	let parsed = parse_config(
		r#"{"name":"chainlinkStreams","type":"chainlink-streams","chainlinkKeyEnvKey":"CHAINLINK_KEY","chainlinkApiSecretEnvKey":"CHAINLINK_API_SECRET"}"#,
	);
	assert!(!parsed.success());
}

// describe("FailedToHandleChainlinkStreamsRequestError")

#[test]
fn carries_status_and_error_and_stringifies_with_a_prefix() {
	let err = FailedToHandleChainlinkStreamsRequestError {
		error: "upstream 502".into(),
		status: 502,
	};
	assert_eq!(err.tag(), "FailedToHandleChainlinkStreamsRequestError");
	assert_eq!(err.error, "upstream 502");
	assert_eq!(err.status, 502);
	assert!(err.to_string().contains("Chainlink Streams error"));
	assert_eq!(
		stringify(&err.error_response_body()),
		r#"{"data_proxy_error":"Chainlink Streams error: upstream 502","status":502,"_tag":"FailedToHandleChainlinkStreamsRequestError"}"#
	);
}

// Handler

fn config(base_url: &str) -> ChainlinkStreamsModuleConfig {
	ChainlinkStreamsModuleConfig {
		name: "chainlinkStreams".into(),
		chainlink_key_env_key: "CHAINLINK_KEY".into(),
		chainlink_api_secret_env_key: "CHAINLINK_API_SECRET".into(),
		base_url: base_url.into(),
		chainlink_key: "key-id".into(),
		chainlink_api_secret: "secret".into(),
	}
}

fn route(upstream_path: &str) -> Route {
	let value = j(&format!(
		r#"{{"type":"chainlink-streams","moduleName":"chainlinkStreams","path":"/report/:feedId","upstreamPath":{},"method":["GET","POST"]}}"#,
		stringify(&upstream_path.into())
	));
	Route {
		base: RouteBase::from_value(&value),
		kind: RouteKind::ChainlinkStreams {
			upstream_path: upstream_path.into(),
		},
	}
}

fn request(method: &str, url: &str, body: Option<&str>) -> ModuleRequest {
	ModuleRequest {
		method: method.into(),
		url: url.into(),
		body: body.map(Into::into),
	}
}

#[tokio::test]
async fn signs_the_replaced_path_with_query_and_passes_the_response_through() {
	let server = MockServer::start(|_| MockResponse::new(200, r#"{"report":{}}"#).with_header("content-type", "application/json")).await;
	let service = chainlink_streams_module_service(&config(&server.url("/")), Duration::from_secs(15));

	let response = service
		.handle_request(
			&route("/api/v1/reports/latest?feedID={:feedId}"),
			&params(&[("feedId", "0xabc")]),
			&request("GET", "http://proxy.local/report/0xabc?extra=1", None),
		)
		.await;
	assert_eq!(response.status, 200);
	assert_eq!(response.body, r#"{"report":{}}"#);
	assert_eq!(response.header("content-type"), Some("application/json"));

	let requests = server.requests();
	assert_eq!(requests.len(), 1);
	let sent = &requests[0];
	let signed_path = "/api/v1/reports/latest?feedID=0xabc?extra=1";
	assert_eq!(sent.method, "GET");
	assert_eq!(sent.target, signed_path);
	assert_eq!(sent.header("authorization"), Some("key-id"));
	assert_eq!(sent.header("content-type"), Some("application/json"));
	assert_eq!(sent.header("accept"), Some("application/json"));
	let timestamp = sent.header("x-authorization-timestamp").unwrap();
	let expected = generate_hmac_auth("key-id", "secret", "GET", signed_path, "", timestamp);
	assert_eq!(sent.header("x-authorization-signature-sha256"), Some(expected.signature.as_str()));
}

#[tokio::test]
async fn signs_and_forwards_the_body_of_non_get_requests() {
	let server = MockServer::start(|_| MockResponse::new(201, "created")).await;
	let service = chainlink_streams_module_service(&config(&server.url("/")), Duration::from_secs(15));

	let response = service
		.handle_request(
			&route("/api/v1/reports/bulk"),
			&params(&[]),
			&request("POST", "http://proxy.local/report/x", Some(r#"{"a":1}"#)),
		)
		.await;
	assert_eq!(response.status, 201);
	assert_eq!(response.body, "created");
	// No upstream content type: the TS default.
	assert_eq!(response.header("content-type"), Some("application/json"));

	let sent = &server.requests()[0];
	assert_eq!(sent.method, "POST");
	assert_eq!(sent.body, r#"{"a":1}"#);
	let timestamp = sent.header("x-authorization-timestamp").unwrap();
	let expected = generate_hmac_auth("key-id", "secret", "POST", "/api/v1/reports/bulk", r#"{"a":1}"#, timestamp);
	assert_eq!(sent.header("x-authorization-signature-sha256"), Some(expected.signature.as_str()));
}

#[tokio::test]
async fn passes_through_upstream_error_status_body_and_content_type() {
	let server = MockServer::start(|_| MockResponse::new(401, "unauthorized").with_header("content-type", "text/plain")).await;
	let service = chainlink_streams_module_service(&config(&server.url("/")), Duration::from_secs(15));

	let response = service
		.handle_request(&route("/api/v1/feeds"), &params(&[]), &request("GET", "http://proxy.local/x", None))
		.await;
	assert_eq!(response.status, 401);
	assert_eq!(response.body, "unauthorized");
	assert_eq!(response.header("content-type"), Some("text/plain"));
}

#[tokio::test]
async fn returns_504_when_the_upstream_times_out() {
	let server = MockServer::start_async(|_| {
		Box::pin(async {
			tokio::time::sleep(Duration::from_secs(60)).await;
			MockResponse::new(200, "late")
		})
	})
	.await;
	let service = chainlink_streams_module_service(&config(&server.url("/")), Duration::from_millis(50));

	let response = service
		.handle_request(&route("/api/v1/feeds"), &params(&[]), &request("GET", "http://proxy.local/x", None))
		.await;
	assert_eq!(response.status, 504);
	assert_eq!(
		response.body,
		r#"{"data_proxy_error":"Chainlink Streams error: Chainlink Streams request timed out after 50ms","status":504,"_tag":"FailedToHandleChainlinkStreamsRequestError"}"#
	);
}

#[tokio::test]
async fn returns_502_when_the_fetch_fails() {
	let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
	let port = listener.local_addr().unwrap().port();
	drop(listener);
	let service = chainlink_streams_module_service(&config(&format!("http://127.0.0.1:{port}/")), Duration::from_secs(15));

	let response = service
		.handle_request(&route("/api/v1/feeds"), &params(&[]), &request("GET", "http://proxy.local/x", None))
		.await;
	assert_eq!(response.status, 502);
	assert_eq!(
		response.body,
		r#"{"data_proxy_error":"Chainlink Streams error: Failed to fetch from Chainlink: TypeError: fetch failed","status":502,"_tag":"FailedToHandleChainlinkStreamsRequestError"}"#
	);
}

#[tokio::test]
async fn rejects_routes_of_another_type() {
	let service = chainlink_streams_module_service(&config("http://127.0.0.1:1/"), Duration::from_secs(15));
	let mut other = route("/x");
	other.kind = RouteKind::PmInsights {
		fetch_from_module: "x".into(),
	};
	let response = service.handle_request(&other, &params(&[]), &request("GET", "http://proxy.local/x", None)).await;
	assert_eq!(response.status, 500);
	assert_eq!(
		response.body,
		r#"{"data_proxy_error":"Failed to handle request: Route is not a Chainlink Streams module","msg":"Route is not a Chainlink Streams module","_tag":"FailedToHandleRequest","status":500}"#
	);
}
