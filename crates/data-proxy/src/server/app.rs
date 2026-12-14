//! Elysia's route registration (`add`, `group`) and lookup (the composed
//! general handler: static switch first, then the dynamic Memoirist router).

use std::collections::HashMap;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use indexmap::IndexMap;

use super::memoirist::{Memoirist, RouteParams};
use super::{encode_path, get_loose_path, RequestContext, Response};

/// `Err` is an uncaught defect; it becomes a 500 `text/plain` response with
/// the message as body.
pub type HandlerResult = Result<Response, String>;
pub type Handler = Arc<dyn Fn(RequestContext) -> BoxFuture<'static, HandlerResult> + Send + Sync>;

struct HistoryEntry {
	method: String,
	path: String,
	handler: Handler,
}

#[derive(Default)]
pub struct App {
	history: Vec<HistoryEntry>,
	route_tree: HashMap<String, usize>,
	static_router: IndexMap<String, IndexMap<String, usize>>,
	dynamic: Memoirist<Handler>,
}

/// `path !== "" && path[0] !== "/" ? "/" + path : path`.
fn with_leading_slash(path: &str) -> String {
	if !path.is_empty() && !path.starts_with('/') {
		format!("/{path}")
	} else {
		path.to_string()
	}
}

impl App {
	pub fn new() -> Self {
		Self::default()
	}

	/// `app.route(method, path, handler)`.
	pub fn add(&mut self, method: &str, path: &str, handler: Handler) {
		let path = with_leading_slash(path);
		let key = format!("{method}_{path}");
		let entry = HistoryEntry {
			method: method.to_string(),
			path: path.clone(),
			handler: handler.clone(),
		};
		// Re-registering a method + path replaces the handler the static
		// switch dispatches to; Memoirist keeps the first store.
		let index = match self.route_tree.get(&key) {
			Some(&old) => {
				self.history[old] = entry;
				old
			}
			None => {
				self.route_tree.insert(key, self.history.len());
				self.history.push(entry);
				self.history.len() - 1
			}
		};

		let is_static = !path.contains(':') && !path.contains('*');
		if is_static {
			self.static_router.entry(path).or_default().insert(method.to_string(), index);
			return;
		}
		self.dynamic.add(method, &path, handler.clone());
		self.dynamic.add(method, &get_loose_path(&path), handler.clone());
		let encoded = encode_path(&path, true);
		if encoded != path {
			self.dynamic.add(method, &encoded, handler);
		}
	}

	/// A route added inside `app.group(prefix, ...)`.
	pub fn add_grouped(&mut self, prefix: &str, method: &str, path: &str, handler: Handler) {
		let full = format!("{prefix}{}", with_leading_slash(path));
		self.add(method, &full, handler);
	}

	/// Registered `(method, path)` pairs in registration order.
	pub fn routes(&self) -> Vec<(String, String)> {
		self.history.iter().map(|entry| (entry.method.clone(), entry.path.clone())).collect()
	}

	pub fn build(mut self) -> Result<Router, String> {
		self.dynamic.build()?;
		let mut static_cases = HashMap::new();
		let mut static_entries = Vec::new();
		for (path, methods) in self.static_router {
			let entry = static_entries.len();
			static_entries.push(methods);
			for label in [path.clone(), get_loose_path(&path), encode_path(&path, false)] {
				static_cases.entry(label).or_insert(entry);
			}
		}
		Ok(Router {
			handlers: self.history.into_iter().map(|entry| entry.handler).collect(),
			static_cases,
			static_entries,
			dynamic: self.dynamic,
		})
	}
}

/// A matched route.
pub struct Matched {
	pub handler: Handler,
	pub params: RouteParams,
	/// HEAD served by the GET handler: the body is dropped and
	/// `content-length` set to its length.
	pub head_fallback: bool,
}

pub struct Router {
	handlers: Vec<Handler>,
	static_cases: HashMap<String, usize>,
	static_entries: Vec<IndexMap<String, usize>>,
	dynamic: Memoirist<Handler>,
}

