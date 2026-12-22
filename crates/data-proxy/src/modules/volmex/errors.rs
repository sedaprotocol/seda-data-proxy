use std::fmt;

use crate::errors::TaggedError;
use crate::js::json::Value;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailedToHandleVolmexRequestError {
	pub error: String,
	pub status: u16,
}

impl fmt::Display for FailedToHandleVolmexRequestError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "Failed to handle Volmex request: {}", self.error)
	}
}

impl std::error::Error for FailedToHandleVolmexRequestError {}

impl TaggedError for FailedToHandleVolmexRequestError {
	fn tag(&self) -> &'static str {
		"FailedToHandleVolmexRequestError"
	}

	fn response_fields(&self) -> Vec<(&'static str, Value)> {
		vec![("status", Value::Number(f64::from(self.status)))]
	}
}
