//! A small validation engine with valibot 1.1 semantics over [`Value`].
//!
//! Only the schemas and actions the config needs are implemented. Running a
//! schema yields the output value (defaults applied, unknown keys dropped by
//! `object`) and the issues, in valibot's order and with valibot's messages.
//! `transform` actions may "throw", which aborts the whole parse like an
//! exception escaping `v.safeParse` does in JavaScript.

use std::sync::Arc;

use super::json::{Object, Value};
use super::number::{is_array_index, is_integer, number_to_string};

/// Message override: a fixed string or a function of the issue.
#[derive(Clone)]
pub enum Msg {
	Static(String),
	Dynamic(Arc<dyn Fn(&Issue) -> String + Send + Sync>),
}

impl From<&str> for Msg {
	fn from(s: &str) -> Self {
		Msg::Static(s.to_string())
	}
}

impl From<String> for Msg {
	fn from(s: String) -> Self {
		Msg::Static(s)
	}
}

/// `Some(Msg)` shorthand for message arguments.
pub fn msg(s: impl Into<Msg>) -> Option<Msg> {
	Some(s.into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueKind {
	Schema,
	Validation,
	Transformation,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PathKey {
	Key(String),
	Index(usize),
}

impl std::fmt::Display for PathKey {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			PathKey::Key(key) => f.write_str(key),
			PathKey::Index(index) => write!(f, "{index}"),
		}
	}
}

#[derive(Clone, Debug)]
pub struct Issue {
	pub kind: IssueKind,
	pub type_: &'static str,
	/// `None` is JavaScript `undefined`.
	pub input: Option<Value>,
	pub expected: Option<String>,
	pub received: String,
	pub message: String,
	/// Outermost key first. Empty means valibot left `path` undefined.
	pub path: Vec<PathKey>,
	pub issues: Option<Vec<Issue>>,
}

impl Issue {
	/// `"." + keys.join(".")`, or `"undefined"` for root issues, as the
	/// config parser's `path.reduce(...)` produces.
	pub fn dotted_path(&self) -> String {
		if self.path.is_empty() {
			return "undefined".to_string();
		}
		let mut out = String::new();
		for key in &self.path {
			out.push('.');
			out.push_str(&key.to_string());
		}
		out
	}
}

/// An exception thrown from inside a schema (e.g. a `transform`), carrying
/// the `Error` message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Thrown(pub String);

pub type CheckFn = Arc<dyn Fn(&Value) -> bool + Send + Sync>;
pub type TransformFn = Arc<dyn Fn(Option<Value>) -> Result<Option<Value>, Thrown> + Send + Sync>;
pub type DefaultFn = Arc<dyn Fn() -> Value + Send + Sync>;

#[derive(Clone)]
pub enum Action {
	MinLength(usize, Option<Msg>),
	Length(usize, Option<Msg>),
	Regex(regex::Regex, Option<Msg>),
	Check(CheckFn, Option<Msg>),
	Integer(Option<Msg>),
	MinValue(f64, Option<Msg>),
	MaxValue(f64, Option<Msg>),
	NotValue(Value, Option<Msg>),
	StartsWith(String, Option<Msg>),
	Transform(TransformFn),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectKind {
	Object,
	Strict,
	Loose,
}

#[derive(Clone)]
pub enum Schema {
	String(Option<Msg>),
	Number(Option<Msg>),
	Boolean(Option<Msg>),
	Null(Option<Msg>),
	Unknown,
	Literal(Value, Option<Msg>),
	Picklist(Vec<Value>, Option<Msg>),
	Array(Box<Schema>, Option<Msg>),
	Tuple(Vec<Schema>, Option<Msg>),
	Record(Box<Schema>, Box<Schema>, Option<Msg>),
	Object(ObjectKind, Vec<(String, Schema)>, Option<Msg>),
	Optional(Box<Schema>, Option<DefaultFn>),
	Nullable(Box<Schema>, Option<DefaultFn>),
	Union(Vec<Schema>, Option<Msg>),
	Variant(String, Vec<Schema>, Option<Msg>),
	/// `maybe(schema)` from `@seda-protocol/utils/valibot`: optional, output
	/// is true-myth's `Maybe` in its `toJSON` shape.
	Maybe(Box<Schema>),
	Pipe(Box<Schema>, Vec<Action>),
}

// ---------------------------------------------------------------------------
// Constructors mirroring valibot's API
// ---------------------------------------------------------------------------

pub fn string() -> Schema {
	Schema::String(None)
}
pub fn number() -> Schema {
	Schema::Number(None)
}
pub fn boolean() -> Schema {
	Schema::Boolean(None)
}
pub fn null() -> Schema {
	Schema::Null(None)
}
pub fn unknown() -> Schema {
	Schema::Unknown
}
pub fn literal(value: impl Into<Value>) -> Schema {
	Schema::Literal(value.into(), None)
}
pub fn picklist(options: &[&str]) -> Schema {
	Schema::Picklist(options.iter().map(|option| Value::from(*option)).collect(), None)
}
pub fn array(item: Schema) -> Schema {
	Schema::Array(Box::new(item), None)
}
pub fn tuple(items: Vec<Schema>) -> Schema {
	Schema::Tuple(items, None)
}
pub fn record(key: Schema, value: Schema) -> Schema {
	Schema::Record(Box::new(key), Box::new(value), None)
}
pub fn object(entries: Vec<(&str, Schema)>) -> Schema {
	Schema::Object(ObjectKind::Object, own_entries(entries), None)
}
pub fn strict_object(entries: Vec<(&str, Schema)>, message: Option<Msg>) -> Schema {
	Schema::Object(ObjectKind::Strict, own_entries(entries), message)
}
pub fn loose_object(entries: Vec<(&str, Schema)>) -> Schema {
	Schema::Object(ObjectKind::Loose, own_entries(entries), None)
}
pub fn optional(wrapped: Schema) -> Schema {
	Schema::Optional(Box::new(wrapped), None)
}
pub fn optional_default(wrapped: Schema, default: impl Into<Value>) -> Schema {
	let default = default.into();
	Schema::Optional(Box::new(wrapped), Some(Arc::new(move || default.clone())))
}
pub fn nullable(wrapped: Schema) -> Schema {
	Schema::Nullable(Box::new(wrapped), None)
}
pub fn union(options: Vec<Schema>) -> Schema {
	Schema::Union(options, None)
}
pub fn variant(key: &str, options: Vec<Schema>) -> Schema {
	Schema::Variant(key.to_string(), options, None)
}
pub fn maybe(wrapped: Schema) -> Schema {
	Schema::Maybe(Box::new(wrapped))
}
pub fn pipe(schema: Schema, actions: Vec<Action>) -> Schema {
	Schema::Pipe(Box::new(schema), actions)
}

pub fn min_length(requirement: usize, message: Option<Msg>) -> Action {
	Action::MinLength(requirement, message)
}
pub fn length(requirement: usize, message: Option<Msg>) -> Action {
	Action::Length(requirement, message)
}
/// `v.regex`; `pattern` must be valid for the `regex` crate.
pub fn regex(pattern: &str, message: Option<Msg>) -> Action {
	Action::Regex(regex::Regex::new(pattern).expect("valid schema regex"), message)
}
pub fn check(requirement: impl Fn(&Value) -> bool + Send + Sync + 'static, message: Option<Msg>) -> Action {
	Action::Check(Arc::new(requirement), message)
}
pub fn integer(message: Option<Msg>) -> Action {
	Action::Integer(message)
}
pub fn min_value(requirement: f64, message: Option<Msg>) -> Action {
	Action::MinValue(requirement, message)
}
pub fn max_value(requirement: f64, message: Option<Msg>) -> Action {
	Action::MaxValue(requirement, message)
}
pub fn not_value(requirement: impl Into<Value>, message: Option<Msg>) -> Action {
	Action::NotValue(requirement.into(), message)
}
pub fn starts_with(requirement: &str, message: Option<Msg>) -> Action {
	Action::StartsWith(requirement.to_string(), message)
}
pub fn transform(
	operation: impl Fn(Option<Value>) -> Result<Option<Value>, Thrown> + Send + Sync + 'static,
) -> Action {
	Action::Transform(Arc::new(operation))
}

/// Like a JS object literal: a repeated key keeps its first position and
/// takes the last schema (`{ ...base.entries, key: override }`).
fn own_entries(entries: Vec<(&str, Schema)>) -> Vec<(String, Schema)> {
	let mut out: Vec<(String, Schema)> = Vec::with_capacity(entries.len());
	for (key, schema) in entries {
		match out.iter_mut().find(|(existing, _)| existing == key) {
			Some(slot) => slot.1 = schema,
			None => out.push((key.to_string(), schema)),
		}
	}
	out
}

/// `true-myth`'s `Maybe.nothing().toJSON()`.
pub fn maybe_nothing() -> Value {
	let mut object = Object::new();
	object.insert("variant", Value::from("Nothing"));
	Value::object(object)
}

/// `Maybe.just(value).toJSON()`.
pub fn maybe_just(value: Value) -> Value {
	let mut object = Object::new();
	object.insert("variant", Value::from("Just"));
	object.insert("value", value);
	Value::object(object)
}

/// Reads a value produced by [`Schema::Maybe`].
pub fn maybe_value(value: &Value) -> Option<&Value> {
	match value.get("variant").and_then(Value::as_str) {
		Some("Just") => value.get("value"),
		_ => None,
	}
}

// ---------------------------------------------------------------------------
// Running
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default)]
pub struct Config {
	pub abort_early: bool,
}

