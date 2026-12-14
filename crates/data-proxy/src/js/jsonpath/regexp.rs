//! JavaScript regular expressions on top of `fancy-regex`.
//!
//! Patterns are rewritten so ASCII-only JS classes keep their meaning
//! (`\d` is `[0-9]`, `.` excludes all JS line terminators, ...). `lastIndex`
//! state of global/sticky regexes is not modelled.

use std::sync::Arc;

use super::value::JsVal;

const JS_WHITESPACE: &str = r"\t\n\x0B\x0C\r \u{a0}\u{1680}\u{2000}-\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}";
const LINE_TERMINATORS: &str = r"\n\r\u{2028}\u{2029}";

#[derive(Debug)]
pub struct JsRegExp {
	pub source: String,
	pub flags: String,
	pub global: bool,
	regex: fancy_regex::Regex,
}

impl std::fmt::Display for JsRegExp {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "/{}/{}", self.source, self.flags)
	}
}

impl JsRegExp {
	/// `new RegExp(pattern, flags)`; `Err` carries the JS error message.
	pub fn new(pattern: &str, flags: &str) -> Result<JsRegExp, String> {
		let mut seen = String::new();
		for flag in flags.chars() {
			if !"dgimsuvy".contains(flag) || seen.contains(flag) {
				return Err(format!("Invalid flags supplied to RegExp constructor '{flags}'"));
			}
			seen.push(flag);
		}
		let translated = translate(pattern, flags.contains('s'))
			.map_err(|reason| format!("Invalid regular expression: /{pattern}/{flags}: {reason}"))?;
		let mut prefix = String::new();
		if flags.contains('i') {
			prefix.push('i');
		}
		if flags.contains('m') {
			prefix.push('m');
		}
		let full = if prefix.is_empty() {
			translated
		} else {
			format!("(?{prefix}){translated}")
		};
		let regex = fancy_regex::Regex::new(&full)
			.map_err(|error| format!("Invalid regular expression: /{pattern}/{flags}: {error}"))?;
		Ok(JsRegExp {
			source: if pattern.is_empty() { "(?:)".into() } else { pattern.to_string() },
			flags: flags.to_string(),
			global: flags.contains('g'),
			regex,
		})
	}

	pub fn regex(&self) -> &fancy_regex::Regex {
		&self.regex
	}

	pub fn is_match(&self, input: &str) -> bool {
		self.regex.is_match(input).unwrap_or(false)
	}

	/// `RegExp.prototype.exec` (match array or `null`).
	pub fn exec(&self, input: &str) -> JsVal {
		match self.regex.captures(input) {
			Ok(Some(captures)) => {
				let groups = captures
					.iter()
					.map(|group| match group {
						Some(m) => JsVal::from(m.as_str()),
						None => JsVal::Undefined,
					})
					.collect();
				JsVal::Arr(Arc::new(groups))
			}
			_ => JsVal::Null,
		}
	}

	/// `String.prototype.match(regexp)`.
	pub fn match_str(&self, input: &str) -> JsVal {
		if !self.global {
			return self.exec(input);
		}
		let matches: Vec<JsVal> = self
			.regex
			.find_iter(input)
			.filter_map(Result::ok)
			.map(|m| JsVal::from(m.as_str()))
			.collect();
		if matches.is_empty() {
			JsVal::Null
		} else {
			JsVal::Arr(Arc::new(matches))
		}
	}

	pub fn split(&self, input: &str) -> Vec<String> {
		let mut parts = Vec::new();
		let mut last = 0;
		for m in self.regex.find_iter(input).filter_map(Result::ok) {
			if m.end() == m.start() && (m.start() == 0 || m.start() == input.len()) {
				continue;
			}
			parts.push(input[last..m.start()].to_string());
			last = m.end();
		}
		parts.push(input[last..].to_string());
		parts
	}
}

