//! `handleMultiEndpointRequest`: fans a JSON body of sub-requests out to the
//! configured routes and returns one signed, combined response.

use futures_util::stream::{self, StreamExt};

use super::execute_route::{execute_route, RouteRequest};
use super::verify_proof::verify_proof;
use super::{validate_header, ProxyContext, RouteError};
use crate::config::config_parser::Route;
use crate::config::multi_endpoint_config::{multi_endpoint_request_body_schema, MultiEndpoint};
use crate::controllers::create_error_response::create_error_response;
use crate::js::json::{self, Object, Value};
use crate::js::number::number_to_string;
use crate::js::schema::safe_parse;
use crate::server::{HandlerResult, Headers, RequestContext, Response};
use crate::utils::create_headers::create_signed_response_headers;
use crate::utils::match_route_path::{match_route_path, Params};
use crate::utils::search_params::UrlSearchParams;

fn bad_request(error: &str) -> Response {
	let mut body = Object::new();
	body.insert("error", Value::from(error));
	let mut headers = Headers::new();
	headers.append("Content-Type", "application/json");
	Response::new(Some(json::stringify(&Value::object(body))), 400, headers)
}

/// A validated sub-request.
struct SubRequest {
	path: String,
	method: String,
	query: Option<Object>,
	headers: Vec<(String, String)>,
	body: Option<Value>,
}

impl SubRequest {
	fn from_value(value: &Value) -> SubRequest {
		let headers = value
			.get("headers")
			.and_then(Value::as_object)
			.map(|headers| {
				headers
					.iter()
					.map(|(k, v)| (k.to_lossy().into_owned(), v.as_str().unwrap_or_default().to_string()))
					.collect()
			})
			.unwrap_or_default();
		SubRequest {
			path: value.get("path").and_then(Value::as_str).unwrap_or_default().to_string(),
			method: value.get("method").and_then(Value::as_str).unwrap_or("GET").to_string(),
			query: value.get("query").and_then(Value::as_object).cloned(),
			headers,
			body: value.get("body").cloned(),
		}
	}
}

fn find_matching_route<'a>(routes: &'a [Route], path: &str, method: &str) -> Option<(&'a Route, Params)> {
	let method = method.to_uppercase();
	routes.iter().find_map(|route| {
		if !route.base.http_methods().iter().any(|m| m.to_uppercase() == method) {
			return None;
		}
		match_route_path(&route.base.path, path).map(|params| (route, params))
	})
}

/// `buildSubRequest`'s URL: the parent URL with the path replaced and the
/// sub-request's query overrides applied.
fn sub_request_url(parent_url: &str, sub: &SubRequest) -> Result<String, RouteError> {
	let mut url = url::Url::parse(parent_url).map_err(|_| RouteError::Defect("Invalid URL".into()))?;
	let pathname = if sub.path.starts_with('/') {
		sub.path.clone()
	} else {
		format!("/{}", sub.path)
	};
	url.set_path(&pathname);

	if let Some(query) = sub.query.as_ref().filter(|query| !query.is_empty()) {
		let mut pairs: Vec<(String, String)> = UrlSearchParams::parse(url.query().unwrap_or(""))
			.iter()
			.map(|(k, v)| (k.to_string(), v.to_string()))
			.collect();
		for (key, value) in query.iter() {
			let key = key.to_lossy().into_owned();
			pairs.retain(|(k, _)| *k != key);
			match value {
				Value::Null => {}
				Value::Array(values) => {
					for entry in values.iter() {
						pairs.push((key.clone(), entry.as_str().unwrap_or_default().to_string()));
					}
				}
				value => pairs.push((key, value.as_str().unwrap_or_default().to_string())),
			}
		}
		let serialized = UrlSearchParams::from_pairs(pairs).to_string();
		url.set_query(if serialized.is_empty() { None } else { Some(&serialized) });
	}
	Ok(url.to_string())
}

