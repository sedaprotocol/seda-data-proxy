//! Port of `lo-tech-reconnect.test.ts`, against a local WebSocket server
//! standing in for LO:TECH.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::Message;

use super::lo_tech::lo_tech_module_service;
use crate::config::config_parser::Route;
use crate::config::lo_tech_module_config::LoTechModuleConfig;
use crate::js::duration::Duration as JsDuration;
use crate::js::json::{parse, stringify, Value};
use crate::modules::module::{ModuleHandlers, ModuleRequest};
use crate::modules::shared::fake_websocket::wait_for;
use crate::modules::shared::price_cache::default_price_cache_ttl;
use crate::modules::ticker_module::test_support::{assert_json_matches, params, route};
use crate::services::socket_health::{now_millis, SocketHealthRegistry, WS_DISCONNECT_GRACE_MS};

const SYMBOL: &str = "O|SICI-USD:SPOT";

struct FakeLoTech {
	addr: SocketAddr,
	/// SUBSCRIBE frames received, across all connections.
	subscribes: Arc<Mutex<Vec<(String, f64)>>>,
	/// `(path, X-API-KEY)` of every accepted upgrade.
	upgrades: Arc<Mutex<Vec<(String, Option<String>)>>>,
	/// Price sent right after each acked SUBSCRIBE.
	price: Arc<Mutex<f64>>,
	/// When true, new connections are refused.
	down: Arc<AtomicBool>,
	drop_tx: broadcast::Sender<()>,
	task: tokio::task::JoinHandle<()>,
}

impl Drop for FakeLoTech {
	fn drop(&mut self) {
		self.task.abort();
	}
}

impl FakeLoTech {
	fn drop_connections(&self) {
		let _ = self.drop_tx.send(());
	}

	fn subscribe_count(&self) -> usize {
		self.subscribes.lock().len()
	}

	fn set_price(&self, price: f64) {
		*self.price.lock() = price;
	}
}

fn price_frame(symbol: &str, price: f64) -> String {
	stringify(&Value::object(crate::js_object! {
		"egress_ts" => 2.0,
		"data" => Value::object(crate::js_object! {
			"type" => "PRICE",
			"symbol" => symbol,
			"ingress_ts" => 1.0,
			"publish_ts" => 1.0,
			"transaction_ts" => 1.0,
			"price" => price,
			"spread" => 0.0001,
		}),
	}))
}

