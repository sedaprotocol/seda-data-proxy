use super::binance_module_config::{binance_module_config_schema, BinanceModuleConfig};
use super::bybit_module_config::{bybit_module_config_schema, BybitModuleConfig};
use super::chainlink_streams_module_config::{chainlink_streams_module_config_schema, ChainlinkStreamsModuleConfig};
use super::dxfeed_module_config::{dxfeed_module_config_schema, DxFeedModuleConfig};
use super::hydromancer_module_config::{hydromancer_module_config_schema, HydromancerModuleConfig};
use super::lighter_module_config::{lighter_module_config_schema, LighterModuleConfig};
use super::lo_tech_module_config::{lo_tech_module_config_schema, LoTechModuleConfig};
use super::okx_module_config::{okx_module_config_schema, OkxModuleConfig};
use super::pm_insights_module_config::{pm_insights_module_config_schema, PmInsightsModuleConfig};
use super::pyth_lazer_module_config::{pyth_lazer_module_config_schema, PythLazerModuleConfig};
use super::volmex_module_config::{volmex_module_config_schema, VolmexModuleConfig};
use crate::js::json::Value;
use crate::js::schema::{self, Schema};

/// `ModulesSchema`.
pub fn modules_schema() -> Schema {
	schema::optional_default(
		schema::array(schema::variant(
			"type",
			vec![
				pyth_lazer_module_config_schema(),
				chainlink_streams_module_config_schema(),
				dxfeed_module_config_schema(),
				hydromancer_module_config_schema(),
				lo_tech_module_config_schema(),
				volmex_module_config_schema(),
				pm_insights_module_config_schema(),
				binance_module_config_schema(),
				lighter_module_config_schema(),
				okx_module_config_schema(),
				bybit_module_config_schema(),
			],
		)),
		Value::array(Vec::new()),
	)
}

/// A configured module with its secrets resolved from the environment.
#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum Module {
	PythLazer(PythLazerModuleConfig),
	ChainlinkStreams(ChainlinkStreamsModuleConfig),
	DxFeed(DxFeedModuleConfig),
	Hydromancer(HydromancerModuleConfig),
	LoTech(LoTechModuleConfig),
	Volmex(VolmexModuleConfig),
	PmInsights(PmInsightsModuleConfig),
	Binance(BinanceModuleConfig),
	Lighter(LighterModuleConfig),
	Okx(OkxModuleConfig),
	Bybit(BybitModuleConfig),
}

impl Module {
	pub fn name(&self) -> &str {
		match self {
			Module::PythLazer(m) => &m.name,
			Module::ChainlinkStreams(m) => &m.name,
			Module::DxFeed(m) => &m.name,
			Module::Hydromancer(m) => &m.name,
			Module::LoTech(m) => &m.name,
			Module::Volmex(m) => &m.name,
			Module::PmInsights(m) => &m.name,
			Module::Binance(m) => &m.base.name,
			Module::Lighter(m) => &m.base.name,
			Module::Okx(m) => &m.base.name,
			Module::Bybit(m) => &m.base.name,
		}
	}

	/// The config `type` literal.
	pub fn type_name(&self) -> &'static str {
		match self {
			Module::PythLazer(_) => "pyth-lazer",
			Module::ChainlinkStreams(_) => "chainlink-streams",
			Module::DxFeed(_) => "dxfeed",
			Module::Hydromancer(_) => "hydromancer",
			Module::LoTech(_) => "lo-tech",
			Module::Volmex(_) => "volmex",
			Module::PmInsights(_) => "pm-insights",
			Module::Binance(_) => "binance",
			Module::Lighter(_) => "lighter",
			Module::Okx(_) => "okx",
			Module::Bybit(_) => "bybit",
		}
	}
}
