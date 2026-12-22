//! `startProxyServer`: registers the docs, status and proxy routes and serves
//! them over HTTP/1.1.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, LazyLock, OnceLock};

use data_proxy_sdk::DataProxy;
use regex::Regex;

use crate::config::config_parser::{Config, Route};
use crate::controllers::proxy::handle_multi_endpoint_request::handle_multi_endpoint_request;
use crate::controllers::proxy::handle_proxy_request::handle_proxy_request;
use crate::controllers::proxy::ProxyContext;
use crate::js::json::{stringify, Object, Value};
use crate::modules::{modules_socket_health, verify_route_modules, ModuleRegistry};
use crate::server::http::{serve, ServerHandle};
use crate::server::{App, Handler, Headers, RequestContext, Response};
use crate::services::socket_health::SocketHealthRegistry;
use crate::status_plugin::{StatusContext, StatusPlugin};
use crate::utils::create_headers::create_options_response;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProxyServerOptions {
	pub port: u16,
	pub disable_proof: bool,
}

/// A running proxy server.
pub struct ProxyServerHandle {
	server: ServerHandle,
	status: Arc<StatusContext>,
}

impl ProxyServerHandle {
	pub fn local_addr(&self) -> SocketAddr {
		self.server.local_addr()
	}

	pub fn status_context(&self) -> &Arc<StatusContext> {
		&self.status
	}

	/// Stops accepting new connections and lets active requests finish.
	pub fn shutdown(&self) {
		self.server.shutdown();
	}

	/// Resolves once the server stopped (after [`ProxyServerHandle::shutdown`]).
	pub async fn wait(&mut self) {
		self.server.wait().await;
	}
}

static PATH_PARAM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r":([^/]+)").expect("valid param regex"));

fn capitalize(segment: &str) -> String {
	let mut chars = segment.chars();
	match chars.next() {
		Some(first) => first.to_uppercase().chain(chars).collect(),
		None => String::new(),
	}
}

/// `@elysiajs/openapi`'s `generateOperationId`.
fn operation_id(method: &str, path: &str) -> String {
	let mut id = method.to_lowercase();
	if path.is_empty() || path == "/" {
		return id + "Index";
	}
	for segment in path.split('/') {
		if segment.contains(':') {
			id.push_str("By");
			id.push_str(&capitalize(&segment.replacen(':', "", 1)));
		} else {
			id.push_str(&capitalize(segment));
		}
	}
	id.replace('?', "Optional")
}

/// The OpenAPI 3.0.3 document `@elysiajs/openapi` serves at `/docs/json`.
pub fn openapi_document(routes: &[(String, String)]) -> Value {
	let mut paths = Object::new();
	for (method, path) in routes {
		if method == "OPTIONS" || path == "/docs" || path == "/docs/json" {
			continue;
		}
		let key = PATH_PARAM.replace_all(path, "{$1}").into_owned();
		let mut operation = Object::new();
		let params: Vec<Value> = PATH_PARAM
			.captures_iter(path)
			.map(|captures| {
				let mut schema = Object::new();
				schema.insert("type", Value::from("string"));
				let mut param = Object::new();
				param.insert("name", Value::from(&captures[1]));
				param.insert("in", Value::from("path"));
				param.insert("required", Value::Bool(true));
				param.insert("schema", Value::object(schema));
				Value::object(param)
			})
			.collect();
		if !params.is_empty() {
			operation.insert("parameters", Value::array(params));
		}
		operation.insert("operationId", Value::from(operation_id(method, path)));

		let mut methods = paths.get(&key).and_then(Value::as_object).cloned().unwrap_or_default();
		methods.insert(method.to_lowercase(), Value::object(operation));
		paths.insert(key, Value::object(methods));
	}

	let mut info = Object::new();
	info.insert("title", Value::from("Elysia Documentation"));
	info.insert("description", Value::from("Development documentation"));
	info.insert("version", Value::from("0.0.0"));
	let mut document = Object::new();
	document.insert("openapi", Value::from("3.0.3"));
	document.insert("info", Value::object(info));
	document.insert("paths", Value::object(paths));
	Value::object(document)
}