async fn start_fake_lo_tech() -> FakeLoTech {
	let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
	let addr = listener.local_addr().unwrap();
	let subscribes: Arc<Mutex<Vec<(String, f64)>>> = Default::default();
	let upgrades: Arc<Mutex<Vec<(String, Option<String>)>>> = Default::default();
	let price = Arc::new(Mutex::new(100.0));
	let down = Arc::new(AtomicBool::new(false));
	let (drop_tx, _) = broadcast::channel(16);

	let task = {
		let (subscribes, upgrades, price, down, drop_tx) =
			(subscribes.clone(), upgrades.clone(), price.clone(), down.clone(), drop_tx.clone());
		tokio::spawn(async move {
			while let Ok((stream, _)) = listener.accept().await {
				let (subscribes, upgrades, price, down) = (subscribes.clone(), upgrades.clone(), price.clone(), down.clone());
				let mut dropped = drop_tx.subscribe();
				tokio::spawn(async move {
					let callback = |request: &Request, response: Response| -> Result<Response, ErrorResponse> {
						if down.load(Ordering::SeqCst) {
							let mut error = ErrorResponse::new(Some("unavailable".into()));
							*error.status_mut() = tokio_tungstenite::tungstenite::http::StatusCode::SERVICE_UNAVAILABLE;
							return Err(error);
						}
						let api_key = request.headers().get("x-api-key").and_then(|v| v.to_str().ok()).map(str::to_string);
						upgrades.lock().push((request.uri().path().to_string(), api_key));
						Ok(response)
					};
					let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(stream, callback).await else {
						return;
					};
					loop {
						tokio::select! {
							_ = dropped.recv() => {
								let _ = ws.close(None).await;
								return;
							}
							message = ws.next() => {
								let raw = match message {
									Some(Ok(Message::Text(raw))) => raw,
									Some(Ok(_)) => continue,
									_ => return,
								};
								let msg = parse(&raw).unwrap();
								if msg.get("op").and_then(Value::as_str) != Some("SUBSCRIBE") {
									continue;
								}
								let id = msg.get("id").and_then(Value::as_f64).unwrap();
								let topics: Vec<String> = msg
									.get("topics")
									.and_then(Value::as_array)
									.unwrap()
									.iter()
									.map(|topic| topic.get("symbol").and_then(Value::as_str).unwrap().to_string())
									.collect();
								for symbol in &topics {
									subscribes.lock().push((symbol.clone(), id));
								}
								let ack = format!(r#"{{"egress_ts":1,"ack":{{"id":{id}}}}}"#);
								let _ = ws.send(Message::Text(ack)).await;
								let current = *price.lock();
								for symbol in &topics {
									let _ = ws.send(Message::Text(price_frame(symbol, current))).await;
								}
							}
						}
					}
				});
			}
		})
	};

	FakeLoTech {
		addr,
		subscribes,
		upgrades,
		price,
		down,
		drop_tx,
		task,
	}
}

fn config_for(fake: &FakeLoTech) -> LoTechModuleConfig {
	LoTechModuleConfig {
		name: "lotech".into(),
		base_url: format!("ws://{}/ws/v1", fake.addr),
		supported_exchanges: vec!["us_equities".into(), "futures".into(), "compute_index".into()],
		price_feeds: Vec::new(),
		max_feeds_per_request: 100.0,
		lo_tech_api_key_env_key: "LOTECH_API_KEY".into(),
		price_feeds_cleanup_ttl: JsDuration::hours(1.0),
		price_feeds_cleanup_interval: JsDuration::seconds(30.0),
		price_cache_ttl: default_price_cache_ttl(),
		reconnect_delay_ms: 10.0,
		lo_tech_api_key: "test-key".into(),
	}
}

fn lo_tech_route() -> Route {
	route("lo-tech", "lotech", "/:exchange/:priceSymbol", "{:priceSymbol}")
}

async fn fetch_price(service: &dyn ModuleHandlers) -> Value {
	let request = ModuleRequest {
		method: "GET".into(),
		url: "http://proxy.local/compute_index/x".into(),
		body: None,
	};
	let response = service
		.handle_request(&lo_tech_route(), &params(&[("exchange", "compute_index"), ("priceSymbol", SYMBOL)]), &request)
		.await;
	assert_eq!(response.status, 200);
	assert_eq!(response.header("content-type"), Some("text/plain;charset=UTF-8"));
	parse(&response.body).unwrap().as_array().unwrap()[0].clone()
}

async fn fetch_price_until(service: &dyn ModuleHandlers, price: f64) -> Value {
	for _ in 0..2000 {
		let body = fetch_price(service).await;
		if body.get("price").and_then(Value::as_f64) == Some(price) {
			return body;
		}
		tokio::time::sleep(Duration::from_millis(1)).await;
	}
	panic!("Timed out waiting for price {price}");
}

/// Collects the messages of `fatal = true` events.
#[derive(Clone, Default)]
struct FatalCapture(Arc<Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for FatalCapture {
	fn on_event(&self, event: &tracing::Event<'_>, _ctx: tracing_subscriber::layer::Context<'_, S>) {
		#[derive(Default)]
		struct Visitor {
			fatal: bool,
			message: String,
		}
		impl tracing::field::Visit for Visitor {
			fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
				if field.name() == "fatal" {
					self.fatal = value;
				}
			}
			fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
				if field.name() == "message" {
					self.message = format!("{value:?}");
				}
			}
		}
		let mut visitor = Visitor::default();
		event.record(&mut visitor);
		if visitor.fatal && *event.metadata().level() == tracing::Level::ERROR {
			self.0.lock().push(visitor.message);
		}
	}
}

