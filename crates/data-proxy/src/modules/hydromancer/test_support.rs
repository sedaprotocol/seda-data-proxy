//! Helpers shared by the Hydromancer tests: the TS `baseConfig`, a parsed
//! route, and a local `/info` server standing in for the `globalThis.fetch` mocks.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use parking_lot::Mutex;
use tokio::net::TcpListener;

use crate::config::config_parser::{Route, RouteKind};
use crate::config::hydromancer_module_config::HydromancerModuleConfig;
use crate::config::route_config::RouteBase;
use crate::js::duration::Duration;
use crate::js::json::Value;
use crate::modules::module::{ModuleRequest, ModuleResponse};
use crate::modules::shared::price_cache::default_price_cache_ttl;
use crate::modules::ticker_module::test_support::j;

pub fn base_config(ws_url: &str) -> HydromancerModuleConfig {
	HydromancerModuleConfig {
		name: "hydromancer".into(),
		ws_url: ws_url.into(),
		rest_base_url: "https://api.hydromancer.test".into(),
		hydromancer_api_key_env_key: "HYDROMANCER_API_KEY".into(),
		stale_after: Duration::seconds(10.0),
		subscription_coins: Vec::new(),
		max_coins_per_request: 20.0,
		reconnect_max_backoff: Duration::seconds(30.0),
		reconnect_stable_threshold: Duration::seconds(30.0),
		coins_cleanup_ttl: Duration::minutes(2.0),
		coins_cleanup_interval: Duration::seconds(30.0),
		rest_fetch_timeout: Duration::seconds(15.0),
		rest_retry_base_delay: Duration::millis(1.0),
		l2_book_subscription_coins: Vec::new(),
		l2_book_max_coins_per_request: 20.0,
		l2_book_n_sig_figs: None,
		l2_book_wait_timeout: Duration::seconds(1.0),
		l2_book_cleanup_ttl: Duration::minutes(2.0),
		l2_book_cleanup_interval: Duration::seconds(30.0),
		trades_subscription_coins: Vec::new(),
		trades_max_coins_per_request: 20.0,
		trades_keep_seconds: 60.0,
		trades_wait_timeout: Duration::seconds(1.0),
		trades_cleanup_ttl: Duration::minutes(2.0),
		trades_cleanup_interval: Duration::seconds(30.0),
		price_cache_ttl: default_price_cache_ttl(),
		hydromancer_api_key: "test-api-key".into(),
	}
}

pub fn strings(items: &[&str]) -> Vec<String> {
	items.iter().map(|item| item.to_string()).collect()
}

