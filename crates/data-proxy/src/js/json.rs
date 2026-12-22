//! JSON with JavaScript semantics.
//!
//! The TypeScript proxy signs whatever `JSON.stringify` produces, so values
//! must round-trip exactly like V8: numbers are IEEE doubles printed with the
//! ECMAScript algorithm, object keys follow JS property order (array-index keys
//! first, ascending, then insertion order) and parse errors carry V8's
//! messages.

use std::fmt::Write as _;
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::sync::Arc;

use compact_str::CompactString;
use indexmap::IndexMap;

use super::number::{is_array_index, number_to_string};

/// A JavaScript string. Strings that contain a lone surrogate (only possible
/// through `\uD800`-style escapes) cannot be represented as UTF-8 and are kept
/// as UTF-16 code units.
#[derive(Clone, Debug)]
pub enum JStr {
	Utf8(CompactString),
	Wtf16(Arc<[u16]>),
}

impl JStr {
	pub fn as_str(&self) -> Option<&str> {
		match self {
			JStr::Utf8(s) => Some(s.as_str()),
			JStr::Wtf16(_) => None,
		}
	}

	/// Lossy UTF-8 view (lone surrogates become U+FFFD), matching what
	/// `Buffer.from(str, "utf-8")` would write.
	pub fn to_lossy(&self) -> std::borrow::Cow<'_, str> {
		match self {
			JStr::Utf8(s) => std::borrow::Cow::Borrowed(s.as_str()),
			JStr::Wtf16(units) => std::borrow::Cow::Owned(String::from_utf16_lossy(units)),
		}
	}

	pub fn utf16_len(&self) -> usize {
		match self {
			JStr::Utf8(s) => s.encode_utf16().count(),
			JStr::Wtf16(units) => units.len(),
		}
	}

	pub fn to_utf16(&self) -> Vec<u16> {
		match self {
			JStr::Utf8(s) => s.encode_utf16().collect(),
			JStr::Wtf16(units) => units.to_vec(),
		}
	}

	pub fn from_utf16(units: &[u16]) -> JStr {
		match String::from_utf16(units) {
			Ok(s) => JStr::Utf8(CompactString::from(s)),
			Err(_) => JStr::Wtf16(Arc::from(units)),
		}
	}

	pub fn is_empty(&self) -> bool {
		match self {
			JStr::Utf8(s) => s.is_empty(),
			JStr::Wtf16(units) => units.is_empty(),
		}
	}
}

impl PartialEq for JStr {
	fn eq(&self, other: &Self) -> bool {
		match (self, other) {
			(JStr::Utf8(a), JStr::Utf8(b)) => a == b,
			(JStr::Wtf16(a), JStr::Wtf16(b)) => a == b,
			_ => false,
		}
	}
}
impl Eq for JStr {}

impl Hash for JStr {
	fn hash<H: Hasher>(&self, state: &mut H) {
		match self {
			// Must hash exactly like `str` so `&str` lookups work.
			JStr::Utf8(s) => s.as_str().hash(state),
			JStr::Wtf16(units) => {
				state.write_u8(0xfe);
				units.hash(state);
			}
		}
	}
}

impl From<&str> for JStr {
	fn from(s: &str) -> Self {
		JStr::Utf8(CompactString::from(s))
	}
}
impl From<String> for JStr {
	fn from(s: String) -> Self {
		JStr::Utf8(CompactString::from(s))
	}
}
impl From<CompactString> for JStr {
	fn from(s: CompactString) -> Self {
		JStr::Utf8(s)
	}
}

/// Borrowed key used for lookups without allocating.
struct StrKey<'a>(&'a str);

impl Hash for StrKey<'_> {
	fn hash<H: Hasher>(&self, state: &mut H) {
		self.0.hash(state)
	}
}

impl indexmap::Equivalent<JStr> for StrKey<'_> {
	fn equivalent(&self, key: &JStr) -> bool {
		matches!(key, JStr::Utf8(s) if s.as_str() == self.0)
	}
}