impl Router {
	pub fn find(&self, method: &str, path: &str) -> Option<Matched> {
		let matched = |index: usize, head_fallback: bool| Matched {
			handler: self.handlers[index].clone(),
			params: RouteParams::new(),
			head_fallback,
		};
		if let Some(&entry) = self.static_cases.get(path) {
			let methods = &self.static_entries[entry];
			match method {
				"HEAD" => {
					if let Some(&index) = methods.get("HEAD") {
						return Some(matched(index, false));
					}
					if let Some(&index) = methods.get("GET") {
						return Some(matched(index, true));
					}
				}
				_ => {
					if let Some(&index) = methods.get(method) {
						return Some(matched(index, false));
					}
				}
			}
		}

		if method == "HEAD" {
			if let Some((handler, params)) = self.dynamic.find("GET", path) {
				return Some(Matched {
					handler,
					params,
					head_fallback: true,
				});
			}
		}
		self.dynamic.find(method, path).map(|(handler, params)| Matched {
			handler,
			params,
			head_fallback: false,
		})
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::server::Headers;

	fn handler(tag: &'static str) -> Handler {
		Arc::new(move |_ctx| Box::pin(async move { Ok(Response::text(200, tag)) }))
	}

	async fn call(router: &Router, method: &str, path: &str) -> Option<(String, Vec<(String, String)>, bool)> {
		let matched = router.find(method, path)?;
		let ctx = RequestContext {
			method: method.into(),
			url: format!("http://localhost{path}"),
			path: path.into(),
			headers: Default::default(),
			params: matched.params.clone(),
			body: None,
			request_id: String::new(),
		};
		let response = (matched.handler)(ctx).await.unwrap();
		Some((response.body_text(), matched.params.into_iter().collect(), matched.head_fallback))
	}

	#[tokio::test]
	async fn static_routes_and_loose_paths() {
		let mut app = App::new();
		app.add_grouped("status", "GET", "", handler("root"));
		app.add_grouped("status", "GET", "health", handler("health"));
		app.add("GET", "", handler("empty"));
		let router = app.build().unwrap();
		assert_eq!(call(&router, "GET", "/status").await.unwrap().0, "root");
		assert_eq!(call(&router, "GET", "/status/").await.unwrap().0, "root");
		assert_eq!(call(&router, "GET", "/status/health/").await.unwrap().0, "health");
		assert_eq!(call(&router, "GET", "/").await.unwrap().0, "empty");
		assert!(call(&router, "POST", "/status").await.is_none());
		assert!(call(&router, "HEAD", "/status").await.unwrap().2);
	}

	#[tokio::test]
	async fn static_method_miss_falls_through_to_dynamic() {
		let mut app = App::new();
		app.add("GET", "/a/b", handler("static"));
		app.add("POST", "/a/:x", handler("dynamic"));
		let router = app.build().unwrap();
		assert_eq!(call(&router, "POST", "/a/b").await.unwrap().0, "dynamic");
	}

	#[tokio::test]
	async fn head_prefers_the_dynamic_get_route() {
		let mut app = App::new();
		app.add("HEAD", "/x/:a", handler("head"));
		app.add("GET", "/x/:a", handler("get"));
		let router = app.build().unwrap();
		let (body, _, fallback) = call(&router, "HEAD", "/x/1").await.unwrap();
		assert_eq!(body, "get");
		assert!(fallback);
	}

	#[tokio::test]
	async fn static_re_registration_replaces_and_dynamic_keeps_first() {
		let mut app = App::new();
		app.add("GET", "/s", handler("first"));
		app.add("GET", "/s", handler("second"));
		app.add("GET", "/d/:x", handler("first"));
		app.add("GET", "/d/:x", handler("second"));
		let router = app.build().unwrap();
		assert_eq!(call(&router, "GET", "/s").await.unwrap().0, "second");
		assert_eq!(call(&router, "GET", "/d/1").await.unwrap().0, "first");
	}

	#[test]
	fn response_defaults_text_content_type() {
		let response = Response::new(Some("x".into()), 200, Headers::new());
		assert_eq!(response.headers.get("content-type").as_deref(), Some("text/plain;charset=UTF-8"));
		assert!(!Response::new(None, 200, Headers::new()).headers.has("content-type"));
	}
}
