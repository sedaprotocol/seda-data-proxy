use super::Fields;
use crate::js::json::Value;
use crate::js::schema::{self, check, integer, min_length, min_value, msg, Schema};

pub const DEFAULT_MULTI_ENDPOINT_PATH: &str = "multi";
pub const DEFAULT_MULTI_MAX_SUB_REQUESTS: f64 = 20.0;
pub const DEFAULT_MULTI_CONCURRENCY: f64 = 5.0;

fn positive_integer(message: &str) -> Schema {
	schema::pipe(schema::number(), vec![integer(None), min_value(1.0, msg(message))])
}

/// `MultiEndpointSchema`.
pub fn multi_endpoint_schema() -> Schema {
	schema::strict_object(
		vec![
			("enable", schema::optional_default(schema::boolean(), false)),
			("path", schema::optional_default(schema::string(), DEFAULT_MULTI_ENDPOINT_PATH)),
			(
				"maxSubRequests",
				schema::optional_default(
					positive_integer("maxSubRequests must be a positive integer"),
					DEFAULT_MULTI_MAX_SUB_REQUESTS,
				),
			),
			(
				"concurrency",
				schema::optional_default(
					positive_integer("concurrency must be a positive integer"),
					DEFAULT_MULTI_CONCURRENCY,
				),
			),
		],
		None,
	)
}

/// `MultiEndpointSubRequestSchema`: one sub-request of a multi endpoint body.
pub fn multi_endpoint_sub_request_schema() -> Schema {
	schema::strict_object(
		vec![
			("path", schema::pipe(schema::string(), vec![min_length(1, msg("path must not be empty"))])),
			("method", schema::optional_default(schema::string(), "GET")),
			(
				"query",
				schema::optional(schema::record(
					schema::string(),
					schema::union(vec![schema::null(), schema::string(), schema::array(schema::string())]),
				)),
			),
			(
				"headers",
				schema::optional_default(
					schema::record(schema::string(), schema::string()),
					Value::object(Default::default()),
				),
			),
			("body", schema::optional(schema::unknown())),
		],
		None,
	)
}

/// `MultiEndpointRequestBodySchema`.
pub fn multi_endpoint_request_body_schema() -> Schema {
	schema::pipe(
		schema::record(
			schema::pipe(schema::string(), vec![min_length(1, msg("id must not be empty"))]),
			multi_endpoint_sub_request_schema(),
		),
		vec![check(
			|entries| entries.as_object().is_some_and(|o| !o.is_empty()),
			msg("request body must contain at least one sub-request"),
		)],
	)
}

#[derive(Clone, Debug, PartialEq)]
pub struct MultiEndpoint {
	pub enable: bool,
	pub path: String,
	pub max_sub_requests: f64,
	pub concurrency: f64,
}

impl MultiEndpoint {
	pub(crate) fn from_value(value: &Value) -> MultiEndpoint {
		let fields = Fields(value);
		MultiEndpoint {
			enable: fields.bool("enable"),
			path: fields.str("path"),
			max_sub_requests: fields.num("maxSubRequests"),
			concurrency: fields.num("concurrency"),
		}
	}
}