#[derive(Clone, Debug)]
pub struct Dataset {
	pub value: Option<Value>,
	pub typed: bool,
	pub issues: Option<Vec<Issue>>,
}

impl Dataset {
	fn new(value: Option<Value>) -> Self {
		Dataset {
			value,
			typed: false,
			issues: None,
		}
	}

	fn push_issue(&mut self, issue: Issue) {
		self.issues.get_or_insert_with(Vec::new).push(issue);
	}
}

/// The result of `v.safeParse`.
#[derive(Clone, Debug)]
pub struct ParseResult {
	pub typed: bool,
	pub output: Option<Value>,
	pub issues: Vec<Issue>,
}

impl ParseResult {
	pub fn success(&self) -> bool {
		self.issues.is_empty()
	}
}

/// `v.safeParse(schema, input)`. `Err` is an exception thrown by a transform.
pub fn safe_parse(schema: &Schema, input: Option<&Value>) -> Result<ParseResult, Thrown> {
	let dataset = schema.run(Dataset::new(input.cloned()), Config::default())?;
	Ok(ParseResult {
		typed: dataset.typed,
		output: dataset.value,
		issues: dataset.issues.unwrap_or_default(),
	})
}

/// valibot's `_stringify`.
pub fn stringify_received(input: Option<&Value>) -> String {
	match input {
		None => "undefined".to_string(),
		Some(Value::String(s)) => format!("\"{}\"", s.to_lossy()),
		Some(Value::Number(n)) => number_to_string(*n),
		Some(Value::Bool(b)) => b.to_string(),
		Some(Value::Null) => "null".to_string(),
		Some(Value::Array(_)) => "Array".to_string(),
		Some(Value::Object(_)) => "Object".to_string(),
	}
}

/// valibot's `_joinExpects`.
fn join_expects(values: impl IntoIterator<Item = String>, separator: &str) -> String {
	let mut list: Vec<String> = Vec::new();
	for value in values {
		if !list.contains(&value) {
			list.push(value);
		}
	}
	if list.len() > 1 {
		format!("({})", list.join(&format!(" {separator} ")))
	} else {
		list.pop().unwrap_or_else(|| "never".to_string())
	}
}

