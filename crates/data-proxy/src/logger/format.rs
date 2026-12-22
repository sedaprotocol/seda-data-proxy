//! Log line formatting: the rotating logger's `formatPrettyLog`, Effect's
//! `jsonLogger` and Effect's default `prettyLogger`.

use chrono::{DateTime, Local, Utc};

use super::LogLevel;
use crate::js::json::{self, Object, Value};
use crate::js::number::number_to_string;

#[derive(Debug, Clone)]
pub struct LogRecord {
	pub level: LogLevel,
	/// Message parts (`Effect.log(a, b)` logs `[a, b]`).
	pub message: Vec<Value>,
	pub annotations: Vec<(String, Value)>,
	pub fiber_id: String,
	pub date: DateTime<Utc>,
}

/// `Inspectable.toStringUnknown(u, 2)`
pub fn to_string_unknown(value: &Value) -> String {
	match value {
		Value::String(s) => s.to_lossy().into_owned(),
		Value::Number(n) => number_to_string(*n),
		Value::Bool(b) => b.to_string(),
		Value::Null => "null".into(),
		other => json::stringify_pretty(other, 2),
	}
}

fn iso(date: &DateTime<Utc>) -> String {
	date.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

struct Chalk(bool);

impl Chalk {
	fn wrap(&self, open: &str, close: &str, text: &str) -> String {
		if self.0 {
			format!("\x1b[{open}m{text}\x1b[{close}m")
		} else {
			text.to_string()
		}
	}
	fn gray(&self, text: &str) -> String {
		self.wrap("90", "39", text)
	}
	fn red(&self, text: &str) -> String {
		self.wrap("31", "39", text)
	}
	fn yellow(&self, text: &str) -> String {
		self.wrap("33", "39", text)
	}
	fn green(&self, text: &str) -> String {
		self.wrap("32", "39", text)
	}
	fn blue(&self, text: &str) -> String {
		self.wrap("34", "39", text)
	}
	fn bold(&self, text: &str) -> String {
		self.wrap("1", "22", text)
	}
}

/// `formatPrettyLog` of `@seda-protocol/rotating-file-logger`.
pub fn format_pretty(record: &LogRecord, colors: bool) -> String {
	let chalk = Chalk(colors);
	let label = record.level.label();
	let mut out = format!("{} ", chalk.gray(&iso(&record.date)));
	out += &match record.level {
		LogLevel::Fatal | LogLevel::Error => chalk.red(label),
		LogLevel::Warning => chalk.yellow(&format!("{label} ")),
		LogLevel::Info => chalk.green(&format!("{label} ")),
		LogLevel::Debug => chalk.blue(label),
		_ => chalk.gray(label),
	};
	out += &format!(" {}", chalk.bold(&record.fiber_id));

	for (label, value) in &record.annotations {
		if value.is_null() {
			continue;
		}
		out += &format!(" [{label}={}]", chalk.gray(&to_string_unknown(value)));
	}

	out.push(' ');
	out += &record.message.iter().map(to_string_unknown).collect::<Vec<_>>().join("\n");
	out
}

/// Effect `structuredLogger` serialised by `jsonLogger`.
pub fn format_json(record: &LogRecord) -> String {
	let mut object = Object::new();
	let message = match record.message.as_slice() {
		[single] => single.clone(),
		parts => Value::array(parts.to_vec()),
	};
	object.insert("message", message);
	object.insert("logLevel", Value::str(record.level.label()));
	object.insert("timestamp", Value::str(iso(&record.date)));
	let mut annotations = Object::new();
	for (key, value) in &record.annotations {
		annotations.insert(key.as_str(), value.clone());
	}
	object.insert("annotations", Value::object(annotations));
	object.insert("spans", Value::object(Object::new()));
	object.insert("fiberId", Value::str(record.fiber_id.as_str()));
	json::stringify(&Value::object(object))
}

fn effect_color(colors: bool, text: &str, codes: &[&str]) -> String {
	if !colors {
		return text.to_string();
	}
	let mut out = String::new();
	for code in codes {
		out += &format!("\x1b[{code}m");
	}
	format!("{out}{text}\x1b[0m")
}

/// A non-string message part as Node's `console.log` would show it; errors
/// (objects with `_tag` and `message`) print as `Tag: message`.
fn inspect(value: &Value) -> String {
	if let (Some(tag), Some(message)) =
		(value.get("_tag").and_then(Value::as_str), value.get("message").and_then(Value::as_str))
	{
		return format!("{tag}: {message}");
	}
	to_string_unknown(value)
}

/// `console.group()` indentation of every line.
fn indented(text: &str) -> String {
	format!("  {}", text.replace('\n', "\n  "))
}

/// Effect's default `prettyLogger` (`prettyLoggerTty`). Returns all lines.
pub fn format_effect_pretty(record: &LogRecord, colors: bool) -> String {
	let level_codes: &[&str] = match record.level {
		LogLevel::Trace => &["90"],
		LogLevel::Debug => &["34"],
		LogLevel::Info => &["32"],
		LogLevel::Warning => &["33"],
		LogLevel::Error => &["31"],
		LogLevel::Fatal => &["101", "30"],
		_ => &[],
	};
	let time = record.date.with_timezone(&Local).format("%H:%M:%S%.3f").to_string();
	let mut first_line = format!(
		"{} {} ({}):",
		effect_color(colors, &format!("[{time}]"), &["37"]),
		effect_color(colors, record.level.label(), level_codes),
		record.fiber_id
	);

	let mut parts = record.message.iter().peekable();
	if let Some(Value::String(first)) = parts.peek() {
		first_line += &format!(" {}", effect_color(colors, &first.to_lossy(), &["1", "36"]));
		parts.next();
	}

	let mut lines = vec![first_line];
	for part in parts {
		lines.push(indented(&inspect(part)));
	}
	for (key, value) in &record.annotations {
		lines.push(indented(&format!("{} {}", effect_color(colors, &format!("{key}:"), &["1", "37"]), to_string_unknown(value))));
	}
	lines.join("\n")
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::js_object;

	fn record(level: LogLevel, message: Vec<Value>, annotations: Vec<(String, Value)>) -> LogRecord {
		LogRecord {
			level,
			message,
			annotations,
			fiber_id: "#0".into(),
			date: DateTime::parse_from_rfc3339("2026-12-11T18:40:55.304Z").unwrap().with_timezone(&Utc),
		}
	}

	#[test]
	fn pretty_matches_rotating_logger_layout() {
		let r = record(LogLevel::Info, vec![Value::str("Telemetry is disabled")], vec![]);
		assert_eq!(format_pretty(&r, false), "2026-12-11T18:40:55.304Z INFO  #0 Telemetry is disabled");
		let r = record(LogLevel::Warning, vec![Value::str("careful\n")], vec![]);
		assert_eq!(format_pretty(&r, false), "2026-12-11T18:40:55.304Z WARN  #0 careful\n");
		let r = record(
			LogLevel::Debug,
			vec![Value::str("Received request GET /x"), Value::object(js_object! { "method" => Value::str("GET") })],
			vec![("requestId".into(), Value::str("abc")), ("skip".into(), Value::Null), ("n".into(), Value::Number(1.0))],
		);
		assert_eq!(
			format_pretty(&r, false),
			"2026-12-11T18:40:55.304Z DEBUG #0 [requestId=abc] [n=1] Received request GET /x\n{\n  \"method\": \"GET\"\n}"
		);
		let r = record(LogLevel::Fatal, vec![Value::str("boom")], vec![]);
		assert_eq!(format_pretty(&r, false), "2026-12-11T18:40:55.304Z FATAL #0 boom");
	}

	#[test]
	fn pretty_colors() {
		let r = record(LogLevel::Info, vec![Value::str("hi")], vec![("_name".into(), Value::str("x"))]);
		assert_eq!(
			format_pretty(&r, true),
			"\x1b[90m2026-12-11T18:40:55.304Z\x1b[39m \x1b[32mINFO \x1b[39m \x1b[1m#0\x1b[22m [_name=\x1b[90mx\x1b[39m] hi"
		);
	}

	#[test]
	fn json_line_shape() {
		let r = record(LogLevel::Info, vec![Value::str("hello")], vec![("_name".into(), Value::str("volmex"))]);
		assert_eq!(
			format_json(&r),
			r##"{"message":"hello","logLevel":"INFO","timestamp":"2026-12-11T18:40:55.304Z","annotations":{"_name":"volmex"},"spans":{},"fiberId":"#0"}"##
		);
		let r = record(LogLevel::Warning, vec![Value::str("a"), Value::object(js_object! { "k" => Value::Number(1.0) })], vec![]);
		assert!(format_json(&r).starts_with(r#"{"message":["a",{"k":1}],"logLevel":"WARN""#));
	}

	#[test]
	fn effect_pretty_layout() {
		let r = record(LogLevel::Info, vec![Value::str("Using config: x")], vec![]);
		let line = format_effect_pretty(&r, false);
		assert!(line.starts_with('[') && line.ends_with("] INFO (#0): Using config: x"), "{line}");
		let r = record(LogLevel::Info, vec![Value::str("")], vec![]);
		assert!(format_effect_pretty(&r, false).ends_with("INFO (#0): "));
		let error = Value::object(js_object! { "_tag" => Value::str("E"), "message" => Value::str("m") });
		let r = record(LogLevel::Error, vec![error], vec![]);
		assert!(format_effect_pretty(&r, false).ends_with("ERROR (#0):\n  E: m"));
	}
}
