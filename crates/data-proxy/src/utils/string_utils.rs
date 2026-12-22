/// `input.charAt(0).toUpperCase() + input.slice(1)`.
pub fn first_letter_to_upper_case(input: &str) -> String {
	let mut chars = input.chars();
	match chars.next() {
		// `charAt(0)` of an astral character is a lone surrogate, which `toUpperCase` keeps.
		Some(first) if first.len_utf16() == 1 => first.to_uppercase().chain(chars).collect(),
		_ => input.to_string(),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn uppercases_the_first_letter() {
		assert_eq!(first_letter_to_upper_case("info"), "Info");
		assert_eq!(first_letter_to_upper_case("Info"), "Info");
		assert_eq!(first_letter_to_upper_case(""), "");
		assert_eq!(first_letter_to_upper_case("ßa"), "SSa");
	}
}
