//! `verifyProof`: checks the SEDA Core (`x-seda-proof`) or SEDA Fast
//! (`x-seda-fast-proof`) proof of a request.

use std::fmt;

use data_proxy_sdk::constants::{HEIGHT_HEADER_KEY, PROOF_HEADER_KEY, SEDA_FAST_PROOF_HEADER_KEY};
use data_proxy_sdk::{DataProxy, DataProxyError};
use indexmap::IndexMap;

use super::RouteError;
use crate::config::config_parser::Config;
use crate::errors::{TaggedError, UnknownError};
use crate::js::number::{is_integer, number_to_string, string_to_number};
use crate::utils::verify_with_retry::{verify_with_retry, CoreProofVerifier};

macro_rules! proof_error {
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

proof_error!(VerifyProofError, "Failed to verify proof: ");
proof_error!(IneligibleProofError, "Ineligible proof: ");

/// `Option.fromNullable(Number.isNaN(n) ? undefined : BigInt(n))` for the
/// block height header; non-integers make `BigInt` throw.
fn eligible_height(header: Option<&str>) -> Result<Option<i128>, RouteError> {
	let Some(header) = header else {
		return Ok(None);
	};
	let height = string_to_number(header);
	if height.is_nan() {
		return Ok(None);
	}
	if !is_integer(height) {
		return Err(RouteError::Defect(format!(
			"The number {} cannot be converted to a BigInt because it is not an integer",
			number_to_string(height)
		)));
	}
	Ok(Some(height as i128))
}

fn handle_seda_fast_proof(header: &str, data_proxy: &DataProxy) -> Result<(), RouteError> {
	let decoded = data_proxy
		.decode_seda_fast_proof(header)
		.map_err(|error| RouteError::VerifyProof(VerifyProofError::new(error.js_string())))?;
	tracing::debug!("SEDA Fast Public Key: {}", hex::encode(&decoded.public_key));

	let verification = data_proxy.verify_fast_proof(&decoded);
	if !verification.is_valid {
		return Err(RouteError::IneligibleProof(IneligibleProofError::new(format!(
			"At timestamp {}: {}",
			verification.current_unix_timestamp,
			verification.status.as_str()
		))));
	}
	Ok(())
}

async fn handle_seda_core_proof(
	header: &str,
	config: &Config,
	eligible_height: Option<i128>,
	data_proxy: &DataProxy,
	verifier: &(dyn CoreProofVerifier + '_),
) -> Result<(), RouteError> {
	let decoded = data_proxy
		.decode_proof(header)
		.map_err(|error| RouteError::VerifyProof(VerifyProofError::new(error.js_string())))?;
	tracing::debug!("SEDA Core Data Request Id: {}", decoded.dr_id);

	let retry_delay = config.verification_retry_delay;
	let verification = verify_with_retry(
		verifier,
		header,
		eligible_height,
		config.verification_max_retries,
		&move |_| retry_delay,
	)
	.await
	.map_err(|error| match error {
		DataProxyError::Defect(message) => RouteError::Defect(message),
		other => RouteError::IneligibleProof(IneligibleProofError::new(other.js_string())),
	})?;

	if !verification.is_valid {
		return Err(RouteError::IneligibleProof(IneligibleProofError::new(format!(
			"At height {}: {}",
			verification.current_height, verification.status
		))));
	}
	Ok(())
}

/// Verifies the proof headers of a request. `headers` are lowercased.
pub async fn verify_proof(
	headers: &IndexMap<String, String>,
	config: &Config,
	data_proxy: &DataProxy,
) -> Result<(), RouteError> {
	verify_proof_with(headers, config, data_proxy, data_proxy).await
}

/// [`verify_proof`] with a custom core proof verifier.
pub async fn verify_proof_with(
	headers: &IndexMap<String, String>,
	config: &Config,
	data_proxy: &DataProxy,
	verifier: &(dyn CoreProofVerifier + '_),
) -> Result<(), RouteError> {
	tracing::debug!("Verifying proof");
	let proof_header = headers.get(PROOF_HEADER_KEY);
	let fast_proof_header = headers.get(SEDA_FAST_PROOF_HEADER_KEY);
	let eligible_height = eligible_height(headers.get(HEIGHT_HEADER_KEY).map(String::as_str))?;
	tracing::debug!(
		"Received proof for height {}",
		eligible_height.map(|height| height.to_string()).unwrap_or_else(|| "unknown".into())
	);

	if proof_header.is_none() && fast_proof_header.is_none() {
		return Err(RouteError::VerifyProof(VerifyProofError::new(format!(
			"Header \"{PROOF_HEADER_KEY}\" or \"{SEDA_FAST_PROOF_HEADER_KEY}\" is not provided"
		))));
	}

	let fast_enabled = config.seda_fast.as_ref().is_some_and(|fast| fast.enable);
	if !fast_enabled && fast_proof_header.is_some() {
		return Err(RouteError::VerifyProof(VerifyProofError::new(format!(
			"Header \"{SEDA_FAST_PROOF_HEADER_KEY}\" is not allowed"
		))));
	}

	if config.fast_only && proof_header.is_some() {
		return Err(RouteError::VerifyProof(VerifyProofError::new(format!(
			"Header \"{PROOF_HEADER_KEY}\" is not allowed in fastOnly mode"
		))));
	}

	if let Some(header) = fast_proof_header {
		return handle_seda_fast_proof(header, data_proxy);
	}
	if let Some(header) = proof_header {
		return handle_seda_core_proof(header, config, eligible_height, data_proxy, verifier).await;
	}
	Err(RouteError::Unknown(UnknownError::new("No proof header provided")))
}

#[cfg(test)]
mod tests {
	use super::*;
	use base64::Engine;
	use data_proxy_sdk::DataProxyOptionsOverride;

	use crate::config::config_parser::SedaFastConfig;
	use crate::js::json::parse;

	const CLIENT: &str = "031b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f";

	fn fast_only_config() -> Config {
		let input = parse(&format!(
			r#"{{"fastOnly":true,"sedaFast":{{"enable":true,"allowedClients":["{CLIENT}"]}},"routes":[]}}"#
		))
		.unwrap();
		let (config, _, _) = crate::config::config_parser::parse_config(&input, &|_| None);
		let config = config.expect("valid config").config;
		assert_eq!(
			config.seda_fast,
			Some(SedaFastConfig {
				enable: true,
				allowed_clients: vec![CLIENT.into()],
				max_proof_age_ms: None
			})
		);
		config
	}

	fn data_proxy() -> DataProxy {
		DataProxy::new(
			None,
			DataProxyOptionsOverride {
				private_key: Some(vec![1; 32]),
				..Default::default()
			},
		)
		.unwrap()
	}

	#[tokio::test]
	async fn rejects_seda_core_proofs_in_fast_only_mode() {
		let proof = base64::engine::general_purpose::STANDARD.encode(format!("{CLIENT}:1:00"));
		let headers = IndexMap::from([(PROOF_HEADER_KEY.to_string(), proof)]);
		let error = verify_proof(&headers, &fast_only_config(), &data_proxy()).await.unwrap_err();
		let RouteError::VerifyProof(error) = error else {
			panic!("expected VerifyProofError, got {error:?}");
		};
		assert!(error.to_string().contains("not allowed in fastOnly mode"));
	}

	#[tokio::test]
	async fn requires_a_proof_header() {
		let error = verify_proof(&IndexMap::new(), &fast_only_config(), &data_proxy()).await.unwrap_err();
		assert_eq!(
			error.message(),
			"Failed to verify proof: Header \"x-seda-proof\" or \"x-seda-fast-proof\" is not provided"
		);
	}

	#[test]
	fn parses_block_heights_like_bigint_of_number() {
		assert_eq!(eligible_height(None).unwrap(), None);
		assert_eq!(eligible_height(Some("abc")).unwrap(), None);
		assert_eq!(eligible_height(Some("")).unwrap(), Some(0));
		assert_eq!(eligible_height(Some(" 0x10 ")).unwrap(), Some(16));
		let Err(RouteError::Defect(message)) = eligible_height(Some("1.5")) else {
			panic!("expected defect");
		};
		assert_eq!(message, "The number 1.5 cannot be converted to a BigInt because it is not an integer");
	}
}
