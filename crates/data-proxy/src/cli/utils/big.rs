//! The subset of `big.js` (with `Big.PE = 100000`) used by `cli/utils/big.ts`.

pub const SEDA_EXPONENT: i64 = 18;

const PE: i64 = 100_000;
const NE: i64 = -7;

/// A `Big`: sign, coefficient digits (no leading/trailing zeros) and exponent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Big {
	negative: bool,
	digits: Vec<u8>,
	exponent: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidNumber;

impl std::fmt::Display for InvalidNumber {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str("Error: [big.js] Invalid number")
	}
}

/// `/^-?(\d+(\.\d*)?|\.\d+)(e[+-]?\d+)?$/i`
fn is_numeric(n: &str) -> bool {
	let s = n.strip_prefix('-').unwrap_or(n);
	let (mantissa, exponent) = match s.find(['e', 'E']) {
		Some(i) => (&s[..i], Some(&s[i + 1..])),
		None => (s, None),
	};
	let mantissa_ok = match mantissa.split_once('.') {
		Some((int, frac)) => {
			int.bytes().all(|b| b.is_ascii_digit())
				&& frac.bytes().all(|b| b.is_ascii_digit())
				&& !(int.is_empty() && frac.is_empty())
		}
		None => !mantissa.is_empty() && mantissa.bytes().all(|b| b.is_ascii_digit()),
	};
	let exponent_ok = match exponent {
		None => true,
		Some(e) => {
			let digits = e.strip_prefix(['+', '-']).unwrap_or(e);
			!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
		}
	};
	mantissa_ok && exponent_ok
}

impl Big {
	/// `new Big(string)`
	pub fn parse(n: &str) -> Result<Big, InvalidNumber> {
		if !is_numeric(n) {
			return Err(InvalidNumber);
		}
		let (negative, n) = match n.strip_prefix('-') {
			Some(rest) => (true, rest),
			None => (false, n),
		};
		let (mantissa, mut e) = match n.find(['e', 'E']) {
			Some(i) => {
				let exp = &n[i + 1..];
				let value = exp.trim_start_matches('+').parse::<i64>().unwrap_or(if exp.starts_with('-') {
					i64::MIN / 4
				} else {
					i64::MAX / 4
				});
				(&n[..i], value)
			}
			None => (n, 0),
		};
		let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
		e += int.len() as i64;
		let all: Vec<u8> = int.bytes().chain(frac.bytes()).map(|b| b - b'0').collect();
		let leading = all.iter().take_while(|d| **d == 0).count();
		if leading == all.len() {
			return Ok(Big {
				negative,
				digits: vec![0],
				exponent: 0,
			});
		}
		let trailing = all.iter().rev().take_while(|d| **d == 0).count();
		let digits = all[leading..all.len() - trailing].to_vec();
		Ok(Big {
			negative,
			digits,
			exponent: e - leading as i64 - 1,
		})
	}

	fn is_zero(&self) -> bool {
		self.digits == [0]
	}

	/// `x.mul(new Big(10).pow(decimals))`
	pub fn mul_pow10(&self, decimals: i64) -> Big {
		if self.is_zero() {
			return self.clone();
		}
		Big {
			negative: self.negative,
			digits: self.digits.clone(),
			exponent: self.exponent + decimals,
		}
	}
}

impl std::fmt::Display for Big {
	/// `Big.prototype.toString`
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		let e = self.exponent;
		let mut s: String = self.digits.iter().map(|d| char::from(b'0' + d)).collect();
		let n = s.len() as i64;
		if e <= NE || e >= PE {
			let mut out = s[..1].to_string();
			if n > 1 {
				out.push('.');
				out.push_str(&s[1..]);
			}
			out.push_str(if e < 0 { "e" } else { "e+" });
			out.push_str(&e.to_string());
			s = out;
		} else if e < 0 {
			s = format!("0.{}{s}", "0".repeat((-e - 1) as usize));
		} else if e > 0 {
			let point = e + 1;
			if point > n {
				s.push_str(&"0".repeat((point - n) as usize));
			} else if point < n {
				s.insert(point as usize, '.');
			}
		} else if n > 1 {
			s.insert(1, '.');
		}
		if self.negative && !self.is_zero() {
			f.write_str("-")?;
		}
		f.write_str(&s)
	}
}

/// `sedaToAseda(amount)`
pub fn seda_to_aseda(amount: &str) -> Result<Big, InvalidNumber> {
	Ok(Big::parse(amount)?.mul_pow10(SEDA_EXPONENT))
}

#[cfg(test)]
mod tests {
	use super::*;

	fn aseda(s: &str) -> String {
		seda_to_aseda(s).map(|b| b.to_string()).unwrap_or_else(|e| e.to_string())
	}

	#[test]
	fn seda_to_aseda_matches_big_js() {
		assert_eq!(aseda("1"), "1000000000000000000");
		assert_eq!(aseda("0.5"), "500000000000000000");
		assert_eq!(aseda("10.25"), "10250000000000000000");
		assert_eq!(aseda(".1"), "100000000000000000");
		assert_eq!(aseda("1."), "1000000000000000000");
		assert_eq!(aseda("0.000000000000000001"), "1");
		assert_eq!(aseda("0.0000000000000000001"), "0.1");
		assert_eq!(aseda("0.0000000000000000000000001"), "1e-7");
		assert_eq!(aseda("0.000000000000000000000001"), "0.000001");
		assert_eq!(aseda("-2"), "-2000000000000000000");
		assert_eq!(aseda("-0"), "0");
		assert_eq!(aseda("000"), "0");
		assert_eq!(aseda("1e3"), "1000000000000000000000");
		assert_eq!(aseda("1E-18"), "1");
		assert_eq!(aseda("1e100000"), "1e+100018");
		assert_eq!(aseda("1.5e99982"), "1.5e+100000");
		for bad in ["", "abc", "1,5", "+1", " 1", "1e", ".", "-", "0x10", "1..2", "Infinity", "NaN"] {
			assert_eq!(aseda(bad), "Error: [big.js] Invalid number", "{bad:?}");
		}
	}
}
