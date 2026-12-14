use std::sync::{Arc, LazyLock};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use regex::Regex;

use super::errors::FailedToHandlePmInsightsRequestError;
use crate::config::config_parser::{Route, RouteKind};
use crate::config::pm_insights_module_config::PmInsightsModuleConfig;
use crate::js::json::{self, Value};
use crate::js::number::{js_trim, number_to_string};
use crate::modules::chainlink_streams::timed_fetch::{fetch_text, TextResponse, TimedFetchError};
use crate::modules::module::{FailedToHandleRequest, ModuleHandlers, ModuleRequest, ModuleResponse};
use crate::server::Headers;
use crate::services::http_client::RequestInit;
use crate::utils::match_route_path::Params;
use crate::utils::replace_params::replace_params;
use crate::utils::search_params::UrlSearchParams;

pub const FETCH_TIMEOUT: Duration = Duration::from_secs(15);

static JWT_LIKE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$").unwrap());

/// `parseTokenFromLoginBody(text)`.
pub fn parse_token_from_login_body(text: &str) -> Option<String> {
	let trimmed = js_trim(text);
	if trimmed.starts_with('{') {
		if let Ok(Value::Object(json)) = json::parse(trimmed) {
			let token = ["access_token", "token", "accessToken"]
				.iter()
				.find_map(|key| json.get(key).filter(|value| !value.is_null()));
			if let Some(Value::String(token)) = token {
				if !token.is_empty() {
					return Some(token.to_lossy().into_owned());
				}
			}
		}
	}
	JWT_LIKE.is_match(trimmed).then(|| trimmed.to_string())
}

/// `mapHttpClientError` for a failed `fetch` (`context` prefixes the message).
fn map_fetch_error(error: TimedFetchError, context: &str, body_context: &str, timeout: Duration) -> FailedToHandlePmInsightsRequestError {
	match error {
		TimedFetchError::Timeout => FailedToHandlePmInsightsRequestError {
			error: format!("{context} timed out after {}ms", number_to_string(timeout.as_millis() as f64)),
			status: 504,
		},
		TimedFetchError::Request(cause) => FailedToHandlePmInsightsRequestError {
			error: format!("{context}: {cause}"),
			status: 502,
		},
		TimedFetchError::Body(error) => FailedToHandlePmInsightsRequestError {
			error: format!("{body_context}: {error}"),
			status: 500,
		},
	}
}

struct Shared {
	config: PmInsightsModuleConfig,
	login_url: String,
	token: Mutex<Option<String>>,
	fetch_timeout: Duration,
}

impl Shared {
	async fn perform_login(&self) -> Result<(), FailedToHandlePmInsightsRequestError> {
		let body =
			UrlSearchParams::from_pairs([("username", self.config.email.as_str()), ("password", self.config.password.as_str())])
				.to_string();
		let mut headers = Headers::new();
		headers.append("Content-Type", "application/x-www-form-urlencoded");
		let init = RequestInit {
			method: "POST".into(),
			headers,
			body: Some(body),
		};
		let response: TextResponse = fetch_text(&self.login_url, init, self.fetch_timeout)
			.await
			.map_err(|error| map_fetch_error(error, "Login request failed", "Failed to read login response", self.fetch_timeout))?;

		if !response.ok() {
			return Err(FailedToHandlePmInsightsRequestError {
				error: format!("Login failed with status {}: {}", response.status, response.body),
				status: 502,
			});
		}

		let Some(token) = parse_token_from_login_body(&response.body) else {
			return Err(FailedToHandlePmInsightsRequestError {
				error: "Login response did not contain a recognizable token".into(),
				status: 502,
			});
		};

		*self.token.lock() = Some(token);
		tracing::info!(_name = "pm-insights", "PM Insights bearer token refreshed");
		Ok(())
	}

