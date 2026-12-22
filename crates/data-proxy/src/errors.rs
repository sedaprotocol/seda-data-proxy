//! Effect `Data.TaggedError`s from `errors.ts`. `Display` is the TS `message`;
//! `error` fields hold the already stringified `${error}`.

use std::fmt;

use crate::js::json::{Object, Value};

pub trait TaggedError: fmt::Display {
	fn tag(&self) -> &'static str;

	/// The error's own fields as `createErrorResponse` serialises them: in
	/// declaration order, without `error`/`message`/`data`, unset optionals omitted.
	fn response_fields(&self) -> Vec<(&'static str, Value)> {
		Vec::new()
	}

	/// The body built by `createErrorResponse`:
	/// `{"data_proxy_error": message, ...fields, "_tag": tag}`.
	fn error_response_body(&self) -> Value {
		let mut body = Object::new();
		body.insert("data_proxy_error", Value::from(self.to_string()));
		for (key, value) in self.response_fields() {
			body.insert(key, value);
		}
		body.insert("_tag", Value::from(self.tag()));
		Value::object(body)
	}
}

macro_rules! error_only {
	($name:ident, $prefix:literal) => {
		#[derive(Clone, Debug, PartialEq, Eq)]
		pub struct $name {
			pub error: String,
		}

		impl $name {
			pub fn new(error: impl Into<String>) -> Self {
				$name { error: error.into() }
			}
		}

		impl fmt::Display for $name {
			fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
				write!(f, concat!($prefix, "{}"), self.error)
			}
		}

		impl std::error::Error for $name {}

		impl TaggedError for $name {
			fn tag(&self) -> &'static str {
				stringify!($name)
			}
		}
	};
}

error_only!(FailedToVerifyProofError, "Failed to verify proof: ");
error_only!(HttpClientRequestFailedError, "HTTP client request failed: ");
error_only!(UnknownError, "Unknown error: ");
error_only!(FailedToParseConfigError, "Failed to parse config: ");

#[derive(Clone, Debug, PartialEq)]
pub struct FailedToParseResponseBodyError {
	pub error: String,
	pub status: Option<f64>,
}

impl fmt::Display for FailedToParseResponseBodyError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		let status = match self.status {
			Some(status) if status != 0.0 && !status.is_nan() => {
				format!("status: {}", crate::js::number::number_to_string(status))
			}
			_ => String::new(),
		};
		write!(f, "Failed to parse response body: {} {status}", self.error)
	}
}

impl std::error::Error for FailedToParseResponseBodyError {}

impl TaggedError for FailedToParseResponseBodyError {
	fn tag(&self) -> &'static str {
		"FailedToParseResponseBodyError"
	}

	fn response_fields(&self) -> Vec<(&'static str, Value)> {
		self.status.map(|status| ("status", Value::Number(status))).into_iter().collect()
	}
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpstreamRequestFailedError {
	pub error: String,
	pub route_path: String,
}

impl fmt::Display for UpstreamRequestFailedError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "Upstream request failed for route {}: {}", self.route_path, self.error)
	}
}

impl std::error::Error for UpstreamRequestFailedError {}

impl TaggedError for UpstreamRequestFailedError {
	fn tag(&self) -> &'static str {
		"UpstreamRequestFailedError"
	}

	fn response_fields(&self) -> Vec<(&'static str, Value)> {
		vec![("routePath", Value::from(self.route_path.as_str()))]
	}
}

#[derive(Clone, Debug, PartialEq)]
pub struct NotOkUpstreamResponseError {
	pub status: f64,
	pub body: String,
	pub route_path: String,
}

impl fmt::Display for NotOkUpstreamResponseError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(
			f,
			"Upstream response for route {} is not ok: {} body: {}",
			self.route_path,
			crate::js::number::number_to_string(self.status),
			self.body
		)
	}
}

impl std::error::Error for NotOkUpstreamResponseError {}

