pub mod chainlink_streams;
pub mod dxfeed;
pub mod hydromancer;
pub mod lo_tech;
pub mod module;
pub mod pm_insights;
pub mod pyth_lazer;
pub mod shared;
pub mod ticker_module;
pub mod volmex;

// --- module registry (proxy-server agent) ---

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;

use crate::config::config_parser::{Config, RouteKind};
use crate::services::socket_health::SocketHealthRegistry;
use module::ModuleHandlers;

/// Started module handlers keyed by module name.
pub type ModuleRegistry = HashMap<String, Arc<dyn ModuleHandlers>>;

static SOCKET_HEALTH: Mutex<Option<SocketHealthRegistry>> = Mutex::new(None);

/// The registry the last [`create_modules`] call tracked sockets in.
pub fn modules_socket_health() -> Option<SocketHealthRegistry> {
	SOCKET_HEALTH.lock().clone()
}

/// `Module ${moduleName} not found` for the first module route whose module
/// is not in `modules`.
pub fn verify_route_modules(config: &Config, modules: &ModuleRegistry) -> Result<(), String> {
	for route in &config.routes {
		if matches!(route.kind, RouteKind::Upstream { .. }) {
			continue;
		}
		if !modules.contains_key(&route.base.module_name) {
			return Err(format!("Module {} not found", route.base.module_name));
		}
	}
	Ok(())
}

/// Creates and starts every configured module, in config order, then checks
/// that each module route references a configured module.
pub async fn create_modules(config: &Config, health: &SocketHealthRegistry) -> Result<ModuleRegistry, String> {
	*SOCKET_HEALTH.lock() = Some(health.clone());
	let mut modules = ModuleRegistry::new();
	for module_config in &config.modules {
		let handlers: Arc<dyn ModuleHandlers> = match module_config {
			crate::config::module_config::Module::Binance(config) => ticker_module::binance::create(config, health),
			crate::config::module_config::Module::Bybit(config) => ticker_module::bybit::create(config, health),
			crate::config::module_config::Module::Lighter(config) => ticker_module::lighter::create(config, health),
			crate::config::module_config::Module::Okx(config) => ticker_module::okx::create(config, health),
			crate::config::module_config::Module::Hydromancer(config) => hydromancer::hydromancer::create(config, health),
			crate::config::module_config::Module::DxFeed(config) => dxfeed::dxfeed::create(config, health),
			crate::config::module_config::Module::PythLazer(config) => pyth_lazer::pyth_lazer::create(config, health).await?,
			crate::config::module_config::Module::LoTech(config) => lo_tech::lo_tech::create(config, health),
			crate::config::module_config::Module::Volmex(config) => volmex::volmex::create(config, health),
			crate::config::module_config::Module::ChainlinkStreams(config) => chainlink_streams::chainlink_streams::create(config),
			crate::config::module_config::Module::PmInsights(config) => pm_insights::pm_insights::create(config).await?,
		};
		tracing::debug!(module = module_config.name(), r#type = module_config.type_name(), "Starting module");
		handlers.start().await;
		modules.insert(module_config.name().to_string(), handlers);
	}
	verify_route_modules(config, &modules)?;
	Ok(modules)
}
