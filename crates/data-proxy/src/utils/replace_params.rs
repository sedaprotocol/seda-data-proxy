use std::sync::LazyLock;

use regex::Regex;

use super::match_route_path::Params;

/// `envVarRegex` from config-parser: `{$NAME}`.
pub static ENV_VAR_REGEX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{(\$[^}]+)\}").unwrap());
/// `varRegex` from config-parser: `{:name}`.
pub static VAR_REGEX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{(:[^}]+)\}").unwrap());
/// `pathVarRegex` from config-parser: `:name` up to the next `/`.
pub static PATH_VAR_REGEX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(:[^/]+)").unwrap());

/// Reads a variable from the process environment.
pub fn process_env(key: &str) -> Option<String> {
	std::env::var(key).ok()
}

/// Replaces `{:param}` (and `{*}`) placeholders with route params and
/// `{$ENV}` placeholders with environment variables (`""` when unset).
pub fn replace_params(input: &str, params: Option<&Params>) -> String {
	replace_params_with_env(input, params, &process_env)
}

pub fn replace_params_with_env(input: &str, params: Option<&Params>, env: &dyn Fn(&str) -> Option<String>) -> String {
	let mut result = input.to_string();
	if let Some(params) = params {
		for (key, value) in params {
			if key == "*" {
				result = js_replace_all(&result, &format!("{{{key}}}"), value);
			}
			result = js_replace_all(&result, &format!("{{:{key}}}"), value);
		}
	}
	let matches: Vec<(String, String)> = ENV_VAR_REGEX
		.captures_iter(&result)
		.map(|caps| (caps[0].to_string(), caps[1].to_string()))
		.collect();
	for (placeholder, name) in matches {
		let env_key = name.replacen('$', "", 1);
		let env_var = env(&env_key).unwrap_or_default();
		result = js_replace_all(&result, &placeholder, &env_var);
	}
	result
}

/// `String.prototype.replaceAll(search, replacement)` with a string search,
/// including the `$$`, `$&`, `` $` `` and `$'` replacement patterns.
pub fn js_replace_all(haystack: &str, search: &str, replacement: &str) -> String {
	let positions: Vec<usize> = if search.is_empty() {
		haystack.char_indices().map(|(i, _)| i).chain(std::iter::once(haystack.len())).collect()
	} else {
		haystack.match_indices(search).map(|(i, _)| i).collect()
	};
	if positions.is_empty() {
		return haystack.to_string();
	}
	let mut out = String::with_capacity(haystack.len());
	let mut last = 0;
	for position in positions {
		out.push_str(&haystack[last..position]);
		substitute(&mut out, haystack, position, search, replacement);
		last = position + search.len();
	}
	out.push_str(&haystack[last..]);
	out
}

/// `GetSubstitution` for a match without capture groups.
fn substitute(out: &mut String, haystack: &str, position: usize, matched: &str, replacement: &str) {
	let mut chars = replacement.chars().peekable();
	while let Some(c) = chars.next() {
		if c != '$' {
			out.push(c);
			continue;
		}
		match chars.peek() {
			Some('$') => {
				chars.next();
				out.push('$');
			}
			Some('&') => {
				chars.next();
				out.push_str(matched);
			}
			Some('`') => {
				chars.next();
				out.push_str(&haystack[..position]);
			}
			Some('\'') => {
				chars.next();
				out.push_str(&haystack[(position + matched.len()).min(haystack.len())..]);
			}
			_ => out.push('$'),
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn params(entries: &[(&str, &str)]) -> Params {
		entries.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
	}

	#[test]
	fn should_set_the_parameters_for_a_url() {
		let result = replace_params("price/{:coinA}/{:coinB}", Some(&params(&[("coinA", "eth"), ("coinB", "usd")])));
		assert_eq!(result, "price/eth/usd");
	}

	#[test]
	fn should_set_the_parameter_for_a_url_multiple_times() {
		let result =
			replace_params("price/{:coinA}/{:coinB}/{:coinA}", Some(&params(&[("coinA", "eth"), ("coinB", "usd")])));
		assert_eq!(result, "price/eth/usd/eth");
	}

	#[test]
	fn should_set_the_parameter_for_a_url_when_using_query_params() {
		let result = replace_params(
			"price/{:coinA}/{:coinB}?myparam={:coinA}",
			Some(&params(&[("coinA", "eth"), ("coinB", "usd")])),
		);
		assert_eq!(result, "price/eth/usd?myparam=eth");
	}

	#[test]
	fn should_set_env_variables() {
		let env = |key: &str| (key == "MY_ENV_VARIABLE").then(|| "test".to_string());
		let result = replace_params_with_env(
			"price/{:coinA}/{:coinB}?myparam={$MY_ENV_VARIABLE}",
			Some(&params(&[("coinA", "eth"), ("coinB", "usd")])),
			&env,
		);
		assert_eq!(result, "price/eth/usd?myparam=test");
	}

	#[test]
	fn missing_env_and_wildcard() {
		let env = |_: &str| None;
		let result = replace_params_with_env("{*}/{:*}?k={$NOPE}", Some(&params(&[("*", "a/b")])), &env);
		assert_eq!(result, "a/b/a/b?k=");
	}

	#[test]
	fn replacement_patterns_like_js() {
		assert_eq!(js_replace_all("x{:a}y", "{:a}", "$$-$&-$`-$'-$1"), "x$-{:a}-x-y-$1y");
		assert_eq!(js_replace_all("ab", "", "-"), "-a-b-");
	}
}
