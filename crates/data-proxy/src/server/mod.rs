//! Replacement for Elysia + `@elysiajs/node`: route registration and lookup
//! with Elysia's rules ([`app`]), Memoirist ([`memoirist`]) and a hyper
//! HTTP/1.1 server ([`http`]).

pub mod app;
pub mod http;
pub mod memoirist;

use bytes::Bytes;

pub use app::{App, Handler, HandlerResult, Router};
pub use memoirist::RouteParams;

/// WHATWG `Headers` subset: lowercased names, `append` combines values of an
/// existing name with `", "` (except `set-cookie`), insertion ordered.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Headers {
	entries: Vec<(String, String)>,
}

impl Headers {
	pub fn new() -> Self {
		Self::default()
	}

	pub fn append(&mut self, name: &str, value: &str) {
		let name = name.to_ascii_lowercase();
		if name != "set-cookie" {
			if let Some((_, existing)) = self.entries.iter_mut().find(|(key, _)| *key == name) {
				existing.push_str(", ");
				existing.push_str(value);
				return;
			}
		}
		self.entries.push((name, value.to_string()));
	}

	pub fn set(&mut self, name: &str, value: &str) {
		let name = name.to_ascii_lowercase();
		self.delete(&name);
		self.entries.push((name, value.to_string()));
	}

	pub fn delete(&mut self, name: &str) {
		let name = name.to_ascii_lowercase();
		self.entries.retain(|(key, _)| *key != name);
	}

	pub fn get(&self, name: &str) -> Option<String> {
		let name = name.to_ascii_lowercase();
		let values: Vec<&str> = self.entries.iter().filter(|(key, _)| *key == name).map(|(_, v)| v.as_str()).collect();
		if values.is_empty() {
			None
		} else {
			Some(values.join(", "))
		}
	}

	pub fn has(&self, name: &str) -> bool {
		let name = name.to_ascii_lowercase();
		self.entries.iter().any(|(key, _)| *key == name)
	}

	pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
		self.entries.iter().map(|(k, v)| (k.as_str(), v.as_str()))
	}

	pub fn is_empty(&self) -> bool {
		self.entries.is_empty()
	}
}

impl<K: AsRef<str>, V: AsRef<str>> FromIterator<(K, V)> for Headers {
	fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
		let mut headers = Headers::new();
		for (k, v) in iter {
			headers.append(k.as_ref(), v.as_ref());
		}
		headers
	}
}

/// A fetch-API style `Response` returned by route handlers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
	pub status: u16,
	pub headers: Headers,
	pub body: Bytes,
	/// Constructed with a `null` body (as opposed to `""`).
	pub null_body: bool,
}

impl Response {
	/// `new Response(body, { status, headers })`: a string body without a
	/// content type gets `text/plain;charset=UTF-8`.
	pub fn new(body: Option<String>, status: u16, mut headers: Headers) -> Self {
		let null_body = body.is_none();
		let body = match body {
			Some(body) => {
				if !headers.has("content-type") {
					headers.append("content-type", "text/plain;charset=UTF-8");
				}
				Bytes::from(body)
			}
			None => Bytes::new(),
		};
		Response {
			status,
			headers,
			body,
			null_body,
		}
	}

	pub fn text(status: u16, body: impl Into<String>) -> Self {
		Self::new(Some(body.into()), status, Headers::new())
	}

	/// `Response.json(value)` with an already serialised body.
	pub fn json(status: u16, body: impl Into<String>) -> Self {
		let mut headers = Headers::new();
		headers.append("content-type", "application/json");
		Self::new(Some(body.into()), status, headers)
	}

	pub fn ok(&self) -> bool {
		(200..300).contains(&self.status)
	}

	pub fn body_text(&self) -> String {
		String::from_utf8_lossy(&self.body).into_owned()
	}
}

/// What a handler sees of the incoming request (Elysia's context).
#[derive(Clone, Debug)]
pub struct RequestContext {
	pub method: String,
	/// `request.url`: `http://` + Host + raw request target.
	pub url: String,
	/// Raw (percent-encoded) pathname.
	pub path: String,
	/// `Object.fromEntries(request.headers)`: lowercased, joined, sorted.
	pub headers: indexmap::IndexMap<String, String>,
	pub params: RouteParams,
	/// Body text; `None` for GET/HEAD.
	pub body: Option<String>,
	pub request_id: String,
}

impl RequestContext {
	pub fn header(&self, name: &str) -> Option<&str> {
		self.headers.get(&name.to_ascii_lowercase()).map(String::as_str)
	}

	/// `Effect.annotateLogs({ requestId, method, path })` on the current request span.
	pub fn annotate_logs(&self) {
		tracing::Span::current()
			.record("requestId", self.request_id.as_str())
			.record("method", self.method.as_str())
			.record("path", self.path.as_str());
	}
}

/// `encodeURIComponent`.
pub fn encode_uri_component(input: &str) -> String {
	let mut out = String::with_capacity(input.len());
	for byte in input.bytes() {
		if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
			out.push(byte as char);
		} else {
			out.push_str(&format!("%{byte:02X}"));
		}
	}
	out
}

/// Elysia's `encodePath`.
pub fn encode_path(path: &str, dynamic: bool) -> String {
	let mut encoded = encode_uri_component(path).replace("%2F", "/");
	if dynamic {
		encoded = encoded.replace("%3A", ":").replace("%3F", "?");
	}
	encoded
}

/// Elysia's `getLoosePath`: toggles the trailing slash.
pub fn get_loose_path(path: &str) -> String {
	match path.strip_suffix('/') {
		Some(stripped) => stripped.to_string(),
		None => format!("{path}/"),
	}
}