type FxBuild = BuildHasherDefault<ahash::AHasher>;

/// A JS plain object: an ordered property map. Array-index keys are kept at
/// the front in ascending numeric order, all other keys in insertion order.
#[derive(Clone, Debug, Default)]
pub struct Object {
	map: IndexMap<JStr, Value, FxBuild>,
	index_keys: usize,
}

fn index_of_key(key: &JStr) -> Option<u32> {
	key.as_str().and_then(is_array_index)
}

impl Object {
	pub fn new() -> Self {
		Self::default()
	}

	pub fn with_capacity(capacity: usize) -> Self {
		Self {
			map: IndexMap::with_capacity_and_hasher(capacity, FxBuild::default()),
			index_keys: 0,
		}
	}

	pub fn len(&self) -> usize {
		self.map.len()
	}

	pub fn is_empty(&self) -> bool {
		self.map.is_empty()
	}

	pub fn get(&self, key: &str) -> Option<&Value> {
		self.map.get(&StrKey(key))
	}

	pub fn get_key(&self, key: &JStr) -> Option<&Value> {
		self.map.get(key)
	}

	pub fn contains_key(&self, key: &str) -> bool {
		self.map.contains_key(&StrKey(key))
	}

	/// `obj[key] = value`: an existing key keeps its position.
	pub fn insert(&mut self, key: impl Into<JStr>, value: Value) {
		let key = key.into();
		if let Some(slot) = self.map.get_mut(&key) {
			*slot = value;
			return;
		}
		match index_of_key(&key) {
			Some(index) => {
				let position = self.map[..self.index_keys].partition_point(|existing, _| {
					index_of_key(existing).is_some_and(|other| other < index)
				});
				self.map.shift_insert(position, key, value);
				self.index_keys += 1;
			}
			None => {
				self.map.insert(key, value);
			}
		}
	}

	/// `delete obj[key]`.
	pub fn remove(&mut self, key: &str) -> Option<Value> {
		let (position, _, value) = self.map.shift_remove_full(&StrKey(key))?;
		if position < self.index_keys {
			self.index_keys -= 1;
		}
		Some(value)
	}

	pub fn iter(&self) -> impl Iterator<Item = (&JStr, &Value)> {
		self.map.iter()
	}

	pub fn keys(&self) -> impl Iterator<Item = &JStr> {
		self.map.keys()
	}

	pub fn values(&self) -> impl Iterator<Item = &Value> {
		self.map.values()
	}

	/// `{ ...self, ...other }`.
	pub fn extend_from(&mut self, other: &Object) {
		for (key, value) in other.iter() {
			self.insert(key.clone(), value.clone());
		}
	}
}

impl FromIterator<(JStr, Value)> for Object {
	fn from_iter<T: IntoIterator<Item = (JStr, Value)>>(iter: T) -> Self {
		let mut object = Object::new();
		for (key, value) in iter {
			object.insert(key, value);
		}
		object
	}
}

/// A JSON value. Arrays and objects are reference counted so cached frames
/// can be shared like JS object references; mutation is copy-on-write.
#[derive(Clone, Debug)]
pub enum Value {
	Null,
	Bool(bool),
	Number(f64),
	String(JStr),
	Array(Arc<Vec<Value>>),
	Object(Arc<Object>),
}

impl Value {
	pub fn str(s: impl Into<JStr>) -> Value {
		Value::String(s.into())
	}

	pub fn object(object: Object) -> Value {
		Value::Object(Arc::new(object))
	}

	pub fn array(values: Vec<Value>) -> Value {
		Value::Array(Arc::new(values))
	}

	pub fn as_object(&self) -> Option<&Object> {
		match self {
			Value::Object(object) => Some(object),
			_ => None,
		}
	}

	pub fn as_array(&self) -> Option<&Vec<Value>> {
		match self {
			Value::Array(values) => Some(values),
			_ => None,
		}
	}

