use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HmacAuth {
	pub authorization: String,
	pub timestamp: String,
	pub signature: String,
}

/// HMAC authentication headers for the Chainlink Data Streams API.
///
/// `stringToSign = "${method} ${path} ${bodyHash} ${apiKey} ${timestamp}"`,
/// `signature = HMAC-SHA256(apiSecret, stringToSign)`.
///
/// Spec: https://docs.chain.link/data-streams/reference/data-streams-api/authentication
pub fn generate_hmac_auth(
	api_key: &str,
	api_secret: &str,
	method: &str,
	path: &str,
	body: &str,
	timestamp: &str,
) -> HmacAuth {
	let body_hash = hex::encode(Sha256::digest(body.as_bytes()));
	let string_to_sign = format!("{method} {path} {body_hash} {api_key} {timestamp}");
	let mut mac = Hmac::<Sha256>::new_from_slice(api_secret.as_bytes()).expect("HMAC accepts keys of any length");
	mac.update(string_to_sign.as_bytes());
	HmacAuth {
		authorization: api_key.to_string(),
		timestamp: timestamp.to_string(),
		signature: hex::encode(mac.finalize().into_bytes()),
	}
}
