//! `dataproxy init`

use secp256k1::{PublicKey, SecretKey, SECP256K1};
use data_proxy_sdk::Environment;

use super::command::Matches;
use super::node;
use crate::js::json::{self, Value};
use crate::js_object;

fn network_list() -> String {
	Environment::ALL.iter().map(Environment::as_str).collect::<Vec<_>>().join(", ")
}

fn output_json(content: &str, file_path: &str, print_only: bool) {
	if print_only {
		println!("Content for {file_path}:");
		println!("{content}");
		return;
	}
	if let Err(error) = node::write_file(file_path, content.as_bytes()) {
		eprintln!("Writing file to {file_path} errored: {error}");
		std::process::exit(1);
	}
	println!("Written to {file_path}");
}

/// The key pair file content (`JSON.stringify(keyPairJson, null, 2)`).
pub fn key_pair_json(network: Option<&str>, secret: &SecretKey) -> String {
	let mut object = json::Object::new();
	if let Some(network) = network {
		object.insert("network", network.into());
	}
	let public_key = PublicKey::from_secret_key(SECP256K1, secret);
	object.insert("pubkey", hex::encode(public_key.serialize()).into());
	object.insert("privkey", hex::encode(secret.secret_bytes()).into());
	json::stringify_pretty(&Value::object(object), 2)
}

/// The default config (`JSON.stringify(config, null, 2)`, the `undefined`
/// route fields are dropped).
pub fn default_config_json() -> String {
	let route = js_object! {
		"path" => "/*",
		"upstreamUrl" => "https://swapi.dev/api/{*}",
		"headers" => js_object! { "x-api-key" => "some-api-key" },
	};
	let config = js_object! {
		"routeGroup" => "proxy",
		"routes" => vec![Value::object(route)],
	};
	json::stringify_pretty(&Value::object(config), 2)
}

pub fn init(matches: &Matches) {
	let network = matches.str("network").filter(|n| !n.is_empty());
	if let Some(network) = &network {
		if Environment::parse(network).is_none() {
			eprintln!("Invalid network '{network}'. Valid options: {}", network_list());
			std::process::exit(1);
		}
	}
	let print_only = matches.flag("print");

	let private_key_file = matches.str("private-key-file").unwrap_or_default();
	if !node::exists(&private_key_file) {
		let secret = SecretKey::new(&mut rand::thread_rng());
		output_json(&key_pair_json(network.as_deref(), &secret), &private_key_file, print_only);
	} else {
		eprintln!("{private_key_file} already exists skipping creation of private key");
	}

	let config = matches.str("config").unwrap_or_default();
	if !node::exists(&config) {
		output_json(&default_config_json(), &config, print_only);
	} else {
		eprintln!("{config} already exists skipping creation of config");
	}

	println!("Done");
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn files_match_ts() {
		assert_eq!(
			default_config_json(),
			"{\n  \"routeGroup\": \"proxy\",\n  \"routes\": [\n    {\n      \"path\": \"/*\",\n      \"upstreamUrl\": \"https://swapi.dev/api/{*}\",\n      \"headers\": {\n        \"x-api-key\": \"some-api-key\"\n      }\n    }\n  ]\n}"
		);
		let secret = SecretKey::from_slice(&[0xaa; 32]).unwrap();
		assert_eq!(
			key_pair_json(Some("testnet"), &secret),
			"{\n  \"network\": \"testnet\",\n  \"pubkey\": \"026a04ab98d9e4774ad806e302dddeb63bea16b5cb5f223ee77478e861bb583eb3\",\n  \"privkey\": \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"\n}"
		);
	}
}
