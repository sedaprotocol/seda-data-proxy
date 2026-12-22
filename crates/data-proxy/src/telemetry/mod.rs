//! `@seda-protocol/telemetry` (`ProvideTelemetry`): Prometheus metrics from
//! the `metrics` crate when `PROMETHEUS_PORT` is set, OTLP/HTTP trace export of
//! `tracing` spans when `OTLP_ENDPOINT` is set. Nothing is started otherwise.
//!
//! Module code records metrics with `metrics::counter!/gauge!/histogram!` using
//! the TS metric names; counters are exposed with the `_total` suffix like the
//! OpenTelemetry Prometheus exporter.

use std::net::SocketAddr;
use std::time::Duration;

use bytes::Bytes;
use metrics_exporter_prometheus::{Matcher, PrometheusBuilder};
use opentelemetry::trace::TracerProvider as _;
use opentelemetry::KeyValue;
use opentelemetry_http::{HttpClient, HttpError, Request, Response};
use opentelemetry_otlp::{Protocol, WithExportConfig, WithHttpConfig};
use opentelemetry_sdk::trace::{Sampler, SdkTracerProvider};
use opentelemetry_sdk::Resource;
use tracing_subscriber::Registry;

use crate::js::number::{number_to_string, string_to_number};

const SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(3000);

/// `MetricBoundaries` of the TS histograms.
const HISTOGRAM_BUCKETS: [(&str, &[f64]); 2] = [
	("ws_tick_handle_duration_ms", &[0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 25.0, 50.0, 100.0]),
	(
		"pyth_lazer_message_lag_ms",
		&[1.0, 2.0, 5.0, 10.0, 25.0, 50.0, 100.0, 250.0, 500.0, 1_000.0, 2_500.0, 5_000.0, 10_000.0],
	),
];

#[derive(Debug, Clone, PartialEq)]
pub struct TelemetryConfig {
	pub otlp_endpoint: Option<String>,
	pub sampling_ratio: f64,
	pub prometheus_port: Option<f64>,
}

impl TelemetryConfig {
	/// `OTLP_ENDPOINT` (empty = unset), `OTLP_SAMPLING_RATIO` (default 0.1,
	/// within [0, 1]) and `PROMETHEUS_PORT`.
	pub fn from_env(env: &dyn Fn(&str) -> Option<String>) -> Result<TelemetryConfig, String> {
		let number = |key: &str, value: String| {
			let n = string_to_number(&value);
			if n.is_nan() {
				Err(format!("(Invalid data at {key}: \"Expected a number value but received \"{value}\"\")"))
			} else {
				Ok(n)
			}
		};
		let otlp_endpoint = env("OTLP_ENDPOINT").filter(|v| !v.is_empty());
		let sampling_ratio = match env("OTLP_SAMPLING_RATIO") {
			None => 0.1,
			Some(value) => number("OTLP_SAMPLING_RATIO", value)?,
		};
		if !(0.0..=1.0).contains(&sampling_ratio) {
			return Err("(Invalid data at : \"OTLP_SAMPLING_RATIO must be between 0 and 1\")".into());
		}
		let prometheus_port = env("PROMETHEUS_PORT").map(|v| number("PROMETHEUS_PORT", v)).transpose()?;
		Ok(TelemetryConfig { otlp_endpoint, sampling_ratio, prometheus_port })
	}

	pub fn is_enabled(&self) -> bool {
		self.otlp_endpoint.is_some() || self.prometheus_port.is_some()
	}

	/// The startup log line.
	pub fn message(&self) -> String {
		if !self.is_enabled() {
			return "Telemetry is disabled".into();
		}
		let mut message = String::from("Telemetry is enabled");
		if let Some(endpoint) = &self.otlp_endpoint {
			message += &format!(", sending {}% of traces to {endpoint}", number_to_string(self.sampling_ratio * 100.0));
		}
		if let Some(port) = self.prometheus_port {
			message += &format!(", exposing Prometheus metrics on http://localhost:{}/metrics", number_to_string(port));
		}
		message
	}
}

/// Owns the tracer provider; dropping it flushes and shuts down the exporter.
pub struct TelemetryGuard {
	provider: Option<SdkTracerProvider>,
}

impl Drop for TelemetryGuard {
	fn drop(&mut self) {
		if let Some(provider) = self.provider.take() {
			// Also exports the pending spans. A separate `force_flush` would add its
			// own 5 second timeout when the endpoint is unreachable.
			let _ = provider.shutdown_with_timeout(SHUTDOWN_TIMEOUT);
		}
	}
}

pub type TracingLayer = Box<dyn tracing_subscriber::Layer<Registry> + Send + Sync>;

/// OTLP exporter over the crate's reqwest client. Requests are spawned on the
/// tokio runtime because the batch span processor runs on its own thread.
#[derive(Debug)]
struct ReqwestOtlpClient {
	client: reqwest::Client,
	runtime: tokio::runtime::Handle,
}

