use std::sync::Arc;

use crate::js::json::{parse, Object, Value};

/// `isRecord`: a non-null, non-array object.
pub fn is_record(value: &Value) -> bool {
	value.is_record()
}

/// `parseJsonRecord`: `None` for invalid JSON, non-objects, and arrays.
pub fn parse_json_record(raw: &str) -> Option<Arc<Object>> {
	match parse(raw) {
		Ok(Value::Object(object)) => Some(object),
		_ => None,
	}
}

/// Walks a payload that is either one object or an array of objects, skipping
/// items that are not objects or that `map` rejects.
pub fn map_data_items<T>(data: Option<&Value>, mut map: impl FnMut(&Arc<Object>) -> Option<T>) -> Vec<T> {
	match data {
		Some(Value::Array(items)) => {
			let mut out = Vec::with_capacity(items.len());
			for item in items.iter() {
				if let Value::Object(object) = item {
					if let Some(mapped) = map(object) {
						out.push(mapped);
					}
				}
			}
			out
		}
		Some(Value::Object(object)) => map(object).into_iter().collect(),
		_ => Vec::new(),
	}
}

/// `{ ...value }` for a JSON value: objects are copied, arrays become their
/// index keys, primitives contribute nothing.
pub fn spread_object(value: &Value) -> Object {
	match value {
		Value::Object(object) => (**object).clone(),
		Value::Array(items) => {
			let mut object = Object::with_capacity(items.len());
			for (index, item) in items.iter().enumerate() {
				object.insert(index.to_string(), item.clone());
			}
			object
		}
		Value::String(s) => {
			let mut object = Object::new();
			for (index, unit) in s.to_utf16().iter().enumerate() {
				object.insert(index.to_string(), Value::String(crate::js::json::JStr::from_utf16(&[*unit])));
			}
			object
		}
		_ => Object::new(),
	}
}

/// JS reference identity (`a === b`) for objects and arrays.
pub fn same_ref(a: &Value, b: &Value) -> bool {
	match (a, b) {
		(Value::Object(a), Value::Object(b)) => Arc::ptr_eq(a, b),
		(Value::Array(a), Value::Array(b)) => Arc::ptr_eq(a, b),
		_ => false,
	}
}
