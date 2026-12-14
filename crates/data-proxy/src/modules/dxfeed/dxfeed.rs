use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use futures_util::future::join_all;
use indexmap::IndexMap;
use parking_lot::Mutex;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::dxlink::{
	AuthState, ChannelState, ClientEvent, ClientInput, ConnectionDetails, ConnectionState, DxLinkClient,
	DxLinkClientConfig, DxLinkFeed, FeedAcceptConfig, FeedContract, FeedOutput, Subscription, TimerOutcome,
	FEED_DATA_FORMAT_FULL,
};
use super::errors::FailedToHandleDxFeedRequestError;
use super::schema::extract_full_event_data_from_event;
use crate::config::config_parser::{Route, RouteKind};
use crate::config::dxfeed_module_config::{dxfeed_key, DxFeedModuleConfig};
use crate::constants::HAS_PRICE_KEY;
use crate::js::json::{stringify, Object, Value};
use crate::js::number::{js_trim, number_to_string};
use crate::modules::module::{FailedToHandleRequest, ModuleHandlers, ModuleRequest, ModuleResponse};
use crate::modules::shared::inbound_control::{fork_inbound_control, InboundControl};
use crate::modules::shared::json::spread_object;
use crate::modules::shared::now_millis;
use crate::modules::shared::price_cache::{create_price_cache, PriceCache, PriceCacheOptions};
use crate::modules::shared::tick_metrics::TickMetrics;
use crate::modules::shared::ws_transport::{TungsteniteTransport, WsTransport};
use crate::services::socket_health::{SocketHealthRegistry, SocketWatch};
use crate::utils::idle_cleanup::{fork_idle_cleanup, ForkIdleCleanupOptions, LastRequest};
use crate::utils::match_route_path::Params;
use crate::utils::replace_params::replace_params;

/// What the module's dxLink client is built with. Tests swap in a fake transport.
#[derive(Clone)]
pub struct DxFeedDeps {
	pub transport: Arc<dyn WsTransport>,
}

impl Default for DxFeedDeps {
	fn default() -> Self {
		DxFeedDeps {
			transport: TungsteniteTransport::shared(),
		}
	}
}

pub fn create(config: &DxFeedModuleConfig, health: &SocketHealthRegistry) -> Arc<dyn ModuleHandlers> {
	dxfeed_module_service(config, health, DxFeedDeps::default())
}

enum TickIssue {
	InvalidEvent(Value),
	Unsubscribed(String),
}

/// Everything that runs on the client task.
enum ActorEvent {
	Client(ClientInput),
	Revive { generation: u64 },
	Subscribe { symbol: String, event_type: String },
	Unsubscribe { key: String },
	#[cfg(test)]
	Inspect(tokio::sync::oneshot::Sender<DebugSnapshot>),
}

#[cfg(test)]
#[derive(Clone, Debug)]
pub struct DebugSnapshot {
	pub connection_state: ConnectionState,
	pub auth_state: AuthState,
	pub feed_id: u64,
	pub feed_channel_state: Option<ChannelState>,
	pub subscriptions: Vec<String>,
	pub revive_pending: bool,
}

type ActorSender = mpsc::UnboundedSender<ActorEvent>;

/// The dxLink client, the current feed and the subscription bookkeeping. The
/// JS listeners run here, in the order the client emitted them.
struct Core {
	config: Arc<DxFeedModuleConfig>,
	client: DxLinkClient,
	feed: DxLinkFeed,
	cache: Arc<PriceCache<String, Value>>,
	subscriptions: HashMap<String, u64>,
	subscription_id: u64,
	unsubscribe_by_key: HashMap<String, Subscription>,
	subscription_by_key: IndexMap<String, Subscription>,
	/// The server sends an AUTH_STATE during setup before it has checked our
	/// token, so only a later UNAUTHORIZED means the token was rejected.
	awaiting_setup_auth_state: bool,
	revive_timer: Option<(u64, JoinHandle<()>)>,
	revive_generation: u64,
	revive_attempt: u32,
	socket_watch: SocketWatch,
	inbound: InboundControl<TickIssue>,
	tick_metrics: TickMetrics,
	actor: ActorSender,
}

