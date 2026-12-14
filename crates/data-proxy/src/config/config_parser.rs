use std::collections::HashSet;
use std::sync::Arc;

use super::binance_module_config::{binance_module_route_schema, BinanceModuleConfig};
use super::bybit_module_config::{bybit_module_route_schema, BybitModuleConfig};
use super::chainlink_streams_module_config::{chainlink_streams_module_route_schema, ChainlinkStreamsModuleConfig};
use super::dxfeed_module_config::{dxfeed_module_route_schema, DxFeedModuleConfig};
use super::hydromancer_module_config::{hydromancer_module_route_schema, HydromancerModuleConfig};
use super::lighter_module_config::{lighter_module_route_schema, LighterModuleConfig};
use super::lo_tech_module_config::{lo_tech_module_route_schema, resolve_lo_tech_module, LoTechModuleConfig};
use super::module_config::{modules_schema, Module};
use super::multi_endpoint_config::{
	multi_endpoint_schema, MultiEndpoint, DEFAULT_MULTI_CONCURRENCY, DEFAULT_MULTI_ENDPOINT_PATH,
	DEFAULT_MULTI_MAX_SUB_REQUESTS,
};
use super::okx_module_config::{okx_module_route_schema, OkxModuleConfig};
use super::pm_insights_module_config::{pm_insights_module_route_schema, PmInsightsModuleConfig};
use super::pyth_lazer_module_config::{pyth_lazer_module_route_schema, PythLazerModuleConfig};
use super::route_config::{RouteBase, UNKNOWN_ATTRIBUTE_ERROR};
use super::upstream_module_config::upstream_module_route_schema;
use super::volmex_module_config::{volmex_module_route_schema, VolmexModuleConfig};
use super::Fields;
use crate::constants::{
	DEFAULT_FAST_ALLOWED_CLIENTS, DEFAULT_PROXY_ROUTE_GROUP, DEFAULT_VERIFICATION_MAX_RETRIES,
	DEFAULT_VERIFICATION_RETRY_DELAY,
};
use crate::js::json::{Object, Value};
use crate::js::schema::{self, check, integer, length, min_length, min_value, msg, regex, safe_parse, Msg, Schema};
use crate::js_object;
use crate::utils::match_route_path::{normalize_path, Params};
use crate::utils::replace_params::{replace_params_with_env, ENV_VAR_REGEX, PATH_VAR_REGEX, VAR_REGEX};

/// `Buffer.from(hex, "hex")`: decodes pairs up to the first invalid one.
fn lenient_hex_decode(input: &str) -> Vec<u8> {
	input
		.as_bytes()
		.as_chunks::<2>()
		.0
		.iter()
		.map_while(|pair| {
			let high = (pair[0] as char).to_digit(16)?;
			let low = (pair[1] as char).to_digit(16)?;
			Some((high * 16 + low) as u8)
		})
		.collect()
}

/// `Secp256k1.uncompressPubkey` succeeds (33-byte compressed or 65-byte
/// uncompressed point on the curve).
fn is_valid_secp256k1_public_key(key: &str) -> bool {
	let bytes = lenient_hex_decode(key);
	let prefix_ok = match bytes.len() {
		33 => matches!(bytes[0], 0x02 | 0x03),
		65 => bytes[0] == 0x04,
		_ => false,
	};
	prefix_ok && secp256k1::PublicKey::from_slice(&bytes).is_ok()
}

/// Only compressed secp256k1 public keys are supported, as exposed by SEDA FAST.
fn secp256k1_public_key_schema() -> Schema {
	schema::pipe(
		schema::string(),
		vec![
			length(66, msg("Public key must be exactly 66 characters (33 bytes in hex)")),
			regex("^[0-9a-fA-F]+$", msg("Public key must contain only hexadecimal characters")),
			check(
				|key| key.as_str().is_some_and(|k| k.starts_with("02") || k.starts_with("03")),
				msg("Public key must start with '02' or '03' (compressed secp256k1 format)"),
			),
			check(
				|key| key.as_str().is_some_and(is_valid_secp256k1_public_key),
				Some(Msg::Dynamic(Arc::new(|issue| {
					let input = issue.input.as_ref().and_then(Value::as_str).unwrap_or_default();
					format!("Invalid secp256k1 public key: \"{input}\"")
				}))),
			),
		],
	)
}

