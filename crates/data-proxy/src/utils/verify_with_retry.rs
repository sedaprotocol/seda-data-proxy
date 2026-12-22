//! `verifyWithRetry`: core proof verification with retries while the RPC is
//! slightly behind the height the proof was made for.

use std::time::Duration;

use async_trait::async_trait;
use data_proxy_sdk::{CoreProofVerification, DataProxy, DataProxyError};

const MAX_HEIGHT_DIFFERENCE: i128 = 2;

/// `dataProxy.verify`, abstracted so tests can mock it.
#[async_trait]
pub trait CoreProofVerifier: Send + Sync {
	async fn verify(&self, proof: &str) -> Result<CoreProofVerification, DataProxyError>;
}

#[async_trait]
impl CoreProofVerifier for DataProxy {
	async fn verify(&self, proof: &str) -> Result<CoreProofVerification, DataProxyError> {
		DataProxy::verify(self, proof).await
	}
}

/// Verifies `proof`, attempting up to `max_attempts` times (at least once).
/// Does not retry invalid signatures, proofs without an eligible height, or
/// when the RPC is more than 2 blocks behind. `retry_delay(attempt)` is in
/// milliseconds. Defects are returned immediately; other failures are retried
/// and the last one is returned.
pub async fn verify_with_retry(
	verifier: &(impl CoreProofVerifier + ?Sized),
	proof: &str,
	eligible_height: Option<i128>,
	max_attempts: f64,
	retry_delay: &(dyn Fn(u32) -> f64 + Send + Sync),
) -> Result<CoreProofVerification, DataProxyError> {
	let mut attempt: u32 = 0;
	let mut verification_result;

	loop {
		attempt += 1;
		if attempt > 1 {
			let delay = retry_delay(attempt);
			let millis = if delay.is_finite() && delay > 0.0 { delay } else { 0.0 };
			tokio::time::sleep(Duration::from_secs_f64(millis / 1000.0)).await;
		}

		tracing::trace!("Verifying proof with retry (attempt {attempt}/{max_attempts})");
		verification_result = verifier.verify(proof).await;

		match &verification_result {
			Err(DataProxyError::Defect(_)) => return verification_result,
			Err(error) => {
				tracing::trace!("Error while verifying proof: {}", error.js_string());
			}
			Ok(verification) => {
				if verification.is_valid || verification.status == "invalid_signature" {
					break;
				}
				let Some(eligible_height) = eligible_height else {
					tracing::trace!("No eligibility height provided, skipping retry");
					break;
				};
				if verification.current_height >= eligible_height {
					tracing::trace!(
						"Proof was eligible at height {eligible_height} and current height is {}, skipping retry",
						verification.current_height
					);
					break;
				}
				tracing::warn!(
					"Received proof for height {eligible_height} but current height is {}, the RPC might be out of sync",
					verification.current_height
				);
				if eligible_height - verification.current_height > MAX_HEIGHT_DIFFERENCE {
					tracing::warn!(
						"The difference between the eligible height and the current height is greater than {MAX_HEIGHT_DIFFERENCE}, skipping retry"
					);
					break;
				}
			}
		}

		if !(f64::from(attempt) < max_attempts) {
			break;
		}
	}

	tracing::trace!("Using verification result after {attempt}/{max_attempts} attempts");
	verification_result
}

#[cfg(test)]
mod tests {
	use super::*;
	use data_proxy_sdk::FailedToVerifyCoreProofError;
	use parking_lot::Mutex;
	use std::sync::atomic::{AtomicU32, Ordering};

	struct MockVerifier {
		calls: AtomicU32,
		respond: Box<dyn Fn(u32) -> Result<CoreProofVerification, DataProxyError> + Send + Sync>,
	}

	impl MockVerifier {
		fn new(respond: impl Fn(u32) -> Result<CoreProofVerification, DataProxyError> + Send + Sync + 'static) -> Self {
			MockVerifier {
				calls: AtomicU32::new(0),
				respond: Box::new(respond),
			}
		}

		fn calls(&self) -> u32 {
			self.calls.load(Ordering::SeqCst)
		}
	}

	#[async_trait]
	impl CoreProofVerifier for MockVerifier {
		async fn verify(&self, _proof: &str) -> Result<CoreProofVerification, DataProxyError> {
			let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
			(self.respond)(call)
		}
	}