fn open_feed(client: &mut DxLinkClient, config: &DxFeedModuleConfig) -> DxLinkFeed {
	let mut feed = DxLinkFeed::new(client, FeedContract::Auto);
	feed.configure(
		client,
		FeedAcceptConfig {
			accept_aggregation_period: config.accept_aggregation_period,
			accept_data_format: Some(FEED_DATA_FORMAT_FULL),
			accept_event_fields: None,
		},
	);
	feed
}

impl Core {
	fn new(
		config: Arc<DxFeedModuleConfig>,
		health: &SocketHealthRegistry,
		transport: Arc<dyn WsTransport>,
		cache: Arc<PriceCache<String, Value>>,
		actor: ActorSender,
	) -> Core {
		let inbound = fork_inbound_control(|issue: TickIssue| match issue {
			TickIssue::InvalidEvent(event) => {
				tracing::error!(_name = "dxfeed", event = %stringify(&event), "Failed to extract symbol and type from event")
			}
			TickIssue::Unsubscribed(key) => {
				tracing::error!(_name = "dxfeed", key = %key, "Received event for unsubscribed key")
			}
		});

		let sink_actor = actor.clone();
		let mut client = DxLinkClient::new(
			DxLinkClientConfig {
				keepalive_interval: config.keepalive_interval.to_millis() / 1000.0,
				..DxLinkClientConfig::default()
			},
			transport,
			Arc::new(move |input| {
				let _ = sink_actor.send(ActorEvent::Client(input));
			}),
		);
		let socket_watch = health.track_module_socket(&config.name, "dxfeed");

		if let Some(token) = &config.dxfeed_auth_token {
			client.set_auth_token(token);
		}
		// Opening the feed's channel before connecting is indistinguishable from
		// the TS order: it is not requested until the client is authorized.
		let feed = open_feed(&mut client, &config);

		let mut core = Core {
			config: config.clone(),
			client,
			feed,
			cache,
			subscriptions: HashMap::new(),
			subscription_id: 0,
			unsubscribe_by_key: HashMap::new(),
			subscription_by_key: IndexMap::new(),
			awaiting_setup_auth_state: false,
			revive_timer: None,
			revive_generation: 0,
			revive_attempt: 0,
			socket_watch,
			inbound,
			tick_metrics: TickMetrics::new("dxfeed", &config.name),
			actor,
		};

		core.client.connect(&config.web_socket_url);
		core.dispatch();
		let state = core.client.connection_state();
		let details = core.client.connection_details().clone();
		core.apply_connection_state(state, &details);

		for subscription in &config.subscriptions {
			let key = dxfeed_key(&subscription.symbol, &subscription.event_type);
			core.subscriptions.insert(key, core.subscription_id);
			core.subscription_id += 1;
			core.subscribe_symbol(&subscription.symbol, &subscription.event_type);
		}
		core.dispatch();
		core
	}

	fn handle(&mut self, event: ActorEvent) {
		match event {
			ActorEvent::Client(ClientInput::Socket { id, event }) => self.client.handle_socket(id, event),
			ActorEvent::Client(ClientInput::Timer) => loop {
				match self.client.run_next_due_timer() {
					TimerOutcome::Idle => break,
					TimerOutcome::Ran => {}
					TimerOutcome::FeedProcessPendings(channel) => {
						if channel == self.feed.id {
							self.feed.process_pendings(&mut self.client);
						}
					}
				}
				self.dispatch();
			},
			ActorEvent::Revive { generation } => {
				if self.revive_timer.as_ref().is_some_and(|(current, _)| *current == generation) {
					self.revive_timer = None;
					self.revive();
				}
			}
			ActorEvent::Subscribe { symbol, event_type } => {
				let key = dxfeed_key(&symbol, &event_type);
				self.subscriptions.insert(key, self.subscription_id);
				self.subscription_id += 1;
				self.subscribe_symbol(&symbol, &event_type);
			}
			ActorEvent::Unsubscribe { key } => self.unsubscribe_by_composite_key(&key),
			#[cfg(test)]
			ActorEvent::Inspect(reply) => {
				let mut subscriptions: Vec<String> = self.subscriptions.keys().cloned().collect();
				subscriptions.sort();
				let _ = reply.send(DebugSnapshot {
					connection_state: self.client.connection_state(),
					auth_state: self.client.auth_state(),
					feed_id: self.feed.id,
					feed_channel_state: self.client.channel_state(self.feed.id),
					subscriptions,
					revive_pending: self.revive_timer.is_some(),
				});
			}
		}
		self.dispatch();
	}

