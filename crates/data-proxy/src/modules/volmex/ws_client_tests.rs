//! Port of `ws-client.test.ts`.

use super::ws_client::{parse_inbound_frame, ParsedInbound};
use crate::modules::ticker_module::test_support::{assert_json_eq, j};

#[test]
fn classifies_a_valid_indices_message() {
	let ParsedInbound::Price(price) = parse_inbound_frame(Some(&j(r#"{"symbol":"BVIV","price":82.2,"timestamp":1347942400}"#)))
	else {
		panic!("expected a price");
	};
	assert_json_eq(&price, r#"{"symbol":"BVIV","price":82.2,"timestamp":1347942400}"#);
}

#[test]
fn classifies_an_invalid_payload() {
	let ParsedInbound::InvalidPayload { payload, issues } = parse_inbound_frame(Some(&j(r#"{"nope":true}"#))) else {
		panic!("expected an invalid payload");
	};
	assert_json_eq(payload.as_ref().unwrap(), r#"{"nope":true}"#);
	assert!(!issues.is_empty());
}

#[test]
fn classifies_a_missing_payload_as_invalid() {
	let ParsedInbound::InvalidPayload { payload, .. } = parse_inbound_frame(None) else {
		panic!("expected an invalid payload");
	};
	assert!(payload.is_none());
}
