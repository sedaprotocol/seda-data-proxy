use std::fmt;
use std::sync::LazyLock;

use regex::Regex;

use crate::errors::TaggedError;
use crate::js::json::{Object, Value};
use crate::js::number::parse_int;

pub use crate::modules::shared::price_cache::FailedToGetPriceError;

/// `{"data_proxy_error", "_tag", "status"}`: the `status` class field comes after `_tag`.
fn body_with_status(error: &dyn TaggedError, status: f64) -> Value {
	let mut body = Object::with_capacity(3);
	body.insert("data_proxy_error", Value::from(error.to_string()));
	body.insert("_tag", Value::from(error.tag()));
	body.insert("status", Value::Number(status));
	Value::object(body)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailedToHandlePythLazerRequestError {
	pub error: String,
}

impl FailedToHandlePythLazerRequestError {
	pub const STATUS: u16 = 400;

	pub fn new(error: impl Into<String>) -> Self {
		FailedToHandlePythLazerRequestError { error: error.into() }
	}
}

impl fmt::Display for FailedToHandlePythLazerRequestError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "Failed to handle Pyth Lazer request: {}", self.error)
	}
}

impl std::error::Error for FailedToHandlePythLazerRequestError {}

impl TaggedError for FailedToHandlePythLazerRequestError {
	fn tag(&self) -> &'static str {
		"FailedToHandlePythLazerRequestError"
	}

	fn error_response_body(&self) -> Value {
		body_with_status(self, f64::from(Self::STATUS))
	}
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailedToGetSymbolPriceIdError {
	pub error: String,
}

impl FailedToGetSymbolPriceIdError {
	pub const STATUS: u16 = 400;

	pub fn new(error: impl Into<String>) -> Self {
		FailedToGetSymbolPriceIdError { error: error.into() }
	}
}

impl fmt::Display for FailedToGetSymbolPriceIdError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "Failed to get price ID by symbol: {}", self.error)
	}
}

impl std::error::Error for FailedToGetSymbolPriceIdError {}

impl TaggedError for FailedToGetSymbolPriceIdError {
	fn tag(&self) -> &'static str {
		"FailedToGetSymbolPriceIdError"
	}

	fn error_response_body(&self) -> Value {
		body_with_status(self, f64::from(Self::STATUS))
	}
}

static FEEDS_NOT_STABLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"Feeds are not stable: ([0-9]+)").unwrap());

/// `extractPriceFeedIdFromErrorMessage`, e.g. for
/// `API key has insufficient access for the following reasons: Feeds are not stable: 2701 (coming_soon)`.
pub fn extract_price_feed_id_from_error_message(error: &str) -> Option<f64> {
	FEEDS_NOT_STABLE.captures(error).map(|caps| parse_int(&caps[1], None))
}

/// An `Error` / WebSocket `ErrorEvent` handed to the client's error callbacks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LazerError {
	pub message: String,
}

impl LazerError {
	pub fn new(message: impl Into<String>) -> Self {
		LazerError { message: message.into() }
	}
}

/// `pythLazerErrorMessage`: the loggable message of an error or error event.
pub fn pyth_lazer_error_message(error: &LazerError) -> String {
	error.message.clone()
}

static ACCESS_TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)([?&]ACCESS_TOKEN=)[^&\s'"]+"#).unwrap());
static BEARER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(Bearer\s+)\S+").unwrap());

/// `redactPythLazerSecrets`: keeps the WebSocket URL for debugging but strips
/// the `?ACCESS_TOKEN=` (browser mode) and Bearer credentials from the text.
pub fn redact_pyth_lazer_secrets(text: &str) -> String {
	let output = ACCESS_TOKEN.replace_all(text, "${1}<redacted>");
	BEARER.replace_all(&output, "${1}<redacted>").into_owned()
}
