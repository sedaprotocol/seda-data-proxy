//! `HttpClientService`: `fetch` (undici, as shipped with Node 24) on top of
//! reqwest. Mirrors the request headers undici adds and its response body
//! decoding; failures surface with the same messages undici produces.

use std::io::Read;
use std::sync::LazyLock;
use std::time::Duration;

use bytes::Bytes;

use crate::errors::{FailedToParseResponseBodyError, HttpClientRequestFailedError};
use crate::server::Headers;

const FETCH_FAILED: &str = "TypeError: fetch failed";
const TERMINATED: &str = "TypeError: terminated";

/// Request headers undici refuses to send (the request fails).
const REJECTED_HEADERS: &[&str] = &["transfer-encoding", "keep-alive", "upgrade", "expect"];

static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
	crate::services::tls::apply_to_reqwest(reqwest::Client::builder())
		.http1_only()
		.no_proxy()
		.no_gzip()
		.no_brotli()
		.no_deflate()
		.no_zstd()
		.redirect(reqwest::redirect::Policy::limited(20))
		.connect_timeout(Duration::from_secs(10))
		.read_timeout(Duration::from_secs(300))
		.pool_idle_timeout(Duration::from_secs(4))
		.build()
		.expect("http client to build")
});

/// `RequestInit` subset used by the proxy.
#[derive(Clone, Debug, Default)]
pub struct RequestInit {
	pub method: String,
	pub headers: Headers,
	pub body: Option<String>,
}

/// A fetch `Response` whose body has not been read yet.
pub struct FetchResponse {
	pub status: u16,
	pub headers: Headers,
	method: String,
	inner: reqwest::Response,
}

impl std::fmt::Debug for FetchResponse {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("FetchResponse").field("status", &self.status).field("headers", &self.headers).finish()
	}
}

impl FetchResponse {
	pub fn ok(&self) -> bool {
		(200..300).contains(&self.status)
	}

	/// Reads and decodes the body (`response.arrayBuffer()`).
	pub async fn bytes(self) -> Result<Bytes, String> {
		let raw = self.inner.bytes().await.map_err(|_| TERMINATED.to_string())?;
		if self.method == "HEAD" || matches!(self.status, 204 | 304) || (300..400).contains(&self.status) {
			return Ok(raw);
		}
		decode_body(raw, self.headers.get("content-encoding").as_deref()).map_err(|_| TERMINATED.to_string())
	}

	/// `response.text()`.
	pub async fn text(self) -> Result<String, String> {
		self.bytes().await.map(|bytes| decode_text(&bytes))
	}
}

/// UTF-8 decode (lossy) without a leading BOM, like `TextDecoder`.
pub fn decode_text(bytes: &[u8]) -> String {
	let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
	String::from_utf8_lossy(bytes).into_owned()
}

/// Undoes `content-encoding` codings in reverse order. An unknown coding
/// leaves the body as received.
pub fn decode_body(raw: Bytes, content_encoding: Option<&str>) -> std::io::Result<Bytes> {
	let Some(content_encoding) = content_encoding else {
		return Ok(raw);
	};
	let codings: Vec<String> = content_encoding
		.split(',')
		.map(|coding| coding.trim().to_ascii_lowercase())
		.filter(|coding| !coding.is_empty())
		.collect();
	let supported = codings
		.iter()
		.all(|coding| matches!(coding.as_str(), "gzip" | "x-gzip" | "deflate" | "br" | "zstd"));
	if !supported {
		return Ok(raw);
	}
	let mut body = raw.to_vec();
	for coding in codings.iter().rev() {
		let mut out = Vec::new();
		match coding.as_str() {
			"gzip" | "x-gzip" => {
				flate2::read::MultiGzDecoder::new(&body[..]).read_to_end(&mut out)?;
			}
			"deflate" => {
				if body.first().is_some_and(|byte| byte & 0x0F == 0x08) {
					flate2::read::ZlibDecoder::new(&body[..]).read_to_end(&mut out)?;
				} else {
					flate2::read::DeflateDecoder::new(&body[..]).read_to_end(&mut out)?;
				}
			}
			"br" => {
				brotli_decompressor::Decompressor::new(&body[..], 4096).read_to_end(&mut out)?;
			}
			"zstd" => {
				out = zstd::stream::decode_all(&body[..])?;
			}
			_ => unreachable!("checked above"),
		}
		body = out;
	}
	Ok(Bytes::from(body))
}

