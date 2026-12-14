//! Effect's `Duration` and `Duration.decodeUnknown`, as used by config fields.
//!
//! Numbers are milliseconds; strings follow
//! `^(-?\d+(?:\.\d+)?)\s+(nanos?|micros?|millis?|seconds?|minutes?|hours?|days?|weeks?)$`.
//! Non-positive and NaN values collapse to zero, non-integer millisecond
//! amounts are stored as nanoseconds.

use super::json::{Object, Value};
use super::number::{is_js_whitespace, string_to_number};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Duration {
	Millis(f64),
	Nanos(u128),
	Infinity,
}

impl Duration {
	pub const ZERO: Duration = Duration::Millis(0.0);
	pub const INFINITY: Duration = Duration::Infinity;

	/// Effect's internal `make(number)`.
	pub fn millis(millis: f64) -> Duration {
		if millis.is_nan() || millis <= 0.0 {
			Duration::ZERO
		} else if !millis.is_finite() {
			Duration::Infinity
		} else if millis.fract() != 0.0 {
			Duration::Nanos((millis * 1_000_000.0).round() as u128)
		} else {
			Duration::Millis(millis)
		}
	}

	pub fn seconds(seconds: f64) -> Duration {
		Duration::millis(seconds * 1000.0)
	}

	pub fn minutes(minutes: f64) -> Duration {
		Duration::millis(minutes * 60_000.0)
	}

	pub fn hours(hours: f64) -> Duration {
		Duration::millis(hours * 3_600_000.0)
	}

	pub fn days(days: f64) -> Duration {
		Duration::millis(days * 86_400_000.0)
	}

	pub fn weeks(weeks: f64) -> Duration {
		Duration::millis(weeks * 604_800_000.0)
	}

	/// `make(bigint)`: non-positive collapses to zero.
	fn nanos_signed(negative: bool, nanos: u128) -> Duration {
		if negative || nanos == 0 {
			Duration::ZERO
		} else {
			Duration::Nanos(nanos)
		}
	}

	/// `Duration.decodeUnknown`: `None` where `Duration.decode` throws.
	pub fn decode_unknown(input: &Value) -> Option<Duration> {
		match input {
			Value::Number(n) => Some(Duration::millis(*n)),
			Value::String(s) => Duration::decode_str(&s.to_lossy()),
			Value::Array(items) if items.len() == 2 && items.iter().all(|item| matches!(item, Value::Number(_))) => {
				let seconds = items[0].as_f64().unwrap_or(0.0);
				let nanos = items[1].as_f64().unwrap_or(0.0);
				if seconds == f64::NEG_INFINITY || nanos == f64::NEG_INFINITY || seconds.is_nan() || nanos.is_nan() {
					return Some(Duration::ZERO);
				}
				if seconds == f64::INFINITY || nanos == f64::INFINITY {
					return Some(Duration::Infinity);
				}
				let total = (seconds * 1_000_000_000.0).round() + nanos.round();
				Some(Duration::nanos_signed(total < 0.0, total.abs() as u128))
			}
			_ => None,
		}
	}

	/// The string branch of `Duration.decode`.
	pub fn decode_str(input: &str) -> Option<Duration> {
		let (value_str, unit) = split_duration(input)?;
		match unit {
			"nano" | "nanos" => parse_big_int(value_str).map(|(negative, n)| Duration::nanos_signed(negative, n)),
			"micro" | "micros" => {
				parse_big_int(value_str).map(|(negative, n)| Duration::nanos_signed(negative, n.saturating_mul(1000)))
			}
			_ => {
				let value = string_to_number(value_str);
				Some(match unit {
					"milli" | "millis" => Duration::millis(value),
					"second" | "seconds" => Duration::seconds(value),
					"minute" | "minutes" => Duration::minutes(value),
					"hour" | "hours" => Duration::hours(value),
					"day" | "days" => Duration::days(value),
					"week" | "weeks" => Duration::weeks(value),
					_ => return None,
				})
			}
		}
	}

	/// `Duration.toMillis` (infinity → `f64::INFINITY`).
	pub fn to_millis(&self) -> f64 {
		match self {
			Duration::Millis(millis) => *millis,
			Duration::Nanos(nanos) => *nanos as f64 / 1_000_000.0,
			Duration::Infinity => f64::INFINITY,
		}
	}

