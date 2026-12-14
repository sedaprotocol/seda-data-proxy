use std::fmt;

use crate::errors::TaggedError;
use crate::js::json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct FailedToHandleChainlinkStreamsRequestError {
	pub error: String,
	pub status: u16,
}

impl fmt::Display for FailedToHandleChainlinkStreamsRequestError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "Chainlink Streams error: {}", self.error)
	}
}

impl std::error::Error for FailedToHandleChainlinkStreamsRequestError {}

impl TaggedError for FailedToHandleChainlinkStreamsRequestError {
	fn tag(&self) -> &'static str {
		"FailedToHandleChainlinkStreamsRequestError"
	}

	fn response_fields(&self) -> Vec<(&'static str, Value)> {
		vec![("status", Value::Number(f64::from(self.status)))]
	}
}
