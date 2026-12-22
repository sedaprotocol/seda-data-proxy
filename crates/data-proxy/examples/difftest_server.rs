//! Starts the proxy for the differential harness in `difftest/`:
//!
//!     difftest_server <config.jsonc> <port>
//!
//! Reads `SEDA_DATA_PROXY_PRIVATE_KEY` (hex) and runs with proofs disabled,
//! like `bun start run --disable-proof --config <config>`.

use std::sync::Arc;

use data_proxy::config::config_parser::parse_config_from_process_env;
use data_proxy::modules::create_modules;
use data_proxy::proxy_server::{start_proxy_server, ProxyServerOptions};
use data_proxy::services::socket_health::SocketHealthRegistry;
use data_proxy_sdk::{DataProxy, DataProxyOptionsOverride};

#[tokio::main]
async fn main() -> Result<(), String> {
	let mut args = std::env::args().skip(1);
	let config_path = args.next().ok_or("usage: difftest_server <config> <port>")?;
	let port: u16 = args.next().ok_or("missing port")?.parse().map_err(|e| format!("invalid port: {e}"))?;

	let text = std::fs::read_to_string(&config_path).map_err(|e| format!("{config_path}: {e}"))?;
	let raw = data_proxy::js::json5::parse(&text).map_err(|e| format!("Parsing config failed: {e}"))?;
	let (parsed, _, warnings) = parse_config_from_process_env(&raw);
	for warning in warnings {
		eprintln!("warning: {warning}");
	}
	let config = parsed?.config;

	let private_key = std::env::var("SEDA_DATA_PROXY_PRIVATE_KEY").map_err(|_| "SEDA_DATA_PROXY_PRIVATE_KEY is not set")?;
	let private_key = hex::decode(private_key.trim()).map_err(|e| format!("invalid private key: {e}"))?;
	let seda_fast = config.seda_fast.as_ref();
	let data_proxy = DataProxy::new(
		None,
		DataProxyOptionsOverride {
			private_key: Some(private_key),
			fast_max_proof_age_ms: seda_fast.and_then(|fast| fast.max_proof_age_ms),
			fast_allowed_clients: seda_fast.map(|fast| fast.allowed_clients.clone()),
			..Default::default()
		},
	)
	.map_err(|e| e.0)?;

	let modules = create_modules(&config, &SocketHealthRegistry::new()).await?;
	let mut handle = start_proxy_server(
		Arc::new(config),
		Arc::new(data_proxy),
		modules,
		ProxyServerOptions {
			port,
			disable_proof: true,
		},
	)
	.await?;
	eprintln!("difftest server listening on {}", handle.local_addr());
	handle.wait().await;
	Ok(())
}
