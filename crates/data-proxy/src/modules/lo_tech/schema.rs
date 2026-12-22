use std::sync::LazyLock;

use crate::config::lo_tech_module_config::LO_TECH_DATA_TYPE_PRICE;
use crate::js::json::{Object, Value};
use crate::js::schema::{self, Schema};

pub const LO_TECH_SUBSCRIPTION_FAILURE_CODE: f64 = 14.0;

/// `LoTechDataPriceSchema`.
pub fn lo_tech_data_price_schema() -> Schema {
	schema::object(vec![
		("type", schema::literal(LO_TECH_DATA_TYPE_PRICE)),
		("symbol", schema::string()),
		("generic_symbol", schema::optional(schema::string())),
		("ingress_ts", schema::number()),
		("publish_ts", schema::nullable(schema::number())),
		("transaction_ts", schema::nullable(schema::number())),
		("price", schema::number()),
		("spread", schema::number()),
		("expiry_date", schema::optional(schema::string())),
		("roll_date", schema::optional(schema::string())),
		("sequence_id", schema::optional(schema::number())),
		("trading_day_of_month", schema::optional(schema::number())),
		("trading_days_in_month", schema::optional(schema::number())),
	])
}

/// `LoTechParsedDataSchema`.
pub fn lo_tech_parsed_data_schema() -> Schema {
	schema::variant("type", vec![lo_tech_data_price_schema()])
}

/// `LoTechDataMessageSchema`.
pub fn lo_tech_data_message_schema() -> Schema {
	schema::object(vec![("egress_ts", schema::number()), ("data", lo_tech_parsed_data_schema())])
}

/// `LoTechAckSchema`.
pub fn lo_tech_ack_schema() -> Schema {
	schema::strict_object(
		vec![
			("egress_ts", schema::number()),
			("ack", schema::object(vec![("id", schema::number())])),
		],
		None,
	)
}

fn symbol_type_schema() -> Schema {
	schema::object(vec![("symbol", schema::string()), ("type", schema::string())])
}

/// `LoTechSubscriptionFailureSchema`.
pub fn lo_tech_subscription_failure_schema() -> Schema {
	schema::object(vec![
		("error", schema::string()),
		("code", schema::literal(LO_TECH_SUBSCRIPTION_FAILURE_CODE)),
		// Null for failed UNSUBSCRIBE requests, which carry no id.
		("id", schema::nullable(schema::number())),
		(
			"info",
			schema::object(vec![
				("type", schema::literal("subscription_failure")),
				// e.g. `topic_parse_error` (with `raw` and `message`) or `topic_not_subscribed` (with `topic`).
				(
					"failures",
					schema::array(schema::object(vec![
						("type", schema::string()),
						("raw", schema::optional(symbol_type_schema())),
						("topic", schema::optional(symbol_type_schema())),
						("message", schema::optional(schema::string())),
					])),
				),
				(
					"succeeded",
					schema::array(schema::object(vec![
						("symbol", schema::string()),
						("type", schema::literal(LO_TECH_DATA_TYPE_PRICE)),
					])),
				),
			]),
		),
	])
}

/// `LoTechErrorMessageSchema`.
pub fn lo_tech_error_message_schema() -> Schema {
	schema::object(vec![
		("egress_ts", schema::number()),
		("error", schema::variant("code", vec![lo_tech_subscription_failure_schema()])),
	])
}

pub static DATA_MESSAGE_SCHEMA: LazyLock<Schema> = LazyLock::new(lo_tech_data_message_schema);
pub static ACK_SCHEMA: LazyLock<Schema> = LazyLock::new(lo_tech_ack_schema);
pub static ERROR_MESSAGE_SCHEMA: LazyLock<Schema> = LazyLock::new(lo_tech_error_message_schema);

fn number(value: Option<&Value>) -> Option<Value> {
	match value {
		Some(Value::Number(n)) if !n.is_nan() => Some(Value::Number(*n)),
		_ => None,
	}
}

fn string(value: Option<&Value>) -> Option<Value> {
	match value {
		Some(value @ Value::String(_)) => Some(value.clone()),
		_ => None,
	}
}

fn nullable_number(value: Option<&Value>) -> Option<Value> {
	match value {
		Some(Value::Null) => Some(Value::Null),
		other => number(other),
	}
}

/// Optional field: `Ok(None)` when absent, `Err(())` when present with the wrong type.
fn optional(value: Option<&Value>, check: fn(Option<&Value>) -> Option<Value>) -> Result<Option<Value>, ()> {
	match value {
		None => Ok(None),
		Some(_) => check(value).map(Some).ok_or(()),
	}
}

/// `v.parse(LoTechParsedDataSchema, data)` without building issues: the
/// output object in schema key order, `None` when the input does not match.
pub fn parse_lo_tech_data(data: &Value) -> Option<Value> {
	let Value::Object(input) = data else {
		return None;
	};
	if input.get("type").and_then(Value::as_str) != Some(LO_TECH_DATA_TYPE_PRICE) {
		return None;
	}
	let mut out = Object::with_capacity(13);
	out.insert("type", Value::from(LO_TECH_DATA_TYPE_PRICE));
	out.insert("symbol", string(input.get("symbol"))?);
	if let Some(value) = optional(input.get("generic_symbol"), string).ok()? {
		out.insert("generic_symbol", value);
	}
	out.insert("ingress_ts", number(input.get("ingress_ts"))?);
	out.insert("publish_ts", nullable_number(input.get("publish_ts"))?);
	out.insert("transaction_ts", nullable_number(input.get("transaction_ts"))?);
	out.insert("price", number(input.get("price"))?);
	out.insert("spread", number(input.get("spread"))?);
	for (key, check) in [
		("expiry_date", string as fn(Option<&Value>) -> Option<Value>),
		("roll_date", string),
		("sequence_id", number),
		("trading_day_of_month", number),
		("trading_days_in_month", number),
	] {
		if let Some(value) = optional(input.get(key), check).ok()? {
			out.insert(key, value);
		}
	}
	Some(Value::object(out))
}

/// `v.parse(LoTechDataMessageSchema, message).data` without building issues.
pub fn parse_lo_tech_data_message(message: &Object) -> Option<Value> {
	number(message.get("egress_ts"))?;
	parse_lo_tech_data(message.get("data")?)
}
