//! jsep 1.4.0 with the plugins jsonpath-plus registers: ternary, regex
//! literals and assignment (incl. `++`/`--`), plus the `typeof`/`void`
//! unary operators and the `undefined` literal.
//!
//! Works on UTF-16 code units like the original (`charCodeAt`).

use std::sync::Arc;

use super::regexp::JsRegExp;
use super::value::{JsError, JsResult};
use crate::js::json::JStr;

#[derive(Clone, Debug)]
pub enum Literal {
	Num(f64),
	Str(JStr),
	Bool(bool),
	Null,
	Undefined,
	RegExp(Arc<JsRegExp>),
}

#[derive(Clone, Debug)]
pub enum Node {
	Compound(Vec<Node>),
	Sequence(Vec<Node>),
	Identifier(String),
	Member {
		object: Box<Node>,
		property: Box<Node>,
		computed: bool,
	},
	Literal(Literal),
	This,
	Call {
		callee: Box<Node>,
		arguments: Vec<Node>,
	},
	Unary {
		operator: String,
		argument: Box<Node>,
	},
	Binary {
		operator: String,
		left: Box<Node>,
		right: Box<Node>,
	},
	Assignment {
		operator: String,
		left: Box<Node>,
		right: Box<Node>,
	},
	Update {
		operator: &'static str,
		argument: Box<Node>,
		prefix: bool,
	},
	/// `None` entries are array holes (`[1,,2]`).
	Array(Vec<Option<Node>>),
	Conditional {
		test: Box<Node>,
		consequent: Box<Node>,
		alternate: Box<Node>,
	},
}

impl Node {
	fn operator(&self) -> Option<&str> {
		match self {
			Node::Unary { operator, .. } | Node::Binary { operator, .. } | Node::Assignment { operator, .. } => {
				Some(operator)
			}
			Node::Update { operator, .. } => Some(operator),
			_ => None,
		}
	}

	fn is_identifier_or_member(&self) -> bool {
		matches!(self, Node::Identifier(_) | Node::Member { .. })
	}
}

const ASSIGNMENT_OPERATORS: &[&str] =
	&["=", "*=", "**=", "/=", "%=", "+=", "-=", "<<=", ">>=", ">>>=", "&=", "^=", "|=", "||=", "&&=", "??="];

fn binary_precedence(op: &str) -> f64 {
	match op {
		"||" | "??" => 1.0,
		"&&" => 2.0,
		"|" => 3.0,
		"^" => 4.0,
		"&" => 5.0,
		"==" | "!=" | "===" | "!==" => 6.0,
		"<" | ">" | "<=" | ">=" => 7.0,
		"<<" | ">>" | ">>>" => 8.0,
		"+" | "-" => 9.0,
		"*" | "/" | "%" => 10.0,
		"**" => 11.0,
		_ if ASSIGNMENT_OPERATORS.contains(&op) => 0.9,
		_ => 0.0,
	}
}

fn is_binary_op(op: &str) -> bool {
	binary_precedence(op) != 0.0
}

fn is_right_associative(op: &str) -> bool {
	op == "**" || ASSIGNMENT_OPERATORS.contains(&op)
}

const UNARY_OPS: &[&str] = &["-", "!", "~", "+", "typeof", "void"];
const MAX_UNOP_LEN: usize = 6;
const MAX_BINOP_LEN: usize = 4;

const TAB: u16 = 9;
const LF: u16 = 10;
const CR: u16 = 13;
const SPACE: u16 = 32;
const PERIOD: u16 = 46;
const COMMA: u16 = 44;
const SQUOTE: u16 = 39;
const DQUOTE: u16 = 34;
const OPAREN: u16 = 40;
const CPAREN: u16 = 41;
const OBRACK: u16 = 91;
const CBRACK: u16 = 93;
const QUMARK: u16 = 63;
const SEMCOL: u16 = 59;
const COLON: u16 = 58;
const FSLASH: u16 = 47;
const BSLASH: u16 = 92;
const PLUS: u16 = 43;
const MINUS: u16 = 45;

fn is_decimal_digit(ch: u16) -> bool {
	(48..=57).contains(&ch)
}

fn is_identifier_start(ch: u16) -> bool {
	(65..=90).contains(&ch)
		|| (97..=122).contains(&ch)
		|| (ch >= 128 && ch != u16::MAX && !is_binary_op(&String::from_utf16_lossy(&[ch])))
		|| ch == b'$' as u16
		|| ch == b'_' as u16
}

