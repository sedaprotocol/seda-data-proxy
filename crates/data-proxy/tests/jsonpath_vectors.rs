//! Checks the jsonpath-plus port against vectors captured from jsonpath-plus
//! 10.4.0 (`difftest/node/jsonpath_vectors.mjs`). Messages of errors raised by
//! the JS engine itself (rather than by jsonpath-plus/jsep) differ between
//! engines, so for those only the presence of an error is compared.

use data_proxy::js::json::{parse, stringify, Value};
use data_proxy::js::jsonpath::json_path;

fn engine_independent(message: &str) -> bool {
	message.contains(" at character ")
		|| message.contains("Cannot read properties of")
		|| message.contains("is not defined")
		|| message.contains("Unknown value type")
		|| message.contains("Unexpected expression")
		|| message.contains("Invalid left-hand side")
		|| message.contains("otherTypeCallback")
}

#[test]
fn matches_jsonpath_plus() {
	let raw = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/vectors/jsonpath.json")).unwrap();
	let data = parse(&raw).unwrap();
	let docs = data.get("docs").unwrap().as_array().unwrap();
	let mut failures = Vec::new();
	for case in data.get("cases").unwrap().as_array().unwrap() {
		let doc = &docs[case.get("doc").unwrap().as_f64().unwrap() as usize];
		let path = case.get("path").unwrap().as_str().unwrap();
		let actual = json_path(path, doc);
		match (case.get("error"), actual) {
			(Some(expected), Err(error)) => {
				let expected = expected.as_str().unwrap();
				if engine_independent(expected) && error.to_string() != expected {
					failures.push(format!("{path}: expected error {expected:?}, got {:?}", error.to_string()));
				}
			}
			(Some(expected), Ok(result)) => {
				failures.push(format!("{path}: expected error {expected:?}, got {result:?}"));
			}
			(None, Err(error)) => failures.push(format!("{path}: unexpected error {error}")),
			(None, Ok(result)) => {
				let expected = case.get("result").unwrap();
				let actual = match result {
					Some(values) => stringify(&Value::array(values)),
					None => r#"{"undefined":true}"#.to_string(),
				};
				if actual != stringify(expected) {
					failures.push(format!("{path}: expected {}, got {actual}", stringify(expected)));
				}
			}
		}
	}
	assert!(failures.is_empty(), "{} mismatches:\n{}", failures.len(), failures.join("\n"));
}
