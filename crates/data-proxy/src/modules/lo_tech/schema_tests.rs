//! Port of `schema.test.ts`, plus checks that the hand-written data parser
//! agrees with the valibot-equivalent schema.

use super::schema::{lo_tech_data_message_schema, parse_lo_tech_data_message};
use crate::js::json::{stringify, Value};
use crate::js::schema::safe_parse;
use crate::modules::ticker_module::test_support::j;

fn parse(raw: &str) -> crate::js::schema::ParseResult {
	safe_parse(&lo_tech_data_message_schema(), Some(&j(raw))).unwrap()
}

/// The fast parser output, which must equal the schema output (key order included).
fn fast(raw: &str) -> Option<String> {
	match j(raw) {
		Value::Object(message) => parse_lo_tech_data_message(&message).map(|data| stringify(&data)),
		_ => None,
	}
}

#[track_caller]
fn assert_same_as_schema(raw: &str) {
	let result = parse(raw);
	let schema_data = result
		.success()
		.then(|| stringify(result.output.as_ref().unwrap().get("data").unwrap()));
	assert_eq!(fast(raw), schema_data, "fast parser disagrees with the schema for {raw}");
}

#[test]
fn should_parse_us_equities_price_messages() {
	let raw = r#"{"egress_ts":1781207288221783,"data":{"type":"PRICE","symbol":"NVDA","ingress_ts":1781207288221783,"publish_ts":1781207288178000,"transaction_ts":1781207288177000,"price":204.469,"spread":0.04}}"#;
	assert!(parse(raw).success());
	assert_same_as_schema(raw);
}

#[test]
fn should_parse_futures_price_messages() {
	let raw = r#"{"egress_ts":1781208650070012,"data":{"type":"PRICE","symbol":"WTIN6","generic_symbol":"WTI/1","ingress_ts":1781208650069961,"publish_ts":1781208650015000,"transaction_ts":null,"price":86.373,"spread":0.02,"expiry_date":"2026-06-22","roll_date":"2026-06-22"}}"#;
	let result = parse(raw);
	assert!(result.success());
	let data = result.output.unwrap().get("data").cloned().unwrap();
	assert_eq!(data.get("symbol").and_then(Value::as_str), Some("WTIN6"));
	assert_eq!(data.get("generic_symbol").and_then(Value::as_str), Some("WTI/1"));
	assert_same_as_schema(raw);
}

#[test]
fn should_parse_compute_index_price_messages() {
	let raw = r#"{"egress_ts":1792601959700133,"data":{"type":"PRICE","symbol":"O|SICI-USD:SPOT","sequence_id":3,"ingress_ts":1792600337776931,"publish_ts":1792600337776931,"transaction_ts":1792598400000000,"price":113.045421,"spread":0.0001,"trading_day_of_month":15,"trading_days_in_month":22}}"#;
	let result = parse(raw);
	assert!(result.success());
	let data = result.output.unwrap().get("data").cloned().unwrap();
	assert_eq!(data.get("symbol").and_then(Value::as_str), Some("O|SICI-USD:SPOT"));
	assert_eq!(data.get("sequence_id").and_then(Value::as_f64), Some(3.0));
	assert_eq!(data.get("trading_day_of_month").and_then(Value::as_f64), Some(15.0));
	assert_eq!(data.get("trading_days_in_month").and_then(Value::as_f64), Some(22.0));
	assert_same_as_schema(raw);
	// Output keys follow the schema, not the input.
	assert_eq!(
		fast(raw).unwrap(),
		r#"{"type":"PRICE","symbol":"O|SICI-USD:SPOT","ingress_ts":1792600337776931,"publish_ts":1792600337776931,"transaction_ts":1792598400000000,"price":113.045421,"spread":0.0001,"sequence_id":3,"trading_day_of_month":15,"trading_days_in_month":22}"#
	);
}

#[test]
fn fast_parser_matches_the_schema_on_edge_cases() {
	for raw in [
		r#"{"egress_ts":1,"data":{"type":"PRICE","symbol":"A","ingress_ts":1,"publish_ts":null,"transaction_ts":null,"price":1,"spread":0,"extra":true}}"#,
		r#"{"egress_ts":1,"data":{"type":"PRICE","symbol":"A","ingress_ts":1,"publish_ts":1,"transaction_ts":1,"price":1,"spread":0,"generic_symbol":null}}"#,
		r#"{"egress_ts":1,"data":{"type":"PRICE","symbol":"A","ingress_ts":1,"transaction_ts":1,"price":1,"spread":0}}"#,
		r#"{"egress_ts":1,"data":{"type":"PRICE","symbol":1,"ingress_ts":1,"publish_ts":1,"transaction_ts":1,"price":1,"spread":0}}"#,
		r#"{"egress_ts":1,"data":{"type":"QUOTE","symbol":"A","ingress_ts":1,"publish_ts":1,"transaction_ts":1,"price":1,"spread":0}}"#,
		r#"{"egress_ts":"1","data":{"type":"PRICE","symbol":"A","ingress_ts":1,"publish_ts":1,"transaction_ts":1,"price":1,"spread":0}}"#,
		r#"{"data":{"type":"PRICE","symbol":"A","ingress_ts":1,"publish_ts":1,"transaction_ts":1,"price":1,"spread":0}}"#,
		r#"{"egress_ts":1,"data":[]}"#,
		r#"{"egress_ts":1,"data":null}"#,
		r#"{"egress_ts":1,"data":{"type":"PRICE","symbol":"A","ingress_ts":1,"publish_ts":1,"transaction_ts":1,"price":1,"spread":0,"sequence_id":"3"}}"#,
	] {
		assert_same_as_schema(raw);
	}
}