fn is_identifier_part(ch: u16) -> bool {
	is_identifier_start(ch) || is_decimal_digit(ch)
}

pub fn parse(expr: &str) -> JsResult<Node> {
	let mut parser = Jsep {
		expr: expr.encode_utf16().collect(),
		index: 0,
	};
	let mut nodes = parser.gobble_expressions(None)?;
	Ok(if nodes.len() == 1 { nodes.pop().unwrap() } else { Node::Compound(nodes) })
}

struct Jsep {
	expr: Vec<u16>,
	index: usize,
}

impl Jsep {
	/// `charCodeAt(index)`; `NaN` past the end is modelled as `u16::MAX`, which
	/// no character class accepts.
	fn code(&self) -> u16 {
		self.code_at(self.index)
	}

	fn code_at(&self, index: usize) -> u16 {
		self.expr.get(index).copied().unwrap_or(u16::MAX)
	}

	fn char(&self) -> String {
		match self.expr.get(self.index) {
			Some(unit) => String::from_utf16_lossy(&[*unit]),
			None => String::new(),
		}
	}

	fn substr(&self, start: usize, len: usize) -> String {
		let end = (start + len).min(self.expr.len());
		if start >= end {
			return String::new();
		}
		String::from_utf16_lossy(&self.expr[start..end])
	}

	fn throw_error<T>(&self, message: impl AsRef<str>) -> JsResult<T> {
		Err(JsError::error(format!("{} at character {}", message.as_ref(), self.index)))
	}

	fn gobble_spaces(&mut self) {
		let mut ch = self.code();
		while ch == SPACE || ch == TAB || ch == LF || ch == CR {
			self.index += 1;
			ch = self.code();
		}
	}

	fn gobble_expressions(&mut self, until: Option<u16>) -> JsResult<Vec<Node>> {
		let mut nodes = Vec::new();
		while self.index < self.expr.len() {
			let ch_i = self.code();
			if ch_i == SEMCOL || ch_i == COMMA {
				self.index += 1;
			} else if let Some(node) = self.gobble_expression()? {
				nodes.push(node);
			} else if self.index < self.expr.len() {
				if Some(ch_i) == until {
					break;
				}
				return self.throw_error(format!("Unexpected \"{}\"", self.char()));
			}
		}
		Ok(nodes)
	}

	fn gobble_expression(&mut self) -> JsResult<Option<Node>> {
		let node = self.gobble_binary_expression()?;
		self.gobble_spaces();
		self.after_expression(node)
	}

	/// `after-expression` hooks: ternary, then assignment.
	fn after_expression(&mut self, node: Option<Node>) -> JsResult<Option<Node>> {
		let mut node = node;
		if let Some(test) = node.take() {
			node = Some(if self.code() == QUMARK {
				self.index += 1;
				let Some(consequent) = self.gobble_expression()? else {
					return self.throw_error("Expected expression");
				};
				self.gobble_spaces();
				if self.code() != COLON {
					return self.throw_error("Expected :");
				}
				self.index += 1;
				let Some(alternate) = self.gobble_expression()? else {
					return self.throw_error("Expected expression");
				};
				rotate_conditional(test, consequent, alternate)
			} else {
				test
			});
		}
		if let Some(node) = node.as_mut() {
			update_binaries_to_assignments(node);
		}
		Ok(node)
	}

	fn gobble_binary_op(&mut self) -> Option<String> {
		self.gobble_spaces();
		let mut to_check = self.substr(self.index, MAX_BINOP_LEN);
		let mut tc_len = to_check.encode_utf16().count();
		while tc_len > 0 {
			if is_binary_op(&to_check)
				&& (!is_identifier_start(self.code())
					|| (self.index + tc_len < self.expr.len() && !is_identifier_part(self.code_at(self.index + tc_len))))
			{
				self.index += tc_len;
				return Some(to_check);
			}
			tc_len -= 1;
			to_check = self.substr(self.index, tc_len);
		}
		None
	}