fn default_fast_allowed_clients() -> Value {
	Value::array(DEFAULT_FAST_ALLOWED_CLIENTS.iter().map(|c| Value::from(*c)).collect())
}

fn seda_fast_schema() -> Schema {
	schema::optional(schema::object(vec![
		("enable", schema::boolean()),
		(
			"allowedClients",
			schema::optional_default(
				schema::pipe(
					schema::array(secp256k1_public_key_schema()),
					vec![
						min_length(1, msg("At least one allowed client is required when SEDA FAST is enabled")),
						check(
							|clients| {
								let clients = clients.as_array().map(Vec::as_slice).unwrap_or_default();
								let unique: HashSet<String> =
									clients.iter().map(|c| c.as_str().unwrap_or_default().to_string()).collect();
								unique.len() == clients.len()
							},
							msg("Duplicate public keys are not allowed"),
						),
					],
				),
				default_fast_allowed_clients(),
			),
		),
		(
			"maxProofAgeMs",
			schema::optional(schema::pipe(
				schema::number(),
				vec![integer(None), min_value(1.0, msg("maxProofAgeMs must be a positive integer"))],
			)),
		),
	]))
}

fn status_endpoints_schema() -> Schema {
	schema::optional_default(
		schema::strict_object(
			vec![
				("root", schema::string()),
				// How many module sockets may stay disconnected before /health
				// returns 500. 0 fails the probe on the first one.
				(
					"maxUnhealthy",
					schema::optional(schema::pipe(
						schema::number(),
						vec![
							integer(msg("maxUnhealthy must be an integer")),
							min_value(0.0, msg("maxUnhealthy must be at least 0")),
						],
					)),
				),
				(
					"apiKey",
					schema::optional(schema::strict_object(
						vec![("header", schema::string()), ("secret", schema::string())],
						msg(UNKNOWN_ATTRIBUTE_ERROR),
					)),
				),
			],
			msg(UNKNOWN_ATTRIBUTE_ERROR),
		),
		Value::object(js_object! { "root" => "status" }),
	)
}