	pub fn as_str(&self) -> Option<&str> {
		match self {
			Value::String(s) => s.as_str(),
			_ => None,
		}
	}

	pub fn as_jstr(&self) -> Option<&JStr> {
		match self {
			Value::String(s) => Some(s),
			_ => None,
		}
	}

	pub fn as_f64(&self) -> Option<f64> {
		match self {
			Value::Number(n) => Some(*n),
			_ => None,
		}
	}

	pub fn as_bool(&self) -> Option<bool> {
		match self {
			Value::Bool(b) => Some(*b),
			_ => None,
		}
	}

	pub fn is_null(&self) -> bool {
		matches!(self, Value::Null)
	}

	/// Property lookup for objects (`value[key]`), `None` otherwise.
	pub fn get(&self, key: &str) -> Option<&Value> {
		self.as_object().and_then(|object| object.get(key))
	}

	/// JS `typeof` for JSON values.
	pub fn type_of(&self) -> &'static str {
		match self {
			Value::Null | Value::Array(_) | Value::Object(_) => "object",
			Value::Bool(_) => "boolean",
			Value::Number(_) => "number",
			Value::String(_) => "string",
		}
	}

	/// `isRecord`: a non-null, non-array object.
	pub fn is_record(&self) -> bool {
		matches!(self, Value::Object(_))
	}
}

impl From<&str> for Value {
	fn from(s: &str) -> Self {
		Value::str(s)
	}
}
impl From<String> for Value {
	fn from(s: String) -> Self {
		Value::str(s)
	}
}
impl From<f64> for Value {
	fn from(n: f64) -> Self {
		Value::Number(n)
	}
}
impl From<bool> for Value {
	fn from(b: bool) -> Self {
		Value::Bool(b)
	}
}
impl From<Object> for Value {
	fn from(object: Object) -> Self {
		Value::object(object)
	}
}
impl From<Vec<Value>> for Value {
	fn from(values: Vec<Value>) -> Self {
		Value::array(values)
	}
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

/// A `JSON.parse` failure. `Display` prints `SyntaxError: <message>`, which is
/// what `${error}` yields in JavaScript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsonError {
	pub message: String,
	pub kind: &'static str,
}

impl std::fmt::Display for JsonError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "{}: {}", self.kind, self.message)
	}
}

impl std::error::Error for JsonError {}

const MAX_DEPTH: usize = 2000;
const MAX_CONTEXT_CHARACTERS: usize = 10;
const MIN_SOURCE_LENGTH_FOR_CONTEXT: usize = MAX_CONTEXT_CHARACTERS * 2 + 1;

enum ErrorKind {
	EndOfInput,
	UnexpectedToken,
	UnexpectedNumber,
	UnterminatedString,
	ExpectedPropNameOrRBrace,
	ExpectedCommaOrRBrack,
	ExpectedCommaOrRBrace,
	ExpectedColon,
	ExpectedDoubleQuotedPropertyName,
	ExponentMissingNumber,
	UnterminatedFraction,
	NoNumberAfterMinus,
	BadControlCharacter,
	BadUnicodeEscape,
	BadEscapedCharacter,
	NonWhitespaceAfterJson,
	TooDeep,
}

struct Parser<'a> {
	src: &'a str,
	bytes: &'a [u8],
	pos: usize,
	depth: usize,
}

type PResult<T> = Result<T, (ErrorKind, usize)>;

pub fn parse(src: &str) -> Result<Value, JsonError> {
	let mut parser = Parser {
		src,
		bytes: src.as_bytes(),
		pos: 0,
		depth: 0,
	};
	let result = parser.parse_document();
	result.map_err(|(kind, pos)| build_error(src, kind, pos))
}

