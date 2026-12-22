//! Port of jsonpath-plus 10.4.0 (`JSONPath({path, json})` with the default
//! options: `resultType: "value"`, `wrap: true`, `eval: "safe"`).
//!
//! Filter scripts run through a port of jsep 1.4.0 and jsonpath-plus'
//! `SafeEval`. Script ASTs are not cached across calls.

pub mod jsep;
pub mod regexp;
pub mod safe_eval;
pub mod value;

use std::sync::LazyLock;

use regexp::JsRegExp;
pub use value::{JsError, JsResult, JsVal};

use crate::js::json::Value;
use crate::js::number::{is_array_index, parse_int};

/// `JSONPath({ path, json })`. `None` is the library's `undefined` (falsy
/// `json`); otherwise the matched values in document order.
pub fn json_path(path: &str, json: &Value) -> JsResult<Option<Vec<Value>>> {
	if !truthy(json) {
		return Ok(None);
	}
	let mut expr_list = to_path_array(path)?;
	if expr_list.len() > 1 && is_str(&expr_list[0], "$") {
		expr_list.remove(0);
	}
	let mut tracer = Tracer {
		root: json,
		has_parent_selector: false,
	};
	let traced = tracer.trace(&expr_list, json, vec![JsVal::str("$")], &Value::Null, &JsVal::Null, false, false)?;
	let Trace::Many(entries) = traced else {
		return Err(JsError::type_error("this._trace(...).filter is not a function"));
	};
	Ok(Some(
		entries
			.into_iter()
			.filter_map(|entry| match entry {
				Entry::Ret(ret) => Some(ret.value),
				_ => None,
			})
			.collect(),
	))
}

/// Keys of `Object.prototype`: `JSONPath.cache[expr]` finds these instead of
/// a cached path array and the subsequent `.concat()` throws.
const OBJECT_PROTOTYPE_KEYS: &[&str] = &[
	"constructor",
	"__proto__",
	"__defineGetter__",
	"__defineSetter__",
	"__lookupGetter__",
	"__lookupSetter__",
	"hasOwnProperty",
	"isPrototypeOf",
	"propertyIsEnumerable",
	"toLocaleString",
	"toString",
	"valueOf",
];

fn js_regex(pattern: &str) -> JsRegExp {
	JsRegExp::new(pattern, "u").expect("valid built-in regex")
}

