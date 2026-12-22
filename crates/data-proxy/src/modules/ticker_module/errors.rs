use std::fmt;

use crate::errors::TaggedError;
use crate::js::json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct FailedToHandleTickerRequestError {
	pub error: String,
	pub status: f64,
	pub module_name: String,
}

impl fmt::Display for FailedToHandleTickerRequestError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "Ticker error ({}): {}", self.module_name, self.error)
	}
}

impl std::error::Error for FailedToHandleTickerRequestError {}

impl TaggedError for FailedToHandleTickerRequestError {
	fn tag(&self) -> &'static str {
		"FailedToHandleTickerRequestError"
	}

	fn response_fields(&self) -> Vec<(&'static str, Value)> {
		vec![
			("status", Value::Number(self.status)),
			("moduleName", Value::from(self.module_name.as_str())),
		]
	}
}