impl<'a> Parser<'a> {
	fn parse_document(&mut self) -> PResult<Value> {
		self.skip_ws();
		let value = self.parse_value()?;
		self.skip_ws();
		if self.pos < self.bytes.len() {
			return Err((ErrorKind::NonWhitespaceAfterJson, self.pos));
		}
		Ok(value)
	}

	#[inline]
	fn skip_ws(&mut self) {
		while let Some(&b) = self.bytes.get(self.pos) {
			if b == b' ' || b == b'\t' || b == b'\n' || b == b'\r' {
				self.pos += 1;
			} else {
				break;
			}
		}
	}

	#[inline]
	fn peek(&self) -> Option<u8> {
		self.bytes.get(self.pos).copied()
	}

	fn parse_value(&mut self) -> PResult<Value> {
		match self.peek() {
			None => Err((ErrorKind::EndOfInput, self.pos)),
			Some(b'"') => Ok(Value::String(self.parse_string()?)),
			Some(b'{') => self.parse_object(),
			Some(b'[') => self.parse_array(),
			Some(b'-' | b'0'..=b'9') => self.parse_number(),
			Some(b't') => self.parse_literal(b"true", Value::Bool(true)),
			Some(b'f') => self.parse_literal(b"false", Value::Bool(false)),
			Some(b'n') => self.parse_literal(b"null", Value::Null),
			Some(_) => Err((ErrorKind::UnexpectedToken, self.pos)),
		}
	}

	fn parse_literal(&mut self, literal: &[u8], value: Value) -> PResult<Value> {
		for (offset, expected) in literal.iter().enumerate() {
			match self.bytes.get(self.pos + offset) {
				None => return Err((ErrorKind::EndOfInput, self.pos + offset)),
				Some(b) if b == expected => {}
				Some(_) => return Err((ErrorKind::UnexpectedToken, self.pos + offset)),
			}
		}
		self.pos += literal.len();
		Ok(value)
	}

	fn enter(&mut self) -> PResult<()> {
		self.depth += 1;
		if self.depth > MAX_DEPTH {
			return Err((ErrorKind::TooDeep, self.pos));
		}
		Ok(())
	}

	fn parse_array(&mut self) -> PResult<Value> {
		self.enter()?;
		self.pos += 1;
		let mut values = Vec::new();
		self.skip_ws();
		if self.peek() == Some(b']') {
			self.pos += 1;
			self.depth -= 1;
			return Ok(Value::array(values));
		}
		loop {
			self.skip_ws();
			values.push(self.parse_value()?);
			self.skip_ws();
			match self.peek() {
				Some(b',') => {
					self.pos += 1;
				}
				Some(b']') => {
					self.pos += 1;
					break;
				}
				_ => return Err((ErrorKind::ExpectedCommaOrRBrack, self.pos)),
			}
		}
		self.depth -= 1;
		Ok(Value::array(values))
	}

	fn parse_object(&mut self) -> PResult<Value> {
		self.enter()?;
		self.pos += 1;
		let mut object = Object::new();
		self.skip_ws();
		match self.peek() {
			Some(b'}') => {
				self.pos += 1;
				self.depth -= 1;
				return Ok(Value::object(object));
			}
			Some(b'"') => {}
			_ => return Err((ErrorKind::ExpectedPropNameOrRBrace, self.pos)),
		}
		loop {
			let key = self.parse_string()?;
			self.skip_ws();
			if self.peek() != Some(b':') {
				return Err((ErrorKind::ExpectedColon, self.pos));
			}
			self.pos += 1;
			self.skip_ws();
			let value = self.parse_value()?;
			object.insert(key, value);
			self.skip_ws();
			match self.peek() {
				Some(b',') => {
					self.pos += 1;
					self.skip_ws();
					if self.peek() != Some(b'"') {
						return Err((ErrorKind::ExpectedDoubleQuotedPropertyName, self.pos));
					}
				}
				Some(b'}') => {
					self.pos += 1;
					break;
				}
				_ => return Err((ErrorKind::ExpectedCommaOrRBrace, self.pos)),
			}
		}
		self.depth -= 1;
		Ok(Value::object(object))
	}