static TYPE_OPERATORS: LazyLock<JsRegExp> = LazyLock::new(|| {
	js_regex(r"@(?:null|boolean|number|string|integer|undefined|nonFinite|scalar|array|object|function|other)\(\)")
});
static PARENTHETICAL: LazyLock<JsRegExp> = LazyLock::new(|| js_regex(r"[['](\??\(.*?\))[\]'](?!.\])"));
static QUOTED_PROPERTY: LazyLock<JsRegExp> = LazyLock::new(|| js_regex(r#"\[['"]([^'\]]*)['"]\]"#));
static PROPERTY_BOUNDARY: LazyLock<JsRegExp> = LazyLock::new(|| js_regex(r#"['"]?\.['"]?(?![^[]*\])|\[['"]?"#));
static PARENT_OPERATOR: LazyLock<JsRegExp> = LazyLock::new(|| js_regex(r"(?:;)?(\^+)(?:;)?"));
static DESCENDANTS: LazyLock<JsRegExp> = LazyLock::new(|| js_regex(";;;|;;"));
static TRAILING: LazyLock<JsRegExp> = LazyLock::new(|| js_regex(r";$|'?\]|'$"));
static SUBX_REF: LazyLock<JsRegExp> = LazyLock::new(|| js_regex(r"#(\d+)"));
static SLICE: LazyLock<JsRegExp> = LazyLock::new(|| js_regex(r"^(-?\d*):(-?\d*):?(\d*)$"));
static NESTED_FILTER: LazyLock<JsRegExp> = LazyLock::new(|| js_regex(r"@.?([^?]*)[['](\??\(.*?\))(?!.\)\])[\]']"));
static SCRIPT_VALUE: LazyLock<JsRegExp> = LazyLock::new(|| js_regex(r"@([.\s)[])"));
static PATH_SKIP: LazyLock<JsRegExp> = LazyLock::new(|| js_regex(r"^(~|\^|@.*?\(\))$"));
static PATH_INDEX: LazyLock<JsRegExp> = LazyLock::new(|| js_regex(r"^[0-9*]+$"));

fn replace_all(regex: &JsRegExp, input: &str, mut f: impl FnMut(&fancy_regex::Captures) -> String) -> String {
	regex.regex().replace_all(input, |caps: &fancy_regex::Captures| f(caps)).into_owned()
}

/// `JSONPath.toPathArray(expr)`.
pub fn to_path_array(expr: &str) -> JsResult<Vec<JsVal>> {
	if OBJECT_PROTOTYPE_KEYS.contains(&expr) {
		return Err(JsError::type_error("cache[expr].concat is not a function"));
	}
	let mut subx: Vec<String> = Vec::new();
	let normalized = replace_all(&TYPE_OPERATORS, expr, |caps| format!(";{};", &caps[0]));
	let normalized = replace_all(&PARENTHETICAL, &normalized, |caps| {
		subx.push(caps[1].to_string());
		format!("[#{}]", subx.len() - 1)
	});
	let normalized = replace_all(&QUOTED_PROPERTY, &normalized, |caps| {
		format!("['{}']", caps[1].replace('.', "%@%").replace('~', "%%@@%%"))
	});
	let normalized = normalized.replace('~', ";~;");
	let normalized = replace_all(&PROPERTY_BOUNDARY, &normalized, |_| ";".into());
	let normalized = normalized.replace("%@%", ".").replace("%%@@%%", "~");
	let normalized = replace_all(&PARENT_OPERATOR, &normalized, |caps| {
		let ups: Vec<&str> = caps[1].split("").filter(|s| !s.is_empty()).collect();
		format!(";{};", ups.join(";"))
	});
	let normalized = replace_all(&DESCENDANTS, &normalized, |_| ";..;".into());
	let normalized = replace_all(&TRAILING, &normalized, |_| String::new());

	Ok(normalized
		.split(';')
		.map(|exp| match SUBX_REF.regex().captures(exp).ok().flatten() {
			Some(caps) => {
				let index: usize = caps[1].parse().unwrap_or(usize::MAX);
				subx.get(index).map(|s| JsVal::str(s)).unwrap_or(JsVal::Undefined)
			}
			None => JsVal::str(exp),
		})
		.collect())
}

/// `JSONPath.toPathString(pathArr)`.
pub fn to_path_string(path: &[JsVal]) -> String {
	let mut p = String::from("$");
	for item in path.iter().skip(1) {
		let item = item.to_js_string();
		if !PATH_SKIP.is_match(&item) {
			if PATH_INDEX.is_match(&item) {
				p.push_str(&format!("[{item}]"));
			} else {
				p.push_str(&format!("['{item}']"));
			}
		}
	}
	p
}

struct RetObj {
	value: Value,
}

enum Entry {
	Ret(RetObj),
	Parent { path: Vec<JsVal>, expr: Vec<JsVal> },
	Undefined,
}

enum Trace {
	One(Entry),
	Many(Vec<Entry>),
}

fn truthy(value: &Value) -> bool {
	match value {
		Value::Null => false,
		Value::Bool(b) => *b,
		Value::Number(n) => *n != 0.0 && !n.is_nan(),
		Value::String(s) => !s.is_empty(),
		Value::Array(_) | Value::Object(_) => true,
	}
}

fn is_str(value: &JsVal, s: &str) -> bool {
	matches!(value, JsVal::Str(v) if v.as_str() == Some(s))
}

/// `Object.hasOwn(val, key) ? val[key] : <none>`.
fn own(val: &Value, key: &str) -> Option<Value> {
	match val {
		Value::Object(object) => object.get(key).cloned(),
		Value::Array(items) => {
			if key == "length" {
				return Some(Value::Number(items.len() as f64));
			}
			is_array_index(key).and_then(|i| items.get(i as usize).cloned())
		}
		Value::String(s) => {
			if key == "length" {
				return Some(Value::Number(s.utf16_len() as f64));
			}
			let index = is_array_index(key)? as usize;
			let units = s.to_utf16();
			units.get(index).map(|unit| Value::String(crate::js::json::JStr::from_utf16(&[*unit])))
		}
		_ => None,
	}
}

/// `val[m]` for a key produced by `_walk`.
fn child(val: &Value, m: &JsVal) -> Value {
	own(val, &m.to_js_string()).unwrap_or(Value::Null)
}

fn walk_keys(val: &Value) -> Vec<JsVal> {
	match val {
		Value::Array(items) => (0..items.len()).map(|i| JsVal::Num(i as f64)).collect(),
		Value::Object(object) => object.keys().map(|k| JsVal::Str(k.clone())).collect(),
		_ => Vec::new(),
	}
}

fn push(path: &[JsVal], item: JsVal) -> Vec<JsVal> {
	let mut out = path.to_vec();
	out.push(item);
	out
}

fn unshift(item: JsVal, rest: &[JsVal]) -> Vec<JsVal> {
	let mut out = Vec::with_capacity(rest.len() + 1);
	out.push(item);
	out.extend_from_slice(rest);
	out
}

fn js_slice_units(s: &str, start: usize, end_from_back: usize) -> String {
	let units: Vec<u16> = s.encode_utf16().collect();
	let end = units.len().saturating_sub(end_from_back);
	if start >= end {
		return String::new();
	}
	String::from_utf16_lossy(&units[start..end])
}

struct Tracer<'a> {
	root: &'a Value,
	has_parent_selector: bool,
}

impl Tracer<'_> {
	#[allow(clippy::too_many_arguments)]
	fn trace(
		&mut self,
		expr: &[JsVal],
		val: &Value,
		path: Vec<JsVal>,
		parent: &Value,
		parent_prop: &JsVal,
		has_arr_expr: bool,
		literal_priority: bool,
	) -> JsResult<Trace> {
		if expr.is_empty() {
			return Ok(Trace::One(Entry::Ret(RetObj {
				value: val.clone(),
			})));
		}
		let loc = &expr[0];
		let x = &expr[1..];
		let mut ret: Vec<Entry> = Vec::new();
		let add_ret = |ret: &mut Vec<Entry>, traced: Trace| match traced {
			Trace::One(entry) => ret.push(entry),
			Trace::Many(entries) => ret.extend(entries),
		};
		let loc_key = loc.to_js_string();
		let loc_str = loc.as_str().map(|s| s.to_lossy().into_owned());

		let direct = if loc_str.is_none() || literal_priority {
			if truthy(val) {
				own(val, &loc_key)
			} else {
				None
			}
		} else {
			None
		};

		if let Some(next) = direct {
			let traced = self.trace(x, &next, push(&path, loc.clone()), val, loc, has_arr_expr, false)?;
			add_ret(&mut ret, traced);
		} else if loc_str.as_deref() == Some("*") {
			for m in walk_keys(val) {
				let next = child(val, &m);
				let traced = self.trace(x, &next, push(&path, m.clone()), val, &m, true, true)?;
				add_ret(&mut ret, traced);
			}
		} else if loc_str.as_deref() == Some("..") {
			let traced = self.trace(x, val, path.clone(), parent, parent_prop, has_arr_expr, false)?;
			add_ret(&mut ret, traced);
			for m in walk_keys(val) {
				let next = child(val, &m);
				if matches!(next, Value::Null | Value::Array(_) | Value::Object(_)) {
					let traced = self.trace(expr, &next, push(&path, m.clone()), val, &m, true, false)?;
					add_ret(&mut ret, traced);
				}
			}
		} else if loc_str.as_deref() == Some("^") {
			self.has_parent_selector = true;
			let mut parent_path = path;
			parent_path.pop();
			return Ok(Trace::One(Entry::Parent {
				path: parent_path,
				expr: x.to_vec(),
			}));
		} else if loc_str.as_deref() == Some("~") {
			let value = match parent_prop {
				JsVal::Num(n) => Value::Number(*n),
				JsVal::Str(s) => Value::String(s.clone()),
				_ => Value::Null,
			};
			return Ok(Trace::One(Entry::Ret(RetObj {
				value,
			})));
		} else if loc_str.as_deref() == Some("$") {
			let traced = self.trace(x, val, path, &Value::Null, &JsVal::Null, has_arr_expr, false)?;
			add_ret(&mut ret, traced);
		} else if SLICE.is_match(&loc_key) {
			let traced = self.slice(&loc_key, x, val, &path, parent, parent_prop)?;
			add_ret(&mut ret, traced);
		} else {
			let Some(loc_str) = loc_str else {
				return self.non_string_loc(loc, x, val, path, parent, parent_prop, has_arr_expr, literal_priority, ret);
			};
			let first_unit = loc_str.encode_utf16().next();
			if loc_str.starts_with("?(") {
				self.filter(&loc_str, x, val, &path, parent, parent_prop, &mut ret)?;
			} else if first_unit == Some(b'(' as u16) {
				let mut parent_path = path.clone();
				let last = parent_path.pop().unwrap_or(JsVal::Undefined);
				let key = self.eval(&loc_str, val, &last, &parent_path, parent, parent_prop)?;
				let traced =
					self.trace(&unshift(key, x), val, path.clone(), parent, parent_prop, has_arr_expr, false)?;
				add_ret(&mut ret, traced);
			} else if first_unit == Some(b'@' as u16) {
				let value_type = js_slice_units(&loc_str, 1, 2);
				let add_type = match value_type.as_str() {
					"scalar" => !truthy(val) || !matches!(val, Value::Array(_) | Value::Object(_)),
					"boolean" | "string" => val.type_of() == value_type,
					"undefined" | "function" | "nonFinite" => false,
					"integer" => matches!(val, Value::Number(n) if n.is_finite() && n % 1.0 == 0.0),
					"number" => matches!(val, Value::Number(n) if n.is_finite()),
					"object" => matches!(val, Value::Array(_) | Value::Object(_)),
					"array" => matches!(val, Value::Array(_)),
					"null" => val.is_null(),
					"other" => {
						return Err(JsError::type_error(
							"You must supply an otherTypeCallback callback option with the @other() operator.",
						))
					}
					other => return Err(JsError::type_error(format!("Unknown value type {other}"))),
				};
				if add_type {
					return Ok(Trace::One(Entry::Ret(RetObj {
						value: val.clone(),
					})));
				}
			} else if first_unit == Some(b'`' as u16) && truthy(val) && own(val, &js_slice_units(&loc_str, 1, 0)).is_some()
			{
				let prop = js_slice_units(&loc_str, 1, 0);
				let next = own(val, &prop).unwrap_or(Value::Null);
				let key = JsVal::str(&prop);
				let traced = self.trace(x, &next, push(&path, key.clone()), val, &key, has_arr_expr, true)?;
				add_ret(&mut ret, traced);
			} else if loc_str.contains(',') {
				for part in loc_str.split(',') {
					let traced =
						self.trace(&unshift(JsVal::str(part), x), val, path.clone(), parent, parent_prop, true, false)?;
					add_ret(&mut ret, traced);
				}
			} else if !literal_priority && truthy(val) {
				if let Some(next) = own(val, &loc_str) {
					let traced = self.trace(x, &next, push(&path, loc.clone()), val, loc, has_arr_expr, true)?;
					add_ret(&mut ret, traced);
				}
			}
		}
		self.resolve_parents(ret, val, parent, parent_prop, has_arr_expr)
	}

	/// The tail of `_trace` for a `loc` that is not a string (only reachable
	/// through `[(expr)]` results).
	#[allow(clippy::too_many_arguments)]
	fn non_string_loc(
		&mut self,
		loc: &JsVal,
		x: &[JsVal],
		val: &Value,
		path: Vec<JsVal>,
		parent: &Value,
		parent_prop: &JsVal,
		has_arr_expr: bool,
		literal_priority: bool,
		mut ret: Vec<Entry>,
	) -> JsResult<Trace> {
		match loc {
			JsVal::Undefined | JsVal::Null => {
				return Err(JsError::type_error(format!(
					"Cannot read properties of {} (reading 'indexOf')",
					loc.to_js_string()
				)))
			}
			JsVal::Arr(_) | JsVal::Json(Value::Array(_)) => {}
			_ => return Err(JsError::type_error("loc.indexOf is not a function")),
		}
		if !literal_priority && truthy(val) {
			if let Some(next) = own(val, &loc.to_js_string()) {
				let traced = self.trace(x, &next, push(&path, loc.clone()), val, loc, has_arr_expr, true)?;
				match traced {
					Trace::One(entry) => ret.push(entry),
					Trace::Many(entries) => ret.extend(entries),
				}
			}
		}
		self.resolve_parents(ret, val, parent, parent_prop, has_arr_expr)
	}

	fn resolve_parents(
		&mut self,
		mut ret: Vec<Entry>,
		val: &Value,
		parent: &Value,
		parent_prop: &JsVal,
		has_arr_expr: bool,
	) -> JsResult<Trace> {
		if self.has_parent_selector {
			let mut t = 0;
			while t < ret.len() {
				if let Entry::Parent { path, expr } = &ret[t] {
					let (path, expr) = (path.clone(), expr.clone());
					match self.trace(&expr, val, path, parent, parent_prop, has_arr_expr, false)? {
						Trace::Many(entries) => {
							let mut entries = entries.into_iter();
							ret[t] = entries.next().unwrap_or(Entry::Undefined);
							for entry in entries {
								t += 1;
								ret.insert(t, entry);
							}
						}
						Trace::One(entry) => ret[t] = entry,
					}
				}
				t += 1;
			}
		}
		Ok(Trace::Many(ret))
	}

	#[allow(clippy::too_many_arguments)]
	fn filter(
		&mut self,
		loc: &str,
		x: &[JsVal],
		val: &Value,
		path: &[JsVal],
		parent: &Value,
		parent_prop: &JsVal,
		ret: &mut Vec<Entry>,
	) -> JsResult<()> {
		let safe_loc = match loc.strip_prefix("?(").and_then(|rest| rest.strip_suffix(')')) {
			Some(inner) if !inner.contains(['\n', '\r', '\u{2028}', '\u{2029}']) => inner.to_string(),
			_ => loc.to_string(),
		};
		let nested = match NESTED_FILTER.exec(&safe_loc) {
			JsVal::Arr(groups) => Some((groups[1].to_js_string(), groups[2].to_js_string())),
			_ => None,
		};
		for m in walk_keys(val) {
			let item = child(val, &m);
			if let Some((property, nested_expr)) = &nested {
				let nvalue = if property.is_empty() {
					item.clone()
				} else {
					if item.is_null() {
						return Err(JsError::type_error(format!("Cannot read properties of null (reading '{property}')")));
					}
					own(&item, property).unwrap_or(Value::Null)
				};
				let npath = [JsVal::str(nested_expr)];
				let found = match self.trace(&npath, &nvalue, path.to_vec(), parent, parent_prop, true, false)? {
					Trace::Many(entries) => !entries.is_empty(),
					Trace::One(_) => false,
				};
				if found {
					let traced = self.trace(x, &item, push(path, m.clone()), val, &m, true, false)?;
					match traced {
						Trace::One(entry) => ret.push(entry),
						Trace::Many(entries) => ret.extend(entries),
					}
				}
			} else if self.eval(&safe_loc, &item, &m, path, parent, parent_prop)?.truthy() {
				let traced = self.trace(x, &item, push(path, m.clone()), val, &m, true, false)?;
				match traced {
					Trace::One(entry) => ret.push(entry),
					Trace::Many(entries) => ret.extend(entries),
				}
			}
		}
		Ok(())
	}

	fn slice(
		&mut self,
		loc: &str,
		expr: &[JsVal],
		val: &Value,
		path: &[JsVal],
		parent: &Value,
		parent_prop: &JsVal,
	) -> JsResult<Trace> {
		let Value::Array(items) = val else {
			return Ok(Trace::One(Entry::Undefined));
		};
		let len = items.len() as f64;
		let parts: Vec<&str> = loc.split(':').collect();
		let part = |i: usize, default: f64| {
			let n = parts.get(i).filter(|p| !p.is_empty()).map(|p| parse_int(p, None)).unwrap_or(0.0);
			if n == 0.0 || n.is_nan() {
				default
			} else {
				n
			}
		};
		let step = part(2, 1.0);
		let mut start = part(0, 0.0);
		let mut end = part(1, len);
		start = if start < 0.0 { (start + len).max(0.0) } else { start.min(len) };
		end = if end < 0.0 { (end + len).max(0.0) } else { end.min(len) };
		let mut ret = Vec::new();
		let mut i = start;
		while i < end {
			if let Trace::Many(entries) =
				self.trace(&unshift(JsVal::Num(i), expr), val, path.to_vec(), parent, parent_prop, true, false)?
			{
				ret.extend(entries);
			}
			i += step;
		}
		Ok(Trace::Many(ret))
	}

	/// `JSONPath.prototype._eval` with the safe evaluator.
	fn eval(
		&mut self,
		code: &str,
		v: &Value,
		vname: &JsVal,
		path: &[JsVal],
		parent: &Value,
		parent_prop: &JsVal,
	) -> JsResult<JsVal> {
		let mut subs = safe_eval::Subs::new();
		subs.insert("_$_parentProperty".into(), parent_prop.clone());
		subs.insert("_$_parent".into(), JsVal::from(parent));
		subs.insert("_$_property".into(), vname.clone());
		subs.insert("_$_root".into(), JsVal::from(self.root));
		subs.insert("_$_v".into(), JsVal::from(v));
		let contains_path = code.contains("@path");
		if contains_path {
			subs.insert("_$_path".into(), JsVal::from(to_path_string(&push(path, vname.clone()))));
		}
		let script = code
			.replace("@parentProperty", "_$_parentProperty")
			.replace("@parent", "_$_parent")
			.replace("@property", "_$_property")
			.replace("@root", "_$_root");
		let mut script = replace_all(&SCRIPT_VALUE, &script, |caps| format!("_$_v{}", &caps[1]));
		if contains_path {
			script = script.replace("@path", "_$_path");
		}
		let ast = jsep::parse(&script)?;
		safe_eval::eval_ast(&ast, Some(&mut subs))
			.map_err(|error| JsError::error(format!("jsonPath: {}: {code}", error.message)))
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::js::json::{parse, stringify};

	const DOC: &str = r#"{"data":{"price":42.5,"items":[{"id":1,"v":"x"},{"id":2,"v":"y"},{"id":3,"v":"z"}],"name":"Tatooine","flag":true,"none":null},"list":[10,20,30,40,50]}"#;

	fn query(path: &str) -> String {
		let doc = parse(DOC).unwrap();
		stringify(&Value::array(json_path(path, &doc).unwrap().unwrap()))
	}

	fn query_err(path: &str) -> String {
		let doc = parse(DOC).unwrap();
		json_path(path, &doc).unwrap_err().to_string()
	}

	#[test]
	fn basic_selectors() {
		assert_eq!(query("$..id"), "[1,2,3]");
		assert_eq!(query("$.data.items[?(@.id > 1)].v"), r#"["y","z"]"#);
		assert_eq!(query("$.list[1:3]"), "[20,30]");
		assert_eq!(query("$.list[-1:]"), "[50]");
		assert_eq!(query("$.list[::2]"), "[10,30,50]");
		assert_eq!(query("$.nope"), "[]");
		assert_eq!(query("$.data.name.length"), "[8]");
		assert_eq!(query("$.data.name[0]"), r#"["T"]"#);
		assert_eq!(query("$.list.length"), "[5]");
		assert_eq!(query("$.list[(@.length-1)]"), "[50]");
		assert_eq!(query("$.list[0,2,4]"), "[10,30,50]");
		assert_eq!(query("$['data']['name']"), r#"["Tatooine"]"#);
		assert_eq!(query("$.data.constructor"), "[]");
		assert_eq!(query(""), "[]");
	}

	#[test]
	fn operators_and_types() {
		assert_eq!(query("$.data.*~"), r#"["price","items","name","flag","none"]"#);
		assert_eq!(query("$.list.*~"), "[0,1,2,3,4]");
		assert_eq!(query("$.data.items[0]^"), r#"[[{"id":1,"v":"x"},{"id":2,"v":"y"},{"id":3,"v":"z"}]]"#);
		assert_eq!(query("$..*@number()"), "[42.5,1,2,3,10,20,30,40,50]");
		assert_eq!(
			query("$..*"),
			stringify(
				&parse(
					r#"[{"price":42.5,"items":[{"id":1,"v":"x"},{"id":2,"v":"y"},{"id":3,"v":"z"}],"name":"Tatooine","flag":true,"none":null},[10,20,30,40,50],42.5,[{"id":1,"v":"x"},{"id":2,"v":"y"},{"id":3,"v":"z"}],"Tatooine",true,null,{"id":1,"v":"x"},{"id":2,"v":"y"},{"id":3,"v":"z"},1,"x",2,"y",3,"z",10,20,30,40,50]"#
				)
				.unwrap()
			)
		);
		let descendants = r#"[{"data":{"price":42.5,"items":[{"id":1,"v":"x"},{"id":2,"v":"y"},{"id":3,"v":"z"}],"name":"Tatooine","flag":true,"none":null},"list":[10,20,30,40,50]},{"price":42.5,"items":[{"id":1,"v":"x"},{"id":2,"v":"y"},{"id":3,"v":"z"}],"name":"Tatooine","flag":true,"none":null},[{"id":1,"v":"x"},{"id":2,"v":"y"},{"id":3,"v":"z"}],{"id":1,"v":"x"},{"id":2,"v":"y"},{"id":3,"v":"z"},null,[10,20,30,40,50]]"#;
		assert_eq!(query("$.["), descendants);
		assert_eq!(query("$.."), descendants);
	}

	#[test]
	fn filters() {
		assert_eq!(
			query("$.data.items[?(@.v == 'y' || @.id === 3)]"),
			r#"[{"id":2,"v":"y"},{"id":3,"v":"z"}]"#
		);
		assert_eq!(query("$.data.items[?(@.v.startsWith('x'))].id"), "[1]");
		assert_eq!(query("$.list[?(@ > 20 && @ < 50)]"), "[30,40]");
		assert_eq!(query("$.data.items[?(@.v.match(/[xy]/))].id"), "[1,2]");
		assert_eq!(query("$.data.items[?(/^Y$/i.test(@.v))].id"), "[2]");
		assert_eq!(query("$.data.items[?(@.id, 0)]"), "[]");
		assert_eq!(query(r#"$.data.items[?(@.v + 1 == "x1")].id"#), "[1]");
		assert_eq!(query("$.list[?(@ % 20 === 0)]"), "[20,40]");
		assert_eq!(query("$.list[?(@property > 2)]"), "[40,50]");
		assert_eq!(query("$.data.items[?(@path === \"$['data']['items'][1]\")].id"), "[2]");
		assert_eq!(query("$.data.items[?(@root.list.length === 5 && @.id === 3)].id"), "[3]");
	}

	#[test]
	fn errors() {
		assert_eq!(query_err("$.data.items[?(@)]"), "Error: Unexpected \"@\" at character 0");
		assert_eq!(
			query_err("$.data.items[?(@.nope.x)]"),
			"Error: jsonPath: Cannot read properties of undefined (reading 'x'): @.nope.x"
		);
		assert_eq!(query_err("$~"), "TypeError: this._trace(...).filter is not a function");
		assert_eq!(query_err("$.data[?(@.x ?? 1)]"), "Error: jsonPath: {(intermediate value)}[ast.operator] is not a function: @.x ?? 1");
	}

	#[test]
	fn falsy_root_is_undefined() {
		assert!(json_path("$", &Value::Null).unwrap().is_none());
		assert!(json_path("$", &Value::Number(0.0)).unwrap().is_none());
		assert_eq!(stringify(&Value::array(json_path("$", &Value::Number(1.0)).unwrap().unwrap())), "[1]");
	}

	#[test]
	fn path_array_and_string() {
		let items: Vec<String> = to_path_array("$.a['b.c'][0]..d[?(@.x)]^~")
			.unwrap()
			.iter()
			.map(JsVal::to_js_string)
			.collect();
		assert_eq!(items, ["$", "a", "b.c", "0", "..", "d", "?(@.x)", "^", "~"]);
		assert_eq!(to_path_string(&[JsVal::str("$"), JsVal::str("a"), JsVal::Num(0.0), JsVal::str("~")]), "$['a'][0]");
	}
}
