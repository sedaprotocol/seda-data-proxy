//! `dataproxy run` and `dataproxy validate`.

use std::sync::Arc;
use std::time::Duration;

use data_proxy_sdk::{default_config, DataProxy, DataProxyOptionsOverride, Environment};
use tokio::signal::unix::{signal, Signal, SignalKind};
use tracing::{error, info, warn};

use super::command::Matches;
use super::node;
use super::utils::private_key::{load_network_from_key_file, load_private_key, PrivateKeyError};
use crate::config::config_parser::{parse_config_from_process_env, ParsedConfig};
use crate::constants::PRIVATE_KEY_ENV_KEY;
use crate::errors::FailedToParseConfigError;
use crate::js::json;
use crate::logger::{self, LogLevel};
use crate::modules::create_modules;
use crate::proxy_server::{start_proxy_server, ProxyServerHandle, ProxyServerOptions};
use crate::services::socket_health::SocketHealthRegistry;
use crate::telemetry::{self, TelemetryConfig};

/// The options shared by `run` and `validate`.
#[derive(Debug, Clone, Default)]
pub struct CommonOptions {
	pub network: Option<String>,
	pub private_key_file: Option<String>,
	pub config: String,
	pub rpc: Option<String>,
	pub core_contract_address: Option<String>,
	pub skip_registration_check: bool,
}

impl CommonOptions {
	pub fn from_matches(matches: &Matches) -> CommonOptions {
		CommonOptions {
			network: matches.str("network"),
			private_key_file: matches.str("private-key-file"),
			config: matches.str("config").unwrap_or_default(),
			rpc: matches.str("rpc"),
			core_contract_address: matches.str("core-contract-address"),
			skip_registration_check: matches.flag("skip-registration-check"),
		}
	}
}

pub struct Configured {
	pub config: ParsedConfig,
	pub data_proxy: DataProxy,
	pub has_warnings: bool,
}

/// How a logged error object is rendered: the rotating logger prints it as
/// JSON, Effect's pretty logger through `util.inspect`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ErrorStyle {
	Json,
	Inspect,
}

fn log_error_object(error: &PrivateKeyError, style: ErrorStyle) {
	match style {
		ErrorStyle::Json => error!(json_message = %json::stringify(&error.to_json())),
		ErrorStyle::Inspect => error!("{error}"),
	}
}

/// `options.config.replace(/.jsonc$/, ".json")` or `replace(/.json$/, ".jsonc")`
/// (the unescaped `.` matches any character).
pub fn alternate_config_path(path: &str) -> String {
	let replace_suffix = |suffix: &str, replacement: &str| -> Option<String> {
		let chars: Vec<char> = path.chars().collect();
		let n = suffix.chars().count();
		if chars.len() > n && path.ends_with(suffix) {
			let keep: String = chars[..chars.len() - n - 1].iter().collect();
			Some(format!("{keep}{replacement}"))
		} else {
			None
		}
	};
	if path.ends_with(".jsonc") {
		replace_suffix("jsonc", ".json").unwrap_or_else(|| path.to_string())
	} else {
		replace_suffix("json", ".jsonc").unwrap_or_else(|| path.to_string())
	}
}

/// `new URL(path, base).toString()`
fn url_join(base: &str, path: &str) -> String {
	url::Url::parse(base).and_then(|b| b.join(path)).map(|u| u.to_string()).unwrap_or_else(|_| path.to_string())
}

