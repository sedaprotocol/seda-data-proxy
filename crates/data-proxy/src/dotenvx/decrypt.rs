//! `decryptKeyValue` and the `decrypt` primitive: eciesjs-compatible ECIES
//! (secp256k1, uncompressed ephemeral key, HKDF-SHA256, AES-256-GCM with a
//! 16-byte nonce).

use super::errors::{self, DotenvxError};

const PREFIX: &str = "encrypted:";
const UNCOMPRESSED_PUBLIC_KEY_SIZE: usize = 65;

/// `Buffer.from(value, "hex")`: decodes byte pairs up to the first invalid one.
pub(crate) fn node_hex_decode(value: &str) -> Vec<u8> {
	let bytes = value.as_bytes();
	let mut out = Vec::with_capacity(bytes.len() / 2);
	for pair in bytes.chunks_exact(2) {
		let (Some(high), Some(low)) = ((pair[0] as char).to_digit(16), (pair[1] as char).to_digit(16)) else {
			break;
		};
		out.push((high * 16 + low) as u8);
	}
	out
}

/// `Buffer.from(value, "base64")`: accepts the standard and URL-safe alphabets,
/// skips other characters and stops at the first `=`.
pub(crate) fn node_base64_decode(value: &str) -> Vec<u8> {
	let mut out = Vec::with_capacity(value.len() * 3 / 4);
	let mut buffer = 0u32;
	let mut bits = 0u32;
	for c in value.bytes() {
		let sextet = match c {
			b'A'..=b'Z' => c - b'A',
			b'a'..=b'z' => c - b'a' + 26,
			b'0'..=b'9' => c - b'0' + 52,
			b'+' | b'-' => 62,
			b'/' | b'_' => 63,
			b'=' => break,
			_ => continue,
		};
		buffer = (buffer << 6) | u32::from(sextet);
		bits += 6;
		if bits >= 8 {
			bits -= 8;
			out.push((buffer >> bits) as u8);
			buffer &= (1 << bits) - 1;
		}
	}
	out
}

enum PrimitiveError {
	InvalidPrivateKey,
	WrongPrivateKey,
	Malformed,
	Failed(&'static str),
}

fn decrypt_primitive(private_key_hex: &str, value: &str) -> Result<String, PrimitiveError> {
	let private_key = node_hex_decode(private_key_hex);
	if secp256k1::SecretKey::from_slice(&private_key).is_err() {
		return Err(PrimitiveError::InvalidPrivateKey);
	}
	let ciphertext = node_base64_decode(&value[PREFIX.len()..]);
	if ciphertext.len() < UNCOMPRESSED_PUBLIC_KEY_SIZE {
		return Err(PrimitiveError::Failed("second arg must be public key"));
	}
	if secp256k1::PublicKey::from_slice(&ciphertext[..UNCOMPRESSED_PUBLIC_KEY_SIZE]).is_err() {
		return Err(PrimitiveError::Malformed);
	}
	let plaintext = ecies::decrypt(&private_key, &ciphertext).map_err(|_| PrimitiveError::WrongPrivateKey)?;
	Ok(String::from_utf8_lossy(&plaintext).into_owned())
}

/// Returns the value unchanged unless it starts with `encrypted:`. Several
/// comma-separated private keys are tried in order.
pub fn decrypt_key_value(
	key: &str,
	value: &str,
	private_key_name: Option<&str>,
	private_key: Option<&str>,
) -> Result<String, DotenvxError> {
	if !value.starts_with(PREFIX) {
		return Ok(value.to_string());
	}

	let private_key = private_key.unwrap_or("");
	if private_key.is_empty() {
		return Err(errors::missing_private_key(key, private_key_name, private_key));
	}

	let mut last_error = None;
	for candidate in private_key.split(',') {
		let error = match decrypt_primitive(candidate, value) {
			Ok(decrypted) => return Ok(decrypted),
			Err(PrimitiveError::InvalidPrivateKey) => errors::invalid_private_key(key, private_key_name, private_key),
			Err(PrimitiveError::WrongPrivateKey) => errors::wrong_private_key(key, private_key_name, private_key),
			Err(PrimitiveError::Malformed) => errors::malformed_encrypted_data(key),
			Err(PrimitiveError::Failed(message)) => errors::decryption_failed(message),
		};
		last_error = Some(error);
	}
	Err(last_error.expect("split yields at least one candidate"))
}

#[cfg(test)]
mod tests {
	use super::*;

	const PRIVATE_KEY: &str = "74e2fdee6560cce4acc0317a7755fd83a16650e9a6ba6dc1bf8289b9202e094d";
	const HELLO: &str = "encrypted:BEfQCyUXXCMzr2Gal0R4HqPdoRj38W7hnaMxFLfTmPZft9IWbGL3tDjogjQbndccliORQ3HE/xudffv8E57YErEKz+ONTA8tHPtqPuNCSIX/EfBvYj9u4c2t3NACsLNumNeI/ZRl";

	#[test]
	fn decrypts_dotenvx_ciphertext() {
		assert_eq!(decrypt_key_value("HELLO", HELLO, Some("DOTENV_PRIVATE_KEY"), Some(PRIVATE_KEY)).unwrap(), "World");
	}

	#[test]
	fn plain_values_pass_through() {
		assert_eq!(decrypt_key_value("A", "plain", None, None).unwrap(), "plain");
	}

	#[test]
	fn error_kinds() {
		let name = Some("DOTENV_PRIVATE_KEY");
		assert_eq!(decrypt_key_value("K", HELLO, name, None).unwrap_err().code, "MISSING_PRIVATE_KEY");
		assert_eq!(decrypt_key_value("K", HELLO, name, Some("zz")).unwrap_err().code, "INVALID_PRIVATE_KEY");
		let wrong = PRIVATE_KEY.replace("094d", "094e");
		assert_eq!(decrypt_key_value("K", HELLO, name, Some(&wrong)).unwrap_err().code, "WRONG_PRIVATE_KEY");
		assert_eq!(
			decrypt_key_value("K", "encrypted:abc", name, Some(PRIVATE_KEY)).unwrap_err().message,
			"[DECRYPTION_FAILED] second arg must be public key"
		);
		let mut bad_point = vec![4u8; 65];
		bad_point.extend([0u8; 40]);
		let malformed = format!("encrypted:{}", base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bad_point));
		assert_eq!(decrypt_key_value("K", &malformed, name, Some(PRIVATE_KEY)).unwrap_err().code, "MALFORMED_ENCRYPTED_DATA");
	}

	#[test]
	fn node_buffer_decoding() {
		assert_eq!(node_hex_decode("0aFfz1"), vec![0x0a, 0xff]);
		assert_eq!(node_hex_decode("abc"), vec![0xab]);
		assert_eq!(node_base64_decode("aGVsbG8"), b"hello");
		assert_eq!(node_base64_decode("aGVs\nbG8=ignored"), b"hello");
		assert_eq!(node_base64_decode("-_8"), vec![0xfb, 0xff]);
	}
}
