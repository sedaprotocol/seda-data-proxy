//! Node/JS semantics the SDK depends on (`Buffer.from(str, enc)`, `BigInt(str)`, `String(value)`).

use serde_json::Value;

/// `Buffer.from(str, "base64")` (Node's lenient decoder): accepts the standard and URL-safe alphabets,
/// skips any other character, stops at the first `=`, and drops trailing partial bits.
pub fn base64_decode_lenient(input: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    // Two-byte JS strings are decoded per UTF-16 unit truncated to its low byte.
    for unit in input.encode_utf16() {
        let c = (unit & 0xFF) as u8;
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => continue,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}

/// `Buffer.from(str, "hex")`: decodes pairs until the first invalid pair; a trailing odd nibble is dropped.
pub fn hex_decode_lenient(input: &str) -> Vec<u8> {
    fn nibble(c: u8) -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        match (nibble(pair[0]), nibble(pair[1])) {
            (Some(hi), Some(lo)) => out.push((hi << 4) | lo),
            _ => break,
        }
    }
    out
}

/// ECMAScript `WhiteSpace` + `LineTerminator` (what `String.prototype.trim` and `StringToBigInt` strip).
pub fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'
            | '\u{000A}'
            | '\u{000B}'
            | '\u{000C}'
            | '\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

/// Arbitrary precision integer as produced by `BigInt(...)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsBigInt {
    negative: bool,
    /// Little-endian base 1e9 limbs, no trailing zero limbs.
    limbs: Vec<u32>,
}

const LIMB_BASE: u64 = 1_000_000_000;

impl JsBigInt {
    fn zero() -> Self {
        JsBigInt { negative: false, limbs: Vec::new() }
    }

    pub fn from_i128(v: i128) -> Self {
        let mut m = v.unsigned_abs();
        let mut limbs = Vec::new();
        while m > 0 {
            limbs.push((m % LIMB_BASE as u128) as u32);
            m /= LIMB_BASE as u128;
        }
        JsBigInt { negative: v < 0, limbs }
    }

    fn mul_add(&mut self, mul: u32, add: u32) {
        let mut carry = add as u64;
        for limb in self.limbs.iter_mut() {
            let v = *limb as u64 * mul as u64 + carry;
            *limb = (v % LIMB_BASE) as u32;
            carry = v / LIMB_BASE;
        }
        while carry > 0 {
            self.limbs.push((carry % LIMB_BASE) as u32);
            carry /= LIMB_BASE;
        }
    }

    fn magnitude_u128(&self) -> Option<u128> {
        let mut v: u128 = 0;
        for limb in self.limbs.iter().rev() {
            v = v.checked_mul(LIMB_BASE as u128)?.checked_add(*limb as u128)?;
        }
        Some(v)
    }

    pub fn to_u64(&self) -> Option<u64> {
        if self.negative {
            return None;
        }
        self.magnitude_u128().and_then(|v| u64::try_from(v).ok())
    }

    /// Saturates outside the `i128` range.
    pub fn to_i128_saturating(&self) -> i128 {
        match self.magnitude_u128().and_then(|m| i128::try_from(m).ok()) {
            Some(m) if self.negative => -m,
            Some(m) => m,
            None if self.negative => i128::MIN,
            None => i128::MAX,
        }
    }

    /// `|self| > 2 ** 32`
    fn magnitude_exceeds_2_pow_32(&self) -> bool {
        self.magnitude_u128().is_none_or(|m| m > 1u128 << 32)
    }
}

impl std::fmt::Display for JsBigInt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.limbs.is_empty() {
            return f.write_str("0");
        }
        if self.negative {
            f.write_str("-")?;
        }
        let mut iter = self.limbs.iter().rev();
        if let Some(first) = iter.next() {
            write!(f, "{first}")?;
        }
        for limb in iter {
            write!(f, "{limb:09}")?;
        }
        Ok(())
    }
}

/// `BigInt(string)` (ECMAScript `StringToBigInt`). The error is the thrown `SyntaxError` stringified as
/// V8 formats it.
pub fn parse_bigint(input: &str) -> Result<JsBigInt, String> {
    let syntax_error = || format!("SyntaxError: Cannot convert {input} to a BigInt");
    let s = input.trim_matches(is_js_whitespace);
    if s.is_empty() {
        return Ok(JsBigInt::zero());
    }

    let (radix, digits, negative) = if let Some(rest) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        (16, rest, false)
    } else if let Some(rest) = s.strip_prefix("0o").or_else(|| s.strip_prefix("0O")) {
        (8, rest, false)
    } else if let Some(rest) = s.strip_prefix("0b").or_else(|| s.strip_prefix("0B")) {
        (2, rest, false)
    } else if let Some(rest) = s.strip_prefix('-') {
        (10, rest, true)
    } else if let Some(rest) = s.strip_prefix('+') {
        (10, rest, false)
    } else {
        (10, s, false)
    };

    if digits.is_empty() {
        return Err(syntax_error());
    }

    let mut value = JsBigInt::zero();
    for c in digits.chars() {
        let d = c.to_digit(radix).ok_or_else(syntax_error)?;
        value.mul_add(radix, d);
    }
    value.negative = negative && !value.limbs.is_empty();
    Ok(value)
}

