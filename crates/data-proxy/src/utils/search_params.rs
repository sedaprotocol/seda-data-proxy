/// A minimal `URLSearchParams`: ordered, repeatable `name=value` pairs
/// serialised as `application/x-www-form-urlencoded`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UrlSearchParams {
	pairs: Vec<(String, String)>,
}

impl UrlSearchParams {
	pub fn new() -> Self {
		Self::default()
	}

	/// `new URLSearchParams(init)` from a query string (a leading `?` is ignored).
	pub fn parse(init: &str) -> Self {
		let init = init.strip_prefix('?').unwrap_or(init);
		UrlSearchParams {
			pairs: form_urlencoded::parse(init.as_bytes()).into_owned().collect(),
		}
	}

	pub fn from_pairs<K: Into<String>, V: Into<String>>(pairs: impl IntoIterator<Item = (K, V)>) -> Self {
		UrlSearchParams {
			pairs: pairs.into_iter().map(|(k, v)| (k.into(), v.into())).collect(),
		}
	}

	pub fn append(&mut self, name: impl Into<String>, value: impl Into<String>) {
		self.pairs.push((name.into(), value.into()));
	}

	pub fn get(&self, name: &str) -> Option<&str> {
		self.pairs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
	}

	pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
		self.pairs.iter().map(|(k, v)| (k.as_str(), v.as_str()))
	}

	pub fn is_empty(&self) -> bool {
		self.pairs.is_empty()
	}
}

impl std::fmt::Display for UrlSearchParams {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		let mut serializer = form_urlencoded::Serializer::new(String::new());
		for (k, v) in &self.pairs {
			serializer.append_pair(k, v);
		}
		f.write_str(&serializer.finish())
	}
}

/// Copies `query_params`, keeping only `allowed_query_params` when given.
pub fn create_url_search_params(
	query_params: &UrlSearchParams,
	allowed_query_params: Option<&[String]>,
) -> UrlSearchParams {
	let mut result = UrlSearchParams::new();
	for (key, value) in query_params.iter() {
		if allowed_query_params.is_some_and(|allowed| !allowed.iter().any(|a| a == key)) {
			continue;
		}
		result.append(key, value);
	}
	result
}

/// All of `a` followed by all of `b`.
pub fn merge_url_search_params(a: &UrlSearchParams, b: &UrlSearchParams) -> UrlSearchParams {
	let mut result = a.clone();
	for (key, value) in b.iter() {
		result.append(key, value);
	}
	result
}

#[cfg(test)]
mod tests {
	use super::*;

	fn sp(pairs: &[(&str, &str)]) -> UrlSearchParams {
		UrlSearchParams::from_pairs(pairs.iter().copied())
	}

	#[test]
	fn should_be_able_to_merge_two_url_search_params_together() {
		let result = merge_url_search_params(&sp(&[("1", "one"), ("2", "two")]), &sp(&[("3", "three")]));
		assert_eq!(result.to_string(), sp(&[("1", "one"), ("2", "two"), ("3", "three")]).to_string());
	}

	#[test]
	fn should_keep_both_a_params_and_b_params() {
		let result = merge_url_search_params(&sp(&[("1", "one"), ("2", "two")]), &sp(&[("2", "test")]));
		let mut expected = sp(&[("1", "one"), ("2", "two")]);
		expected.append("2", "test");
		assert_eq!(result.to_string(), expected.to_string());
	}

	#[test]
	fn should_keep_only_the_allowed_query_params() {
		let result = create_url_search_params(&sp(&[("1", "one"), ("2", "two")]), Some(&["1".to_string()]));
		assert_eq!(result.to_string(), sp(&[("1", "one")]).to_string());
	}

	#[test]
	fn should_allow_all_query_params_if_no_allowed_query_params_are_provided() {
		let result = create_url_search_params(&sp(&[("1", "one"), ("2", "two")]), None);
		assert_eq!(result.to_string(), sp(&[("1", "one"), ("2", "two")]).to_string());
	}

	#[test]
	fn should_support_query_params_that_can_be_repeated() {
		let mut query_params = sp(&[("1", "one"), ("2", "two")]);
		query_params.append("1", "anotherone");
		assert_eq!(create_url_search_params(&query_params, None).to_string(), "1=one&2=two&1=anotherone");
	}

	#[test]
	fn should_support_query_params_that_can_be_repeated_and_allowed_query_params_are_provided() {
		let mut query_params = sp(&[("1", "one"), ("2", "two")]);
		query_params.append("1", "anotherone");
		let result = create_url_search_params(&query_params, Some(&["1".to_string()]));
		assert_eq!(result.to_string(), "1=one&1=anotherone");
	}

	#[test]
	fn should_remove_query_params_that_are_not_allowed_with_multiple_values() {
		let mut query_params = sp(&[("1", "one"), ("2", "two")]);
		query_params.append("1", "anotherone");
		let result = create_url_search_params(&query_params, Some(&["2".to_string()]));
		assert_eq!(result.to_string(), "2=two");
	}

	#[test]
	fn parses_and_serialises_like_url_search_params() {
		let params = UrlSearchParams::parse("?a=1+2&b=%E2%82%AC&c&=x&a=*-._~");
		assert_eq!(params.get("a"), Some("1 2"));
		assert_eq!(params.to_string(), "a=1+2&b=%E2%82%AC&c=&=x&a=*-._%7E");
	}
}