/// Extra arguments to `_addIssue`.
#[derive(Default)]
struct IssueOther {
	input: Option<Option<Value>>,
	expected: Option<String>,
	received: Option<String>,
	path: Vec<PathKey>,
	issues: Option<Vec<Issue>>,
}

struct Context<'a> {
	kind: IssueKind,
	type_: &'static str,
	expects: Option<String>,
	message: Option<&'a Msg>,
}

/// valibot's `_addIssue`.
fn add_issue(context: Context<'_>, label: &str, dataset: &mut Dataset, other: IssueOther) {
	let input = match other.input {
		Some(input) => input,
		None => dataset.value.clone(),
	};
	let expected = other.expected.or(context.expects);
	let received = other.received.unwrap_or_else(|| stringify_received(input.as_ref()));
	let message = match &expected {
		Some(expected) => format!("Invalid {label}: Expected {expected} but received {received}"),
		None => format!("Invalid {label}: Received {received}"),
	};
	let mut issue = Issue {
		kind: context.kind,
		type_: context.type_,
		input,
		expected,
		received,
		message,
		path: other.path,
		issues: other.issues,
	};
	if let Some(custom) = context.message {
		issue.message = match custom {
			Msg::Static(s) => s.clone(),
			Msg::Dynamic(f) => f(&issue),
		};
	}
	if context.kind == IssueKind::Schema {
		dataset.typed = false;
	}
	dataset.push_issue(issue);
}

/// JS `key in value` for JSON values (own keys; arrays expose indices and `length`).
fn has_key(value: &Value, key: &str) -> bool {
	match value {
		Value::Object(object) => object.contains_key(key),
		Value::Array(items) => key == "length" || is_array_index(key).is_some_and(|index| (index as usize) < items.len()),
		_ => false,
	}
}

/// JS `value[key]` for JSON values.
fn get_key(value: &Value, key: &str) -> Option<Value> {
	match value {
		Value::Object(object) => object.get(key).cloned(),
		Value::Array(items) => {
			if key == "length" {
				return Some(Value::Number(items.len() as f64));
			}
			is_array_index(key).and_then(|index| items.get(index as usize).cloned())
		}
		_ => None,
	}
}

/// Keys `for...in` visits on a JSON value.
fn for_in_keys(value: &Value) -> Vec<String> {
	match value {
		Value::Object(object) => object.keys().map(|key| key.to_lossy().into_owned()).collect(),
		Value::Array(items) => (0..items.len()).map(|index| index.to_string()).collect(),
		_ => Vec::new(),
	}
}

/// Keys inherited from `Object.prototype` (so `key in entries` is true).
fn is_object_prototype_key(key: &str) -> bool {
	matches!(
		key,
		"constructor"
			| "__defineGetter__"
			| "__defineSetter__"
			| "hasOwnProperty"
			| "__lookupGetter__"
			| "__lookupSetter__"
			| "isPrototypeOf"
			| "propertyIsEnumerable"
			| "toString"
			| "valueOf"
			| "__proto__"
			| "toLocaleString"
	)
}


fn js_length(value: &Value) -> Option<usize> {
	match value {
		Value::String(s) => Some(s.utf16_len()),
		Value::Array(items) => Some(items.len()),
		_ => None,
	}
}

fn js_strict_equals(a: &Value, b: &Value) -> bool {
	match (a, b) {
		(Value::Null, Value::Null) => true,
		(Value::Bool(a), Value::Bool(b)) => a == b,
		(Value::Number(a), Value::Number(b)) => a == b,
		(Value::String(a), Value::String(b)) => a == b,
		(Value::Array(a), Value::Array(b)) => Arc::ptr_eq(a, b),
		(Value::Object(a), Value::Object(b)) => Arc::ptr_eq(a, b),
		_ => false,
	}
}

fn prepend_path(issues: &mut [Issue], key: PathKey) {
	for issue in issues {
		issue.path.insert(0, key.clone());
	}
}