	fn parse_number(&mut self) -> PResult<Value> {
		let start = self.pos;
		if self.peek() == Some(b'-') {
			self.pos += 1;
			if !matches!(self.peek(), Some(b'0'..=b'9')) {
				return Err((ErrorKind::NoNumberAfterMinus, self.pos));
			}
		}
		if self.peek() == Some(b'0') {
			self.pos += 1;
			if matches!(self.peek(), Some(b'0'..=b'9')) {
				return Err((ErrorKind::UnexpectedNumber, self.pos));
			}
		} else {
			while matches!(self.peek(), Some(b'0'..=b'9')) {
				self.pos += 1;
			}
		}
		if self.peek() == Some(b'.') {
			self.pos += 1;
			if !matches!(self.peek(), Some(b'0'..=b'9')) {
				return Err((ErrorKind::UnterminatedFraction, self.pos));
			}
			while matches!(self.peek(), Some(b'0'..=b'9')) {
				self.pos += 1;
			}
		}
		if matches!(self.peek(), Some(b'e' | b'E')) {
			self.pos += 1;
			if matches!(self.peek(), Some(b'+' | b'-')) {
				self.pos += 1;
			}
			if !matches!(self.peek(), Some(b'0'..=b'9')) {
				return Err((ErrorKind::ExponentMissingNumber, self.pos));
			}
			while matches!(self.peek(), Some(b'0'..=b'9')) {
				self.pos += 1;
			}
		}
		let text = &self.src[start..self.pos];
		let number = fast_parse_number(text);
		Ok(Value::Number(number))
	}

	fn parse_string(&mut self) -> PResult<JStr> {
		// Opening quote.
		self.pos += 1;
		let start = self.pos;
		// Fast path: no escapes.
		loop {
			match self.bytes.get(self.pos) {
				None => return Err((ErrorKind::UnterminatedString, self.pos)),
				Some(b'"') => {
					let s = &self.src[start..self.pos];
					self.pos += 1;
					return Ok(JStr::Utf8(CompactString::from(s)));
				}
				Some(b'\\') => break,
				Some(&b) if b < 0x20 => return Err((ErrorKind::BadControlCharacter, self.pos)),
				Some(_) => self.pos += 1,
			}
		}
		// Slow path with escapes. Accumulate UTF-16 only if a lone surrogate shows up.
		let mut out = String::with_capacity(self.pos - start + 16);
		out.push_str(&self.src[start..self.pos]);
		let mut wide: Option<Vec<u16>> = None;
		loop {
			match self.bytes.get(self.pos) {
				None => return Err((ErrorKind::UnterminatedString, self.pos)),
				Some(b'"') => {
					self.pos += 1;
					break;
				}
				Some(b'\\') => {
					self.pos += 1;
					let escaped = match self.bytes.get(self.pos) {
						None => return Err((ErrorKind::EndOfInput, self.pos)),
						Some(&b) => b,
					};
					let ch = match escaped {
						b'"' => '"',
						b'\\' => '\\',
						b'/' => '/',
						b'b' => '\u{8}',
						b'f' => '\u{c}',
						b'n' => '\n',
						b'r' => '\r',
						b't' => '\t',
						b'u' => {
							self.pos += 1;
							let unit = self.read_hex4()?;
							if (0xD800..0xDC00).contains(&unit) {
								// High surrogate: combine with a following low surrogate escape.
								if self.bytes.get(self.pos) == Some(&b'\\') && self.bytes.get(self.pos + 1) == Some(&b'u') {
									let save = self.pos;
									self.pos += 2;
									let low = self.read_hex4()?;
									if (0xDC00..0xE000).contains(&low) {
										let code = 0x10000 + ((unit as u32 - 0xD800) << 10) + (low as u32 - 0xDC00);
										push_char(&mut out, &mut wide, char::from_u32(code).unwrap());
										continue;
									}
									self.pos = save;
								}
								push_unit(&mut out, &mut wide, unit);
								continue;
							}
							if (0xDC00..0xE000).contains(&unit) {
								push_unit(&mut out, &mut wide, unit);
								continue;
							}
							push_char(&mut out, &mut wide, char::from_u32(unit as u32).unwrap());
							continue;
						}
						_ => return Err((ErrorKind::BadEscapedCharacter, self.pos)),
					};
					self.pos += 1;
					push_char(&mut out, &mut wide, ch);
				}
				Some(&b) if b < 0x20 => return Err((ErrorKind::BadControlCharacter, self.pos)),
				Some(_) => {
					// Copy a run of plain characters.
					let run_start = self.pos;
					while let Some(&b) = self.bytes.get(self.pos) {
						if b == b'"' || b == b'\\' || b < 0x20 {
							break;
						}
						self.pos += 1;
					}
					let run = &self.src[run_start..self.pos];
					match wide.as_mut() {
						Some(units) => units.extend(run.encode_utf16()),
						None => out.push_str(run),
					}
				}
			}
		}
		Ok(match wide {
			Some(units) => JStr::Wtf16(Arc::from(units)),
			None => JStr::Utf8(CompactString::from(out)),
		})
	}

