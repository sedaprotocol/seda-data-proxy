//! Helpers shared by the proxy integration tests: a local mock upstream and
//! config/data proxy builders.
#![allow(dead_code)]

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;

use bytes::Bytes;
use data_proxy::config::config_parser::{Config, Route, RouteKind, SedaFastConfig, StatusEndpoints};
use data_proxy::config::multi_endpoint_config::MultiEndpoint;
use data_proxy::config::route_config::{HttpMethod, RouteBase};
use data_proxy_sdk::{DataProxy, DataProxyOptionsOverride};
use http_body_util::{BodyExt, Full};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use parking_lot::Mutex;
use tokio::net::TcpListener;

/// `031b84c5…`: the public key of the all-ones test private key.
pub const TEST_PUBLIC_KEY: &str = "031b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f";

#[derive(Clone, Debug)]
pub struct MockRequest {
	pub method: String,
	/// Path and query.
	pub target: String,
	pub headers: Vec<(String, String)>,
	pub body: String,
}

impl MockRequest {
	pub fn header(&self, name: &str) -> Option<&str> {
		self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
	}

	pub fn path(&self) -> &str {
		self.target.split('?').next().unwrap_or_default()
	}

	pub fn query(&self) -> &str {
		self.target.split_once('?').map(|(_, q)| q).unwrap_or_default()
	}
}

pub struct MockResponse {
	pub status: u16,
	pub headers: Vec<(String, String)>,
	pub body: String,
}

impl MockResponse {
	pub fn json(body: impl Into<String>) -> Self {
		MockResponse {
			status: 200,
			headers: vec![("content-type".into(), "application/json".into())],
			body: body.into(),
		}
	}

	pub fn status(status: u16, body: impl Into<String>) -> Self {
		MockResponse {
			status,
			headers: vec![],
			body: body.into(),
		}
	}
}

type MockHandler = Arc<dyn Fn(&MockRequest) -> MockResponse + Send + Sync>;

/// A local HTTP/1.1 upstream that records every request.
pub struct MockServer {
	pub addr: SocketAddr,
	pub requests: Arc<Mutex<Vec<MockRequest>>>,
}

impl MockServer {
	pub async fn start(handler: impl Fn(&MockRequest) -> MockResponse + Send + Sync + 'static) -> MockServer {
		let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
		let addr = listener.local_addr().unwrap();
		let requests = Arc::new(Mutex::new(Vec::new()));
		let handler: MockHandler = Arc::new(handler);
		let recorded = requests.clone();
		tokio::spawn(async move {
			loop {
				let Ok((stream, _)) = listener.accept().await else { break };
				let handler = handler.clone();
				let recorded = recorded.clone();
				tokio::spawn(async move {
					let service = service_fn(move |request: hyper::Request<hyper::body::Incoming>| {
						let handler = handler.clone();
						let recorded = recorded.clone();
						async move {
							let method = request.method().to_string();
							let target = request.uri().to_string();
							let headers = request
								.headers()
								.iter()
								.map(|(k, v)| (k.to_string(), String::from_utf8_lossy(v.as_bytes()).into_owned()))
								.collect();
							let body = request.into_body().collect().await.unwrap().to_bytes();
							let mock_request = MockRequest {
								method,
								target,
								headers,
								body: String::from_utf8_lossy(&body).into_owned(),
							};
							let response = handler(&mock_request);
							recorded.lock().push(mock_request);
							let mut out = hyper::Response::new(Full::new(Bytes::from(response.body)));
							*out.status_mut() = hyper::StatusCode::from_u16(response.status).unwrap();
							for (name, value) in response.headers {
								out.headers_mut().append(
									hyper::header::HeaderName::from_bytes(name.as_bytes()).unwrap(),
									hyper::header::HeaderValue::from_str(&value).unwrap(),
								);
							}
							Ok::<_, Infallible>(out)
						}
					});
					let _ = http1::Builder::new().serve_connection(TokioIo::new(stream), service).await;
				});
			}
		});
		MockServer { addr, requests }
	}

	pub fn url(&self, path: &str) -> String {
		format!("http://{}{path}", self.addr)
	}

	pub fn requests(&self) -> Vec<MockRequest> {
		self.requests.lock().clone()
	}
}

pub fn data_proxy(rpc_url: Option<String>, chain_id: Option<&str>) -> DataProxy {
	DataProxy::new(
		None,
		DataProxyOptionsOverride {
			private_key: Some(vec![1; 32]),
			rpc_url,
			chain_id: chain_id.map(str::to_string),
			..Default::default()
		},
	)
	.unwrap()
}

pub fn route(kind: RouteKind, method: &str, path: &str, module_name: &str) -> Route {
	Route {
		base: RouteBase {
			base_url: None,
			path: path.into(),
			method: HttpMethod::One(method.into()),
			json_path: None,
			allowed_query_params: None,
			headers: Default::default(),
			use_legacy_json_path: true,
			forward_response_headers: Default::default(),
			module_name: module_name.into(),
		},
		kind,
	}
}

pub fn upstream_route(method: &str, path: &str, upstream_url: &str) -> Route {
	route(
		RouteKind::Upstream {
			upstream_url: upstream_url.into(),
		},
		method,
		path,
		"upstream",
	)
}

pub fn base_config(routes: Vec<Route>) -> Config {
	Config {
		modules: vec![],
		fast_only: false,
		verification_max_retries: 2.0,
		verification_retry_delay: 1000.0,
		seda_fast: Some(SedaFastConfig {
			enable: true,
			allowed_clients: vec![],
			max_proof_age_ms: Some(1000.0),
		}),
		route_group: String::new(),
		routes,
		base_url: None,
		status_endpoints: StatusEndpoints {
			root: "status".into(),
			max_unhealthy: None,
			api_key: None,
		},
		multi_endpoint: MultiEndpoint {
			enable: false,
			path: "multi".into(),
			max_sub_requests: 20.0,
			concurrency: 5.0,
		},
	}
}
