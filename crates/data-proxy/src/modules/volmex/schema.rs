use std::sync::LazyLock;

use crate::js::json::{Object, Value};
use crate::js::schema::{self, Schema};

/// `VolmexDataPriceSchema`.
pub fn volmex_data_price_schema() -> Schema {
	schema::object(vec![
		("symbol", schema::string()),
		("price", schema::number()),
		("timestamp", schema::number()),
	])
}

pub static DATA_PRICE_SCHEMA: LazyLock<Schema> = LazyLock::new(volmex_data_price_schema);

/// `v.parse(VolmexDataPriceSchema, payload)` without building issues:
/// `{ symbol, price, timestamp }`, `None` when the payload does not match.
pub fn parse_volmex_data_price(payload: &Value) -> Option<Value> {
	let Value::Object(input) = payload else {
		return None;
	};
	let symbol = match input.get("symbol") {
		Some(symbol @ Value::String(_)) => symbol.clone(),
		_ => return None,
	};
	let number = |key: &str| match input.get(key) {
		Some(Value::Number(n)) if !n.is_nan() => Some(Value::Number(*n)),
		_ => None,
	};
	let mut out = Object::with_capacity(3);
	out.insert("symbol", symbol);
	out.insert("price", number("price")?);
	out.insert("timestamp", number("timestamp")?);
	Some(Value::object(out))
}
