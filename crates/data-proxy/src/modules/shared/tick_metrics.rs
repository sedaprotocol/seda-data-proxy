//! Always-on ingest metrics, updated straight from the WebSocket tick path.
//!
//! `ws_tick_messages` counts cache writes. `ws_tick_handle_duration_ms` is the
//! wall time of one inbound callback. Histogram buckets are configured by the
//! exporter: `[0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1, 2, 5, 10, 25, 50, 100]`.

use std::sync::{Arc, OnceLock};

use ahash::HashMap;
use metrics::{Counter, Histogram};
use parking_lot::Mutex;

pub const TICK_HANDLE_DURATION_BUCKETS: [f64; 13] = [0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 25.0, 50.0, 100.0];

fn describe() {
	static DESCRIBED: OnceLock<()> = OnceLock::new();
	DESCRIBED.get_or_init(|| {
		metrics::describe_counter!(
			"ws_tick_messages",
			"Inbound WebSocket market-data updates written to the price cache"
		);
		metrics::describe_histogram!(
			"ws_tick_handle_duration_ms",
			"Duration in ms of applying one inbound WebSocket tick callback"
		);
	});
}

/// Metric handles for one `(venue, module)` pair, resolved once.
#[derive(Clone)]
pub struct TickMetrics {
	messages: Counter,
	duration_ms: Histogram,
}

impl TickMetrics {
	pub fn new(venue: &str, module_name: &str) -> Self {
		describe();
		let labels = [("venue", venue.to_string()), ("module", module_name.to_string())];
		TickMetrics {
			messages: metrics::counter!("ws_tick_messages", &labels),
			duration_ms: metrics::histogram!("ws_tick_handle_duration_ms", &labels),
		}
	}

	#[inline]
	pub fn record(&self, duration_ms: f64, applied: u64) {
		if applied == 0 {
			return;
		}
		self.messages.increment(applied);
		self.duration_ms.record(duration_ms);
	}
}

/// `recordTickHandle(venue, moduleName, durationMs, applied)`, for callers
/// that do not keep a [`TickMetrics`] around.
pub fn record_tick_handle(venue: &str, module_name: &str, duration_ms: f64, applied: u64) {
	if applied == 0 {
		return;
	}
	static HANDLES: OnceLock<Mutex<HashMap<(String, String), Arc<TickMetrics>>>> = OnceLock::new();
	let handles = HANDLES.get_or_init(Default::default);
	let metrics = {
		let mut handles = handles.lock();
		match handles.get(&(venue.to_string(), module_name.to_string())) {
			Some(metrics) => metrics.clone(),
			None => {
				let metrics = Arc::new(TickMetrics::new(venue, module_name));
				handles.insert((venue.to_string(), module_name.to_string()), metrics.clone());
				metrics
			}
		}
	};
	metrics.record(duration_ms, applied);
}
