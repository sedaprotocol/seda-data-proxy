use crate::js::json::Value;
use crate::js::schema::{self, Issue, Schema};

/// `FileKeyPairSchema`
pub fn file_key_pair_schema() -> Schema {
	schema::object(vec![
		("network", schema::optional(schema::picklist(&["mainnet", "testnet", "devnet"]))),
		("pubkey", schema::optional(schema::string())),
		("privkey", schema::string()),
	])
}

/// A validated key pair file.
#[derive(Debug, Clone, PartialEq)]
pub struct FileKeyPair {
	pub network: Option<String>,
	pub pubkey: Option<String>,
	pub privkey: String,
}

/// `tryParseSync(FileKeyPairSchema, input)`
pub fn parse_file_key_pair(input: &Value) -> Result<FileKeyPair, Vec<Issue>> {
	let result = schema::safe_parse(&file_key_pair_schema(), Some(input)).expect("FileKeyPairSchema has no transforms");
	if !result.success() {
		return Err(result.issues);
	}
	let get = |key: &str| input.get(key).and_then(Value::as_str).map(str::to_string);
	Ok(FileKeyPair {
		network: get("network"),
		pubkey: get("pubkey"),
		privkey: get("privkey").unwrap_or_default(),
	})
}

/// `${error.message} on config property "${error.path?.[0].key}" \n` per issue.
pub fn format_issues(issues: &[Issue]) -> String {
	let mut out = String::new();
	for issue in issues {
		let key = issue.path.first().map(|key| key.to_string()).unwrap_or_else(|| "undefined".to_string());
		out.push_str(&format!("{} on config property \"{key}\" \n", issue.message));
	}
	out
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::js::json::parse;

	fn errors(json: &str) -> String {
		format_issues(&parse_file_key_pair(&parse(json).unwrap()).unwrap_err())
	}

	#[test]
	fn issues_match_valibot() {
		assert_eq!(
			errors(r#"{"network":"foo"}"#),
			"Invalid type: Expected (\"mainnet\" | \"testnet\" | \"devnet\") but received \"foo\" on config property \"network\" \nInvalid key: Expected \"privkey\" but received undefined on config property \"privkey\" \n"
		);
		assert_eq!(errors("null"), "Invalid type: Expected Object but received null on config property \"undefined\" \n");
		let ok = parse_file_key_pair(&parse(r#"{"network":"devnet","privkey":"ab"}"#).unwrap()).unwrap();
		assert_eq!(ok.network.as_deref(), Some("devnet"));
		assert_eq!(ok.privkey, "ab");
	}
}