	fn read_hex4(&mut self) -> PResult<u16> {
		let mut value: u16 = 0;
		for _ in 0..4 {
			let digit = match self.bytes.get(self.pos) {
				Some(&b) => (b as char).to_digit(16),
				None => None,
			};
			match digit {
				Some(d) => {
					value = (value << 4) | d as u16;
					self.pos += 1;
				}
				None => return Err((ErrorKind::BadUnicodeEscape, self.pos)),
			}
		}
		Ok(value)
	}
}

fn push_char(out: &mut String, wide: &mut Option<Vec<u16>>, ch: char) {
	match wide.as_mut() {
		Some(units) => {
			let mut buf = [0u16; 2];
			units.extend_from_slice(ch.encode_utf16(&mut buf));
		}
		None => out.push(ch),
	}
}

fn push_unit(out: &mut String, wide: &mut Option<Vec<u16>>, unit: u16) {
	if wide.is_none() {
		*wide = Some(out.encode_utf16().collect());
	}
	wide.as_mut().unwrap().push(unit);
}

#[inline]
fn fast_parse_number(text: &str) -> f64 {
	let bytes = text.as_bytes();
	if bytes.len() <= 15 && bytes.iter().all(|b| b.is_ascii_digit()) {
		let mut n: u64 = 0;
		for b in bytes {
			n = n * 10 + (b - b'0') as u64;
		}
		return n as f64;
	}
	text.parse::<f64>().unwrap_or(f64::NAN)
}

fn line_and_column(src: &str, byte_pos: usize) -> (usize, usize) {
	let mut line = 1;
	let mut column = 1;
	let prefix = &src[..byte_pos.min(src.len())];
	let mut chars = prefix.chars().peekable();
	while let Some(ch) = chars.next() {
		match ch {
			'\r' => {
				if chars.peek() == Some(&'\n') {
					chars.next();
				}
				line += 1;
				column = 1;
			}
			'\n' => {
				line += 1;
				column = 1;
			}
			other => column += other.len_utf16(),
		}
	}
	(line, column)
}

