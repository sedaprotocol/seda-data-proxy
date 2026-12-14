use super::route_config::route_entries;
use crate::js::schema::{self, Schema};

/// `UpstreamModuleRouteSchema`.
pub fn upstream_module_route_schema() -> Schema {
	let mut entries = route_entries();
	entries.extend([
		("upstreamUrl", schema::string()),
		("moduleName", schema::optional_default(schema::string(), "default")),
		("type", schema::optional_default(schema::literal("upstream"), "upstream")),
	]);
	schema::strict_object(entries, None)
}