#[async_trait::async_trait]
impl HttpClient for ReqwestOtlpClient {
	async fn send_bytes(&self, request: Request<Bytes>) -> Result<Response<Bytes>, HttpError> {
		let client = self.client.clone();
		let task = self.runtime.spawn(async move {
			let (parts, body) = request.into_parts();
			let response = client.request(parts.method, parts.uri.to_string()).headers(parts.headers).body(body).send().await?;
			let status = response.status();
			let headers = response.headers().clone();
			let body = response.bytes().await?;
			let mut out = Response::builder().status(status).body(body)?;
			*out.headers_mut() = headers;
			Ok::<_, HttpError>(out)
		});
		task.await?
	}
}

/// Builds the OpenTelemetry tracing layer when `OTLP_ENDPOINT` is set
/// (`ParentBased(TraceIdRatioBased(ratio))`, batch export). Must be called
/// inside the tokio runtime.
pub fn tracing_layer(
	config: &TelemetryConfig,
	service_name: &str,
	version: &str,
) -> Result<(Option<TracingLayer>, TelemetryGuard), String> {
	let Some(endpoint) = &config.otlp_endpoint else {
		return Ok((None, TelemetryGuard { provider: None }));
	};
	let client = ReqwestOtlpClient {
		client: crate::services::tls::apply_to_reqwest(reqwest::Client::builder())
			.timeout(Duration::from_secs(10)).build().map_err(|e| e.to_string())?,
		runtime: tokio::runtime::Handle::try_current().map_err(|e| e.to_string())?,
	};
	let exporter = opentelemetry_otlp::SpanExporter::builder()
		.with_http()
		.with_http_client(client)
		.with_protocol(Protocol::HttpBinary)
		.with_endpoint(endpoint.clone())
		.build()
		.map_err(|e| e.to_string())?;
	let resource = Resource::builder()
		.with_service_name(service_name.to_string())
		.with_attribute(KeyValue::new("service.version", version.to_string()))
		.build();
	let provider = SdkTracerProvider::builder()
		.with_batch_exporter(exporter)
		.with_sampler(Sampler::ParentBased(Box::new(Sampler::TraceIdRatioBased(config.sampling_ratio))))
		.with_resource(resource)
		.build();
	opentelemetry::global::set_tracer_provider(provider.clone());
	let tracer = provider.tracer(service_name.to_string());
	let layer: TracingLayer = Box::new(tracing_opentelemetry::layer().with_tracer(tracer));
	Ok((Some(layer), TelemetryGuard { provider: Some(provider) }))
}

/// Serves `/metrics` on `0.0.0.0:PROMETHEUS_PORT` and installs the global
/// `metrics` recorder. Must be called inside the tokio runtime.
pub fn start_prometheus(port: f64) -> Result<(), String> {
	if port.fract() != 0.0 || !(0.0..=65535.0).contains(&port) {
		return Err(format!("Invalid PROMETHEUS_PORT: {}", number_to_string(port)));
	}
	let mut builder = PrometheusBuilder::new()
		.with_http_listener(SocketAddr::from(([0, 0, 0, 0], port as u16)))
		.with_recommended_naming(true);
	for (name, buckets) in HISTOGRAM_BUCKETS {
		builder = builder.set_buckets_for_metric(Matcher::Full(name.to_string()), buckets).map_err(|e| e.to_string())?;
	}
	builder.install().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
	use super::*;

	fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
		move |key: &str| pairs.iter().find(|(k, _)| *k == key).map(|(_, v)| v.to_string())
	}

	#[test]
	fn disabled_by_default() {
		let config = TelemetryConfig::from_env(&env(&[])).unwrap();
		assert!(!config.is_enabled());
		assert_eq!(config.message(), "Telemetry is disabled");
		assert_eq!(config.sampling_ratio, 0.1);
		let config = TelemetryConfig::from_env(&env(&[("OTLP_ENDPOINT", "")])).unwrap();
		assert!(!config.is_enabled());
	}

	#[test]
	fn enabled_messages() {
		let config = TelemetryConfig::from_env(&env(&[("OTLP_ENDPOINT", "http://otel:4318/v1/traces")])).unwrap();
		assert_eq!(config.message(), "Telemetry is enabled, sending 10% of traces to http://otel:4318/v1/traces");
		let config = TelemetryConfig::from_env(&env(&[
			("OTLP_ENDPOINT", "http://otel"),
			("OTLP_SAMPLING_RATIO", "0.07"),
			("PROMETHEUS_PORT", "9464"),
		]))
		.unwrap();
		assert_eq!(
			config.message(),
			"Telemetry is enabled, sending 7.000000000000001% of traces to http://otel, exposing Prometheus metrics on http://localhost:9464/metrics"
		);
	}

	#[test]
	fn validation() {
		assert!(TelemetryConfig::from_env(&env(&[("OTLP_SAMPLING_RATIO", "2")])).is_err());
		assert!(TelemetryConfig::from_env(&env(&[("PROMETHEUS_PORT", "abc")])).is_err());
		assert!(start_prometheus(1.5).is_err());
	}
}
