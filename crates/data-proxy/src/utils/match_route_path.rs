use indexmap::IndexMap;

/// Route params captured from a request path (`:param` values and `*`).
pub type Params = IndexMap<String, String>;

/// Matches a request path against a configured route path pattern and
/// captures `:param` and trailing `*` values. `None` when it does not match.
pub fn match_route_path(pattern: &str, path: &str) -> Option<Params> {
	let pattern_parts = split_path(pattern);
	let path_parts = split_path(path);

	if pattern_parts.last().map(String::as_str) == Some("*") {
		let prefix_parts = &pattern_parts[..pattern_parts.len() - 1];
		if path_parts.len() < prefix_parts.len() {
			return None;
		}
		let mut params = match_segments(prefix_parts, &path_parts)?;
		// The remainder stays URI-encoded so it can be forwarded upstream as-is.
		params.insert("*".into(), path_parts[prefix_parts.len()..].join("/"));
		return Some(params);
	}

	if pattern_parts.len() != path_parts.len() {
		return None;
	}
	match_segments(&pattern_parts, &path_parts)
}

fn match_segments(pattern_parts: &[String], path_parts: &[String]) -> Option<Params> {
	let mut params = Params::new();
	for (pattern_part, path_part) in pattern_parts.iter().zip(path_parts) {
		if let Some(key) = pattern_part.strip_prefix(':') {
			if key.is_empty() {
				return None;
			}
			params.insert(key.to_string(), decode_uri_component(path_part)?);
			continue;
		}
		if pattern_part != path_part {
			return None;
		}
	}
	Some(params)
}

/// `decodeURIComponent`; `None` where it throws a `URIError`.
pub fn decode_uri_component(input: &str) -> Option<String> {
	let bytes = input.as_bytes();
	let mut out = Vec::with_capacity(bytes.len());
	let mut i = 0;
	while i < bytes.len() {
		if bytes[i] == b'%' {
			let hex = bytes.get(i + 1..i + 3)?;
			let hex = std::str::from_utf8(hex).ok()?;
			out.push(u8::from_str_radix(hex, 16).ok().filter(|_| hex.bytes().all(|b| b.is_ascii_hexdigit()))?);
			i += 3;
		} else {
			out.push(bytes[i]);
			i += 1;
		}
	}
	String::from_utf8(out).ok()
}

/// Ensures a leading `/` and strips trailing `/`s (except for root `/`).
pub fn normalize_path(path: &str) -> String {
	let with_leading = if path.starts_with('/') {
		path.to_string()
	} else {
		format!("/{path}")
	};
	if with_leading.len() > 1 {
		with_leading.trim_end_matches('/').to_string()
	} else {
		with_leading
	}
}

fn split_path(path: &str) -> Vec<String> {
	normalize_path(path).split('/').map(str::to_string).collect()
}

#[cfg(test)]
mod tests {
	use super::*;

	fn params(entries: &[(&str, &str)]) -> Option<Params> {
		Some(entries.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect())
	}

	mod normalize_path_tests {
		use super::*;

		#[test]
		fn adds_a_leading_slash_and_strips_trailing_slashes() {
			assert_eq!(normalize_path("multi"), "/multi");
			assert_eq!(normalize_path("/multi/"), "/multi");
			assert_eq!(normalize_path("/multi///"), "/multi");
		}

		#[test]
		fn keeps_the_root_path_as_a_single_slash() {
			assert_eq!(normalize_path("/"), "/");
			assert_eq!(normalize_path(""), "/");
		}
	}

	#[test]
	fn matches_a_static_path() {
		assert_eq!(match_route_path("/health", "/health"), params(&[]));
	}

	#[test]
	fn does_not_match_a_static_path() {
		assert_eq!(match_route_path("/health", "/healths"), None);
	}

	#[test]
	fn captures_path_params() {
		assert_eq!(match_route_path("/binance/:symbols", "/binance/BTC,ETH"), params(&[("symbols", "BTC,ETH")]));
	}

	#[test]
	fn does_not_match_a_path_involving_a_param() {
		assert_eq!(match_route_path("/binance/:symbols", "/binances/BTC,ETH"), None);
	}

	#[test]
	fn matches_when_the_pattern_has_no_leading_slash() {
		assert_eq!(match_route_path("quote/:symbols", "/quote/AAPL"), params(&[("symbols", "AAPL")]));
	}

	#[test]
	fn matches_when_the_request_path_has_no_leading_slash() {
		assert_eq!(match_route_path("/quote/:symbols", "quote/AAPL"), params(&[("symbols", "AAPL")]));
	}

	#[test]
	fn returns_null_when_segment_counts_differ() {
		assert_eq!(match_route_path("/a/:b", "/a/b/c"), None);
	}

	#[test]
	fn returns_null_when_a_static_segment_differs() {
		assert_eq!(match_route_path("/binance/:symbols", "/lighter/1"), None);
	}

	#[test]
	fn decodes_uri_encoded_param_values() {
		assert_eq!(match_route_path("/x/:v", "/x/a%2Cb"), params(&[("v", "a,b")]));
	}

	#[test]
	fn returns_null_when_a_param_has_malformed_percent_encoding() {
		assert_eq!(match_route_path("/x/:v", "/x/%ZZ"), None);
		assert_eq!(match_route_path("/x/:v", "/x/%"), None);
	}

	#[test]
	fn treats_trailing_slashes_as_equivalent() {
		assert_eq!(match_route_path("/binance/:symbols/", "/binance/BTC"), params(&[("symbols", "BTC")]));
	}

	#[test]
	fn captures_a_trailing_wildcard_remainder() {
		assert_eq!(match_route_path("/*", "/people/1"), params(&[("*", "people/1")]));
		assert_eq!(match_route_path("/upstream/*", "/upstream/coffee/hot"), params(&[("*", "coffee/hot")]));
	}

	#[test]
	fn captures_an_empty_wildcard_when_only_the_prefix_matches() {
		assert_eq!(match_route_path("/*", "/"), params(&[("*", "")]));
		assert_eq!(match_route_path("/upstream/*", "/upstream"), params(&[("*", "")]));
	}

	#[test]
	fn captures_params_before_a_trailing_wildcard() {
		assert_eq!(
			match_route_path("/:coinA/*", "/btc/orderbook/depth"),
			params(&[("coinA", "btc"), ("*", "orderbook/depth")])
		);
	}

	#[test]
	fn does_not_match_when_a_wildcard_prefix_differs() {
		assert_eq!(match_route_path("/upstream/*", "/other/x"), None);
	}

	#[test]
	fn does_not_treat_a_non_trailing_star_as_a_wildcard() {
		assert_eq!(match_route_path("/a/*/b", "/a/x/b"), None);
		assert_eq!(match_route_path("/a/*/b", "/a/*/b"), params(&[]));
	}

	#[test]
	fn decode_uri_component_rejects_invalid_utf8() {
		assert_eq!(decode_uri_component("%E2%82%AC"), Some("€".into()));
		assert_eq!(decode_uri_component("%FF"), None);
		assert_eq!(decode_uri_component("%ED%A0%80"), None);
		assert_eq!(decode_uri_component("%2"), None);
	}
}
