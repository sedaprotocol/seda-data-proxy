use crate::config::dxfeed_module_config::DXFEED_EVENT_TYPES;
use crate::js::json::Value;
use crate::modules::shared::json::spread_object;

/// `DxFeedFullEventData`: the event object with `symbol` and `type` set.
#[derive(Clone, Debug)]
pub struct DxFeedFullEventData {
	pub data: Value,
	pub symbol: String,
	pub event_type: &'static str,
}

/// `extractFullEventDataFromEvent(event)`: `{ ...event, symbol, type }` when
/// the event has a string `eventSymbol` and a known `eventType`.
pub fn extract_full_event_data_from_event(event: &Value) -> Option<DxFeedFullEventData> {
	let Value::Object(object) = event else {
		return None;
	};
	let symbol = object.get("eventSymbol")?;
	let event_type = object.get("eventType")?;
	let Value::String(symbol) = symbol else {
		return None;
	};
	let event_type = DXFEED_EVENT_TYPES.iter().find(|known| event_type.as_str() == Some(**known))?;

	let mut data = spread_object(event);
	data.insert("symbol", Value::String(symbol.clone()));
	data.insert("type", Value::from(*event_type));
	Some(DxFeedFullEventData {
		data: Value::object(data),
		symbol: symbol.to_lossy().into_owned(),
		event_type,
	})
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::js::json::{parse, stringify};

	fn extract(raw: &str) -> Option<String> {
		extract_full_event_data_from_event(&parse(raw).unwrap()).map(|event| stringify(&event.data))
	}

	#[test]
	fn spreads_the_event_and_appends_symbol_and_type() {
		assert_eq!(
			extract(r#"{"eventType":"Quote","eventSymbol":"AAPL","bidPrice":1.5}"#).unwrap(),
			r#"{"eventType":"Quote","eventSymbol":"AAPL","bidPrice":1.5,"symbol":"AAPL","type":"Quote"}"#
		);
	}

	#[test]
	fn existing_symbol_and_type_keys_keep_their_position() {
		assert_eq!(
			extract(r#"{"type":"x","eventType":"Trade","symbol":"y","eventSymbol":"MSFT"}"#).unwrap(),
			r#"{"type":"Trade","eventType":"Trade","symbol":"MSFT","eventSymbol":"MSFT"}"#
		);
	}

	#[test]
	fn rejects_events_without_a_string_symbol_or_known_type() {
		assert!(extract(r#"{"eventType":"Quote"}"#).is_none());
		assert!(extract(r#"{"eventSymbol":"AAPL"}"#).is_none());
		assert!(extract(r#"{"eventType":"Quote","eventSymbol":1}"#).is_none());
		assert!(extract(r#"{"eventType":"Candle","eventSymbol":"AAPL"}"#).is_none());
		assert!(extract(r#"{"eventType":null,"eventSymbol":"AAPL"}"#).is_none());
		assert!(extract(r#"["Quote","AAPL"]"#).is_none());
		assert!(extract("null").is_none());
		assert!(extract("1").is_none());
	}

	#[test]
	fn accepts_every_configured_event_type() {
		for event_type in DXFEED_EVENT_TYPES {
			let raw = format!(r#"{{"eventType":"{event_type}","eventSymbol":"S"}}"#);
			let event = extract_full_event_data_from_event(&parse(&raw).unwrap()).unwrap();
			assert_eq!(event.event_type, event_type);
			assert_eq!(event.symbol, "S");
		}
	}
}
