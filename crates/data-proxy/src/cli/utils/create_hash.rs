use sha3::{Digest, Keccak256};

/// Keccak-256 of `fee ‖ adminAddress ‖ payoutAddress ‖ memo ‖ chainId`.
pub fn create_hash(fee: &str, admin_address: &str, payout_address: &str, memo: &str, chain_id: &str) -> [u8; 32] {
	let mut hasher = Keccak256::new();
	for part in [fee, admin_address, payout_address, memo, chain_id] {
		hasher.update(part.as_bytes());
	}
	hasher.finalize().into()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn keccak_of_concatenation() {
		assert_eq!(
			hex::encode(create_hash("", "", "", "", "")),
			"c5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470"
		);
		assert_eq!(create_hash("1aseda", "a", "b", "", "c"), create_hash("1", "aseda", "ab", "c", ""));
	}
}
