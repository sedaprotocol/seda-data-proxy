//! Port of `pm-insights.test.ts`. A local upstream replaces the `fetch` mock.

use std::sync::Arc;
use std::time::Duration;

use super::pm_insights::{parse_token_from_login_body, pm_insights_module_service, FETCH_TIMEOUT};
use crate::config::config_parser::{Route, RouteKind};
use crate::config::pm_insights_module_config::PmInsightsModuleConfig;
use crate::config::route_config::RouteBase;
use crate::js::json::stringify;
use crate::modules::chainlink_streams::mock_http::{MockRequest, MockResponse, MockServer};
use crate::modules::module::{ModuleHandlers, ModuleRequest, ModuleResponse};
use crate::modules::ticker_module::test_support::{assert_json_eq, j, params};
use crate::utils::match_route_path::Params;

const SAMPLE_ISSUER_RESPONSE: &str = r#"{"updated_at":"2026-07-13 11:18:46","info":{"id":"AVAN08","display_name":"Anthropic"},"price":{"price":721.35,"is_derived":false,"currency":"USD","ytd":454.31,"ytd_roi":170.13},"volume":{"three_months":{"bid":8119675000.0,"ask":20382777500.0}},"valuation":null}"#;

fn base_config(base_url: &str) -> PmInsightsModuleConfig {
	PmInsightsModuleConfig {
		name: "pm-insights".into(),
		base_url: base_url.into(),
		email_env_key: "PM_INSIGHTS_EMAIL".into(),
		password_env_key: "PM_INSIGHTS_PASSWORD".into(),
		token_refresh_interval_minutes: 50.0,
		token_retry_interval_minutes: 5.0,
		email: "user@test.com".into(),
		password: "secret".into(),
	}
}

fn route_for(fetch_from_module: &str) -> Route {
	let value = j(&format!(
		r#"{{"type":"pm-insights","moduleName":"pm-insights","fetchFromModule":{},"path":"/:symbol","method":["GET"]}}"#,
		stringify(&fetch_from_module.into())
	));
	Route {
		base: RouteBase::from_value(&value),
		kind: RouteKind::PmInsights {
			fetch_from_module: fetch_from_module.into(),
		},
	}
}

type Upstream = Arc<dyn Fn(&MockRequest) -> MockResponse + Send + Sync>;

