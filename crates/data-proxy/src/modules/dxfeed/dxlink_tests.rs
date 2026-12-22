use std::time::Duration as StdDuration;

use tokio::sync::mpsc;

use super::*;
use crate::modules::shared::fake_websocket::{FakeTransport, FakeWebSocket};

const URL: &str = "wss://dxlink.test/ws";
const CLIENT_SETUP: &str =
	r#"{"type":"SETUP","channel":0,"version":"0.1-DXF-JS/0.8.1","keepaliveTimeout":60,"acceptKeepaliveTimeout":60}"#;
const SERVER_SETUP: &str =
	r#"{"type":"SETUP","channel":0,"version":"1.0-server","keepaliveTimeout":60,"acceptKeepaliveTimeout":60}"#;
const AUTHORIZED: &str = r#"{"type":"AUTH_STATE","channel":0,"state":"AUTHORIZED"}"#;
const UNAUTHORIZED: &str = r#"{"type":"AUTH_STATE","channel":0,"state":"UNAUTHORIZED"}"#;
const KEEPALIVE: &str = r#"{"type":"KEEPALIVE","channel":0}"#;
const CHANNEL_REQUEST_1: &str =
	r#"{"type":"CHANNEL_REQUEST","channel":1,"service":"FEED","parameters":{"contract":"AUTO"}}"#;

/// Owns a client (and optionally a feed) and plays the owning task's role.
struct Harness {
	client: DxLinkClient,
	feed: Option<DxLinkFeed>,
	inputs: mpsc::UnboundedReceiver<ClientInput>,
	transport: Arc<FakeTransport>,
	events: Vec<ClientEvent>,
	outputs: Vec<FeedOutput>,
}

impl Harness {
	fn new() -> Harness {
		let (sender, inputs) = mpsc::unbounded_channel();
		let transport = FakeTransport::new();
		let client = DxLinkClient::new(
			DxLinkClientConfig::default(),
			transport.clone(),
			Arc::new(move |input| {
				let _ = sender.send(input);
			}),
		);
		Harness {
			client,
			feed: None,
			inputs,
			transport,
			events: Vec::new(),
			outputs: Vec::new(),
		}
	}

	fn with_feed(accept: FeedAcceptConfig) -> Harness {
		let mut harness = Harness::new();
		let mut feed = DxLinkFeed::new(&mut harness.client, FeedContract::Auto);
		feed.configure(&mut harness.client, accept);
		harness.feed = Some(feed);
		harness
	}

	fn drain(&mut self) {
		while let Some(event) = self.client.next_event() {
			if let Some(feed) = self.feed.as_mut() {
				match &event {
					ClientEvent::ChannelState { channel, state, .. } if *channel == feed.id => {
						feed.process_status(&mut self.client, *state)
					}
					ClientEvent::ChannelMessage { channel, message } if *channel == feed.id => {
						if let Some(output) = feed.process_message(message) {
							self.outputs.push(output);
						}
					}
					_ => {}
				}
			}
			self.events.push(event);
		}
	}

	fn pump(&mut self) {
		self.drain();
		while let Ok(input) = self.inputs.try_recv() {
			match input {
				ClientInput::Socket { id, event } => self.client.handle_socket(id, event),
				ClientInput::Timer => loop {
					match self.client.run_next_due_timer() {
						TimerOutcome::Idle => break,
						TimerOutcome::Ran => {}
						TimerOutcome::FeedProcessPendings(channel) => {
							if let Some(feed) = self.feed.as_mut().filter(|feed| feed.id == channel) {
								feed.process_pendings(&mut self.client);
							}
						}
					}
					self.drain();
				},
			}
			self.drain();
		}
	}

	async fn settle(&mut self) {
		for _ in 0..20 {
			tokio::task::yield_now().await;
		}
		self.pump();
	}

	async fn advance(&mut self, ms: u64) {
		tokio::time::advance(StdDuration::from_millis(ms)).await;
		self.settle().await;
	}

	fn socket(&self, index: usize) -> Arc<FakeWebSocket> {
		self.transport.instance(index)
	}