fn latin1(bytes: &[u8]) -> String {
	bytes.iter().map(|&b| b as char).collect()
}

fn latin1_bytes(value: &str) -> Option<Vec<u8>> {
	value.chars().map(|c| u8::try_from(c as u32).ok()).collect()
}

/// The headers undici puts on the wire for a request.
pub fn outbound_headers(url: &url::Url, init: &RequestInit) -> Result<Headers, String> {
	let mut headers = Headers::new();
	for (name, value) in init.headers.iter() {
		if REJECTED_HEADERS.contains(&name) {
			return Err(FETCH_FAILED.into());
		}
		match name {
			"connection" => {
				let lowered = value.to_ascii_lowercase();
				if lowered != "close" && lowered != "keep-alive" {
					return Err(FETCH_FAILED.into());
				}
			}
			"content-length" | "host" => {}
			_ => headers.append(name, value),
		}
	}
	let close = init.headers.get("connection").is_some_and(|value| value.eq_ignore_ascii_case("close"));
	headers.set("connection", if close { "close" } else { "keep-alive" });

	if let Some(body) = &init.body {
		if !headers.has("content-type") {
			headers.append("content-type", "text/plain;charset=UTF-8");
		}
		if !body.is_empty() || matches!(init.method.as_str(), "POST" | "PUT" | "PATCH") {
			headers.append("content-length", &body.len().to_string());
		}
	} else if matches!(init.method.as_str(), "POST" | "PUT" | "PATCH") {
		headers.append("content-length", "0");
	}

	for (name, value) in [
		("accept", "*/*"),
		("accept-language", "*"),
		("sec-fetch-mode", "cors"),
		("user-agent", "node"),
	] {
		if !headers.has(name) {
			headers.append(name, value);
		}
	}
	if !headers.has("accept-encoding") {
		let encodings = if url.scheme() == "https" {
			"gzip, deflate, br"
		} else {
			"gzip, deflate"
		};
		headers.append("accept-encoding", encodings);
	}
	Ok(headers)
}

/// `HttpClientService.request`: `fetch(url, init)`.
pub async fn request(url: &str, init: RequestInit) -> Result<FetchResponse, HttpClientRequestFailedError> {
	let fail = || HttpClientRequestFailedError::new(FETCH_FAILED);
	let parsed = url::Url::parse(url)
		.map_err(|_| HttpClientRequestFailedError::new(format!("TypeError: Failed to parse URL from {url}")))?;
	if !matches!(parsed.scheme(), "http" | "https") {
		return Err(fail());
	}
	if matches!(init.method.as_str(), "CONNECT" | "TRACE" | "TRACK") {
		return Err(HttpClientRequestFailedError::new(format!(
			"TypeError: '{}' HTTP method is unsupported.",
			init.method
		)));
	}
	if init.body.is_some() && matches!(init.method.as_str(), "GET" | "HEAD") {
		return Err(HttpClientRequestFailedError::new(
			"TypeError: Request with GET/HEAD method cannot have body.",
		));
	}
	let headers = outbound_headers(&parsed, &init).map_err(HttpClientRequestFailedError::new)?;

	let method = reqwest::Method::from_bytes(init.method.as_bytes()).map_err(|_| fail())?;
	let mut header_map = reqwest::header::HeaderMap::new();
	for (name, value) in headers.iter() {
		let name = reqwest::header::HeaderName::from_bytes(name.as_bytes()).map_err(|_| fail())?;
		let value = latin1_bytes(value)
			.and_then(|bytes| reqwest::header::HeaderValue::from_bytes(&bytes).ok())
			.ok_or_else(fail)?;
		header_map.append(name, value);
	}
	let mut builder = CLIENT.request(method, parsed).headers(header_map);
	if let Some(body) = init.body {
		builder = builder.body(body);
	}
	let response = builder.send().await.map_err(|error| {
		tracing::debug!(%error, "fetch failed");
		fail()
	})?;

	let mut response_headers = Headers::new();
	for (name, value) in response.headers() {
		response_headers.append(name.as_str(), &latin1(value.as_bytes()));
	}
	Ok(FetchResponse {
		status: response.status().as_u16(),
		headers: response_headers,
		method: init.method,
		inner: response,
	})
}

