//! Port of `schema.test.ts`.

use super::schema::{parse_volmex_data_price, volmex_data_price_schema};
use crate::js::json::stringify;
use crate::js::schema::safe_parse;
use crate::modules::ticker_module::test_support::{assert_json_eq, j};

#[test]
fn should_parse_a_valid_indices_message() {
	let input = j(r#"{"symbol":"BVIV","price":82.2,"timestamp":1347942400}"#);
	let result = safe_parse(&volmex_data_price_schema(), Some(&input)).unwrap();
	assert!(result.success());
	assert_json_eq(result.output.as_ref().unwrap(), r#"{"symbol":"BVIV","price":82.2,"timestamp":1347942400}"#);
}

#[test]
fn fast_parser_matches_the_schema() {
	for raw in [
		r#"{"symbol":"BVIV","price":82.2,"timestamp":1347942400}"#,
		r#"{"timestamp":1,"extra":true,"price":2,"symbol":"EVIV"}"#,
		r#"{"symbol":"BVIV","price":"82.2","timestamp":1}"#,
		r#"{"symbol":"BVIV","price":82.2}"#,
		r#"{"nope":true}"#,
		r#"[]"#,
		r#"null"#,
	] {
		let input = j(raw);
		let result = safe_parse(&volmex_data_price_schema(), Some(&input)).unwrap();
		let expected = result.success().then(|| stringify(result.output.as_ref().unwrap()));
		assert_eq!(parse_volmex_data_price(&input).map(|price| stringify(&price)), expected, "{raw}");
	}
}
