//! `@dotenvx/dotenvx` `lib/helpers/parse.js` (without `$(...)` command
//! substitution) and the `scan` primitive used to read key files.

use std::sync::LazyLock;

use indexmap::IndexMap;

use super::decrypt::decrypt_key_value;
use super::errors::DotenvxError;

/// `Parse.LINE`. JS `\w` is ASCII-only and JS `\s` also matches U+FEFF.
static LINE: LazyLock<regex::Regex> = LazyLock::new(|| {
	regex::Regex::new(
		r#"(?m)(?:^|^)[\s\x{FEFF}]*(?:export[\s\x{FEFF}]+)?([A-Za-z0-9_.-]+)(?:[\s\x{FEFF}]*=[\s\x{FEFF}]*?|:[\s\x{FEFF}]+?)([\s\x{FEFF}]*'(?:\\'|[^'])*'|[\s\x{FEFF}]*"(?:\\"|[^"])*"|[\s\x{FEFF}]*`(?:\\`|[^`])*`|[^#\r\n]+)?[\s\x{FEFF}]*(?:#[^\n\r\x{2028}\x{2029}]*)?(?:$|$)"#,
	)
	.expect("valid LINE regex")
});

/// `/^(['"`])([\s\S]*)\1$/mg`
static SURROUNDING_QUOTES: LazyLock<fancy_regex::Regex> =
	LazyLock::new(|| fancy_regex::Regex::new(r#"(?m)^(['"`])([\s\S]*)\1$"#).expect("valid quote regex"));

/// `/(?<!\\)\${([^{}]+)}|(?<!\\)\$([A-Za-z_][A-Za-z0-9_]*)/g`
static EXPANSION: LazyLock<fancy_regex::Regex> = LazyLock::new(|| {
	fancy_regex::Regex::new(r"(?<!\\)\$\{([^{}]+)\}|(?<!\\)\$([A-Za-z_][A-Za-z0-9_]*)").expect("valid expansion regex")
});

/// `/\$\{[^}]+\}|\$[A-Za-z_][A-Za-z0-9_]*/`
static HAS_EXPANSION: LazyLock<regex::Regex> =
	LazyLock::new(|| regex::Regex::new(r"\$\{[^}]+\}|\$[A-Za-z_][A-Za-z0-9_]*").expect("valid regex"));

/// Upper bound on expansion rounds; JS loops forever on self-growing values.
const MAX_EXPANSIONS: usize = 10_000;

pub type Env = IndexMap<String, String>;

#[derive(Debug, Default)]
pub struct ParseResult {
	pub parsed: IndexMap<String, String>,
	pub injected: IndexMap<String, String>,
	pub pre_existed: IndexMap<String, String>,
	pub errors: Vec<DotenvxError>,
}

/// JS `String.prototype.trim` whitespace (includes line terminators and U+FEFF).
pub(crate) fn js_trim(s: &str) -> &str {
	s.trim_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}')
}

fn quote_of(raw: Option<&str>) -> &'static str {
	match js_trim(raw.unwrap_or("")).chars().next() {
		Some('\'') => "'",
		Some('"') => "\"",
		Some('`') => "`",
		_ => "",
	}
}

fn clean(raw: Option<&str>, quote: &str) -> String {
	let v = js_trim(raw.unwrap_or(""));
	let mut v = SURROUNDING_QUOTES.replace_all(v, "$2").into_owned();
	if quote == "\"" {
		v = v.replace("\\n", "\n").replace("\\r", "\r").replace("\\t", "\t");
	}
	v
}

/// Normalises line breaks like `getLines()`.
fn normalise_newlines(src: &str) -> String {
	src.replace("\r\n", "\n").replace('\r', "\n")
}

/// `scan(src).parsed`: every value of every key, in file order.
pub fn scan(src: &str) -> IndexMap<String, Vec<String>> {
	let lines = normalise_newlines(src);
	let mut parsed: IndexMap<String, Vec<String>> = IndexMap::new();
	for captures in LINE.captures_iter(&lines) {
		let name = captures[1].to_string();
		let raw = captures.get(2).map(|m| m.as_str());
		let value = clean(raw, quote_of(raw));
		parsed.entry(name).or_default().push(value);
	}
	parsed
}

/// `String.prototype.replace(string, string)`: replaces the first occurrence and
/// honours the `$$`, `$&`, `` $` `` and `$'` replacement patterns.
pub(crate) fn js_replace_first(haystack: &str, needle: &str, replacement: &str) -> String {
	let Some(index) = haystack.find(needle) else {
		return haystack.to_string();
	};
	let before = &haystack[..index];
	let after = &haystack[index + needle.len()..];
	let mut expanded = String::with_capacity(replacement.len());
	let mut chars = replacement.chars().peekable();
	while let Some(c) = chars.next() {
		if c != '$' {
			expanded.push(c);
			continue;
		}
		match chars.peek() {
			Some('$') => {
				chars.next();
				expanded.push('$');
			}
			Some('&') => {
				chars.next();
				expanded.push_str(needle);
			}
			Some('`') => {
				chars.next();
				expanded.push_str(before);
			}
			Some('\'') => {
				chars.next();
				expanded.push_str(after);
			}
			_ => expanded.push('$'),
		}
	}
	format!("{before}{expanded}{after}")
}

