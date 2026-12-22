//! hyper HTTP/1.1 server that turns raw requests into [`RequestContext`]s the
//! way Node's HTTP parser + srvx + Elysia do, and handler [`Response`]s back
//! into HTTP responses.

use std::net::SocketAddr;
use std::pin::pin;
use std::sync::{Arc, LazyLock};

use bytes::Bytes;
use futures_util::FutureExt;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::header::{HeaderName, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use indexmap::IndexMap;
use regex::Regex;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tracing::Instrument;

use super::app::Router;
use super::{RequestContext, Response};

/// Methods llhttp accepts; anything else (including lowercase) is a 400.
const LLHTTP_METHODS: &[&str] = &[
	"DELETE",
	"GET",
	"HEAD",
	"POST",
	"PUT",
	"CONNECT",
	"OPTIONS",
	"TRACE",
	"COPY",
	"LOCK",
	"MKCOL",
	"MOVE",
	"PROPFIND",
	"PROPPATCH",
	"SEARCH",
	"UNLOCK",
	"BIND",
	"REBIND",
	"UNBIND",
	"ACL",
	"REPORT",
	"MKACTIVITY",
	"CHECKOUT",
	"MERGE",
	"M-SEARCH",
	"NOTIFY",
	"SUBSCRIBE",
	"UNSUBSCRIBE",
	"PATCH",
	"PURGE",
	"MKCALENDAR",
	"LINK",
	"UNLINK",
	"SOURCE",
	"QUERY",
];

/// srvx's host validation; hosts that fail it become `_invalid_`.
static HOST_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
	Regex::new(r"^(\[[A-Fa-f0-9:.]+\]|(?:[A-Za-z0-9_-]+\.)*[A-Za-z0-9_-]+|(?:\d{1,3}\.){3}\d{1,3})(:\d{1,5})?$")
		.expect("valid host regex")
});

/// srvx falls back to WHATWG URL parsing (which normalises) when the pathname
/// has dot segments or one of these characters.
static SLOW_PATHNAME: LazyLock<Regex> = LazyLock::new(|| {
	Regex::new(r#"(?i)(?:(?:^|/)(?:\.|\.\.|%2e|%2e\.|\.%2e|%2e%2e)(?:/|$))|[\\^#"<>{}`\x{80}-\x{ffff}]"#)
		.expect("valid pathname regex")
});

fn latin1(bytes: &[u8]) -> String {
	bytes.iter().map(|&b| b as char).collect()
}

/// srvx's `request.url` for a raw request target.
pub fn request_url(target: &str, host: Option<&str>, local_addr: SocketAddr) -> Option<String> {
	let host = match host {
		Some(host) if !host.is_empty() => {
			if HOST_PATTERN.is_match(host) {
				host.to_string()
			} else {
				"_invalid_".to_string()
			}
		}
		_ => match local_addr {
			SocketAddr::V4(addr) => format!("{}:{}", addr.ip(), addr.port()),
			SocketAddr::V6(addr) => format!("[{}]:{}", addr.ip(), addr.port()),
		},
	};

	let (pathname, search) = if target.starts_with('/') {
		match target.find('?') {
			None => (target.to_string(), String::new()),
			Some(index) => {
				let pathname = if index == 0 { "/" } else { &target[..index] };
				(pathname.to_string(), target[index..].to_string())
			}
		}
	} else if target == "*" {
		("/*".to_string(), String::new())
	} else {
		return url::Url::parse(target).ok().map(|url| url.to_string());
	};

	if SLOW_PATHNAME.is_match(&pathname) || (!search.is_empty() && search.contains(['#', '"', '\'', '<', '>'])) {
		return url::Url::parse(&format!("http://{host}{pathname}{search}")).ok().map(|url| url.to_string());
	}
	Some(format!("http://{host}{pathname}{search}"))
}

/// Elysia's path extraction: `url.substring(url.indexOf('/', 11), queryIndex)`.
pub fn path_from_url(url: &str) -> String {
	let start = url.get(11..).and_then(|rest| rest.find('/')).map(|index| index + 11);
	let from = start.unwrap_or(0);
	let search_from = start.map(|s| s + 1).unwrap_or(0);
	let end = url
		.get(search_from..)
		.and_then(|rest| rest.find(['?', '#']))
		.map(|index| index + search_from)
		.unwrap_or(url.len());
	url.get(from..end.max(from)).unwrap_or_default().to_string()
}

fn empty_response(status: u16, close: bool) -> hyper::Response<Full<Bytes>> {
	let mut response = hyper::Response::new(Full::new(Bytes::new()));
	*response.status_mut() = hyper::StatusCode::from_u16(status).unwrap_or(hyper::StatusCode::BAD_REQUEST);
	if close {
		response.headers_mut().insert(hyper::header::CONNECTION, HeaderValue::from_static("close"));
	}
	response
}

/// Statuses for which `new Response(body)` with a non-null body throws.
const NULL_BODY_STATUSES: &[u16] = &[101, 103, 204, 205, 304];

/// The checks the fetch `Response` constructor does; violations surface as
/// defects in TS.
fn validate_response(response: &Response) -> Result<(), String> {
	if !(200..=599).contains(&response.status) {
		return Err("init[\"status\"] must be in the range of 200 to 599, inclusive.".to_string());
	}
	if !response.null_body && NULL_BODY_STATUSES.contains(&response.status) {
		return Err(format!("Response constructor: Invalid response status code {}", response.status));
	}
	Ok(())
}

fn defect_response(message: &str) -> Response {
	let mut headers = super::Headers::new();
	headers.append("content-type", "text/plain");
	Response::new(Some(message.to_string()), 500, headers)
}

fn into_hyper(response: Response, head: bool) -> hyper::Response<Full<Bytes>> {
	let mut out = hyper::Response::new(Full::new(Bytes::new()));
	*out.status_mut() = hyper::StatusCode::from_u16(response.status).unwrap_or(hyper::StatusCode::INTERNAL_SERVER_ERROR);
	for (name, value) in response.headers.iter() {
		let (Ok(name), Ok(value)) = (HeaderName::from_bytes(name.as_bytes()), HeaderValue::from_str(value)) else {
			tracing::warn!(header = name, "Dropping invalid response header");
			continue;
		};
		out.headers_mut().append(name, value);
	}
	// Node answers HEAD with the length of the body it would have sent; hyper
	// omits the header when the body is empty.
	if head && !response.null_body && !out.headers().contains_key(hyper::header::CONTENT_LENGTH) {
		out.headers_mut().insert(hyper::header::CONTENT_LENGTH, HeaderValue::from(response.body.len()));
	}
	*out.body_mut() = Full::new(response.body);
	out
}

fn panic_message(panic: Box<dyn std::any::Any + Send>) -> String {
	if let Some(message) = panic.downcast_ref::<&str>() {
		message.to_string()
	} else if let Some(message) = panic.downcast_ref::<String>() {
		message.clone()
	} else {
		"Unknown error".to_string()
	}
}

/// Marker error that makes hyper drop the connection without a response.
#[derive(Debug)]
struct DropConnection;

impl std::fmt::Display for DropConnection {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str("connection dropped")
	}
}

