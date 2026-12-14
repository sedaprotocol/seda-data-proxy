//! JSON5 parsing (`confbox`'s `parseJSON5`, which bundles `json5` 2.x).
//!
//! A port of json5's lexer/parser state machine so error messages and
//! positions match (`JSON5: invalid character 'x' at 1:5`).

use super::json::{JStr, Object, Value};

/// A JSON5 `SyntaxError`. `Display` gives `SyntaxError: <message>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Json5Error {
	pub message: String,
	pub line: usize,
	pub column: usize,
}

impl std::fmt::Display for Json5Error {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "SyntaxError: {}", self.message)
	}
}

impl std::error::Error for Json5Error {}

pub fn parse(source: &str) -> Result<Value, Json5Error> {
	let mut parser = Parser {
		chars: source.chars().collect(),
		pos: 0,
		line: 1,
		column: 0,
		lex_state: LexState::Default,
		parse_state: ParseState::Start,
		buffer: Vec::new(),
		double_quote: false,
		sign: 1.0,
		stack: Vec::new(),
		root: None,
		key: None,
	};
	parser.run()?;
	Ok(parser.root.unwrap_or(Value::Null))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LexState {
	Default,
	Comment,
	MultiLineComment,
	MultiLineCommentAsterisk,
	SingleLineComment,
	Value,
	IdentifierNameStartEscape,
	IdentifierName,
	IdentifierNameEscape,
	Sign,
	Zero,
	DecimalInteger,
	DecimalPointLeading,
	DecimalPoint,
	DecimalFraction,
	DecimalExponent,
	DecimalExponentSign,
	DecimalExponentInteger,
	Hexadecimal,
	HexadecimalInteger,
	String,
	Start,
	BeforePropertyName,
	AfterPropertyName,
	BeforePropertyValue,
	AfterPropertyValue,
	BeforeArrayValue,
	AfterArrayValue,
	End,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ParseState {
	Start,
	BeforePropertyName,
	AfterPropertyName,
	BeforePropertyValue,
	AfterPropertyValue,
	BeforeArrayValue,
	AfterArrayValue,
	End,
}

impl ParseState {
	fn lex_state(self) -> LexState {
		match self {
			ParseState::Start => LexState::Start,
			ParseState::BeforePropertyName => LexState::BeforePropertyName,
			ParseState::AfterPropertyName => LexState::AfterPropertyName,
			ParseState::BeforePropertyValue => LexState::BeforePropertyValue,
			ParseState::AfterPropertyValue => LexState::AfterPropertyValue,
			ParseState::BeforeArrayValue => LexState::BeforeArrayValue,
			ParseState::AfterArrayValue => LexState::AfterArrayValue,
			ParseState::End => LexState::End,
		}
	}
}

enum Token {
	Eof,
	Punctuator(char),
	Identifier(JStr),
	String(JStr),
	Value(Value),
}

enum Container {
	Object(Object),
	Array(Vec<Value>),
}

struct Parser {
	chars: Vec<char>,
	pos: usize,
	line: usize,
	column: usize,
	lex_state: LexState,
	parse_state: ParseState,
	buffer: Vec<u16>,
	double_quote: bool,
	sign: f64,
	stack: Vec<(Container, Option<JStr>)>,
	root: Option<Value>,
	key: Option<JStr>,
}

type PResult<T> = Result<T, Json5Error>;

fn is_space_separator(c: char) -> bool {
	matches!(c, ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}')
}

fn is_id_start_char(c: char) -> bool {
	c.is_ascii_alphabetic() || c == '$' || c == '_' || (!c.is_ascii() && c.is_alphabetic())
}

fn is_id_continue_char(c: char) -> bool {
	c.is_ascii_alphanumeric()
		|| c == '$'
		|| c == '_' || c == '\u{200c}'
		|| c == '\u{200d}'
		|| (!c.is_ascii() && (c.is_alphanumeric() || is_combining_mark(c)))
}

fn is_combining_mark(c: char) -> bool {
	matches!(c, '\u{0300}'..='\u{036f}' | '\u{1ab0}'..='\u{1aff}' | '\u{1dc0}'..='\u{1dff}' | '\u{20d0}'..='\u{20ff}' | '\u{fe20}'..='\u{fe2f}' | '\u{203f}' | '\u{2040}' | '\u{2054}' | '\u{fe33}' | '\u{fe34}' | '\u{fe4d}'..='\u{fe4f}' | '\u{ff3f}')
}

fn format_char(c: char) -> String {
	match c {
		'\'' => "\\'".into(),
		'"' => "\\\"".into(),
		'\\' => "\\\\".into(),
		'\u{8}' => "\\b".into(),
		'\u{c}' => "\\f".into(),
		'\n' => "\\n".into(),
		'\r' => "\\r".into(),
		'\t' => "\\t".into(),
		'\u{b}' => "\\v".into(),
		'\0' => "\\0".into(),
		'\u{2028}' => "\\u2028".into(),
		'\u{2029}' => "\\u2029".into(),
		c if (c as u32) < 0x20 => format!("\\x{:02x}", c as u32),
		c => c.to_string(),
	}
}

fn push_char(buffer: &mut Vec<u16>, c: char) {
	let mut units = [0u16; 2];
	buffer.extend_from_slice(c.encode_utf16(&mut units));
}

fn utf16_to_string(units: &[u16]) -> String {
	String::from_utf16_lossy(units)
}

impl Parser {
	fn run(&mut self) -> PResult<()> {
		loop {
			let token = self.lex()?;
			if self.parse_token(token)? {
				return Ok(());
			}
		}
	}

	fn peek(&self) -> Option<char> {
		self.chars.get(self.pos).copied()
	}

	fn read(&mut self) -> Option<char> {
		let c = self.peek();
		match c {
			Some('\n') => {
				self.line += 1;
				self.column = 0;
			}
			Some(c) => self.column += c.len_utf16(),
			None => self.column += 1,
		}
		if c.is_some() {
			self.pos += 1;
		}
		c
	}

	fn syntax_error(&self, message: String) -> Json5Error {
		Json5Error {
			message,
			line: self.line,
			column: self.column,
		}
	}

	fn invalid_char(&self, c: Option<char>) -> Json5Error {
		match c {
			None => self.syntax_error(format!("JSON5: invalid end of input at {}:{}", self.line, self.column)),
			Some(c) => self.syntax_error(format!(
				"JSON5: invalid character '{}' at {}:{}",
				format_char(c),
				self.line,
				self.column
			)),
		}
	}

	fn invalid_eof(&self) -> Json5Error {
		self.syntax_error(format!("JSON5: invalid end of input at {}:{}", self.line, self.column))
	}

	fn invalid_identifier(&mut self) -> Json5Error {
		self.column = self.column.saturating_sub(5);
		self.syntax_error(format!("JSON5: invalid identifier character at {}:{}", self.line, self.column))
	}

	fn read_invalid(&mut self) -> Json5Error {
		let c = self.read();
		self.invalid_char(c)
	}

	fn number_token(&self) -> Token {
		let text = utf16_to_string(&self.buffer);
		Token::Value(Value::Number(self.sign * super::number::string_to_number(&text)))
	}

	fn lex(&mut self) -> PResult<Token> {
		self.lex_state = LexState::Default;
		self.buffer.clear();
		self.double_quote = false;
		self.sign = 1.0;
		loop {
			let c = self.peek();
			if let Some(token) = self.lex_step(c)? {
				return Ok(token);
			}
		}
	}

	fn lex_step(&mut self, c: Option<char>) -> PResult<Option<Token>> {
		use LexState as L;
		match self.lex_state {
			L::Default => match c {
				Some('\t' | '\u{b}' | '\u{c}' | ' ' | '\u{a0}' | '\u{feff}' | '\n' | '\r' | '\u{2028}' | '\u{2029}') => {
					self.read();
				}
				Some('/') => {
					self.read();
					self.lex_state = L::Comment;
				}
				None => {
					self.read();
					return Ok(Some(Token::Eof));
				}
				Some(c) if is_space_separator(c) => {
					self.read();
				}
				Some(_) => {
					self.lex_state = self.parse_state.lex_state();
				}
			},
			L::Comment => match c {
				Some('*') => {
					self.read();
					self.lex_state = L::MultiLineComment;
				}
				Some('/') => {
					self.read();
					self.lex_state = L::SingleLineComment;
				}
				_ => return Err(self.read_invalid()),
			},
			L::MultiLineComment => match c {
				Some('*') => {
					self.read();
					self.lex_state = L::MultiLineCommentAsterisk;
				}
				None => return Err(self.read_invalid()),
				Some(_) => {
					self.read();
				}
			},
			L::MultiLineCommentAsterisk => match c {
				Some('*') => {
					self.read();
				}
				Some('/') => {
					self.read();
					self.lex_state = L::Default;
				}
				None => return Err(self.read_invalid()),
				Some(_) => {
					self.read();
					self.lex_state = L::MultiLineComment;
				}
			},
			L::SingleLineComment => match c {
				Some('\n' | '\r' | '\u{2028}' | '\u{2029}') => {
					self.read();
					self.lex_state = L::Default;
				}
				None => {
					self.read();
					return Ok(Some(Token::Eof));
				}
				Some(_) => {
					self.read();
				}
			},
			L::Value => match c {
				Some(p @ ('{' | '[')) => {
					self.read();
					return Ok(Some(Token::Punctuator(p)));
				}
				Some(s @ ('-' | '+')) => {
					if self.read() == Some('-') {
						self.sign = -1.0;
					}
					let _ = s;
					self.lex_state = L::Sign;
				}
				Some('.') => {
					self.read();
					push_char(&mut self.buffer, '.');
					self.lex_state = L::DecimalPointLeading;
				}
				Some('0') => {
					self.read();
					push_char(&mut self.buffer, '0');
					self.lex_state = L::Zero;
				}
				Some(d @ '1'..='9') => {
					self.read();
					push_char(&mut self.buffer, d);
					self.lex_state = L::DecimalInteger;
				}
				Some('I') => {
					self.read();
					self.literal("nfinity")?;
					return Ok(Some(Token::Value(Value::Number(f64::INFINITY))));
				}
				Some('N') => {
					self.read();
					self.literal("aN")?;
					return Ok(Some(Token::Value(Value::Number(f64::NAN))));
				}
				Some(q @ ('"' | '\'')) => {
					self.double_quote = self.read() == Some('"');
					let _ = q;
					self.lex_state = L::String;
				}
				Some('n') => {
					self.read();
					self.literal("ull")?;
					return Ok(Some(Token::Value(Value::Null)));
				}
				Some('t') => {
					self.read();
					self.literal("rue")?;
					return Ok(Some(Token::Value(Value::Bool(true))));
				}
				Some('f') => {
					self.read();
					self.literal("alse")?;
					return Ok(Some(Token::Value(Value::Bool(false))));
				}
				_ => return Err(self.read_invalid()),
			},
			L::IdentifierNameStartEscape => {
				if c != Some('u') {
					return Err(self.read_invalid());
				}
				self.read();
				let u = self.unicode_escape()?;
				match char::from_u32(u as u32) {
					Some('$' | '_') => {}
					Some(ch) if is_id_start_char(ch) => {}
					_ => return Err(self.invalid_identifier()),
				}
				self.buffer.push(u);
				self.lex_state = L::IdentifierName;
			}
			L::IdentifierName => match c {
				Some(ch @ ('$' | '_' | '\u{200c}' | '\u{200d}')) => {
					self.read();
					push_char(&mut self.buffer, ch);
				}
				Some('\\') => {
					self.read();
					self.lex_state = L::IdentifierNameEscape;
				}
				Some(ch) if is_id_continue_char(ch) => {
					self.read();
					push_char(&mut self.buffer, ch);
				}
				_ => return Ok(Some(Token::Identifier(JStr::from_utf16(&self.buffer)))),
			},
			L::IdentifierNameEscape => {
				if c != Some('u') {
					return Err(self.read_invalid());
				}
				self.read();
				let u = self.unicode_escape()?;
				match char::from_u32(u as u32) {
					Some('$' | '_' | '\u{200c}' | '\u{200d}') => {}
					Some(ch) if is_id_continue_char(ch) => {}
					_ => return Err(self.invalid_identifier()),
				}
				self.buffer.push(u);
				self.lex_state = L::IdentifierName;
			}
			L::Sign => match c {
				Some('.') => {
					self.read();
					push_char(&mut self.buffer, '.');
					self.lex_state = L::DecimalPointLeading;
				}
				Some('0') => {
					self.read();
					push_char(&mut self.buffer, '0');
					self.lex_state = L::Zero;
				}
				Some(d @ '1'..='9') => {
					self.read();
					push_char(&mut self.buffer, d);
					self.lex_state = L::DecimalInteger;
				}
				Some('I') => {
					self.read();
					self.literal("nfinity")?;
					return Ok(Some(Token::Value(Value::Number(self.sign * f64::INFINITY))));
				}
				Some('N') => {
					self.read();
					self.literal("aN")?;
					return Ok(Some(Token::Value(Value::Number(f64::NAN))));
				}
				_ => return Err(self.read_invalid()),
			},
			L::Zero => match c {
				Some('.') => {
					self.read();
					push_char(&mut self.buffer, '.');
					self.lex_state = L::DecimalPoint;
				}
				Some(e @ ('e' | 'E')) => {
					self.read();
					push_char(&mut self.buffer, e);
					self.lex_state = L::DecimalExponent;
				}
				Some(x @ ('x' | 'X')) => {
					self.read();
					push_char(&mut self.buffer, x);
					self.lex_state = L::Hexadecimal;
				}
				_ => return Ok(Some(Token::Value(Value::Number(self.sign * 0.0)))),
			},
			L::DecimalInteger => match c {
				Some('.') => {
					self.read();
					push_char(&mut self.buffer, '.');
					self.lex_state = L::DecimalPoint;
				}
				Some(e @ ('e' | 'E')) => {
					self.read();
					push_char(&mut self.buffer, e);
					self.lex_state = L::DecimalExponent;
				}
				Some(d) if d.is_ascii_digit() => {
					self.read();
					push_char(&mut self.buffer, d);
				}
				_ => return Ok(Some(self.number_token())),
			},
			L::DecimalPointLeading => match c {
				Some(d) if d.is_ascii_digit() => {
					self.read();
					push_char(&mut self.buffer, d);
					self.lex_state = L::DecimalFraction;
				}
				_ => return Err(self.read_invalid()),
			},
			L::DecimalPoint => match c {
				Some(e @ ('e' | 'E')) => {
					self.read();
					push_char(&mut self.buffer, e);
					self.lex_state = L::DecimalExponent;
				}
				Some(d) if d.is_ascii_digit() => {
					self.read();
					push_char(&mut self.buffer, d);
					self.lex_state = L::DecimalFraction;
				}
				_ => return Ok(Some(self.number_token())),
			},
			L::DecimalFraction => match c {
				Some(e @ ('e' | 'E')) => {
					self.read();
					push_char(&mut self.buffer, e);
					self.lex_state = L::DecimalExponent;
				}
				Some(d) if d.is_ascii_digit() => {
					self.read();
					push_char(&mut self.buffer, d);
				}
				_ => return Ok(Some(self.number_token())),
			},
			L::DecimalExponent => match c {
				Some(s @ ('+' | '-')) => {
					self.read();
					push_char(&mut self.buffer, s);
					self.lex_state = L::DecimalExponentSign;
				}
				Some(d) if d.is_ascii_digit() => {
					self.read();
					push_char(&mut self.buffer, d);
					self.lex_state = L::DecimalExponentInteger;
				}
				_ => return Err(self.read_invalid()),
			},
			L::DecimalExponentSign => match c {
				Some(d) if d.is_ascii_digit() => {
					self.read();
					push_char(&mut self.buffer, d);
					self.lex_state = L::DecimalExponentInteger;
				}
				_ => return Err(self.read_invalid()),
			},
			L::DecimalExponentInteger => match c {
				Some(d) if d.is_ascii_digit() => {
					self.read();
					push_char(&mut self.buffer, d);
				}
				_ => return Ok(Some(self.number_token())),
			},
			L::Hexadecimal => match c {
				Some(d) if d.is_ascii_hexdigit() => {
					self.read();
					push_char(&mut self.buffer, d);
					self.lex_state = L::HexadecimalInteger;
				}
				_ => return Err(self.read_invalid()),
			},
			L::HexadecimalInteger => match c {
				Some(d) if d.is_ascii_hexdigit() => {
					self.read();
					push_char(&mut self.buffer, d);
				}
				_ => return Ok(Some(self.number_token())),
			},
			L::String => match c {
				Some('\\') => {
					self.read();
					let escaped = self.escape()?;
					self.buffer.extend_from_slice(&escaped);
				}
				Some('"') if self.double_quote => {
					self.read();
					return Ok(Some(Token::String(JStr::from_utf16(&self.buffer))));
				}
				Some('\'') if !self.double_quote => {
					self.read();
					return Ok(Some(Token::String(JStr::from_utf16(&self.buffer))));
				}
				Some('\n' | '\r') | None => return Err(self.read_invalid()),
				Some(ch) => {
					self.read();
					push_char(&mut self.buffer, ch);
				}
			},
			L::Start => match c {
				Some(p @ ('{' | '[')) => {
					self.read();
					return Ok(Some(Token::Punctuator(p)));
				}
				_ => self.lex_state = L::Value,
			},
			L::BeforePropertyName => match c {
				Some(ch @ ('$' | '_')) => {
					self.read();
					push_char(&mut self.buffer, ch);
					self.lex_state = L::IdentifierName;
				}
				Some('\\') => {
					self.read();
					self.lex_state = L::IdentifierNameStartEscape;
				}
				Some('}') => {
					self.read();
					return Ok(Some(Token::Punctuator('}')));
				}
				Some(q @ ('"' | '\'')) => {
					self.double_quote = self.read() == Some('"');
					let _ = q;
					self.lex_state = L::String;
				}
				Some(ch) if is_id_start_char(ch) => {
					self.read();
					push_char(&mut self.buffer, ch);
					self.lex_state = L::IdentifierName;
				}
				_ => return Err(self.read_invalid()),
			},
			L::AfterPropertyName => {
				if c == Some(':') {
					self.read();
					return Ok(Some(Token::Punctuator(':')));
				}
				return Err(self.read_invalid());
			}
			L::BeforePropertyValue => self.lex_state = L::Value,
			L::AfterPropertyValue => match c {
				Some(p @ (',' | '}')) => {
					self.read();
					return Ok(Some(Token::Punctuator(p)));
				}
				_ => return Err(self.read_invalid()),
			},
			L::BeforeArrayValue => {
				if c == Some(']') {
					self.read();
					return Ok(Some(Token::Punctuator(']')));
				}
				self.lex_state = L::Value;
			}
			L::AfterArrayValue => match c {
				Some(p @ (',' | ']')) => {
					self.read();
					return Ok(Some(Token::Punctuator(p)));
				}
				_ => return Err(self.read_invalid()),
			},
			L::End => return Err(self.read_invalid()),
		}
		Ok(None)
	}

	fn literal(&mut self, rest: &str) -> PResult<()> {
		for expected in rest.chars() {
			if self.peek() != Some(expected) {
				return Err(self.read_invalid());
			}
			self.read();
		}
		Ok(())
	}

	fn escape(&mut self) -> PResult<Vec<u16>> {
		let c = self.peek();
		let simple = |ch: char| {
			let mut buffer = Vec::new();
			push_char(&mut buffer, ch);
			buffer
		};
		match c {
			Some('b') => {
				self.read();
				Ok(simple('\u{8}'))
			}
			Some('f') => {
				self.read();
				Ok(simple('\u{c}'))
			}
			Some('n') => {
				self.read();
				Ok(simple('\n'))
			}
			Some('r') => {
				self.read();
				Ok(simple('\r'))
			}
			Some('t') => {
				self.read();
				Ok(simple('\t'))
			}
			Some('v') => {
				self.read();
				Ok(simple('\u{b}'))
			}
			Some('0') => {
				self.read();
				if self.peek().is_some_and(|d| d.is_ascii_digit()) {
					return Err(self.read_invalid());
				}
				Ok(simple('\0'))
			}
			Some('x') => {
				self.read();
				let mut value = 0u32;
				for _ in 0..2 {
					match self.peek().and_then(|d| d.to_digit(16)) {
						Some(digit) => {
							self.read();
							value = value * 16 + digit;
						}
						None => return Err(self.read_invalid()),
					}
				}
				Ok(vec![value as u16])
			}
			Some('u') => {
				self.read();
				Ok(vec![self.unicode_escape()?])
			}
			Some('\n' | '\u{2028}' | '\u{2029}') => {
				self.read();
				Ok(Vec::new())
			}
			Some('\r') => {
				self.read();
				if self.peek() == Some('\n') {
					self.read();
				}
				Ok(Vec::new())
			}
			Some('1'..='9') | None => Err(self.read_invalid()),
			Some(other) => {
				self.read();
				Ok(simple(other))
			}
		}
	}

	fn unicode_escape(&mut self) -> PResult<u16> {
		let mut value = 0u32;
		for _ in 0..4 {
			match self.peek().and_then(|d| d.to_digit(16)) {
				Some(digit) => {
					self.read();
					value = value * 16 + digit;
				}
				None => return Err(self.read_invalid()),
			}
		}
		Ok(value as u16)
	}

	fn parse_token(&mut self, token: Token) -> PResult<bool> {
		use ParseState as P;
		if matches!(token, Token::Eof) {
			return match self.parse_state {
				P::End => Ok(true),
				_ => Err(self.invalid_eof()),
			};
		}
		match self.parse_state {
			P::Start | P::BeforePropertyValue => self.push(token)?,
			P::BeforePropertyName => match token {
				Token::Identifier(key) | Token::String(key) => {
					self.key = Some(key);
					self.parse_state = P::AfterPropertyName;
				}
				_ => self.pop(),
			},
			P::AfterPropertyName => self.parse_state = P::BeforePropertyValue,
			P::BeforeArrayValue => match token {
				Token::Punctuator(']') => self.pop(),
				other => self.push(other)?,
			},
			P::AfterPropertyValue => match token {
				Token::Punctuator(',') => self.parse_state = P::BeforePropertyName,
				_ => self.pop(),
			},
			P::AfterArrayValue => match token {
				Token::Punctuator(',') => self.parse_state = P::BeforeArrayValue,
				_ => self.pop(),
			},
			P::End => {}
		}
		Ok(false)
	}

	fn push(&mut self, token: Token) -> PResult<()> {
		let (value, container) = match token {
			Token::Punctuator('{') => (None, Some(Container::Object(Object::new()))),
			Token::Punctuator('[') => (None, Some(Container::Array(Vec::new()))),
			Token::Value(value) => (Some(value), None),
			Token::String(s) | Token::Identifier(s) => (Some(Value::String(s)), None),
			_ => return Ok(()),
		};
		match container {
			Some(container) => {
				let key = self.key.take();
				self.stack.push((container, key));
				self.parse_state = match self.stack.last().map(|(c, _)| c) {
					Some(Container::Array(_)) => ParseState::BeforeArrayValue,
					_ => ParseState::BeforePropertyName,
				};
			}
			None => {
				self.attach(value.unwrap_or(Value::Null));
				self.after_value();
			}
		}
		Ok(())
	}

	fn attach(&mut self, value: Value) {
		match self.stack.last_mut() {
			None => self.root = Some(value),
			Some((Container::Array(items), _)) => items.push(value),
			Some((Container::Object(object), _)) => {
				let key = self.key.take().unwrap_or_else(|| JStr::from(""));
				object.insert(key, value);
			}
		}
	}

	fn after_value(&mut self) {
		self.parse_state = match self.stack.last() {
			None => ParseState::End,
			Some((Container::Array(_), _)) => ParseState::AfterArrayValue,
			Some((Container::Object(_), _)) => ParseState::AfterPropertyValue,
		};
	}

	fn pop(&mut self) {
		let Some((container, key)) = self.stack.pop() else {
			return;
		};
		let value = match container {
			Container::Object(object) => Value::object(object),
			Container::Array(items) => Value::array(items),
		};
		self.key = key;
		self.attach(value);
		self.after_value();
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::js::json::stringify;

	fn ok(src: &str) -> String {
		stringify(&parse(src).unwrap_or_else(|e| panic!("{src:?}: {e}")))
	}

	fn err(src: &str) -> String {
		parse(src).unwrap_err().message
	}

	#[test]
	fn parses_json5_features() {
		assert_eq!(
			ok("// comment\n{ unquoted: 'single', \"double\": 1, /* block */ trailing: [1, 2,], }"),
			r#"{"unquoted":"single","double":1,"trailing":[1,2]}"#
		);
		assert_eq!(ok("0x1F"), "31");
		assert_eq!(ok("-0x10"), "-16");
		assert_eq!(ok(".5"), "0.5");
		assert_eq!(ok("5."), "5");
		assert_eq!(ok("+1e3"), "1000");
		assert!(parse("Infinity").unwrap().as_f64().unwrap().is_infinite());
		assert_eq!(parse("-Infinity").unwrap().as_f64().unwrap(), f64::NEG_INFINITY);
		assert!(parse("NaN").unwrap().as_f64().unwrap().is_nan());
		assert_eq!(ok("'line \\\ncontinued'"), r#""line continued""#);
		assert_eq!(ok(r#"'\x41\u0042\'"'"#), r#""AB'\"""#);
		assert_eq!(ok("{a:1,a:2,b:3}"), r#"{"a":2,"b":3}"#);
		assert_eq!(ok("{$_x1:true, \\u0061b: null}"), r#"{"$_x1":true,"ab":null}"#);
		assert_eq!(ok("[[],{}]"), "[[],{}]");
		assert_eq!(ok("\u{feff} 1 // end"), "1");
	}

	#[test]
	fn reports_errors_like_json5() {
		assert_eq!(err(""), "JSON5: invalid end of input at 1:1");
		assert_eq!(err("{"), "JSON5: invalid end of input at 1:2");
		assert_eq!(err("{a 1}"), "JSON5: invalid character '1' at 1:4");
		assert_eq!(err("[1 2]"), "JSON5: invalid character '2' at 1:4");
		assert_eq!(err("{\n  \"a\": foo\n}"), "JSON5: invalid character 'o' at 2:9");
		assert_eq!(err("'abc"), "JSON5: invalid end of input at 1:5");
		assert_eq!(err("'a\nb'"), "JSON5: invalid character '\\n' at 2:0");
		assert_eq!(err("1 2"), "JSON5: invalid character '2' at 1:3");
		assert_eq!(err("/x"), "JSON5: invalid character 'x' at 1:2");
		assert_eq!(err("\"\\1\""), "JSON5: invalid character '1' at 1:3");
		assert_eq!(err("{\\u0031:1}"), "JSON5: invalid identifier character at 1:2");
		assert_eq!(parse("x").unwrap_err().to_string(), "SyntaxError: JSON5: invalid character 'x' at 1:1");
	}
}