	fn gobble_binary_expression(&mut self) -> JsResult<Option<Node>> {
		let Some(left) = self.gobble_token()? else {
			return Ok(None);
		};
		let Some(biop) = self.gobble_binary_op() else {
			return Ok(Some(left));
		};
		enum Entry {
			Node(Node),
			Op { value: String, prec: f64, right_a: bool },
		}
		let Some(right) = self.gobble_token()? else {
			return self.throw_error(format!("Expected expression after {biop}"));
		};
		let mut stack = vec![
			Entry::Node(left),
			Entry::Op {
				prec: binary_precedence(&biop),
				right_a: is_right_associative(&biop),
				value: biop,
			},
			Entry::Node(right),
		];
		while let Some(biop) = self.gobble_binary_op() {
			let prec = binary_precedence(&biop);
			if prec == 0.0 {
				self.index -= biop.encode_utf16().count();
				break;
			}
			let right_a = is_right_associative(&biop);
			let compare_prev = |entry: &Entry| match entry {
				Entry::Op {
					prec: prev_prec,
					right_a: prev_right_a,
					..
				} => {
					if right_a && *prev_right_a {
						prec > *prev_prec
					} else {
						prec <= *prev_prec
					}
				}
				Entry::Node(_) => false,
			};
			while stack.len() > 2 && compare_prev(&stack[stack.len() - 2]) {
				let Some(Entry::Node(right)) = stack.pop() else { unreachable!() };
				let Some(Entry::Op { value, .. }) = stack.pop() else { unreachable!() };
				let Some(Entry::Node(left)) = stack.pop() else { unreachable!() };
				stack.push(Entry::Node(Node::Binary {
					operator: value,
					left: Box::new(left),
					right: Box::new(right),
				}));
			}
			let Some(node) = self.gobble_token()? else {
				return self.throw_error(format!("Expected expression after {biop}"));
			};
			stack.push(Entry::Op {
				value: biop,
				prec,
				right_a,
			});
			stack.push(Entry::Node(node));
		}
		let mut node = match stack.pop() {
			Some(Entry::Node(node)) => node,
			_ => unreachable!(),
		};
		while stack.len() > 1 {
			let Some(Entry::Op { value, .. }) = stack.pop() else { unreachable!() };
			let Some(Entry::Node(left)) = stack.pop() else { unreachable!() };
			node = Node::Binary {
				operator: value,
				left: Box::new(left),
				right: Box::new(node),
			};
		}
		Ok(Some(node))
	}

	fn gobble_token(&mut self) -> JsResult<Option<Node>> {
		self.gobble_spaces();
		if let Some(node) = self.gobble_token_hooks()? {
			return self.after_token(Some(node));
		}
		let ch = self.code();
		if is_decimal_digit(ch) || ch == PERIOD {
			return self.gobble_numeric_literal().map(Some);
		}
		let mut node = None;
		if ch == SQUOTE || ch == DQUOTE {
			node = Some(self.gobble_string_literal()?);
		} else if ch == OBRACK {
			node = Some(self.gobble_array()?);
		} else {
			let mut tc_len = MAX_UNOP_LEN.min(self.expr.len().saturating_sub(self.index));
			while tc_len > 0 {
				let to_check = self.substr(self.index, tc_len);
				if UNARY_OPS.contains(&to_check.as_str())
					&& (!is_identifier_start(self.code())
						|| (self.index + tc_len < self.expr.len()
							&& !is_identifier_part(self.code_at(self.index + tc_len))))
				{
					self.index += tc_len;
					let Some(argument) = self.gobble_token()? else {
						return self.throw_error("missing unaryOp argument");
					};
					return self.after_token(Some(Node::Unary {
						operator: to_check,
						argument: Box::new(argument),
					}));
				}
				tc_len -= 1;
			}
			if is_identifier_start(ch) {
				let name = self.gobble_identifier()?;
				node = Some(match name.as_str() {
					"true" => Node::Literal(Literal::Bool(true)),
					"false" => Node::Literal(Literal::Bool(false)),
					"null" => Node::Literal(Literal::Null),
					"undefined" => Node::Literal(Literal::Undefined),
					"this" => Node::This,
					_ => Node::Identifier(name),
				});
			} else if ch == OPAREN {
				node = self.gobble_group()?;
			}
		}
		let Some(node) = node else {
			return self.after_token(None);
		};
		let node = self.gobble_token_property(node)?;
		self.after_token(Some(node))
	}

