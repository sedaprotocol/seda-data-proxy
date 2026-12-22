//! Port of `ws-client.test.ts`.

use super::ws_client::{
	parse_inbound_frame, subscribe_price_payload, unsubscribe_price_payload, LoTechInboundControl, ParsedInbound,
};
use crate::js::json::stringify;
use crate::modules::ticker_module::test_support::{assert_json_eq, j};

const PRICE_MESSAGE: &str = r#"{"egress_ts":1781207288221783,"data":{"type":"PRICE","symbol":"NVDA","ingress_ts":1781207288221783,"publish_ts":1781207288178000,"transaction_ts":1781207288177000,"price":204.469,"spread":0.04}}"#;

fn control(raw: &str) -> LoTechInboundControl {
	match parse_inbound_frame(raw) {
		ParsedInbound::Control(control) => control,
		ParsedInbound::Data(data) => panic!("expected a control frame, got data {}", stringify(&data)),
	}
}

#[test]
fn classifies_a_price_data_message() {
	let ParsedInbound::Data(data) = parse_inbound_frame(PRICE_MESSAGE) else {
		panic!("expected data");
	};
	assert_json_eq(&data, &stringify(j(PRICE_MESSAGE).get("data").unwrap()));
}

#[test]
fn classifies_an_ack() {
	let LoTechInboundControl::Ack(msg) = control(r#"{"egress_ts":1,"ack":{"id":7}}"#) else {
		panic!("expected ack");
	};
	assert_json_eq(&msg, r#"{"egress_ts":1,"ack":{"id":7}}"#);
}

#[test]
fn classifies_a_topic_parse_error_subscription_failure() {
	let message = r#"{"egress_ts":1,"error":{"error":"Some subscriptions failed","code":14,"id":3,"info":{"type":"subscription_failure","failures":[{"type":"topic_parse_error","raw":{"symbol":"NOPE","type":"PRICE"},"message":"unknown symbol"}],"succeeded":[]}}}"#;
	let LoTechInboundControl::Error(msg) = control(message) else {
		panic!("expected error");
	};
	assert_json_eq(&msg, message);
}

#[test]
fn classifies_a_topic_not_subscribed_failure_for_an_unsubscribe_without_id() {
	let message = r#"{"egress_ts":1793247501424132,"error":{"error":"Some subscriptions failed","code":14,"id":null,"info":{"type":"subscription_failure","failures":[{"type":"topic_not_subscribed","topic":{"type":"PRICE","symbol":"NVDA"}}],"succeeded":[]}}}"#;
	let LoTechInboundControl::Error(msg) = control(message) else {
		panic!("expected error");
	};
	assert_json_eq(&msg, message);
}

#[test]
fn classifies_a_pong() {
	assert!(matches!(control(r#"{"pong":true}"#), LoTechInboundControl::Pong));
}

#[test]
fn classifies_unexpected_objects() {
	let LoTechInboundControl::Unexpected(parsed) = control(r#"{"hello":"world"}"#) else {
		panic!("expected unexpected");
	};
	assert_json_eq(&parsed, r#"{"hello":"world"}"#);
}

#[test]
fn classifies_invalid_json() {
	let LoTechInboundControl::InvalidJson { text, .. } = control("not json") else {
		panic!("expected invalid-json");
	};
	assert_eq!(text, "not json");
}

#[test]
fn classifies_non_object_json_as_bad_format() {
	let LoTechInboundControl::BadFormat(parsed) = control("null") else {
		panic!("expected bad-format");
	};
	assert!(parsed.is_null());
}

#[test]
fn classifies_a_data_envelope_that_fails_the_schema() {
	let LoTechInboundControl::Schema { label, issues, .. } = control(r#"{"egress_ts":1,"data":{"type":"PRICE"}}"#) else {
		panic!("expected schema");
	};
	assert_eq!(label, "data");
	assert!(!issues.is_empty());
}

#[test]
fn ack_with_extra_keys_fails_the_strict_schema() {
	let LoTechInboundControl::Schema { label, .. } = control(r#"{"egress_ts":1,"ack":{"id":7},"x":1}"#) else {
		panic!("expected schema");
	};
	assert_eq!(label, "ack");
}

#[test]
fn invalid_json_text_is_cut_at_500_utf16_units() {
	let raw = "é".repeat(600);
	let LoTechInboundControl::InvalidJson { text, .. } = control(&raw) else {
		panic!("expected invalid-json");
	};
	assert_eq!(text.chars().count(), 500);
}

#[test]
fn builds_subscription_payloads() {
	assert_eq!(subscribe_price_payload("NVDA", 3), r#"{"op":"SUBSCRIBE","topics":[{"symbol":"NVDA","type":"PRICE"}],"id":3}"#);
	assert_eq!(unsubscribe_price_payload("NVDA"), r#"{"op":"UNSUBSCRIBE","topics":[{"symbol":"NVDA","type":"PRICE"}]}"#);
}