	/// Delivers the client's queued listener calls.
	fn dispatch(&mut self) {
		while let Some(event) = self.client.next_event() {
			match event {
				ClientEvent::ConnectionState { state, details, .. } => self.apply_connection_state(state, &details),
				ClientEvent::AuthState {
					state,
					connection_state,
					..
				} => self.on_auth_state(state, connection_state),
				ClientEvent::Error(error) => {
					tracing::error!(_name = "dxfeed", error = %stringify(&error.to_value()), "dxFeed error")
				}
				ClientEvent::ChannelState { channel, state, .. } => {
					if channel == self.feed.id {
						self.feed.process_status(&mut self.client, state);
						self.on_feed_channel_state(state);
					}
				}
				ClientEvent::ChannelMessage { channel, message } => {
					if channel != self.feed.id {
						continue;
					}
					match self.feed.process_message(&message) {
						Some(FeedOutput::Config(feed_config)) => tracing::info!(
							_name = "dxfeed",
							config = %stringify(&feed_config.to_value()),
							"dxFeed feed config"
						),
						Some(FeedOutput::Events(events)) => self.on_feed_events(&events),
						None => {}
					}
				}
				ClientEvent::ChannelError { channel, error } => {
					if channel == self.feed.id {
						self.feed.process_error(&error);
					}
				}
			}
		}
	}

	fn apply_connection_state(&mut self, state: ConnectionState, details: &ConnectionDetails) {
		if state == ConnectionState::Connected {
			self.socket_watch.connected();
		} else {
			self.socket_watch.disconnected();
			if state == ConnectionState::Connecting {
				self.awaiting_setup_auth_state = true;
			}
			if state == ConnectionState::NotConnected {
				self.schedule_revive("client disconnected");
			}
		}
		let server_version = details.server_version.as_ref().map(stringify);
		let server_version = server_version.as_deref().unwrap_or("undefined");
		if state == ConnectionState::NotConnected {
			tracing::warn!(
				_name = "dxfeed",
				state = state.as_str(),
				webSocketUrl = %self.config.web_socket_url,
				protocolVersion = details.protocol_version,
				clientVersion = details.client_version,
				serverVersion = %server_version,
				"dxFeed connection state"
			);
		} else {
			tracing::info!(
				_name = "dxfeed",
				state = state.as_str(),
				webSocketUrl = %self.config.web_socket_url,
				protocolVersion = details.protocol_version,
				clientVersion = details.client_version,
				serverVersion = %server_version,
				"dxFeed connection state"
			);
		}
	}

	fn on_auth_state(&mut self, state: AuthState, connection_state: ConnectionState) {
		let mut rejected = false;
		if state != AuthState::Authorizing {
			rejected = state == AuthState::Unauthorized
				&& !self.awaiting_setup_auth_state
				&& connection_state != ConnectionState::NotConnected;
			self.awaiting_setup_auth_state = false;
		}
		if rejected {
			tracing::warn!(_name = "dxfeed", state = state.as_str(), "dxFeed auth token rejected");
		} else {
			tracing::info!(_name = "dxfeed", state = state.as_str(), "dxFeed auth state");
		}
	}

	fn on_feed_channel_state(&mut self, state: ChannelState) {
		if state == ChannelState::Opened {
			self.revive_attempt = 0;
			tracing::info!(_name = "dxfeed", state = state.as_str(), "dxFeed feed channel state");
		} else {
			tracing::warn!(_name = "dxfeed", state = state.as_str(), "dxFeed feed channel state");
		}
		if state == ChannelState::Closed {
			self.schedule_revive("feed channel closed");
		}
	}

	fn on_feed_events(&mut self, events: &[Value]) {
		let started = Instant::now();
		let mut applied = 0u64;
		for event in events {
			let Some(event_data) = extract_full_event_data_from_event(event) else {
				self.inbound.offer(TickIssue::InvalidEvent(event.clone()));
				continue;
			};
			let key = dxfeed_key(&event_data.symbol, event_data.event_type);
			if !self.subscriptions.contains_key(&key) {
				self.inbound.offer(TickIssue::Unsubscribed(key));
				continue;
			}
			self.cache.set_price_sync(key, event_data.data);
			applied += 1;
		}
		self.tick_metrics.record(started.elapsed().as_secs_f64() * 1000.0, applied);
	}