/// `buildRoute()`.
pub fn route() -> Route {
	let value = j(r#"{"type":"hydromancer","moduleName":"hydromancer","path":"/info","method":["POST"]}"#);
	Route {
		base: RouteBase::from_value(&value),
		kind: RouteKind::Hydromancer,
	}
}

/// `new Request("http://proxy.local/info", { method: "POST", body })`.
pub fn request(body: Option<&str>) -> ModuleRequest {
	ModuleRequest {
		method: "POST".into(),
		url: "http://proxy.local/info".into(),
		body: body.map(str::to_string),
	}
}

pub struct Response {
	pub status: u16,
	pub content_type: Option<String>,
	pub text: String,
}

impl Response {
	pub fn json(&self) -> Value {
		j(&self.text)
	}
}

pub fn read(response: ModuleResponse) -> Response {
	Response {
		status: response.status,
		content_type: response.header("content-type").map(str::to_string),
		text: response.body,
	}
}

#[derive(Clone, Debug)]
pub struct RestRequest {
	pub method: String,
	pub path: String,
	/// Lowercased names.
	pub headers: Vec<(String, String)>,
	pub body: String,
}

impl RestRequest {
	pub fn header(&self, name: &str) -> Option<&str> {
		self.headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
	}

	pub fn json(&self) -> Value {
		j(&self.body)
	}
}

pub enum RestReply {
	Respond { status: u16, body: String },
	/// Drops the connection without a response (`TypeError: fetch failed`).
	Drop,
}

impl RestReply {
	pub fn new(status: u16, body: impl Into<String>) -> Self {
		RestReply::Respond {
			status,
			body: body.into(),
		}
	}

	pub fn ok(body: impl Into<String>) -> Self {
		RestReply::new(200, body)
	}
}

type ReplyFuture = Pin<Box<dyn Future<Output = RestReply> + Send>>;
type Handler = Arc<dyn Fn(RestRequest, usize) -> ReplyFuture + Send + Sync>;

/// The mocked Hydromancer REST API. Every request is recorded; the handler
/// gets the request and its 1-based call number.
pub struct MockRest {
	pub base_url: String,
	requests: Arc<Mutex<Vec<RestRequest>>>,
	task: tokio::task::JoinHandle<()>,
}

impl MockRest {
	pub async fn start<F, Fut>(handler: F) -> MockRest
	where
		F: Fn(RestRequest, usize) -> Fut + Send + Sync + 'static,
		Fut: Future<Output = RestReply> + Send + 'static,
	{
		let handler: Handler = Arc::new(move |request, call| Box::pin(handler(request, call)));
		let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
		let base_url = format!("http://{}", listener.local_addr().unwrap());
		let requests: Arc<Mutex<Vec<RestRequest>>> = Default::default();
		let calls = Arc::new(AtomicUsize::new(0));
		let task = tokio::spawn({
			let requests = requests.clone();
			async move {
				loop {
					let Ok((stream, _)) = listener.accept().await else {
						return;
					};
					let (handler, requests, calls) = (handler.clone(), requests.clone(), calls.clone());
					tokio::spawn(async move {
						let service = service_fn(move |incoming: hyper::Request<hyper::body::Incoming>| {
							let (handler, requests, calls) = (handler.clone(), requests.clone(), calls.clone());
							async move {
								let (parts, body) = incoming.into_parts();
								let body = body.collect().await.map(|body| body.to_bytes()).unwrap_or_default();
								let recorded = RestRequest {
									method: parts.method.to_string(),
									path: parts.uri.path().to_string(),
									headers: parts
										.headers
										.iter()
										.map(|(name, value)| {
											(name.as_str().to_string(), String::from_utf8_lossy(value.as_bytes()).into_owned())
										})
										.collect(),
									body: String::from_utf8_lossy(&body).into_owned(),
								};
								requests.lock().push(recorded.clone());
								let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
								match handler(recorded, call).await {
									RestReply::Respond { status, body } => {
										let mut response = hyper::Response::new(Full::new(Bytes::from(body)));
										*response.status_mut() = hyper::StatusCode::from_u16(status).unwrap();
										Ok::<_, std::io::Error>(response)
									}
									RestReply::Drop => Err(std::io::Error::other("dropped")),
								}
							}
						});
						let _ = http1::Builder::new().serve_connection(TokioIo::new(stream), service).await;
					});
				}
			}
		});
		MockRest { base_url, requests, task }
	}

	/// A server answering every request with `status` and `body`.
	pub async fn fixed(status: u16, body: &str) -> MockRest {
		let body = body.to_string();
		MockRest::start(move |_, _| std::future::ready(RestReply::new(status, body.clone()))).await
	}

	pub fn requests(&self) -> Vec<RestRequest> {
		self.requests.lock().clone()
	}

	pub fn calls(&self) -> usize {
		self.requests.lock().len()
	}

	/// The `coins` of every recorded request body, in arrival order.
	pub fn coin_batches(&self) -> Vec<Vec<String>> {
		self.requests()
			.iter()
			.map(|request| {
				request
					.json()
					.get("coins")
					.and_then(Value::as_array)
					.map(|coins| coins.iter().filter_map(Value::as_str).map(str::to_string).collect())
					.unwrap_or_default()
			})
			.collect()
	}

	pub fn config(&self, ws_url: &str) -> HydromancerModuleConfig {
		HydromancerModuleConfig {
			rest_base_url: self.base_url.clone(),
			..base_config(ws_url)
		}
	}
}

impl Drop for MockRest {
	fn drop(&mut self) {
		self.task.abort();
	}
}