impl std::error::Error for DropConnection {}

async fn handle(
	router: Arc<Router>,
	local_addr: SocketAddr,
	request: hyper::Request<Incoming>,
) -> Result<hyper::Response<Full<Bytes>>, DropConnection> {
	let method = request.method().as_str().to_string();
	if method == "CONNECT" {
		return Err(DropConnection);
	}
	if !LLHTTP_METHODS.contains(&method.as_str()) {
		return Ok(empty_response(400, true));
	}

	let host = request.headers().get(hyper::header::HOST).map(|value| latin1(value.as_bytes()));
	if host.is_none() && request.version() == hyper::Version::HTTP_11 {
		return Ok(empty_response(400, true));
	}
	let target = request.uri().to_string();
	let Some(url) = request_url(&target, host.as_deref(), local_addr) else {
		return Ok(empty_response(400, true));
	};
	let path = path_from_url(&url);

	let mut headers: IndexMap<String, String> = IndexMap::new();
	for (name, value) in request.headers() {
		let value = latin1(value.as_bytes());
		match headers.get_mut(name.as_str()) {
			Some(existing) if name.as_str() != "set-cookie" => {
				existing.push_str(", ");
				existing.push_str(&value);
			}
			_ => {
				headers.insert(name.as_str().to_string(), value);
			}
		}
	}
	headers.sort_keys();

	let request_id = uuid::Uuid::new_v4().to_string();
	// Only proxy routes annotate their logs (`RequestContext::annotate_logs`), like TS.
	let span = tracing::info_span!(
		"request",
		requestId = tracing::field::Empty,
		method = tracing::field::Empty,
		path = tracing::field::Empty
	);

	async move {
		let Some(matched) = router.find(&method, &path) else {
			tracing::debug!("No route matched");
			return Ok(into_hyper(Response::text(404, "NOT_FOUND"), method == "HEAD"));
		};

		let body = if method == "GET" || method == "HEAD" {
			None
		} else {
			match request.into_body().collect().await {
				Ok(collected) => Some(crate::services::http_client::decode_text(&collected.to_bytes())),
				Err(error) => {
					tracing::debug!(%error, "Failed to read request body");
					return Err(DropConnection);
				}
			}
		};

		let ctx = RequestContext {
			method: method.clone(),
			url,
			path,
			headers,
			params: matched.params,
			body,
			request_id,
		};
		let result = std::panic::AssertUnwindSafe((matched.handler)(ctx)).catch_unwind().await;
		let response = match result {
			Ok(Ok(response)) => match validate_response(&response) {
				Ok(()) => response,
				Err(message) => defect_response(&message),
			},
			Ok(Err(message)) => defect_response(&message),
			Err(panic) => {
				let message = panic_message(panic);
				tracing::error!(error = %message, "Request handler panicked");
				defect_response(&message)
			}
		};
		tracing::debug!(status = response.status, "Request handled");
		Ok(into_hyper(response, method == "HEAD"))
	}
	.instrument(span)
	.await
}