	/// `gobble-token` hooks: regex literal, then prefix `++`/`--`.
	fn gobble_token_hooks(&mut self) -> JsResult<Option<Node>> {
		if self.code() == FSLASH {
			self.index += 1;
			let pattern_index = self.index;
			let mut in_char_set = false;
			while self.index < self.expr.len() {
				if self.code() == FSLASH && !in_char_set {
					let pattern = String::from_utf16_lossy(&self.expr[pattern_index..self.index]);
					let mut flags = String::new();
					loop {
						self.index += 1;
						if self.index >= self.expr.len() {
							break;
						}
						let code = self.code();
						if (97..=122).contains(&code) || (65..=90).contains(&code) || (48..=57).contains(&code) {
							flags.push_str(&self.char());
						} else {
							break;
						}
					}
					let regexp = match JsRegExp::new(&pattern, &flags) {
						Ok(regexp) => regexp,
						Err(message) => return self.throw_error(message),
					};
					let node = Node::Literal(Literal::RegExp(Arc::new(regexp)));
					return self.gobble_token_property(node).map(Some);
				}
				if self.code() == OBRACK {
					in_char_set = true;
				} else if in_char_set && self.code() == CBRACK {
					in_char_set = false;
				}
				self.index += if self.code() == BSLASH { 2 } else { 1 };
			}
			return self.throw_error("Unclosed Regex");
		}
		let code = self.code();
		if (code == PLUS || code == MINUS) && self.code_at(self.index + 1) == code {
			self.index += 2;
			let operator = if code == PLUS { "++" } else { "--" };
			let identifier = Node::Identifier(self.gobble_identifier()?);
			let argument = self.gobble_token_property(identifier)?;
			if !argument.is_identifier_or_member() {
				return self.throw_error(format!("Unexpected {operator}"));
			}
			return Ok(Some(Node::Update {
				operator,
				argument: Box::new(argument),
				prefix: true,
			}));
		}
		Ok(None)
	}

	/// `after-token` hook: postfix `++`/`--`.
	fn after_token(&mut self, node: Option<Node>) -> JsResult<Option<Node>> {
		let Some(node) = node else {
			return Ok(None);
		};
		let code = self.code();
		if (code == PLUS || code == MINUS) && self.code_at(self.index + 1) == code {
			if !node.is_identifier_or_member() {
				let operator = node.operator().unwrap_or("undefined").to_string();
				return self.throw_error(format!("Unexpected {operator}"));
			}
			self.index += 2;
			return Ok(Some(Node::Update {
				operator: if code == PLUS { "++" } else { "--" },
				argument: Box::new(node),
				prefix: false,
			}));
		}
		Ok(Some(node))
	}

	fn gobble_token_property(&mut self, mut node: Node) -> JsResult<Node> {
		self.gobble_spaces();
		let mut ch = self.code();
		while ch == PERIOD || ch == OBRACK || ch == OPAREN || ch == QUMARK {
			let mut optional = false;
			if ch == QUMARK {
				if self.code_at(self.index + 1) != PERIOD {
					break;
				}
				optional = true;
				self.index += 2;
				self.gobble_spaces();
				ch = self.code();
			}
			self.index += 1;
			if ch == OBRACK {
				let Some(property) = self.gobble_expression()? else {
					return self.throw_error(format!("Unexpected \"{}\"", self.char()));
				};
				node = Node::Member {
					object: Box::new(node),
					property: Box::new(property),
					computed: true,
				};
				self.gobble_spaces();
				if self.code() != CBRACK {
					return self.throw_error("Unclosed [");
				}
				self.index += 1;
			} else if ch == OPAREN {
				let arguments = self.gobble_arguments(CPAREN)?;
				let arguments = arguments.into_iter().map(|arg| arg.unwrap_or(Node::Literal(Literal::Null))).collect();
				node = Node::Call {
					callee: Box::new(node),
					arguments,
				};
			} else if ch == PERIOD || optional {
				if optional {
					self.index -= 1;
				}
				self.gobble_spaces();
				let name = self.gobble_identifier()?;
				node = Node::Member {
					object: Box::new(node),
					property: Box::new(Node::Identifier(name)),
					computed: false,
				};
			}
			self.gobble_spaces();
			ch = self.code();
		}
		Ok(node)
	}