/// `mockPmInsightsFetch(handlers)`: `/login` answers with a token unless
/// `login` is given; other paths go to `upstream` or the issuer sample.
async fn mock_pm_insights(login: Option<Upstream>, upstream: Option<Upstream>) -> MockServer {
	MockServer::start(move |request| {
		if request.target.contains("/login") {
			return match &login {
				Some(login) => login(request),
				None => MockResponse::new(200, r#"{"access_token":"test-token"}"#),
			};
		}
		if let Some(upstream) = &upstream {
			return upstream(request);
		}
		if request.target.contains("/issuer/") {
			return MockResponse::json(SAMPLE_ISSUER_RESPONSE);
		}
		panic!("Unexpected fetch: {}", request.target);
	})
	.await
}

async fn call_handle(
	server: &MockServer,
	params: &Params,
	fetch_from_module: &str,
	request_url: &str,
) -> Result<ModuleResponse, String> {
	let service = pm_insights_module_service(&base_config(&server.url("/")), FETCH_TIMEOUT)
		.await
		.map_err(|error| error.to_string())?;
	let request = ModuleRequest {
		method: "GET".into(),
		url: request_url.into(),
		body: None,
	};
	Ok(service.handle_request(&route_for(fetch_from_module), params, &request).await)
}

#[tokio::test]
async fn logs_in_fetches_upstream_and_proxies_the_response_body() {
	let server = mock_pm_insights(
		Some(Arc::new(|request| {
			assert_eq!(request.method, "POST");
			assert_eq!(request.body, "username=user%40test.com&password=secret");
			assert_eq!(request.header("content-type"), Some("application/x-www-form-urlencoded"));
			MockResponse::new(200, r#"{"access_token":"test-token"}"#)
		})),
		Some(Arc::new(|request| {
			assert_eq!(request.target, "/issuer/AVAN08");
			assert_eq!(request.method, "GET");
			assert_eq!(request.header("authorization"), Some("Bearer test-token"));
			MockResponse::json(SAMPLE_ISSUER_RESPONSE)
		})),
	)
	.await;

	let response = call_handle(&server, &params(&[("symbol", "AVAN08")]), "issuer/{:symbol}", "http://proxy.local/AVAN08")
		.await
		.unwrap();
	assert_eq!(response.status, 200);
	assert_json_eq(&j(&response.body), SAMPLE_ISSUER_RESPONSE);
	assert_eq!(server.requests().len(), 2);
}

#[tokio::test]
async fn forwards_request_query_string_to_upstream() {
	let server = mock_pm_insights(
		None,
		Some(Arc::new(|request| {
			assert_eq!(request.target, "/issuer/AVAN08?verbose=1");
			MockResponse::new(200, SAMPLE_ISSUER_RESPONSE)
		})),
	)
	.await;

	let response = call_handle(
		&server,
		&params(&[("symbol", "AVAN08")]),
		"issuer/{:symbol}",
		"http://proxy.local/AVAN08?verbose=1",
	)
	.await
	.unwrap();
	assert_eq!(response.status, 200);
}

#[tokio::test]
async fn returns_400_when_the_upstream_path_is_missing() {
	let server = mock_pm_insights(None, None).await;

	let response = call_handle(&server, &params(&[]), "   ", "http://proxy.local/AVAN08").await.unwrap();
	assert_eq!(response.status, 400);
	assert_eq!(
		response.body,
		r#"{"data_proxy_error":"PM Insights error: Missing upstream path","status":400,"_tag":"FailedToHandlePmInsightsRequestError"}"#
	);
	// Login still runs during module init; upstream is never fetched.
	let requests = server.requests();
	assert_eq!(requests.len(), 1);
	assert!(requests[0].target.contains("/login"));
}

#[tokio::test]
async fn passes_through_upstream_4xx_status_and_body() {
	let server = mock_pm_insights(
		None,
		Some(Arc::new(|_| MockResponse::new(404, "not found").with_header("content-type", "text/plain"))),
	)
	.await;

	let response = call_handle(&server, &params(&[("symbol", "AVAN08")]), "issuer/{:symbol}", "http://proxy.local/AVAN08")
		.await
		.unwrap();
	assert_eq!(response.status, 404);
	assert_eq!(response.body, "not found");
	assert_eq!(response.header("content-type"), Some("text/plain"));
}

#[tokio::test]
async fn reauthenticates_when_the_upstream_responds_400() {
	let server = mock_pm_insights(None, Some(Arc::new(|_| MockResponse::new(400, "invalid credentials")))).await;

	let response = call_handle(&server, &params(&[("symbol", "AVAN08")]), "issuer/{:symbol}", "http://proxy.local/AVAN08")
		.await
		.unwrap();
	assert_eq!(response.status, 400);
	// init login + upstream + reauth login
	let requests = server.requests();
	assert_eq!(requests.len(), 3);
	assert!(requests[0].target.contains("/login"));
	assert!(requests[1].target.contains("/issuer/"));
	assert!(requests[2].target.contains("/login"));
}

#[tokio::test]
async fn returns_504_when_the_upstream_fetch_times_out() {
	let server = MockServer::start_async(|request| {
		Box::pin(async move {
			if request.target.contains("/login") {
				return MockResponse::new(200, r#"{"access_token":"test-token"}"#);
			}
			tokio::time::sleep(Duration::from_secs(60)).await;
			MockResponse::new(200, "late")
		})
	})
	.await;
	let service = pm_insights_module_service(&base_config(&server.url("/")), Duration::from_millis(200)).await.unwrap();
	let request = ModuleRequest {
		method: "GET".into(),
		url: "http://proxy.local/AVAN08".into(),
		body: None,
	};

	let response = service
		.handle_request(&route_for("issuer/{:symbol}"), &params(&[("symbol", "AVAN08")]), &request)
		.await;
	assert_eq!(response.status, 504);
	assert_eq!(
		response.body,
		r#"{"data_proxy_error":"PM Insights error: Failed to fetch from PM Insights timed out after 200ms","status":504,"_tag":"FailedToHandlePmInsightsRequestError"}"#
	);
}

#[tokio::test]
async fn dies_during_module_init_when_login_fails() {
	let server = mock_pm_insights(Some(Arc::new(|_| MockResponse::new(400, r#"{"detail":"Bad Request"}"#))), None).await;

	let error = call_handle(&server, &params(&[("symbol", "AVAN08")]), "issuer/{:symbol}", "http://proxy.local/AVAN08")
		.await
		.unwrap_err();
	assert_eq!(error, r#"PM Insights error: Login failed with status 400: {"detail":"Bad Request"}"#);
}

#[tokio::test]
async fn create_fails_when_login_fails() {
	let server = mock_pm_insights(Some(Arc::new(|_| MockResponse::new(200, "no token here"))), None).await;
	let error = super::pm_insights::create(&base_config(&server.url("/"))).await.err().unwrap();
	assert_eq!(error, "PM Insights error: Login response did not contain a recognizable token");
}

#[test]
fn parses_tokens_from_login_bodies() {
	assert_eq!(parse_token_from_login_body(r#" {"access_token":"a"} "#).as_deref(), Some("a"));
	assert_eq!(parse_token_from_login_body(r#"{"access_token":null,"token":"b"}"#).as_deref(), Some("b"));
	assert_eq!(parse_token_from_login_body(r#"{"accessToken":"c"}"#).as_deref(), Some("c"));
	// `??` stops at the first non-nullish value, even when it is not a string.
	assert_eq!(parse_token_from_login_body(r#"{"access_token":5,"token":"b"}"#), None);
	assert_eq!(parse_token_from_login_body(r#"{"access_token":""}"#), None);
	assert_eq!(parse_token_from_login_body("\n aaa.bbb-1.c_c \n").as_deref(), Some("aaa.bbb-1.c_c"));
	assert_eq!(parse_token_from_login_body("aaa.bbb"), None);
	assert_eq!(parse_token_from_login_body("aaa.bbb.ccc\nx"), None);
	assert_eq!(parse_token_from_login_body("äaa.bbb.ccc"), None);
}
