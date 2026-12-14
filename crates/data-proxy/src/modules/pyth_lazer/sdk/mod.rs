//! The parts of `@pythnetwork/pyth-lazer-sdk` 6.2.4 the module uses, as it
//! runs in the proxy: "browser mode" (the token goes into the stream URL as
//! `?ACCESS_TOKEN=`), JSON messages only, no SDK logger (internal logs are
//! debug level here).

pub mod client;
pub mod resilient_websocket;
pub mod transport;
pub mod url_util;
pub mod websocket_pool;

use crate::js::json::Value;
use crate::js::number::number_to_string;

/// `String(value)` / `${value}` for a JSON value; `None` is `undefined`.
pub fn js_string(value: Option<&Value>) -> String {
	match value {
		None => "undefined".to_string(),
		Some(Value::Null) => "null".to_string(),
		Some(Value::Bool(b)) => b.to_string(),
		Some(Value::Number(n)) => number_to_string(*n),
		Some(Value::String(s)) => s.to_lossy().into_owned(),
		Some(Value::Array(items)) => items
			.iter()
			.map(|item| match item {
				Value::Null => String::new(),
				other => js_string(Some(other)),
			})
			.collect::<Vec<_>>()
			.join(","),
		Some(Value::Object(_)) => "[object Object]".to_string(),
	}
}