	fn gobble_numeric_literal(&mut self) -> JsResult<Node> {
		let mut number = String::new();
		while is_decimal_digit(self.code()) {
			number.push_str(&self.char());
			self.index += 1;
		}
		if self.code() == PERIOD {
			number.push('.');
			self.index += 1;
			while is_decimal_digit(self.code()) {
				number.push_str(&self.char());
				self.index += 1;
			}
		}
		let ch = self.char();
		if ch == "e" || ch == "E" {
			number.push_str(&ch);
			self.index += 1;
			let ch = self.char();
			if ch == "+" || ch == "-" {
				number.push_str(&ch);
				self.index += 1;
			}
			while is_decimal_digit(self.code()) {
				number.push_str(&self.char());
				self.index += 1;
			}
			if !is_decimal_digit(self.code_at(self.index.wrapping_sub(1))) {
				return self.throw_error(format!("Expected exponent ({number}{})", self.char()));
			}
		}
		let ch_code = self.code();
		if is_identifier_start(ch_code) {
			return self.throw_error(format!("Variable names cannot start with a number ({number}{})", self.char()));
		} else if ch_code == PERIOD || number == "." {
			return self.throw_error("Unexpected period");
		}
		Ok(Node::Literal(Literal::Num(parse_float(&number))))
	}

	fn gobble_string_literal(&mut self) -> JsResult<Node> {
		let mut out: Vec<u16> = Vec::new();
		let quote = self.code();
		self.index += 1;
		let mut closed = false;
		while self.index < self.expr.len() {
			let ch = self.code();
			self.index += 1;
			if ch == quote {
				closed = true;
				break;
			} else if ch == BSLASH {
				let escaped = self.code();
				self.index += 1;
				match escaped {
					0x6e => out.push(LF),
					0x72 => out.push(CR),
					0x74 => out.push(TAB),
					0x62 => out.push(8),
					0x66 => out.push(12),
					0x76 => out.push(11),
					u16::MAX => {}
					other => out.push(other),
				}
			} else {
				out.push(ch);
			}
		}
		if !closed {
			return self.throw_error(format!("Unclosed quote after \"{}\"", String::from_utf16_lossy(&out)));
		}
		Ok(Node::Literal(Literal::Str(JStr::from_utf16(&out))))
	}

	fn gobble_identifier(&mut self) -> JsResult<String> {
		let start = self.index;
		if is_identifier_start(self.code()) {
			self.index += 1;
		} else {
			return self.throw_error(format!("Unexpected {}", self.char()));
		}
		while self.index < self.expr.len() && is_identifier_part(self.code()) {
			self.index += 1;
		}
		Ok(String::from_utf16_lossy(&self.expr[start..self.index]))
	}

	fn gobble_arguments(&mut self, termination: u16) -> JsResult<Vec<Option<Node>>> {
		let mut args: Vec<Option<Node>> = Vec::new();
		let mut closed = false;
		let mut separator_count = 0usize;
		while self.index < self.expr.len() {
			self.gobble_spaces();
			let ch_i = self.code();
			if ch_i == termination {
				closed = true;
				self.index += 1;
				if termination == CPAREN && separator_count > 0 && separator_count >= args.len() {
					return self.throw_error(format!("Unexpected token {}", String::from_utf16_lossy(&[termination])));
				}
				break;
			} else if ch_i == COMMA {
				self.index += 1;
				separator_count += 1;
				if separator_count != args.len() {
					if termination == CPAREN {
						return self.throw_error("Unexpected token ,");
					} else if termination == CBRACK {
						while args.len() < separator_count {
							args.push(None);
						}
					}
				}
			} else if args.len() != separator_count && separator_count != 0 {
				return self.throw_error("Expected comma");
			} else {
				let node = self.gobble_expression()?;
				match node {
					None | Some(Node::Compound(_)) => return self.throw_error("Expected comma"),
					Some(node) => args.push(Some(node)),
				}
			}
		}
		if !closed {
			return self.throw_error(format!("Expected {}", String::from_utf16_lossy(&[termination])));
		}
		Ok(args)
	}

	fn gobble_group(&mut self) -> JsResult<Option<Node>> {
		self.index += 1;
		let mut nodes = self.gobble_expressions(Some(CPAREN))?;
		if self.code() == CPAREN {
			self.index += 1;
			Ok(match nodes.len() {
				0 => None,
				1 => nodes.pop(),
				_ => Some(Node::Sequence(nodes)),
			})
		} else {
			self.throw_error("Unclosed (")
		}
	}

