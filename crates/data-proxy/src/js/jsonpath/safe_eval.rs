//! jsonpath-plus `SafeEval`: a tiny interpreter over the jsep AST.

use std::collections::HashMap;
use std::sync::Arc;

use super::jsep::{Literal, Node};
use super::value::{add, bitwise, call_method, compare, loose_equals, strict_equals, JsError, JsResult, JsVal};
use crate::js::number::to_int32;

pub type Subs = HashMap<String, JsVal>;

const BLOCKED_PROTO_PROPERTIES: &[&str] = &[
	"constructor",
	"__proto__",
	"__defineGetter__",
	"__defineSetter__",
	"__lookupGetter__",
	"__lookupSetter__",
];

/// `SafeEval.evalAst(ast, subs)`; `subs` is `None` where the original passes
/// `undefined` (computed member properties).
pub fn eval_ast(ast: &Node, mut subs: Option<&mut Subs>) -> JsResult<JsVal> {
	match ast {
		Node::Binary { operator, left, right } => {
			let a = eval_ast(left, subs.as_deref_mut())?;
			let mut b = || eval_ast(right, subs.as_deref_mut());
			let numeric = |f: fn(f64, f64) -> f64, a: &JsVal, b: JsVal| {
				JsVal::Num(f(a.to_primitive().to_number(), b.to_primitive().to_number()))
			};
			Ok(match operator.as_str() {
				"||" => {
					if a.truthy() {
						a
					} else {
						b()?
					}
				}
				"&&" => {
					if a.truthy() {
						b()?
					} else {
						a
					}
				}
				"|" | "^" | "&" | "<<" | ">>" | ">>>" => {
					let b = b()?;
					bitwise(operator, &a.to_primitive(), &b.to_primitive())
				}
				"==" => JsVal::Bool(loose_equals(&a, &b()?)),
				"!=" => JsVal::Bool(!loose_equals(&a, &b()?)),
				"===" => JsVal::Bool(strict_equals(&a, &b()?)),
				"!==" => JsVal::Bool(!strict_equals(&a, &b()?)),
				"<" => JsVal::Bool(compare(&a, &b()?).is_some_and(|o| o.is_lt())),
				">" => JsVal::Bool(compare(&a, &b()?).is_some_and(|o| o.is_gt())),
				"<=" => JsVal::Bool(compare(&a, &b()?).is_some_and(|o| o.is_le())),
				">=" => JsVal::Bool(compare(&a, &b()?).is_some_and(|o| o.is_ge())),
				"+" => add(&a, &b()?),
				"-" => numeric(|x, y| x - y, &a, b()?),
				"*" => numeric(|x, y| x * y, &a, b()?),
				"/" => numeric(|x, y| x / y, &a, b()?),
				"%" => numeric(|x, y| x % y, &a, b()?),
				_ => {
					return Err(JsError::type_error("{(intermediate value)}[ast.operator] is not a function"))
				}
			})
		}
		Node::Compound(body) => {
			let mut last = JsVal::Undefined;
			let mut i = 0;
			while i < body.len() {
				if let Node::Identifier(name) = &body[i] {
					if ["var", "let", "const"].contains(&name.as_str())
						&& matches!(body.get(i + 1), Some(Node::Assignment { .. }))
					{
						i += 1;
					}
				}
				last = eval_ast(&body[i], subs.as_deref_mut())?;
				i += 1;
			}
			Ok(last)
		}
		Node::Conditional {
			test,
			consequent,
			alternate,
		} => {
			if eval_ast(test, subs.as_deref_mut())?.truthy() {
				eval_ast(consequent, subs)
			} else {
				eval_ast(alternate, subs)
			}
		}
		Node::Identifier(name) => match subs {
			Some(subs) => match subs.get(name) {
				Some(value) => Ok(value.clone()),
				None => Err(JsError::reference_error(format!("{name} is not defined"))),
			},
			None => Err(JsError::type_error("Cannot convert undefined or null to object")),
		},
		Node::Literal(literal) => Ok(match literal {
			Literal::Num(n) => JsVal::Num(*n),
			Literal::Str(s) => JsVal::Str(s.clone()),
			Literal::Bool(b) => JsVal::Bool(*b),
			Literal::Null => JsVal::Null,
			Literal::Undefined => JsVal::Undefined,
			Literal::RegExp(regexp) => JsVal::RegExp(regexp.clone()),
		}),
		Node::Member {
			object,
			property,
			computed,
		} => {
			let prop = if *computed {
				eval_ast(property, None)?.to_js_string()
			} else {
				match property.as_ref() {
					Node::Identifier(name) => name.clone(),
					_ => "undefined".into(),
				}
			};
			let obj = eval_ast(object, subs)?;
			if obj.is_nullish() || (!obj.has_own(&prop) && BLOCKED_PROTO_PROPERTIES.contains(&prop.as_str())) {
				return Err(JsError::type_error(format!(
					"Cannot read properties of {} (reading '{prop}')",
					obj.to_js_string()
				)));
			}
			Ok(obj.get(&prop))
		}
		Node::Unary { operator, argument } => {
			let value = eval_ast(argument, subs)?;
			Ok(match operator.as_str() {
				"-" => JsVal::Num(-value.to_primitive().to_number()),
				"!" => JsVal::Bool(!value.truthy()),
				"~" => JsVal::Num(!to_int32(value.to_primitive().to_number()) as f64),
				"+" => JsVal::Num(value.to_primitive().to_number()),
				"typeof" => JsVal::str(value.type_of()),
				_ => JsVal::Undefined,
			})
		}
		Node::Array(elements) => {
			let mut out = Vec::with_capacity(elements.len());
			for element in elements {
				match element {
					Some(element) => out.push(eval_ast(element, subs.as_deref_mut())?),
					None => return Err(JsError::type_error("Cannot read properties of null (reading 'type')")),
				}
			}
			Ok(JsVal::Arr(Arc::new(out)))
		}
		Node::Call { callee, arguments } => {
			let mut args = Vec::with_capacity(arguments.len());
			for argument in arguments {
				args.push(eval_ast(argument, subs.as_deref_mut())?);
			}
			match eval_ast(callee, subs)? {
				JsVal::Func(method) => call_method(&method, &args),
				_ => Err(JsError::type_error("func is not a function")),
			}
		}
		Node::Assignment { left, right, .. } => {
			let Node::Identifier(id) = left.as_ref() else {
				return Err(JsError::syntax_error("Invalid left-hand side in assignment"));
			};
			let value = eval_ast(right, subs.as_deref_mut())?;
			match subs {
				Some(subs) => {
					subs.insert(id.clone(), value.clone());
					Ok(value)
				}
				None => Err(JsError::type_error(format!("Cannot set properties of undefined (setting '{id}')"))),
			}
		}
		Node::Sequence(_) | Node::This | Node::Update { .. } => Err(JsError::syntax_error("Unexpected expression")),
	}
}

