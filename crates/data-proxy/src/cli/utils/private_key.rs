use crate::cli::node::{self, FsError};
use crate::constants::{get_private_key, DEFAULT_PRIVATE_KEY_JSON_FILE_NAME};
use crate::dotenvx::decrypt::node_hex_decode;
use crate::js::json::{self, Value};

use super::key_pair::{format_issues, parse_file_key_pair, FileKeyPair};

/// `FailedToReadPrivateKeyFileError` / `FailedToParsePrivateKeyFileError`.
#[derive(Debug, Clone)]
pub enum PrivateKeyError {
	Read(FsError),
	Parse(String),
}

impl PrivateKeyError {
	pub fn tag(&self) -> &'static str {
		match self {
			PrivateKeyError::Read(_) => "FailedToReadPrivateKeyFileError",
			PrivateKeyError::Parse(_) => "FailedToParsePrivateKeyFileError",
		}
	}

	pub fn message(&self) -> String {
		match self {
			PrivateKeyError::Read(error) => format!("Failed to read private key file: {error}"),
			PrivateKeyError::Parse(error) => format!("Failed to parse private key file: {error}"),
		}
	}

	/// The error as a JSON value (`{ error, _tag, message }`), which is how the
	/// rotating file logger prints a logged error object.
	pub fn to_json(&self) -> Value {
		let error = match self {
			PrivateKeyError::Read(error) => error.to_json(),
			PrivateKeyError::Parse(error) => error.as_str().into(),
		};
		crate::js_object! {
			"error" => error,
			"_tag" => self.tag(),
			"message" => self.message(),
		}
		.into()
	}
}

impl std::fmt::Display for PrivateKeyError {
	/// `${error}`
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "{}: {}", self.tag(), self.message())
	}
}

fn env_private_key() -> Option<String> {
	get_private_key().filter(|key| !key.is_empty())
}

fn read_key_file(path: Option<&str>, caller: &str) -> Result<FileKeyPair, PrivateKeyError> {
	let file_path = path.unwrap_or(DEFAULT_PRIVATE_KEY_JSON_FILE_NAME);
	let content = node::read_file(file_path).map_err(PrivateKeyError::Read)?;
	let object = json::parse(&String::from_utf8_lossy(&content))
		.map_err(|error| PrivateKeyError::Parse(format!("[{caller}] JSON.parse failed: {error}")))?;
	parse_file_key_pair(&object).map_err(|issues| PrivateKeyError::Parse(format!("[{caller}] {}", format_issues(&issues))))
}

/// `loadNetworkFromKeyFile`: `None` when the key comes from the environment
/// or the file has no network.
pub fn load_network_from_key_file(private_key_file_path: Option<&str>) -> Result<Option<String>, PrivateKeyError> {
	let from_cli = private_key_file_path.is_some_and(|p| !p.is_empty());
	if !from_cli && env_private_key().is_some() {
		return Ok(None);
	}
	Ok(read_key_file(private_key_file_path, "loadNetworkFromKeyFile")?.network)
}

/// `loadPrivateKey`: the (leniently) hex decoded private key.
pub fn load_private_key(private_key_file_path: Option<&str>) -> Result<Vec<u8>, PrivateKeyError> {
	let from_cli = private_key_file_path.is_some_and(|p| !p.is_empty());
	if !from_cli {
		if let Some(key) = env_private_key() {
			return Ok(node_hex_decode(crate::dotenvx::parse::js_trim(&key)));
		}
	}
	let key_pair = read_key_file(private_key_file_path, "loadPrivateKey")?;
	Ok(node_hex_decode(crate::dotenvx::parse::js_trim(&key_pair.privkey)))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn errors_match_ts() {
		let dir = std::env::temp_dir().join(format!("dp-pk-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let bad = dir.join("bad.json");
		std::fs::write(&bad, "nope").unwrap();
		let error = read_key_file(bad.to_str(), "loadNetworkFromKeyFile").unwrap_err();
		assert_eq!(
			json::stringify(&error.to_json()),
			r#"{"error":"[loadNetworkFromKeyFile] JSON.parse failed: SyntaxError: Unexpected token 'o', \"nope\" is not valid JSON","_tag":"FailedToParsePrivateKeyFileError","message":"Failed to parse private key file: [loadNetworkFromKeyFile] JSON.parse failed: SyntaxError: Unexpected token 'o', \"nope\" is not valid JSON"}"#
		);

		let error = read_key_file(Some("./missing-key.json"), "loadPrivateKey").unwrap_err();
		assert_eq!(
			json::stringify(&error.to_json()),
			r#"{"error":{"errno":-2,"code":"ENOENT","syscall":"open","path":"./missing-key.json"},"_tag":"FailedToReadPrivateKeyFileError","message":"Failed to read private key file: Error: ENOENT: no such file or directory, open './missing-key.json'"}"#
		);
		assert_eq!(
			error.to_string(),
			"FailedToReadPrivateKeyFileError: Failed to read private key file: Error: ENOENT: no such file or directory, open './missing-key.json'"
		);

		let good = dir.join("good.json");
		std::fs::write(&good, r#"{"network":"testnet","privkey":" 0102zz "}"#).unwrap();
		assert_eq!(load_network_from_key_file(good.to_str()).unwrap().as_deref(), Some("testnet"));
		assert_eq!(load_private_key(good.to_str()).unwrap(), vec![1, 2]);
		std::fs::remove_dir_all(&dir).unwrap();
	}
}
