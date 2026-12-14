use indexmap::{IndexMap, IndexSet};

use super::Fields;
use crate::constants::DEFAULT_HTTP_METHODS;
use crate::js::json::Value;
use crate::js::schema::{self, msg, not_value, starts_with, transform, Schema};

pub const UNKNOWN_ATTRIBUTE_ERROR: &str = "Unknown attribute";

fn not_options_method() -> Schema {
	schema::pipe(schema::string(), vec![not_value("OPTIONS", msg("OPTIONS method is reserved"))])
}

pub(crate) fn http_method_schema() -> Schema {
	schema::union(vec![not_options_method(), schema::array(not_options_method())])
}

fn default_http_methods() -> Value {
	Value::array(DEFAULT_HTTP_METHODS.iter().map(|m| Value::from(*m)).collect())
}

/// `RouteSchema.entries`, spread into every route schema.
pub fn route_entries() -> Vec<(&'static str, Schema)> {
	vec![
		("baseURL", schema::maybe(schema::string())),
		("path", schema::string()),
		("method", schema::optional_default(http_method_schema(), default_http_methods())),
		("jsonPath", schema::optional(schema::pipe(schema::string(), vec![starts_with("$", None)]))),
		("allowedQueryParams", schema::optional(schema::array(schema::string()))),
		(
			"headers",
			schema::optional_default(
				schema::record(schema::string(), schema::string()),
				Value::object(Default::default()),
			),
		),
		("useLegacyJsonPath", schema::optional_default(schema::boolean(), true)),
		(
			"forwardResponseHeaders",
			schema::pipe(
				schema::optional_default(schema::array(schema::string()), Value::array(Vec::new())),
				// `new Set(methods.map(toLowerCase))`, kept as an array of unique entries.
				vec![transform(|value| {
					let mut set = IndexSet::new();
					for header in value.as_ref().and_then(Value::as_array).into_iter().flatten() {
						if let Some(header) = header.as_str() {
							set.insert(header.to_lowercase());
						}
					}
					Ok(Some(Value::array(set.into_iter().map(Value::from).collect())))
				})],
			),
		),
	]
}

/// `RouteSchema`.
pub fn route_schema() -> Schema {
	schema::strict_object(route_entries(), msg(UNKNOWN_ATTRIBUTE_ERROR))
}

/// A route's `method`: one method or a list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HttpMethod {
	One(String),
	Many(Vec<String>),
}

/// `getHttpMethods(route.method)`.
pub fn get_http_methods(configured: Option<&HttpMethod>) -> Vec<String> {
	match configured {
		None => DEFAULT_HTTP_METHODS.iter().map(|m| m.to_string()).collect(),
		Some(HttpMethod::One(method)) if method.is_empty() => {
			DEFAULT_HTTP_METHODS.iter().map(|m| m.to_string()).collect()
		}
		Some(HttpMethod::One(method)) => vec![method.clone()],
		Some(HttpMethod::Many(methods)) => methods.clone(),
	}
}

/// Fields shared by every route type.
#[derive(Clone, Debug, PartialEq)]
pub struct RouteBase {
	pub base_url: Option<String>,
	pub path: String,
	pub method: HttpMethod,
	pub json_path: Option<String>,
	pub allowed_query_params: Option<Vec<String>>,
	pub headers: IndexMap<String, String>,
	pub use_legacy_json_path: bool,
	/// Lowercased header names.
	pub forward_response_headers: IndexSet<String>,
	pub module_name: String,
}

impl RouteBase {
	pub(crate) fn from_value(value: &Value) -> RouteBase {
		let fields = Fields(value);
		let method = match fields.value("method") {
			Some(Value::String(method)) => HttpMethod::One(method.to_lossy().into_owned()),
			_ => HttpMethod::Many(fields.strs("method")),
		};
		RouteBase {
			base_url: fields.maybe_str("baseURL"),
			path: fields.str("path"),
			method,
			json_path: fields.opt_str("jsonPath"),
			allowed_query_params: fields.opt_strs("allowedQueryParams"),
			headers: fields.str_map("headers"),
			use_legacy_json_path: fields.bool("useLegacyJsonPath"),
			forward_response_headers: fields.strs("forwardResponseHeaders").into_iter().collect(),
			module_name: fields.str("moduleName"),
		}
	}

	pub fn http_methods(&self) -> Vec<String> {
		get_http_methods(Some(&self.method))
	}
}