#[cfg(test)]
mod tests {
	use super::super::jsep::parse;
	use super::*;

	fn run(code: &str) -> JsResult<JsVal> {
		let mut subs = Subs::new();
		subs.insert("x".into(), JsVal::Num(5.0));
		eval_ast(&parse(code)?, Some(&mut subs))
	}

	#[test]
	fn evaluates_like_js() {
		assert_eq!(run("x + 1 == '6'").unwrap().to_js_string(), "true");
		assert_eq!(run("'a' + x").unwrap().to_js_string(), "a5");
		assert_eq!(run("y = 3; y * x").unwrap().to_js_string(), "15");
		assert_eq!(run("typeof x").unwrap().to_js_string(), "number");
		assert_eq!(run("x > 3 ? 'big' : 'small'").unwrap().to_js_string(), "big");
		assert_eq!(run("'abc'.toUpperCase()").unwrap().to_js_string(), "ABC");
		assert_eq!(run("[1, 2].includes(2)").unwrap().to_js_string(), "true");
		assert_eq!(run("~x").unwrap().to_js_string(), "-6");
		assert_eq!(run("z").unwrap_err().to_string(), "ReferenceError: z is not defined");
		assert_eq!(run("x[y]").unwrap_err().message, "Cannot convert undefined or null to object");
		assert_eq!(run("x.y.z").unwrap_err().message, "Cannot read properties of undefined (reading 'z')");
		assert_eq!(run("x.constructor").unwrap_err().message, "Cannot read properties of 5 (reading 'constructor')");
		assert_eq!(run("this").unwrap_err().to_string(), "SyntaxError: Unexpected expression");
		assert_eq!(run("x.y = 1").unwrap_err().message, "Invalid left-hand side in assignment");
	}
}