pub struct Parse<'a> {
	src: &'a str,
	private_key: Option<&'a str>,
	private_key_name: Option<&'a str>,
	process_env: &'a Env,
	overload: bool,
	running_parsed: Env,
	literals: Env,
}

impl<'a> Parse<'a> {
	pub fn new(
		src: &'a str,
		private_key: Option<&'a str>,
		process_env: &'a Env,
		overload: bool,
		private_key_name: Option<&'a str>,
	) -> Self {
		Parse { src, private_key, private_key_name, process_env, overload, running_parsed: Env::new(), literals: Env::new() }
	}

	fn in_process_env(&self, key: &str) -> bool {
		self.process_env.contains_key(key)
	}

	pub fn run(mut self) -> ParseResult {
		let mut result = ParseResult::default();
		let lines = normalise_newlines(self.src);

		for captures in LINE.captures_iter(&lines) {
			let key = captures[1].to_string();
			let raw = captures.get(2).map(|m| m.as_str());
			let quote = quote_of(raw);
			let mut value = clean(raw, quote);

			if !self.overload && self.in_process_env(&key) {
				value = self.process_env[&key].clone();
			}

			match decrypt_key_value(&key, &value, self.private_key_name, self.private_key) {
				Ok(decrypted) => value = decrypted,
				Err(error) => result.errors.push(error),
			}

			let encrypted_prefixed = value.starts_with("encrypted:");
			let env_value = self.process_env.get(&key).filter(|v| !v.is_empty());
			if !encrypted_prefixed && quote != "'" && (env_value.is_none() || self.overload) {
				value = self.expand(&value).replace("\\$", "$");
			}

			if quote == "'" {
				self.literals.insert(key.clone(), value.clone());
			}
			self.running_parsed.insert(key.clone(), value.clone());
			result.parsed.insert(key.clone(), value.clone());

			if self.in_process_env(&key) && !self.overload {
				let existing = self.process_env[&key].clone();
				result.pre_existed.insert(key, existing);
			} else {
				result.injected.insert(key, value);
			}
		}

		result
	}

	fn lookup(&self, key: &str) -> Option<&String> {
		let (first, second) = if self.overload {
			(&self.running_parsed, self.process_env)
		} else {
			(self.process_env, &self.running_parsed)
		};
		first.get(key).or_else(|| second.get(key))
	}

	fn expand(&self, value: &str) -> String {
		let mut result = value.to_string();

		for _ in 0..MAX_EXPANSIONS {
			let Ok(Some(captures)) = EXPANSION.captures(&result) else {
				break;
			};
			let template = captures[0].to_string();
			let expression = captures.get(1).or_else(|| captures.get(2)).map(|m| m.as_str()).unwrap_or("").to_string();

			let splitter = [":+", "+", ":-", "-"]
				.iter()
				.filter_map(|op| expression.find(op).map(|index| (index, *op)))
				.min_by_key(|(index, op)| (*index, std::cmp::Reverse(op.len())))
				.map(|(_, op)| op);
			// `split(null)` splits on the string "null".
			let separator = splitter.unwrap_or("null");
			let mut parts = expression.split(separator);
			let key = parts.next().unwrap_or("").to_string();
			let rest = parts.collect::<Vec<_>>().join(separator);

			let env_value = self.lookup(&key).filter(|v| !v.is_empty()).cloned();
			let replacement = if matches!(splitter, Some(":+") | Some("+")) {
				if env_value.is_some() {
					rest
				} else {
					String::new()
				}
			} else {
				env_value.unwrap_or(rest)
			};
			result = js_replace_first(&result, &template, &replacement);

			if self.lookup(&key).is_some_and(|v| *v == result) {
				break;
			}
			if self.literals.get(&key).is_some_and(|literal| !literal.is_empty() && HAS_EXPANSION.is_match(literal)) {
				break;
			}
		}

		result
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn parse(src: &str) -> IndexMap<String, String> {
		Parse::new(src, None, &Env::new(), true, None).run().parsed
	}

	#[test]
	fn splitter_picks_first_operator_like_js_regex() {
		// `/(:\+|\+|:-|-)/` finds the leftmost match; at the same index `:+` beats `+`.
		let p = parse("A=a\nB=${A:-x-y}\nC=${U-x:-y}\nD=${A:+p+q}\n");
		assert_eq!(p["B"], "a");
		assert_eq!(p["C"], "x:-y");
		assert_eq!(p["D"], "p+q");
	}

	#[test]
	fn replacement_patterns_follow_string_replace() {
		assert_eq!(js_replace_first("x${A}y", "${A}", "$$"), "x$y");
		assert_eq!(js_replace_first("x${A}y", "${A}", "[$&]"), "x[${A}]y");
		assert_eq!(js_replace_first("x${A}y", "${A}", "$`"), "xxy");
		assert_eq!(js_replace_first("x${A}y", "${A}", "$'"), "xyy");
		assert_eq!(js_replace_first("x${A}y", "${A}", "$1"), "x$1y");
	}

	#[test]
	fn scan_collects_all_values() {
		let parsed = scan("A=1\n# c\nA=2\nB='x'\n");
		assert_eq!(parsed["A"], vec!["1", "2"]);
		assert_eq!(parsed["B"], vec!["x"]);
	}

	#[test]
	fn split_on_null_without_operator() {
		// `"annulled".split(null)` → ["an", "ed"]
		let p = parse("an=v\nX=${annulled}\n");
		assert_eq!(p["X"], "v");
	}
}