fn build_error(src: &str, kind: ErrorKind, byte_pos: usize) -> JsonError {
	let utf16_pos = src[..byte_pos.min(src.len())].encode_utf16().count();
	let positional = |template: &str| {
		let (line, column) = line_and_column(src, byte_pos);
		format!("{template} in JSON at position {utf16_pos} (line {line} column {column})")
	};
	let message = match kind {
		ErrorKind::EndOfInput => "Unexpected end of JSON input".to_string(),
		ErrorKind::TooDeep => {
			return JsonError {
				message: "Maximum call stack size exceeded".to_string(),
				kind: "RangeError",
			}
		}
		ErrorKind::UnexpectedNumber => positional("Unexpected number"),
		ErrorKind::UnterminatedString => positional("Unterminated string"),
		ErrorKind::ExpectedPropNameOrRBrace => positional("Expected property name or '}'"),
		ErrorKind::ExpectedCommaOrRBrack => positional("Expected ',' or ']' after array element"),
		ErrorKind::ExpectedCommaOrRBrace => positional("Expected ',' or '}' after property value"),
		ErrorKind::ExpectedColon => positional("Expected ':' after property name"),
		ErrorKind::ExpectedDoubleQuotedPropertyName => positional("Expected double-quoted property name"),
		ErrorKind::ExponentMissingNumber => positional("Exponent part is missing a number"),
		ErrorKind::UnterminatedFraction => positional("Unterminated fractional number"),
		ErrorKind::NoNumberAfterMinus => positional("No number after minus sign"),
		ErrorKind::BadControlCharacter => positional("Bad control character in string literal"),
		ErrorKind::BadUnicodeEscape => positional("Bad Unicode escape"),
		ErrorKind::BadEscapedCharacter => positional("Bad escaped character"),
		ErrorKind::NonWhitespaceAfterJson => positional("Unexpected non-whitespace character after"),
		ErrorKind::UnexpectedToken => unexpected_token_message(src, utf16_pos),
	};
	JsonError {
		message,
		kind: "SyntaxError",
	}
}

fn unexpected_token_message(src: &str, pos: usize) -> String {
	if matches!(src, "undefined" | "NaN" | "Infinity" | "[object Object]") {
		return format!("\"{src}\" is not valid JSON");
	}
	let units: Vec<u16> = src.encode_utf16().collect();
	let token = String::from_utf16_lossy(&units[pos..pos + 1]);
	let length = units.len();
	let slice = |start: usize, end: usize| String::from_utf16_lossy(&units[start..end.min(length)]);
	if length < MIN_SOURCE_LENGTH_FOR_CONTEXT {
		return format!("Unexpected token '{token}', \"{src}\" is not valid JSON");
	}
	if pos < MAX_CONTEXT_CHARACTERS {
		format!(
			"Unexpected token '{token}', \"{}\"... is not valid JSON",
			slice(0, pos + MAX_CONTEXT_CHARACTERS)
		)
	} else if pos < length - MAX_CONTEXT_CHARACTERS {
		format!(
			"Unexpected token '{token}', ...\"{}\"... is not valid JSON",
			slice(pos - MAX_CONTEXT_CHARACTERS, pos + MAX_CONTEXT_CHARACTERS)
		)
	} else {
		format!(
			"Unexpected token '{token}', ...\"{}\" is not valid JSON",
			slice(pos - MAX_CONTEXT_CHARACTERS, length)
		)
	}
}

// ---------------------------------------------------------------------------
// Serialisation
// ---------------------------------------------------------------------------

/// `JSON.stringify(value)`.
pub fn stringify(value: &Value) -> String {
	let mut out = String::with_capacity(64);
	write_value(&mut out, value);
	out
}

pub fn write_value(out: &mut String, value: &Value) {
	match value {
		Value::Null => out.push_str("null"),
		Value::Bool(true) => out.push_str("true"),
		Value::Bool(false) => out.push_str("false"),
		Value::Number(n) => write_number(out, *n),
		Value::String(s) => write_jstr(out, s),
		Value::Array(values) => {
			out.push('[');
			for (index, item) in values.iter().enumerate() {
				if index > 0 {
					out.push(',');
				}
				write_value(out, item);
			}
			out.push(']');
		}
		Value::Object(object) => {
			out.push('{');
			for (index, (key, item)) in object.iter().enumerate() {
				if index > 0 {
					out.push(',');
				}
				write_jstr(out, key);
				out.push(':');
				write_value(out, item);
			}
			out.push('}');
		}
	}
}

