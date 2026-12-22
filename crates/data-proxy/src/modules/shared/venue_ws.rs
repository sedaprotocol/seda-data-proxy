use std::collections::{HashSet, VecDeque};
use std::fmt::Debug;
use std::future::Future;
use std::hash::{BuildHasherDefault, Hash};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};

use indexmap::IndexSet;
use metrics::{Counter, Gauge};
use parking_lot::Mutex;
use tokio::sync::{oneshot, Notify, OwnedSemaphorePermit, Semaphore};
use tokio::task::AbortHandle;

use super::inbound_control::{fork_inbound_control, InboundControl};
use super::now_millis;
use super::price_cache::PriceCache;
use super::tick_metrics::TickMetrics;
use super::ws_transport::{WsEvents, WsSocket, WsTransport, CLOSED, OPEN};
use crate::js::duration::Duration;
use crate::js::json::Value;
use crate::services::socket_health::{SocketHealthRegistry, SocketWatch};

/// Handle to the tasks a `start()` spawned. Aborting it stops them, like
/// interrupting the fiber `start()` returns.
#[derive(Clone, Default)]
pub struct StartHandle {
	tasks: Arc<Mutex<Vec<AbortHandle>>>,
	children: Arc<Mutex<Vec<StartHandle>>>,
}

impl StartHandle {
	pub fn push_task(&self, task: AbortHandle) {
		self.tasks.lock().push(task);
	}

	pub fn push_child(&self, child: StartHandle) {
		self.children.lock().push(child);
	}

	pub fn abort(&self) {
		for task in self.tasks.lock().drain(..) {
			task.abort();
		}
		for child in self.children.lock().drain(..) {
			child.abort();
		}
	}
}

pub trait VenueWs<K>: Send + Sync {
	/// Spawns the WS tasks (once). The connect loop owns reconnect with backoff
	/// and resubscribes on each open.
	fn start(&self) -> StartHandle;
	/// Adds the keys to the desired set and enqueues subscribe frame(s) for the new ones. Idempotent.
	fn subscribe(&self, keys: &[K]);
	/// Removes the keys from the desired set and enqueues unsubscribe frame(s) for the removed ones. Idempotent.
	fn unsubscribe(&self, keys: &[K]);
	/// True while the socket is disconnected, errored, or has a pending send failure.
	fn has_error(&self) -> bool;
	/// Whether health is tracked per key (`"keyHasError" in ws`), for clients
	/// that spread keys over several sockets.
	fn tracks_key_health(&self) -> bool {
		false
	}
	/// Health of the socket carrying `key`.
	fn key_has_error(&self, _key: &K) -> bool {
		self.has_error()
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InboundFrameAction {
	Write,
	/// Drops the frame.
	Ignore,
	/// Clears the cached value and subscribes again for a snapshot.
	Resubscribe,
	/// Clears the cached value and asks `seed.restart` for a fresh snapshot
	/// without changing the socket subscription.
	Reseed,
}

impl InboundFrameAction {
	pub fn as_str(self) -> &'static str {
		match self {
			InboundFrameAction::Write => "write",
			InboundFrameAction::Ignore => "ignore",
			InboundFrameAction::Resubscribe => "resubscribe",
			InboundFrameAction::Reseed => "reseed",
		}
	}
}

#[derive(Clone, Debug)]
pub struct ParsedTickersFrame<K, F> {
	pub key: K,
	pub frame: F,
	/// Omitted means write.
	pub action: Option<InboundFrameAction>,
}

impl<K, F> ParsedTickersFrame<K, F> {
	pub fn write(key: K, frame: F) -> Self {
		ParsedTickersFrame { key, frame, action: None }
	}