impl TaggedError for NotOkUpstreamResponseError {
	fn tag(&self) -> &'static str {
		"NotOkUpstreamResponseError"
	}

	fn response_fields(&self) -> Vec<(&'static str, Value)> {
		vec![
			("status", Value::Number(self.status)),
			("body", Value::from(self.body.as_str())),
			("routePath", Value::from(self.route_path.as_str())),
		]
	}
}

/// Who asked for the JSONPath query (`type` field of `QueryJsonError`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueryJsonOriginator {
	Config,
	Header,
}

impl QueryJsonOriginator {
	pub fn as_str(self) -> &'static str {
		match self {
			QueryJsonOriginator::Config => "config",
			QueryJsonOriginator::Header => "header",
		}
	}
}

#[derive(Clone, Debug, PartialEq)]
pub struct QueryJsonError {
	pub error: String,
	pub data: Option<String>,
	pub type_: Option<QueryJsonOriginator>,
	pub status: Option<f64>,
}

impl QueryJsonError {
	pub fn new(error: impl Into<String>, data: Option<String>) -> Self {
		QueryJsonError {
			error: error.into(),
			data,
			type_: None,
			status: None,
		}
	}
}

impl fmt::Display for QueryJsonError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		let originator = self.type_.map(QueryJsonOriginator::as_str).unwrap_or("unknown");
		write!(f, "Query JSON (originator: {originator}) error: {}", self.error)
	}
}

impl std::error::Error for QueryJsonError {}

impl TaggedError for QueryJsonError {
	fn tag(&self) -> &'static str {
		"QueryJsonError"
	}

	fn response_fields(&self) -> Vec<(&'static str, Value)> {
		let mut fields = Vec::new();
		if let Some(type_) = self.type_ {
			fields.push(("type", Value::from(type_.as_str())));
		}
		if let Some(status) = self.status {
			fields.push(("status", Value::Number(status)));
		}
		fields
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::js::json::stringify;

	#[test]
	fn messages_match_ts() {
		assert_eq!(FailedToVerifyProofError::new("bad").to_string(), "Failed to verify proof: bad");
		assert_eq!(HttpClientRequestFailedError::new("x").to_string(), "HTTP client request failed: x");
		assert_eq!(UnknownError::new("x").to_string(), "Unknown error: x");
		assert_eq!(FailedToParseConfigError::new("x").to_string(), "Failed to parse config: x");
		assert_eq!(
			FailedToParseResponseBodyError {
				error: "e".into(),
				status: None
			}
			.to_string(),
			"Failed to parse response body: e "
		);
		assert_eq!(
			FailedToParseResponseBodyError {
				error: "e".into(),
				status: Some(502.0)
			}
			.to_string(),
			"Failed to parse response body: e status: 502"
		);
		assert_eq!(
			UpstreamRequestFailedError {
				error: "TypeError: fetch failed".into(),
				route_path: "/proxy/x".into()
			}
			.to_string(),
			"Upstream request failed for route /proxy/x: TypeError: fetch failed"
		);
		assert_eq!(QueryJsonError::new("x", None).to_string(), "Query JSON (originator: unknown) error: x");
	}

	#[test]
	fn error_response_bodies_match_create_error_response() {
		let not_ok = NotOkUpstreamResponseError {
			status: 404.0,
			body: "nope".into(),
			route_path: "/proxy/x".into(),
		};
		assert_eq!(
			stringify(&not_ok.error_response_body()),
			r#"{"data_proxy_error":"Upstream response for route /proxy/x is not ok: 404 body: nope","status":404,"body":"nope","routePath":"/proxy/x","_tag":"NotOkUpstreamResponseError"}"#
		);
		let query = QueryJsonError {
			error: "x".into(),
			data: Some("{}".into()),
			type_: Some(QueryJsonOriginator::Config),
			status: Some(500.0),
		};
		assert_eq!(
			stringify(&query.error_response_body()),
			r#"{"data_proxy_error":"Query JSON (originator: config) error: x","type":"config","status":500,"_tag":"QueryJsonError"}"#
		);
		assert_eq!(
			stringify(&UnknownError::new("boom").error_response_body()),
			r#"{"data_proxy_error":"Unknown error: boom","_tag":"UnknownError"}"#
		);
	}
}
