/// Maximum value of an unsigned 32-bit integer (2^32 - 1).
pub const U32_MAX: f64 = 4_294_967_295.0;

/// True if `n` is an integer in the inclusive u32 range [0, 2^32 - 1].
pub fn is_u32(n: f64) -> bool {
	crate::js::number::is_integer(n) && (0.0..=U32_MAX).contains(&n)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn accepts_integers_from_0_through_2_32_minus_1() {
		assert!(is_u32(0.0));
		assert!(is_u32(1.0));
		assert!(is_u32(4_294_967_295.0));
	}

	#[test]
	fn rejects_negatives_fractions_and_values_above_2_32_minus_1() {
		assert!(!is_u32(-1.0));
		assert!(!is_u32(1.5));
		assert!(!is_u32(4_294_967_296.0));
		assert!(!is_u32(f64::INFINITY));
		assert!(!is_u32(f64::NAN));
	}
}
