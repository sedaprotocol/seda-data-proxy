use url::Url;

const ACCESS_TOKEN_QUERY_PARAM_KEY: &str = "ACCESS_TOKEN";

/// `new URL(input)`; `Err` is the thrown error as `${error}`.
pub fn parse_url(input: &str) -> Result<Url, String> {
	Url::parse(input).map_err(|_| "TypeError: Invalid URL".to_string())
}

/// `url.searchParams.set(name, value)`: replaces the first `name` pair (dropping
/// the others) or appends one, then re-serialises the query form-encoded.
pub fn search_params_set(url: &mut Url, name: &str, value: &str) {
	let mut pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
	let mut replaced = false;
	pairs.retain_mut(|(key, existing)| {
		if key != name {
			return true;
		}
		if replaced {
			return false;
		}
		replaced = true;
		*existing = value.to_string();
		true
	});
	if !replaced {
		pairs.push((name.to_string(), value.to_string()));
	}
	let query = form_urlencoded::Serializer::new(String::new()).extend_pairs(&pairs).finish();
	url.set_query(Some(&query));
}

/// `addAuthTokenToWebSocketUrl(baseUrl, token)`: the token as `?ACCESS_TOKEN=`.
/// An empty URL or token returns the URL unchanged.
pub fn add_auth_token_to_web_socket_url(base_url: &str, auth_token: &str) -> Result<String, String> {
	if base_url.is_empty() || auth_token.is_empty() {
		return Ok(base_url.to_string());
	}
	let mut parsed = parse_url(base_url)?;
	search_params_set(&mut parsed, ACCESS_TOKEN_QUERY_PARAM_KEY, auth_token);
	Ok(parsed.to_string())
}