	pub fn is_finite(&self) -> bool {
		!matches!(self, Duration::Infinity)
	}

	pub fn is_zero(&self) -> bool {
		match self {
			Duration::Millis(millis) => *millis == 0.0,
			Duration::Nanos(nanos) => *nanos == 0,
			Duration::Infinity => false,
		}
	}

	/// Saturating conversion; infinity maps to `std::time::Duration::MAX`.
	pub fn to_std(&self) -> std::time::Duration {
		match self {
			Duration::Millis(millis) => {
				let secs = millis / 1000.0;
				std::time::Duration::try_from_secs_f64(secs).unwrap_or(std::time::Duration::MAX)
			}
			Duration::Nanos(nanos) => {
				let secs = nanos / 1_000_000_000;
				let sub = (nanos % 1_000_000_000) as u32;
				match u64::try_from(secs) {
					Ok(secs) => std::time::Duration::new(secs, sub),
					Err(_) => std::time::Duration::MAX,
				}
			}
			Duration::Infinity => std::time::Duration::MAX,
		}
	}

	/// `Duration.toHrTime`.
	pub fn to_hr_time(&self) -> (f64, f64) {
		match self {
			Duration::Infinity => (f64::INFINITY, 0.0),
			Duration::Nanos(nanos) => ((nanos / 1_000_000_000) as f64, (nanos % 1_000_000_000) as f64),
			Duration::Millis(millis) => ((millis / 1000.0).floor(), (millis % 1000.0 * 1_000_000.0).round()),
		}
	}

	/// `JSON.stringify(duration)` shape (Effect's `toJSON`).
	pub fn to_json(&self) -> Value {
		let mut object = Object::new();
		object.insert("_id", Value::from("Duration"));
		match self {
			Duration::Millis(millis) => {
				object.insert("_tag", Value::from("Millis"));
				object.insert("millis", Value::Number(*millis));
			}
			Duration::Nanos(_) => {
				let (secs, nanos) = self.to_hr_time();
				object.insert("_tag", Value::from("Nanos"));
				object.insert("hrtime", Value::array(vec![Value::Number(secs), Value::Number(nanos)]));
			}
			Duration::Infinity => {
				object.insert("_tag", Value::from("Infinity"));
			}
		}
		Value::object(object)
	}

	/// Inverse of [`Duration::to_json`].
	pub fn from_json(value: &Value) -> Option<Duration> {
		if value.get("_id")?.as_str()? != "Duration" {
			return None;
		}
		match value.get("_tag")?.as_str()? {
			"Millis" => Some(Duration::Millis(value.get("millis")?.as_f64()?)),
			"Nanos" => {
				let hrtime = value.get("hrtime")?.as_array()?;
				let secs = hrtime.first()?.as_f64()? as u128;
				let nanos = hrtime.get(1)?.as_f64()? as u128;
				Some(Duration::Nanos(secs * 1_000_000_000 + nanos))
			}
			"Infinity" => Some(Duration::Infinity),
			_ => None,
		}
	}
}

/// Matches `DURATION_REGEX`, returning the numeric part and the unit.
fn split_duration(input: &str) -> Option<(&str, &str)> {
	let bytes = input.as_bytes();
	let mut i = 0;
	if bytes.first() == Some(&b'-') {
		i += 1;
	}
	let int_start = i;
	while i < bytes.len() && bytes[i].is_ascii_digit() {
		i += 1;
	}
	if i == int_start {
		return None;
	}
	if i < bytes.len() && bytes[i] == b'.' {
		let frac_start = i + 1;
		let mut j = frac_start;
		while j < bytes.len() && bytes[j].is_ascii_digit() {
			j += 1;
		}
		if j > frac_start {
			i = j;
		}
	}
	let value = &input[..i];
	let rest = &input[i..];
	let unit = rest.trim_start_matches(is_js_whitespace);
	if unit.len() == rest.len() {
		return None;
	}
	const UNITS: [&str; 16] = [
		"nano", "nanos", "micro", "micros", "milli", "millis", "second", "seconds", "minute", "minutes", "hour", "hours",
		"day", "days", "week", "weeks",
	];
	UNITS.iter().find(|candidate| **candidate == unit).map(|unit| (value, *unit))
}