	async fn respond(
		&self,
		fetch_from_module: &str,
		params: &Params,
		request: &ModuleRequest,
	) -> Result<ModuleResponse, FailedToHandlePmInsightsRequestError> {
		let replaced = replace_params(fetch_from_module, Some(params));
		let path = js_trim(&replaced);
		if path.is_empty() {
			return Err(FailedToHandlePmInsightsRequestError {
				error: "Missing upstream path".into(),
				status: 400,
			});
		}

		let upstream_path = format!("{path}{}", request.search());
		// `new URL(upstreamPath, baseUrl)` throws a defect on failure.
		let upstream_url = match url::Url::parse(&self.config.base_url).and_then(|base| base.join(&upstream_path)) {
			Ok(url) => url,
			Err(_) => return Ok(ModuleResponse::text(500, "TypeError: Invalid URL")),
		};

		let Some(token) = self.token.lock().clone() else {
			return Err(FailedToHandlePmInsightsRequestError {
				error: "No bearer token available".into(),
				status: 503,
			});
		};

		tracing::debug!(_name = "pm-insights", url = %upstream_url, path = %upstream_path, "Making PM Insights request");

		let mut headers = Headers::new();
		headers.append("Authorization", &format!("Bearer {token}"));
		headers.append("Accept", "application/json");
		let init = RequestInit {
			method: "GET".into(),
			headers,
			body: None,
		};
		let response = fetch_text(upstream_url.as_str(), init, self.fetch_timeout).await.map_err(|error| {
			map_fetch_error(error, "Failed to fetch from PM Insights", "Failed to read response", self.fetch_timeout)
		})?;

		// PM Insights returns 400 for invalid credentials.
		if response.status == 400 {
			tracing::warn!(
				_name = "pm-insights",
				status = response.status,
				"PM Insights upstream rejected credentials; refreshing login"
			);
			if let Err(error) = self.perform_login().await {
				tracing::error!(_name = "pm-insights", error = %error, "PM Insights login refresh failed");
			}
		}

		if !response.ok() {
			tracing::error!(
				_name = "pm-insights",
				status = response.status,
				body = %response.body,
				path = %upstream_path,
				"PM Insights request failed"
			);
		}

		Ok(ModuleResponse::with_content_type(response.status, response.content_type(), response.body))
	}
}

pub struct PmInsightsModuleService {
	shared: Arc<Shared>,
}

/// Logs in before returning; a failed login fails module creation (the TS
/// layer dies with `Effect.orDie`).
pub async fn create(config: &PmInsightsModuleConfig) -> Result<Arc<dyn ModuleHandlers>, String> {
	let service = pm_insights_module_service(config, FETCH_TIMEOUT).await.map_err(|error| error.to_string())?;
	Ok(service)
}

/// `PmInsightsModuleService(config)`; `fetch_timeout` is 15s outside tests.
pub async fn pm_insights_module_service(
	config: &PmInsightsModuleConfig,
	fetch_timeout: Duration,
) -> Result<Arc<PmInsightsModuleService>, FailedToHandlePmInsightsRequestError> {
	tracing::info!(_name = "pm-insights", name = %config.name, baseUrl = %config.base_url, "Initializing PM Insights module");

	let login_url = url::Url::parse(&config.base_url)
		.and_then(|base| base.join("login"))
		.map_err(|_| FailedToHandlePmInsightsRequestError {
			error: "TypeError: Invalid URL".into(),
			status: 500,
		})?
		.to_string();
	let shared = Arc::new(Shared {
		config: config.clone(),
		login_url,
		token: Mutex::new(None),
		fetch_timeout,
	});

	shared.perform_login().await?;

	Ok(Arc::new(PmInsightsModuleService { shared }))
}

fn minutes(minutes: f64) -> Duration {
	Duration::from_secs_f64((minutes * 60.0).max(0.0))
}

#[async_trait]
impl ModuleHandlers for PmInsightsModuleService {
	async fn start(&self) {
		tracing::info!(_name = "pm-insights", name = %self.shared.config.name, "PM Insights module started");

		// Login refresh and retry schedules. After a failed refresh is retried
		// successfully the task ends, like the TS `catchAll` after `Effect.schedule`.
		let refresh_interval = minutes(self.shared.config.token_refresh_interval_minutes);
		let retry_interval = minutes(self.shared.config.token_retry_interval_minutes);
		let shared = self.shared.clone();
		tokio::spawn(async move {
			let error = loop {
				tokio::time::sleep(refresh_interval).await;
				if let Err(error) = shared.perform_login().await {
					break error;
				}
			};
			tracing::error!(_name = "pm-insights", error = %error, "PM Insights login refresh failed - Initiating retry");
			while let Err(error) = shared.perform_login().await {
				tracing::error!(_name = "pm-insights", error = %error, "PM Insights login retry failed");
				tokio::time::sleep(retry_interval).await;
			}
		});
	}

	async fn handle_request(&self, route: &Route, params: &Params, request: &ModuleRequest) -> ModuleResponse {
		let RouteKind::PmInsights { fetch_from_module } = &route.kind else {
			let error = FailedToHandleRequest {
				msg: "Route is not a PM Insights module route".into(),
			};
			return ModuleResponse::error(&error, 500);
		};
		match self.shared.respond(fetch_from_module, params, request).await {
			Ok(response) => response,
			Err(error) => ModuleResponse::error(&error, error.status),
		}
	}
}
