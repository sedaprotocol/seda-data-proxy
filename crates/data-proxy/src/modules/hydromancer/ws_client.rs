use std::hash::BuildHasherDefault;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, OnceLock, Weak};

use indexmap::{IndexMap, IndexSet};
use parking_lot::Mutex;
use tokio::sync::oneshot;

use crate::config::hydromancer_module_config::{asset_ctx_schema, book_snapshot_schema, trade_schema, HydromancerModuleConfig};
use crate::js::json::{self, stringify, Object, Value};
use crate::js::schema::{self, safe_parse, Schema};
use crate::modules::shared::freshness_cache::FreshnessCache;
use crate::modules::shared::now_millis;
use crate::modules::shared::price_cache::PriceCache;
use crate::modules::shared::tick_metrics::TickMetrics;
use crate::modules::shared::venue_ws::{ReconnectSchedule, StartHandle};
use crate::modules::shared::ws_transport::{TungsteniteTransport, WsEvents, WsSocket, WsTransport, CLOSED, OPEN};
use crate::server::encode_uri_component;
use crate::services::socket_health::{SocketHealthRegistry, SocketWatch};

pub const VENUE: &str = "hydromancer";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HydromancerChannel {
	ActiveAssetCtx,
	L2Book,
	Trades,
}

impl HydromancerChannel {
	/// `Object.values(channels)` order.
	pub const ALL: [HydromancerChannel; 3] =
		[HydromancerChannel::ActiveAssetCtx, HydromancerChannel::L2Book, HydromancerChannel::Trades];

	pub fn as_str(self) -> &'static str {
		match self {
			HydromancerChannel::ActiveAssetCtx => "activeAssetCtx",
			HydromancerChannel::L2Book => "l2Book",
			HydromancerChannel::Trades => "trades",
		}
	}

	fn index(self) -> usize {
		self as usize
	}
}

fn inbound_frame_schema() -> Schema {
	schema::variant(
		"channel",
		vec![
			schema::object(vec![
				("channel", schema::literal("activeAssetCtx")),
				("data", schema::object(vec![("coin", schema::string()), ("ctx", asset_ctx_schema())])),
			]),
			schema::object(vec![("channel", schema::literal("l2Book")), ("data", book_snapshot_schema())]),
			schema::object(vec![("channel", schema::literal("trades")), ("trades", schema::array(trade_schema()))]),
		],
	)
}

/// Validated inbound frame; values are projected to their schemas (unknown
/// keys dropped, keys in schema order).
#[derive(Clone, Debug)]
pub enum ParsedInboundFrame {
	ActiveAssetCtx { coin: String, ctx: Value },
	L2Book { snapshot: Value },
	Trades { trades: Vec<Value> },
}

fn subscription(channel: HydromancerChannel, coin: &str) -> Object {
	let mut subscription = Object::with_capacity(3);
	subscription.insert("type", Value::from(channel.as_str()));
	subscription.insert("coin", Value::from(coin));
	subscription
}

fn control_frame(method: &str, subscription: Object) -> String {
	let mut frame = Object::with_capacity(2);
	frame.insert("method", Value::from(method));
	frame.insert("subscription", Value::object(subscription));
	stringify(&Value::object(frame))
}

pub fn build_subscribe_frame(channel: HydromancerChannel, coin: &str, n_sig_figs: Option<f64>) -> String {
	let mut subscription = subscription(channel, coin);
	if let Some(n_sig_figs) = n_sig_figs {
		subscription.insert("nSigFigs", Value::Number(n_sig_figs));
	}
	control_frame("subscribe", subscription)
}

pub fn build_unsubscribe_frame(channel: HydromancerChannel, coin: &str) -> String {
	control_frame("unsubscribe", subscription(channel, coin))
}

/// `parseInboundFrame(raw)`: `None` for pongs, other channels and malformed frames.
pub fn parse_inbound_frame(raw: &str) -> Option<ParsedInboundFrame> {
	static SCHEMA: LazyLock<Schema> = LazyLock::new(inbound_frame_schema);
	let json = json::parse(raw).ok()?;
	let parsed = safe_parse(&SCHEMA, Some(&json)).ok()?;
	if !parsed.success() {
		return None;
	}
	let output = parsed.output?;
	match output.get("channel").and_then(Value::as_str)? {
		"activeAssetCtx" => {
			let data = output.get("data")?;
			Some(ParsedInboundFrame::ActiveAssetCtx {
				coin: data.get("coin")?.as_str()?.to_string(),
				ctx: data.get("ctx")?.clone(),
			})
		}
		"l2Book" => Some(ParsedInboundFrame::L2Book {
			snapshot: output.get("data")?.clone(),
		}),
		_ => Some(ParsedInboundFrame::Trades {
			trades: output.get("trades")?.as_array()?.clone(),
		}),
	}
}