	async fn server(&mut self, index: usize, frame: &str) {
		self.socket(index).trigger_message(frame);
		self.settle().await;
	}

	async fn open(&mut self, index: usize) {
		self.socket(index).trigger_open();
		self.settle().await;
	}

	/// Connects and completes SETUP + AUTH_STATE on a fresh socket.
	async fn authorize(&mut self, index: usize) {
		self.open(index).await;
		self.server(index, SERVER_SETUP).await;
		self.server(index, AUTHORIZED).await;
	}

	fn take_events(&mut self) -> Vec<ClientEvent> {
		std::mem::take(&mut self.events)
	}
}

fn connection_states(events: &[ClientEvent]) -> Vec<ConnectionState> {
	events
		.iter()
		.filter_map(|event| match event {
			ClientEvent::ConnectionState { state, .. } => Some(*state),
			_ => None,
		})
		.collect()
}

fn auth_states(events: &[ClientEvent]) -> Vec<(AuthState, ConnectionState)> {
	events
		.iter()
		.filter_map(|event| match event {
			ClientEvent::AuthState {
				state,
				connection_state,
				..
			} => Some((*state, *connection_state)),
			_ => None,
		})
		.collect()
}

fn errors(events: &[ClientEvent]) -> Vec<String> {
	events
		.iter()
		.filter_map(|event| match event {
			ClientEvent::Error(error) => Some(stringify(&error.to_value())),
			_ => None,
		})
		.collect()
}

fn channel_states(events: &[ClientEvent]) -> Vec<(u64, ChannelState)> {
	events
		.iter()
		.filter_map(|event| match event {
			ClientEvent::ChannelState { channel, state, .. } => Some((*channel, *state)),
			_ => None,
		})
		.collect()
}

fn sent_types(socket: &FakeWebSocket) -> Vec<String> {
	socket
		.sent()
		.iter()
		.map(|frame| parse(frame).unwrap().get("type").and_then(Value::as_str).unwrap().to_string())
		.collect()
}

fn subscribe(symbol: &str) -> Subscription {
	Subscription {
		event_type: "Quote".into(),
		symbol: symbol.into(),
	}
}

fn full_format() -> FeedAcceptConfig {
	FeedAcceptConfig {
		accept_aggregation_period: None,
		accept_data_format: Some(FEED_DATA_FORMAT_FULL),
		accept_event_fields: None,
	}
}

// --- connection ---

#[tokio::test(start_paused = true)]
async fn connect_sends_setup_once_the_socket_opens_and_connects_on_server_setup() {
	let mut h = Harness::new();
	h.client.connect(URL);
	h.settle().await;
	assert_eq!(connection_states(&h.take_events()), vec![ConnectionState::Connecting]);
	assert_eq!(h.transport.len(), 1);
	assert_eq!(h.socket(0).url, URL);

	h.open(0).await;
	assert_eq!(h.socket(0).sent(), vec![CLIENT_SETUP.to_string()]);

	h.server(0, SERVER_SETUP).await;
	assert_eq!(connection_states(&h.take_events()), vec![ConnectionState::Connected]);
	let details = h.client.connection_details();
	assert_eq!(details.server_version.as_ref().and_then(Value::as_str), Some("1.0-server"));
	assert_eq!(details.client_keepalive_timeout, Some(60.0));

	h.server(0, AUTHORIZED).await;
	assert_eq!(auth_states(&h.take_events()), vec![(AuthState::Authorized, ConnectionState::Connected)]);

	// Connecting to the same URL again is a no-op.
	h.client.connect(URL);
	h.settle().await;
	assert_eq!(h.transport.len(), 1);
	assert!(h.take_events().is_empty());
}