/// `HttpClientService.parseBodyAsText`.
pub async fn parse_body_as_text(response: FetchResponse) -> Result<String, FailedToParseResponseBodyError> {
	response.text().await.map_err(|error| FailedToParseResponseBodyError { error, status: None })
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::io::Write;

	fn init(method: &str, headers: &[(&str, &str)], body: Option<&str>) -> RequestInit {
		RequestInit {
			method: method.into(),
			headers: headers.iter().copied().collect(),
			body: body.map(Into::into),
		}
	}

	fn sorted(headers: Headers) -> Vec<(String, String)> {
		let mut out: Vec<_> = headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
		out.sort();
		out
	}

	#[test]
	fn adds_undici_default_headers() {
		let url = url::Url::parse("http://x/").unwrap();
		let headers = outbound_headers(&url, &init("GET", &[("host", "a"), ("content-length", "5")], None)).unwrap();
		assert_eq!(
			sorted(headers),
			vec![
				("accept".into(), "*/*".into()),
				("accept-encoding".into(), "gzip, deflate".into()),
				("accept-language".into(), "*".into()),
				("connection".into(), "keep-alive".into()),
				("sec-fetch-mode".into(), "cors".into()),
				("user-agent".into(), "node".into()),
			]
		);
		let https = url::Url::parse("https://x/").unwrap();
		let headers = outbound_headers(&https, &init("POST", &[("connection", "Close")], Some("hi"))).unwrap();
		assert_eq!(headers.get("accept-encoding").as_deref(), Some("gzip, deflate, br"));
		assert_eq!(headers.get("connection").as_deref(), Some("close"));
		assert_eq!(headers.get("content-type").as_deref(), Some("text/plain;charset=UTF-8"));
		assert_eq!(headers.get("content-length").as_deref(), Some("2"));
	}

	#[test]
	fn content_length_rules() {
		let url = url::Url::parse("http://x/").unwrap();
		let length = |method: &str, body: Option<&str>| {
			outbound_headers(&url, &init(method, &[], body)).unwrap().get("content-length")
		};
		assert_eq!(length("POST", Some("")).as_deref(), Some("0"));
		assert_eq!(length("POST", None).as_deref(), Some("0"));
		assert_eq!(length("DELETE", Some("")), None);
		assert_eq!(length("DELETE", Some("ab")).as_deref(), Some("2"));
		assert_eq!(length("GET", None), None);
	}

	#[test]
	fn rejects_headers_undici_refuses() {
		let url = url::Url::parse("http://x/").unwrap();
		for (name, value) in [("transfer-encoding", "chunked"), ("expect", "100-continue"), ("connection", "upgrade")] {
			assert_eq!(outbound_headers(&url, &init("POST", &[(name, value)], None)).unwrap_err(), FETCH_FAILED);
		}
	}

	#[test]
	fn decodes_content_encodings() {
		let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
		gz.write_all(b"hello").unwrap();
		let gz = gz.finish().unwrap();
		assert_eq!(decode_body(Bytes::from(gz.clone()), Some("gzip")).unwrap(), "hello");
		assert_eq!(decode_body(Bytes::from(gz.clone()), Some("identity, gzip")).unwrap(), Bytes::from(gz));

		let mut zlib = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
		zlib.write_all(b"zlib").unwrap();
		assert_eq!(decode_body(Bytes::from(zlib.finish().unwrap()), Some("deflate")).unwrap(), "zlib");

		let mut raw = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
		raw.write_all(b"raw").unwrap();
		assert_eq!(decode_body(Bytes::from(raw.finish().unwrap()), Some("Deflate")).unwrap(), "raw");
	}

	#[test]
	fn text_strips_bom() {
		assert_eq!(decode_text(b"\xEF\xBB\xBFhi"), "hi");
		assert_eq!(decode_text(b"\xFFhi"), "\u{FFFD}hi");
	}
}