#[tokio::test]
async fn resubscribes_after_the_socket_closes_and_serves_the_new_price() {
	let fake = start_fake_lo_tech().await;
	let service = lo_tech_module_service(&config_for(&fake), &SocketHealthRegistry::new());
	service.start().await;

	let before = fetch_price(service.as_ref()).await;

	fake.set_price(200.0);
	fake.drop_connections();
	wait_for(|| fake.subscribe_count() >= 2, "resubscribe").await;

	let after = fetch_price_until(service.as_ref(), 200.0).await;

	assert_json_matches(&before, r#"{"price":100,"__sedaHasPrice":true}"#);
	assert_json_matches(&after, r#"{"price":200,"__sedaHasPrice":true}"#);
	// A request before the resubscribe is acked may send its own SUBSCRIBE too.
	let subscribes = fake.subscribes.lock().clone();
	assert!(subscribes.len() >= 2);
	assert!(subscribes.iter().all(|(symbol, _)| symbol == SYMBOL));
	// One socket per exchange at `${baseUrl}/${exchange}`, authenticated by header.
	let upgrades = fake.upgrades.lock().clone();
	assert!(upgrades.len() >= 2);
	assert!(upgrades
		.iter()
		.all(|(path, key)| path == "/ws/v1/compute_index" && key.as_deref() == Some("test-key")));
}

#[tokio::test]
async fn serves_the_cached_price_and_logs_fatal_while_lo_tech_is_unreachable() {
	let capture = FatalCapture::default();
	// With a single registered dispatcher, tracing-core computes the interest of callsites first
	// hit on other test threads from their (absent) default and caches them as disabled.
	let _second_dispatcher = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
	let _guard = {
		use tracing_subscriber::layer::SubscriberExt;
		tracing::subscriber::set_default(tracing_subscriber::registry().with(capture.clone()))
	};

	let fake = start_fake_lo_tech().await;
	let service = lo_tech_module_service(&config_for(&fake), &SocketHealthRegistry::new());
	service.start().await;

	let before = fetch_price(service.as_ref()).await;

	fake.down.store(true, Ordering::SeqCst);
	fake.drop_connections();
	tokio::time::sleep(Duration::from_millis(50)).await;
	let during = fetch_price(service.as_ref()).await;

	fake.set_price(300.0);
	fake.down.store(false, Ordering::SeqCst);
	wait_for(|| fake.subscribe_count() >= 2, "resubscribe").await;
	let after = fetch_price_until(service.as_ref(), 300.0).await;

	assert_json_matches(&before, r#"{"price":100,"__sedaHasPrice":true}"#);
	assert_json_matches(&during, r#"{"price":100,"__sedaHasPrice":true}"#);
	assert_json_matches(&after, r#"{"price":300,"__sedaHasPrice":true}"#);
	let fatal_logs = capture.0.lock().clone();
	assert!(!fatal_logs.is_empty());
	assert_eq!(
		fatal_logs[0],
		"LO:TECH websocket closed; serving cached prices and resubscribing price feeds"
	);
}

#[tokio::test]
async fn reports_the_exchange_socket_to_health_only_after_it_stays_down_for_the_grace() {
	let fake = start_fake_lo_tech().await;
	let registry = SocketHealthRegistry::new();
	let stale_later = || registry.stale_sockets(now_millis() + 60_000.0, WS_DISCONNECT_GRACE_MS);
	let service = lo_tech_module_service(&config_for(&fake), &registry);
	service.start().await;

	// The exchange socket is opened by the first request, after start().
	fetch_price(service.as_ref()).await;
	assert_eq!(stale_later(), Vec::new());

	fake.down.store(true, Ordering::SeqCst);
	fake.drop_connections();
	wait_for(
		|| {
			stale_later()
				.iter()
				.any(|socket| socket.module == "lotech" && socket.venue == "lo-tech:compute_index")
		},
		"socket reported down",
	)
	.await;

	fake.down.store(false, Ordering::SeqCst);
	wait_for(|| stale_later().is_empty(), "socket reconnected").await;
}
