//! `createErrorResponse`.

use crate::errors::TaggedError;
use crate::js::json::stringify;
use crate::server::Response;
use crate::utils::create_headers::create_default_response_headers;

/// WebIDL `unsigned short` conversion the `Response` constructor applies to
/// `status`; out-of-range results are rejected when the response is sent.
pub fn js_status(status: f64) -> u16 {
	if !status.is_finite() {
		return 0;
	}
	status.trunc().rem_euclid(65536.0) as u16
}

/// `{"data_proxy_error": message, ...fields, "_tag": tag}` as JSON.
pub fn create_error_response(error: &dyn TaggedError, status: f64) -> Response {
	Response::new(
		Some(stringify(&error.error_response_body())),
		js_status(status),
		create_default_response_headers(),
	)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::errors::NotOkUpstreamResponseError;

	#[test]
	fn serialises_tagged_errors() {
		let error = NotOkUpstreamResponseError {
			status: 404.0,
			body: "nope".into(),
			route_path: "/x".into(),
		};
		let response = create_error_response(&error, error.status);
		assert_eq!(response.status, 404);
		assert_eq!(response.headers.get("content-type").as_deref(), Some("application/json"));
		assert_eq!(
			response.body_text(),
			r#"{"data_proxy_error":"Upstream response for route /x is not ok: 404 body: nope","status":404,"body":"nope","routePath":"/x","_tag":"NotOkUpstreamResponseError"}"#
		);
	}

	#[test]
	fn converts_status_like_webidl() {
		assert_eq!(js_status(404.9), 404);
		assert_eq!(js_status(f64::NAN), 0);
		assert_eq!(js_status(65536.0 + 200.0), 200);
	}
}
