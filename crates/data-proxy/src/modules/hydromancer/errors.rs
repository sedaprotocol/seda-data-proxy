use std::fmt;

use crate::errors::TaggedError;
use crate::js::json::Value;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailedToHandleHydromancerRequestError {
	pub error: String,
	pub status: u16,
}

impl FailedToHandleHydromancerRequestError {
	pub fn new(error: impl Into<String>, status: u16) -> Self {
		FailedToHandleHydromancerRequestError {
			error: error.into(),
			status,
		}
	}
}

impl fmt::Display for FailedToHandleHydromancerRequestError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "Hydromancer error: {}", self.error)
	}
}

impl std::error::Error for FailedToHandleHydromancerRequestError {}

impl TaggedError for FailedToHandleHydromancerRequestError {
	fn tag(&self) -> &'static str {
		"FailedToHandleHydromancerRequestError"
	}

	fn response_fields(&self) -> Vec<(&'static str, Value)> {
		vec![("status", Value::Number(f64::from(self.status)))]
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::js::json::stringify;

	#[test]
	fn error_response_body_matches_create_error_response() {
		let error = FailedToHandleHydromancerRequestError::new("Missing request body", 400);
		assert_eq!(
			stringify(&error.error_response_body()),
			r#"{"data_proxy_error":"Hydromancer error: Missing request body","status":400,"_tag":"FailedToHandleHydromancerRequestError"}"#
		);
	}
}