/// One entry of the combined response; `None` is `undefined` (omitted).
async fn run_sub_request(ctx: &ProxyContext, parent: &RequestContext, sub: SubRequest) -> Result<Option<Value>, RouteError> {
	let method = sub.method.to_uppercase();
	let Some((route, params)) = find_matching_route(&ctx.config.routes, &sub.path, &method) else {
		let mut result = Object::new();
		result.insert("error", Value::from(format!("No configured route matches {method} {}", sub.path)));
		result.insert("status", Value::Number(404.0));
		return Ok(Some(Value::object(result)));
	};

	let body_text = sub.body.as_ref().map(|body| match body {
		Value::String(text) => text.to_lossy().into_owned(),
		other => json::stringify(other),
	});
	for (name, value) in &sub.headers {
		validate_header("append", name, value).map_err(RouteError::Defect)?;
	}
	let url = sub_request_url(&parent.url, &sub)?;
	let body = body_text.as_deref().filter(|_| method != "GET" && method != "HEAD");

	let result = execute_route(
		route,
		&params,
		&RouteRequest {
			method: &method,
			url: &url,
			headers: &sub.headers,
			body,
		},
		&ctx.modules,
		&route.base.path,
	)
	.await;

	match result {
		Err(RouteError::Defect(message)) => Err(RouteError::Defect(message)),
		Err(error) => {
			let mut result = Object::new();
			result.insert("error", Value::from(error.message()));
			result.insert("status", Value::Number(error.status_field().unwrap_or(500.0)));
			if let Some(body) = error.body_field() {
				result.insert("body", Value::from(body));
			}
			Ok(Some(Value::object(result)))
		}
		Ok(result) => Ok(result.response_data.map(|data| {
			if data.is_empty() {
				Value::Null
			} else {
				json::parse(&data).unwrap_or_else(|_| Value::from(data))
			}
		})),
	}
}

async fn run(ctx: &ProxyContext, multi: &MultiEndpoint, request: &RequestContext) -> Result<Response, RouteError> {
	if !ctx.server_options.disable_proof {
		verify_proof(&request.headers, &ctx.config, &ctx.data_proxy).await?;
	} else {
		tracing::debug!("Skipping proof verification.");
	}

	let raw_body = request.body.as_deref().unwrap_or("");
	let parsed_json = if raw_body.is_empty() {
		Value::Null
	} else {
		match json::parse(raw_body) {
			Ok(value) => value,
			Err(_) => return Ok(bad_request("Multi endpoint request body must be valid JSON")),
		}
	};

	let parsed = safe_parse(&multi_endpoint_request_body_schema(), Some(&parsed_json))
		.map_err(|thrown| RouteError::Defect(thrown.0))?;
	if !parsed.success() {
		let message = parsed
			.issues
			.iter()
			.map(|issue| format!("{}: {}", issue.dotted_path(), issue.message))
			.collect::<Vec<_>>()
			.join("; ");
		return Ok(bad_request(&message));
	}
	let body = parsed.output.unwrap_or(Value::Null);
	let entries: Vec<(String, SubRequest)> = body
		.as_object()
		.map(|object| {
			object
				.iter()
				.map(|(id, value)| (id.to_lossy().into_owned(), SubRequest::from_value(value)))
				.collect()
		})
		.unwrap_or_default();

	if entries.len() as f64 > multi.max_sub_requests {
		return Ok(bad_request(&format!(
			"Request exceeds maxSubRequests ({}): got {}",
			number_to_string(multi.max_sub_requests),
			entries.len()
		)));
	}

	let concurrency = if multi.concurrency.is_finite() && multi.concurrency >= 1.0 {
		multi.concurrency as usize
	} else {
		1
	};
	let ids: Vec<String> = entries.iter().map(|(id, _)| id.clone()).collect();
	let results: Vec<Result<Option<Value>, RouteError>> = stream::iter(entries)
		.map(|(_, sub)| run_sub_request(ctx, request, sub))
		.buffered(concurrency)
		.collect()
		.await;

	let mut combined = Object::new();
	for (id, result) in ids.into_iter().zip(results) {
		if let Some(value) = result? {
			combined.insert(id, value);
		}
	}
	let response_data = json::stringify(&Value::object(combined));

	let called_endpoint = match ctx.config.base_url.as_deref() {
		Some(base) => match request.url.find(&request.path) {
			Some(index) => format!("{base}{}", &request.url[index..]),
			None => format!("{base}{}", request.path),
		},
		None => request.url.clone(),
	};
	tracing::debug!(calledEndpoint = %called_endpoint, method = %request.method, "Signing multi endpoint data");
	let signature = ctx
		.data_proxy
		.sign_data(&called_endpoint, &request.method, raw_body.as_bytes(), response_data.as_bytes());

	Ok(Response::new(
		Some(response_data),
		200,
		create_signed_response_headers(&signature, Headers::new()),
	))
}

pub async fn handle_multi_endpoint_request(ctx: &ProxyContext, multi: &MultiEndpoint, request: &RequestContext) -> HandlerResult {
	match run(ctx, multi, request).await {
		Ok(response) => Ok(response),
		Err(error) => {
			tracing::error!(path = %request.path, method = %request.method, requestUrl = %request.url, "{}", error.message());
			match &error {
				RouteError::VerifyProof(e) => Ok(create_error_response(e, 400.0)),
				RouteError::IneligibleProof(e) => Ok(create_error_response(e, 401.0)),
				RouteError::Unknown(e) => Ok(create_error_response(e, 500.0)),
				other => Err(other.message()),
			}
		}
	}
}
