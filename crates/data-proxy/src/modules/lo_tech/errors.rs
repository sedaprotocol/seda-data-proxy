use std::fmt;

use crate::errors::TaggedError;
use crate::js::json::{Object, Value};

/// `FailedToHandleLoTechRequestError`: `status = 400` is a class field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailedToHandleLoTechRequestError {
	pub error: String,
}

impl FailedToHandleLoTechRequestError {
	pub const STATUS: u16 = 400;
}

impl fmt::Display for FailedToHandleLoTechRequestError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "Failed to handle LO:TECH request: {}", self.error)
	}
}

impl std::error::Error for FailedToHandleLoTechRequestError {}

impl TaggedError for FailedToHandleLoTechRequestError {
	fn tag(&self) -> &'static str {
		"FailedToHandleLoTechRequestError"
	}

	/// The `status` class field comes after `_tag`.
	fn error_response_body(&self) -> Value {
		let mut body = Object::new();
		body.insert("data_proxy_error", Value::from(self.to_string()));
		body.insert("_tag", Value::from(self.tag()));
		body.insert("status", Value::Number(f64::from(Self::STATUS)));
		Value::object(body)
	}
}