const DOCS_HTML: &str = r#"<!doctype html>
<html>
  <head>
    <title>Elysia Documentation</title>
    <meta name="description" content="Development documentation" />
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1" />
  </head>
  <body>
    <script
      id="api-reference"
      data-configuration='{"url":"docs/json","version":"latest","cdn":"https://cdn.jsdelivr.net/npm/@scalar/api-reference@latest/dist/browser/standalone.min.js","_integration":"elysiajs"}'
    >
    </script>
    <script src="https://cdn.jsdelivr.net/npm/@scalar/api-reference@latest/dist/browser/standalone.min.js" crossorigin></script>
  </body>
</html>
"#;

fn static_handler(response: impl Fn() -> Response + Send + Sync + 'static) -> Handler {
	let response = Arc::new(response);
	Arc::new(move |_request: RequestContext| {
		let response = response.clone();
		Box::pin(async move { Ok(response()) })
	})
}

/// Wraps a proxy group handler with the group's status hooks: count every
/// handled request, and every non-2xx response as an error.
fn counted(status: Arc<StatusContext>, inner: Handler) -> Handler {
	Arc::new(move |request: RequestContext| {
		status.increment_requests();
		let status = status.clone();
		let response = inner(request);
		Box::pin(async move {
			let result = response.await;
			if let Ok(response) = &result {
				if !response.ok() {
					status.increment_errors();
				}
			}
			result
		})
	})
}

/// Builds the Elysia-equivalent app.
pub fn build_app(
	config: Arc<Config>,
	data_proxy: Arc<DataProxy>,
	modules: Arc<ModuleRegistry>,
	options: ProxyServerOptions,
	socket_health: SocketHealthRegistry,
) -> (App, Arc<StatusContext>) {
	let mut app = App::new();

	let docs_json: Arc<OnceLock<String>> = Arc::new(OnceLock::new());
	app.add(
		"GET",
		"/docs",
		static_handler(|| {
			let mut headers = Headers::new();
			headers.append("content-type", "text/html; charset=utf8");
			Response::new(Some(DOCS_HTML.to_string()), 200, headers)
		}),
	);
	let docs = docs_json.clone();
	app.add(
		"GET",
		"/docs/json",
		static_handler(move || Response::json(200, docs.get().cloned().unwrap_or_default())),
	);

	let status = Arc::new(StatusContext::new(data_proxy.public_key_hex(), config.seda_fast.clone()));
	Arc::new(StatusPlugin {
		context: status.clone(),
		data_proxy: data_proxy.clone(),
		config: config.clone(),
		socket_health,
	})
	.register(&mut app);

	let group = config.route_group.clone();
	let public_key = data_proxy.public_key_hex();
	let version = data_proxy.version.to_string();
	let options_handler = {
		let public_key = public_key.clone();
		let version = version.clone();
		counted(status.clone(), static_handler(move || create_options_response(&public_key, &version)))
	};
	let ctx = ProxyContext {
		config: config.clone(),
		data_proxy,
		modules,
		server_options: options,
	};

	let multi = config.multi_endpoint.clone();
	if multi.enable {
		let multi_path = if multi.path.starts_with('/') {
			multi.path.clone()
		} else {
			format!("/{}", multi.path)
		};
		app.add_grouped(&group, "OPTIONS", &multi_path, options_handler.clone());
		let ctx = ctx.clone();
		let multi_config = Arc::new(multi.clone());
		let handler: Handler = Arc::new(move |request: RequestContext| {
			let ctx = ctx.clone();
			let multi = multi_config.clone();
			Box::pin(async move {
				request.annotate_logs();
				handle_multi_endpoint_request(&ctx, &multi, &request).await
			})
		});
		app.add_grouped(&group, "POST", &multi_path, counted(status.clone(), handler));
		tracing::info!(
			"Multi endpoint: POST /{}/{}",
			group.strip_suffix('/').unwrap_or(&group),
			multi_path.strip_prefix('/').unwrap_or(&multi_path)
		);
	}

	for route in &config.routes {
		app.add_grouped(&group, "OPTIONS", &route.base.path, options_handler.clone());
		let route: Arc<Route> = Arc::new(route.clone());
		for method in route.base.http_methods() {
			let ctx = ctx.clone();
			let handler_route = route.clone();
			let handler: Handler = Arc::new(move |request: RequestContext| {
				let ctx = ctx.clone();
				let route = handler_route.clone();
				Box::pin(async move {
					request.annotate_logs();
					handle_proxy_request(&ctx, &route, &request).await
				})
			});
			app.add_grouped(&group, &method, &route.base.path, counted(status.clone(), handler));
		}
	}

	let _ = docs_json.set(stringify(&openapi_document(&app.routes())));
	(app, status)
}

