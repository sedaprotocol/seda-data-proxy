//! `fetch(url, { ...init, signal: AbortSignal.timeout(ms) })` followed by
//! `response.text()`: the signal covers both the request and the body read.

use std::time::Duration;

use crate::server::Headers;
use crate::services::http_client::{self, RequestInit};

/// What `${error}` prints for an `AbortSignal.timeout` abort.
pub const TIMEOUT_ERROR: &str = "TimeoutError: The operation was aborted due to timeout";

#[derive(Debug)]
pub struct TextResponse {
	pub status: u16,
	pub headers: Headers,
	pub body: String,
}

impl TextResponse {
	pub fn ok(&self) -> bool {
		(200..300).contains(&self.status)
	}

	/// `response.headers.get("content-type") ?? "application/json"`.
	pub fn content_type(&self) -> String {
		self.headers.get("content-type").unwrap_or_else(|| "application/json".into())
	}
}

#[derive(Debug, PartialEq, Eq)]
pub enum TimedFetchError {
	/// The request timed out before a response arrived.
	Timeout,
	/// `fetch` rejected; the stringified error.
	Request(String),
	/// `response.text()` rejected; the stringified error.
	Body(String),
}

pub async fn fetch_text(url: &str, init: RequestInit, timeout: Duration) -> Result<TextResponse, TimedFetchError> {
	let deadline = tokio::time::Instant::now() + timeout;
	let response = match tokio::time::timeout_at(deadline, http_client::request(url, init)).await {
		Err(_) => return Err(TimedFetchError::Timeout),
		Ok(Err(error)) => return Err(TimedFetchError::Request(error.error)),
		Ok(Ok(response)) => response,
	};
	let status = response.status;
	let headers = response.headers.clone();
	let body = match tokio::time::timeout_at(deadline, response.text()).await {
		Err(_) => return Err(TimedFetchError::Body(TIMEOUT_ERROR.into())),
		Ok(Err(error)) => return Err(TimedFetchError::Body(error)),
		Ok(Ok(body)) => body,
	};
	Ok(TextResponse { status, headers, body })
}