/// Node's `addNumericalSeparator` (used in `ERR_OUT_OF_RANGE` messages).
fn add_numerical_separator(val: &str) -> String {
    let bytes = val.as_bytes();
    let start = usize::from(bytes.first() == Some(&b'-'));
    let mut res = String::new();
    let mut i = val.len();
    while i >= start + 4 {
        res = format!("_{}{}", &val[i - 3..i], res);
        i -= 3;
    }
    format!("{}{}", &val[..i], res)
}

/// `buf.writeBigUInt64BE(value)` range check; the error is the thrown `RangeError` stringified.
pub fn bigint_to_u64_be(value: &JsBigInt) -> Result<[u8; 8], String> {
    match value.to_u64() {
        Some(v) => Ok(v.to_be_bytes()),
        None => {
            let mut received = value.to_string();
            if value.magnitude_exceeds_2_pow_32() {
                received = add_numerical_separator(&received);
            }
            Err(format!(
                "RangeError [ERR_OUT_OF_RANGE]: The value of \"value\" is out of range. It must be >= 0n and < 2n ** 64n. Received {received}n"
            ))
        }
    }
}

/// `Number.prototype.toString()` / `String(number)`.
pub fn number_to_string(v: f64) -> String {
    if v.is_nan() {
        return "NaN".into();
    }
    if v == 0.0 {
        return "0".into();
    }
    if v.is_infinite() {
        return if v > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    let sign = if v < 0.0 { "-" } else { "" };
    let sci = format!("{:e}", v.abs());
    let (mantissa, exp) = sci.split_once('e').expect("`{:e}` always contains an exponent");
    let exp: i32 = exp.parse().expect("valid exponent");
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let k = digits.len() as i32;
    let n = exp + 1;
    let body = if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let e = n - 1;
        let e_sign = if e < 0 { '-' } else { '+' };
        if k == 1 {
            format!("{digits}e{e_sign}{}", e.abs())
        } else {
            format!("{}.{}e{e_sign}{}", &digits[..1], &digits[1..], e.abs())
        }
    };
    format!("{sign}{body}")
}

/// JSON-parsed number as the JS `number` it would be.
pub fn json_number_to_f64(n: &serde_json::Number) -> f64 {
    n.as_f64().unwrap_or(f64::NAN)
}

/// `String(value)` / `${value}` for a JSON-parsed value (`None` = `undefined`).
pub fn value_to_js_string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => number_to_string(json_number_to_f64(n)),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => value_to_js_string(Some(other)),
            })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

/// JS truthiness of a JSON-parsed value (`None` = `undefined`).
pub fn is_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => {
            let f = json_number_to_f64(n);
            f != 0.0 && !f.is_nan()
        }
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(_)) | Some(Value::Object(_)) => true,
    }
}

/// `value[key]` on a JSON-parsed value. Errors like JS for `null` (`undefined` never reaches here).
pub fn get_property<'a>(value: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    match value {
        Value::Null => Err(format!("TypeError: Cannot read properties of null (reading '{key}')")),
        Value::Object(map) => Ok(map.get(key)),
        _ => Ok(None),
    }
}

