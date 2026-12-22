use crate::errors::QueryJsonError;
use crate::js::json::{self, Value};
use crate::js::jsonpath::json_path;

/// The `input` of `queryJson`: a JSON text to parse or an already parsed value.
#[derive(Clone, Copy, Debug)]
pub enum QueryInput<'a> {
	Text(&'a str),
	Json(&'a Value),
}

impl QueryInput<'_> {
	/// `JSON.stringify(input)`.
	fn stringify(&self) -> String {
		match self {
			QueryInput::Text(text) => json::quote(text),
			QueryInput::Json(value) => json::stringify(value),
		}
	}
}

/// Evaluates `path` against `input`.
///
/// Legacy mode returns the first match (errors when there is none). Non-legacy
/// mode returns the full jsonpath-plus result: `Some(array)`, or `None` for
/// the library's `undefined` (falsy JSON root).
pub fn query_json(input: QueryInput<'_>, path: &str, legacy_json_path: bool) -> Result<Option<Value>, QueryJsonError> {
	let parsed;
	let json_data = match input {
		QueryInput::Text(text) => {
			parsed = json::parse(text)
				.map_err(|error| QueryJsonError::new(format!("Parsing as JSON failed: {error}"), None))?;
			&parsed
		}
		QueryInput::Json(value) => value,
	};

	let data = json_path(path, json_data).map_err(|error| {
		QueryJsonError::new(format!("JSONPath {path} could not be evaluated: {error}"), Some(input.stringify()))
	})?;

	if !legacy_json_path {
		return Ok(data.map(Value::array));
	}

	let Some(mut data) = data else {
		return Err(QueryJsonError::new(format!("JSONPath {path} did not return an array"), Some(input.stringify())));
	};
	if data.is_empty() {
		return Err(QueryJsonError::new(format!("JSONPath {path} returned null"), Some(input.stringify())));
	}
	Ok(Some(data.swap_remove(0)))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn should_be_able_to_find_a_nested_variable_inside_a_json_object() {
		let result = query_json(QueryInput::Text(r#"{"a":{"b":{"c":"ok"}}}"#), "$.a.b.c", true).unwrap();
		assert_eq!(result.unwrap().as_str(), Some("ok"));
	}

	#[test]
	fn should_return_an_error_when_the_variable_was_not_found() {
		let error = query_json(QueryInput::Text(r#"{"a":{"b":{"c":"ok"}}}"#), "$.a.b.b", true).unwrap_err();
		assert!(error.to_string().contains("JSONPath $.a.b.b returned null"));
	}

	#[test]
	fn should_return_an_error_when_the_json_body_is_not_an_object() {
		let error = query_json(QueryInput::Text(r#""""#), "$.a.b.b", true).unwrap_err();
		assert!(error.to_string().contains("JSONPath $.a.b.b did not return an array"));
		assert_eq!(error.data.as_deref(), Some(r#""\"\"""#));
	}

	#[test]
	fn reports_parse_and_evaluation_errors() {
		let error = query_json(QueryInput::Text("nope"), "$", true).unwrap_err();
		assert_eq!(error.error, "Parsing as JSON failed: SyntaxError: Unexpected token 'o', \"nope\" is not valid JSON");
		assert_eq!(error.data, None);

		let value = json::parse(r#"{"a":[1]}"#).unwrap();
		let error = query_json(QueryInput::Json(&value), "$.a[?(@.x.y)]", true).unwrap_err();
		assert_eq!(
			error.error,
			"JSONPath $.a[?(@.x.y)] could not be evaluated: Error: jsonPath: Cannot read properties of undefined (reading 'y'): @.x.y"
		);
		assert_eq!(error.data.as_deref(), Some(r#"{"a":[1]}"#));
	}

	#[test]
	fn non_legacy_returns_the_whole_result() {
		let value = json::parse(r#"{"a":[1,2]}"#).unwrap();
		let result = query_json(QueryInput::Json(&value), "$.a[*]", false).unwrap();
		assert_eq!(json::stringify(&result.unwrap()), "[1,2]");
		assert!(query_json(QueryInput::Text("null"), "$", false).unwrap().is_none());
		assert_eq!(json::stringify(&query_json(QueryInput::Json(&value), "$.b", false).unwrap().unwrap()), "[]");
	}
}