/// Starts the proxy on `0.0.0.0:{port}`. Socket health comes from the
/// registry the modules were created with ([`crate::modules::create_modules`]).
pub async fn start_proxy_server(
	config: Arc<Config>,
	data_proxy: Arc<DataProxy>,
	modules: ModuleRegistry,
	options: ProxyServerOptions,
) -> Result<ProxyServerHandle, String> {
	let socket_health = modules_socket_health().unwrap_or_default();
	start_proxy_server_with_health(config, data_proxy, modules, options, socket_health).await
}

/// [`start_proxy_server`] with an explicit socket health registry.
pub async fn start_proxy_server_with_health(
	config: Arc<Config>,
	data_proxy: Arc<DataProxy>,
	modules: ModuleRegistry,
	options: ProxyServerOptions,
	socket_health: SocketHealthRegistry,
) -> Result<ProxyServerHandle, String> {
	verify_route_modules(&config, &modules)?;
	let group = config.route_group.clone();
	let (app, status) = build_app(config, data_proxy, Arc::new(modules), options, socket_health);
	let router = Arc::new(app.build()?);

	let addr = SocketAddr::from((Ipv4Addr::UNSPECIFIED, options.port));
	let server = serve(addr, router)
		.await
		.map_err(|error| format!("Failed to listen on {addr}: {error}"))?;

	let port = options.port;
	let group_path = if group.is_empty() || group.ends_with('/') {
		group
	} else {
		format!("{group}/")
	};
	tracing::info!("Proxy routes is at http://127.0.0.1:{port}/{group_path}");
	tracing::info!("Docs are at http://127.0.0.1:{port}/docs");

	Ok(ProxyServerHandle { server, status })
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn generates_operation_ids_like_elysia_openapi() {
		assert_eq!(operation_id("GET", "/proxy/echo/:a"), "getProxyEchoByA");
		assert_eq!(operation_id("POST", "/proxy/a/b"), "postProxyAB");
		assert_eq!(operation_id("GET", "/proxy/wild/*"), "getProxyWild*");
		assert_eq!(operation_id("GET", "/status"), "getStatus");
		assert_eq!(operation_id("GET", "/"), "getIndex");
	}

	#[test]
	fn builds_openapi_paths() {
		let routes = vec![
			("GET".to_string(), "/docs".to_string()),
			("GET".to_string(), "/proxy/jp/:name/:attr".to_string()),
			("OPTIONS".to_string(), "/proxy/jp/:name/:attr".to_string()),
			("HEAD".to_string(), "/proxy/jp/:name/:attr".to_string()),
		];
		let document = stringify(&openapi_document(&routes));
		assert_eq!(
			document,
			r#"{"openapi":"3.0.3","info":{"title":"Elysia Documentation","description":"Development documentation","version":"0.0.0"},"paths":{"/proxy/jp/{name}/{attr}":{"get":{"parameters":[{"name":"name","in":"path","required":true,"schema":{"type":"string"}},{"name":"attr","in":"path","required":true,"schema":{"type":"string"}}],"operationId":"getProxyJpByNameByAttr"},"head":{"parameters":[{"name":"name","in":"path","required":true,"schema":{"type":"string"}},{"name":"attr","in":"path","required":true,"schema":{"type":"string"}}],"operationId":"headProxyJpByNameByAttr"}}}}"#
		);
	}
}
