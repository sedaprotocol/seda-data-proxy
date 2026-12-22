//! `dataproxy register <admin-address> <fee>`

use bech32::primitives::decode::CheckedHrpstring;
use bech32::Bech32;
use secp256k1::{Message, PublicKey, SecretKey, SECP256K1};
use data_proxy_sdk::{default_config, Environment};
use tracing::{error, info};

use super::command::Matches;
use super::utils::big::seda_to_aseda;
use super::utils::create_hash::create_hash;
use super::utils::private_key::{load_network_from_key_file, load_private_key};
use crate::constants::PRIVATE_KEY_ENV_KEY;
use crate::logger::{self, LogLevel};

/// `fromBech32(address).prefix === "seda"`
pub fn is_valid_seda_address(address: &str) -> bool {
	let Ok(checked) = CheckedHrpstring::new::<Bech32>(address) else {
		return false;
	};
	checked.validate_segwit_padding().is_ok() && checked.hrp().to_lowercase() == "seda"
}

/// The signed registration request.
#[derive(Debug, Clone, PartialEq)]
pub struct Registration {
	pub aseda_amount: String,
	pub hash: [u8; 32],
	pub public_key: String,
	pub signature: String,
	pub recovery_id: i32,
	pub url: String,
}

/// Signs the registration and builds the explorer URL. `Err` is the message of
/// the error `secp256k1` throws for an unusable private key.
pub fn sign_registration(
	aseda_amount: &str,
	admin_address: &str,
	payout_address: &str,
	memo: &str,
	chain_id: &str,
	explorer_url: &str,
	private_key: &[u8],
) -> Result<Registration, String> {
	let hash = create_hash(aseda_amount, admin_address, payout_address, memo, chain_id);
	if private_key.len() != 32 {
		return Err("Expected private key to be an Uint8Array with length 32".into());
	}
	let secret = SecretKey::from_slice(private_key)
		.map_err(|_| "The nonce generation function failed, or the private key was invalid".to_string())?;
	let signature = SECP256K1.sign_ecdsa_recoverable(&Message::from_digest(hash), &secret);
	let (recovery_id, compact) = signature.serialize_compact();
	let recovery_id = i32::from(recovery_id);
	let public_key = hex::encode(PublicKey::from_secret_key(SECP256K1, &secret).serialize());
	let signature = hex::encode(compact);

	let mut url = url::Url::parse(explorer_url)
		.and_then(|base| base.join("/data-proxy/register"))
		.map_err(|_| format!("Invalid URL: {explorer_url}"))?;
	url.query_pairs_mut()
		.append_pair("fee", aseda_amount)
		.append_pair("adminAddress", admin_address)
		.append_pair("payoutAddress", payout_address)
		.append_pair("publicKey", &public_key)
		.append_pair("signature", &signature)
		.append_pair("recoveryId", &recovery_id.to_string())
		.append_pair("memo", memo);

	Ok(Registration {
		aseda_amount: aseda_amount.to_string(),
		hash,
		public_key,
		signature,
		recovery_id,
		url: url.to_string(),
	})
}

pub fn register(matches: &Matches) {
	if let Err(e) = logger::init_effect_pretty(LogLevel::Debug) {
		eprintln!("{e}");
	}
	let admin_address = matches.arg(0).unwrap_or_default();
	let fee = matches.arg(1).unwrap_or_default();
	let private_key_file = matches.str("private-key-file");
	let network_list = Environment::ALL.iter().map(Environment::as_str).collect::<Vec<_>>().join(", ");

	let network_env = match matches.str("network").filter(|n| !n.is_empty()) {
		Some(network) => match Environment::parse(&network) {
			Some(env) => Some(env),
			None => {
				error!("Invalid network '{network}'. Valid options: {network_list}");
				logger::exit(1);
			}
		},
		None => match load_network_from_key_file(private_key_file.as_deref()) {
			Ok(network) => network.as_deref().and_then(Environment::parse),
			Err(e) => {
				error!("Failed to load network from private key file: {e}");
				logger::exit(1);
			}
		},
	};

	let Some(network_env) = network_env else {
		error!("Network is required for registration. Pass --network or set network in the private key file.");
		logger::exit(1);
	};

	let network = default_config(network_env);
	let Some(chain_id) = network.chain_id.clone() else {
		error!(
			"Network '{network_env}' is not supported for registration: chain ID is missing from the default configuration."
		);
		logger::exit(1);
	};

	let private_key = match load_private_key(private_key_file.as_deref()) {
		Ok(key) => key,
		Err(e) => {
			error!("{e}");
			error!(
				"Please make sure either the environment variable {PRIVATE_KEY_ENV_KEY} is set or you pass in the -pkf argument"
			);
			logger::exit(1);
		}
	};

	let payout_address = matches.str("payout-address").unwrap_or_else(|| admin_address.clone());

	if !is_valid_seda_address(&admin_address) {
		error!("Admin address {admin_address} is not a valid SEDA address");
		logger::exit(1);
	}
	if !is_valid_seda_address(&payout_address) {
		error!("Payout address {payout_address} is not a valid SEDA address");
		logger::exit(1);
	}

	let aseda_amount = match seda_to_aseda(&fee) {
		Ok(amount) => format!("{amount}aseda"),
		Err(_) => {
			error!("{fee} is not a valid number");
			logger::exit(1);
		}
	};

	let memo = matches.str("memo").unwrap_or_default();

	let registration = match sign_registration(
		&aseda_amount,
		&admin_address,
		&payout_address,
		&memo,
		&chain_id,
		&network.explorer_url,
		&private_key,
	) {
		Ok(registration) => registration,
		Err(message) => {
			error!("Error: {message}");
			logger::exit(1);
		}
	};

	info!("Fee amount: \t\t{fee} SEDA ({aseda_amount})");
	info!("Admin address: \t\t{admin_address}");
	info!("Payout address: \t{payout_address}");
	info!("Signed hash: \t\t{}", hex::encode(registration.hash));
	info!("Public key: \t\t{}", registration.public_key);
	info!("Signature: \t\t{}", registration.signature);
	info!("Signature recovery id: \t{}", registration.recovery_id);
	info!("");
	info!("Submit your transaction on: \n{}", registration.url);
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn seda_addresses() {
		let encode = |hrp: &str| bech32::encode::<Bech32>(bech32::Hrp::parse(hrp).unwrap(), &[0x11; 20]).unwrap();
		let address = encode("seda");
		assert!(is_valid_seda_address(&address));
		assert!(is_valid_seda_address(&address.to_uppercase()));
		let mut corrupted = address.clone();
		let last = corrupted.pop().unwrap();
		corrupted.push(if last == 'q' { 'p' } else { 'q' });
		assert!(!is_valid_seda_address(&corrupted));
		assert!(!is_valid_seda_address(&encode("cosmos")));
		assert!(!is_valid_seda_address(&format!("S{}", &address[1..])));
		let bech32m = bech32::encode::<bech32::Bech32m>(bech32::Hrp::parse("seda").unwrap(), &[0x11; 20]).unwrap();
		assert!(!is_valid_seda_address(&bech32m));
		assert!(!is_valid_seda_address(""));
	}
}
