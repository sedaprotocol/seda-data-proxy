//! JavaScript values as seen by jsonpath-plus filter scripts, with the
//! coercion rules (`==`, `<`, `+`, `String(x)`, ...) those scripts rely on.

use std::cmp::Ordering;
use std::sync::Arc;

use super::regexp::JsRegExp;
use crate::js::json::{JStr, Value};
use crate::js::number::{is_array_index, js_trim, number_to_string, string_to_number, to_int32, to_uint32};

/// A thrown JavaScript error. `Display` gives `${error}` (`TypeError: msg`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsError {
	pub kind: &'static str,
	pub message: String,
}

impl JsError {
	pub fn error(message: impl Into<String>) -> Self {
		JsError {
			kind: "Error",
			message: message.into(),
		}
	}
	pub fn type_error(message: impl Into<String>) -> Self {
		JsError {
			kind: "TypeError",
			message: message.into(),
		}
	}
	pub fn syntax_error(message: impl Into<String>) -> Self {
		JsError {
			kind: "SyntaxError",
			message: message.into(),
		}
	}
	pub fn reference_error(message: impl Into<String>) -> Self {
		JsError {
			kind: "ReferenceError",
			message: message.into(),
		}
	}
}

impl std::fmt::Display for JsError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "{}: {}", self.kind, self.message)
	}
}

impl std::error::Error for JsError {}

pub type JsResult<T> = Result<T, JsError>;

/// A built-in method bound to its receiver (`obj.method.bind(obj)`).
#[derive(Debug)]
pub struct BoundMethod {
	pub this: JsVal,
	pub name: &'static str,
}

#[derive(Clone, Debug)]
pub enum JsVal {
	Undefined,
	Null,
	Bool(bool),
	Num(f64),
	Str(JStr),
	/// An array or object from the JSON document (never a primitive).
	Json(Value),
	/// An array created by a script (literal or method result).
	Arr(Arc<Vec<JsVal>>),
	Func(Arc<BoundMethod>),
	RegExp(Arc<JsRegExp>),
}

impl From<&Value> for JsVal {
	fn from(value: &Value) -> Self {
		match value {
			Value::Null => JsVal::Null,
			Value::Bool(b) => JsVal::Bool(*b),
			Value::Number(n) => JsVal::Num(*n),
			Value::String(s) => JsVal::Str(s.clone()),
			Value::Array(_) | Value::Object(_) => JsVal::Json(value.clone()),
		}
	}
}

impl From<&str> for JsVal {
	fn from(s: &str) -> Self {
		JsVal::Str(JStr::from(s))
	}
}

impl From<String> for JsVal {
	fn from(s: String) -> Self {
		JsVal::Str(JStr::from(s))
	}
}

const STRING_METHODS: &[&str] = &[
	"startsWith",
	"endsWith",
	"includes",
	"indexOf",
	"lastIndexOf",
	"toLowerCase",
	"toUpperCase",
	"trim",
	"trimStart",
	"trimEnd",
	"slice",
	"substring",
	"charAt",
	"charCodeAt",
	"at",
	"split",
	"concat",
	"padStart",
	"padEnd",
	"repeat",
	"match",
	"toString",
	"valueOf",
];

const ARRAY_METHODS: &[&str] = &["includes", "indexOf", "lastIndexOf", "join", "slice", "at", "concat", "toString"];

const NUMBER_METHODS: &[&str] = &["toFixed", "toString", "valueOf"];

const REGEXP_METHODS: &[&str] = &["test", "exec", "toString"];