/// Rewrites a JS pattern into `fancy-regex` syntax.
pub fn translate(pattern: &str, dot_all: bool) -> Result<String, String> {
	let chars: Vec<char> = pattern.chars().collect();
	let mut out = String::with_capacity(pattern.len() + 8);
	let mut i = 0;
	let mut in_class = false;
	while i < chars.len() {
		let c = chars[i];
		match c {
			'\\' => {
				let Some(&next) = chars.get(i + 1) else {
					return Err("\\ at end of pattern".into());
				};
				i += 2;
				match (next, in_class) {
					('d', false) => out.push_str("[0-9]"),
					('d', true) => out.push_str("0-9"),
					('D', false) => out.push_str("[^0-9]"),
					('w', false) => out.push_str("[0-9A-Za-z_]"),
					('w', true) => out.push_str("0-9A-Za-z_"),
					('W', false) => out.push_str("[^0-9A-Za-z_]"),
					('s', false) => out.push_str(&format!("[{JS_WHITESPACE}]")),
					('s', true) => out.push_str(JS_WHITESPACE),
					('S', false) => out.push_str(&format!("[^{JS_WHITESPACE}]")),
					('u', _) if chars.get(i) == Some(&'{') => {
						let close = chars[i..].iter().position(|&c| c == '}').ok_or("Invalid Unicode escape")?;
						let hex: String = chars[i + 1..i + close].iter().collect();
						out.push_str(&format!("\\x{{{hex}}}"));
						i += close + 1;
					}
					('u', _) if i + 4 <= chars.len() && chars[i..i + 4].iter().all(|c| c.is_ascii_hexdigit()) => {
						let hex: String = chars[i..i + 4].iter().collect();
						out.push_str(&format!("\\x{{{hex}}}"));
						i += 4;
					}
					('x', _) if i + 2 <= chars.len() && chars[i..i + 2].iter().all(|c| c.is_ascii_hexdigit()) => {
						let hex: String = chars[i..i + 2].iter().collect();
						out.push_str(&format!("\\x{hex}"));
						i += 2;
					}
					('/', _) => out.push('/'),
					('-', _) => out.push_str("\\-"),
					(c, _) if c.is_ascii_alphanumeric() => {
						out.push('\\');
						out.push(c);
					}
					(c, _) => {
						if c.is_ascii_punctuation() {
							out.push('\\');
						}
						out.push(c);
					}
				}
				continue;
			}
			'[' if !in_class => {
				if chars.get(i + 1) == Some(&']') {
					out.push_str(r"[^\s\S]");
					i += 2;
					continue;
				}
				if chars.get(i + 1) == Some(&'^') && chars.get(i + 2) == Some(&']') {
					out.push_str(r"[\s\S]");
					i += 3;
					continue;
				}
				in_class = true;
				out.push('[');
				if chars.get(i + 1) == Some(&'^') {
					out.push('^');
					i += 1;
				}
			}
			'[' if in_class => out.push_str("\\["),
			']' if in_class => {
				in_class = false;
				out.push(']');
			}
			'.' if !in_class && !dot_all => out.push_str(&format!("[^{LINE_TERMINATORS}]")),
			'&' | '~' if in_class => {
				out.push('\\');
				out.push(c);
			}
			_ => out.push(c),
		}
		i += 1;
	}
	if in_class {
		return Err("Unterminated character class".into());
	}
	Ok(out)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn js_classes_are_ascii() {
		let re = JsRegExp::new(r"^\d+$", "").unwrap();
		assert!(re.is_match("123"));
		assert!(!re.is_match("١٢٣"));
		let dot = JsRegExp::new("^a.b$", "").unwrap();
		assert!(!dot.is_match("a\rb"));
		assert!(JsRegExp::new("^a.b$", "s").unwrap().is_match("a\rb"));
		assert!(JsRegExp::new("^Y$", "i").unwrap().is_match("y"));
		assert!(JsRegExp::new(r"[xy\-]", "").unwrap().is_match("-"));
		assert!(JsRegExp::new(r"a\/b", "").unwrap().is_match("a/b"));
		assert!(JsRegExp::new("(", "").is_err());
		assert!(JsRegExp::new("a", "gg").is_err());
	}

	#[test]
	fn match_and_exec() {
		let re = JsRegExp::new("(a)(x)?", "").unwrap();
		match re.exec("ba") {
			JsVal::Arr(items) => {
				assert_eq!(items.len(), 3);
				assert!(matches!(items[2], JsVal::Undefined));
			}
			_ => panic!(),
		}
		let global = JsRegExp::new("a", "g").unwrap();
		match global.match_str("aba") {
			JsVal::Arr(items) => assert_eq!(items.len(), 2),
			_ => panic!(),
		}
		assert!(matches!(global.match_str("b"), JsVal::Null));
	}
}
