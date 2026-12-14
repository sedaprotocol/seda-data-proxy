//! A local HTTP/1.1 upstream for module tests, standing in for the TS tests'
//! `globalThis.fetch` mocks. Records every request it receives.

use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use parking_lot::Mutex;
use tokio::net::TcpListener;

#[derive(Clone, Debug)]
pub struct MockRequest {
	pub method: String,
	/// Path and query.
	pub target: String,
	/// Lowercased names.
	pub headers: Vec<(String, String)>,
	pub body: String,
}

impl MockRequest {
	pub fn header(&self, name: &str) -> Option<&str> {
		self.headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
	}
}

pub struct MockResponse {
	pub status: u16,
	pub headers: Vec<(String, String)>,
	pub body: String,
}

impl MockResponse {
	pub fn new(status: u16, body: impl Into<String>) -> Self {
		MockResponse {
			status,
			headers: Vec::new(),
			body: body.into(),
		}
	}

	pub fn json(body: impl Into<String>) -> Self {
		MockResponse::new(200, body).with_header("content-type", "application/json")
	}

	pub fn with_header(mut self, name: &str, value: &str) -> Self {
		self.headers.push((name.to_string(), value.to_string()));
		self
	}
}

pub type MockFuture = Pin<Box<dyn Future<Output = MockResponse> + Send>>;
type Handler = Arc<dyn Fn(MockRequest) -> MockFuture + Send + Sync>;

pub struct MockServer {
	pub addr: SocketAddr,
	pub requests: Arc<Mutex<Vec<MockRequest>>>,
	task: tokio::task::JoinHandle<()>,
}

impl Drop for MockServer {
	fn drop(&mut self) {
		self.task.abort();
	}
}

impl MockServer {
	/// Starts a server answering every request with `handler`.
	pub async fn start(handler: impl Fn(&MockRequest) -> MockResponse + Send + Sync + 'static) -> MockServer {
		let handler = Arc::new(handler);
		MockServer::start_async(move |request| {
			let response = handler(&request);
			Box::pin(async move { response })
		})
		.await
	}

	pub async fn start_async(handler: impl Fn(MockRequest) -> MockFuture + Send + Sync + 'static) -> MockServer {
		let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock server");
		let addr = listener.local_addr().unwrap();
		let requests: Arc<Mutex<Vec<MockRequest>>> = Default::default();
		let handler: Handler = Arc::new(handler);
		let recorded = requests.clone();
		let task = tokio::spawn(async move {
			loop {
				let Ok((stream, _)) = listener.accept().await else {
					return;
				};
				let handler = handler.clone();
				let recorded = recorded.clone();
				tokio::spawn(async move {
					let service = service_fn(move |request: hyper::Request<hyper::body::Incoming>| {
						let handler = handler.clone();
						let recorded = recorded.clone();
						async move {
							let method = request.method().to_string();
							let target = request.uri().path_and_query().map(|pq| pq.to_string()).unwrap_or_default();
							let headers = request
								.headers()
								.iter()
								.map(|(name, value)| (name.as_str().to_string(), value.to_str().unwrap_or_default().to_string()))
								.collect();
							let body = request.into_body().collect().await.map(|b| b.to_bytes()).unwrap_or_default();
							let mock_request = MockRequest {
								method,
								target,
								headers,
								body: String::from_utf8_lossy(&body).into_owned(),
							};
							recorded.lock().push(mock_request.clone());
							let mock_response = handler(mock_request).await;
							let mut response = hyper::Response::builder().status(mock_response.status);
							for (name, value) in &mock_response.headers {
								response = response.header(name, value);
							}
							Ok::<_, Infallible>(response.body(Full::new(Bytes::from(mock_response.body))).unwrap())
						}
					});
					let _ = http1::Builder::new().serve_connection(TokioIo::new(stream), service).await;
				});
			}
		});
		MockServer { addr, requests, task }
	}

	pub fn url(&self, path: &str) -> String {
		format!("http://{}{}", self.addr, path)
	}

	pub fn requests(&self) -> Vec<MockRequest> {
		self.requests.lock().clone()
	}
}