	pub fn with_action(key: K, frame: F, action: InboundFrameAction) -> Self {
		ParsedTickersFrame {
			key,
			frame,
			action: Some(action),
		}
	}
}

pub type ParsedTickerFrames<K, F> = Vec<ParsedTickersFrame<K, F>>;

/// The `code` of a venue error frame: a number, a string, or `null`.
#[derive(Clone, Debug, PartialEq)]
pub enum ErrorCode {
	Null,
	Number(f64),
	String(String),
}

impl ErrorCode {
	pub fn to_value(&self) -> Value {
		match self {
			ErrorCode::Null => Value::Null,
			ErrorCode::Number(n) => Value::Number(*n),
			ErrorCode::String(s) => Value::from(s.as_str()),
		}
	}
}

#[derive(Clone, Debug)]
pub enum VenueParsedInbound<K, F> {
	Ping,
	Pong,
	Error { code: ErrorCode, message: Option<String> },
	Tickers(ParsedTickerFrames<K, F>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct VenueWsConfig {
	pub name: String,
	pub ws_url: String,
	pub max_messages: f64,
	pub max_messages_window: Duration,
	/// Optional short-window cap so a reconnect does not send every
	/// subscribe at once. Needs `max_burst_window`.
	pub max_burst: Option<f64>,
	pub max_burst_window: Option<Duration>,
	pub reconnect_max_backoff: Duration,
	pub reconnect_stable_threshold: Duration,
}

impl VenueWsConfig {
	pub fn from_ticker_base(base: &crate::config::ticker_module_config::TickerModuleBase) -> Self {
		VenueWsConfig {
			name: base.name.clone(),
			ws_url: base.ws_url.clone(),
			max_messages: base.max_messages,
			max_messages_window: base.max_messages_window,
			max_burst: base.max_burst,
			max_burst_window: base.max_burst_window,
			reconnect_max_backoff: base.reconnect_max_backoff,
			reconnect_stable_threshold: base.reconnect_stable_threshold,
		}
	}
}

/// `makeGate(permits, window)`: at most `permits` passes in any rolling
/// `window`. Each pass holds a permit until one window after it ran. Waiters
/// are served in order (tokio's semaphore is fair).
struct Gate {
	semaphore: Arc<Semaphore>,
	window: std::time::Duration,
}

impl Gate {
	fn new(permits: f64, window: Duration) -> Self {
		Gate {
			semaphore: Arc::new(Semaphore::new(permits_of(permits))),
			window: window.to_std(),
		}
	}

	async fn take(&self) -> HeldPermit {
		let permit = self.semaphore.clone().acquire_owned().await.expect("gate semaphore is never closed");
		HeldPermit {
			permit: Some(permit),
			window: self.window,
		}
	}

	fn try_take(&self) -> Option<HeldPermit> {
		let permit = self.semaphore.clone().try_acquire_owned().ok()?;
		Some(HeldPermit {
			permit: Some(permit),
			window: self.window,
		})
	}
}

/// A taken permit. Dropping it hands the permit back one window later, on
/// every path (sent, skipped, failed or cancelled), like the TS
/// `Effect.ensuring(releaseAfterWindow)`.
struct HeldPermit {
	permit: Option<OwnedSemaphorePermit>,
	window: std::time::Duration,
}

impl Drop for HeldPermit {
	fn drop(&mut self) {
		let Some(permit) = self.permit.take() else {
			return;
		};
		if let Ok(runtime) = tokio::runtime::Handle::try_current() {
			let window = self.window;
			runtime.spawn(async move {
				tokio::time::sleep(window).await;
				drop(permit);
			});
		}
	}
}

/// `Semaphore` permits for a validated `>= 1` limit.
fn permits_of(limit: f64) -> usize {
	(limit.floor() as usize).clamp(1, Semaphore::MAX_PERMITS)
}

/// The passes of one gated send: the message permit, plus the burst permit
/// when a burst limit is configured. Dropping it releases both after their
/// windows.
pub struct GatePass {
	_burst: Option<HeldPermit>,
	_messages: HeldPermit,
}

pub type PendingPass = Pin<Box<dyn Future<Output = GatePass> + Send>>;

/// `makeSendGate(config)`: the venue's message limit, plus the burst limit
/// when both `max_burst` and `max_burst_window` are set. The message permit
/// is taken first, then the burst permit (`messages(burst(effect))`).
pub struct SendGate {
	messages: Gate,
	burst: Option<Gate>,
}

impl SendGate {
	pub fn new(config: &VenueWsConfig) -> Arc<Self> {
		let burst = match (config.max_burst, config.max_burst_window) {
			(Some(max_burst), Some(window)) => Some(Gate::new(max_burst, window)),
			_ => None,
		};
		Arc::new(SendGate {
			messages: Gate::new(config.max_messages, config.max_messages_window),
			burst,
		})
	}

	/// Waits for a pass.
	pub async fn pass(&self) -> GatePass {
		let messages = self.messages.take().await;
		let burst = match &self.burst {
			Some(burst) => Some(burst.take().await),
			None => None,
		};
		GatePass {
			_burst: burst,
			_messages: messages,
		}
	}

	/// A pass right now when both permits are free (a forked fiber runs
	/// synchronously until it has to wait), else a future that waits for the
	/// rest while holding what it already took.
	pub fn pass_now_or_later(self: &Arc<Self>) -> Result<GatePass, PendingPass> {
		let Some(messages) = self.messages.try_take() else {
			let gate = self.clone();
			return Err(Box::pin(async move { gate.pass().await }));
		};
		let Some(burst_gate) = &self.burst else {
			return Ok(GatePass {
				_burst: None,
				_messages: messages,
			});
		};
		match burst_gate.try_take() {
			Some(burst) => Ok(GatePass {
				_burst: Some(burst),
				_messages: messages,
			}),
			None => {
				let gate = self.clone();
				Err(Box::pin(async move {
					let burst = gate.burst.as_ref().expect("burst gate").take().await;
					GatePass {
						_burst: Some(burst),
						_messages: messages,
					}
				}))
			}
		}
	}
}

/// Delay between reconnect attempts (`Effect.retry` schedule).
#[derive(Clone, Debug, PartialEq)]
pub enum ReconnectSchedule {
	/// `Schedule.exponential(1s).pipe(Schedule.either(Schedule.spaced(max)),
	/// Schedule.resetAfter(stable))`: `min(1s * 2^n, max)`, with `n` reset once
	/// `stable` has elapsed since the first failure of the current run.
	Default { max_backoff: Duration, stable_threshold: Duration },
	/// `Schedule.spaced(d)`.
	Spaced(Duration),
}

impl ReconnectSchedule {
	/// `defaultReconnectSchedule(config)`.
	pub fn default_for(config: &VenueWsConfig) -> Self {
		ReconnectSchedule::Default {
			max_backoff: config.reconnect_max_backoff,
			stable_threshold: config.reconnect_stable_threshold,
		}
	}

	pub fn driver(&self) -> ScheduleDriver {
		ScheduleDriver {
			schedule: self.clone(),
			attempt: 0,
			started_at: None,
		}
	}
}

pub struct ScheduleDriver {
	schedule: ReconnectSchedule,
	attempt: i32,
	started_at: Option<f64>,
}

impl ScheduleDriver {
	/// The delay before the next attempt, for a failure observed at `now` (ms).
	pub fn next_delay(&mut self, now: f64) -> std::time::Duration {
		match &self.schedule {
			ReconnectSchedule::Spaced(delay) => delay.to_std(),
			ReconnectSchedule::Default {
				max_backoff,
				stable_threshold,
			} => {
				let elapsed = match self.started_at {
					None => {
						self.started_at = Some(now);
						0.0
					}
					Some(started_at) => now - started_at,
				};
				if elapsed >= stable_threshold.to_millis() {
					self.attempt = 0;
					self.started_at = Some(now);
				}
				let exponential = 1000.0 * 2f64.powi(self.attempt);
				self.attempt = self.attempt.saturating_add(1);
				Duration::millis(exponential.min(max_backoff.to_millis())).to_std()
			}
		}
	}
}

pub struct Keepalive {
	pub interval: Duration,
	pub ping_frame: String,
	/// When set, an inbound ping is answered immediately with this frame.
	pub pong_frame: Option<String>,
}

/// Snapshot source for venues whose socket does not send one. `start` runs for
/// newly subscribed keys and for every desired key on reconnect. `stop` runs
/// for removed keys and for every desired key when the socket closes after it
/// has opened. `restart` runs on `reseed`.
pub trait Seed<K>: Send + Sync {
	fn start(&self, keys: &[K]);
	fn stop(&self, keys: &[K]);
	fn restart(&self, keys: &[K]);
}

pub type BuildFrames<K> = Box<dyn Fn(&[K]) -> Vec<String> + Send + Sync>;
pub type ParseInbound<K, F> = Box<dyn Fn(&str) -> Option<VenueParsedInbound<K, F>> + Send + Sync>;

pub struct CreateVenueWsParams<K, F> {
	pub venue: String,
	pub config: VenueWsConfig,
	pub cache: Arc<PriceCache<K, F>>,
	pub health: SocketHealthRegistry,
	pub reconnect_schedule: Option<ReconnectSchedule>,
	pub keepalive: Option<Keepalive>,
	pub build_subscribe_frame: BuildFrames<K>,
	pub build_unsubscribe_frame: BuildFrames<K>,
	pub parse_inbound_frame: ParseInbound<K, F>,
	pub seed: Option<Arc<dyn Seed<K>>>,
	pub transport: Arc<dyn WsTransport>,
	/// Error codes that mean the venue dropped a frame for being over its rate
	/// limit. After one, desired keys the venue has not answered are subscribed
	/// again. `None` never retries.
	pub is_rate_limited: Option<fn(&ErrorCode) -> bool>,
	/// Whether the client is created inside the module's `start()` (Binance
	/// shards). Its socket listeners then log with that scope's `_name`
	/// annotation; a client created at init logs them without it.
	pub created_in_start: bool,
}

/// Which fiber a log comes from, for its `_name` annotation.
#[derive(Clone, Copy)]
enum LogFrom {
	Start,
	Listener,
}

struct Outbound {
	frame: String,
	kind: &'static str,
	/// Socket generation the frame was queued for. A frame left over from an
	/// earlier socket is dropped; `handle_open` queues the desired keys again.
	generation: u64,
}

struct State<K> {
	desired: IndexSet<K, BuildHasherDefault<ahash::AHasher>>,
	/// Desired keys with an inbound frame since their last subscribe on this
	/// socket. Only kept when `is_rate_limited` is set.
	answered: HashSet<K, BuildHasherDefault<ahash::AHasher>>,
	current: Option<Arc<dyn WsSocket>>,
	/// A close before the first open must not cancel a seed that subscribe
	/// already started; there is no reconnect yet to start it again.
	opened: bool,
	/// Bumped on every open and close so queued frames know their socket.
	generation: u64,
}

struct WsMetrics {
	active_subscriptions: Gauge,
	connection_attempts: Counter,
	messages_sent: Mutex<Vec<(&'static str, Counter)>>,
}

struct ErrorFrame {
	code: ErrorCode,
	message: Option<String>,
}

struct Inner<K, F> {
	venue: String,
	name: String,
	ws_url: String,
	/// Every outbound frame passes the gate, pings and pongs included, since
	/// the venue counts them all. It outlives reconnects, as the venue's count does.
	gate: Arc<SendGate>,
	cache: Arc<PriceCache<K, F>>,
	reconnect_schedule: ReconnectSchedule,
	keepalive: Option<Keepalive>,
	build_subscribe_frame: BuildFrames<K>,
	build_unsubscribe_frame: BuildFrames<K>,
	parse_inbound_frame: ParseInbound<K, F>,
	seed: Option<Arc<dyn Seed<K>>>,
	transport: Arc<dyn WsTransport>,
	is_rate_limited: Option<fn(&ErrorCode) -> bool>,
	/// How long the venue counts a message, so how long to wait before a retry.
	retry_delay: std::time::Duration,
	rate_limited: Notify,
	socket_watch: SocketWatch,
	created_in_start: bool,
	state: Mutex<State<K>>,
	unhealthy: AtomicBool,
	outbound: Mutex<VecDeque<Outbound>>,
	outbound_ready: Notify,
	/// The send loop holds a frame it took off the queue. Set under the
	/// `outbound` lock.
	sending: AtomicBool,
	metrics: OnceLock<WsMetrics>,
	tick_metrics: OnceLock<TickMetrics>,
	inbound_control: OnceLock<InboundControl<ErrorFrame>>,
	started: OnceLock<StartHandle>,
}

/// `createVenueWS(params)`.
pub struct VenueWsClient<K, F> {
	inner: Arc<Inner<K, F>>,
}

pub fn create_venue_ws<K, F>(params: CreateVenueWsParams<K, F>) -> Arc<VenueWsClient<K, F>>
where
	K: Eq + Hash + Clone + Debug + Send + Sync + 'static,
	F: Clone + Send + Sync + 'static,
{
	let reconnect_schedule = params
		.reconnect_schedule
		.unwrap_or_else(|| ReconnectSchedule::default_for(&params.config));
	let socket_watch = params.health.track_module_socket(&params.config.name, &params.venue);
	Arc::new(VenueWsClient {
		inner: Arc::new(Inner {
			gate: SendGate::new(&params.config),
			is_rate_limited: params.is_rate_limited,
			retry_delay: params.config.max_messages_window.to_std(),
			rate_limited: Notify::new(),
			venue: params.venue,
			name: params.config.name,
			ws_url: params.config.ws_url,
			cache: params.cache,
			reconnect_schedule,
			keepalive: params.keepalive,
			build_subscribe_frame: params.build_subscribe_frame,
			build_unsubscribe_frame: params.build_unsubscribe_frame,
			parse_inbound_frame: params.parse_inbound_frame,
			seed: params.seed,
			transport: params.transport,
			socket_watch,
			created_in_start: params.created_in_start,
			state: Mutex::new(State {
				desired: IndexSet::default(),
				answered: HashSet::default(),
				current: None,
				opened: false,
				generation: 0,
			}),
			unhealthy: AtomicBool::new(false),
			outbound: Mutex::new(VecDeque::new()),
			outbound_ready: Notify::new(),
			sending: AtomicBool::new(false),
			metrics: OnceLock::new(),
			tick_metrics: OnceLock::new(),
			inbound_control: OnceLock::new(),
			started: OnceLock::new(),
		}),
	})
}

impl<K, F> Inner<K, F>
where
	K: Eq + Hash + Clone + Debug + Send + Sync + 'static,
	F: Clone + Send + Sync + 'static,
{
	fn metrics(&self) -> &WsMetrics {
		self.metrics.get_or_init(|| {
			let venue = &self.venue;
			let module = [("module", self.name.clone())];
			metrics::describe_gauge!(
				format!("{venue}_active_subscriptions"),
				format!("Number of active {venue} WebSocket stream subscriptions")
			);
			metrics::describe_counter!(
				format!("{venue}_messages_sent"),
				format!("Outbound {venue} WebSocket control messages sent")
			);
			metrics::describe_counter!(
				format!("{venue}_connection_attempts"),
				format!("{venue} WebSocket connection attempts")
			);
			WsMetrics {
				active_subscriptions: metrics::gauge!(format!("{venue}_active_subscriptions"), &module),
				connection_attempts: metrics::counter!(format!("{venue}_connection_attempts"), &module),
				messages_sent: Mutex::new(Vec::new()),
			}
		})
	}

	fn increment_messages_sent(&self, kind: &'static str) {
		let metrics = self.metrics();
		let mut counters = metrics.messages_sent.lock();
		if let Some((_, counter)) = counters.iter().find(|(existing, _)| *existing == kind) {
			counter.increment(1);
			return;
		}
		let counter = metrics::counter!(
			format!("{}_messages_sent", self.venue),
			"module" => self.name.clone(),
			"type" => kind
		);
		counter.increment(1);
		counters.push((kind, counter));
	}

	fn set_active_subscriptions(&self, size: usize) {
		self.metrics().active_subscriptions.set(size as f64);
	}

	/// Whether an inbound frame's key is desired. Notes that the venue answered it.
	fn accept_key(&self, key: &K) -> bool {
		let mut state = self.state.lock();
		if !state.desired.contains(key) {
			return false;
		}
		if self.is_rate_limited.is_some() && !state.answered.contains(key) {
			state.answered.insert(key.clone());
		}
		true
	}

	fn enqueue_frames(&self, frames: Vec<String>, kind: &'static str) {
		if frames.is_empty() {
			return;
		}
		let generation = self.state.lock().generation;
		{
			let mut outbound = self.outbound.lock();
			for frame in frames {
				outbound.push_back(Outbound { frame, kind, generation });
			}
		}
		self.outbound_ready.notify_one();
	}

	fn clear_outbound(&self) {
		self.outbound.lock().clear();
	}

	fn open_socket(&self) -> Option<Arc<dyn WsSocket>> {
		let current = self.state.lock().current.clone()?;
		(current.ready_state() == OPEN).then_some(current)
	}

	/// The `_name` annotation of a log: fibers forked in `start()` (connect,
	/// send and ping loops) carry it; socket listeners carry the annotations
	/// of the fiber that created the client.
	fn log_name(&self, from: LogFrom) -> Option<&str> {
		match from {
			LogFrom::Start => Some(&self.venue),
			LogFrom::Listener => self.created_in_start.then_some(self.venue.as_str()),
		}
	}

	fn close_on_send_failure(&self, ws: &Arc<dyn WsSocket>, error: String, action: &str, from: LogFrom) {
		self.unhealthy.store(true, Ordering::Release);
		tracing::warn!(_name = self.log_name(from), error = %error, "{} WS {action} failed", self.venue);
		ws.close();
	}

	/// `isStale(message)`: queued for an earlier socket, or no open socket.
	fn is_stale(&self, message: &Outbound) -> bool {
		let state = self.state.lock();
		message.generation != state.generation
			|| state.current.as_ref().is_none_or(|current| current.ready_state() != OPEN)
	}

	/// `sendNow`: sends on the open socket, if any, without the gate.
	fn send_now(&self, frame: &str, kind: &'static str, from: LogFrom) {
		let Some(ws) = self.open_socket() else {
			return;
		};
		match ws.send(frame) {
			Ok(()) => self.increment_messages_sent(kind),
			Err(error) => self.close_on_send_failure(&ws, error, kind, from),
		}
	}

	/// `Runtime.runFork(sendControl(frame))`: keepalive replies are not
	/// queued, but they still pass the gate. Sent now when a pass is free,
	/// else from a task once one is.
	fn send_control(self: &Arc<Self>, frame: &str, kind: &'static str) {
		match self.gate.pass_now_or_later() {
			Ok(pass) => {
				self.send_now(frame, kind, LogFrom::Listener);
				drop(pass);
			}
			Err(pending) => {
				let inner = self.clone();
				let frame = frame.to_string();
				tokio::spawn(async move {
					let pass = pending.await;
					inner.send_now(&frame, kind, LogFrom::Listener);
					drop(pass);
				});
			}
		}
	}

	fn resubscribe_keys(&self, keys: &[K]) {
		if keys.is_empty() {
			return;
		}
		tracing::warn!(_name = self.log_name(LogFrom::Listener), keys = ?keys, "{} WS resubscribing stale keys", self.venue);
		{
			let mut state = self.state.lock();
			for key in keys {
				state.answered.remove(key);
			}
		}
		// Queued, not sent directly: a run of order book gaps must not
		// break the venue's message limit.
		self.enqueue_frames((self.build_unsubscribe_frame)(keys), "unsubscribe");
		self.enqueue_frames((self.build_subscribe_frame)(keys), "subscribe");
	}

	fn has_outbound(&self) -> bool {
		let outbound = self.outbound.lock();
		!outbound.is_empty() || self.sending.load(Ordering::Acquire)
	}

	/// Subscribes again to the desired keys the venue has not answered.
	fn retry_unanswered(&self) {
		if self.open_socket().is_none() {
			// `handle_open` subscribes every desired key.
			return;
		}
		let keys: Vec<K> = {
			let state = self.state.lock();
			state.desired.iter().filter(|key| !state.answered.contains(*key)).cloned().collect()
		};
		if keys.is_empty() {
			return;
		}
		tracing::warn!(_name = self.log_name(LogFrom::Start), keys = ?keys, "{} WS rate limited, subscribing again", self.venue);
		self.enqueue_frames((self.build_subscribe_frame)(&keys), "subscribe");
	}

	fn subscribe(&self, keys: &[K]) {
		let (fresh, size) = {
			let mut state = self.state.lock();
			let fresh: Vec<K> = keys.iter().filter(|key| state.desired.insert((*key).clone())).cloned().collect();
			(fresh, state.desired.len())
		};
		if fresh.is_empty() {
			return;
		}
		self.set_active_subscriptions(size);
		self.enqueue_frames((self.build_subscribe_frame)(&fresh), "subscribe");
		if let Some(seed) = &self.seed {
			seed.start(&fresh);
		}
	}

	fn unsubscribe(&self, keys: &[K]) {
		let (removed, size) = {
			let mut state = self.state.lock();
			let removed: Vec<K> = keys.iter().filter(|key| state.desired.shift_remove(*key)).cloned().collect();
			for key in &removed {
				state.answered.remove(key);
			}
			(removed, state.desired.len())
		};
		if removed.is_empty() {
			return;
		}
		self.set_active_subscriptions(size);
		self.enqueue_frames((self.build_unsubscribe_frame)(&removed), "unsubscribe");
		if let Some(seed) = &self.seed {
			seed.stop(&removed);
		}
	}

	fn handle_open(&self, ws: Arc<dyn WsSocket>) {
		tracing::info!(_name = self.log_name(LogFrom::Listener), name = %self.name, "{} WS open", self.venue);
		self.unhealthy.store(false, Ordering::Release);
		self.socket_watch.connected();
		let (keys, was_opened) = {
			let mut state = self.state.lock();
			state.current = Some(ws);
			state.generation += 1;
			state.answered.clear();
			let was_opened = state.opened;
			state.opened = true;
			(state.desired.iter().cloned().collect::<Vec<K>>(), was_opened)
		};
		if !keys.is_empty() {
			self.enqueue_frames((self.build_subscribe_frame)(&keys), "subscribe");
			if was_opened {
				if let Some(seed) = &self.seed {
					seed.start(&keys);
				}
			}
		}
	}

	fn handle_disconnect(&self) {
		self.unhealthy.store(true, Ordering::Release);
		self.socket_watch.disconnected();
		let keys = {
			let mut state = self.state.lock();
			state.current = None;
			state.generation += 1;
			if state.opened && self.seed.is_some() {
				state.desired.iter().cloned().collect()
			} else {
				Vec::new()
			}
		};
		if !keys.is_empty() {
			if let Some(seed) = &self.seed {
				seed.stop(&keys);
			}
		}
		// Drop queued frames so a reconnect isn't preceded by a stale backlog.
		self.clear_outbound();
	}

	/// The tick path: parse once, write desired keys to the cache.
	fn on_message(self: &Arc<Self>, raw: &str) {
		let started = std::time::Instant::now();
		let Some(parsed) = (self.parse_inbound_frame)(raw) else {
			return;
		};
		let frames = match parsed {
			VenueParsedInbound::Pong => return,
			VenueParsedInbound::Ping => {
				if let Some(pong) = self.keepalive.as_ref().and_then(|keepalive| keepalive.pong_frame.as_deref()) {
					self.send_control(pong, "pong");
				}
				return;
			}
			VenueParsedInbound::Error { code, message } => {
				if self.is_rate_limited.is_some_and(|is_rate_limited| is_rate_limited(&code)) {
					self.rate_limited.notify_one();
				}
				if let Some(control) = self.inbound_control.get() {
					control.offer(ErrorFrame { code, message });
				}
				return;
			}
			VenueParsedInbound::Tickers(frames) => frames,
		};

		let mut resubs: Vec<K> = Vec::new();
		let mut reseeds: Vec<K> = Vec::new();
		let mut applied = 0u64;
		for ParsedTickersFrame { key, frame, action } in frames {
			if !self.accept_key(&key) {
				continue;
			}
			match action.unwrap_or(InboundFrameAction::Write) {
				InboundFrameAction::Ignore => {}
				InboundFrameAction::Resubscribe => {
					self.cache.delete_cached(&key);
					resubs.push(key);
				}
				InboundFrameAction::Reseed => {
					self.cache.delete_cached(&key);
					reseeds.push(key);
				}
				InboundFrameAction::Write => {
					self.cache.set_price_sync(key, frame);
					applied += 1;
				}
			}
		}
		if !resubs.is_empty() {
			self.resubscribe_keys(&resubs);
		}
		if !reseeds.is_empty() {
			if let Some(seed) = &self.seed {
				seed.restart(&reseeds);
			}
		}
		self.tick_metrics
			.get_or_init(|| TickMetrics::new(&self.venue, &self.name))
			.record(started.elapsed().as_secs_f64() * 1000.0, applied);
	}
}

/// Listeners of one socket instance.
struct ConnEvents<K, F> {
	inner: Weak<Inner<K, F>>,
	socket: Weak<dyn WsSocket>,
	closed: Mutex<Option<oneshot::Sender<()>>>,
}

impl<K, F> WsEvents for ConnEvents<K, F>
where
	K: Eq + Hash + Clone + Debug + Send + Sync + 'static,
	F: Clone + Send + Sync + 'static,
{
	fn on_open(&self) {
		if let (Some(inner), Some(socket)) = (self.inner.upgrade(), self.socket.upgrade()) {
			inner.handle_open(socket);
		}
	}

	fn on_message(&self, raw: &str) {
		if let Some(inner) = self.inner.upgrade() {
			inner.on_message(raw);
		}
	}

	fn on_error(&self) {
		if let Some(inner) = self.inner.upgrade() {
			inner.unhealthy.store(true, Ordering::Release);
			tracing::warn!(_name = inner.log_name(LogFrom::Listener), name = %inner.name, "{} WS error event", inner.venue);
		}
	}

	fn on_close(&self, code: u16, reason: &str, was_clean: bool) {
		if let Some(inner) = self.inner.upgrade() {
			tracing::warn!(
				_name = inner.log_name(LogFrom::Listener),
				code = code,
				closeReason = %reason,
				wasClean = was_clean,
				"{} WS disconnected",
				inner.venue
			);
			inner.handle_disconnect();
		}
		if let Some(closed) = self.closed.lock().take() {
			let _ = closed.send(());
		}
	}
}

/// `acquireRelease` finaliser: closes the socket unless it already closed.
struct CloseOnDrop(Arc<dyn WsSocket>);

impl Drop for CloseOnDrop {
	fn drop(&mut self) {
		if self.0.ready_state() != CLOSED {
			self.0.close();
		}
	}
}

async fn connect_loop<K, F>(inner: Arc<Inner<K, F>>)
where
	K: Eq + Hash + Clone + Debug + Send + Sync + 'static,
	F: Clone + Send + Sync + 'static,
{
	let mut schedule = inner.reconnect_schedule.driver();
	loop {
		tracing::info!(_name = %inner.venue, name = %inner.name, "{} WS connecting", inner.venue);
		inner.metrics().connection_attempts.increment(1);
		let socket = inner.transport.connect(&inner.ws_url);
		let (closed, on_closed) = oneshot::channel();
		socket.listen(Arc::new(ConnEvents {
			inner: Arc::downgrade(&inner),
			socket: Arc::downgrade(&socket),
			closed: Mutex::new(Some(closed)),
		}));
		let guard = CloseOnDrop(socket);
		let _ = on_closed.await;
		drop(guard);
		inner.unhealthy.store(true, Ordering::Release);
		tokio::time::sleep(schedule.next_delay(now_millis())).await;
	}
}

/// One frame at a time, in queue order, each through the gate. A frame
/// queued for an earlier socket is dropped; `handle_open` re-enqueues the
/// desired keys.
async fn send_loop<K, F>(inner: Arc<Inner<K, F>>)
where
	K: Eq + Hash + Clone + Debug + Send + Sync + 'static,
	F: Clone + Send + Sync + 'static,
{
	loop {
		let message = loop {
			{
				let mut outbound = inner.outbound.lock();
				let message = outbound.pop_front();
				inner.sending.store(message.is_some(), Ordering::Release);
				if let Some(message) = message {
					break message;
				}
			}
			inner.outbound_ready.notified().await;
		};
		if inner.is_stale(&message) {
			continue;
		}
		let pass = inner.gate.pass().await;
		// The socket may have changed while waiting for the gate; the pass is
		// spent either way.
		if !inner.is_stale(&message) {
			inner.send_now(&message.frame, message.kind, LogFrom::Start);
		}
		drop(pass);
	}
}

/// Venue error frames do not say which subscribe was dropped, so a rate limit
/// error resubscribes every unanswered key. Waits until a full rate limit window
/// has passed since the last such error and everything queued has been sent;
/// a retry would only sit behind those frames, and may turn out unneeded.
async fn retry_loop<K, F>(inner: Arc<Inner<K, F>>)
where
	K: Eq + Hash + Clone + Debug + Send + Sync + 'static,
	F: Clone + Send + Sync + 'static,
{
	loop {
		inner.rate_limited.notified().await;
		loop {
			tokio::select! {
				_ = inner.rate_limited.notified() => continue,
				_ = tokio::time::sleep(inner.retry_delay) => {}
			}
			if !inner.has_outbound() {
				break;
			}
		}
		inner.retry_unanswered();
	}
}

/// `Effect.logWarning(\`${venue} WS error frame\`, { code, message })`: a
/// numeric code stays a number, and an absent message is left out.
fn log_error_frame(venue: &str, name: Option<&str>, event: &ErrorFrame) {
	macro_rules! warn_with_code {
		($($code:tt)+) => {
			match &event.message {
				Some(message) => tracing::warn!(_name = name, $($code)+, field_message = %message, "{venue} WS error frame"),
				None => tracing::warn!(_name = name, $($code)+, "{venue} WS error frame"),
			}
		};
	}
	match &event.code {
		ErrorCode::Number(code) => warn_with_code!(code = *code),
		ErrorCode::String(code) => warn_with_code!(code = %code),
		ErrorCode::Null => warn_with_code!(code = %"null"),
	}
}

impl<K, F> VenueWs<K> for VenueWsClient<K, F>
where
	K: Eq + Hash + Clone + Debug + Send + Sync + 'static,
	F: Clone + Send + Sync + 'static,
{
	fn start(&self) -> StartHandle {
		let inner = &self.inner;
		inner
			.started
			.get_or_init(|| {
				let venue = inner.venue.clone();
				// Forked when the client is created, with that fiber's annotations.
				let name = inner.log_name(LogFrom::Listener).map(str::to_string);
				let _ = inner.inbound_control.set(fork_inbound_control(move |event: ErrorFrame| {
					log_error_frame(&venue, name.as_deref(), &event);
				}));
				let handle = StartHandle::default();
				handle.push_task(tokio::spawn(send_loop(inner.clone())).abort_handle());
				if inner.is_rate_limited.is_some() {
					handle.push_task(tokio::spawn(retry_loop(inner.clone())).abort_handle());
				}
				if let Some(keepalive) = &inner.keepalive {
					let interval = keepalive.interval.to_std();
					let pinger = inner.clone();
					handle.push_task(
						tokio::spawn(async move {
							loop {
								tokio::time::sleep(interval).await;
								if let Some(keepalive) = &pinger.keepalive {
									let pass = pinger.gate.pass().await;
									pinger.send_now(&keepalive.ping_frame, "ping", LogFrom::Start);
									drop(pass);
								}
							}
						})
						.abort_handle(),
					);
				}
				handle.push_task(tokio::spawn(connect_loop(inner.clone())).abort_handle());
				handle
			})
			.clone()
	}

	fn subscribe(&self, keys: &[K]) {
		self.inner.subscribe(keys);
	}

	fn unsubscribe(&self, keys: &[K]) {
		self.inner.unsubscribe(keys);
	}

	fn has_error(&self) -> bool {
		self.inner.unhealthy.load(Ordering::Acquire)
	}
}

#[cfg(test)]
mod tests {
	use std::time::Duration as StdDuration;

	use super::*;
	use crate::js::json::{parse, stringify};
	use crate::modules::shared::fake_websocket::{flush, FakeTransport};
	use crate::modules::shared::price_cache::{create_price_cache, PriceCacheOptions};

	type Cache = Arc<PriceCache<String, Value>>;

	struct Options {
		keepalive_interval: Option<Duration>,
		max_messages: f64,
		max_messages_window: Duration,
		max_burst: Option<f64>,
		max_burst_window: Option<Duration>,
		reconnect_schedule: ReconnectSchedule,
		pre_subscribed: Vec<&'static str>,
		health: SocketHealthRegistry,
		seed: Option<Arc<dyn Seed<String>>>,
		parse_inbound_frame: Option<ParseInbound<String, Value>>,
		build_per_key: bool,
		pong_frame: Option<String>,
	}

	impl Default for Options {
		fn default() -> Self {
			Options {
				keepalive_interval: None,
				max_messages: 5.0,
				max_messages_window: Duration::seconds(1.0),
				max_burst: None,
				max_burst_window: None,
				reconnect_schedule: ReconnectSchedule::Spaced(Duration::minutes(10.0)),
				pre_subscribed: Vec::new(),
				health: SocketHealthRegistry::new(),
				seed: None,
				parse_inbound_frame: None,
				build_per_key: false,
				pong_frame: None,
			}
		}
	}

	struct Client {
		cache: Cache,
		ws: Arc<VenueWsClient<String, Value>>,
		handle: StartHandle,
		transport: Arc<FakeTransport>,
	}

	fn control(op: &str, keys: &[String]) -> String {
		let keys = Value::array(keys.iter().map(|key| Value::from(key.as_str())).collect());
		stringify(&Value::object(crate::js_object! { "op" => op, "keys" => keys }))
	}

	fn default_parse(raw: &str) -> Option<VenueParsedInbound<String, Value>> {
		let json = parse(raw).ok()?;
		let symbol = json.get("s")?.as_str()?.to_string();
		json.as_object()?;
		Some(VenueParsedInbound::Tickers(vec![ParsedTickersFrame::write(symbol, json)]))
	}

	fn start_client(options: Options) -> Client {
		let transport = FakeTransport::new();
		let cache: Cache = create_price_cache(PriceCacheOptions::default());
		let build = |op: &'static str, per_key: bool| -> BuildFrames<String> {
			Box::new(move |keys: &[String]| {
				if per_key {
					keys.iter().map(|key| control(op, std::slice::from_ref(key))).collect()
				} else {
					vec![control(op, keys)]
				}
			})
		};
		let keepalive = match (options.keepalive_interval, options.pong_frame) {
			(Some(interval), pong_frame) => Some(Keepalive {
				interval,
				ping_frame: "ping".into(),
				pong_frame,
			}),
			(None, Some(pong_frame)) => Some(Keepalive {
				interval: Duration::minutes(10.0),
				ping_frame: "ping".into(),
				pong_frame: Some(pong_frame),
			}),
			(None, None) => None,
		};
		let ws = create_venue_ws(CreateVenueWsParams {
			venue: "venue".into(),
			config: VenueWsConfig {
				name: "venue-test".into(),
				ws_url: "wss://example.test/ws".into(),
				max_messages: options.max_messages,
				max_messages_window: options.max_messages_window,
				max_burst: options.max_burst,
				max_burst_window: options.max_burst_window,
				reconnect_max_backoff: Duration::seconds(30.0),
				reconnect_stable_threshold: Duration::seconds(30.0),
			},
			cache: cache.clone(),
			health: options.health,
			reconnect_schedule: Some(options.reconnect_schedule),
			keepalive,
			build_subscribe_frame: build("subscribe", options.build_per_key),
			build_unsubscribe_frame: build("unsubscribe", options.build_per_key),
			parse_inbound_frame: options.parse_inbound_frame.unwrap_or_else(|| Box::new(default_parse)),
			seed: options.seed,
			transport: transport.clone(),
			is_rate_limited: None,
			created_in_start: false,
		});
		let keys: Vec<String> = options.pre_subscribed.iter().map(|key| key.to_string()).collect();
		if !keys.is_empty() {
			ws.subscribe(&keys);
		}
		let handle = ws.start();
		Client {
			cache,
			ws,
			handle,
			transport,
		}
	}

	fn keys(keys: &[&str]) -> Vec<String> {
		keys.iter().map(|key| key.to_string()).collect()
	}

	fn pre(keys: &[&'static str]) -> Options {
		Options {
			pre_subscribed: keys.to_vec(),
			..Default::default()
		}
	}

	fn spaced_10ms(keys: &[&'static str]) -> Options {
		Options {
			pre_subscribed: keys.to_vec(),
			reconnect_schedule: ReconnectSchedule::Spaced(Duration::millis(10.0)),
			..Default::default()
		}
	}

	#[tokio::test(start_paused = true)]
	async fn opens_the_ws_at_the_configured_url_and_batches_the_subscribe_on_open() {
		let client = start_client(pre(&["BTC", "ETH"]));
		flush().await;
		assert_eq!(client.transport.len(), 1);
		let ws = client.transport.instance(0);
		assert_eq!(ws.url, "wss://example.test/ws");
		ws.trigger_open();
		flush().await;
		assert_eq!(ws.sent(), vec![control("subscribe", &keys(&["BTC", "ETH"]))]);
		assert!(!client.ws.has_error());
		client.handle.abort();
	}

	#[tokio::test(start_paused = true)]
	async fn writes_inbound_frames_for_desired_keys_into_the_cache() {
		let client = start_client(pre(&["BTC"]));
		flush().await;
		let ws = client.transport.instance(0);
		ws.trigger_open();
		flush().await;
		let frame = r#"{"s":"BTC","px":"67123.44"}"#;
		ws.trigger_message(frame);
		flush().await;
		assert_eq!(stringify(&client.cache.get_or_wait_price(&"BTC".into()).await.unwrap()), frame);
		client.handle.abort();
	}

	#[tokio::test(start_paused = true)]
	async fn drops_inbound_frames_for_keys_not_in_the_desired_set() {
		let client = start_client(pre(&["BTC"]));
		flush().await;
		let ws = client.transport.instance(0);
		ws.trigger_open();
		flush().await;
		ws.trigger_message(r#"{"s":"ETH","px":"3500.10"}"#);
		flush().await;
		assert_eq!(client.cache.size(), 0);
		client.handle.abort();
	}

	#[tokio::test(start_paused = true)]
	async fn marks_has_error_after_the_socket_closes() {
		let client = start_client(pre(&["BTC"]));
		flush().await;
		let ws = client.transport.instance(0);
		ws.trigger_open();
		flush().await;
		assert!(!client.ws.has_error());
		ws.trigger_close(1000, "", true);
		flush().await;
		assert!(client.ws.has_error());
		client.handle.abort();
	}

	#[tokio::test(start_paused = true)]
	async fn reports_a_socket_to_health_only_after_it_stays_down_for_the_grace() {
		use crate::services::socket_health::{now_millis as wall_now, WS_DISCONNECT_GRACE_MS};
		let registry = SocketHealthRegistry::new();
		let client = start_client(Options {
			health: registry.clone(),
			..spaced_10ms(&["BTC"])
		});
		flush().await;
		let ws1 = client.transport.instance(0);
		ws1.trigger_open();
		flush().await;

		// An error flips the REST-fallback flag immediately, without starting the grace.
		ws1.trigger_error();
		flush().await;
		assert!(client.ws.has_error());
		assert!(registry.stale_sockets(wall_now() + 60_000.0, WS_DISCONNECT_GRACE_MS).is_empty());

		ws1.trigger_close(1000, "", true);
		flush().await;
		let stale = registry.stale_sockets(wall_now() + 60_000.0, WS_DISCONNECT_GRACE_MS);
		assert_eq!(stale.len(), 1);
		assert_eq!(stale[0].module, "venue-test");
		assert_eq!(stale[0].venue, "venue");

		let ws2 = client.transport.wait_for_socket(1).await;
		ws2.trigger_open();
		flush().await;
		assert!(registry.stale_sockets(wall_now() + 60_000.0, WS_DISCONNECT_GRACE_MS).is_empty());
		client.handle.abort();
	}

	#[tokio::test(start_paused = true)]
	async fn ignores_non_json_frames_and_payloads_with_no_key() {
		let client = start_client(pre(&["BTC"]));
		flush().await;
		let ws = client.transport.instance(0);
		ws.trigger_open();
		flush().await;
		ws.trigger_message(r#"{"result":null,"id":1}"#);
		ws.trigger_message("not json");
		flush().await;
		assert_eq!(client.cache.size(), 0);
		client.handle.abort();
	}

	#[tokio::test(start_paused = true)]
	async fn subscribe_is_idempotent_a_duplicate_key_sends_no_extra_frame() {
		let client = start_client(pre(&["BTC"]));
		flush().await;
		let ws = client.transport.instance(0);
		ws.trigger_open();
		flush().await;
		assert_eq!(ws.sent().len(), 1);
		client.ws.subscribe(&keys(&["BTC"]));
		client.ws.subscribe(&keys(&["BTC"]));
		flush().await;
		assert_eq!(ws.sent().len(), 1);
		client.handle.abort();
	}

	#[tokio::test(start_paused = true)]
	async fn enqueues_one_frame_per_key_when_the_builder_returns_an_array() {
		let client = start_client(Options {
			build_per_key: true,
			parse_inbound_frame: Some(Box::new(|_| None)),
			..Default::default()
		});
		flush().await;
		let ws = client.transport.instance(0);
		ws.trigger_open();
		flush().await;
		client.ws.subscribe(&keys(&["BTC", "ETH"]));
		flush().await;
		assert_eq!(
			ws.sent(),
			vec![control("subscribe", &keys(&["BTC"])), control("subscribe", &keys(&["ETH"]))]
		);
		client.handle.abort();
	}

	#[tokio::test(start_paused = true)]
	async fn replies_to_an_inbound_ping_immediately_when_pong_frame_is_configured() {
		let client = start_client(Options {
			pre_subscribed: vec!["BTC"],
			pong_frame: Some("pong".into()),
			parse_inbound_frame: Some(Box::new(|raw| (raw == "ping").then_some(VenueParsedInbound::Ping))),
			..Default::default()
		});
		flush().await;
		let ws = client.transport.instance(0);
		ws.trigger_open();
		flush().await;
		ws.clear_sent();
		ws.trigger_message("ping");
		flush().await;
		assert_eq!(ws.sent(), vec!["pong".to_string()]);
		client.handle.abort();
	}

	#[tokio::test(start_paused = true)]
	async fn subscribe_batches_multiple_new_keys_into_one_frame() {
		let client = start_client(pre(&[]));
		flush().await;
		let ws = client.transport.instance(0);
		ws.trigger_open();
		flush().await;
		assert!(ws.sent().is_empty());
		client.ws.subscribe(&keys(&["BTC", "ETH", "SOL"]));
		flush().await;
		assert_eq!(ws.sent(), vec![control("subscribe", &keys(&["BTC", "ETH", "SOL"]))]);
		client.handle.abort();
	}

	#[tokio::test(start_paused = true)]
	async fn unsubscribe_removes_the_key_and_sends_an_unsubscribe_frame() {
		let client = start_client(pre(&["BTC"]));
		flush().await;
		let ws = client.transport.instance(0);
		ws.trigger_open();
		flush().await;
		assert_eq!(ws.sent().len(), 1);
		client.ws.unsubscribe(&keys(&["ETH"]));
		flush().await;
		assert_eq!(ws.sent().len(), 1);
		client.ws.unsubscribe(&keys(&["BTC"]));
		flush().await;
		assert_eq!(ws.sent().len(), 2);
		assert_eq!(ws.sent()[1], control("unsubscribe", &keys(&["BTC"])));
		client.handle.abort();
	}

	#[tokio::test(start_paused = true)]
	async fn reconnects_after_a_close_producing_a_second_websocket_instance() {
		let client = start_client(spaced_10ms(&["BTC"]));
		flush().await;
		assert_eq!(client.transport.len(), 1);
		let ws1 = client.transport.instance(0);
		ws1.trigger_open();
		flush().await;
		ws1.trigger_close(1000, "", true);
		let ws2 = client.transport.wait_for_socket(1).await;
		assert!(!Arc::ptr_eq(&ws1, &ws2));
		ws2.trigger_open();
		flush().await;
		assert!(!client.ws.has_error());
		client.handle.abort();
	}

	#[tokio::test(start_paused = true)]
	async fn resubscribes_desired_keys_after_reconnect() {
		let client = start_client(spaced_10ms(&["BTC", "ETH"]));
		flush().await;
		let ws1 = client.transport.instance(0);
		ws1.trigger_open();
		flush().await;
		assert_eq!(ws1.sent()[0], control("subscribe", &keys(&["BTC", "ETH"])));
		ws1.trigger_close(1000, "", true);
		let ws2 = client.transport.wait_for_socket(1).await;
		ws2.trigger_open();
		flush().await;
		assert_eq!(ws2.sent()[0], control("subscribe", &keys(&["BTC", "ETH"])));
		client.handle.abort();
	}

	#[tokio::test(start_paused = true)]
	async fn recovers_from_a_send_error_by_closing_the_socket_and_reconnecting() {
		let client = start_client(spaced_10ms(&["BTC"]));
		client.transport.set_send_impl(|socket, data| {
			if socket.index == 0 {
				return Err("Error: send-blew-up".into());
			}
			socket.push_sent(data);
			Ok(())
		});
		flush().await;
		let ws1 = client.transport.instance(0);
		ws1.trigger_open();
		flush().await;
		let ws2 = client.transport.wait_for_socket(1).await;
		ws2.trigger_open();
		flush().await;
		assert_eq!(ws2.sent()[0], control("subscribe", &keys(&["BTC"])));
		assert!(!client.ws.has_error());
		client.handle.abort();
	}

	#[tokio::test(start_paused = true)]
	async fn paces_outbound_frames_to_stay_under_max_messages_per_max_messages_window() {
		let client = start_client(Options {
			max_messages: 2.0,
			max_messages_window: Duration::millis(80.0),
			..Default::default()
		});
		flush().await;
		let ws = client.transport.instance(0);
		ws.trigger_open();
		flush().await;
		for key in ["BTC", "ETH", "SOL", "DOGE", "XRP"] {
			client.ws.subscribe(&keys(&[key]));
		}
		flush().await;
		assert_eq!(ws.sent().len(), 2);
		tokio::time::sleep(StdDuration::from_millis(40)).await;
		assert_eq!(ws.sent().len(), 2);
		tokio::time::sleep(StdDuration::from_millis(80)).await;
		assert_eq!(ws.sent().len(), 4);
		client.handle.abort();
	}

	fn first_key(raw: &str) -> String {
		let json = parse(raw).unwrap();
		json.get("keys").unwrap().as_array().unwrap()[0].as_str().unwrap().to_string()
	}

	#[tokio::test(start_paused = true)]
	async fn caps_bursts_and_keeps_queue_order() {
		let client = start_client(Options {
			max_messages: 10.0,
			max_messages_window: Duration::seconds(1.0),
			max_burst: Some(2.0),
			max_burst_window: Some(Duration::millis(60.0)),
			..Default::default()
		});
		flush().await;
		let ws = client.transport.instance(0);
		ws.trigger_open();
		flush().await;

		for key in ["BTC", "ETH", "SOL", "DOGE", "XRP"] {
			client.ws.subscribe(&keys(&[key]));
		}
		flush().await;
		assert_eq!(ws.sent().len(), 2);

		tokio::time::sleep(StdDuration::from_millis(90)).await;
		assert_eq!(ws.sent().len(), 4);

		tokio::time::sleep(StdDuration::from_millis(60)).await;
		assert_eq!(
			ws.sent().iter().map(|raw| first_key(raw)).collect::<Vec<_>>(),
			keys(&["BTC", "ETH", "SOL", "DOGE", "XRP"])
		);
		client.handle.abort();
	}

	#[tokio::test(start_paused = true)]
	async fn keeps_the_message_budget_across_a_reconnect() {
		let client = start_client(Options {
			max_messages: 2.0,
			max_messages_window: Duration::millis(150.0),
			reconnect_schedule: ReconnectSchedule::Spaced(Duration::millis(1.0)),
			..Default::default()
		});
		flush().await;
		let first = client.transport.instance(0);
		first.trigger_open();
		flush().await;
		client.ws.subscribe(&keys(&["BTC"]));
		client.ws.subscribe(&keys(&["ETH"]));
		flush().await;
		assert_eq!(first.sent().len(), 2);

		first.trigger_close(1012, "server shutting down", true);
		let second = client.transport.wait_for_socket(1).await;
		second.trigger_open();
		flush().await;
		// The venue still counts the two frames sent on the first socket.
		assert!(second.sent().is_empty());

		tokio::time::sleep(StdDuration::from_millis(200)).await;
		assert_eq!(second.sent(), vec![control("subscribe", &keys(&["BTC", "ETH"]))]);
		client.handle.abort();
	}

	/// `makeSendGate` pass times (ms from start) for `count` sequential passes
	/// within `run_for`.
	async fn pass_times(config: VenueWsConfig, count: usize, run_for: StdDuration) -> Vec<u128> {
		let gate = SendGate::new(&config);
		let started = tokio::time::Instant::now();
		let times = Arc::new(Mutex::new(Vec::new()));
		let recorded = times.clone();
		let task = tokio::spawn(async move {
			for _ in 0..count {
				let pass = gate.pass().await;
				recorded.lock().push(started.elapsed().as_millis());
				drop(pass);
			}
		});
		tokio::time::sleep(run_for).await;
		task.abort();
		let out = times.lock().clone();
		out
	}

	fn gate_config(max_messages: f64, window_ms: f64, burst: Option<(f64, f64)>) -> VenueWsConfig {
		VenueWsConfig {
			name: "gate".into(),
			ws_url: "wss://example.test".into(),
			max_messages,
			max_messages_window: Duration::millis(window_ms),
			max_burst: burst.map(|(max, _)| max),
			max_burst_window: burst.map(|(_, window)| Duration::millis(window)),
			reconnect_max_backoff: Duration::seconds(30.0),
			reconnect_stable_threshold: Duration::seconds(30.0),
		}
	}

	#[tokio::test(start_paused = true)]
	async fn make_send_gate_lets_at_most_max_messages_through_in_any_rolling_window() {
		let times = pass_times(gate_config(3.0, 100.0, None), 7, StdDuration::from_millis(250)).await;
		assert_eq!(times, vec![0, 0, 0, 100, 100, 100, 200]);
	}

	#[tokio::test(start_paused = true)]
	async fn make_send_gate_adds_a_burst_limit_only_when_one_is_configured() {
		let times = pass_times(gate_config(5.0, 1000.0, Some((2.0, 100.0))), 7, StdDuration::from_millis(1500)).await;
		// Two per 100ms until the five per second are used up.
		assert_eq!(times, vec![0, 0, 100, 100, 200, 1000, 1000]);
	}

	#[tokio::test(start_paused = true)]
	async fn make_send_gate_ignores_a_burst_without_a_window() {
		let mut config = gate_config(3.0, 100.0, None);
		config.max_burst = Some(1.0);
		let times = pass_times(config, 4, StdDuration::from_millis(150)).await;
		assert_eq!(times, vec![0, 0, 0, 100]);
	}

	#[tokio::test(start_paused = true)]
	async fn sends_keepalive_out_of_band_when_configured() {
		let client = start_client(Options {
			keepalive_interval: Some(Duration::millis(30.0)),
			..Default::default()
		});
		flush().await;
		let ws = client.transport.instance(0);
		ws.trigger_open();
		flush().await;
		tokio::time::sleep(StdDuration::from_millis(80)).await;
		assert!(ws.sent().iter().any(|raw| raw == "ping"));
		client.handle.abort();
	}

	#[derive(Default)]
	struct NoteSeed {
		calls: Mutex<Vec<String>>,
	}

	impl NoteSeed {
		fn note(&self, label: &str, keys: &[String]) {
			self.calls.lock().push(format!("{label}:{}", keys.join(",")));
		}

		fn calls(&self) -> Vec<String> {
			self.calls.lock().clone()
		}
	}

	impl Seed<String> for NoteSeed {
		fn start(&self, keys: &[String]) {
			self.note("start", keys);
		}

		fn stop(&self, keys: &[String]) {
			self.note("stop", keys);
		}

		fn restart(&self, keys: &[String]) {
			self.note("restart", keys);
		}
	}

	#[tokio::test(start_paused = true)]
	async fn seeds_new_keys_reseeds_without_a_socket_frame_and_reseeds_on_reconnect() {
		let seed = Arc::new(NoteSeed::default());
		let client = start_client(Options {
			seed: Some(seed.clone()),
			parse_inbound_frame: Some(Box::new(|_| {
				Some(VenueParsedInbound::Tickers(vec![ParsedTickersFrame::with_action(
					"BTC".to_string(),
					parse(r#"{"s":"BTC"}"#).unwrap(),
					InboundFrameAction::Reseed,
				)]))
			})),
			..spaced_10ms(&["BTC"])
		});
		flush().await;
		let ws1 = client.transport.instance(0);
		ws1.trigger_open();
		flush().await;
		assert_eq!(seed.calls(), vec!["start:BTC"]);
		assert_eq!(ws1.sent().len(), 1);

		ws1.trigger_message(r#"{"s":"BTC"}"#);
		flush().await;
		assert_eq!(seed.calls(), vec!["start:BTC", "restart:BTC"]);
		assert_eq!(client.cache.size(), 0);
		assert_eq!(ws1.sent().len(), 1);

		ws1.trigger_close(1000, "", true);
		flush().await;
		assert_eq!(seed.calls(), vec!["start:BTC", "restart:BTC", "stop:BTC"]);

		let ws2 = client.transport.wait_for_socket(1).await;
		ws2.trigger_open();
		flush().await;
		assert_eq!(seed.calls(), vec!["start:BTC", "restart:BTC", "stop:BTC", "start:BTC"]);
		client.handle.abort();
	}

	#[tokio::test(start_paused = true)]
	async fn does_not_send_keepalive_when_it_is_omitted() {
		let client = start_client(Options::default());
		flush().await;
		let ws = client.transport.instance(0);
		ws.trigger_open();
		flush().await;
		tokio::time::sleep(StdDuration::from_millis(40)).await;
		assert!(!ws.sent().iter().any(|raw| raw == "ping"));
		client.handle.abort();
	}

	#[test]
	fn default_reconnect_schedule_is_exponential_capped_and_resets_after_the_stable_threshold() {
		let mut driver = ReconnectSchedule::Default {
			max_backoff: Duration::seconds(30.0),
			stable_threshold: Duration::seconds(30.0),
		}
		.driver();
		let secs = |d: std::time::Duration| d.as_secs_f64();
		assert_eq!(secs(driver.next_delay(0.0)), 1.0);
		assert_eq!(secs(driver.next_delay(1_000.0)), 2.0);
		assert_eq!(secs(driver.next_delay(3_000.0)), 4.0);
		assert_eq!(secs(driver.next_delay(7_000.0)), 8.0);
		assert_eq!(secs(driver.next_delay(15_000.0)), 16.0);
		// 31s since the first failure of this run: back to 1s.
		assert_eq!(secs(driver.next_delay(31_000.0)), 1.0);
		let mut capped = ReconnectSchedule::Default {
			max_backoff: Duration::seconds(5.0),
			stable_threshold: Duration::Infinity,
		}
		.driver();
		let delays: Vec<f64> = (0..5).map(|i| secs(capped.next_delay(i as f64))).collect();
		assert_eq!(delays, vec![1.0, 2.0, 4.0, 5.0, 5.0]);
	}
}