/// `JSON.stringify(value, null, indent)`.
pub fn stringify_pretty(value: &Value, indent: usize) -> String {
	let mut out = String::with_capacity(128);
	write_pretty(&mut out, value, indent, 0);
	out
}

fn write_pretty(out: &mut String, value: &Value, indent: usize, level: usize) {
	match value {
		Value::Array(values) if !values.is_empty() => {
			out.push('[');
			for (index, item) in values.iter().enumerate() {
				if index > 0 {
					out.push(',');
				}
				out.push('\n');
				push_indent(out, indent * (level + 1));
				write_pretty(out, item, indent, level + 1);
			}
			out.push('\n');
			push_indent(out, indent * level);
			out.push(']');
		}
		Value::Object(object) if !object.is_empty() => {
			out.push('{');
			for (index, (key, item)) in object.iter().enumerate() {
				if index > 0 {
					out.push(',');
				}
				out.push('\n');
				push_indent(out, indent * (level + 1));
				write_jstr(out, key);
				out.push_str(": ");
				write_pretty(out, item, indent, level + 1);
			}
			out.push('\n');
			push_indent(out, indent * level);
			out.push('}');
		}
		other => write_value(out, other),
	}
}

fn push_indent(out: &mut String, n: usize) {
	for _ in 0..n {
		out.push(' ');
	}
}

pub fn write_number(out: &mut String, n: f64) {
	if !n.is_finite() {
		out.push_str("null");
		return;
	}
	out.push_str(&number_to_string(n));
}

/// `JSON.stringify(string)`.
pub fn quote(s: &str) -> String {
	let mut out = String::with_capacity(s.len() + 2);
	write_str(&mut out, s);
	out
}

pub fn write_jstr(out: &mut String, s: &JStr) {
	match s {
		JStr::Utf8(s) => write_str(out, s),
		JStr::Wtf16(units) => {
			out.push('"');
			let mut index = 0;
			while index < units.len() {
				let unit = units[index];
				if (0xD800..0xDC00).contains(&unit) && index + 1 < units.len() && (0xDC00..0xE000).contains(&units[index + 1]) {
					let code = 0x10000 + ((unit as u32 - 0xD800) << 10) + (units[index + 1] as u32 - 0xDC00);
					out.push(char::from_u32(code).unwrap());
					index += 2;
					continue;
				}
				if (0xD800..0xE000).contains(&unit) {
					let _ = write!(out, "\\u{unit:04x}");
				} else {
					escape_char(out, char::from_u32(unit as u32).unwrap());
				}
				index += 1;
			}
			out.push('"');
		}
	}
}

pub fn write_str(out: &mut String, s: &str) {
	out.push('"');
	let bytes = s.as_bytes();
	let mut start = 0;
	for (index, &b) in bytes.iter().enumerate() {
		if b == b'"' || b == b'\\' || b < 0x20 {
			if start < index {
				out.push_str(&s[start..index]);
			}
			escape_char(out, b as char);
			start = index + 1;
		}
	}
	if start < bytes.len() {
		out.push_str(&s[start..]);
	}
	out.push('"');
}

fn escape_char(out: &mut String, ch: char) {
	match ch {
		'"' => out.push_str("\\\""),
		'\\' => out.push_str("\\\\"),
		'\u{8}' => out.push_str("\\b"),
		'\u{c}' => out.push_str("\\f"),
		'\n' => out.push_str("\\n"),
		'\r' => out.push_str("\\r"),
		'\t' => out.push_str("\\t"),
		c if (c as u32) < 0x20 => {
			let _ = write!(out, "\\u{:04x}", c as u32);
		}
		c => out.push(c),
	}
}

#[macro_export]
macro_rules! js_object {
	($($key:expr => $value:expr),* $(,)?) => {{
		let mut object = $crate::js::json::Object::new();
		$( object.insert($key, $crate::js::json::Value::from($value)); )*
		object
	}};
}
