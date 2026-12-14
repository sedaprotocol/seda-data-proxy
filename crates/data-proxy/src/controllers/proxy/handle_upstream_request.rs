//! `handleUpstreamRequest`: builds the upstream URL and headers and fetches.
//! Configured route headers win over forwarded request headers; `host` is
//! dropped so the upstream accepts the request.

use data_proxy_sdk::constants::PROOF_HEADER_KEY;

use super::{normalize_header_value, validate_header, RouteError};
use crate::config::route_config::RouteBase;
use crate::errors::{TaggedError, UpstreamRequestFailedError};
use crate::server::Headers;
use crate::services::http_client::{self, FetchResponse, RequestInit};
use crate::utils::match_route_path::Params;
use crate::utils::replace_params::replace_params;
use crate::utils::search_params::UrlSearchParams;
use crate::utils::url::inject_search_params_in_url;

pub struct UpstreamRequest<'a> {
	pub route: &'a RouteBase,
	pub upstream_url: &'a str,
	pub params: &'a Params,
	/// The requester's headers as `[key, value]` entries.
	pub headers: &'a [(String, String)],
	pub body: Option<&'a str>,
	pub method: &'a str,
	pub request_url: &'a str,
	pub route_path: &'a str,
	pub request_search_params: &'a UrlSearchParams,
}

pub async fn handle_upstream_request(request: UpstreamRequest<'_>) -> Result<FetchResponse, RouteError> {
	tracing::debug!("Handling upstream request");
	let url = replace_params(request.upstream_url, Some(request.params));
	let upstream_url = inject_search_params_in_url(&url, request.request_search_params)
		.map_err(RouteError::FailedToParseTargetUrl)?
		.to_string();

	let mut upstream_headers = Headers::new();
	for (key, value) in request.headers {
		if value.is_empty() || key == PROOF_HEADER_KEY {
			continue;
		}
		validate_header("append", key, value).map_err(RouteError::Defect)?;
		upstream_headers.append(key, normalize_header_value(value));
	}
	for (key, value) in &request.route.headers {
		let value = replace_params(value, Some(request.params));
		validate_header("set", key, &value).map_err(RouteError::Defect)?;
		upstream_headers.set(key, normalize_header_value(&value));
	}
	upstream_headers.delete("host");

	tracing::debug!(upstreamUrl = %upstream_url, "Fetching {upstream_url}..");

	http_client::request(
		&upstream_url,
		RequestInit {
			method: request.method.to_string(),
			headers: upstream_headers,
			body: request.body.map(str::to_string),
		},
	)
	.await
	.map_err(|error| {
		tracing::error!(
			routePath = request.route_path,
			method = request.method,
			clientRequestUrl = request.request_url,
			upstreamRequestUrl = %upstream_url,
			"Upstream HTTP request failed"
		);
		RouteError::UpstreamRequestFailed(UpstreamRequestFailedError {
			error: format!("{}: {error}", error.tag()),
			route_path: request.route_path.to_string(),
		})
	})
}