fn find_method(list: &[&'static str], name: &str) -> Option<&'static str> {
	list.iter().copied().find(|m| *m == name)
}

impl JsVal {
	pub fn str(s: &str) -> JsVal {
		JsVal::Str(JStr::from(s))
	}

	pub fn as_str(&self) -> Option<&JStr> {
		match self {
			JsVal::Str(s) => Some(s),
			_ => None,
		}
	}

	pub fn is_nullish(&self) -> bool {
		matches!(self, JsVal::Undefined | JsVal::Null)
	}

	pub fn is_array(&self) -> bool {
		matches!(self, JsVal::Json(Value::Array(_)) | JsVal::Arr(_))
	}

	/// Converts back to JSON; `undefined` and functions become `null`.
	pub fn to_value(&self) -> Value {
		match self {
			JsVal::Undefined | JsVal::Null | JsVal::Func(_) => Value::Null,
			JsVal::Bool(b) => Value::Bool(*b),
			JsVal::Num(n) => Value::Number(*n),
			JsVal::Str(s) => Value::String(s.clone()),
			JsVal::Json(value) => value.clone(),
			JsVal::Arr(items) => Value::array(items.iter().map(JsVal::to_value).collect()),
			JsVal::RegExp(_) => Value::object(Default::default()),
		}
	}

	/// `typeof`.
	pub fn type_of(&self) -> &'static str {
		match self {
			JsVal::Undefined => "undefined",
			JsVal::Null | JsVal::Json(_) | JsVal::Arr(_) | JsVal::RegExp(_) => "object",
			JsVal::Bool(_) => "boolean",
			JsVal::Num(_) => "number",
			JsVal::Str(_) => "string",
			JsVal::Func(_) => "function",
		}
	}

	/// `ToBoolean`.
	pub fn truthy(&self) -> bool {
		match self {
			JsVal::Undefined | JsVal::Null => false,
			JsVal::Bool(b) => *b,
			JsVal::Num(n) => *n != 0.0 && !n.is_nan(),
			JsVal::Str(s) => !s.is_empty(),
			_ => true,
		}
	}

	fn is_object(&self) -> bool {
		matches!(self, JsVal::Json(_) | JsVal::Arr(_) | JsVal::Func(_) | JsVal::RegExp(_))
	}

	/// `String(value)`.
	pub fn to_js_string(&self) -> String {
		match self {
			JsVal::Undefined => "undefined".into(),
			JsVal::Null => "null".into(),
			JsVal::Bool(b) => b.to_string(),
			JsVal::Num(n) => number_to_string(*n),
			JsVal::Str(s) => s.to_lossy().into_owned(),
			JsVal::Json(Value::Array(items)) => join_values(items.iter().map(JsVal::from), ","),
			JsVal::Json(_) => "[object Object]".into(),
			JsVal::Arr(items) => join_values(items.iter().cloned(), ","),
			JsVal::Func(method) => format!("function {}() {{ [native code] }}", method.name),
			JsVal::RegExp(regexp) => regexp.to_string(),
		}
	}

	pub fn to_jstr(&self) -> JStr {
		match self {
			JsVal::Str(s) => s.clone(),
			other => JStr::from(other.to_js_string()),
		}
	}

	/// `ToPrimitive` (objects become their string form).
	pub fn to_primitive(&self) -> JsVal {
		if self.is_object() {
			JsVal::Str(JStr::from(self.to_js_string()))
		} else {
			self.clone()
		}
	}

	/// `ToNumber`.
	pub fn to_number(&self) -> f64 {
		match self {
			JsVal::Undefined => f64::NAN,
			JsVal::Null => 0.0,
			JsVal::Bool(b) => *b as u8 as f64,
			JsVal::Num(n) => *n,
			JsVal::Str(s) => string_to_number(&s.to_lossy()),
			other => string_to_number(&other.to_js_string()),
		}
	}

	/// `Object.hasOwn(value, key)` for values jsonpath-plus walks.
	pub fn has_own(&self, key: &str) -> bool {
		match self {
			JsVal::Json(Value::Object(object)) => object.contains_key(key),
			JsVal::Json(Value::Array(items)) => key == "length" || index_in(key, items.len()),
			JsVal::Arr(items) => key == "length" || index_in(key, items.len()),
			JsVal::Str(s) => key == "length" || index_in(key, s.utf16_len()),
			JsVal::Func(_) => key == "length" || key == "name",
			JsVal::RegExp(_) => key == "lastIndex",
			_ => false,
		}
	}

	/// `value[key]` (own properties plus the built-in methods we support).
	pub fn get(&self, key: &str) -> JsVal {
		match self {
			JsVal::Json(Value::Object(object)) => match object.get(key) {
				Some(value) => JsVal::from(value),
				None => JsVal::Undefined,
			},
			JsVal::Json(Value::Array(items)) => {
				if key == "length" {
					return JsVal::Num(items.len() as f64);
				}
				if let Some(index) = is_array_index(key) {
					return items.get(index as usize).map(JsVal::from).unwrap_or(JsVal::Undefined);
				}
				self.method(ARRAY_METHODS, key)
			}
			JsVal::Arr(items) => {
				if key == "length" {
					return JsVal::Num(items.len() as f64);
				}
				if let Some(index) = is_array_index(key) {
					return items.get(index as usize).cloned().unwrap_or(JsVal::Undefined);
				}
				self.method(ARRAY_METHODS, key)
			}
			JsVal::Str(s) => {
				if key == "length" {
					return JsVal::Num(s.utf16_len() as f64);
				}
				if let Some(index) = is_array_index(key) {
					let units = s.to_utf16();
					return units
						.get(index as usize)
						.map(|unit| JsVal::Str(JStr::from_utf16(&[*unit])))
						.unwrap_or(JsVal::Undefined);
				}
				self.method(STRING_METHODS, key)
			}
			JsVal::Num(_) => self.method(NUMBER_METHODS, key),
			JsVal::Bool(_) => self.method(&["toString", "valueOf"], key),
			JsVal::RegExp(regexp) => match key {
				"source" => JsVal::str(&regexp.source),
				"flags" => JsVal::str(&regexp.flags),
				"global" => JsVal::Bool(regexp.global),
				"lastIndex" => JsVal::Num(0.0),
				_ => self.method(REGEXP_METHODS, key),
			},
			JsVal::Func(method) => match key {
				"name" => JsVal::from(format!("bound {}", method.name)),
				"length" => JsVal::Num(0.0),
				_ => JsVal::Undefined,
			},
			JsVal::Json(primitive) => JsVal::from(primitive).get(key),
			JsVal::Undefined | JsVal::Null => JsVal::Undefined,
		}
	}

	fn method(&self, list: &[&'static str], key: &str) -> JsVal {
		match find_method(list, key) {
			Some(name) => JsVal::Func(Arc::new(BoundMethod {
				this: self.clone(),
				name,
			})),
			None => JsVal::Undefined,
		}
	}
}

fn index_in(key: &str, len: usize) -> bool {
	is_array_index(key).is_some_and(|index| (index as usize) < len)
}

fn join_values(items: impl Iterator<Item = JsVal>, separator: &str) -> String {
	let mut out = String::new();
	for (index, item) in items.enumerate() {
		if index > 0 {
			out.push_str(separator);
		}
		if !item.is_nullish() {
			out.push_str(&item.to_js_string());
		}
	}
	out
}

fn same_object(a: &JsVal, b: &JsVal) -> bool {
	match (a, b) {
		(JsVal::Json(Value::Array(a)), JsVal::Json(Value::Array(b))) => Arc::ptr_eq(a, b),
		(JsVal::Json(Value::Object(a)), JsVal::Json(Value::Object(b))) => Arc::ptr_eq(a, b),
		(JsVal::Arr(a), JsVal::Arr(b)) => Arc::ptr_eq(a, b),
		(JsVal::Func(a), JsVal::Func(b)) => Arc::ptr_eq(a, b),
		(JsVal::RegExp(a), JsVal::RegExp(b)) => Arc::ptr_eq(a, b),
		_ => false,
	}
}

/// `a === b`.
pub fn strict_equals(a: &JsVal, b: &JsVal) -> bool {
	match (a, b) {
		(JsVal::Undefined, JsVal::Undefined) | (JsVal::Null, JsVal::Null) => true,
		(JsVal::Bool(a), JsVal::Bool(b)) => a == b,
		(JsVal::Num(a), JsVal::Num(b)) => a == b,
		(JsVal::Str(a), JsVal::Str(b)) => a == b || a.to_utf16() == b.to_utf16(),
		_ => same_object(a, b),
	}
}

/// `a == b`.
pub fn loose_equals(a: &JsVal, b: &JsVal) -> bool {
	match (a, b) {
		(JsVal::Undefined | JsVal::Null, JsVal::Undefined | JsVal::Null) => true,
		(JsVal::Undefined | JsVal::Null, _) | (_, JsVal::Undefined | JsVal::Null) => false,
		(JsVal::Num(x), JsVal::Str(_)) => *x == b.to_number(),
		(JsVal::Str(_), JsVal::Num(y)) => a.to_number() == *y,
		(JsVal::Bool(_), _) => loose_equals(&JsVal::Num(a.to_number()), b),
		(_, JsVal::Bool(_)) => loose_equals(a, &JsVal::Num(b.to_number())),
		_ if a.is_object() && b.is_object() => same_object(a, b),
		_ if a.is_object() => loose_equals(&a.to_primitive(), b),
		_ if b.is_object() => loose_equals(a, &b.to_primitive()),
		_ => strict_equals(a, b),
	}
}

/// Abstract relational comparison; `None` when either side is NaN.
pub fn compare(a: &JsVal, b: &JsVal) -> Option<Ordering> {
	let pa = a.to_primitive();
	let pb = b.to_primitive();
	if let (JsVal::Str(x), JsVal::Str(y)) = (&pa, &pb) {
		return Some(x.to_utf16().cmp(&y.to_utf16()));
	}
	pa.to_number().partial_cmp(&pb.to_number())
}

/// The binary `+`.
pub fn add(a: &JsVal, b: &JsVal) -> JsVal {
	let pa = a.to_primitive();
	let pb = b.to_primitive();
	if matches!(pa, JsVal::Str(_)) || matches!(pb, JsVal::Str(_)) {
		let mut out = pa.to_jstr().to_utf16();
		out.extend(pb.to_jstr().to_utf16());
		return JsVal::Str(JStr::from_utf16(&out));
	}
	JsVal::Num(pa.to_number() + pb.to_number())
}

pub fn bitwise(op: &str, a: &JsVal, b: &JsVal) -> JsVal {
	let x = a.to_number();
	let y = b.to_number();
	let shift = to_uint32(y) & 31;
	JsVal::Num(match op {
		"|" => (to_int32(x) | to_int32(y)) as f64,
		"^" => (to_int32(x) ^ to_int32(y)) as f64,
		"&" => (to_int32(x) & to_int32(y)) as f64,
		"<<" => to_int32(x).wrapping_shl(shift) as f64,
		">>" => (to_int32(x) >> shift) as f64,
		_ => (to_uint32(x) >> shift) as f64,
	})
}

/// Relative index resolution shared by `slice`/`substring`-style methods.
fn relative_index(arg: Option<&JsVal>, len: usize, default: usize) -> usize {
	match arg {
		None | Some(JsVal::Undefined) => default,
		Some(value) => {
			let n = value.to_number();
			let n = if n.is_nan() { 0.0 } else { n.trunc() };
			if n < 0.0 {
				(len as f64 + n).max(0.0) as usize
			} else {
				n.min(len as f64) as usize
			}
		}
	}
}

fn clamp_index(arg: Option<&JsVal>, len: usize, default: usize) -> usize {
	match arg {
		None | Some(JsVal::Undefined) => default,
		Some(value) => {
			let n = value.to_number();
			let n = if n.is_nan() { 0.0 } else { n.trunc() };
			n.clamp(0.0, len as f64) as usize
		}
	}
}

fn find_units(haystack: &[u16], needle: &[u16], from: usize) -> Option<usize> {
	if needle.is_empty() {
		return Some(from.min(haystack.len()));
	}
	if needle.len() > haystack.len() {
		return None;
	}
	(from..=haystack.len() - needle.len()).find(|&i| haystack[i..i + needle.len()] == *needle)
}

fn rfind_units(haystack: &[u16], needle: &[u16], from: usize) -> Option<usize> {
	if needle.len() > haystack.len() {
		return None;
	}
	let last = (haystack.len() - needle.len()).min(from);
	(0..=last).rev().find(|&i| haystack[i..i + needle.len()] == *needle)
}

fn units_val(units: &[u16]) -> JsVal {
	JsVal::Str(JStr::from_utf16(units))
}

/// Calls a bound built-in method.
pub fn call_method(method: &BoundMethod, args: &[JsVal]) -> JsResult<JsVal> {
	let arg = |i: usize| args.get(i);
	match &method.this {
		JsVal::Str(s) => call_string_method(s, method.name, args),
		JsVal::Json(Value::Array(items)) => {
			let items: Vec<JsVal> = items.iter().map(JsVal::from).collect();
			call_array_method(&items, method.name, args)
		}
		JsVal::Arr(items) => call_array_method(items, method.name, args),
		JsVal::Num(n) => match method.name {
			"toFixed" => {
				let digits = arg(0).map(|d| d.to_number()).unwrap_or(0.0);
				let digits = if digits.is_nan() { 0.0 } else { digits.trunc() };
				if !(0.0..=100.0).contains(&digits) {
					return Err(JsError {
						kind: "RangeError",
						message: "toFixed() digits argument must be between 0 and 100".into(),
					});
				}
				if !n.is_finite() || n.abs() >= 1e21 {
					return Ok(JsVal::from(number_to_string(*n)));
				}
				Ok(JsVal::from(format!("{:.*}", digits as usize, n)))
			}
			"valueOf" => Ok(JsVal::Num(*n)),
			_ => Ok(JsVal::from(number_to_string(*n))),
		},
		JsVal::Bool(b) => Ok(match method.name {
			"valueOf" => JsVal::Bool(*b),
			_ => JsVal::from(b.to_string()),
		}),
		JsVal::RegExp(regexp) => {
			let input = arg(0).cloned().unwrap_or(JsVal::Undefined).to_js_string();
			match method.name {
				"test" => Ok(JsVal::Bool(regexp.is_match(&input))),
				"exec" => Ok(regexp.exec(&input)),
				_ => Ok(JsVal::from(regexp.to_string())),
			}
		}
		_ => Err(JsError::type_error(format!("{} is not a function", method.name))),
	}
}

fn call_string_method(s: &JStr, name: &str, args: &[JsVal]) -> JsResult<JsVal> {
	let arg = |i: usize| args.get(i);
	let arg_units = |i: usize| arg(i).cloned().unwrap_or(JsVal::Undefined).to_jstr().to_utf16();
	let units = s.to_utf16();
	let len = units.len();
	Ok(match name {
		"startsWith" | "endsWith" | "includes" => {
			if matches!(arg(0), Some(JsVal::RegExp(_))) {
				return Err(JsError::type_error(format!(
					"First argument to String.prototype.{name} must not be a regular expression"
				)));
			}
			let needle = arg_units(0);
			match name {
				"startsWith" => {
					let start = clamp_index(arg(1), len, 0);
					JsVal::Bool(units[start..].starts_with(&needle))
				}
				"endsWith" => {
					let end = clamp_index(arg(1), len, len);
					JsVal::Bool(units[..end].ends_with(&needle))
				}
				_ => {
					let start = clamp_index(arg(1), len, 0);
					JsVal::Bool(find_units(&units, &needle, start).is_some())
				}
			}
		}
		"indexOf" => {
			let start = clamp_index(arg(1), len, 0);
			JsVal::Num(find_units(&units, &arg_units(0), start).map(|i| i as f64).unwrap_or(-1.0))
		}
		"lastIndexOf" => {
			let from = match arg(1).map(JsVal::to_number) {
				Some(n) if !n.is_nan() => n.max(0.0) as usize,
				_ => len,
			};
			JsVal::Num(rfind_units(&units, &arg_units(0), from).map(|i| i as f64).unwrap_or(-1.0))
		}
		"toLowerCase" => JsVal::from(s.to_lossy().to_lowercase()),
		"toUpperCase" => JsVal::from(s.to_lossy().to_uppercase()),
		"trim" => JsVal::from(js_trim(&s.to_lossy()).to_string()),
		"trimStart" => JsVal::from(s.to_lossy().trim_start_matches(crate::js::number::is_js_whitespace).to_string()),
		"trimEnd" => JsVal::from(s.to_lossy().trim_end_matches(crate::js::number::is_js_whitespace).to_string()),
		"slice" => {
			let start = relative_index(arg(0), len, 0);
			let end = relative_index(arg(1), len, len);
			units_val(if start < end { &units[start..end] } else { &[] })
		}
		"substring" => {
			let a = clamp_index(arg(0), len, 0);
			let b = clamp_index(arg(1), len, len);
			let (start, end) = if a <= b { (a, b) } else { (b, a) };
			units_val(&units[start..end])
		}
		"charAt" | "charCodeAt" => {
			let n = arg(0).map(JsVal::to_number).unwrap_or(0.0);
			let n = if n.is_nan() { 0.0 } else { n.trunc() };
			let unit = if n >= 0.0 { units.get(n as usize).copied() } else { None };
			match (name, unit) {
				("charAt", Some(unit)) => units_val(&[unit]),
				("charAt", None) => JsVal::str(""),
				(_, Some(unit)) => JsVal::Num(unit as f64),
				(_, None) => JsVal::Num(f64::NAN),
			}
		}
		"at" => {
			let n = arg(0).map(JsVal::to_number).unwrap_or(0.0);
			let n = if n.is_nan() { 0.0 } else { n.trunc() };
			let index = if n < 0.0 { len as f64 + n } else { n };
			if index < 0.0 || index >= len as f64 {
				JsVal::Undefined
			} else {
				units_val(&units[index as usize..index as usize + 1])
			}
		}
		"split" => {
			let limit = match arg(1) {
				None | Some(JsVal::Undefined) => u32::MAX as usize,
				Some(value) => to_uint32(value.to_number()) as usize,
			};
			let parts: Vec<JsVal> = match arg(0) {
				None | Some(JsVal::Undefined) => vec![JsVal::Str(s.clone())],
				Some(JsVal::RegExp(regexp)) => regexp.split(&s.to_lossy()).into_iter().map(JsVal::from).collect(),
				Some(separator) => {
					let separator = separator.to_jstr().to_utf16();
					if separator.is_empty() {
						units.iter().map(|unit| units_val(&[*unit])).collect()
					} else {
						let mut parts = Vec::new();
						let mut start = 0;
						while let Some(found) = find_units(&units, &separator, start) {
							parts.push(units_val(&units[start..found]));
							start = found + separator.len();
						}
						parts.push(units_val(&units[start..]));
						parts
					}
				}
			};
			JsVal::Arr(Arc::new(parts.into_iter().take(limit).collect()))
		}
		"concat" => {
			let mut out = units;
			for value in args {
				out.extend(value.to_jstr().to_utf16());
			}
			units_val(&out)
		}
		"padStart" | "padEnd" => {
			let target = arg(0).map(JsVal::to_number).unwrap_or(0.0);
			let filler = match arg(1) {
				None | Some(JsVal::Undefined) => vec![b' ' as u16],
				Some(value) => value.to_jstr().to_utf16(),
			};
			let target = if target.is_nan() { 0 } else { target.max(0.0) as usize };
			if target <= len || filler.is_empty() {
				return Ok(JsVal::Str(s.clone()));
			}
			let pad: Vec<u16> = filler.iter().copied().cycle().take(target - len).collect();
			let out = if name == "padStart" {
				[pad, units].concat()
			} else {
				[units, pad].concat()
			};
			units_val(&out)
		}
		"repeat" => {
			let count = arg(0).map(JsVal::to_number).unwrap_or(0.0);
			if count < 0.0 || count.is_infinite() {
				return Err(JsError {
					kind: "RangeError",
					message: format!("Invalid count value: {}", number_to_string(count)),
				});
			}
			let count = if count.is_nan() { 0 } else { count as usize };
			units_val(&units.repeat(count))
		}
		"match" => {
			let regexp = match arg(0) {
				Some(JsVal::RegExp(regexp)) => regexp.clone(),
				None | Some(JsVal::Undefined) => Arc::new(JsRegExp::new("(?:)", "").map_err(JsError::syntax_error)?),
				Some(other) => Arc::new(JsRegExp::new(&other.to_js_string(), "").map_err(JsError::syntax_error)?),
			};
			regexp.match_str(&s.to_lossy())
		}
		_ => JsVal::Str(s.clone()),
	})
}

fn call_array_method(items: &[JsVal], name: &str, args: &[JsVal]) -> JsResult<JsVal> {
	let arg = |i: usize| args.get(i);
	let len = items.len();
	Ok(match name {
		"includes" => {
			let needle = arg(0).cloned().unwrap_or(JsVal::Undefined);
			JsVal::Bool(items.iter().any(|item| match (&needle, item) {
				(JsVal::Num(a), JsVal::Num(b)) if a.is_nan() && b.is_nan() => true,
				_ => strict_equals(&needle, item),
			}))
		}
		"indexOf" => {
			let needle = arg(0).cloned().unwrap_or(JsVal::Undefined);
			let start = relative_index(arg(1), len, 0);
			JsVal::Num(
				items
					.iter()
					.enumerate()
					.skip(start)
					.find(|(_, item)| strict_equals(&needle, item))
					.map(|(i, _)| i as f64)
					.unwrap_or(-1.0),
			)
		}
		"lastIndexOf" => {
			let needle = arg(0).cloned().unwrap_or(JsVal::Undefined);
			JsVal::Num(
				items
					.iter()
					.enumerate()
					.rev()
					.find(|(_, item)| strict_equals(&needle, item))
					.map(|(i, _)| i as f64)
					.unwrap_or(-1.0),
			)
		}
		"join" => {
			let separator = match arg(0) {
				None | Some(JsVal::Undefined) => ",".to_string(),
				Some(value) => value.to_js_string(),
			};
			JsVal::from(join_values(items.iter().cloned(), &separator))
		}
		"slice" => {
			let start = relative_index(arg(0), len, 0);
			let end = relative_index(arg(1), len, len);
			JsVal::Arr(Arc::new(if start < end { items[start..end].to_vec() } else { Vec::new() }))
		}
		"at" => {
			let n = arg(0).map(JsVal::to_number).unwrap_or(0.0);
			let n = if n.is_nan() { 0.0 } else { n.trunc() };
			let index = if n < 0.0 { len as f64 + n } else { n };
			if index < 0.0 || index >= len as f64 {
				JsVal::Undefined
			} else {
				items[index as usize].clone()
			}
		}
		"concat" => {
			let mut out = items.to_vec();
			for value in args {
				match value {
					JsVal::Json(Value::Array(more)) => out.extend(more.iter().map(JsVal::from)),
					JsVal::Arr(more) => out.extend(more.iter().cloned()),
					other => out.push(other.clone()),
				}
			}
			JsVal::Arr(Arc::new(out))
		}
		_ => JsVal::from(join_values(items.iter().cloned(), ",")),
	})
}
