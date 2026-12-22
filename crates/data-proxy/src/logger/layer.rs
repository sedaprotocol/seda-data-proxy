//! The `tracing_subscriber` layer turning events into Effect-style log lines.

use std::fmt;
use std::io::Write;
use std::sync::Arc;

use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};
use tracing_subscriber::layer::Context;
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::Layer;

use super::file::FileSink;
use super::format::{format_effect_pretty, format_json, format_pretty, LogRecord};
use super::{redact, LogLevel, StdoutFormat, Style};
use crate::js::json::{self, Object, Value};

/// Only events from this project are logged (dependencies such as hyper or
/// opentelemetry emit their own `tracing` events).
const LOGGED_TARGET_PREFIXES: [&str; 3] = ["data_proxy", "dataproxy", "seda_data_proxy"];

pub struct LogLayer {
	style: Style,
	min_level: LogLevel,
	file: Option<Arc<FileSink>>,
	colors: bool,
}

impl LogLayer {
	pub fn new(style: Style, min_level: LogLevel, file: Option<Arc<FileSink>>, stdout_is_tty: bool) -> LogLayer {
		let colors = match style {
			// chalk (supports-color)
			Style::Rotating { .. } => match std::env::var("FORCE_COLOR").ok().as_deref() {
				Some("0" | "false") => false,
				Some(_) => true,
				None => stdout_is_tty && std::env::var("TERM").ok().as_deref() != Some("dumb"),
			},
			Style::EffectPretty => stdout_is_tty,
		};
		LogLayer { style, min_level, file, colors }
	}

	fn level_may_pass(&self, level: &Level) -> bool {
		let best_case = match *level {
			Level::ERROR => LogLevel::Fatal,
			Level::WARN => LogLevel::Warning,
			Level::INFO => LogLevel::Info,
			Level::DEBUG => LogLevel::Debug,
			Level::TRACE => LogLevel::Trace,
		};
		self.min_level != LogLevel::None && best_case >= self.min_level
	}

	fn write(&self, record: &LogRecord) {
		let to_stderr;
		let output = match &self.style {
			Style::Rotating { stdout_format } => {
				let line = match stdout_format {
					StdoutFormat::Pretty => format_pretty(record, self.colors),
					StdoutFormat::Json => format_json(record),
				};
				if let Some(file) = &self.file {
					file.push(match stdout_format {
						StdoutFormat::Json => line.clone(),
						StdoutFormat::Pretty => format_json(record),
					});
				}
				to_stderr = matches!(record.level, LogLevel::Warning | LogLevel::Error | LogLevel::Fatal);
				redact(&line)
			}
			Style::EffectPretty => {
				to_stderr = false;
				redact(&format_effect_pretty(record, self.colors))
			}
		};

		let mut bytes = output.into_bytes();
		bytes.push(b'\n');
		let _ = if to_stderr {
			std::io::stderr().lock().write_all(&bytes)
		} else {
			std::io::stdout().lock().write_all(&bytes)
		};
	}
}

/// Span fields, recorded as annotations.
struct SpanFields(Vec<(String, Value)>);

fn insert_field(fields: &mut Vec<(String, Value)>, name: &str, value: Value) {
	match fields.iter_mut().find(|(key, _)| key == name) {
		Some(entry) => entry.1 = value,
		None => fields.push((name.to_string(), value)),
	}
}

/// A `?`/`%` field value: JSON objects/arrays are embedded, everything else
/// is a string.
fn debug_value(formatted: String) -> Value {
	if formatted.starts_with('{') || formatted.starts_with('[') {
		if let Ok(value) = json::parse(&formatted) {
			return value;
		}
	}
	Value::str(formatted)
}

struct FieldCollector<'a> {
	fields: &'a mut Vec<(String, Value)>,
}

impl Visit for FieldCollector<'_> {
	fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
		insert_field(self.fields, field.name(), debug_value(format!("{value:?}")));
	}
	fn record_str(&mut self, field: &Field, value: &str) {
		insert_field(self.fields, field.name(), Value::str(value));
	}
	fn record_i64(&mut self, field: &Field, value: i64) {
		insert_field(self.fields, field.name(), Value::Number(value as f64));
	}
	fn record_u64(&mut self, field: &Field, value: u64) {
		insert_field(self.fields, field.name(), Value::Number(value as f64));
	}
	fn record_f64(&mut self, field: &Field, value: f64) {
		insert_field(self.fields, field.name(), Value::Number(value));
	}
	fn record_bool(&mut self, field: &Field, value: bool) {
		insert_field(self.fields, field.name(), Value::Bool(value));
	}
}

/// `message` is the event's own message in `tracing`, so a log attribute
/// named `message` (`Effect.logWarning("...", { message })`) is spelled
/// `field_message` at the call site.
fn field_name(name: &str) -> &str {
	match name {
		"field_message" => "message",
		name => name,
	}
}

