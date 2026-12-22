//! `StatusContext`: request/error counters and uptime for the status endpoints.

use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{DateTime, Datelike, Local, Months};

use crate::config::config_parser::SedaFastConfig;
use crate::js::json::{Object, Value};

pub struct StatusContext {
	pub started_at: DateTime<Local>,
	requests: AtomicU64,
	errors: AtomicU64,
	public_key: String,
	fast_config: Option<SedaFastConfig>,
}

/// date-fns `intervalToDuration`: calendar years and months, then days,
/// hours, minutes and seconds (truncated).
pub fn interval_to_duration(start: DateTime<Local>, end: DateTime<Local>) -> [i64; 6] {
	if end <= start {
		return [0; 6];
	}
	let add_months = |date: DateTime<Local>, months: u32| date.checked_add_months(Months::new(months));
	let mut years = i64::from(end.year() - start.year()).max(0);
	while years > 0 && add_months(start, (years * 12) as u32).is_none_or(|date| date > end) {
		years -= 1;
	}
	let cursor = add_months(start, (years * 12) as u32).unwrap_or(start);
	let mut months = 11;
	while months > 0 && add_months(cursor, months).is_none_or(|date| date > end) {
		months -= 1;
	}
	let cursor = add_months(cursor, months).unwrap_or(cursor);
	let remaining = (end - cursor).num_seconds();
	[
		years,
		i64::from(months),
		remaining / 86_400,
		remaining % 86_400 / 3_600,
		remaining % 3_600 / 60,
		remaining % 60,
	]
}

/// date-fns `formatISODuration`.
pub fn format_iso_duration(duration: [i64; 6]) -> String {
	let [years, months, days, hours, minutes, seconds] = duration;
	format!("P{years}Y{months}M{days}DT{hours}H{minutes}M{seconds}S")
}

impl StatusContext {
	pub fn new(public_key: String, fast_config: Option<SedaFastConfig>) -> Self {
		StatusContext {
			started_at: Local::now(),
			requests: AtomicU64::new(0),
			errors: AtomicU64::new(0),
			public_key,
			fast_config,
		}
	}

	pub fn increment_requests(&self) {
		self.requests.fetch_add(1, Ordering::Relaxed);
	}

	pub fn increment_errors(&self) {
		self.errors.fetch_add(1, Ordering::Relaxed);
	}

	pub fn requests(&self) -> u64 {
		self.requests.load(Ordering::Relaxed)
	}

	pub fn errors(&self) -> u64 {
		self.errors.load(Ordering::Relaxed)
	}

	pub fn public_key(&self) -> &str {
		&self.public_key
	}

	/// `fastConfig ?? { enable: false, allowedClients: [] }` as JSON.
	pub fn fast_config(&self) -> Value {
		let mut object = Object::new();
		match &self.fast_config {
			Some(fast) => {
				object.insert("enable", Value::Bool(fast.enable));
				object.insert(
					"allowedClients",
					Value::array(fast.allowed_clients.iter().map(|c| Value::from(c.as_str())).collect()),
				);
				if let Some(max_age) = fast.max_proof_age_ms {
					object.insert("maxProofAgeMs", Value::Number(max_age));
				}
			}
			None => {
				object.insert("enable", Value::Bool(false));
				object.insert("allowedClients", Value::array(Vec::new()));
			}
		}
		Value::object(object)
	}

	pub fn metrics(&self) -> Value {
		let mut object = Object::new();
		object.insert(
			"uptime",
			Value::from(format_iso_duration(interval_to_duration(self.started_at, Local::now()))),
		);
		object.insert("requests", Value::Number(self.requests() as f64));
		object.insert("errors", Value::Number(self.errors() as f64));
		Value::object(object)
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use chrono::{Duration, TimeZone};

	#[test]
	fn formats_uptime_like_date_fns() {
		let start = Local.with_ymd_and_hms(2024, 1, 31, 10, 0, 0).unwrap();
		assert_eq!(format_iso_duration(interval_to_duration(start, start + Duration::seconds(7))), "P0Y0M0DT0H0M7S");
		assert_eq!(
			format_iso_duration(interval_to_duration(start, start + Duration::seconds(90_061))),
			"P0Y0M1DT1H1M1S"
		);
		let later = Local.with_ymd_and_hms(2025, 3, 2, 11, 0, 5).unwrap();
		assert_eq!(format_iso_duration(interval_to_duration(start, later)), "P1Y1M2DT1H0M5S");
	}
}
