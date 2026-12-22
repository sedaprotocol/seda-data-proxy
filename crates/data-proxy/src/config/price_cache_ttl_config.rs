use super::decode_duration;
use crate::js::duration::Duration;
use crate::js::schema::{self, transform, Schema};

/// `priceCacheTtlField`: `"infinity"` disables expiry, since
/// `Duration.decodeUnknown` does not parse it.
pub fn price_cache_ttl_field() -> Schema {
	schema::pipe(
		schema::optional_default(schema::union(vec![schema::number(), schema::string()]), "1 hour"),
		vec![transform(|value| {
			if value.as_ref().and_then(|v| v.as_str()) == Some("infinity") {
				return Ok(Some(Duration::INFINITY.to_json()));
			}
			decode_duration(value, "Invalid priceCacheTtl duration")
		})],
	)
}
