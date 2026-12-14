//! `constants.ts`. Values read from the environment are functions so callers
//! decide when the environment is read.

use crate::utils::replace_params::process_env;
use crate::utils::string_utils::first_letter_to_upper_case;

/// `SERVER_PORT` (default `"5384"`).
pub fn server_port() -> String {
	process_env("SERVER_PORT").unwrap_or_else(|| "5384".into())
}

/// `DEFAULT_ENVIRONMENT`: `SEDA_ENV` as-is (TS casts without validating),
/// defaulting to `"testnet"`.
pub fn default_environment() -> String {
	process_env("SEDA_ENV").unwrap_or_else(|| "testnet".into())
}

pub const JSON_PATH_HEADER_KEY: &str = "x-seda-json-path";

pub const DEFAULT_VERIFICATION_MAX_RETRIES: f64 = 2.0;
pub const DEFAULT_VERIFICATION_RETRY_DELAY: f64 = 1000.0;

/// Official SEDA FAST client keys.
pub const DEFAULT_FAST_ALLOWED_CLIENTS: [&str; 3] = [
	// mainnet
	"02c7cc8570d26bb3cf066ed5e14cf049e531248554aa4ee9ef619c2070d8e127bb",
	// mainnet
	"0220c300a6700844c84297ff9168e130c008da83d2db6f5b78ab44bd8724c3c82b",
	// testnet
	"021eacf821d4d21ad61515fc1212ca75739730bf0abcf4925045e3ebde0f93a7e8",
];

pub const PRIVATE_KEY_ENV_KEY: &str = "SEDA_DATA_PROXY_PRIVATE_KEY";
pub const HAS_PRICE_KEY: &str = "__sedaHasPrice";

/// Read at call time so the value decrypted by dotenvx is seen.
pub fn get_private_key() -> Option<String> {
	process_env(PRIVATE_KEY_ENV_KEY)
}

pub const DEFAULT_PRIVATE_KEY_JSON_FILE_NAME: &str = "./data-proxy-private-key.json";

/// Where all the proxy routes go to (for example `/proxy/CONFIGURED_ROUTE_HERE`).
pub const DEFAULT_PROXY_ROUTE_GROUP: &str = "proxy";
/// Default HTTP methods when a route does not configure `method`.
pub const DEFAULT_HTTP_METHODS: [&str; 6] = ["GET", "PATCH", "POST", "PUT", "DELETE", "HEAD"];

const LOG_LEVELS: [&str; 16] = [
	"None", "All", "Fatal", "Error", "Warning", "Info", "Debug", "Trace", "none", "all", "fatal", "error", "warning",
	"info", "debug", "trace",
];

/// `LOG_LEVEL` config: one of the Effect log level literals (capitalised or
/// lowercase), default `"Info"`, normalised with `firstLetterToUpperCase`.
pub fn log_level(env: &dyn Fn(&str) -> Option<String>) -> Result<String, String> {
	match env("LOG_LEVEL") {
		None => Ok("Info".into()),
		Some(value) if LOG_LEVELS.contains(&value.as_str()) => Ok(first_letter_to_upper_case(&value)),
		Some(value) => Err(format!(
			"(Invalid data at LOG_LEVEL: \"Expected {} but received {value}\")",
			LOG_LEVELS.iter().map(|l| format!("\"{l}\"")).collect::<Vec<_>>().join(" | ")
		)),
	}
}

/// `DATA_PROXY_ID` config (service name in telemetry), default `"data-proxy"`.
pub fn data_proxy_id(env: &dyn Fn(&str) -> Option<String>) -> String {
	env("DATA_PROXY_ID").unwrap_or_else(|| "data-proxy".into())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn log_level_defaults_and_normalises() {
		assert_eq!(log_level(&|_| None).unwrap(), "Info");
		assert_eq!(log_level(&|_| Some("debug".into())).unwrap(), "Debug");
		assert_eq!(log_level(&|_| Some("Warning".into())).unwrap(), "Warning");
		assert!(log_level(&|_| Some("verbose".into())).is_err());
		assert_eq!(data_proxy_id(&|_| None), "data-proxy");
	}
}