	/// The client reconnects by itself while it stays authorized. Only step in
	/// once it has given up (NOT_CONNECTED, which also drops the auth token)
	/// or the server has closed the feed channel, which the client never reopens.
	fn revive(&mut self) {
		if self.client.channel_state(self.feed.id) == Some(ChannelState::Closed) {
			self.feed = open_feed(&mut self.client, &self.config);
			for subscription in self.subscription_by_key.values() {
				self.feed.add_subscriptions(&mut self.client, std::slice::from_ref(subscription));
			}
		}
		if self.client.connection_state() == ConnectionState::NotConnected {
			if let Some(token) = &self.config.dxfeed_auth_token {
				self.client.set_auth_token(token);
			}
			self.client.connect(&self.config.web_socket_url);
		}
	}

	fn schedule_revive(&mut self, reason: &str) {
		if self.revive_timer.is_some() {
			return;
		}
		let delay_ms = 30_000u64.min(1000 * 2u64.pow(self.revive_attempt.min(5)));
		self.revive_attempt += 1;
		tracing::warn!(_name = "dxfeed", reason, delayMs = delay_ms, "dxFeed connection failed; reconnecting");
		self.revive_generation += 1;
		let generation = self.revive_generation;
		let actor = self.actor.clone();
		let handle = tokio::spawn(async move {
			tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
			let _ = actor.send(ActorEvent::Revive { generation });
		});
		self.revive_timer = Some((generation, handle));
	}

	fn subscribe_symbol(&mut self, symbol: &str, event_type: &str) {
		let key = dxfeed_key(symbol, event_type);
		if self.unsubscribe_by_key.contains_key(&key) {
			return;
		}
		tracing::info!(_name = "dxfeed", "Subscribing to dxFeed symbol {symbol} ({event_type})");
		let subscription = Subscription {
			event_type: event_type.to_string(),
			symbol: symbol.to_string(),
		};
		self.subscription_by_key.insert(key.clone(), subscription.clone());
		self.feed.add_subscriptions(&mut self.client, std::slice::from_ref(&subscription));
		self.unsubscribe_by_key.insert(key, subscription);
	}

	fn unsubscribe_by_composite_key(&mut self, key: &str) {
		if let Some(subscription) = self.unsubscribe_by_key.remove(key) {
			self.feed.remove_subscriptions(&mut self.client, std::slice::from_ref(&subscription));
			self.subscription_by_key.shift_remove(key);
			self.subscriptions.remove(key);
		}
	}
}

async fn run_core(mut core: Core, mut events: mpsc::UnboundedReceiver<ActorEvent>) {
	while let Some(event) = events.recv().await {
		core.handle(event);
	}
}

/// `DxFeedModuleService(config, health)`.
pub struct DxFeedModule {
	config: Arc<DxFeedModuleConfig>,
	cache: Arc<PriceCache<String, Value>>,
	last_request_by_key: LastRequest<String>,
	new_subscription_requests: mpsc::UnboundedSender<(String, String)>,
	pending_subscription_requests: Mutex<Option<mpsc::UnboundedReceiver<(String, String)>>>,
	actor: ActorSender,
}

/// Must be called inside a tokio runtime: the client connects right away.
pub fn dxfeed_module_service(
	config: &DxFeedModuleConfig,
	health: &SocketHealthRegistry,
	deps: DxFeedDeps,
) -> Arc<DxFeedModule> {
	tracing::info!(
		_name = "dxfeed",
		name = %config.name,
		webSocketUrl = %config.web_socket_url,
		"Initializing dxFeed module"
	);
	let config = Arc::new(config.clone());
	let cache = create_price_cache(PriceCacheOptions {
		ttl: Some(config.price_cache_ttl),
		timeout: Some(config.price_wait_timeout),
		apply: None,
	});
	let (new_subscription_requests, pending) = mpsc::unbounded_channel();
	let (actor, actor_events) = mpsc::unbounded_channel();
	let core = Core::new(config.clone(), health, deps.transport, cache.clone(), actor.clone());
	tokio::spawn(run_core(core, actor_events));

	Arc::new(DxFeedModule {
		config,
		cache,
		last_request_by_key: Default::default(),
		new_subscription_requests,
		pending_subscription_requests: Mutex::new(Some(pending)),
		actor,
	})
}

impl DxFeedModule {
	pub fn cache(&self) -> &Arc<PriceCache<String, Value>> {
		&self.cache
	}

