//! `getRpcChainId`: reads `result.node_info.network` from the RPC `/status`.

use crate::js::json::{self, Value};
use crate::services::http_client::{self, RequestInit};

fn read_property<'a>(value: Option<&'a Value>, key: &str) -> Result<Option<&'a Value>, String> {
	match value {
		None => Err(format!("TypeError: Cannot read properties of undefined (reading '{key}')")),
		Some(Value::Null) => Err(format!("TypeError: Cannot read properties of null (reading '{key}')")),
		Some(value) => Ok(value.get(key)),
	}
}

async fn fetch_chain_id(rpc: &str) -> Result<Option<Value>, String> {
	let url = url::Url::parse(rpc)
		.and_then(|base| base.join("/status"))
		.map_err(|_| "TypeError: Invalid URL".to_string())?;
	let response = http_client::request(
		url.as_str(),
		RequestInit {
			method: "GET".into(),
			..Default::default()
		},
	)
	.await
	.map_err(|error| error.error)?;
	let text = response.text().await?;
	let data = json::parse(&text).map_err(|error| error.to_string())?;
	let result = read_property(Some(&data), "result")?;
	let node_info = read_property(result, "node_info")?;
	Ok(read_property(node_info, "network")?.cloned())
}

/// The network (`None` when the field is absent); errors carry the
/// stringified JS error and are logged like TS.
pub async fn get_rpc_chain_id(rpc: &str) -> Result<Option<Value>, String> {
	let result = fetch_chain_id(rpc).await;
	if let Err(error) = &result {
		tracing::error!("Error while getting RPC chain id: {error}");
	}
	result
}

#[cfg(test)]
mod tests {
	use super::*;

	#[tokio::test]
	async fn invalid_rpc_url_fails_like_new_url() {
		assert_eq!(get_rpc_chain_id("").await.unwrap_err(), "TypeError: Invalid URL");
	}

	#[test]
	fn property_reads_mirror_js_errors() {
		let data = json::parse(r#"{"result":null}"#).unwrap();
		let result = read_property(Some(&data), "result").unwrap();
		assert_eq!(
			read_property(result, "node_info").unwrap_err(),
			"TypeError: Cannot read properties of null (reading 'node_info')"
		);
		assert_eq!(
			read_property(None, "network").unwrap_err(),
			"TypeError: Cannot read properties of undefined (reading 'network')"
		);
	}
}