#[tokio::test(start_paused = true)]
async fn sends_the_auth_token_after_setup_and_waits_for_authorized() {
	let mut h = Harness::new();
	h.client.set_auth_token("secret");
	h.client.connect(URL);
	h.open(0).await;
	assert_eq!(
		h.socket(0).sent(),
		vec![CLIENT_SETUP.to_string(), r#"{"type":"AUTH","channel":0,"token":"secret"}"#.to_string()]
	);
	assert_eq!(auth_states(&h.take_events()), vec![(AuthState::Authorizing, ConnectionState::Connecting)]);

	// With a token, SETUP does not mark the connection as connected.
	h.server(0, SERVER_SETUP).await;
	assert_eq!(h.client.connection_state(), ConnectionState::Connecting);

	h.server(0, UNAUTHORIZED).await;
	assert_eq!(auth_states(&h.take_events()), vec![(AuthState::Unauthorized, ConnectionState::Connecting)]);

	h.server(0, AUTHORIZED).await;
	let events = h.take_events();
	assert_eq!(connection_states(&events), vec![ConnectionState::Connected]);
	assert_eq!(auth_states(&events), vec![(AuthState::Authorized, ConnectionState::Connected)]);
}

#[tokio::test(start_paused = true)]
async fn a_later_unauthorized_drops_the_token_and_a_close_then_disconnects() {
	let mut h = Harness::new();
	h.client.set_auth_token("secret");
	h.client.connect(URL);
	h.open(0).await;
	h.server(0, SERVER_SETUP).await;
	h.server(0, UNAUTHORIZED).await;
	h.server(0, UNAUTHORIZED).await;
	h.take_events();

	h.socket(0).trigger_close(1000, "bye", true);
	h.settle().await;
	let events = h.take_events();
	assert_eq!(errors(&events), vec![r#"{"type":"UNKNOWN","message":"bye"}"#.to_string()]);
	assert_eq!(connection_states(&events), vec![ConnectionState::NotConnected]);
	assert_eq!(auth_states(&events), vec![(AuthState::Unauthorized, ConnectionState::NotConnected)]);

	h.advance(10_000).await;
	assert_eq!(h.transport.len(), 1);

	h.client.connect(URL);
	h.open(1).await;
	assert_eq!(h.socket(1).sent(), vec![CLIENT_SETUP.to_string()]);
}

#[tokio::test(start_paused = true)]
async fn a_close_before_authorization_disconnects_instead_of_reconnecting() {
	let mut h = Harness::new();
	h.client.connect(URL);
	h.socket(0).trigger_error();
	h.settle().await;
	let events = h.take_events();
	assert_eq!(errors(&events), vec![r#"{"type":"UNKNOWN","message":"Unable to connect"}"#.to_string()]);
	assert_eq!(
		connection_states(&events),
		vec![ConnectionState::Connecting, ConnectionState::NotConnected]
	);
	h.advance(5_000).await;
	assert_eq!(h.transport.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn reconnects_after_attempts_times_one_second_while_authorized_and_re_requests_channels() {
	let mut h = Harness::new();
	h.client.connect(URL);
	h.authorize(0).await;
	let channel = h.client.open_channel("FEED", {
		let mut parameters = Object::new();
		parameters.insert("contract", Value::from("AUTO"));
		parameters
	});
	assert_eq!(channel, 1);
	h.settle().await;
	assert_eq!(h.socket(0).sent().last().unwrap(), CHANNEL_REQUEST_1);
	h.server(0, r#"{"type":"CHANNEL_OPENED","channel":1,"service":"FEED","parameters":{"contract":"AUTO"}}"#).await;
	assert_eq!(h.client.channel_state(1), Some(ChannelState::Opened));
	h.take_events();

	h.socket(0).trigger_close(1006, "", false);
	h.settle().await;
	let events = h.take_events();
	assert_eq!(connection_states(&events), vec![ConnectionState::Connecting]);
	assert_eq!(channel_states(&events), vec![(1, ChannelState::Requested)]);

	h.advance(999).await;
	assert_eq!(h.transport.len(), 1);
	h.advance(1).await;
	assert_eq!(h.transport.len(), 2);

	// Still authorized, so a failed attempt backs off by another second.
	h.socket(1).trigger_error();
	h.settle().await;
	assert_eq!(h.client.connection_state(), ConnectionState::Connecting);
	h.advance(1_999).await;
	assert_eq!(h.transport.len(), 2);
	h.advance(1).await;
	assert_eq!(h.transport.len(), 3);

	h.authorize(2).await;
	assert_eq!(h.client.connection_state(), ConnectionState::Connected);
	assert_eq!(
		h.socket(2).sent(),
		vec![CLIENT_SETUP.to_string(), CHANNEL_REQUEST_1.to_string()]
	);

	// SETUP reset the attempt counter.
	h.socket(2).trigger_close(1006, "", false);
	h.settle().await;
	h.advance(1_000).await;
	assert_eq!(h.transport.len(), 4);
}

#[tokio::test(start_paused = true)]
async fn missing_setup_times_out_after_ten_seconds_and_reconnects() {
	let mut h = Harness::new();
	h.client.connect(URL);
	h.open(0).await;
	h.take_events();

	h.advance(9_999).await;
	assert_eq!(h.socket(0).sent().len(), 1);
	h.advance(1).await;
	assert_eq!(
		h.socket(0).sent()[1],
		r#"{"type":"ERROR","channel":0,"error":"TIMEOUT","message":"No setup message received for 10s"}"#
	);
	// The auth-state timeout was cleared by the reconnect.
	assert_eq!(h.socket(0).sent().len(), 2);
	assert_eq!(
		errors(&h.take_events()),
		vec![r#"{"type":"TIMEOUT","message":"No setup message received for 10s from server"}"#.to_string()]
	);
	assert_eq!(h.client.connection_state(), ConnectionState::Connecting);
	h.advance(1_000).await;
	assert_eq!(h.transport.len(), 2);
}

#[tokio::test(start_paused = true)]
async fn missing_auth_state_times_out_after_ten_seconds() {
	let mut h = Harness::new();
	h.client.connect(URL);
	h.open(0).await;
	h.server(0, SERVER_SETUP).await;
	h.advance(10_000).await;
	assert_eq!(
		h.socket(0).sent()[1],
		r#"{"type":"ERROR","channel":0,"error":"TIMEOUT","message":"No auth state message received for 10s"}"#
	);
	assert_eq!(h.client.connection_state(), ConnectionState::Connecting);
}

#[tokio::test(start_paused = true)]
async fn sends_keepalives_every_interval_and_reconnects_when_the_server_goes_quiet() {
	let mut h = Harness::new();
	h.client.connect(URL);
	h.authorize(0).await;
	h.socket(0).clear_sent();

	h.advance(30_000).await;
	assert_eq!(h.socket(0).sent(), vec![KEEPALIVE.to_string()]);

	// A server frame inside the window pushes the timeout check out.
	h.advance(20_000).await;
	h.server(0, KEEPALIVE).await;
	h.advance(10_000).await;
	assert_eq!(sent_types(&h.socket(0)), vec!["KEEPALIVE", "KEEPALIVE"]);
	assert_eq!(h.client.connection_state(), ConnectionState::Connected);

	h.advance(30_000).await;
	h.advance(20_000).await;
	let sent = h.socket(0).sent();
	assert_eq!(
		sent.last().unwrap(),
		r#"{"type":"ERROR","channel":0,"error":"TIMEOUT","message":"No keepalive received for 60000ms"}"#
	);
	assert_eq!(h.client.connection_state(), ConnectionState::Connecting);
}

#[tokio::test(start_paused = true)]
async fn uses_the_configured_keepalive_interval() {
	let (sender, inputs) = mpsc::unbounded_channel();
	let transport = FakeTransport::new();
	let client = DxLinkClient::new(
		DxLinkClientConfig {
			keepalive_interval: 5.0,
			..DxLinkClientConfig::default()
		},
		transport.clone(),
		Arc::new(move |input| {
			let _ = sender.send(input);
		}),
	);
	let mut h = Harness {
		client,
		feed: None,
		inputs,
		transport,
		events: Vec::new(),
		outputs: Vec::new(),
	};
	h.client.connect(URL);
	h.authorize(0).await;
	h.socket(0).clear_sent();
	h.advance(4_999).await;
	assert!(h.socket(0).sent().is_empty());
	h.advance(1).await;
	assert_eq!(h.socket(0).sent(), vec![KEEPALIVE.to_string()]);
}

#[tokio::test(start_paused = true)]
async fn channel_ids_are_odd_and_requests_wait_for_authorization() {
	let mut h = Harness::new();
	assert_eq!(h.client.open_channel("FEED", Object::new()), 1);
	assert_eq!(h.client.open_channel("FEED", Object::new()), 3);
	h.client.connect(URL);
	h.open(0).await;
	h.server(0, SERVER_SETUP).await;
	assert_eq!(h.socket(0).sent().len(), 1);
	h.server(0, AUTHORIZED).await;
	assert_eq!(
		h.socket(0).sent()[1..],
		[
			r#"{"type":"CHANNEL_REQUEST","channel":1,"service":"FEED","parameters":{}}"#.to_string(),
			r#"{"type":"CHANNEL_REQUEST","channel":3,"service":"FEED","parameters":{}}"#.to_string(),
		]
	);

	h.server(0, r#"{"type":"CHANNEL_CLOSED","channel":3}"#).await;
	assert_eq!(h.client.channel_state(3), Some(ChannelState::Closed));

	// Closed channels are dropped, not re-requested, on the next authorization.
	h.socket(0).trigger_close(1006, "", false);
	h.settle().await;
	h.advance(1_000).await;
	h.authorize(1).await;
	assert_eq!(
		h.socket(1).sent()[1..],
		[r#"{"type":"CHANNEL_REQUEST","channel":1,"service":"FEED","parameters":{}}"#.to_string()]
	);
	assert_eq!(h.client.channel_state(3), None);
}

#[tokio::test(start_paused = true)]
async fn ignores_malformed_frames_and_unknown_channels() {
	let mut h = Harness::with_feed(full_format());
	h.client.connect(URL);
	h.authorize(0).await;
	h.take_events();
	for frame in [
		"not json",
		"null",
		"[]",
		"1",
		r#"{"type":1,"channel":0}"#,
		r#"{"type":"SETUP"}"#,
		r#"{"type":"FEED_DATA","channel":7,"data":[]}"#,
		r#"{"type":"FEED_DATA","channel":1.5,"data":[]}"#,
		r#"{"type":"AUTH","channel":0}"#,
		r#"{"type":"WHATEVER","channel":0}"#,
	] {
		h.server(0, frame).await;
	}
	assert!(h.take_events().is_empty());
	assert!(h.outputs.is_empty());
}

#[tokio::test(start_paused = true)]
async fn server_errors_are_published() {
	let mut h = Harness::new();
	h.client.connect(URL);
	h.authorize(0).await;
	h.take_events();
	h.server(0, r#"{"type":"ERROR","channel":0,"error":"BAD_ACTION","message":"nope"}"#).await;
	assert_eq!(errors(&h.take_events()), vec![r#"{"type":"BAD_ACTION","message":"nope"}"#.to_string()]);
}

// --- FEED ---

async fn opened_feed(accept: FeedAcceptConfig) -> Harness {
	let mut h = Harness::with_feed(accept);
	h.client.connect(URL);
	h.authorize(0).await;
	h.server(0, r#"{"type":"CHANNEL_OPENED","channel":1,"service":"FEED","parameters":{"contract":"AUTO"}}"#).await;
	h.socket(0).clear_sent();
	h.take_events();
	h
}

fn feed(h: &mut Harness) -> (&mut DxLinkFeed, &mut DxLinkClient) {
	(h.feed.as_mut().unwrap(), &mut h.client)
}

#[tokio::test(start_paused = true)]
async fn feed_sends_setup_and_resubscribes_with_reset_once_the_channel_opens() {
	let mut h = Harness::with_feed(FeedAcceptConfig {
		accept_aggregation_period: Some(1.0),
		..full_format()
	});
	let (f, c) = feed(&mut h);
	f.add_subscriptions(c, &[subscribe("AAPL")]);
	h.advance(100).await;

	h.client.connect(URL);
	h.authorize(0).await;
	assert_eq!(h.socket(0).sent()[1], CHANNEL_REQUEST_1);
	h.socket(0).clear_sent();

	h.server(0, r#"{"type":"CHANNEL_OPENED","channel":1,"service":"FEED","parameters":{"contract":"AUTO"}}"#).await;
	assert_eq!(
		h.socket(0).sent(),
		vec![
			r#"{"type":"FEED_SETUP","channel":1,"acceptAggregationPeriod":1,"acceptDataFormat":"FULL"}"#.to_string(),
			r#"{"type":"FEED_SUBSCRIPTION","channel":1,"reset":true,"add":[{"type":"Quote","symbol":"AAPL"}]}"#
				.to_string(),
		]
	);
}

#[tokio::test(start_paused = true)]
async fn feed_batches_subscription_changes_for_100ms() {
	let mut h = opened_feed(full_format()).await;
	let (f, c) = feed(&mut h);
	f.add_subscriptions(c, &[subscribe("AAPL")]);
	h.advance(50).await;
	let (f, c) = feed(&mut h);
	f.add_subscriptions(c, &[subscribe("MSFT"), subscribe("AAPL")]);
	h.advance(49).await;
	assert!(h.socket(0).sent().is_empty());
	h.advance(1).await;
	assert_eq!(
		h.socket(0).sent(),
		vec![r#"{"type":"FEED_SUBSCRIPTION","channel":1,"add":[{"type":"Quote","symbol":"AAPL"},{"type":"Quote","symbol":"MSFT"}]}"#.to_string()]
	);
	h.socket(0).clear_sent();

	let (f, c) = feed(&mut h);
	f.add_subscriptions(c, &[subscribe("TSLA")]);
	f.remove_subscriptions(c, &[subscribe("TSLA"), subscribe("AAPL")]);
	h.advance(100).await;
	assert_eq!(
		h.socket(0).sent(),
		vec![r#"{"type":"FEED_SUBSCRIPTION","channel":1,"remove":[{"type":"Quote","symbol":"TSLA"},{"type":"Quote","symbol":"AAPL"}]}"#.to_string()]
	);
	let active: Vec<String> = h.feed.as_ref().unwrap().subscriptions().map(Subscription::key).collect();
	assert_eq!(active, vec!["Quote:MSFT".to_string()]);
	h.socket(0).clear_sent();

	let (f, c) = feed(&mut h);
	f.clear_subscriptions(c);
	h.advance(100).await;
	assert_eq!(h.socket(0).sent(), vec![r#"{"type":"FEED_SUBSCRIPTION","channel":1,"reset":true}"#.to_string()]);
}

#[tokio::test(start_paused = true)]
async fn feed_setup_is_sent_for_new_event_types_until_the_server_config_matches() {
	let mut h = opened_feed(FeedAcceptConfig {
		accept_aggregation_period: Some(0.5),
		..full_format()
	})
	.await;
	let (f, c) = feed(&mut h);
	f.add_subscriptions(c, &[subscribe("AAPL")]);
	h.advance(100).await;
	assert_eq!(
		h.socket(0).sent(),
		vec![
			r#"{"type":"FEED_SETUP","channel":1,"acceptAggregationPeriod":0.5,"acceptDataFormat":"FULL"}"#.to_string(),
			r#"{"type":"FEED_SUBSCRIPTION","channel":1,"add":[{"type":"Quote","symbol":"AAPL"}]}"#.to_string(),
		]
	);
	h.socket(0).clear_sent();

	h.server(0, r#"{"type":"FEED_CONFIG","channel":1,"aggregationPeriod":0.5,"dataFormat":"FULL"}"#).await;
	let FeedOutput::Config(config) = &h.outputs[0] else {
		panic!("expected a config")
	};
	assert_eq!(stringify(&config.to_value()), r#"{"aggregationPeriod":0.5,"dataFormat":"FULL","eventFields":{}}"#);

	let (f, c) = feed(&mut h);
	f.add_subscriptions(
		c,
		&[Subscription {
			event_type: "Trade".into(),
			symbol: "AAPL".into(),
		}],
	);
	h.advance(100).await;
	assert_eq!(sent_types(&h.socket(0)), vec!["FEED_SUBSCRIPTION"]);
}

#[tokio::test(start_paused = true)]
async fn feed_splits_subscription_frames_at_8192_estimated_bytes() {
	let mut h = opened_feed(full_format()).await;
	// "Quote:S0000" is 11 characters, so each subscription counts 32 bytes:
	// the chunk is sent once it reaches 8192 bytes, i.e. after 256 subscriptions.
	let subscriptions: Vec<Subscription> = (0..400).map(|i| subscribe(&format!("S{i:04}"))).collect();
	let (f, c) = feed(&mut h);
	f.add_subscriptions(c, &subscriptions);
	h.advance(100).await;
	let sent = h.socket(0).sent();
	assert_eq!(sent.len(), 2);
	let sizes: Vec<usize> = sent
		.iter()
		.map(|frame| parse(frame).unwrap().get("add").and_then(Value::as_array).unwrap().len())
		.collect();
	assert_eq!(sizes, vec![256, 144]);
}

#[tokio::test(start_paused = true)]
async fn feed_delivers_full_events_and_parses_compact_ones() {
	let mut h = opened_feed(full_format()).await;
	h.server(0, r#"{"type":"FEED_DATA","channel":1,"data":[{"eventType":"Quote","eventSymbol":"AAPL","bidPrice":1}]}"#)
		.await;
	h.server(0, r#"{"type":"FEED_DATA","channel":1,"data":["Quote",["Quote","AAPL",1]]}"#).await;
	h.server(0, r#"{"type":"FEED_DATA","channel":1,"data":[]}"#).await;
	h.server(0, r#"{"type":"FEED_DATA","channel":1}"#).await;
	let events: Vec<String> = h
		.outputs
		.drain(..)
		.map(|output| match output {
			FeedOutput::Events(events) => stringify(&Value::Array(events)),
			FeedOutput::Config(_) => panic!("unexpected config"),
		})
		.collect();
	assert_eq!(events, vec![r#"[{"eventType":"Quote","eventSymbol":"AAPL","bidPrice":1}]"#.to_string()]);

	h.server(
		0,
		r#"{"type":"FEED_CONFIG","channel":1,"aggregationPeriod":0.1,"dataFormat":"COMPACT","eventFields":{"Quote":["eventType","eventSymbol","bidPrice"]}}"#,
	)
	.await;
	h.outputs.clear();
	h.server(0, r#"{"type":"FEED_DATA","channel":1,"data":["Quote",["Quote","AAPL",1,"Quote","MSFT",2]]}"#).await;
	h.server(0, r#"{"type":"FEED_DATA","channel":1,"data":["Quote",["Quote","AAPL"]]}"#).await;
	h.server(0, r#"{"type":"FEED_DATA","channel":1,"data":["Trade",["Trade","AAPL"]]}"#).await;
	let events: Vec<String> = h
		.outputs
		.iter()
		.map(|output| match output {
			FeedOutput::Events(events) => stringify(&Value::Array(events.clone())),
			FeedOutput::Config(_) => panic!("unexpected config"),
		})
		.collect();
	assert_eq!(
		events,
		vec![
			r#"[{"eventType":"Quote","eventSymbol":"AAPL","bidPrice":1},{"eventType":"Quote","eventSymbol":"MSFT","bidPrice":2}]"#
				.to_string()
		]
	);
}

#[tokio::test(start_paused = true)]
async fn a_server_closed_feed_channel_closes_the_feed() {
	let mut h = opened_feed(full_format()).await;
	let (f, c) = feed(&mut h);
	f.add_subscriptions(c, &[subscribe("AAPL")]);
	h.advance(100).await;
	h.server(0, r#"{"type":"CHANNEL_CLOSED","channel":1}"#).await;
	assert_eq!(channel_states(&h.take_events()), vec![(1, ChannelState::Closed)]);
	assert_eq!(h.feed.as_ref().unwrap().subscriptions().count(), 0);

	h.server(0, r#"{"type":"FEED_DATA","channel":1,"data":[{"eventType":"Quote","eventSymbol":"AAPL"}]}"#).await;
	h.server(0, r#"{"type":"CHANNEL_OPENED","channel":1}"#).await;
	assert!(h.outputs.is_empty());
	assert!(channel_states(&h.take_events()).is_empty());
}