/// `configure(options, silent)`: exits the process on failure like the TS.
async fn configure(options: &CommonOptions, silent: bool, style: ErrorStyle) -> Configured {
	let network_env: Option<Environment> = match options.network.as_deref().filter(|n| !n.is_empty()) {
		Some(network) => match Environment::parse(network) {
			Some(env) => Some(env),
			None => {
				let list = Environment::ALL.iter().map(Environment::as_str).collect::<Vec<_>>().join(", ");
				error!("Invalid network '{network}'. Valid options: {list}");
				logger::exit(1);
			}
		},
		None => match load_network_from_key_file(options.private_key_file.as_deref()) {
			Ok(network) => network.as_deref().and_then(Environment::parse),
			Err(e) => {
				log_error_object(&e, style);
				logger::exit(1);
			}
		},
	};

	let private_key = match load_private_key(options.private_key_file.as_deref()) {
		Ok(key) => key,
		Err(e) => {
			log_error_object(&e, style);
			error!(
				"Please make sure either the environment variable {PRIVATE_KEY_ENV_KEY} is set or you pass in the -pkf argument"
			);
			logger::exit(1);
		}
	};

	let config_file_name = if node::exists(&options.config) {
		options.config.clone()
	} else {
		let alternate = alternate_config_path(&options.config);
		warn!("Config file {} does not exist, trying {alternate}", options.config);
		alternate
	};

	let config_file = match node::read_file(&config_file_name) {
		Ok(content) => content,
		Err(e) => {
			error!("Failed to read config: {}", e.effect_system_error("readFile", &config_file_name));
			logger::exit(1);
		}
	};

	let raw_config = match crate::js::json5::parse(&String::from_utf8_lossy(&config_file)) {
		Ok(value) => value,
		Err(e) => {
			let error = FailedToParseConfigError::new(format!("Parsing config failed: {e}"));
			error!("Parsing config failed: FailedToParseConfigError: {error}");
			logger::exit(1);
		}
	};

	info!("Using config: {config_file_name}");
	let (config, has_warnings, warnings) = parse_config_from_process_env(&raw_config);
	for warning in &warnings {
		warn!("{warning}");
	}
	let config = match config {
		Ok(config) => config,
		Err(e) => {
			error!("Invalid config: {e}");
			logger::exit(1);
		}
	};

	info!("🌐 Network: {}\n", network_env.map(|e| e.as_str()).unwrap_or("agnostic"));

	let seda_fast = config.config.seda_fast.as_ref();
	let data_proxy = match DataProxy::new(
		network_env,
		DataProxyOptionsOverride {
			private_key: Some(private_key),
			rpc_url: options.rpc.clone(),
			core_contract: options.core_contract_address.clone(),
			fast_max_proof_age_ms: seda_fast.and_then(|f| f.max_proof_age_ms),
			fast_allowed_clients: seda_fast.map(|f| f.allowed_clients.clone()),
			..Default::default()
		},
	) {
		Ok(data_proxy) => data_proxy,
		Err(e) => {
			// `new DataProxy` throws outside of the Effect error channel.
			report_defect(style, &format!("Error: {}", e.0));
			logger::exit(1);
		}
	};

	let public_key = data_proxy.public_key_hex();
	info!("🔐 Using public key: {public_key}");

	if options.skip_registration_check {
		warn!("⚠️ Registration check was skipped\n");
	} else if config.config.fast_only {
		warn!("⚠️ Registration check was skipped because fastOnly mode is enabled\n");
	} else {
		let Some(network_env) = network_env else {
			error!("Network is required unless fastOnly mode is enabled in config.json");
			logger::exit(1);
		};

		let registration = match data_proxy.get_data_proxy_registration().await {
			Ok(registration) => registration,
			Err(e) => {
				error!("Failed to get data proxy registration: {}", e.js_string());
				logger::exit(1);
			}
		};

		let network = default_config(network_env);
		let url = url_join(&network.explorer_url, &format!("/data-proxies/{public_key}"));
		info!("✅ Registration has been verified. Link to explorer page: {url}\n");

		if !silent {
			if let Some(message) = registration.json_stringify_error() {
				report_defect(style, message);
				logger::exit(1);
			}
			let value = json::parse(&registration.to_json().to_string()).unwrap_or(json::Value::Null);
			info!("🎟️ Registration info: {}\n", json::stringify_pretty(&value, 2));
		}
	}

	let fast_enabled = seda_fast.is_some_and(|f| f.enable);
	info!("🚀 SEDA FAST enabled: {}", if fast_enabled { "Yes" } else { "No" });
	if fast_enabled {
		info!("🔐 Allowed FAST clients: {}", seda_fast.map(|f| f.allowed_clients.join(", ")).unwrap_or_default());
	}

	if !silent {
		info!("⚙️ Config: {}\n", json::stringify_pretty(&config.to_json(), 2));
	}

	Configured {
		config,
		data_proxy,
		has_warnings,
	}
}

