use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use super::errors::FailedToHandleChainlinkStreamsRequestError;
use super::hmac_auth::generate_hmac_auth;
use super::timed_fetch::{fetch_text, TimedFetchError};
use crate::config::chainlink_streams_module_config::ChainlinkStreamsModuleConfig;
use crate::config::config_parser::{Route, RouteKind};
use crate::js::number::number_to_string;
use crate::modules::module::{FailedToHandleRequest, ModuleHandlers, ModuleRequest, ModuleResponse};
use crate::modules::shared::now_millis;
use crate::server::Headers;
use crate::services::http_client::RequestInit;
use crate::utils::match_route_path::Params;
use crate::utils::replace_params::replace_params;

pub const FETCH_TIMEOUT: Duration = Duration::from_secs(15);

pub struct ChainlinkStreamsModuleService {
	config: ChainlinkStreamsModuleConfig,
	fetch_timeout: Duration,
}

pub fn create(config: &ChainlinkStreamsModuleConfig) -> Arc<dyn ModuleHandlers> {
	chainlink_streams_module_service(config, FETCH_TIMEOUT)
}

/// `ChainlinkStreamsModuleService(config)`; `fetch_timeout` is 15s outside tests.
pub fn chainlink_streams_module_service(
	config: &ChainlinkStreamsModuleConfig,
	fetch_timeout: Duration,
) -> Arc<ChainlinkStreamsModuleService> {
	tracing::info!(
		_name = "chainlink-streams",
		name = %config.name,
		baseUrl = %config.base_url,
		"Initializing Chainlink Streams module"
	);
	Arc::new(ChainlinkStreamsModuleService {
		config: config.clone(),
		fetch_timeout,
	})
}

impl ChainlinkStreamsModuleService {
	async fn respond(
		&self,
		upstream_path: &str,
		params: &Params,
		request: &ModuleRequest,
	) -> Result<ModuleResponse, FailedToHandleChainlinkStreamsRequestError> {
		let signed_path = replace_params(upstream_path, Some(params)) + &request.search();
		// `new URL(signedPath, baseUrl)` throws a defect on failure.
		let upstream_url = match url::Url::parse(&self.config.base_url).and_then(|base| base.join(&signed_path)) {
			Ok(url) => url,
			Err(_) => return Ok(ModuleResponse::text(500, "TypeError: Invalid URL")),
		};

		let body = if request.method != "GET" {
			request.body.clone().unwrap_or_default()
		} else {
			String::new()
		};

		let timestamp = number_to_string(now_millis());
		let auth = generate_hmac_auth(
			&self.config.chainlink_key,
			&self.config.chainlink_api_secret,
			&request.method,
			&signed_path,
			&body,
			&timestamp,
		);

		tracing::debug!(
			_name = "chainlink-streams",
			url = %upstream_url,
			method = %request.method,
			path = %signed_path,
			"Making Chainlink Streams request"
		);

		let mut headers = Headers::new();
		headers.append("Content-Type", "application/json");
		headers.append("Accept", "application/json");
		headers.append("Authorization", &auth.authorization);
		headers.append("X-Authorization-Timestamp", &auth.timestamp);
		headers.append("X-Authorization-Signature-SHA256", &auth.signature);
		let init = RequestInit {
			method: request.method.clone(),
			headers,
			body: (!body.is_empty()).then_some(body),
		};

		let timeout_ms = self.fetch_timeout.as_millis() as f64;
		let response = fetch_text(upstream_url.as_str(), init, self.fetch_timeout).await.map_err(|error| match error {
			TimedFetchError::Timeout => FailedToHandleChainlinkStreamsRequestError {
				error: format!("Chainlink Streams request timed out after {}ms", number_to_string(timeout_ms)),
				status: 504,
			},
			TimedFetchError::Request(error) => FailedToHandleChainlinkStreamsRequestError {
				error: format!("Failed to fetch from Chainlink: {error}"),
				status: 502,
			},
			TimedFetchError::Body(error) => FailedToHandleChainlinkStreamsRequestError {
				error: format!("Failed to read response: {error}"),
				status: 500,
			},
		})?;

		if !response.ok() {
			tracing::error!(
				_name = "chainlink-streams",
				status = response.status,
				body = %response.body,
				"Chainlink Streams request failed"
			);
		}

		// Preserve upstream Content-Type: error bodies are often text/plain.
		Ok(ModuleResponse::with_content_type(response.status, response.content_type(), response.body))
	}
}

#[async_trait]
impl ModuleHandlers for ChainlinkStreamsModuleService {
	async fn start(&self) {
		tracing::info!(_name = "chainlink-streams", name = %self.config.name, "Chainlink Streams module started");
	}

	async fn handle_request(&self, route: &Route, params: &Params, request: &ModuleRequest) -> ModuleResponse {
		let RouteKind::ChainlinkStreams { upstream_path } = &route.kind else {
			let error = FailedToHandleRequest {
				msg: "Route is not a Chainlink Streams module".into(),
			};
			return ModuleResponse::error(&error, 500);
		};
		match self.respond(upstream_path, params, request).await {
			Ok(response) => response,
			Err(error) => ModuleResponse::error(&error, error.status),
		}
	}
}