impl Schema {
	/// The schema's `type`; `pipe` inherits it from its first item.
	pub fn type_name(&self) -> &'static str {
		match self {
			Schema::String(_) => "string",
			Schema::Number(_) => "number",
			Schema::Boolean(_) => "boolean",
			Schema::Null(_) => "null",
			Schema::Unknown => "unknown",
			Schema::Literal(..) => "literal",
			Schema::Picklist(..) => "picklist",
			Schema::Array(..) => "array",
			Schema::Tuple(..) => "tuple",
			Schema::Record(..) => "record",
			Schema::Object(ObjectKind::Object, ..) => "object",
			Schema::Object(ObjectKind::Strict, ..) => "strict_object",
			Schema::Object(ObjectKind::Loose, ..) => "loose_object",
			Schema::Optional(..) | Schema::Maybe(_) => "optional",
			Schema::Nullable(..) => "nullable",
			Schema::Union(..) => "union",
			Schema::Variant(..) => "variant",
			Schema::Pipe(inner, _) => inner.type_name(),
		}
	}

	pub fn expects(&self) -> String {
		match self {
			Schema::String(_) => "string".into(),
			Schema::Number(_) => "number".into(),
			Schema::Boolean(_) => "boolean".into(),
			Schema::Null(_) => "null".into(),
			Schema::Unknown => "unknown".into(),
			Schema::Literal(value, _) => stringify_received(Some(value)),
			Schema::Picklist(options, _) => join_expects(options.iter().map(|o| stringify_received(Some(o))), "|"),
			Schema::Array(..) | Schema::Tuple(..) => "Array".into(),
			Schema::Record(..) | Schema::Object(..) | Schema::Variant(..) => "Object".into(),
			Schema::Optional(wrapped, _) => format!("({} | undefined)", wrapped.expects()),
			Schema::Nullable(wrapped, _) => format!("({} | null)", wrapped.expects()),
			Schema::Union(options, _) => join_expects(options.iter().map(Schema::expects), "|"),
			Schema::Maybe(wrapped) => format!("({} | undefined)", maybe_union_expects(wrapped)),
			Schema::Pipe(inner, _) => inner.expects(),
		}
	}

	fn is_optional_like(&self) -> bool {
		matches!(self.type_name(), "optional" | "exact_optional" | "nullish")
	}

	fn default_value(&self) -> Option<Value> {
		match self {
			Schema::Optional(_, default) | Schema::Nullable(_, default) => default.as_ref().map(|f| f()),
			Schema::Maybe(_) => Some(maybe_nothing()),
			Schema::Pipe(inner, _) => inner.default_value(),
			_ => None,
		}
	}

	fn entries(&self) -> Option<&[(String, Schema)]> {
		match self {
			Schema::Object(_, entries, _) => Some(entries),
			Schema::Pipe(inner, _) => inner.entries(),
			_ => None,
		}
	}

	fn entry(&self, key: &str) -> Option<&Schema> {
		self.entries()?.iter().find(|(k, _)| k == key).map(|(_, schema)| schema)
	}

	fn context<'a>(&self, message: Option<&'a Msg>) -> Context<'a> {
		Context {
			kind: IssueKind::Schema,
			type_: self.type_name(),
			expects: Some(self.expects()),
			message,
		}
	}

	pub fn run(&self, mut dataset: Dataset, config: Config) -> Result<Dataset, Thrown> {
		match self {
			Schema::String(message) => {
				if matches!(dataset.value, Some(Value::String(_))) {
					dataset.typed = true;
				} else {
					add_issue(self.context(message.as_ref()), "type", &mut dataset, IssueOther::default());
				}
			}
			Schema::Number(message) => {
				if matches!(dataset.value, Some(Value::Number(n)) if !n.is_nan()) {
					dataset.typed = true;
				} else {
					add_issue(self.context(message.as_ref()), "type", &mut dataset, IssueOther::default());
				}
			}
			Schema::Boolean(message) => {
				if matches!(dataset.value, Some(Value::Bool(_))) {
					dataset.typed = true;
				} else {
					add_issue(self.context(message.as_ref()), "type", &mut dataset, IssueOther::default());
				}
			}
			Schema::Null(message) => {
				if matches!(dataset.value, Some(Value::Null)) {
					dataset.typed = true;
				} else {
					add_issue(self.context(message.as_ref()), "type", &mut dataset, IssueOther::default());
				}
			}
			Schema::Unknown => dataset.typed = true,
			Schema::Literal(literal, message) => {
				if dataset.value.as_ref().is_some_and(|value| js_strict_equals(value, literal)) {
					dataset.typed = true;
				} else {
					add_issue(self.context(message.as_ref()), "type", &mut dataset, IssueOther::default());
				}
			}
			Schema::Picklist(options, message) => {
				let found = dataset
					.value
					.as_ref()
					.is_some_and(|value| options.iter().any(|option| js_strict_equals(value, option)));
				if found {
					dataset.typed = true;
				} else {
					add_issue(self.context(message.as_ref()), "type", &mut dataset, IssueOther::default());
				}
			}
			Schema::Array(item, message) => match dataset.value.clone() {
				Some(Value::Array(input)) => {
					dataset.typed = true;
					let mut output = Vec::with_capacity(input.len());
					for (key, value) in input.iter().enumerate() {
						let item_dataset = item.run(Dataset::new(Some(value.clone())), config)?;
						if let Some(mut issues) = item_dataset.issues {
							prepend_path(&mut issues, PathKey::Index(key));
							dataset.issues.get_or_insert_with(Vec::new).extend(issues);
							if config.abort_early {
								dataset.typed = false;
								break;
							}
						}
						if !item_dataset.typed {
							dataset.typed = false;
						}
						output.push(item_dataset.value.unwrap_or(Value::Null));
					}
					dataset.value = Some(Value::array(output));
				}
				_ => add_issue(self.context(message.as_ref()), "type", &mut dataset, IssueOther::default()),
			},
			Schema::Tuple(items, message) => match dataset.value.clone() {
				Some(Value::Array(input)) => {
					dataset.typed = true;
					let mut output = Vec::with_capacity(items.len());
					for (key, item) in items.iter().enumerate() {
						let value = input.get(key).cloned();
						let item_dataset = item.run(Dataset::new(value), config)?;
						if let Some(mut issues) = item_dataset.issues {
							prepend_path(&mut issues, PathKey::Index(key));
							dataset.issues.get_or_insert_with(Vec::new).extend(issues);
							if config.abort_early {
								dataset.typed = false;
								break;
							}
						}
						if !item_dataset.typed {
							dataset.typed = false;
						}
						output.push(item_dataset.value.unwrap_or(Value::Null));
					}
					dataset.value = Some(Value::array(output));
				}
				_ => add_issue(self.context(message.as_ref()), "type", &mut dataset, IssueOther::default()),
			},
			Schema::Record(key_schema, value_schema, message) => {
				let input = match dataset.value.clone() {
					Some(input @ (Value::Object(_) | Value::Array(_))) => input,
					_ => {
						add_issue(self.context(message.as_ref()), "type", &mut dataset, IssueOther::default());
						return Ok(dataset);
					}
				};
				dataset.typed = true;
				let mut output = Object::new();
				for entry_key in for_in_keys(&input) {
					if matches!(entry_key.as_str(), "__proto__" | "prototype" | "constructor") {
						continue;
					}
					let entry_value = get_key(&input, &entry_key);
					let key_dataset = key_schema.run(Dataset::new(Some(Value::from(entry_key.as_str()))), config)?;
					if let Some(mut issues) = key_dataset.issues.clone() {
						for issue in &mut issues {
							issue.path = vec![PathKey::Key(entry_key.clone())];
						}
						dataset.issues.get_or_insert_with(Vec::new).extend(issues);
						if config.abort_early {
							dataset.typed = false;
							break;
						}
					}
					let value_dataset = value_schema.run(Dataset::new(entry_value), config)?;
					if let Some(mut issues) = value_dataset.issues {
						prepend_path(&mut issues, PathKey::Key(entry_key.clone()));
						dataset.issues.get_or_insert_with(Vec::new).extend(issues);
						if config.abort_early {
							dataset.typed = false;
							break;
						}
					}
					if !key_dataset.typed || !value_dataset.typed {
						dataset.typed = false;
					}
					if key_dataset.typed {
						let key = match &key_dataset.value {
							Some(Value::String(s)) => s.to_lossy().into_owned(),
							_ => entry_key.clone(),
						};
						if let Some(value) = value_dataset.value {
							output.insert(key, value);
						}
					}
				}
				dataset.value = Some(Value::object(output));
			}
			Schema::Object(kind, entries, message) => {
				let input = match dataset.value.clone() {
					Some(input @ (Value::Object(_) | Value::Array(_))) => input,
					_ => {
						add_issue(self.context(message.as_ref()), "type", &mut dataset, IssueOther::default());
						return Ok(dataset);
					}
				};
				dataset.typed = true;
				let mut output = Object::new();
				for (key, value_schema) in entries {
					let present = has_key(&input, key);
					let default = if present { None } else { value_schema.default_value() };
					if !present && matches!(value_schema, Schema::Maybe(_)) {
						// The default is a `Maybe` instance, which `v.instance(Maybe)` accepts.
						output.insert(key.as_str(), maybe_nothing());
					} else if present || (value_schema.is_optional_like() && default.is_some()) {
						let value = if present { get_key(&input, key) } else { default };
						let value_dataset = value_schema.run(Dataset::new(value), config)?;
						if let Some(mut issues) = value_dataset.issues {
							prepend_path(&mut issues, PathKey::Key(key.clone()));
							dataset.issues.get_or_insert_with(Vec::new).extend(issues);
							if config.abort_early {
								dataset.typed = false;
								break;
							}
						}
						if !value_dataset.typed {
							dataset.typed = false;
						}
						if let Some(value) = value_dataset.value {
							output.insert(key.as_str(), value);
						}
					} else if !value_schema.is_optional_like() {
						add_issue(
							self.context(message.as_ref()),
							"key",
							&mut dataset,
							IssueOther {
								input: Some(None),
								expected: Some(format!("\"{key}\"")),
								path: vec![PathKey::Key(key.clone())],
								..Default::default()
							},
						);
						if config.abort_early {
							break;
						}
					}
				}
				match kind {
					ObjectKind::Object => {}
					ObjectKind::Strict => {
						if dataset.issues.is_none() || !config.abort_early {
							for key in for_in_keys(&input) {
								let known = entries.iter().any(|(k, _)| *k == key) || is_object_prototype_key(&key);
								if !known {
									add_issue(
										self.context(message.as_ref()),
										"key",
										&mut dataset,
										IssueOther {
											input: Some(Some(Value::from(key.as_str()))),
											expected: Some("never".to_string()),
											path: vec![PathKey::Key(key.clone())],
											..Default::default()
										},
									);
									break;
								}
							}
						}
					}
					ObjectKind::Loose => {
						if dataset.issues.is_none() || !config.abort_early {
							for key in for_in_keys(&input) {
								let known = entries.iter().any(|(k, _)| *k == key) || is_object_prototype_key(&key);
								if !known && !matches!(key.as_str(), "__proto__" | "prototype" | "constructor") {
									if let Some(value) = get_key(&input, &key) {
										output.insert(key, value);
									}
								}
							}
						}
					}
				}
				dataset.value = Some(Value::object(output));
			}
			Schema::Optional(wrapped, default) => {
				if dataset.value.is_none() {
					if let Some(default) = default {
						dataset.value = Some(default());
					}
					if dataset.value.is_none() {
						dataset.typed = true;
						return Ok(dataset);
					}
				}
				return wrapped.run(dataset, config);
			}
			Schema::Nullable(wrapped, default) => {
				if matches!(dataset.value, Some(Value::Null)) {
					if let Some(default) = default {
						dataset.value = Some(default());
					}
					if matches!(dataset.value, Some(Value::Null)) {
						dataset.typed = true;
						return Ok(dataset);
					}
				}
				return wrapped.run(dataset, config);
			}
			Schema::Union(options, message) => return self.run_union(options, message.as_ref(), dataset, config),
			Schema::Variant(key, _, message) => {
				let input = match dataset.value.clone() {
					Some(input @ (Value::Object(_) | Value::Array(_))) => input,
					_ => {
						add_issue(self.context(message.as_ref()), "type", &mut dataset, IssueOther::default());
						return Ok(dataset);
					}
				};
				let mut state = VariantState {
					input: &input,
					output: None,
					max_priority: 0,
					invalid_key: key.clone(),
					expected: Vec::new(),
				};
				state.parse_options(self, std::slice::from_ref(key), config)?;
				if let Some(output) = state.output {
					return Ok(output);
				}
				let invalid_key = state.invalid_key.clone();
				let value = get_key(&input, &invalid_key);
				add_issue(
					self.context(message.as_ref()),
					"type",
					&mut dataset,
					IssueOther {
						input: Some(value),
						expected: Some(join_expects(state.expected, "|")),
						path: vec![PathKey::Key(invalid_key)],
						..Default::default()
					},
				);
			}
			Schema::Maybe(wrapped) => {
				if dataset.value.is_none() {
					dataset.value = Some(maybe_nothing());
					dataset.typed = true;
					return Ok(dataset);
				}
				let input = dataset.value.clone();
				let wrapped_dataset = wrapped.run(Dataset::new(input.clone()), config)?;
				if wrapped_dataset.typed {
					if wrapped_dataset.issues.is_none() {
						let value = wrapped_dataset.value.unwrap_or(Value::Null);
						return Ok(Dataset {
							value: Some(maybe_just(value)),
							typed: true,
							issues: None,
						});
					}
					let mut out = wrapped_dataset;
					out.typed = false;
					return Ok(out);
				}
				// Neither `schema` nor `v.instance(Maybe)` accepted the input.
				let mut instance_dataset = Dataset::new(input);
				add_issue(
					Context {
						kind: IssueKind::Schema,
						type_: "instance",
						expects: Some("Maybe".to_string()),
						message: None,
					},
					"type",
					&mut instance_dataset,
					IssueOther::default(),
				);
				let mut sub_issues = wrapped_dataset.issues.unwrap_or_default();
				sub_issues.extend(instance_dataset.issues.unwrap_or_default());
				add_issue(
					Context {
						kind: IssueKind::Schema,
						type_: "union",
						expects: Some(maybe_union_expects(wrapped)),
						message: None,
					},
					"type",
					&mut dataset,
					IssueOther {
						issues: Some(sub_issues),
						..Default::default()
					},
				);
			}
			Schema::Pipe(inner, actions) => {
				dataset = inner.run(dataset, config)?;
				for action in actions {
					if dataset.issues.is_some() && matches!(action, Action::Transform(_)) {
						dataset.typed = false;
						break;
					}
					if dataset.issues.is_none() || !config.abort_early {
						dataset = action.run(dataset)?;
					}
				}
			}
		}
		Ok(dataset)
	}

	fn run_union(&self, options: &[Schema], message: Option<&Msg>, mut dataset: Dataset, config: Config) -> Result<Dataset, Thrown> {
		let mut typed_datasets: Vec<Dataset> = Vec::new();
		let mut untyped_datasets: Vec<Dataset> = Vec::new();
		for schema in options {
			let option_dataset = schema.run(Dataset::new(dataset.value.clone()), config)?;
			if option_dataset.typed {
				if option_dataset.issues.is_some() {
					typed_datasets.push(option_dataset);
				} else {
					return Ok(option_dataset);
				}
			} else {
				untyped_datasets.push(option_dataset);
			}
		}
		if !typed_datasets.is_empty() {
			if typed_datasets.len() == 1 {
				return Ok(typed_datasets.pop().unwrap());
			}
			let issues = sub_issues(typed_datasets);
			add_issue(self.context(message), "type", &mut dataset, IssueOther { issues, ..Default::default() });
			dataset.typed = true;
		} else if untyped_datasets.len() == 1 {
			return Ok(untyped_datasets.pop().unwrap());
		} else {
			let issues = sub_issues(untyped_datasets);
			add_issue(self.context(message), "type", &mut dataset, IssueOther { issues, ..Default::default() });
		}
		Ok(dataset)
	}
}