/// An exception thrown inside the program: `NodeRuntime.runMain` reports it
/// with logfmt (`run`) or the pretty logger (`validate`).
fn report_defect(style: ErrorStyle, message: &str) {
	match style {
		ErrorStyle::Json => {
			logger::flush();
			super::log_defect(message);
		}
		ErrorStyle::Inspect => error!("{message}"),
	}
}

/// The bootstrap failures (`ConfigError`s) reported by `runMain` before the
/// logger exists.
fn bootstrap_failure(message: &str) -> ! {
	super::log_defect(&format!("Error: {message}"));
	std::process::exit(1)
}

/// `LOG_LEVEL`: `Config.literal(...)` of both casings, first letter upper-cased.
pub fn log_level_from_env(env: &dyn Fn(&str) -> Option<String>) -> Result<LogLevel, String> {
	const LITERALS: [&str; 16] = [
		"None", "All", "Fatal", "Error", "Warning", "Info", "Debug", "Trace", "none", "all", "fatal", "error", "warning",
		"info", "debug", "trace",
	];
	match env("LOG_LEVEL") {
		None => Ok(LogLevel::Info),
		Some(value) => LogLevel::from_literal(&value).ok_or_else(|| {
			format!("(Invalid data at LOG_LEVEL: \"Expected one of ({}) but received \"{value}\"\")", LITERALS.join(", "))
		}),
	}
}

/// How long active requests may take to finish after a shutdown signal. Below
/// Docker's default 10 seconds before it kills the container.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// SIGINT and SIGTERM. Needs explicit handlers: the kernel does not apply the
/// default action to PID 1, so in a container they would be ignored.
struct ShutdownSignals {
	interrupt: Signal,
	terminate: Signal,
}

impl ShutdownSignals {
	fn new() -> std::io::Result<ShutdownSignals> {
		Ok(ShutdownSignals {
			interrupt: signal(SignalKind::interrupt())?,
			terminate: signal(SignalKind::terminate())?,
		})
	}

	async fn recv(&mut self) {
		tokio::select! {
			_ = self.interrupt.recv() => {}
			_ = self.terminate.recv() => {}
		}
	}
}

pub async fn run(matches: &Matches) {
	let mut signals = ShutdownSignals::new().unwrap_or_else(|e| bootstrap_failure(&e.to_string()));
	let options = CommonOptions::from_matches(matches);
	let debug = matches.flag("debug");
	let env = |key: &str| std::env::var(key).ok();

	let mut log_level = log_level_from_env(&env).unwrap_or_else(|e| bootstrap_failure(&e));
	let data_proxy_id = crate::constants::data_proxy_id(&env);
	if debug {
		log_level = LogLevel::Debug;
	}

	let logger_options = logger::rotating_options_from_env(log_level, &env).unwrap_or_else(|e| bootstrap_failure(&e));
	let telemetry_config = TelemetryConfig::from_env(&env).unwrap_or_else(|e| bootstrap_failure(&e));
	let (otel_layer, _telemetry_guard) =
		telemetry::tracing_layer(&telemetry_config, &data_proxy_id, super::get_version::VERSION)
			.unwrap_or_else(|e| bootstrap_failure(&e));
	let _logger_guard = logger::init_rotating(&logger_options, otel_layer).unwrap_or_else(|e| bootstrap_failure(&e));

	info!("{}", telemetry_config.message());
	if let Some(port) = telemetry_config.prometheus_port {
		if let Err(e) = telemetry::start_prometheus(port) {
			report_defect(ErrorStyle::Json, &format!("Error: {e}"));
			logger::exit(1);
		}
	}

	// Startup can wait on the network for a long time, so it is interruptible.
	let mut handle = tokio::select! {
		handle = start(matches, &options, debug) => handle,
		_ = signals.recv() => {
			logger::flush();
			return;
		}
	};
	tokio::select! {
		_ = handle.wait() => {}
		_ = signals.recv() => {
			handle.shutdown();
			// A second signal skips the wait.
			tokio::select! {
				_ = tokio::time::timeout(SHUTDOWN_TIMEOUT, handle.wait()) => {}
				_ = signals.recv() => {}
			}
		}
	}
	logger::flush();
}

