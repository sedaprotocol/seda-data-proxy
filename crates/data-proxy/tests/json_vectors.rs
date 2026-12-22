//! Checks the JSON implementation against vectors captured from Node 24
//! (`difftest/node/json_vectors.mjs`).

use data_proxy::js::json::{parse, stringify, stringify_pretty, Value};
use data_proxy::js::number::number_to_string;

fn vectors() -> Value {
	let raw = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/vectors/json.json")).unwrap();
	parse(&raw).unwrap()
}

fn text(value: &Value) -> String {
	value.as_jstr().unwrap().to_lossy().into_owned()
}

#[test]
fn roundtrip_matches_v8() {
	let data = vectors();
	let mut failures = Vec::new();
	for case in data.get("valid").unwrap().as_array().unwrap() {
		let src = text(case.get("src").unwrap());
		let expected = text(case.get("out").unwrap());
		let expected_pretty = text(case.get("pretty").unwrap());
		let value = parse(&src).unwrap_or_else(|error| panic!("{src:?}: {error}"));
		let actual = stringify(&value);
		let actual_pretty = stringify_pretty(&value, 2);
		if expected != actual || expected_pretty != actual_pretty {
			failures.push(format!(
				"{src:?}\n  expected: {expected:?}\n  actual:   {actual:?}\n  expected pretty: {expected_pretty:?}\n  actual pretty:   {actual_pretty:?}"
			));
		}
	}
	assert!(failures.is_empty(), "{} mismatches:\n{}", failures.len(), failures.join("\n"));
}

#[test]
fn number_formatting_matches_v8() {
	let data = vectors();
	for case in data.get("numbers").unwrap().as_array().unwrap() {
		let bits = hex::decode(case.get("bits").unwrap().as_str().unwrap()).unwrap();
		let n = f64::from_le_bytes(bits.try_into().unwrap());
		assert_eq!(number_to_string(n), case.get("out").unwrap().as_str().unwrap());
	}
}
