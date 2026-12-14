use std::fmt;

use crate::errors::TaggedError;
use crate::js::json::Value;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailedToHandlePmInsightsRequestError {
	pub error: String,
	pub status: u16,
}

impl fmt::Display for FailedToHandlePmInsightsRequestError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "PM Insights error: {}", self.error)
	}
}

impl std::error::Error for FailedToHandlePmInsightsRequestError {}

impl TaggedError for FailedToHandlePmInsightsRequestError {
	fn tag(&self) -> &'static str {
		"FailedToHandlePmInsightsRequestError"
	}

	fn response_fields(&self) -> Vec<(&'static str, Value)> {
		vec![("status", Value::Number(f64::from(self.status)))]
	}
}
