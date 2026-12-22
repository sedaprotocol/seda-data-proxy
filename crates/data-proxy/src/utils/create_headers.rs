//! `create-headers.ts`.

use data_proxy_sdk::constants::{PUBLIC_KEY_HEADER_KEY, SIGNATURE_HEADER_KEY, SIGNATURE_VERSION_HEADER_KEY};
use data_proxy_sdk::SignedData;

use crate::server::{Headers, Response};

pub fn create_default_response_headers() -> Headers {
	let mut headers = Headers::new();
	headers.append("content-type", "application/json");
	headers
}

/// `new Response(null, { headers: { x-seda-publickey, x-seda-version } })`.
pub fn create_options_response(public_key_hex: &str, version: &str) -> Response {
	let mut headers = Headers::new();
	headers.append(PUBLIC_KEY_HEADER_KEY, public_key_hex);
	headers.append(SIGNATURE_VERSION_HEADER_KEY, version);
	Response::new(None, 200, headers)
}

pub fn create_signed_response_headers(signature: &SignedData, mut headers: Headers) -> Headers {
	headers.append(SIGNATURE_HEADER_KEY, &signature.signature);
	headers.append(PUBLIC_KEY_HEADER_KEY, &signature.public_key);
	headers.append(SIGNATURE_VERSION_HEADER_KEY, &signature.version);
	headers
}
