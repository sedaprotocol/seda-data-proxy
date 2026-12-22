//! `lib/helpers/errors.js` (the subset reachable from `config()`).

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DotenvxError {
	pub code: &'static str,
	pub message: String,
	/// `undefined` for plain filesystem errors, which print as `undefined`.
	pub message_with_help: Option<String>,
}

impl fmt::Display for DotenvxError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.message_with_help.as_deref().unwrap_or("undefined"))
	}
}

fn issue_url(code: &str) -> &'static str {
	match code {
		"DECRYPTION_FAILED" => "https://github.com/dotenvx/dotenvx/issues/757",
		"INVALID_PRIVATE_KEY" => "https://github.com/dotenvx/dotenvx/issues/465",
		"MALFORMED_ENCRYPTED_DATA" => "https://github.com/dotenvx/dotenvx/issues/467",
		"MISSING_ENV_FILE" => "https://github.com/dotenvx/dotenvx/issues/484",
		"MISSING_PRIVATE_KEY" => "https://github.com/dotenvx/dotenvx/issues/464",
		"WRONG_PRIVATE_KEY" => "https://github.com/dotenvx/dotenvx/issues/466",
		_ => "https://github.com/dotenvx/dotenvx/issues/new",
	}
}

fn with_help(code: &'static str, message: String) -> DotenvxError {
	let message = format!("[{code}] {message}");
	let message_with_help = format!("{message}. fix: [{}]", issue_url(code));
	DotenvxError { code, message, message_with_help: Some(message_with_help) }
}

/// `truncate(str, 7)`
pub fn truncate(value: &str) -> String {
	if value.is_empty() {
		return String::new();
	}
	let units: Vec<u16> = value.encode_utf16().take(7).collect();
	format!("{}…", String::from_utf16_lossy(&units))
}

fn key_message(key: &str, private_key_name: Option<&str>, private_key: &str) -> String {
	format!(
		"could not decrypt {key} using private key '{}={}'",
		private_key_name.unwrap_or("undefined"),
		truncate(private_key)
	)
}

pub fn missing_env_file(env_filepath: &str) -> DotenvxError {
	let env_filepath = if env_filepath.is_empty() { ".env" } else { env_filepath };
	with_help("MISSING_ENV_FILE", format!("missing file ({env_filepath})"))
}

pub fn missing_private_key(key: &str, private_key_name: Option<&str>, private_key: &str) -> DotenvxError {
	with_help("MISSING_PRIVATE_KEY", key_message(key, private_key_name, private_key))
}

pub fn invalid_private_key(key: &str, private_key_name: Option<&str>, private_key: &str) -> DotenvxError {
	with_help("INVALID_PRIVATE_KEY", key_message(key, private_key_name, private_key))
}

pub fn wrong_private_key(key: &str, private_key_name: Option<&str>, private_key: &str) -> DotenvxError {
	with_help("WRONG_PRIVATE_KEY", key_message(key, private_key_name, private_key))
}

pub fn malformed_encrypted_data(key: &str) -> DotenvxError {
	with_help("MALFORMED_ENCRYPTED_DATA", format!("could not decrypt {key} because encrypted data appears malformed"))
}

pub fn decryption_failed(message: &str) -> DotenvxError {
	with_help("DECRYPTION_FAILED", message.to_string())
}

/// A filesystem error other than ENOENT/EISDIR; dotenvx logs its (missing)
/// `messageWithHelp`.
pub fn plain(message: String) -> DotenvxError {
	DotenvxError { code: "", message, message_with_help: None }
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn truncates_to_seven_characters() {
		assert_eq!(truncate(""), "");
		assert_eq!(truncate("zz"), "zz…");
		assert_eq!(truncate("74e2fdee6560cce4"), "74e2fde…");
	}

	#[test]
	fn messages() {
		assert_eq!(
			missing_env_file(".env").to_string(),
			"[MISSING_ENV_FILE] missing file (.env). fix: [https://github.com/dotenvx/dotenvx/issues/484]"
		);
		assert_eq!(
			missing_private_key("HELLO", Some("DOTENV_PRIVATE_KEY"), "").to_string(),
			"[MISSING_PRIVATE_KEY] could not decrypt HELLO using private key 'DOTENV_PRIVATE_KEY='. fix: [https://github.com/dotenvx/dotenvx/issues/464]"
		);
		assert_eq!(plain("EACCES".into()).to_string(), "undefined");
	}
}
