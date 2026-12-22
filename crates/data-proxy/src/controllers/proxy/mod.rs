//! Proxy request controllers.

pub mod execute_route;
pub mod handle_multi_endpoint_request;
pub mod handle_proxy_request;
pub mod handle_upstream_request;
pub mod verify_proof;

use std::sync::{Arc, LazyLock};

use data_proxy_sdk::DataProxy;
use regex::Regex;

use crate::config::config_parser::Config;
use crate::errors::{
	FailedToParseResponseBodyError, NotOkUpstreamResponseError, QueryJsonError, TaggedError, UnknownError,
	UpstreamRequestFailedError,
};
use crate::modules::ModuleRegistry;
use crate::proxy_server::ProxyServerOptions;
use crate::utils::url::FailedToParseTargetUrlError;
use verify_proof::{IneligibleProofError, VerifyProofError};

/// What the proxy handlers need from `startProxyServer`.
#[derive(Clone)]
pub struct ProxyContext {
	pub config: Arc<Config>,
	pub data_proxy: Arc<DataProxy>,
	pub modules: Arc<ModuleRegistry>,
	pub server_options: ProxyServerOptions,
}

/// The failures of the proxy controllers' Effects. `Defect` is an uncaught
/// exception (Elysia answers it with a 500 `text/plain` message).
#[derive(Clone, Debug)]
pub enum RouteError {
	VerifyProof(VerifyProofError),
	IneligibleProof(IneligibleProofError),
	Unknown(UnknownError),
	FailedToParseTargetUrl(FailedToParseTargetUrlError),
	UpstreamRequestFailed(UpstreamRequestFailedError),
	FailedToParseResponseBody(FailedToParseResponseBodyError),
	NotOkUpstreamResponse(NotOkUpstreamResponseError),
	QueryJson(QueryJsonError),
	Defect(String),
}

impl RouteError {
	pub fn tagged(&self) -> Option<&dyn TaggedError> {
		Some(match self {
			RouteError::VerifyProof(error) => error,
			RouteError::IneligibleProof(error) => error,
			RouteError::Unknown(error) => error,
			RouteError::FailedToParseTargetUrl(error) => error,
			RouteError::UpstreamRequestFailed(error) => error,
			RouteError::FailedToParseResponseBody(error) => error,
			RouteError::NotOkUpstreamResponse(error) => error,
			RouteError::QueryJson(error) => error,
			RouteError::Defect(_) => return None,
		})
	}

	/// `error.message`.
	pub fn message(&self) -> String {
		match self {
			RouteError::Defect(message) => message.clone(),
			other => other.tagged().map(|error| error.to_string()).unwrap_or_default(),
		}
	}

	/// `typeof error.status === "number" ? error.status : undefined`.
	pub fn status_field(&self) -> Option<f64> {
		match self {
			RouteError::FailedToParseResponseBody(error) => error.status,
			RouteError::NotOkUpstreamResponse(error) => Some(error.status),
			RouteError::QueryJson(error) => error.status,
			_ => None,
		}
	}

	/// `typeof error.body === "string" ? error.body : undefined`.
	pub fn body_field(&self) -> Option<&str> {
		match self {
			RouteError::NotOkUpstreamResponse(error) => Some(&error.body),
			_ => None,
		}
	}
}

static HEADER_NAME: LazyLock<Regex> =
	LazyLock::new(|| Regex::new(r"^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$").expect("valid header name regex"));

/// The validation `Headers.append`/`Headers.set` does; the `Err` is the
/// thrown `TypeError` message.
pub fn validate_header(operation: &str, name: &str, value: &str) -> Result<(), String> {
	if !HEADER_NAME.is_match(name) {
		return Err(format!("Headers.{operation}: \"{name}\" is an invalid header name."));
	}
	let normalized = value.trim_matches(|c| matches!(c, '\t' | '\n' | '\r' | ' '));
	if normalized.contains(['\0', '\r', '\n']) {
		return Err(format!("Headers.{operation}: \"{normalized}\" is an invalid header value."));
	}
	Ok(())
}

/// `Headers` normalises values by trimming HTTP whitespace.
pub fn normalize_header_value(value: &str) -> &str {
	value.trim_matches(|c| matches!(c, '\t' | '\n' | '\r' | ' '))
}