	fn gobble_array(&mut self) -> JsResult<Node> {
		self.index += 1;
		Ok(Node::Array(self.gobble_arguments(CBRACK)?))
	}
}

/// `parseFloat` of a jsep numeric literal (`5.`, `.5`, `1e3`).
fn parse_float(text: &str) -> f64 {
	crate::js::number::string_to_number(text)
}

/// The ternary plugin's fix-up for tests containing assignments.
fn rotate_conditional(test: Node, consequent: Node, alternate: Node) -> Node {
	let lower_than_conditional = |node: &Node| match node {
		Node::Binary { operator, .. } => binary_precedence(operator) <= 0.9,
		_ => false,
	};
	if !lower_than_conditional(&test) {
		return Node::Conditional {
			test: Box::new(test),
			consequent: Box::new(consequent),
			alternate: Box::new(alternate),
		};
	}
	let mut root = test;
	{
		let mut current = &mut root;
		loop {
			let descend = match current {
				Node::Binary { right, .. } => lower_than_conditional(right),
				_ => false,
			};
			if !descend {
				break;
			}
			let Node::Binary { right, .. } = current else { unreachable!() };
			current = right.as_mut();
		}
		if let Node::Binary { right, .. } = current {
			let inner_test = std::mem::replace(right.as_mut(), Node::Literal(Literal::Undefined));
			**right = Node::Conditional {
				test: Box::new(inner_test),
				consequent: Box::new(consequent),
				alternate: Box::new(alternate),
			};
		}
	}
	root
}

/// The assignment plugin's `updateBinariesToAssignments`.
fn update_binaries_to_assignments(node: &mut Node) {
	if let Node::Binary { operator, .. } = node {
		if ASSIGNMENT_OPERATORS.contains(&operator.as_str()) {
			let Node::Binary { operator, left, right } =
				std::mem::replace(node, Node::Literal(Literal::Undefined))
			else {
				unreachable!()
			};
			*node = Node::Assignment { operator, left, right };
		}
	}
	match node {
		Node::Assignment { left, right, .. } => {
			update_binaries_to_assignments(left);
			update_binaries_to_assignments(right);
		}
		_ if node.operator().is_some() => {}
		Node::Compound(nodes) | Node::Sequence(nodes) => nodes.iter_mut().for_each(update_binaries_to_assignments),
		Node::Member { object, property, .. } => {
			update_binaries_to_assignments(object);
			update_binaries_to_assignments(property);
		}
		Node::Call { callee, arguments } => {
			arguments.iter_mut().for_each(update_binaries_to_assignments);
			update_binaries_to_assignments(callee);
		}
		Node::Array(elements) => elements.iter_mut().flatten().for_each(update_binaries_to_assignments),
		Node::Conditional {
			test,
			consequent,
			alternate,
		} => {
			update_binaries_to_assignments(test);
			update_binaries_to_assignments(consequent);
			update_binaries_to_assignments(alternate);
		}
		_ => {}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn precedence_and_errors() {
		let node = parse("_$_v.a + 1 * 2 == 3 && !x").unwrap();
		assert!(matches!(node, Node::Binary { ref operator, .. } if operator == "&&"));
		assert_eq!(parse("@").unwrap_err().to_string(), "Error: Unexpected \"@\" at character 0");
		assert!(matches!(parse("a = 1").unwrap(), Node::Assignment { .. }));
		assert!(matches!(parse("a ? b : c").unwrap(), Node::Conditional { .. }));
		assert!(matches!(parse("a, b").unwrap(), Node::Compound(_)));
		assert!(matches!(parse("x.y++").unwrap(), Node::Update { prefix: false, .. }));
		assert!(matches!(parse("/a/i.test(x)").unwrap(), Node::Call { .. }));
		assert_eq!(parse("'abc").unwrap_err().message, "Unclosed quote after \"abc\" at character 4");
		assert_eq!(parse("1a").unwrap_err().message, "Variable names cannot start with a number (1a) at character 1");
		assert_eq!(parse("(1").unwrap_err().message, "Unclosed ( at character 2");
		assert!(matches!(parse("typeof x").unwrap(), Node::Unary { .. }));
		assert!(matches!(parse("typeof").unwrap(), Node::Identifier(_)));
	}
}
