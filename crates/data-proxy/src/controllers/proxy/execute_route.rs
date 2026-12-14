//! `executeRoute`: runs a configured route (module or upstream) through to a
//! filtered response body, without proof verification or signing.

use super::handle_upstream_request::{handle_upstream_request, UpstreamRequest};
use super::RouteError;
use crate::config::config_parser::{Route, RouteKind};
use crate::constants::HAS_PRICE_KEY;
use crate::errors::{FailedToParseResponseBodyError, NotOkUpstreamResponseError, QueryJsonError, QueryJsonOriginator};
use crate::js::json::stringify;
use crate::modules::module::ModuleRequest;
use crate::modules::ModuleRegistry;
use crate::server::Headers;
use crate::services::http_client::{self, FetchResponse};
use crate::utils::match_route_path::Params;
use crate::utils::query_json::{query_json, QueryInput};
use crate::utils::replace_params::replace_params;
use crate::utils::search_params::{create_url_search_params, UrlSearchParams};

/// The parts of the inbound `Request` a route execution reads.
pub struct RouteRequest<'a> {
	pub method: &'a str,
	pub url: &'a str,
	/// Requester headers as `[key, value]` entries.
	pub headers: &'a [(String, String)],
	pub body: Option<&'a str>,
}

pub struct ExecuteRouteResult {
	/// `None` is `undefined` (a non-legacy JSONPath on a falsy JSON root).
	pub response_data: Option<String>,
	pub status: u16,
	/// The upstream (or module) response headers.
	pub headers: Headers,
}

enum UpstreamResponse {
	Fetch(FetchResponse),
	Module { status: u16, headers: Headers, body: String },
}

impl UpstreamResponse {
	fn status(&self) -> u16 {
		match self {
			UpstreamResponse::Fetch(response) => response.status,
			UpstreamResponse::Module { status, .. } => *status,
		}
	}

	fn headers(&self) -> Headers {
		match self {
			UpstreamResponse::Fetch(response) => response.headers.clone(),
			UpstreamResponse::Module { headers, .. } => headers.clone(),
		}
	}

	/// `HttpClientService.parseBodyAsText`.
	async fn text(self) -> Result<String, FailedToParseResponseBodyError> {
		match self {
			UpstreamResponse::Fetch(response) => http_client::parse_body_as_text(response).await,
			UpstreamResponse::Module { body, .. } => Ok(body.strip_prefix('\u{FEFF}').map(str::to_string).unwrap_or(body)),
		}
	}
}

pub async fn execute_route(
	route: &Route,
	params: &Params,
	request: &RouteRequest<'_>,
	modules: &ModuleRegistry,
	route_path: &str,
) -> Result<ExecuteRouteResult, RouteError> {
	let request_url = url::Url::parse(request.url).map_err(|_| RouteError::Defect("Invalid URL".into()))?;
	let query = UrlSearchParams::parse(request_url.query().unwrap_or(""));
	let request_search_params = create_url_search_params(&query, route.base.allowed_query_params.as_deref());

	let upstream_response = match &route.kind {
		RouteKind::Upstream { upstream_url } => UpstreamResponse::Fetch(
			handle_upstream_request(UpstreamRequest {
				route: &route.base,
				upstream_url,
				params,
				headers: request.headers,
				body: request.body,
				method: request.method,
				request_url: request.url,
				route_path,
				request_search_params: &request_search_params,
			})
			.await?,
		),
		_ => {
			let module_name = &route.base.module_name;
			let Some(handlers) = modules.get(module_name) else {
				return Err(RouteError::NotOkUpstreamResponse(NotOkUpstreamResponseError {
					status: 500.0,
					body: format!("Module {module_name} not found"),
					route_path: route_path.to_string(),
				}));
			};
			tracing::debug!("Handling {} request", route.type_name());
			let module_request = ModuleRequest {
				method: request.method.to_string(),
				url: request.url.to_string(),
				body: request.body.map(str::to_string),
			};
			let response = handlers.handle_request(route, params, &module_request).await;
			UpstreamResponse::Module {
				status: response.status,
				headers: response.headers.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect(),
				body: response.body,
			}
		}
	};

	let status = upstream_response.status();
	let headers = upstream_response.headers();
	let parse_error = |error: FailedToParseResponseBodyError| {
		RouteError::FailedToParseResponseBody(FailedToParseResponseBodyError {
			error: error.to_string(),
			status: Some(f64::from(status)),
		})
	};

	if !(200..300).contains(&status) {
		let body = upstream_response.text().await.map_err(|error| {
			let error = parse_error(error);
			tracing::error!(
				routePath = route_path,
				method = request.method,
				clientRequestUrl = request.url,
				"Upstream response body parsing failed with status: {status} err: {}",
				error.message()
			);
			error
		})?;
		tracing::error!(
			method = request.method,
			"Upstream response for route {route_path} is not ok: {status} body: {body}"
		);
		return Err(RouteError::NotOkUpstreamResponse(NotOkUpstreamResponseError {
			status: f64::from(status),
			body,
			route_path: route_path.to_string(),
		}));
	}

	tracing::debug!("Received upstream response");
	let text = upstream_response.text().await.map_err(parse_error)?;

	if request_search_params.get("skipPriceErrors").is_none() && text.contains(&format!("\"{HAS_PRICE_KEY}\":false")) {
		return Err(RouteError::NotOkUpstreamResponse(NotOkUpstreamResponseError {
			status: 500.0,
			body: format!("Not all symbols have a price: {text}"),
			route_path: route_path.to_string(),
		}));
	}

	let mut response_data = Some(text);
	if let Some(json_path) = route.base.json_path.as_deref().filter(|path| !path.is_empty()) {
		let json_path = replace_params(json_path, Some(params));
		tracing::debug!("Applying route JSONpath {json_path}");
		let text = response_data.as_deref().unwrap_or_default();
		let data = query_json(QueryInput::Text(text), &json_path, route.base.use_legacy_json_path).map_err(|error| {
			RouteError::QueryJson(QueryJsonError {
				error: error.error,
				data: error.data,
				type_: Some(QueryJsonOriginator::Config),
				status: Some(500.0),
			})
		})?;
		response_data = data.as_ref().map(stringify);
		tracing::debug!("Successfully applied route JSONpath");
	}

	Ok(ExecuteRouteResult {
		response_data,
		status,
		headers,
	})
}
