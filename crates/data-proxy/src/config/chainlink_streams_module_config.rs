use super::route_config::route_entries;
use super::Fields;
use crate::js::json::Value;
use crate::js::schema::{self, Schema};

/// `ChainlinkStreamsModuleConfigSchema`. `baseUrl` is required: the testnet
/// and mainnet endpoints both return valid-looking data.
pub fn chainlink_streams_module_config_schema() -> Schema {
	schema::strict_object(
		vec![
			("name", schema::string()),
			("type", schema::literal("chainlink-streams")),
			("chainlinkKeyEnvKey", schema::string()),
			("chainlinkApiSecretEnvKey", schema::string()),
			("baseUrl", schema::string()),
		],
		None,
	)
}

/// `ChainlinkStreamsModuleRouteSchema`.
pub fn chainlink_streams_module_route_schema() -> Schema {
	let mut entries = route_entries();
	entries.extend([
		("type", schema::literal("chainlink-streams")),
		("moduleName", schema::string()),
		// Appended to baseUrl; supports {:param} placeholders filled from route match.
		("upstreamPath", schema::string()),
	]);
	schema::strict_object(entries, None)
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChainlinkStreamsModuleConfig {
	pub name: String,
	pub chainlink_key_env_key: String,
	pub chainlink_api_secret_env_key: String,
	pub base_url: String,
	pub chainlink_key: String,
	pub chainlink_api_secret: String,
}

impl ChainlinkStreamsModuleConfig {
	pub(crate) fn from_value(value: &Value, chainlink_key: String, chainlink_api_secret: String) -> Self {
		let fields = Fields(value);
		ChainlinkStreamsModuleConfig {
			name: fields.str("name"),
			chainlink_key_env_key: fields.str("chainlinkKeyEnvKey"),
			chainlink_api_secret_env_key: fields.str("chainlinkApiSecretEnvKey"),
			base_url: fields.str("baseUrl"),
			chainlink_key,
			chainlink_api_secret,
		}
	}
}
