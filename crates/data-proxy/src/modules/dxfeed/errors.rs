use std::fmt;

use crate::errors::TaggedError;
use crate::js::json::{Object, Value};

/// `{ data_proxy_error, _tag, status }`: the `status` class field comes after `_tag`.
fn body_with_status(error: &dyn TaggedError, status: f64) -> Value {
	let mut body = Object::with_capacity(3);
	body.insert("data_proxy_error", Value::from(error.to_string()));
	body.insert("_tag", Value::from(error.tag()));
	body.insert("status", Value::Number(status));
	Value::object(body)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailedToHandleDxFeedRequestError {
	pub error: String,
}

impl FailedToHandleDxFeedRequestError {
	pub const STATUS: u16 = 400;
}

impl fmt::Display for FailedToHandleDxFeedRequestError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "Failed to handle dxFeed request: {}", self.error)
	}
}

impl std::error::Error for FailedToHandleDxFeedRequestError {}

impl TaggedError for FailedToHandleDxFeedRequestError {
	fn tag(&self) -> &'static str {
		"FailedToHandleDxFeedRequestError"
	}

	fn error_response_body(&self) -> Value {
		body_with_status(self, f64::from(Self::STATUS))
	}
}

/// 404 rather than 500: a missing price and a price error look the same, and
/// 404 keeps the logs quieter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailedToGetPriceError {
	pub error: String,
}

impl FailedToGetPriceError {
	pub const STATUS: u16 = 404;
}

impl fmt::Display for FailedToGetPriceError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "Failed to get price: {}", self.error)
	}
}

impl std::error::Error for FailedToGetPriceError {}

impl TaggedError for FailedToGetPriceError {
	fn tag(&self) -> &'static str {
		"FailedToGetPriceError"
	}

	fn error_response_body(&self) -> Value {
		body_with_status(self, f64::from(Self::STATUS))
	}
}
