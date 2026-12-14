use std::sync::LazyLock;

use futures_util::future::try_join_all;

use super::errors::FailedToHandleHydromancerRequestError;
use crate::config::hydromancer_module_config::{asset_ctx_schema, HydromancerModuleConfig};
use crate::js::json::{self, stringify, Object, Value};
use crate::js::number::number_to_string;
use crate::js::schema::{self, safe_parse, Schema};
use crate::modules::module::ModuleResponse;
use crate::server::Headers;
use crate::services::http_client::{self, RequestInit};

pub const REST_MAX_COINS_PER_REQUEST: usize = 20;

const REST_RETRY_TIMES: u32 = 3;

/// `abortSignal.reason` of `AbortSignal.timeout` as `${error}`.
const TIMEOUT_ERROR: &str = "TimeoutError: The operation was aborted due to timeout";

fn batch_response_schema() -> Schema {
	schema::record(schema::string(), schema::nullable(asset_ctx_schema()))
}

/// An upstream `/info` response below 500, body already read.
#[derive(Clone, Debug)]
pub struct RestResponse {
	pub status: u16,
	pub headers: Headers,
	pub body: String,
}

impl RestResponse {
	pub fn ok(&self) -> bool {
		(200..300).contains(&self.status)
	}

	/// The fetch `Response` handed back to the proxy as is.
	pub fn into_module_response(self) -> ModuleResponse {
		ModuleResponse {
			status: self.status,
			headers: self.headers.iter().map(|(name, value)| (name.to_string(), value.to_string())).collect(),
			body: self.body,
		}
	}
}

fn read_error(error: impl std::fmt::Display) -> FailedToHandleHydromancerRequestError {
	FailedToHandleHydromancerRequestError::new(format!("Failed to read Hydromancer response: {error}"), 500)
}

async fn attempt(
	url: &str,
	config: &HydromancerModuleConfig,
	body: &str,
) -> Result<RestResponse, FailedToHandleHydromancerRequestError> {
	let timeout = config.rest_fetch_timeout.to_std();
	let timeout_ms = config.rest_fetch_timeout.to_millis();
	let deadline = tokio::time::Instant::now().checked_add(timeout);
	let init = RequestInit {
		method: "POST".into(),
		headers: [
			("content-type", "application/json".to_string()),
			("authorization", format!("Bearer {}", config.hydromancer_api_key)),
		]
		.iter()
		.map(|(name, value)| (*name, value.as_str()))
		.collect(),
		body: Some(body.to_string()),
	};
	let response = match tokio::time::timeout(timeout, http_client::request(url, init)).await {
		Err(_) => {
			return Err(FailedToHandleHydromancerRequestError::new(
				format!("Hydromancer REST timed out after {}ms", number_to_string(timeout_ms)),
				504,
			))
		}
		Ok(Err(error)) => {
			return Err(FailedToHandleHydromancerRequestError::new(
				format!("Failed to fetch from Hydromancer: {}", error.error),
				502,
			))
		}
		Ok(Ok(response)) => response,
	};

	let status = response.status;
	let headers = response.headers.clone();
	// The abort signal also covers reading the body.
	let text = match deadline {
		Some(deadline) => match tokio::time::timeout_at(deadline, response.text()).await {
			Err(_) => return Err(read_error(TIMEOUT_ERROR)),
			Ok(text) => text.map_err(read_error)?,
		},
		None => response.text().await.map_err(read_error)?,
	};

	if status < 500 {
		return Ok(RestResponse { status, headers, body: text });
	}
	Err(FailedToHandleHydromancerRequestError::new(format!("Hydromancer responded {status}: {text}"), 502))
}

/// `executeHydromancerRestRequest(config, body)`: POST `/info`. `/info` is a
/// read, so a 502-stamped failure (5xx or network error) is replayed up to
/// 3 times with exponential backoff from `restRetryBaseDelay`. A timeout
/// (504) or body-read failure (500) is not retried.
pub async fn execute_hydromancer_rest_request(
	config: &HydromancerModuleConfig,
	body: &str,
) -> Result<RestResponse, FailedToHandleHydromancerRequestError> {
	let url = url::Url::parse(&config.rest_base_url)
		.and_then(|base| base.join("/info"))
		.map_err(|_| {
			FailedToHandleHydromancerRequestError::new("Failed to fetch from Hydromancer: TypeError: Invalid URL", 502)
		})?
		.to_string();
	let base_delay_ms = config.rest_retry_base_delay.to_millis();
	let mut retries = 0;
	loop {
		match attempt(&url, config, body).await {
			Err(error) if error.status == 502 && retries < REST_RETRY_TIMES => {
				let delay_ms = base_delay_ms * 2f64.powi(retries as i32);
				retries += 1;
				tokio::time::sleep(crate::js::duration::Duration::millis(delay_ms).to_std()).await;
			}
			result => return result,
		}
	}
}

async fn fetch_asset_contexts_chunk_from_rest(
	config: &HydromancerModuleConfig,
	coins: &[String],
) -> Result<Object, FailedToHandleHydromancerRequestError> {
	static SCHEMA: LazyLock<Schema> = LazyLock::new(batch_response_schema);

	let mut request = Object::with_capacity(2);
	request.insert("type", Value::from("assetContext"));
	request.insert("coins", Value::array(coins.iter().map(|coin| Value::from(coin.as_str())).collect()));
	let response = execute_hydromancer_rest_request(config, &stringify(&Value::object(request))).await?;

	if !response.ok() {
		let upstream_status = response.status;
		return Err(FailedToHandleHydromancerRequestError::new(
			format!("Hydromancer responded {upstream_status}: {}", response.body),
			if upstream_status >= 500 { 502 } else { upstream_status },
		));
	}

	let parsed_json = json::parse(&response.body).map_err(|error| {
		FailedToHandleHydromancerRequestError::new(format!("Hydromancer returned non-JSON body: {error}"), 502)
	})?;

	let invalid = |messages: String| {
		FailedToHandleHydromancerRequestError::new(format!("Invalid Hydromancer response shape: {messages}"), 502)
	};
	let validated = safe_parse(&SCHEMA, Some(&parsed_json)).map_err(|thrown| invalid(thrown.0))?;
	if !validated.success() {
		let messages: Vec<&str> = validated.issues.iter().map(|issue| issue.message.as_str()).collect();
		return Err(invalid(messages.join(", ")));
	}
	match validated.output {
		Some(Value::Object(object)) => Ok((*object).clone()),
		_ => Ok(Object::new()),
	}
}

/// `fetchAssetContextsFromRest(config, coins)`: chunks of 20 coins, fetched
/// concurrently and merged (later chunks win).
pub async fn fetch_asset_contexts_from_rest(
	config: &HydromancerModuleConfig,
	coins: &[String],
) -> Result<Object, FailedToHandleHydromancerRequestError> {
	let batches = try_join_all(
		coins
			.chunks(REST_MAX_COINS_PER_REQUEST)
			.map(|chunk| fetch_asset_contexts_chunk_from_rest(config, chunk)),
	)
	.await?;
	let mut merged = Object::new();
	for batch in &batches {
		merged.extend_from(batch);
	}
	Ok(merged)
}
