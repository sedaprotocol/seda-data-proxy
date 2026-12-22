use std::time::{SystemTime, UNIX_EPOCH};

use crate::services::decode_seda_fast_proof::DecodedSedaFastProof;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FastProofStatus {
    FastUnixTimestampTooOld,
    FastClientNotAllowed,
    Eligible,
}

impl FastProofStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            FastProofStatus::FastUnixTimestampTooOld => "fast_unix_timestamp_too_old",
            FastProofStatus::FastClientNotAllowed => "fast_client_not_allowed",
            FastProofStatus::Eligible => "eligible",
        }
    }
}

impl std::fmt::Display for FastProofStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FastProofVerification {
    pub is_valid: bool,
    pub status: FastProofStatus,
    /// `BigInt(Date.now())`
    pub current_unix_timestamp: i128,
}

/// `Date.now()`
pub(crate) fn now_ms() -> i128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i128)
        .unwrap_or_else(|e| -(e.duration().as_millis() as i128))
}

pub fn verify_fast_proof(
    proof: &DecodedSedaFastProof,
    fast_max_proof_age_ms: f64,
    fast_allowed_clients: &[String],
) -> FastProofVerification {
    verify_fast_proof_at(proof, fast_max_proof_age_ms, fast_allowed_clients, now_ms())
}

/// [`verify_fast_proof`] with an explicit "now" (unix ms).
pub fn verify_fast_proof_at(
    proof: &DecodedSedaFastProof,
    fast_max_proof_age_ms: f64,
    fast_allowed_clients: &[String],
    now: i128,
) -> FastProofVerification {
    let delta = now - proof.unix_timestamp_ms as i128;

    // `bigint > number` compares mathematically: for an integer delta that is `delta > floor(max)`.
    let too_old = !fast_max_proof_age_ms.is_nan() && delta > fast_max_proof_age_ms.floor() as i128;
    if too_old {
        return FastProofVerification {
            is_valid: false,
            status: FastProofStatus::FastUnixTimestampTooOld,
            current_unix_timestamp: now,
        };
    }

    let public_key_hex = hex::encode(&proof.public_key);
    if !fast_allowed_clients.contains(&public_key_hex) {
        // Check if the client is allowed
        return FastProofVerification {
            is_valid: false,
            status: FastProofStatus::FastClientNotAllowed,
            current_unix_timestamp: now,
        };
    }

    FastProofVerification { is_valid: true, status: FastProofStatus::Eligible, current_unix_timestamp: now }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proof(ts: u64) -> DecodedSedaFastProof {
        DecodedSedaFastProof {
            public_key: hex::decode("031b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f").unwrap(),
            unix_timestamp_ms: ts,
            signature: vec![],
        }
    }

    #[test]
    fn statuses() {
        let allowed = vec!["031b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f".to_string()];
        let r = verify_fast_proof_at(&proof(1000), 300000.0, &allowed, 301000);
        assert_eq!((r.is_valid, r.status), (true, FastProofStatus::Eligible));
        assert_eq!(r.current_unix_timestamp, 301000);

        let r = verify_fast_proof_at(&proof(1000), 300000.0, &allowed, 301001);
        assert_eq!((r.is_valid, r.status.as_str()), (false, "fast_unix_timestamp_too_old"));

        let r = verify_fast_proof_at(&proof(1000), 300000.0, &[], 2000);
        assert_eq!((r.is_valid, r.status.as_str()), (false, "fast_client_not_allowed"));

        // Hex comparison is case-sensitive.
        let upper = vec![allowed[0].to_uppercase()];
        let r = verify_fast_proof_at(&proof(1000), 300000.0, &upper, 2000);
        assert_eq!(r.status, FastProofStatus::FastClientNotAllowed);

        // Proofs from the future are never too old.
        let r = verify_fast_proof_at(&proof(10_000), 0.0, &allowed, 0);
        assert!(r.is_valid);

        // Fractional max age: delta 1 > 0.5.
        let r = verify_fast_proof_at(&proof(0), 0.5, &allowed, 1);
        assert_eq!(r.status, FastProofStatus::FastUnixTimestampTooOld);
        let r = verify_fast_proof_at(&proof(0), f64::NAN, &allowed, 1_000_000);
        assert!(r.is_valid);
    }

    #[test]
    fn uses_wall_clock() {
        let r = verify_fast_proof(&proof(0), 300000.0, &[]);
        assert_eq!(r.status, FastProofStatus::FastUnixTimestampTooOld);
        assert!(r.current_unix_timestamp > 1_700_000_000_000);
    }
}
