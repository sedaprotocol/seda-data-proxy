use super::search_params::{merge_url_search_params, UrlSearchParams};
use crate::errors::TaggedError;

/// `FailedToParseTargetUrlError` (`error` is the stringified `new URL` error).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailedToParseTargetUrlError {
	pub error: String,
}

impl std::fmt::Display for FailedToParseTargetUrlError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "Failed to parse target URL: {}", self.error)
	}
}

impl std::error::Error for FailedToParseTargetUrlError {}

impl TaggedError for FailedToParseTargetUrlError {
	fn tag(&self) -> &'static str {
		"FailedToParseTargetUrlError"
	}
}

/// `new URL(input)`, failing like Node with `TypeError: Invalid URL`.
pub fn parse_url(input: &str) -> Result<url::Url, String> {
	url::Url::parse(input).map_err(|_| "TypeError: Invalid URL".to_string())
}

/// Parses `target_url` and sets its query to `search_params` followed by the
/// target's own query params.
pub fn inject_search_params_in_url(
	target_url: &str,
	search_params: &UrlSearchParams,
) -> Result<url::Url, FailedToParseTargetUrlError> {
	let mut target = parse_url(target_url).map_err(|error| FailedToParseTargetUrlError { error })?;
	let target_params = UrlSearchParams::parse(target.query().unwrap_or(""));
	let search = merge_url_search_params(search_params, &target_params).to_string();
	target.set_query(if search.is_empty() { None } else { Some(&search) });
	Ok(target)
}

#[cfg(test)]
mod tests {
	use super::super::search_params::create_url_search_params;
	use super::*;

	#[test]
	fn should_fill_in_query_params_on_a_target_url() {
		let target_search_params = UrlSearchParams::from_pairs([("two", "2")]);
		let injection = create_url_search_params(&target_search_params, None);
		let result = inject_search_params_in_url("http://example.com?one=1", &injection).unwrap();
		assert_eq!(result.to_string(), "http://example.com/?two=2&one=1");
	}

	#[test]
	fn drops_the_question_mark_when_no_params_remain() {
		let result = inject_search_params_in_url("http://example.com/a?", &UrlSearchParams::new()).unwrap();
		assert_eq!(result.to_string(), "http://example.com/a");
	}

	#[test]
	fn reports_invalid_urls_like_node() {
		let error = inject_search_params_in_url("not a url", &UrlSearchParams::new()).unwrap_err();
		assert_eq!(error.to_string(), "Failed to parse target URL: TypeError: Invalid URL");
		assert_eq!(
			crate::js::json::stringify(&error.error_response_body()),
			r#"{"data_proxy_error":"Failed to parse target URL: TypeError: Invalid URL","_tag":"FailedToParseTargetUrlError"}"#
		);
	}
}