/// `BigInt(string)` for the decimal integers the duration regex admits.
/// Fractions make `BigInt` throw.
fn parse_big_int(value: &str) -> Option<(bool, u128)> {
	let (negative, digits) = match value.strip_prefix('-') {
		Some(rest) => (true, rest),
		None => (false, value),
	};
	if digits.contains('.') {
		return None;
	}
	let mut n: u128 = 0;
	for b in digits.bytes() {
		n = n.saturating_mul(10).saturating_add((b - b'0') as u128);
	}
	Some((negative, n))
}

#[cfg(test)]
mod tests {
	use super::*;

	fn decode(s: &str) -> Option<Duration> {
		Duration::decode_unknown(&Value::from(s))
	}

	#[test]
	fn decodes_strings() {
		assert_eq!(decode("1 hour").unwrap().to_millis(), 3_600_000.0);
		assert_eq!(decode("500 millis").unwrap(), Duration::Millis(500.0));
		assert_eq!(decode("1.5 seconds").unwrap(), Duration::Millis(1500.0));
		assert_eq!(decode("2 minutes").unwrap().to_millis(), 120_000.0);
		assert_eq!(decode("30 seconds").unwrap().to_millis(), 30_000.0);
		assert_eq!(decode("1 week").unwrap().to_millis(), 604_800_000.0);
		assert_eq!(decode("2 days").unwrap().to_millis(), 172_800_000.0);
		assert_eq!(decode("5 nanos").unwrap(), Duration::Nanos(5));
		assert_eq!(decode("3 micros").unwrap(), Duration::Nanos(3000));
		assert_eq!(decode("1.5 millis").unwrap(), Duration::Nanos(1_500_000));
		assert_eq!(decode("1   second").unwrap().to_millis(), 1000.0);
	}

	#[test]
	fn rejects_invalid_strings() {
		assert_eq!(decode("infinity"), None);
		assert_eq!(decode("1hour"), None);
		assert_eq!(decode("1 hour "), None);
		assert_eq!(decode(" 1 hour"), None);
		assert_eq!(decode("1 fortnight"), None);
		assert_eq!(decode("1.5 nanos"), None);
		assert_eq!(decode(".5 seconds"), None);
		assert_eq!(decode("1. seconds"), None);
		assert_eq!(decode(""), None);
		assert_eq!(Duration::decode_unknown(&Value::Bool(true)), None);
		assert_eq!(Duration::decode_unknown(&Value::Null), None);
	}

	#[test]
	fn numbers_are_millis_and_non_positive_is_zero() {
		assert_eq!(Duration::decode_unknown(&Value::Number(250.0)).unwrap(), Duration::Millis(250.0));
		assert_eq!(Duration::decode_unknown(&Value::Number(-5.0)).unwrap(), Duration::ZERO);
		assert_eq!(Duration::decode_unknown(&Value::Number(f64::NAN)).unwrap(), Duration::ZERO);
		assert_eq!(Duration::decode_unknown(&Value::Number(f64::INFINITY)).unwrap(), Duration::Infinity);
		assert_eq!(decode("-5 seconds").unwrap(), Duration::ZERO);
		assert_eq!(decode("-5 nanos").unwrap(), Duration::ZERO);
		assert_eq!(decode("0 hours").unwrap(), Duration::ZERO);
	}

	#[test]
	fn conversions() {
		assert_eq!(Duration::Infinity.to_millis(), f64::INFINITY);
		assert_eq!(Duration::Infinity.to_std(), std::time::Duration::MAX);
		assert_eq!(Duration::Millis(1500.0).to_std(), std::time::Duration::from_millis(1500));
		assert_eq!(Duration::Nanos(1_500_000).to_std(), std::time::Duration::from_micros(1500));
		assert_eq!(Duration::Nanos(1_500_000).to_millis(), 1.5);
		assert_eq!(Duration::Millis(1e300).to_std(), std::time::Duration::MAX);
	}

	#[test]
	fn json_round_trip() {
		for duration in [Duration::Millis(3_600_000.0), Duration::Nanos(1_500_000), Duration::Infinity] {
			assert_eq!(Duration::from_json(&duration.to_json()), Some(duration));
		}
		assert_eq!(
			super::super::json::stringify(&Duration::Nanos(1_500_000).to_json()),
			r#"{"_id":"Duration","_tag":"Nanos","hrtime":[0,1500000]}"#
		);
	}
}