	#[cfg(test)]
	pub async fn debug_snapshot(&self) -> DebugSnapshot {
		let (reply, snapshot) = tokio::sync::oneshot::channel();
		let _ = self.actor.send(ActorEvent::Inspect(reply));
		snapshot.await.expect("dxFeed client task stopped")
	}

	async fn respond(&self, route: &Route, params: &Params) -> ModuleResponse {
		let RouteKind::DxFeed {
			fetch_from_module,
			event_type,
		} = &route.kind
		else {
			let error = FailedToHandleRequest {
				msg: "Route is not a dxFeed module".into(),
			};
			return ModuleResponse::error(&error, 500);
		};

		tracing::debug!(path = %route.base.path, params = ?params, "Handling dxFeed request");

		let replaced = replace_params(fetch_from_module, Some(params));
		let symbols: Vec<&str> = replaced.split(',').map(js_trim).filter(|symbol| !symbol.is_empty()).collect();

		if symbols.len() as f64 > self.config.max_feeds_per_request {
			let error = FailedToHandleDxFeedRequestError {
				error: format!(
					"Too many symbols requested, max is {} but got {}",
					number_to_string(self.config.max_feeds_per_request),
					symbols.len()
				),
			};
			return ModuleResponse::error(&error, FailedToHandleDxFeedRequestError::STATUS);
		}

		let now = now_millis();
		let keys: Vec<String> = symbols
			.iter()
			.map(|symbol| {
				let key = dxfeed_key(symbol, event_type);
				let mut last_request = self.last_request_by_key.lock();
				if !last_request.contains_key(&key) {
					let _ = self.new_subscription_requests.send((symbol.to_string(), event_type.clone()));
				}
				last_request.insert(key.clone(), now);
				key
			})
			.collect();

		let results = join_all(keys.iter().map(|key| self.cache.get_or_wait_price(key))).await;

		let mut prices = Vec::with_capacity(symbols.len());
		let mut unavailable: Vec<Value> = Vec::new();
		for (symbol, price) in symbols.iter().zip(results) {
			let price = match price {
				None => {
					unavailable.push(Value::from(*symbol));
					let mut price = Object::with_capacity(3);
					price.insert("symbol", Value::from(*symbol));
					price.insert(HAS_PRICE_KEY, Value::Bool(false));
					price.insert("type", Value::from(event_type.as_str()));
					price
				}
				Some(price) => {
					let mut price = spread_object(&price);
					price.insert(HAS_PRICE_KEY, Value::Bool(true));
					price
				}
			};
			prices.push(Value::object(price));
		}

		if !unavailable.is_empty() {
			let symbols = stringify(&Value::array(unavailable));
			tracing::warn!(
				symbols = %symbols,
				eventType = %event_type,
				"dxFeed price unavailable"
			);
		}

		ModuleResponse::text(200, stringify(&Value::array(prices)))
	}
}

#[async_trait]
impl ModuleHandlers for DxFeedModule {
	async fn start(&self) {
		tracing::info!(_name = "dxfeed", "Starting dxFeed module");

		if let Some(mut requests) = self.pending_subscription_requests.lock().take() {
			let actor = self.actor.clone();
			let last_request = self.last_request_by_key.clone();
			tokio::spawn(async move {
				while let Some((symbol, event_type)) = requests.recv().await {
					tracing::info!(_name = "dxfeed", "Subscribing to dxFeed symbol {symbol} ({event_type})");
					last_request.lock().insert(dxfeed_key(&symbol, &event_type), now_millis());
					let _ = actor.send(ActorEvent::Subscribe { symbol, event_type });
				}
			});
		}

		let cache = self.cache.clone();
		let actor = self.actor.clone();
		fork_idle_cleanup(ForkIdleCleanupOptions {
			last_request: self.last_request_by_key.clone(),
			ttl: self.config.subscriptions_cleanup_ttl,
			interval: self.config.subscriptions_cleanup_interval,
			on_expire: move |key: String| {
				tracing::info!(_name = "dxfeed", key = %key, "Cleaning up idle dxFeed subscription");
				cache.delete_price(&key);
				let _ = actor.send(ActorEvent::Unsubscribe { key });
				std::future::ready(Ok(()))
			},
		});
	}

	async fn handle_request(&self, route: &Route, params: &Params, _request: &ModuleRequest) -> ModuleResponse {
		self.respond(route, params).await
	}
}

#[cfg(test)]
#[path = "dxfeed_tests.rs"]
mod tests;