/// `BigInt(value)` for a JSON-parsed value (`None` = `undefined`); the error is the thrown error stringified.
pub fn value_to_bigint(value: Option<&Value>) -> Result<JsBigInt, String> {
    match value {
        None => Err("TypeError: Cannot convert undefined to a BigInt".into()),
        Some(Value::Null) => Err("TypeError: Cannot convert null to a BigInt".into()),
        Some(Value::Bool(b)) => Ok(JsBigInt::from_i128(i128::from(*b))),
        Some(Value::Number(n)) => {
            if let Some(i) = n.as_i64() {
                if i.unsigned_abs() <= (1u64 << 53) {
                    return Ok(JsBigInt::from_i128(i as i128));
                }
            }
            let f = json_number_to_f64(n);
            if !f.is_finite() || f.fract() != 0.0 {
                return Err(format!(
                    "RangeError: The number {} cannot be converted to a BigInt because it is not an integer",
                    number_to_string(f)
                ));
            }
            // Integral f64: every value is exactly representable as a decimal integer.
            parse_bigint(&format!("{f:.0}"))
        }
        Some(other) => parse_bigint(&value_to_js_string(Some(other))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_node_buffer() {
        let cases = [
            ("YWJj!ZGVm", "616263646566"),
            ("YW=Jj", "61"),
            ("YWJjZA", "61626364"),
            ("YWJjZ", "616263"),
            ("YWJj ZGVm", "616263646566"),
            ("YWJj\nZGVm", "616263646566"),
            ("YW-_", "616fbf"),
            ("YWJj====ZGVm", "616263"),
            ("Y", ""),
            ("YWJjZA==ZGVm", "61626364"),
            ("=YWJj", ""),
            ("YW Jj ZA", "61626364"),
        ];
        for (input, expected) in cases {
            assert_eq!(hex::encode(base64_decode_lenient(input)), expected, "{input:?}");
        }
    }

    #[test]
    fn hex_matches_node_buffer() {
        let cases = [
            ("0g11", ""),
            ("abc", "ab"),
            ("zz00", ""),
            ("0102zz03", "0102"),
            ("", ""),
            ("ABcd", "abcd"),
        ];
        for (input, expected) in cases {
            assert_eq!(hex::encode(hex_decode_lenient(input)), expected, "{input:?}");
        }
    }

    #[test]
    fn bigint_parsing() {
        let ok = [
            ("", "0"),
            (" 12 ", "12"),
            ("0x1f", "31"),
            ("+5", "5"),
            ("-5", "-5"),
            ("-0", "0"),
            (" \u{a0} 7\u{feff}", "7"),
            ("0b101", "5"),
            ("0o17", "15"),
            ("0X1F", "31"),
            ("00012", "12"),
            ("123456789012345678901234567890", "123456789012345678901234567890"),
            ("0x1ffffffffffffffff", "36893488147419103231"),
        ];
        for (input, expected) in ok {
            assert_eq!(parse_bigint(input).unwrap().to_string(), expected, "{input:?}");
        }
        for input in ["-0x1", "1.5", "1e3", "abc", "- 5", "1_000", "0x", "-", "+", "Infinity"] {
            assert_eq!(
                parse_bigint(input).unwrap_err(),
                format!("SyntaxError: Cannot convert {input} to a BigInt")
            );
        }
    }

    #[test]
    fn write_big_uint64_be_range_errors() {
        let err = |s: &str| bigint_to_u64_be(&parse_bigint(s).unwrap()).unwrap_err();
        let prefix = "RangeError [ERR_OUT_OF_RANGE]: The value of \"value\" is out of range. It must be >= 0n and < 2n ** 64n. Received ";
        assert_eq!(err("-1"), format!("{prefix}-1n"));
        assert_eq!(err("-5"), format!("{prefix}-5n"));
        assert_eq!(err("18446744073709551616"), format!("{prefix}18_446_744_073_709_551_616n"));
        assert_eq!(
            err("123456789012345678901234567890"),
            format!("{prefix}123_456_789_012_345_678_901_234_567_890n")
        );
        assert_eq!(err("-4294967297"), format!("{prefix}-4_294_967_297n"));
        assert_eq!(
            bigint_to_u64_be(&parse_bigint("18446744073709551615").unwrap()).unwrap(),
            [0xff; 8]
        );
    }

    #[test]
    fn number_formatting() {
        let cases = [
            (1.0, "1"),
            (-1.5, "-1.5"),
            (1e21, "1e+21"),
            (1.5e-7, "1.5e-7"),
            (0.000001, "0.000001"),
            (123456789012345680000.0, "123456789012345680000"),
            (f64::NAN, "NaN"),
            (-0.0, "0"),
        ];
        for (v, expected) in cases {
            assert_eq!(number_to_string(v), expected);
        }
    }

    #[test]
    fn bigint_from_json_values() {
        use serde_json::json;
        let ok = |v: Value| value_to_bigint(Some(&v)).unwrap().to_i128_saturating();
        assert_eq!(ok(json!(123)), 123);
        assert_eq!(ok(json!("456")), 456);
        assert_eq!(ok(json!(true)), 1);
        assert_eq!(ok(json!([7])), 7);
        assert_eq!(ok(json!([])), 0);
        assert_eq!(ok(json!(9007199254740993u64)), 9007199254740992);
        assert_eq!(value_to_bigint(None).unwrap_err(), "TypeError: Cannot convert undefined to a BigInt");
        assert_eq!(
            value_to_bigint(Some(&json!(1.5))).unwrap_err(),
            "RangeError: The number 1.5 cannot be converted to a BigInt because it is not an integer"
        );
        assert_eq!(
            value_to_bigint(Some(&json!({}))).unwrap_err(),
            "SyntaxError: Cannot convert [object Object] to a BigInt"
        );
    }
}
