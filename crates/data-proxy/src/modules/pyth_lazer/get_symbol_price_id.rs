use super::errors::FailedToGetSymbolPriceIdError;
use super::pyth_lazer::LazerClient;
use crate::js::json::Value;
use crate::utils::number::is_u32;

/// `getPriceIdBySymbol(symbol, client)`: the `pyth_lazer_id` of the metadata
/// entry whose `symbol` matches exactly.
pub async fn get_price_id_by_symbol(symbol: &str, client: &dyn LazerClient) -> Result<u32, FailedToGetSymbolPriceIdError> {
	let symbols = client.get_symbols(symbol).await.map_err(FailedToGetSymbolPriceIdError::new)?;
	let not_found = || FailedToGetSymbolPriceIdError::new(format!("Symbol not found: {symbol}"));

	let entries = symbols.as_array().ok_or_else(not_found)?;
	if entries.is_empty() {
		return Err(not_found());
	}

	entries
		.iter()
		.find(|entry| entry.get("symbol").and_then(Value::as_str) == Some(symbol))
		.and_then(|entry| entry.get("pyth_lazer_id"))
		.and_then(Value::as_f64)
		.filter(|id| is_u32(*id))
		.map(|id| id as u32)
		.ok_or_else(not_found)
}