/// `defaultReconnectSchedule(config)`.
pub fn default_reconnect_schedule(config: &HydromancerModuleConfig) -> ReconnectSchedule {
	ReconnectSchedule::Default {
		max_backoff: config.reconnect_max_backoff,
		stable_threshold: config.reconnect_stable_threshold,
	}
}

#[derive(Clone)]
pub struct CreateHydromancerWsOptions {
	pub reconnect_schedule: Option<ReconnectSchedule>,
	pub transport: Arc<dyn WsTransport>,
}

impl Default for CreateHydromancerWsOptions {
	fn default() -> Self {
		CreateHydromancerWsOptions {
			reconnect_schedule: None,
			transport: TungsteniteTransport::shared(),
		}
	}
}

type Desired = IndexSet<String, BuildHasherDefault<ahash::AHasher>>;

struct State {
	/// Per-channel desired coins, indexed by [`HydromancerChannel::index`].
	desired: [Desired; 3],
	current: Option<Arc<dyn WsSocket>>,
}

struct Inner {
	name: String,
	ws_url: String,
	l2_book_n_sig_figs: Option<f64>,
	asset_cache: Arc<FreshnessCache<String, Value>>,
	book_cache: Arc<PriceCache<String, Value>>,
	trades_cache: Arc<PriceCache<String, Value>>,
	socket_watch: SocketWatch,
	state: Mutex<State>,
	unhealthy: AtomicBool,
	schedule: ReconnectSchedule,
	transport: Arc<dyn WsTransport>,
	tick_metrics: TickMetrics,
	started: OnceLock<StartHandle>,
}

/// `createHydromancerWS(...)`: one connection multiplexing every channel.
pub struct HydromancerWs {
	inner: Arc<Inner>,
}

pub fn create_hydromancer_ws(
	config: &HydromancerModuleConfig,
	asset_cache: Arc<FreshnessCache<String, Value>>,
	book_cache: Arc<PriceCache<String, Value>>,
	trades_cache: Arc<PriceCache<String, Value>>,
	health: &SocketHealthRegistry,
	options: CreateHydromancerWsOptions,
) -> Arc<HydromancerWs> {
	let socket_watch = health.track_module_socket(&config.name, VENUE);
	Arc::new(HydromancerWs {
		inner: Arc::new(Inner {
			name: config.name.clone(),
			ws_url: format!("{}?token={}", config.ws_url, encode_uri_component(&config.hydromancer_api_key)),
			l2_book_n_sig_figs: config.l2_book_n_sig_figs,
			asset_cache,
			book_cache,
			trades_cache,
			socket_watch,
			state: Mutex::new(State {
				desired: Default::default(),
				current: None,
			}),
			unhealthy: AtomicBool::new(false),
			schedule: options.reconnect_schedule.unwrap_or_else(|| default_reconnect_schedule(config)),
			transport: options.transport,
			tick_metrics: TickMetrics::new(VENUE, &config.name),
			started: OnceLock::new(),
		}),
	})
}

impl Inner {
	fn subscribe_frame(&self, channel: HydromancerChannel, coin: &str) -> String {
		match channel {
			HydromancerChannel::L2Book => build_subscribe_frame(channel, coin, self.l2_book_n_sig_figs),
			_ => build_subscribe_frame(channel, coin, None),
		}
	}

	fn is_desired(&self, channel: HydromancerChannel, coin: &str) -> bool {
		self.state.lock().desired[channel.index()].contains(coin)
	}

	fn try_send(&self, frame: &str) {
		let Some(ws) = self.state.lock().current.clone() else {
			return;
		};
		if ws.ready_state() != OPEN {
			return;
		}
		if let Err(error) = ws.send(frame) {
			self.unhealthy.store(true, Ordering::Release);
			tracing::warn!(_name = VENUE, error = %error, "Hydromancer WS send failed");
			// The close listener triggers the reconnect loop.
			ws.close();
		}
	}

	fn handle_open(&self, ws: Arc<dyn WsSocket>) {
		tracing::info!(_name = VENUE, name = %self.name, "Hydromancer WS open");
		self.unhealthy.store(false, Ordering::Release);
		self.socket_watch.connected();
		let frames: Vec<String> = {
			let mut state = self.state.lock();
			state.current = Some(ws);
			HydromancerChannel::ALL
				.iter()
				.flat_map(|channel| state.desired[channel.index()].iter().map(|coin| self.subscribe_frame(*channel, coin)))
				.collect()
		};
		for frame in frames {
			self.try_send(&frame);
		}
	}

	fn handle_disconnect(&self) {
		self.unhealthy.store(true, Ordering::Release);
		self.socket_watch.disconnected();
		self.state.lock().current = None;
	}