/// A running server.
pub struct ServerHandle {
	local_addr: SocketAddr,
	shutdown: watch::Sender<bool>,
	task: JoinHandle<()>,
}

impl ServerHandle {
	pub fn local_addr(&self) -> SocketAddr {
		self.local_addr
	}

	/// Stops accepting connections, closes idle ones and lets active requests finish.
	pub fn shutdown(&self) {
		let _ = self.shutdown.send(true);
	}

	/// Waits until every connection is closed (after [`ServerHandle::shutdown`]).
	pub async fn wait(&mut self) {
		let _ = (&mut self.task).await;
	}
}

pub async fn serve(addr: SocketAddr, router: Arc<Router>) -> std::io::Result<ServerHandle> {
	let listener = TcpListener::bind(addr).await?;
	let local_addr = listener.local_addr()?;
	let (shutdown, mut shutdown_rx) = watch::channel(false);
	let task = tokio::spawn(async move {
		// Every connection holds a sender, so `recv` ends once all are closed.
		let (connection_guard, mut connections) = mpsc::channel::<()>(1);
		loop {
			let accepted = tokio::select! {
				accepted = listener.accept() => accepted,
				_ = shutdown_rx.changed() => break,
			};
			let (stream, _) = match accepted {
				Ok(accepted) => accepted,
				Err(error) => {
					tracing::warn!(%error, "Failed to accept connection");
					continue;
				}
			};
			let _ = stream.set_nodelay(true);
			let connection_local = stream.local_addr().unwrap_or(local_addr);
			let router = router.clone();
			let mut shutdown_rx = shutdown_rx.clone();
			let connection_guard = connection_guard.clone();
			tokio::spawn(async move {
				let _connection_guard = connection_guard;
				let service = service_fn(move |request| handle(router.clone(), connection_local, request));
				let mut connection = pin!(http1::Builder::new()
					.keep_alive(true)
					.serve_connection(TokioIo::new(stream), service));
				let result = tokio::select! {
					result = connection.as_mut() => result,
					_ = shutdown_rx.changed() => {
						connection.as_mut().graceful_shutdown();
						connection.await
					}
				};
				if let Err(error) = result {
					tracing::trace!(%error, "Connection closed with error");
				}
			});
		}
		drop(listener);
		drop(connection_guard);
		let _ = connections.recv().await;
	});
	Ok(ServerHandle {
		local_addr,
		shutdown,
		task,
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	fn local() -> SocketAddr {
		"127.0.0.1:3000".parse().unwrap()
	}

	#[test]
	fn builds_request_urls_like_srvx() {
		assert_eq!(
			request_url("/a/b?x=1", Some("localhost:3000"), local()).unwrap(),
			"http://localhost:3000/a/b?x=1"
		);
		assert_eq!(request_url("/a", None, local()).unwrap(), "http://127.0.0.1:3000/a");
		assert_eq!(request_url("/a", Some("bad host"), local()).unwrap(), "http://_invalid_/a");
		assert_eq!(request_url("/a/../b?x=\"1", Some("h.io"), local()).unwrap(), "http://h.io/b?x=%221");
		assert_eq!(request_url("/a/{b}", Some("h.io"), local()).unwrap(), "http://h.io/a/%7Bb%7D");
		assert_eq!(request_url("/a%2Fb", Some("h.io"), local()).unwrap(), "http://h.io/a%2Fb");
		assert_eq!(request_url("*", Some("h.io"), local()).unwrap(), "http://h.io/*");
		assert_eq!(request_url("http://foo.bar/x?y", Some("h.io"), local()).unwrap(), "http://foo.bar/x?y");
	}

	#[test]
	fn extracts_paths_like_elysia() {
		assert_eq!(path_from_url("http://localhost:3000/a/b?x=1"), "/a/b");
		assert_eq!(path_from_url("http://localhost:3000/a/b"), "/a/b");
		assert_eq!(path_from_url("http://zz/proxy/echo/a"), "/echo/a");
		assert_eq!(path_from_url("http://localhost:3000/a#f"), "/a");
	}
}
