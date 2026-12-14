//! `handleProxyRequest`: verifies the proof, executes the route, applies the
//! requester's JSONPath header and signs the result.

use super::execute_route::{execute_route, RouteRequest};
use super::verify_proof::verify_proof;
use super::{ProxyContext, RouteError};
use crate::config::config_parser::Route;
use crate::constants::JSON_PATH_HEADER_KEY;
use crate::controllers::create_error_response::create_error_response;
use crate::errors::{QueryJsonError, QueryJsonOriginator};
use crate::js::json::{quote, stringify};
use crate::server::{HandlerResult, Headers, RequestContext, Response};
use crate::utils::create_headers::create_signed_response_headers;
use crate::utils::query_json::{query_json, QueryInput};

/// `Buffer.from(undefined)`.
pub const BUFFER_FROM_UNDEFINED: &str = "The first argument must be of type string or an instance of Buffer, ArrayBuffer, or Array or an Array-like Object. Received undefined";

/// `request.url` with the origin swapped for `base_url`:
/// `${base}${url.slice(url.indexOf(path))}`.
pub fn called_endpoint(base_url: Option<&str>, url: &str, path: &str) -> String {
	let Some(base_url) = base_url else {
		return url.to_string();
	};
	let rest = match url.find(path) {
		Some(index) => &url[index..],
		// `slice(-1)`: the last character.
		None => url.char_indices().last().map(|(index, _)| &url[index..]).unwrap_or(""),
	};
	format!("{base_url}{rest}")
}

/// `${error.error} for input ${JSON.stringify(responseData)}` with the
/// requester-facing originator and status.
fn header_query_error(error: QueryJsonError, response_data: Option<&str>) -> RouteError {
	let input = response_data.map(quote).unwrap_or_else(|| "undefined".into());
	RouteError::QueryJson(QueryJsonError {
		error: format!("{} for input {input}", error.error),
		data: error.data,
		type_: Some(QueryJsonOriginator::Header),
		status: Some(400.0),
	})
}

async fn run(ctx: &ProxyContext, route: &Route, request: &RequestContext) -> Result<Response, RouteError> {
	if !ctx.server_options.disable_proof {
		verify_proof(&request.headers, &ctx.config, &ctx.data_proxy).await?;
	} else {
		tracing::debug!("Skipping proof verification.");
	}

	let headers: Vec<(String, String)> = request.headers.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
	let result = execute_route(
		route,
		&request.params,
		&RouteRequest {
			method: &request.method,
			url: &request.url,
			headers: &headers,
			body: request.body.as_deref(),
		},
		&ctx.modules,
		&request.path,
	)
	.await?;
	let mut response_data = result.response_data;

	if let Some(json_path) = request.headers.get(JSON_PATH_HEADER_KEY) {
		tracing::debug!("Applying request JSONpath {json_path}");
		let data = match response_data.as_deref() {
			Some(text) => query_json(QueryInput::Text(text), json_path, route.base.use_legacy_json_path)
				.map_err(|error| header_query_error(error, Some(text)))?,
			// jsonpath-plus returns `undefined` for an `undefined` document.
			None if route.base.use_legacy_json_path => {
				return Err(header_query_error(
					QueryJsonError::new(format!("JSONPath {json_path} did not return an array"), None),
					None,
				));
			}
			None => None,
		};
		response_data = data.as_ref().map(stringify);
		tracing::debug!("Successfully applied request JSONpath");
	}

	let base_url = route.base.base_url.as_deref().or(ctx.config.base_url.as_deref());
	let called_endpoint = called_endpoint(base_url, &request.url, &request.path);

	let Some(response_data) = response_data else {
		return Err(RouteError::Defect(BUFFER_FROM_UNDEFINED.into()));
	};
	tracing::debug!(calledEndpoint = %called_endpoint, method = %request.method, "Signing data");
	let signature = ctx.data_proxy.sign_data(
		&called_endpoint,
		&request.method,
		request.body.as_deref().unwrap_or("").as_bytes(),
		response_data.as_bytes(),
	);

	let mut response_headers = Headers::new();
	for key in &route.base.forward_response_headers {
		if let Some(value) = result.headers.get(key).filter(|value| !value.is_empty()) {
			response_headers.append(key, &value);
		}
	}

	Ok(Response::new(
		Some(response_data),
		200,
		create_signed_response_headers(&signature, response_headers),
	))
}

pub async fn handle_proxy_request(ctx: &ProxyContext, route: &Route, request: &RequestContext) -> HandlerResult {
	let error = match run(ctx, route, request).await {
		Ok(response) => return Ok(response),
		Err(error) => error,
	};

	let is_client_error = matches!(&error, RouteError::NotOkUpstreamResponse(e) if (400.0..500.0).contains(&e.status));
	if !is_client_error {
		tracing::error!(
			path = %request.path,
			method = %request.method,
			requestUrl = %request.url,
			"{}",
			error.message()
		);
	}

	let status = match &error {
		RouteError::VerifyProof(_) => 400.0,
		RouteError::IneligibleProof(_) => 401.0,
		RouteError::NotOkUpstreamResponse(error) => error.status,
		RouteError::QueryJson(error) => error.status.unwrap_or(500.0),
		RouteError::Defect(message) => return Err(message.clone()),
		_ => 500.0,
	};
	let tagged = error.tagged().expect("defects handled above");
	Ok(create_error_response(tagged, status))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn swaps_the_origin_for_the_base_url() {
		assert_eq!(
			called_endpoint(Some("https://p.io"), "http://localhost:1/proxy/a?b=1", "/proxy/a"),
			"https://p.io/proxy/a?b=1"
		);
		assert_eq!(called_endpoint(None, "http://localhost:1/x", "/x"), "http://localhost:1/x");
		assert_eq!(called_endpoint(Some("https://p.io"), "http://h/x", "/nope"), "https://p.iox");
	}
}
