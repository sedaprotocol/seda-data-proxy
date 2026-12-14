//! Config schemas (`config/*.ts`) and the config parser.
//!
//! Schemas validate and normalise the raw config [`Value`] exactly like the
//! valibot schemas do; typed structs are then read from the validated output.

pub mod binance_module_config;
pub mod bybit_module_config;
pub mod chainlink_streams_module_config;
pub mod config_parser;
pub mod dxfeed_module_config;
pub mod hydromancer_module_config;
pub mod lighter_module_config;
pub mod lo_tech_module_config;
pub mod module_config;
pub mod multi_endpoint_config;
pub mod okx_module_config;
pub mod pm_insights_module_config;
pub mod price_cache_ttl_config;
pub mod pyth_lazer_module_config;
pub mod route_config;
pub mod ticker_module_config;
pub mod upstream_module_config;
pub mod volmex_module_config;

use indexmap::IndexMap;

use crate::js::duration::Duration;
use crate::js::json::Value;
use crate::js::schema::{self, maybe_value, transform, Schema, Thrown};

/// `v.pipe(v.optional(v.union([v.number(), v.string()]), default), v.transform(decode or throw))`.
pub(crate) fn duration_field(default: &str, invalid_message: &'static str) -> Schema {
	schema::pipe(
		schema::optional_default(schema::union(vec![schema::number(), schema::string()]), default),
		vec![transform(move |value| decode_duration(value, invalid_message))],
	)
}

/// `Option.getOrThrowWith(Duration.decodeUnknown(value), () => new Error(message))`.
pub(crate) fn decode_duration(value: Option<Value>, invalid_message: &str) -> Result<Option<Value>, Thrown> {
	value
		.as_ref()
		.and_then(Duration::decode_unknown)
		.map(|duration| Some(duration.to_json()))
		.ok_or_else(|| Thrown(invalid_message.to_string()))
}

/// Reads fields from a validated schema output. Mismatches cannot happen
/// after validation; they fall back to empty values instead of panicking.
pub(crate) struct Fields<'a>(pub &'a Value);

impl<'a> Fields<'a> {
	pub fn value(&self, key: &str) -> Option<&'a Value> {
		self.0.get(key)
	}

	pub fn str(&self, key: &str) -> String {
		self.opt_str(key).unwrap_or_default()
	}

	pub fn opt_str(&self, key: &str) -> Option<String> {
		self.0.get(key).and_then(Value::as_str).map(str::to_string)
	}

	pub fn num(&self, key: &str) -> f64 {
		self.opt_num(key).unwrap_or(0.0)
	}

	pub fn opt_num(&self, key: &str) -> Option<f64> {
		self.0.get(key).and_then(Value::as_f64)
	}

	pub fn bool(&self, key: &str) -> bool {
		self.0.get(key).and_then(Value::as_bool).unwrap_or(false)
	}

	pub fn strs(&self, key: &str) -> Vec<String> {
		self.opt_strs(key).unwrap_or_default()
	}

	pub fn opt_strs(&self, key: &str) -> Option<Vec<String>> {
		self.0
			.get(key)
			.and_then(Value::as_array)
			.map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
	}

	pub fn duration(&self, key: &str) -> Duration {
		self.0.get(key).and_then(Duration::from_json).unwrap_or(Duration::ZERO)
	}

	/// A `maybe(v.string())` field.
	pub fn maybe_str(&self, key: &str) -> Option<String> {
		self.0.get(key).and_then(maybe_value).and_then(Value::as_str).map(str::to_string)
	}

	pub fn str_map(&self, key: &str) -> IndexMap<String, String> {
		self.0
			.get(key)
			.and_then(Value::as_object)
			.map(|object| {
				object
					.iter()
					.filter_map(|(k, v)| Some((k.to_lossy().into_owned(), v.as_str()?.to_string())))
					.collect()
			})
			.unwrap_or_default()
	}
}