/// `ConfigSchema`.
pub fn config_schema() -> Schema {
	schema::strict_object(
		vec![
			("modules", modules_schema()),
			("fastOnly", schema::optional_default(schema::boolean(), true)),
			("verificationMaxRetries", schema::optional_default(schema::number(), DEFAULT_VERIFICATION_MAX_RETRIES)),
			("verificationRetryDelay", schema::optional_default(schema::number(), DEFAULT_VERIFICATION_RETRY_DELAY)),
			("sedaFast", seda_fast_schema()),
			("routeGroup", schema::optional_default(schema::string(), DEFAULT_PROXY_ROUTE_GROUP)),
			(
				"routes",
				schema::array(schema::variant(
					"type",
					vec![
						upstream_module_route_schema(),
						pyth_lazer_module_route_schema(),
						chainlink_streams_module_route_schema(),
						dxfeed_module_route_schema(),
						hydromancer_module_route_schema(),
						lo_tech_module_route_schema(),
						volmex_module_route_schema(),
						pm_insights_module_route_schema(),
						binance_module_route_schema(),
						lighter_module_route_schema(),
						okx_module_route_schema(),
						bybit_module_route_schema(),
					],
				)),
			),
			("baseURL", schema::maybe(schema::string())),
			("statusEndpoints", status_endpoints_schema()),
			(
				"multiEndpoint",
				schema::optional_default(
					multi_endpoint_schema(),
					Value::object(js_object! {
						"enable" => false,
						"path" => DEFAULT_MULTI_ENDPOINT_PATH,
						"maxSubRequests" => DEFAULT_MULTI_MAX_SUB_REQUESTS,
						"concurrency" => DEFAULT_MULTI_CONCURRENCY,
					}),
				),
			),
		],
		msg(UNKNOWN_ATTRIBUTE_ERROR),
	)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VolmexRouteSource {
	Rest { upstream_path: String },
	Ws { fetch_from_module: String },
}

/// The type-specific part of a route.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RouteKind {
	Upstream { upstream_url: String },
	PythLazer { fetch_from_module: Option<String>, channel: String },
	ChainlinkStreams { upstream_path: String },
	DxFeed { fetch_from_module: String, event_type: String },
	Hydromancer,
	LoTech { fetch_from_module: String },
	Volmex(VolmexRouteSource),
	PmInsights { fetch_from_module: String },
	Binance { fetch_from_module: String },
	Lighter { fetch_from_module: String },
	Okx { fetch_from_module: String },
	Bybit { fetch_from_module: String },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Route {
	pub base: RouteBase,
	pub kind: RouteKind,
}

impl Route {
	fn from_value(value: &Value) -> Route {
		let fields = Fields(value);
		let fetch_from_module = || fields.str("fetchFromModule");
		let kind = match fields.str("type").as_str() {
			"pyth-lazer" => RouteKind::PythLazer {
				fetch_from_module: fields.opt_str("fetchFromModule"),
				channel: fields.str("channel"),
			},
			"chainlink-streams" => RouteKind::ChainlinkStreams {
				upstream_path: fields.str("upstreamPath"),
			},
			"dxfeed" => RouteKind::DxFeed {
				fetch_from_module: fetch_from_module(),
				event_type: fields.str("eventType"),
			},
			"hydromancer" => RouteKind::Hydromancer,
			"lo-tech" => RouteKind::LoTech {
				fetch_from_module: fetch_from_module(),
			},
			"volmex" => RouteKind::Volmex(if fields.str("source") == "rest" {
				VolmexRouteSource::Rest {
					upstream_path: fields.str("upstreamPath"),
				}
			} else {
				VolmexRouteSource::Ws {
					fetch_from_module: fetch_from_module(),
				}
			}),
			"pm-insights" => RouteKind::PmInsights {
				fetch_from_module: fetch_from_module(),
			},
			"binance" => RouteKind::Binance {
				fetch_from_module: fetch_from_module(),
			},
			"lighter" => RouteKind::Lighter {
				fetch_from_module: fetch_from_module(),
			},
			"okx" => RouteKind::Okx {
				fetch_from_module: fetch_from_module(),
			},
			"bybit" => RouteKind::Bybit {
				fetch_from_module: fetch_from_module(),
			},
			_ => RouteKind::Upstream {
				upstream_url: fields.str("upstreamUrl"),
			},
		};
		Route {
			base: RouteBase::from_value(value),
			kind,
		}
	}

	/// The config `type` literal.
	pub fn type_name(&self) -> &'static str {
		match self.kind {
			RouteKind::Upstream { .. } => "upstream",
			RouteKind::PythLazer { .. } => "pyth-lazer",
			RouteKind::ChainlinkStreams { .. } => "chainlink-streams",
			RouteKind::DxFeed { .. } => "dxfeed",
			RouteKind::Hydromancer => "hydromancer",
			RouteKind::LoTech { .. } => "lo-tech",
			RouteKind::Volmex(_) => "volmex",
			RouteKind::PmInsights { .. } => "pm-insights",
			RouteKind::Binance { .. } => "binance",
			RouteKind::Lighter { .. } => "lighter",
			RouteKind::Okx { .. } => "okx",
			RouteKind::Bybit { .. } => "bybit",
		}
	}
}

