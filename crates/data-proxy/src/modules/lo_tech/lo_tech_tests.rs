//! Port of `lo-tech.test.ts`.

use super::errors::FailedToHandleLoTechRequestError;
use super::lo_tech::{parse_price_feed_key, price_feed_key, resolve_lo_tech_exchange, PriceFeedSubscription};
use crate::errors::TaggedError;
use crate::js::json::stringify;

fn supported_exchanges() -> Vec<String> {
	["us_equities", "futures", "compute_index"].iter().map(|e| e.to_string()).collect()
}

// describe("lo-tech price feed keys")

#[test]
fn should_build_and_parse_a_composite_exchange_symbol_key() {
	let key = price_feed_key("us_equities", "NVDA");
	assert_eq!(key, "us_equities:NVDA");
	assert_eq!(
		parse_price_feed_key(&key),
		PriceFeedSubscription {
			exchange: "us_equities".into(),
			symbol: "NVDA".into(),
		}
	);
	// Only the first `:` separates; symbols may contain more.
	assert_eq!(
		parse_price_feed_key("compute_index:O|SICI-USD:SPOT"),
		PriceFeedSubscription {
			exchange: "compute_index".into(),
			symbol: "O|SICI-USD:SPOT".into(),
		}
	);
}

// describe("resolveLoTechExchange")

#[test]
fn should_use_the_path_exchange_when_provided() {
	assert_eq!(resolve_lo_tech_exchange(Some("futures"), &supported_exchanges()).unwrap(), "futures");
}

#[test]
fn should_fail_when_the_exchange_path_parameter_is_missing() {
	let error: FailedToHandleLoTechRequestError = resolve_lo_tech_exchange(None, &supported_exchanges()).unwrap_err();
	assert_eq!(error.error, "Missing required \"exchange\" path parameter");
	assert_eq!(resolve_lo_tech_exchange(Some(""), &supported_exchanges()).unwrap_err(), error);
}

#[test]
fn should_reject_an_unsupported_path_exchange() {
	let error = resolve_lo_tech_exchange(Some("invalid_exchange"), &supported_exchanges()).unwrap_err();
	assert_eq!(
		error.error,
		"Unsupported LO:TECH exchange \"invalid_exchange\". Supported exchanges: us_equities, futures, compute_index"
	);
	assert_eq!(
		stringify(&error.error_response_body()),
		r#"{"data_proxy_error":"Failed to handle LO:TECH request: Unsupported LO:TECH exchange \"invalid_exchange\". Supported exchanges: us_equities, futures, compute_index","_tag":"FailedToHandleLoTechRequestError","status":400}"#
	);
}