/// Loads the configuration and starts the modules and the server. Exits the
/// process on failure.
async fn start(matches: &Matches, options: &CommonOptions, debug: bool) -> ProxyServerHandle {
	let Configured {
		config, data_proxy, ..
	} = configure(options, true, ErrorStyle::Json).await;

	for secret in &config.env_secrets {
		logger::add_secret(secret.clone());
	}

	let mut disable_proof = false;
	if debug || matches.flag("disable-proof") {
		disable_proof = true;
		warn!(
			"Data Proxy will run without checking proofs, this is for development and testing only. Do not use in production"
		);
	}

	let port = matches.str("port").unwrap_or_else(crate::constants::server_port);
	let port = crate::js::number::string_to_number(&port);
	if port.fract() != 0.0 || !(0.0..65536.0).contains(&port) {
		report_defect(
			ErrorStyle::Json,
			&format!(
				"RangeError [ERR_SOCKET_BAD_PORT]: options.port should be >= 0 and < 65536. Received type number ({}).",
				crate::js::number::number_to_string(port)
			),
		);
		logger::exit(1);
	}

	let config = Arc::new(config.config);
	let health = SocketHealthRegistry::new();
	let started = match create_modules(&config, &health).await {
		Ok(modules) => {
			let options = ProxyServerOptions {
				port: port as u16,
				disable_proof,
			};
			start_proxy_server(config, Arc::new(data_proxy), modules, options).await
		}
		Err(e) => Err(e),
	};
	match started {
		Ok(handle) => handle,
		Err(e) => {
			report_defect(ErrorStyle::Json, &format!("Error: {e}"));
			logger::exit(1);
		}
	}
}

pub async fn validate(matches: &Matches) {
	if let Err(e) = logger::init_effect_pretty(LogLevel::Info) {
		eprintln!("{e}");
	}
	let options = CommonOptions::from_matches(matches);
	let Configured { has_warnings, .. } = configure(&options, matches.flag("silent"), ErrorStyle::Inspect).await;
	if has_warnings {
		warn!("⚠️ Configuration is valid but has warnings - check the logs above");
	} else {
		info!("✅ SEDA Data Proxy configuration is valid");
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn alternate_paths_follow_the_unescaped_regex() {
		assert_eq!(alternate_config_path("./config.json"), "./config.jsonc");
		assert_eq!(alternate_config_path("./config.jsonc"), "./config.json");
		assert_eq!(alternate_config_path("x_json"), "x.jsonc");
		assert_eq!(alternate_config_path("json"), "json");
		assert_eq!(alternate_config_path("config.yaml"), "config.yaml");
	}

	#[test]
	fn log_level_errors_match_effect() {
		assert_eq!(log_level_from_env(&|_| Some("debug".into())), Ok(LogLevel::Debug));
		assert_eq!(
			log_level_from_env(&|_| Some("verbose".into())).unwrap_err(),
			"(Invalid data at LOG_LEVEL: \"Expected one of (None, All, Fatal, Error, Warning, Info, Debug, Trace, none, all, fatal, error, warning, info, debug, trace) but received \"verbose\"\")"
		);
	}
}
