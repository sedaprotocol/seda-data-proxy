use super::errors::FailedToHandleVolmexRequestError;
use crate::config::volmex_module_config::VolmexModuleConfig;
use crate::js::number::number_to_string;
use crate::modules::chainlink_streams::timed_fetch::{fetch_text, TimedFetchError};
use crate::modules::module::{ModuleRequest, ModuleResponse};
use crate::server::Headers;
use crate::services::http_client::RequestInit;
use crate::utils::match_route_path::Params;
use crate::utils::replace_params::replace_params;
use crate::utils::search_params::{create_url_search_params, UrlSearchParams};
use crate::utils::url::inject_search_params_in_url;

pub struct VolmexRestProxyDeps<'a> {
	pub config: &'a VolmexModuleConfig,
	/// Upstream path relative to `config.rest_base_url`. Supports `{:param}` templates.
	pub upstream_path_template: &'a str,
	pub params: &'a Params,
	pub request: &'a ModuleRequest,
	pub allowed_query_params: Option<&'a [String]>,
}

fn join_rest_base_url(base_url: &str, path: &str) -> String {
	let base = base_url.strip_suffix('/').unwrap_or(base_url);
	let normalized_path = path.strip_prefix('/').unwrap_or(path);
	format!("{base}/{normalized_path}")
}

/// `proxyVolmexRestRequest`: forwards the inbound method to the Volmex REST
/// API with the module JWT and the allowed query params of the inbound request.
pub async fn proxy_volmex_rest_request(
	deps: VolmexRestProxyDeps<'_>,
) -> Result<ModuleResponse, FailedToHandleVolmexRequestError> {
	let VolmexRestProxyDeps {
		config,
		upstream_path_template,
		params,
		request,
		allowed_query_params,
	} = deps;
	let timeout_ms = config.rest_fetch_timeout.to_millis();

	let path_with_params = replace_params(upstream_path_template, Some(params));
	let url_with_params = join_rest_base_url(&config.rest_base_url, &path_with_params);
	let request_search_params = create_url_search_params(&UrlSearchParams::parse(&request.search()), allowed_query_params);

	let upstream_url = inject_search_params_in_url(&url_with_params, &request_search_params).map_err(|error| {
		FailedToHandleVolmexRequestError {
			error: format!("Invalid Volmex upstream URL: {error}"),
			status: 400,
		}
	})?;

	tracing::debug!(_name = "volmex", url = %upstream_url, method = %request.method, "Making Volmex REST request");

	let mut headers = Headers::new();
	headers.append("Authorization", &format!("Bearer {}", config.volmex_api_key));
	headers.append("Accept", "application/json");
	let init = RequestInit {
		method: request.method.clone(),
		headers,
		body: None,
	};
	let response = fetch_text(upstream_url.as_str(), init, config.rest_fetch_timeout.to_std())
		.await
		.map_err(|error| match error {
			TimedFetchError::Timeout => FailedToHandleVolmexRequestError {
				error: format!("Volmex REST timed out after {}ms", number_to_string(timeout_ms)),
				status: 504,
			},
			TimedFetchError::Request(error) => FailedToHandleVolmexRequestError {
				error: format!("Failed to fetch from Volmex REST: {error}"),
				status: 502,
			},
			TimedFetchError::Body(error) => FailedToHandleVolmexRequestError {
				error: format!("Failed to read Volmex REST response: {error}"),
				status: 500,
			},
		})?;

	if !response.ok() {
		tracing::error!(
			_name = "volmex",
			status = response.status,
			body = %response.body,
			url = %upstream_url,
			"Volmex REST request failed"
		);
	}

	Ok(ModuleResponse::with_content_type(response.status, response.content_type(), response.body))
}