fn maybe_union_expects(wrapped: &Schema) -> String {
	join_expects([wrapped.expects(), "Maybe".to_string()], "|")
}

fn sub_issues(datasets: Vec<Dataset>) -> Option<Vec<Issue>> {
	let mut issues: Option<Vec<Issue>> = None;
	for dataset in datasets {
		if let Some(more) = dataset.issues {
			issues.get_or_insert_with(Vec::new).extend(more);
		}
	}
	issues
}

struct VariantState<'a> {
	input: &'a Value,
	output: Option<Dataset>,
	max_priority: usize,
	invalid_key: String,
	expected: Vec<String>,
}

impl VariantState<'_> {
	fn parse_options(&mut self, variant: &Schema, all_keys: &[String], config: Config) -> Result<(), Thrown> {
		let Schema::Variant(_, options, _) = variant else {
			return Ok(());
		};
		for schema in options {
			if let Schema::Variant(key, ..) = schema {
				let mut keys = all_keys.to_vec();
				if !keys.contains(key) {
					keys.push(key.clone());
				}
				self.parse_options(schema, &keys, config)?;
			} else {
				let mut keys_are_valid = true;
				for (priority, current_key) in all_keys.iter().enumerate() {
					let Some(discriminator) = schema.entry(current_key) else {
						keys_are_valid = false;
						break;
					};
					let present = has_key(self.input, current_key);
					let invalid = if present {
						let probe = Dataset::new(get_key(self.input, current_key));
						discriminator.run(probe, Config { abort_early: true })?.issues.is_some()
					} else {
						!discriminator.is_optional_like()
					};
					if invalid {
						keys_are_valid = false;
						if self.invalid_key != *current_key
							&& (self.max_priority < priority
								|| (self.max_priority == priority
									&& present && !has_key(self.input, &self.invalid_key)))
						{
							self.max_priority = priority;
							self.invalid_key = current_key.clone();
							self.expected.clear();
						}
						if self.invalid_key == *current_key {
							self.expected.push(discriminator.expects());
						}
						break;
					}
				}
				if keys_are_valid {
					let option_dataset = schema.run(Dataset::new(Some(self.input.clone())), config)?;
					let replace = match &self.output {
						None => true,
						Some(output) => !output.typed && option_dataset.typed,
					};
					if replace {
						self.output = Some(option_dataset);
					}
				}
			}
			if self.output.as_ref().is_some_and(|output| output.issues.is_none()) {
				break;
			}
		}
		Ok(())
	}
}

