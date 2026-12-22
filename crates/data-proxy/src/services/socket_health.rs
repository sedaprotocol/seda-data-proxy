use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;

/// A socket must stay disconnected this long before `/health` reports it.
pub const WS_DISCONNECT_GRACE_MS: f64 = 30_000.0;

#[derive(Clone, Debug, PartialEq)]
pub struct StaleSocket {
	pub module: String,
	pub venue: String,
	pub disconnected_for_ms: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SocketHealthReport {
	pub stale: Vec<StaleSocket>,
	/// Stale sockets whose current disconnect has not been reported yet.
	pub newly_stale: Vec<StaleSocket>,
}

#[derive(Debug)]
struct SocketSlot {
	module: String,
	venue: String,
	disconnected_since: Option<f64>,
	/// `disconnected_since` value already included in `newly_stale`.
	announced_since: Option<f64>,
}

type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;

/// Handle returned by [`SocketHealthRegistry::track`].
#[derive(Clone)]
pub struct SocketWatch {
	slot: Arc<Mutex<SocketSlot>>,
	now: Clock,
}

impl SocketWatch {
	pub fn connected(&self) {
		let mut slot = self.slot.lock();
		slot.disconnected_since = None;
		slot.announced_since = None;
	}

	/// A second close while already down does not restart the grace.
	pub fn disconnected(&self) {
		let mut slot = self.slot.lock();
		if slot.disconnected_since.is_some() {
			return;
		}
		slot.disconnected_since = Some((self.now)());
	}
}

/// Read-time view of module sockets. `track` starts the clock immediately, so
/// a socket that never opens is stale after the grace.
#[derive(Default, Clone)]
pub struct SocketHealthRegistry {
	// Insertion order matters for reporting, like a JS Map.
	slots: Arc<Mutex<(HashMap<String, Arc<Mutex<SocketSlot>>>, Vec<String>)>>,
}

impl SocketHealthRegistry {
	pub fn new() -> Self {
		Self::default()
	}

	pub fn track(&self, module: &str, venue: &str, now: Clock) -> SocketWatch {
		let key = format!("{module}\0{venue}");
		let mut guard = self.slots.lock();
		let (map, order) = &mut *guard;
		let slot = map
			.entry(key.clone())
			.or_insert_with(|| {
				order.push(key.clone());
				Arc::new(Mutex::new(SocketSlot {
					module: module.to_string(),
					venue: venue.to_string(),
					disconnected_since: Some(now()),
					announced_since: None,
				}))
			})
			.clone();
		SocketWatch { slot, now }
	}

	/// `trackModuleSocket`: binds the watch to the wall clock.
	pub fn track_module_socket(&self, module: &str, venue: &str) -> SocketWatch {
		self.track(module, venue, Arc::new(crate::services::socket_health::now_millis))
	}

	/// Sockets down for at least the grace. Does not mark them reported.
	pub fn stale_sockets(&self, now: f64, grace_ms: f64) -> Vec<StaleSocket> {
		self.collect(now, grace_ms, false).stale
	}

	/// Same as `stale_sockets`, and marks each new episode so a probe logs it once.
	pub fn read(&self, now: f64, grace_ms: f64) -> SocketHealthReport {
		self.collect(now, grace_ms, true)
	}

	fn collect(&self, now: f64, grace_ms: f64, announce: bool) -> SocketHealthReport {
		let guard = self.slots.lock();
		let (map, order) = &*guard;
		let mut report = SocketHealthReport::default();
		for key in order {
			let mut slot = map[key].lock();
			let Some(since) = slot.disconnected_since else {
				continue;
			};
			let disconnected_for_ms = now - since;
			if disconnected_for_ms < grace_ms {
				continue;
			}
			let stale = StaleSocket {
				module: slot.module.clone(),
				venue: slot.venue.clone(),
				disconnected_for_ms,
			};
			report.stale.push(stale.clone());
			if slot.announced_since == slot.disconnected_since {
				continue;
			}
			if announce {
				slot.announced_since = slot.disconnected_since;
			}
			report.newly_stale.push(stale);
		}
		report
	}
}

/// `Date.now()` as f64 milliseconds.
pub fn now_millis() -> f64 {
	std::time::SystemTime::now()
		.duration_since(std::time::UNIX_EPOCH)
		.map(|d| d.as_millis() as f64)
		.unwrap_or(0.0)
}