	/// The tick path: plain sync code.
	fn handle_inbound_message(&self, raw: &str) {
		let started = std::time::Instant::now();
		let Some(frame) = parse_inbound_frame(raw) else {
			return;
		};
		let handled = match frame {
			ParsedInboundFrame::ActiveAssetCtx { coin, ctx } => {
				if !self.is_desired(HydromancerChannel::ActiveAssetCtx, &coin) {
					return;
				}
				self.asset_cache.set_sync(coin, ctx, now_millis());
				true
			}
			ParsedInboundFrame::L2Book { snapshot } => {
				let Some(coin) = snapshot.get("coin").and_then(Value::as_str).map(str::to_string) else {
					return;
				};
				if !self.is_desired(HydromancerChannel::L2Book, &coin) {
					return;
				}
				self.book_cache.set_price_sync(coin, snapshot);
				true
			}
			ParsedInboundFrame::Trades { trades } => {
				let mut by_coin: IndexMap<String, Vec<Value>, BuildHasherDefault<ahash::AHasher>> = IndexMap::default();
				{
					let state = self.state.lock();
					let desired = &state.desired[HydromancerChannel::Trades.index()];
					for trade in trades {
						let Some(coin) = trade.get("coin").and_then(Value::as_str) else {
							continue;
						};
						if !desired.contains(coin) {
							continue;
						}
						match by_coin.get_mut(coin) {
							Some(batch) => batch.push(trade),
							None => {
								by_coin.insert(coin.to_string(), vec![trade]);
							}
						}
					}
				}
				if by_coin.is_empty() {
					return;
				}
				for (coin, trades) in by_coin {
					self.trades_cache.set_price_sync(coin, Value::array(trades));
				}
				true
			}
		};
		if handled {
			self.tick_metrics.record(started.elapsed().as_secs_f64() * 1000.0, 1);
		}
	}
}

/// Listeners of one socket instance; the first close settles the connection.
struct ConnEvents {
	inner: Weak<Inner>,
	socket: Weak<dyn WsSocket>,
	closed: Mutex<Option<oneshot::Sender<()>>>,
}

impl WsEvents for ConnEvents {
	fn on_open(&self) {
		if let (Some(inner), Some(socket)) = (self.inner.upgrade(), self.socket.upgrade()) {
			inner.handle_open(socket);
		}
	}

	fn on_message(&self, raw: &str) {
		if let Some(inner) = self.inner.upgrade() {
			inner.handle_inbound_message(raw);
		}
	}

	fn on_error(&self) {
		if let Some(inner) = self.inner.upgrade() {
			inner.unhealthy.store(true, Ordering::Release);
			tracing::warn!(_name = VENUE, name = %inner.name, "Hydromancer WS error event");
		}
	}

	fn on_close(&self, code: u16, reason: &str, was_clean: bool) {
		let Some(inner) = self.inner.upgrade() else {
			return;
		};
		tracing::warn!(
			_name = VENUE,
			code = code,
			closeReason = %reason,
			wasClean = was_clean,
			"Hydromancer WS disconnected"
		);
		let Some(closed) = self.closed.lock().take() else {
			return;
		};
		inner.handle_disconnect();
		let _ = closed.send(());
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

async fn connect_loop(inner: Arc<Inner>) {
	let mut schedule = inner.schedule.driver();
	loop {
		tracing::info!(_name = VENUE, name = %inner.name, "Hydromancer WS connecting");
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

impl HydromancerWs {
	/// Spawns the connect loop (once). It owns reconnect with backoff and
	/// resubscribes on each open.
	pub fn start(&self) -> StartHandle {
		self.inner
			.started
			.get_or_init(|| {
				let handle = StartHandle::default();
				handle.push_task(tokio::spawn(connect_loop(self.inner.clone())).abort_handle());
				handle
			})
			.clone()
	}

	/// Adds the coin to the channel's desired set and sends a subscribe frame if connected. Idempotent.
	pub fn subscribe(&self, channel: HydromancerChannel, coin: &str) {
		if !self.inner.state.lock().desired[channel.index()].insert(coin.to_string()) {
			return;
		}
		self.inner.try_send(&self.inner.subscribe_frame(channel, coin));
	}

	/// Removes the coin from the channel's desired set and sends an unsubscribe frame if connected. Idempotent.
	pub fn unsubscribe(&self, channel: HydromancerChannel, coin: &str) {
		if !self.inner.state.lock().desired[channel.index()].shift_remove(coin) {
			return;
		}
		self.inner.try_send(&build_unsubscribe_frame(channel, coin));
	}

	/// True while the socket is disconnected, errored, or has a pending send failure.
	pub fn has_error(&self) -> bool {
		self.inner.unhealthy.load(Ordering::Acquire)
	}
}