	fn verification(is_valid: bool, status: &str) -> CoreProofVerification {
		CoreProofVerification {
			is_valid,
			status: status.into(),
			current_height: 100,
		}
	}

	const PROOF: &str = "test-proof";
	const ATTEMPTS: f64 = 2.0;

	fn delay(_: u32) -> f64 {
		1.0
	}

	#[tokio::test]
	async fn returns_successful_verification_on_first_attempt() {
		let mock = MockVerifier::new(|_| Ok(verification(true, "valid")));
		let result = verify_with_retry(&mock, PROOF, None, ATTEMPTS, &delay).await.unwrap();
		assert_eq!(result, verification(true, "valid"));
		assert_eq!(mock.calls(), 1);
	}

	#[tokio::test]
	async fn retries_when_the_verification_request_fails() {
		let mock = MockVerifier::new(|call| {
			if call == 1 {
				Err(FailedToVerifyCoreProofError::new("Network error").into())
			} else {
				Ok(verification(true, "valid"))
			}
		});
		let result = verify_with_retry(&mock, PROOF, None, ATTEMPTS, &delay).await.unwrap();
		assert_eq!(result, verification(true, "valid"));
		assert_eq!(mock.calls(), 2);
	}

	#[tokio::test]
	async fn retries_when_height_is_behind_but_within_max_difference() {
		for status in ["not_eligible", "data_request_not_found", "not_staker"] {
			let mock = MockVerifier::new(move |_| Ok(verification(false, status)));
			let result = verify_with_retry(&mock, PROOF, Some(102), ATTEMPTS, &delay).await.unwrap();
			assert_eq!(result.status, status);
			assert_eq!(mock.calls(), 2, "status {status}");
		}
	}

	#[tokio::test]
	async fn does_not_retry_when_proof_is_invalid() {
		let mock = MockVerifier::new(|_| Ok(verification(false, "invalid_signature")));
		let result = verify_with_retry(&mock, PROOF, Some(102), ATTEMPTS, &delay).await.unwrap();
		assert_eq!(result, verification(false, "invalid_signature"));
		assert_eq!(mock.calls(), 1);
	}

	#[tokio::test]
	async fn does_not_retry_without_eligible_height() {
		let mock = MockVerifier::new(|_| Ok(verification(false, "height_mismatch")));
		let result = verify_with_retry(&mock, PROOF, None, ATTEMPTS, &delay).await.unwrap();
		assert_eq!(result, verification(false, "height_mismatch"));
		assert_eq!(mock.calls(), 1);
	}

	#[tokio::test]
	async fn does_not_retry_when_height_difference_is_too_large() {
		let mock = MockVerifier::new(|_| Ok(verification(false, "height_mismatch")));
		let result = verify_with_retry(&mock, PROOF, Some(105), ATTEMPTS, &delay).await.unwrap();
		assert_eq!(result, verification(false, "height_mismatch"));
		assert_eq!(mock.calls(), 1);
	}

	#[tokio::test]
	async fn respects_max_attempts() {
		let mock = MockVerifier::new(|_| Ok(verification(false, "height_mismatch")));
		let result = verify_with_retry(&mock, PROOF, Some(101), 3.0, &delay).await.unwrap();
		assert_eq!(result, verification(false, "height_mismatch"));
		assert_eq!(mock.calls(), 3);
	}

	#[tokio::test]
	async fn uses_custom_retry_delay_function() {
		let mock = MockVerifier::new(|_| Ok(verification(false, "not_eligible")));
		let seen = std::sync::Arc::new(Mutex::new(Vec::new()));
		let recorder = seen.clone();
		let custom_delay = move |attempt: u32| {
			recorder.lock().push(attempt);
			2.0
		};
		verify_with_retry(&mock, PROOF, Some(101), 4.0, &custom_delay).await.unwrap();
		assert_eq!(*seen.lock(), vec![2, 3, 4]);
	}

	#[tokio::test]
	async fn returns_the_last_failure() {
		let mock = MockVerifier::new(|call| Err(FailedToVerifyCoreProofError::new(format!("fail {call}")).into()));
		let error = verify_with_retry(&mock, PROOF, None, ATTEMPTS, &delay).await.unwrap_err();
		assert_eq!(error, FailedToVerifyCoreProofError::new("fail 2").into());
	}
}