#[derive(Clone, Debug, PartialEq)]
pub struct SedaFastConfig {
	pub enable: bool,
	pub allowed_clients: Vec<String>,
	pub max_proof_age_ms: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusApiKey {
	pub header: String,
	pub secret: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StatusEndpoints {
	pub root: String,
	pub max_unhealthy: Option<f64>,
	pub api_key: Option<StatusApiKey>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
	pub modules: Vec<Module>,
	pub fast_only: bool,
	pub verification_max_retries: f64,
	pub verification_retry_delay: f64,
	pub seda_fast: Option<SedaFastConfig>,
	pub route_group: String,
	pub routes: Vec<Route>,
	pub base_url: Option<String>,
	pub status_endpoints: StatusEndpoints,
	pub multi_endpoint: MultiEndpoint,
}

#[derive(Clone, Debug)]
pub struct ParsedConfig {
	pub config: Config,
	/// Values that have to be redacted from logs.
	pub env_secrets: HashSet<String>,
	/// The TS `config` object as `JSON.stringify` sees it (durations, `Maybe`s
	/// and `Redacted` in their JSON form, `Set`s as `{}`).
	pub config_json: Value,
}

impl ParsedConfig {
	/// `JSON.stringify` input of the `⚙️ Config:` startup log:
	/// `{ config, envSecrets }` with the secrets `Set` serialised as `{}`.
	pub fn to_json(&self) -> Value {
		Value::object(js_object! {
			"config" => self.config_json.clone(),
			"envSecrets" => Object::new(),
		})
	}
}

/// What `parseConfig` yields: the result, whether warnings were logged, and
/// the warnings themselves (logged with `Effect.logWarning` in TS).
pub type ParseConfigOutput = (Result<ParsedConfig, String>, bool, Vec<String>);

/// `parseConfig` reading `{$ENV}` values from the process environment.
pub fn parse_config_from_process_env(input: &Value) -> ParseConfigOutput {
	parse_config(input, &crate::utils::replace_params::process_env)
}

/// Validates the raw config, resolves environment variables and module
/// secrets, and applies the `fastOnly`/`sedaFast` defaults.
///
/// A schema transform that throws (an unparseable duration) aborts parsing
/// like the escaping exception does in TS; it is reported as `Err(message)`.
pub fn parse_config(input: &Value, env: &dyn Fn(&str) -> Option<String>) -> ParseConfigOutput {
	let mut warnings = Vec::new();
	let result = parse(input, env, &mut warnings);
	let has_warnings = !warnings.is_empty();
	(result, has_warnings, warnings)
}

fn object_of(value: Option<&Value>) -> Object {
	value.and_then(Value::as_object).cloned().unwrap_or_default()
}

fn parse(input: &Value, env: &dyn Fn(&str) -> Option<String>, warnings: &mut Vec<String>) -> Result<ParsedConfig, String> {
	// `process.env[key]` where an empty value counts as missing (`!envVariable`).
	let get_env = |key: &str| env(key).filter(|value| !value.is_empty());
	let no_params = Params::new();
	let mut env_secrets = HashSet::new();

	let parsed = safe_parse(&config_schema(), Some(input)).map_err(|thrown| thrown.0)?;
	if !parsed.issues.is_empty() {
		return Err(parsed
			.issues
			.iter()
			.map(|issue| format!("{}: {}", issue.dotted_path(), issue.message))
			.collect::<Vec<_>>()
			.join("\n"));
	}
	let mut config = object_of(parsed.output.as_ref());
	let fields = Fields(parsed.output.as_ref().unwrap_or(&Value::Null));

	let mut status_endpoints = object_of(fields.value("statusEndpoints"));
	if status_endpoints.get("root").and_then(Value::as_str) == Some(fields.str("routeGroup").as_str()) {
		return Err(format!(
			"\"statusEndpoints.root\" cannot be the same as \"routeGroup\" (value: {DEFAULT_PROXY_ROUTE_GROUP})"
		));
	}

	let multi_endpoint = MultiEndpoint::from_value(fields.value("multiEndpoint").unwrap_or(&Value::Null));
	let route_values: Vec<Value> = fields.value("routes").and_then(Value::as_array).cloned().unwrap_or_default();
	if multi_endpoint.enable {
		let multi_path = normalize_path(&multi_endpoint.path);
		for route in &route_values {
			let path = Fields(route).str("path");
			if normalize_path(&path) == multi_path {
				return Err(format!(
					"Route {path} collides with multiEndpoint.path; rename the route or multiEndpoint.path"
				));
			}
		}
	}

	// Environment variables required by the status endpoint API key.
	if let Some(api_key) = status_endpoints.get("apiKey").and_then(Value::as_object) {
		let mut api_key = api_key.clone();
		let original = api_key.get("secret").and_then(Value::as_str).unwrap_or_default().to_string();
		for caps in ENV_VAR_REGEX.captures_iter(&original) {
			let env_key = caps[1].replacen('$', "", 1);
			let Some(env_variable) = get_env(&env_key) else {
				return Err(format!(
					"Status endpoint API key secret requires {env_key}, but it is not provided as an environment variable"
				));
			};
			env_secrets.insert(env_variable);
			let secret = api_key.get("secret").and_then(Value::as_str).unwrap_or_default().to_string();
			api_key.insert("secret", Value::from(replace_params_with_env(&secret, Some(&no_params), env)));
		}
		status_endpoints.insert("apiKey", Value::object(api_key));
		config.insert("statusEndpoints", Value::object(status_endpoints.clone()));
	}

	let mut routes = Vec::with_capacity(route_values.len());
	for (index, route_value) in route_values.iter().enumerate() {
		let route = Fields(route_value);
		if route.str("type") != "upstream" {
			routes.push(route_value.clone());
			continue;
		}
		let mut route_object = object_of(Some(route_value));

		// Content type should always be forwarded to the client.
		let mut forward = route.strs("forwardResponseHeaders");
		if !forward.iter().any(|h| h == "content-type") {
			forward.push("content-type".into());
		}
		route_object.insert("forwardResponseHeaders", Value::array(forward.into_iter().map(Value::from).collect()));

		let upstream_url = route.str("upstreamUrl");
		let path = route.str("path");
		let json_path = route.opt_str("jsonPath");
		let headers = route.str_map("headers");

		if upstream_url.contains("{*}") {
			if !upstream_url.ends_with("{*}") {
				return Err(format!("Upstream URL {upstream_url} uses {{*}}, but it is not at the end of the URL"));
			}
			if !path.ends_with('*') {
				return Err(format!("Upstream URL {upstream_url} uses {{*}}, but path does not end with * ({path})"));
			}
		}

		// Variables in the upstream URL must be provided by the route's path.
		for caps in VAR_REGEX.captures_iter(&upstream_url) {
			if !path.contains(&caps[1]) {
				return Err(format!(
					"Upstream URL {upstream_url} requires {}, but it is not given in route {path}",
					&caps[1]
				));
			}
		}

		// Environment variables in the upstream URL must be set.
		for caps in ENV_VAR_REGEX.captures_iter(&upstream_url) {
			let env_key = caps[1].replacen('$', "", 1);
			let Some(env_variable) = get_env(&env_key) else {
				return Err(format!(
					"Upstream URL {upstream_url} requires {env_key}, but it is not provided as an environment variable"
				));
			};
			env_secrets.insert(env_variable);
		}

		// Variables in the path should be used in the upstream URL, the headers or the jsonPath.
		for caps in PATH_VAR_REGEX.captures_iter(&path) {
			let variable = &caps[1];
			let is_used = upstream_url.contains(variable)
				|| headers.values().any(|value| value.contains(variable))
				|| json_path.as_deref().is_some_and(|json_path| json_path.contains(variable));
			if !is_used {
				warnings.push(format!(
					"$.{index}.path has {variable}, but it is not used in $.{index}.upstreamUrl or $.{index}.headers. \nPlease either remove the variable from the path or use it in the upstreamUrl or headers (through \"{{{variable}}}\")."
				));
			}
		}

		// Variables in the json path must be provided by the route's path.
		if let Some(json_path) = &json_path {
			for caps in VAR_REGEX.captures_iter(json_path) {
				if !path.contains(&caps[1]) {
					return Err(format!("jsonPath requires {}, but it is not given in route {path}", &caps[1]));
				}
			}
		}

		let mut header_object = object_of(route.value("headers"));
		for (header_key, header_value) in &headers {
			for caps in VAR_REGEX.captures_iter(header_value) {
				if !path.contains(&caps[1]) {
					return Err(format!(
						"Header {header_key} requires {}, but it is not provided in the route {path}",
						&caps[1]
					));
				}
			}
			for caps in ENV_VAR_REGEX.captures_iter(header_value) {
				let env_key = caps[1].replacen('$', "", 1);
				let Some(env_variable) = get_env(&env_key) else {
					return Err(format!(
						"Header {header_key} requires {env_key}, but it is not provided as an environment variable"
					));
				};
				env_secrets.insert(env_variable);
				let current = header_object.get(header_key).and_then(Value::as_str).unwrap_or_default().to_string();
				header_object
					.insert(header_key.as_str(), Value::from(replace_params_with_env(&current, Some(&no_params), env)));
			}
		}
		route_object.insert("headers", Value::object(header_object));
		routes.push(Value::object(route_object));
	}

	let mut modules = Vec::new();
	let mut module_values = Vec::new();
	let mut seen_module_names = HashSet::new();
	for module_value in fields.value("modules").and_then(Value::as_array).into_iter().flatten() {
		let module = Fields(module_value);
		let name = module.str("name");
		if !seen_module_names.insert(name.clone()) {
			return Err(format!("Duplicate module name \"{name}\""));
		}
		let type_ = module.str("type");
		let require = |env_key_field: &str| -> Result<String, String> {
			let env_key = module.str(env_key_field);
			get_env(&env_key).ok_or_else(|| format!("Module {type_} requires {env_key} to be set"))
		};
		let with = |extra: Vec<(&str, Value)>| {
			let mut object = object_of(Some(module_value));
			for (key, value) in extra {
				object.insert(key, value);
			}
			Value::object(object)
		};

		let (resolved, value) = match type_.as_str() {
			"pyth-lazer" => {
				let api_key = require("pythLazerApiKeyEnvKey")?;
				env_secrets.insert(api_key.clone());
				let value = with(vec![("pythLazerApiKey", Value::from(api_key.as_str()))]);
				(Module::PythLazer(PythLazerModuleConfig::from_value(module_value, api_key)), value)
			}
			"chainlink-streams" => {
				let key = require("chainlinkKeyEnvKey")?;
				let secret = require("chainlinkApiSecretEnvKey")?;
				env_secrets.insert(key.clone());
				env_secrets.insert(secret.clone());
				let value = with(vec![
					("chainlinkKey", Value::from(key.as_str())),
					("chainlinkApiSecret", Value::from(secret.as_str())),
				]);
				(Module::ChainlinkStreams(ChainlinkStreamsModuleConfig::from_value(module_value, key, secret)), value)
			}
			"dxfeed" => {
				if module.value("dxfeedAuthTokenEnvKey").is_none() {
					(Module::DxFeed(DxFeedModuleConfig::from_value(module_value, None)), module_value.clone())
				} else {
					let token = require("dxfeedAuthTokenEnvKey")?;
					env_secrets.insert(token.clone());
					let value = with(vec![("dxfeedAuthToken", Value::from(token.as_str()))]);
					(Module::DxFeed(DxFeedModuleConfig::from_value(module_value, Some(token))), value)
				}
			}
			"hydromancer" => {
				let api_key = require("hydromancerApiKeyEnvKey")?;
				env_secrets.insert(api_key.clone());
				let value = with(vec![("hydromancerApiKey", Value::from(api_key.as_str()))]);
				(Module::Hydromancer(HydromancerModuleConfig::from_value(module_value, api_key)), value)
			}
			"lo-tech" => {
				let api_key = require("loTechApiKeyEnvKey")?;
				let resolved_module = resolve_lo_tech_module(module_value)?;
				env_secrets.insert(api_key.clone());
				let mut object = object_of(Some(&resolved_module));
				object.insert("loTechApiKey", Value::from(api_key.as_str()));
				(
					Module::LoTech(LoTechModuleConfig::from_value(&resolved_module, api_key)),
					Value::object(object),
				)
			}
			"volmex" => {
				let api_key = require("volmexApiKeyEnvKey")?;
				env_secrets.insert(api_key.clone());
				let value = with(vec![("volmexApiKey", Value::from("<redacted>"))]);
				(Module::Volmex(VolmexModuleConfig::from_value(module_value, api_key)), value)
			}
			"pm-insights" => {
				let email = require("emailEnvKey")?;
				let password = require("passwordEnvKey")?;
				env_secrets.insert(email.clone());
				env_secrets.insert(password.clone());
				let value = with(vec![
					("email", Value::from(email.as_str())),
					("password", Value::from(password.as_str())),
				]);
				(Module::PmInsights(PmInsightsModuleConfig::from_value(module_value, email, password)), value)
			}
			// Public streams that need no credentials.
			"binance" => (Module::Binance(BinanceModuleConfig::from_value(module_value)), module_value.clone()),
			"lighter" => (Module::Lighter(LighterModuleConfig::from_value(module_value)), module_value.clone()),
			"okx" => (Module::Okx(OkxModuleConfig::from_value(module_value)), module_value.clone()),
			_ => (Module::Bybit(BybitModuleConfig::from_value(module_value)), module_value.clone()),
		};
		modules.push(resolved);
		module_values.push(value);
	}

	// fastOnly has no chain registration, so SEDA FAST has to be on.
	// A missing block gets the official testnet and mainnet clients.
	let fast_only = fields.bool("fastOnly");
	let mut seda_fast_value = fields.value("sedaFast").cloned();
	if seda_fast_value.is_none() && fast_only {
		seda_fast_value = Some(Value::object(js_object! {
			"enable" => true,
			"allowedClients" => default_fast_allowed_clients(),
		}));
	}
	let seda_fast = seda_fast_value.as_ref().map(|value| {
		let fields = Fields(value);
		SedaFastConfig {
			enable: fields.bool("enable"),
			allowed_clients: fields.strs("allowedClients"),
			max_proof_age_ms: fields.opt_num("maxProofAgeMs"),
		}
	});
	if seda_fast.as_ref().is_some_and(|s| s.enable && s.allowed_clients.is_empty()) {
		return Err("sedaFast.allowedClients must be provided if sedaFast.enable is true".into());
	}
	if fast_only && !seda_fast.as_ref().is_some_and(|s| s.enable) {
		return Err("fastOnly requires sedaFast.enable to be true".into());
	}

	let status = Fields(config.get("statusEndpoints").unwrap_or(&Value::Null));
	let api_key = status.value("apiKey").map(|api_key| {
		let api_key = Fields(api_key);
		StatusApiKey {
			header: api_key.str("header"),
			secret: api_key.str("secret"),
		}
	});
	let typed = Config {
		modules,
		fast_only,
		verification_max_retries: fields.num("verificationMaxRetries"),
		verification_retry_delay: fields.num("verificationRetryDelay"),
		seda_fast,
		route_group: fields.str("routeGroup"),
		routes: routes.iter().map(Route::from_value).collect(),
		base_url: fields.maybe_str("baseURL"),
		status_endpoints: StatusEndpoints {
			root: status.str("root"),
			max_unhealthy: status.opt_num("maxUnhealthy"),
			api_key,
		},
		multi_endpoint,
	};

	// `{ ...config, modules, sedaFast }` as JSON.stringify prints it.
	let printable_routes = routes
		.iter()
		.map(|route| {
			let mut object = object_of(Some(route));
			object.insert("forwardResponseHeaders", Value::object(Object::new()));
			Value::object(object)
		})
		.collect();
	config.insert("routes", Value::array(printable_routes));
	config.insert("modules", Value::array(module_values));
	if let Some(seda_fast_value) = seda_fast_value {
		config.insert("sedaFast", seda_fast_value);
	}

	Ok(ParsedConfig {
		config: typed,
		env_secrets,
		config_json: Value::object(config),
	})
}
