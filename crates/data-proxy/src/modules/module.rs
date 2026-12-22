use async_trait::async_trait;

use crate::config::config_parser::Route;
use crate::errors::TaggedError;
use crate::utils::match_route_path::Params;

/// The parts of the inbound `Request` modules read.
#[derive(Clone, Debug)]
pub struct ModuleRequest {
	pub method: String,
	/// Full request URL (`request.url`), including the query string.
	pub url: String,
	/// Request body text for non-GET/HEAD requests.
	pub body: Option<String>,
}

impl ModuleRequest {
	/// `new URL(request.url).search` (`""` or `?...`).
	pub fn search(&self) -> String {
		match url::Url::parse(&self.url) {
			Ok(url) => url.query().map(|query| format!("?{query}")).filter(|s| s != "?").unwrap_or_default(),
			Err(_) => String::new(),
		}
	}
}

/// Equivalent of the `Response` a module handler resolves to.
#[derive(Clone, Debug)]
pub struct ModuleResponse {
	pub status: u16,
	/// Header names lowercased.
	pub headers: Vec<(String, String)>,
	pub body: String,
}

impl ModuleResponse {
	/// `new Response(body, { status })`: a string body without an explicit
	/// content type gets `text/plain;charset=UTF-8`.
	pub fn text(status: u16, body: impl Into<String>) -> Self {
		Self {
			status,
			headers: vec![("content-type".into(), "text/plain;charset=UTF-8".into())],
			body: body.into(),
		}
	}

	pub fn with_content_type(status: u16, content_type: impl Into<String>, body: impl Into<String>) -> Self {
		Self {
			status,
			headers: vec![("content-type".into(), content_type.into())],
			body: body.into(),
		}
	}

	pub fn json(body: impl Into<String>) -> Self {
		Self::with_content_type(200, "application/json", body)
	}

	/// `createErrorResponse(error, status)`.
	pub fn error(error: &dyn TaggedError, status: u16) -> Self {
		Self::with_content_type(status, "application/json", crate::js::json::stringify(&error.error_response_body()))
	}

	pub fn ok(&self) -> bool {
		(200..300).contains(&self.status)
	}

	pub fn header(&self, name: &str) -> Option<&str> {
		self.headers
			.iter()
			.find(|(key, _)| key.eq_ignore_ascii_case(name))
			.map(|(_, value)| value.as_str())
	}
}

/// `FailedToHandleRequest`: `status` is always 500 (class field default).
#[derive(Clone, Debug)]
pub struct FailedToHandleRequest {
	pub msg: String,
}

impl std::fmt::Display for FailedToHandleRequest {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "Failed to handle request: {}", self.msg)
	}
}

impl TaggedError for FailedToHandleRequest {
	fn tag(&self) -> &'static str {
		"FailedToHandleRequest"
	}

	fn response_fields(&self) -> Vec<(&'static str, crate::js::json::Value)> {
		vec![("msg", crate::js::json::Value::from(self.msg.as_str()))]
	}

	/// The `status = 500` class field comes after `_tag`.
	fn error_response_body(&self) -> crate::js::json::Value {
		use crate::js::json::{Object, Value};
		let mut body = Object::new();
		body.insert("data_proxy_error", Value::from(self.to_string()));
		body.insert("msg", Value::from(self.msg.as_str()));
		body.insert("_tag", Value::from(self.tag()));
		body.insert("status", Value::Number(500.0));
		Value::object(body)
	}
}

/// `ModuleHandlers` from module.ts. Module implementations catch their own
/// errors and turn them into error responses, like the TS `catchAll`s.
#[async_trait]
pub trait ModuleHandlers: Send + Sync {
	async fn start(&self);

	async fn handle_request(&self, route: &Route, params: &Params, request: &ModuleRequest) -> ModuleResponse;
}
