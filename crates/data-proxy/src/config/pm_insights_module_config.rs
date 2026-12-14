use super::route_config::route_entries;
use super::Fields;
use crate::js::json::Value;
use crate::js::schema::{self, min_value, Schema};

/// `PmInsightsModuleConfigSchema`.
pub fn pm_insights_module_config_schema() -> Schema {
	schema::strict_object(
		vec![
			("name", schema::string()),
			("type", schema::literal("pm-insights")),
			("baseUrl", schema::optional_default(schema::string(), "https://api.pminsights.com/")),
			// Env var holding the account email (sent as `username` to /login).
			("emailEnvKey", schema::string()),
			// Env var holding the account password.
			("passwordEnvKey", schema::string()),
			// How often to call POST /login again to refresh the bearer token.
			(
				"tokenRefreshIntervalMinutes",
				schema::optional_default(schema::pipe(schema::number(), vec![min_value(1.0, None)]), 50.0),
			),
			// How often to retry the login request if it fails.
			(
				"tokenRetryIntervalMinutes",
				schema::optional_default(schema::pipe(schema::number(), vec![min_value(1.0, None)]), 5.0),
			),
		],
		None,
	)
}

/// `PmInsightsModuleRouteSchema`.
pub fn pm_insights_module_route_schema() -> Schema {
	let mut entries = route_entries();
	entries.extend([
		("type", schema::literal("pm-insights")),
		("moduleName", schema::string()),
		// Template for the issuer symbol, e.g. `{:symbol}` for path `/:symbol`.
		("fetchFromModule", schema::string()),
	]);
	schema::strict_object(entries, None)
}

#[derive(Clone, Debug, PartialEq)]
pub struct PmInsightsModuleConfig {
	pub name: String,
	pub base_url: String,
	pub email_env_key: String,
	pub password_env_key: String,
	pub token_refresh_interval_minutes: f64,
	pub token_retry_interval_minutes: f64,
	pub email: String,
	pub password: String,
}

impl PmInsightsModuleConfig {
	pub(crate) fn from_value(value: &Value, email: String, password: String) -> Self {
		let fields = Fields(value);
		PmInsightsModuleConfig {
			name: fields.str("name"),
			base_url: fields.str("baseUrl"),
			email_env_key: fields.str("emailEnvKey"),
			password_env_key: fields.str("passwordEnvKey"),
			token_refresh_interval_minutes: fields.num("tokenRefreshIntervalMinutes"),
			token_retry_interval_minutes: fields.num("tokenRetryIntervalMinutes"),
			email,
			password,
		}
	}
}
