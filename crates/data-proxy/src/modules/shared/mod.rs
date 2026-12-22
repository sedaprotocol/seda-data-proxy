pub mod freshness_cache;
pub mod inbound_control;
pub mod json;
pub mod price_cache;
pub mod sharded_venue_ws;
pub mod tick_metrics;
pub mod venue_ws;
pub mod ws_transport;

#[cfg(test)]
pub mod fake_websocket;

use std::sync::OnceLock;

/// `Clock.currentTimeMillis`: whole epoch milliseconds that follow tokio's
/// clock, so `tokio::time::pause`/`advance` play the role of `TestClock`.
pub fn now_millis() -> f64 {
	static ANCHOR: OnceLock<(std::time::Instant, f64)> = OnceLock::new();
	let (anchor, epoch) = *ANCHOR.get_or_init(|| (std::time::Instant::now(), crate::services::socket_health::now_millis()));
	let now = tokio::time::Instant::now().into_std();
	let offset = match now.checked_duration_since(anchor) {
		Some(ahead) => ahead.as_secs_f64() * 1000.0,
		None => -(anchor.duration_since(now).as_secs_f64() * 1000.0),
	};
	(epoch + offset).floor()
}