#[derive(Default)]
struct EventVisitor {
	message: Option<String>,
	json_message: Option<Value>,
	fatal: bool,
	fields: Vec<(String, Value)>,
	/// `_name = ...` on an event is `Effect.annotateLogs("_name", ...)`: an
	/// annotation, not a message attribute.
	name: Option<String>,
}

impl Visit for EventVisitor {
	fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
		match field.name() {
			"message" => self.message = Some(format!("{value:?}")),
			"_name" => self.name = Some(format!("{value:?}")),
			"json_message" => {
				let text = format!("{value:?}");
				self.json_message = Some(json::parse(&text).unwrap_or_else(|_| Value::str(text)));
			}
			name => insert_field(&mut self.fields, field_name(name), debug_value(format!("{value:?}"))),
		}
	}
	fn record_str(&mut self, field: &Field, value: &str) {
		match field.name() {
			"message" => self.message = Some(value.to_string()),
			"_name" => self.name = Some(value.to_string()),
			"json_message" => self.json_message = Some(json::parse(value).unwrap_or_else(|_| Value::str(value))),
			name => insert_field(&mut self.fields, field_name(name), Value::str(value)),
		}
	}
	fn record_i64(&mut self, field: &Field, value: i64) {
		insert_field(&mut self.fields, field_name(field.name()), Value::Number(value as f64));
	}
	fn record_u64(&mut self, field: &Field, value: u64) {
		insert_field(&mut self.fields, field_name(field.name()), Value::Number(value as f64));
	}
	fn record_f64(&mut self, field: &Field, value: f64) {
		insert_field(&mut self.fields, field_name(field.name()), Value::Number(value));
	}
	fn record_bool(&mut self, field: &Field, value: bool) {
		if field.name() == "fatal" {
			self.fatal = value;
		} else {
			insert_field(&mut self.fields, field.name(), Value::Bool(value));
		}
	}
}

/// `FiberId.threadName`: the tokio task id stands in for the fiber id.
fn fiber_id() -> String {
	match tokio::task::try_id() {
		Some(id) => format!("#{id}"),
		None => "#0".into(),
	}
}

fn is_logged_target(target: &str) -> bool {
	LOGGED_TARGET_PREFIXES.iter().any(|prefix| target.starts_with(prefix))
}

impl<S> Layer<S> for LogLayer
where
	S: Subscriber + for<'a> LookupSpan<'a>,
{
	fn enabled(&self, metadata: &Metadata<'_>, _ctx: Context<'_, S>) -> bool {
		// Spans carry annotations (and feed OpenTelemetry), so they always pass.
		metadata.is_span() || (is_logged_target(metadata.target()) && self.level_may_pass(metadata.level()))
	}

	fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
		let Some(span) = ctx.span(id) else { return };
		let mut fields = Vec::new();
		attrs.record(&mut FieldCollector { fields: &mut fields });
		span.extensions_mut().insert(SpanFields(fields));
	}

	fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
		let Some(span) = ctx.span(id) else { return };
		let mut extensions = span.extensions_mut();
		if let Some(SpanFields(fields)) = extensions.get_mut::<SpanFields>() {
			values.record(&mut FieldCollector { fields });
		}
	}

	fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
		let metadata = event.metadata();
		if !is_logged_target(metadata.target()) {
			return;
		}

		let mut visitor = EventVisitor::default();
		event.record(&mut visitor);

		let level = match *metadata.level() {
			Level::ERROR if visitor.fatal => LogLevel::Fatal,
			Level::ERROR => LogLevel::Error,
			Level::WARN => LogLevel::Warning,
			Level::INFO => LogLevel::Info,
			Level::DEBUG => LogLevel::Debug,
			Level::TRACE => LogLevel::Trace,
		};
		if self.min_level == LogLevel::None || level < self.min_level {
			return;
		}

		let mut message = Vec::with_capacity(2);
		match (visitor.json_message, visitor.message) {
			(Some(json_message), _) => message.push(json_message),
			(None, Some(text)) => message.push(Value::str(text)),
			(None, None) => {}
		}
		if !visitor.fields.is_empty() {
			let mut object = Object::new();
			for (key, value) in visitor.fields {
				object.insert(key, value);
			}
			message.push(Value::object(object));
		}

		let mut annotations = Vec::new();
		if let Some(scope) = ctx.event_scope(event) {
			for span in scope.from_root() {
				if let Some(SpanFields(fields)) = span.extensions().get::<SpanFields>() {
					for (key, value) in fields {
						insert_field(&mut annotations, key, value.clone());
					}
				}
			}
		}
		if let Some(name) = visitor.name {
			insert_field(&mut annotations, "_name", Value::str(name));
		}

		self.write(&LogRecord { level, message, annotations, fiber_id: fiber_id(), date: chrono::Utc::now() });
	}
}
