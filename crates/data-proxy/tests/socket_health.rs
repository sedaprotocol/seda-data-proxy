//! Port of `services/socket-health.test.ts`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use data_proxy::services::socket_health::{SocketHealthRegistry, StaleSocket, WS_DISCONNECT_GRACE_MS};

const MODULE: &str = "binance-main";
const VENUE: &str = "binance";
const GRACE: f64 = WS_DISCONNECT_GRACE_MS;

#[derive(Clone)]
struct Pinned(Arc<AtomicU64>);

impl Pinned {
	fn new() -> Self {
		Pinned(Arc::new(AtomicU64::new(0f64.to_bits())))
	}

	fn now(&self) -> f64 {
		f64::from_bits(self.0.load(Ordering::SeqCst))
	}

	fn set(&self, next: f64) {
		self.0.store(next.to_bits(), Ordering::SeqCst);
	}

	fn clock(&self) -> Arc<dyn Fn() -> f64 + Send + Sync> {
		let time = self.clone();
		Arc::new(move || time.now())
	}
}

fn stale(disconnected_for_ms: f64) -> StaleSocket {
	StaleSocket {
		module: MODULE.into(),
		venue: VENUE.into(),
		disconnected_for_ms,
	}
}

#[test]
fn stays_healthy_through_a_disconnect_shorter_than_the_grace() {
	let registry = SocketHealthRegistry::new();
	let time = Pinned::new();
	let watch = registry.track(MODULE, VENUE, time.clock());
	watch.connected();
	time.set(10_000.0);
	watch.disconnected();

	assert_eq!(registry.stale_sockets(time.now() + GRACE - 1.0, GRACE), vec![]);
}

#[test]
fn is_unhealthy_once_the_disconnect_reaches_the_grace() {
	let registry = SocketHealthRegistry::new();
	let time = Pinned::new();
	let watch = registry.track(MODULE, VENUE, time.clock());
	watch.connected();
	time.set(10_000.0);
	watch.disconnected();

	assert_eq!(registry.stale_sockets(time.now() + GRACE, GRACE), vec![stale(GRACE)]);
}

#[test]
fn clears_the_clock_when_the_socket_reconnects() {
	let registry = SocketHealthRegistry::new();
	let time = Pinned::new();
	let watch = registry.track(MODULE, VENUE, time.clock());

	assert_eq!(registry.stale_sockets(GRACE, GRACE).len(), 1);

	watch.connected();

	assert_eq!(registry.stale_sockets(GRACE * 10.0, GRACE), vec![]);
}

#[test]
fn does_not_restart_the_grace_when_close_fires_again_while_already_down() {
	let registry = SocketHealthRegistry::new();
	let time = Pinned::new();
	let watch = registry.track(MODULE, VENUE, time.clock());
	time.set(5_000.0);
	watch.disconnected();
	time.set(20_000.0);
	watch.disconnected();

	assert_eq!(registry.stale_sockets(GRACE, GRACE), vec![stale(GRACE)]);
}

#[test]
fn treats_a_socket_that_never_opens_as_stale_after_the_grace() {
	let registry = SocketHealthRegistry::new();
	registry.track(MODULE, VENUE, Pinned::new().clock());

	assert_eq!(registry.stale_sockets(GRACE - 1.0, GRACE), vec![]);
	assert_eq!(registry.stale_sockets(GRACE, GRACE), vec![stale(GRACE)]);
}

#[test]
fn reports_a_stale_episode_once() {
	let registry = SocketHealthRegistry::new();
	let time = Pinned::new();
	let watch = registry.track(MODULE, VENUE, time.clock());

	assert_eq!(registry.read(GRACE, GRACE).newly_stale.len(), 1);
	assert_eq!(registry.read(GRACE + 5_000.0, GRACE).newly_stale, vec![]);

	watch.connected();
	time.set(GRACE);
	watch.disconnected();

	assert_eq!(registry.read(GRACE * 2.0, GRACE).newly_stale.len(), 1);
}
