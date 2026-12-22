//! JavaScript number semantics.

/// `Number.prototype.toString()` / `String(n)`.
pub fn number_to_string(n: f64) -> String {
	if n.is_nan() {
		return "NaN".to_string();
	}
	if n.is_infinite() {
		return if n > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
	}
	if n == 0.0 {
		return "0".to_string();
	}
	if n.fract() == 0.0 && n.abs() < 1e15 {
		return format!("{}", n as i64);
	}
	let mut buffer = ryu_js::Buffer::new();
	buffer.format_finite(n).to_string()
}

/// True if `key` is a canonical array index (`0` .. `2^32 - 2`), which JS
/// orders before other property keys.
#[inline]
pub fn is_array_index(key: &str) -> Option<u32> {
	let bytes = key.as_bytes();
	if bytes.is_empty() || bytes.len() > 10 {
		return None;
	}
	if bytes[0] == b'0' {
		return if bytes.len() == 1 { Some(0) } else { None };
	}
	let mut value: u64 = 0;
	for &b in bytes {
		if !b.is_ascii_digit() {
			return None;
		}
		value = value * 10 + (b - b'0') as u64;
	}
	if value <= 4_294_967_294 {
		Some(value as u32)
	} else {
		None
	}
}

/// JS `WhiteSpace` and `LineTerminator` code points, as stripped by
/// `String.prototype.trim` and `ToNumber`.
pub fn is_js_whitespace(c: char) -> bool {
	matches!(
		c,
		'\u{9}' | '\u{a}' | '\u{b}' | '\u{c}' | '\u{d}' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
			..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
	)
}

/// `String.prototype.trim`.
pub fn js_trim(s: &str) -> &str {
	s.trim_matches(is_js_whitespace)
}

/// `Number(string)` (ECMAScript `StringToNumber`).
pub fn string_to_number(s: &str) -> f64 {
	let trimmed = js_trim(s);
	if trimmed.is_empty() {
		return 0.0;
	}
	let bytes = trimmed.as_bytes();
	if bytes.len() > 2 && bytes[0] == b'0' {
		let radix = match bytes[1] {
			b'x' | b'X' => Some(16),
			b'o' | b'O' => Some(8),
			b'b' | b'B' => Some(2),
			_ => None,
		};
		if let Some(radix) = radix {
			return parse_radix_digits(&trimmed[2..], radix).unwrap_or(f64::NAN);
		}
	}
	match trimmed {
		"Infinity" | "+Infinity" => return f64::INFINITY,
		"-Infinity" => return f64::NEG_INFINITY,
		_ => {}
	}
	if !is_str_decimal_literal(trimmed) {
		return f64::NAN;
	}
	let normalized = trimmed.strip_prefix('+').unwrap_or(trimmed);
	// Rust does not accept "5." or ".5" forms with exponent in all cases; normalise.
	parse_decimal(normalized)
}

fn parse_decimal(s: &str) -> f64 {
	if let Ok(n) = s.parse::<f64>() {
		return n;
	}
	// Handle "5." or "-5.e3" style input that Rust's parser rejects.
	let fixed = s.replacen(".e", ".0e", 1).replacen(".E", ".0E", 1);
	let fixed = if fixed.ends_with('.') { format!("{fixed}0") } else { fixed };
	fixed.parse::<f64>().unwrap_or(f64::NAN)
}

fn parse_radix_digits(digits: &str, radix: u32) -> Option<f64> {
	if digits.is_empty() {
		return None;
	}
	let mut value = 0f64;
	for c in digits.chars() {
		let d = c.to_digit(radix)?;
		value = value * radix as f64 + d as f64;
	}
	Some(value)
}

/// `StrUnsignedDecimalLiteral` with optional sign: digits, optional fraction,
/// optional exponent, at least one digit in the mantissa.
fn is_str_decimal_literal(s: &str) -> bool {
	let bytes = s.as_bytes();
	let mut i = 0;
	if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
		i += 1;
	}
	let mut mantissa_digits = 0;
	while i < bytes.len() && bytes[i].is_ascii_digit() {
		i += 1;
		mantissa_digits += 1;
	}
	if i < bytes.len() && bytes[i] == b'.' {
		i += 1;
		while i < bytes.len() && bytes[i].is_ascii_digit() {
			i += 1;
			mantissa_digits += 1;
		}
	}
	if mantissa_digits == 0 {
		return false;
	}
	if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
		i += 1;
		if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
			i += 1;
		}
		let mut exponent_digits = 0;
		while i < bytes.len() && bytes[i].is_ascii_digit() {
			i += 1;
			exponent_digits += 1;
		}
		if exponent_digits == 0 {
			return false;
		}
	}
	i == bytes.len()
}