fn validation<'a>(type_: &'static str, expects: Option<String>, message: &'a Option<Msg>) -> Context<'a> {
	Context {
		kind: IssueKind::Validation,
		type_,
		expects,
		message: message.as_ref(),
	}
}

impl Action {
	fn run(&self, mut dataset: Dataset) -> Result<Dataset, Thrown> {
		if let Action::Transform(operation) = self {
			dataset.value = operation(dataset.value.take())?;
			return Ok(dataset);
		}
		if !dataset.typed {
			return Ok(dataset);
		}
		let Some(value) = dataset.value.clone() else {
			return Ok(dataset);
		};
		match self {
			Action::MinLength(requirement, message) => {
				if let Some(len) = js_length(&value) {
					if len < *requirement {
						let context = validation("min_length", Some(format!(">={requirement}")), message);
						add_issue(context, "length", &mut dataset, IssueOther { received: Some(len.to_string()), ..Default::default() });
					}
				}
			}
			Action::Length(requirement, message) => {
				if let Some(len) = js_length(&value) {
					if len != *requirement {
						let context = validation("length", Some(requirement.to_string()), message);
						add_issue(context, "length", &mut dataset, IssueOther { received: Some(len.to_string()), ..Default::default() });
					}
				}
			}
			Action::Regex(regex, message) => {
				let text = value.as_jstr().map(|s| s.to_lossy().into_owned()).unwrap_or_default();
				if !regex.is_match(&text) {
					let context = validation("regex", Some(format!("/{}/", regex.as_str())), message);
					add_issue(context, "format", &mut dataset, IssueOther::default());
				}
			}
			Action::Check(requirement, message) => {
				if !requirement(&value) {
					let context = validation("check", None, message);
					add_issue(context, "input", &mut dataset, IssueOther::default());
				}
			}
			Action::Integer(message) => {
				if !value.as_f64().is_some_and(is_integer) {
					let context = validation("integer", None, message);
					add_issue(context, "integer", &mut dataset, IssueOther::default());
				}
			}
			Action::MinValue(requirement, message) => {
				if !value.as_f64().is_some_and(|n| n >= *requirement) {
					let context = validation("min_value", Some(format!(">={}", number_to_string(*requirement))), message);
					add_issue(context, "value", &mut dataset, IssueOther::default());
				}
			}
			Action::MaxValue(requirement, message) => {
				if !value.as_f64().is_some_and(|n| n <= *requirement) {
					let context = validation("max_value", Some(format!("<={}", number_to_string(*requirement))), message);
					add_issue(context, "value", &mut dataset, IssueOther::default());
				}
			}
			Action::NotValue(requirement, message) => {
				if js_strict_equals(requirement, &value) {
					let expects = format!("!{}", stringify_received(Some(requirement)));
					let context = validation("not_value", Some(expects), message);
					add_issue(context, "value", &mut dataset, IssueOther::default());
				}
			}
			Action::StartsWith(requirement, message) => {
				let text = value.as_jstr().map(|s| s.to_lossy().into_owned()).unwrap_or_default();
				if !text.starts_with(requirement.as_str()) {
					let prefix: String = String::from_utf16_lossy(
						&text.encode_utf16().take(requirement.encode_utf16().count()).collect::<Vec<u16>>(),
					);
					let context = validation("starts_with", Some(format!("\"{requirement}\"")), message);
					add_issue(context, "start", &mut dataset, IssueOther { received: Some(format!("\"{prefix}\"")), ..Default::default() });
				}
			}
			Action::Transform(_) => unreachable!(),
		}
		Ok(dataset)
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::js::json::parse;

	fn run(schema: &Schema, input: &str) -> ParseResult {
		safe_parse(schema, Some(&parse(input).unwrap())).unwrap()
	}

	fn messages(result: &ParseResult) -> Vec<String> {
		result.issues.iter().map(|issue| format!("{}: {}", issue.dotted_path(), issue.message)).collect()
	}

	#[test]
	fn primitive_messages() {
		assert_eq!(messages(&run(&string(), "1")), ["undefined: Invalid type: Expected string but received 1"]);
		assert_eq!(messages(&run(&number(), "\"x\"")), ["undefined: Invalid type: Expected number but received \"x\""]);
		assert_eq!(messages(&run(&boolean(), "{}")), ["undefined: Invalid type: Expected boolean but received Object"]);
		assert_eq!(messages(&run(&string(), "[]")), ["undefined: Invalid type: Expected string but received Array"]);
		assert_eq!(messages(&run(&literal("a"), "null")), ["undefined: Invalid type: Expected \"a\" but received null"]);
		assert_eq!(
			messages(&run(&picklist(&["a", "b"]), "\"c\"")),
			["undefined: Invalid type: Expected (\"a\" | \"b\") but received \"c\""]
		);
		let nan = safe_parse(&number(), Some(&Value::Number(f64::NAN))).unwrap();
		assert_eq!(messages(&nan), ["undefined: Invalid type: Expected number but received NaN"]);
	}

	#[test]
	fn object_defaults_and_unknown_keys() {
		let schema = object(vec![
			("a", string()),
			("b", optional_default(number(), 5.0)),
			("c", optional(string())),
		]);
		let result = run(&schema, r#"{"x":1,"a":"y"}"#);
		assert!(result.success());
		assert_eq!(crate::js::json::stringify(result.output.as_ref().unwrap()), r#"{"a":"y","b":5}"#);

		let result = run(&schema, r#"{}"#);
		assert_eq!(messages(&result), [".a: Invalid key: Expected \"a\" but received undefined"]);
	}

	#[test]
	fn strict_object_reports_first_unknown_key() {
		let schema = strict_object(vec![("a", string())], None);
		let result = run(&schema, r#"{"a":"x","b":1,"c":2}"#);
		assert_eq!(messages(&result), [".b: Invalid key: Expected never but received \"b\""]);
		let custom = strict_object(vec![("a", string())], msg("Unknown attribute"));
		assert_eq!(messages(&run(&custom, r#"{"a":"x","b":1}"#)), [".b: Unknown attribute"]);
		// Arrays pass the object type check.
		assert_eq!(messages(&run(&custom, r#"[]"#)), [".a: Unknown attribute"]);
	}

	#[test]
	fn pipe_inherits_optional_default() {
		let schema = object(vec![(
			"set",
			pipe(
				optional_default(array(string()), Value::array(vec![])),
				vec![transform(|value| Ok(value.map(|v| Value::Number(v.as_array().unwrap().len() as f64))))],
			),
		)]);
		let result = run(&schema, "{}");
		assert_eq!(crate::js::json::stringify(result.output.as_ref().unwrap()), r#"{"set":0}"#);
	}

	#[test]
	fn pipe_runs_all_validations() {
		let schema = pipe(
			string(),
			vec![
				length(4, msg("len")),
				regex("^[0-9]+$", msg("hex")),
				check(|v| v.as_str().unwrap().starts_with('0'), msg("zero")),
			],
		);
		assert_eq!(messages(&run(&schema, "\"abc\"")), ["undefined: len", "undefined: hex", "undefined: zero"]);
		let dynamic = pipe(
			string(),
			vec![check(|_| false, Some(Msg::Dynamic(Arc::new(|issue: &Issue| format!("bad {}", stringify_received(issue.input.as_ref()))))))],
		);
		assert_eq!(messages(&run(&dynamic, "\"k\"")), ["undefined: bad \"k\""]);
	}

	#[test]
	fn validation_default_messages() {
		assert_eq!(
			messages(&run(&pipe(number(), vec![min_value(1.0, None)]), "0")),
			["undefined: Invalid value: Expected >=1 but received 0"]
		);
		assert_eq!(
			messages(&run(&pipe(number(), vec![integer(None)]), "1.5")),
			["undefined: Invalid integer: Received 1.5"]
		);
		assert_eq!(
			messages(&run(&pipe(string(), vec![starts_with("$", None)]), "\"abc\"")),
			["undefined: Invalid start: Expected \"$\" but received \"a\""]
		);
		assert_eq!(
			messages(&run(&pipe(string(), vec![not_value("OPTIONS", None)]), "\"OPTIONS\"")),
			["undefined: Invalid value: Expected !\"OPTIONS\" but received \"OPTIONS\""]
		);
		assert_eq!(
			messages(&run(&pipe(array(string()), vec![min_length(1, None)]), "[]")),
			["undefined: Invalid length: Expected >=1 but received 0"]
		);
	}

	#[test]
	fn union_messages() {
		let schema = union(vec![string(), array(string())]);
		assert!(run(&schema, "\"a\"").success());
		assert!(run(&schema, "[\"a\"]").success());
		let result = run(&schema, "1");
		assert_eq!(messages(&result), ["undefined: Invalid type: Expected (string | Array) but received 1"]);
		assert_eq!(result.issues[0].issues.as_ref().unwrap().len(), 2);
		// Arrays with invalid items are untyped, so both options fail.
		let result = run(&schema, "[1]");
		assert_eq!(messages(&result), ["undefined: Invalid type: Expected (string | Array) but received Array"]);
	}

	#[test]
	fn variant_selection_and_messages() {
		let schema = variant(
			"type",
			vec![
				strict_object(vec![("type", optional_default(literal("a"), "a")), ("x", string())], None),
				strict_object(vec![("type", literal("b")), ("y", number())], None),
			],
		);
		assert!(run(&schema, r#"{"x":"1"}"#).success());
		assert!(run(&schema, r#"{"type":"b","y":1}"#).success());
		assert_eq!(
			messages(&run(&schema, r#"{"type":"c"}"#)),
			[".type: Invalid type: Expected ((\"a\" | undefined) | \"b\") but received \"c\""]
		);
		assert_eq!(messages(&run(&schema, r#"{"type":"b","y":"1"}"#)), [".y: Invalid type: Expected number but received \"1\""]);
		assert_eq!(messages(&run(&schema, "1")), ["undefined: Invalid type: Expected Object but received 1"]);
	}

	#[test]
	fn nested_variant_uses_both_keys() {
		let schema = variant(
			"type",
			vec![
				strict_object(vec![("type", literal("x"))], None),
				variant(
					"source",
					vec![
						strict_object(vec![("type", literal("v")), ("source", literal("rest")), ("p", string())], None),
						strict_object(vec![("type", literal("v")), ("source", literal("ws")), ("f", string())], None),
					],
				),
			],
		);
		assert!(run(&schema, r#"{"type":"v","source":"ws","f":"a"}"#).success());
		assert_eq!(
			messages(&run(&schema, r#"{"type":"v","source":"nope"}"#)),
			[".source: Invalid type: Expected (\"rest\" | \"ws\") but received \"nope\""]
		);
	}

	#[test]
	fn record_and_maybe() {
		let schema = record(string(), string());
		assert_eq!(messages(&run(&schema, r#"{"a":1}"#)), [".a: Invalid type: Expected string but received 1"]);
		let schema = object(vec![("base", maybe(string()))]);
		let result = run(&schema, "{}");
		assert!(result.issues.is_empty());
		assert_eq!(crate::js::json::stringify(result.output.as_ref().unwrap()), r#"{"base":{"variant":"Nothing"}}"#);
		let result = run(&schema, r#"{"base":"x"}"#);
		assert_eq!(
			crate::js::json::stringify(result.output.as_ref().unwrap()),
			r#"{"base":{"variant":"Just","value":"x"}}"#
		);
		let result = run(&schema, r#"{"base":null}"#);
		assert_eq!(messages(&result), [".base: Invalid type: Expected (string | Maybe) but received null"]);
	}

	#[test]
	fn transform_can_throw() {
		let schema = object(vec![("d", pipe(string(), vec![transform(|_| Err(Thrown("nope".into())))]))]);
		assert_eq!(safe_parse(&schema, Some(&parse(r#"{"d":"x"}"#).unwrap())).unwrap_err(), Thrown("nope".into()));
		// Transforms are skipped once the dataset has issues.
		assert!(!safe_parse(&schema, Some(&parse(r#"{"d":1}"#).unwrap())).unwrap().success());
	}
}