/// `Number.parseInt(string, radix)`.
pub fn parse_int(s: &str, radix: Option<u32>) -> f64 {
	let mut rest = s.trim_start_matches(is_js_whitespace);
	let mut sign = 1.0;
	if let Some(stripped) = rest.strip_prefix('-') {
		sign = -1.0;
		rest = stripped;
	} else if let Some(stripped) = rest.strip_prefix('+') {
		rest = stripped;
	}
	let mut radix = radix.unwrap_or(0);
	let mut strip_prefix = true;
	if radix != 0 {
		if !(2..=36).contains(&radix) {
			return f64::NAN;
		}
		if radix != 16 {
			strip_prefix = false;
		}
	} else {
		radix = 10;
	}
	if strip_prefix && (rest.starts_with("0x") || rest.starts_with("0X")) {
		rest = &rest[2..];
		radix = 16;
	}
	let end = rest.find(|c: char| c.to_digit(radix).is_none()).unwrap_or(rest.len());
	let digits = &rest[..end];
	if digits.is_empty() {
		return f64::NAN;
	}
	if radix == 10 {
		return sign * digits.parse::<f64>().unwrap_or(f64::NAN);
	}
	sign * parse_radix_digits(digits, radix).unwrap_or(f64::NAN)
}

/// `Number.isInteger`.
pub fn is_integer(n: f64) -> bool {
	n.is_finite() && n.trunc() == n
}

/// `Number.isSafeInteger`.
pub fn is_safe_integer(n: f64) -> bool {
	is_integer(n) && n.abs() <= 9_007_199_254_740_991.0
}

/// ECMAScript `ToInt32`.
pub fn to_int32(n: f64) -> i32 {
	to_uint32(n) as i32
}

/// ECMAScript `ToUint32`.
pub fn to_uint32(n: f64) -> u32 {
	if !n.is_finite() || n == 0.0 {
		return 0;
	}
	let int = n.trunc();
	let modulo = int.rem_euclid(4_294_967_296.0);
	modulo as u32
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn number_to_string_matches_js() {
		assert_eq!(number_to_string(-0.0), "0");
		assert_eq!(number_to_string(1e21), "1e+21");
		assert_eq!(number_to_string(1e-7), "1e-7");
		assert_eq!(number_to_string(123456789.123456789), "123456789.12345679");
		assert_eq!(number_to_string(12345678901234567890.0), "12345678901234567000");
		assert_eq!(number_to_string(0.000001), "0.000001");
		assert_eq!(number_to_string(-1250.0), "-1250");
		assert_eq!(number_to_string(18446744073709552000.0), "18446744073709552000");
	}

	#[test]
	fn string_to_number_matches_js() {
		assert_eq!(string_to_number(""), 0.0);
		assert_eq!(string_to_number("  12  "), 12.0);
		assert_eq!(string_to_number("0x1f"), 31.0);
		assert_eq!(string_to_number("1e3"), 1000.0);
		assert_eq!(string_to_number(".5"), 0.5);
		assert_eq!(string_to_number("5."), 5.0);
		assert!(string_to_number("1,2").is_nan());
		assert!(string_to_number("abc").is_nan());
		assert!(string_to_number("0x").is_nan());
		assert_eq!(string_to_number("-Infinity"), f64::NEG_INFINITY);
		assert!(string_to_number("infinity").is_nan());
		assert!(string_to_number("-0x10").is_nan());
	}

	#[test]
	fn parse_int_matches_js() {
		assert_eq!(parse_int("42px", Some(10)), 42.0);
		assert_eq!(parse_int("  -7", None), -7.0);
		assert_eq!(parse_int("0x1A", None), 26.0);
		assert!(parse_int("", Some(10)).is_nan());
		assert!(parse_int("abc", None).is_nan());
	}
}
