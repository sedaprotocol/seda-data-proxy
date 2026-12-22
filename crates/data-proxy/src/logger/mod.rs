//! `tracing` equivalent of `@seda-protocol/rotating-file-logger` (used by
//! `run`) and of Effect's default pretty logger (used by the other commands).
//!
//! Conventions for log call sites:
//! - `tracing::error!(fatal = true, "...")` logs at FATAL.
//! - Other event fields are printed like extra Effect log message parts: the
//!   fields form one object (`Effect.logInfo("msg", { a, b })`). A field whose
//!   value (via `%`/`?`) is a JSON object or array is embedded as JSON.
//! - `field_message = ...` logs an attribute named `message` (a plain
//!   `message` field would replace the log message itself).
//! - `json_message = %json` replaces the message by a JSON value (like logging
//!   an object instead of a string).
//! - Fields of the enclosing spans (`requestId`, `method`, `path`, `_name`, ...)
//!   become annotations.

mod file;
mod format;
mod layer;

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use parking_lot::RwLock;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::Registry;

pub use file::{FileSink, ROTATED_FILE_CONFIG_FILE};
pub use layer::LogLayer;

/// Effect `LogLevel.Literal`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LogLevel {
	All,
	Trace,
	Debug,
	Info,
	Warning,
	Error,
	Fatal,
	None,
}

impl LogLevel {
	/// `Config.literal("None", "All", ...)` after `firstLetterToUpperCase`.
	pub fn from_literal(value: &str) -> Option<LogLevel> {
		Some(match value {
			"None" | "none" => LogLevel::None,
			"All" | "all" => LogLevel::All,
			"Fatal" | "fatal" => LogLevel::Fatal,
			"Error" | "error" => LogLevel::Error,
			"Warning" | "warning" => LogLevel::Warning,
			"Info" | "info" => LogLevel::Info,
			"Debug" | "debug" => LogLevel::Debug,
			"Trace" | "trace" => LogLevel::Trace,
			_ => return None,
		})
	}

	/// `logLevel.label`
	pub fn label(self) -> &'static str {
		match self {
			LogLevel::All => "ALL",
			LogLevel::Trace => "TRACE",
			LogLevel::Debug => "DEBUG",
			LogLevel::Info => "INFO",
			LogLevel::Warning => "WARN",
			LogLevel::Error => "ERROR",
			LogLevel::Fatal => "FATAL",
			LogLevel::None => "OFF",
		}
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StdoutFormat {
	Pretty,
	Json,
}

#[derive(Debug, Clone)]
pub enum Style {
	/// `provideRotatingFileLoggerWithOptions`
	Rotating { stdout_format: StdoutFormat },
	/// Effect's default `prettyLogger` (`NodeRuntime.runMain`).
	EffectPretty,
}

#[derive(Debug, Clone)]
pub struct RotatingFileLoggerOptions {
	pub log_level: LogLevel,
	pub stdout_format: StdoutFormat,
	pub file_logging: bool,
	pub batch_window: Duration,
	pub log_dir: String,
	pub max_files: f64,
}

static SECRETS: RwLock<Vec<String>> = RwLock::new(Vec::new());
static FILE_SINK: OnceLock<Arc<FileSink>> = OnceLock::new();

/// Registers a value that is replaced by `<redacted>` in all log output.
pub fn add_secret(secret: impl Into<String>) {
	let secret = secret.into();
	if secret.is_empty() {
		return;
	}
	let mut secrets = SECRETS.write();
	if !secrets.contains(&secret) {
		secrets.push(secret);
	}
}

/// The `mapOutput` hook of `run`: `output.replaceAll(secret, "<redacted>")`.
pub fn redact(output: &str) -> String {
	let secrets = SECRETS.read();
	let mut output = output.to_string();
	for secret in secrets.iter() {
		if output.contains(secret.as_str()) {
			output = output.replace(secret.as_str(), "<redacted>");
		}
	}
	output
}

/// Writes pending file log lines (the 1s batch) immediately.
pub fn flush() {
	if let Some(sink) = FILE_SINK.get() {
		sink.flush();
	}
}

/// Flushes the file logs and exits, for the `process.exit(code)` call sites.
pub fn exit(code: i32) -> ! {
	flush();
	std::process::exit(code)
}

/// `LOG_STDOUT_FORMAT`, `LOG_FILE_ENABLED`, `LOG_MAX_FILES` and `LOG_DIR` with
/// their Effect `Config` defaults and error messages.
pub fn rotating_options_from_env(
	log_level: LogLevel,
	env: &dyn Fn(&str) -> Option<String>,
) -> Result<RotatingFileLoggerOptions, String> {
	let stdout_format = match env("LOG_STDOUT_FORMAT").as_deref() {
		None => StdoutFormat::Pretty,
		Some("pretty") => StdoutFormat::Pretty,
		Some("json") => StdoutFormat::Json,
		Some(other) => {
			return Err(format!(
				"(Invalid data at LOG_STDOUT_FORMAT: \"Expected one of (pretty, json) but received \"{other}\"\")"
			))
		}
	};
	let file_logging = match env("LOG_FILE_ENABLED").as_deref() {
		None => true,
		Some("true" | "yes" | "on" | "1" | "y") => true,
		Some("false" | "no" | "off" | "0" | "n") => false,
		Some(other) => {
			return Err(format!("(Invalid data at LOG_FILE_ENABLED: \"Expected a boolean value but received \"{other}\"\")"))
		}
	};
	let max_files = match env("LOG_MAX_FILES") {
		None => 14.0,
		Some(value) => {
			let number = crate::js::number::string_to_number(&value);
			if number.is_nan() {
				return Err(format!("(Invalid data at LOG_MAX_FILES: \"Expected a number value but received \"{value}\"\")"));
			}
			number
		}
	};
	Ok(RotatingFileLoggerOptions {
		log_level,
		stdout_format,
		file_logging,
		batch_window: Duration::from_secs(1),
		log_dir: env("LOG_DIR").unwrap_or_else(|| "logs".into()),
		max_files,
	})
}

/// Holds the background file writer; dropping it flushes pending lines.
pub struct LoggerGuard {
	sink: Option<Arc<FileSink>>,
}

impl Drop for LoggerGuard {
	fn drop(&mut self) {
		if let Some(sink) = &self.sink {
			sink.flush();
		}
	}
}

type ExtraLayer = Box<dyn tracing_subscriber::Layer<Registry> + Send + Sync>;

/// Installs the rotating file logger as the global `tracing` subscriber.
/// `extra` is composed underneath (used for the OpenTelemetry layer).
pub fn init_rotating(options: &RotatingFileLoggerOptions, extra: Option<ExtraLayer>) -> Result<LoggerGuard, String> {
	let sink = if options.file_logging {
		let sink = Arc::new(FileSink::open(&options.log_dir, options.max_files)?);
		FileSink::spawn_flusher(&sink, options.batch_window);
		let _ = FILE_SINK.set(sink.clone());
		Some(sink)
	} else {
		None
	};
	let layer = LogLayer::new(
		Style::Rotating { stdout_format: options.stdout_format },
		options.log_level,
		sink.clone(),
		crate::cli::node::stdout_is_tty(),
	);
	install(layer, extra)?;
	Ok(LoggerGuard { sink })
}

/// Installs Effect's default pretty logger (minimum level `min_level`).
pub fn init_effect_pretty(min_level: LogLevel) -> Result<(), String> {
	install(LogLayer::new(Style::EffectPretty, min_level, None, crate::cli::node::stdout_is_tty()), None)
}

fn install(layer: LogLayer, extra: Option<ExtraLayer>) -> Result<(), String> {
	let subscriber = Registry::default().with(extra).with(layer);
	tracing::subscriber::set_global_default(subscriber).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn log_level_literals() {
		assert_eq!(LogLevel::from_literal("debug"), Some(LogLevel::Debug));
		assert_eq!(LogLevel::from_literal("Warning"), Some(LogLevel::Warning));
		assert_eq!(LogLevel::from_literal("WARNING"), None);
		assert!(LogLevel::Fatal > LogLevel::Error && LogLevel::Trace > LogLevel::All);
		assert_eq!(LogLevel::Warning.label(), "WARN");
	}

	#[test]
	fn options_from_env() {
		let env = |pairs: &'static [(&'static str, &'static str)]| {
			move |key: &str| pairs.iter().find(|(k, _)| *k == key).map(|(_, v)| v.to_string())
		};
		let defaults = rotating_options_from_env(LogLevel::Info, &env(&[])).unwrap();
		assert_eq!(defaults.stdout_format, StdoutFormat::Pretty);
		assert!(defaults.file_logging);
		assert_eq!(defaults.max_files, 14.0);
		assert_eq!(defaults.log_dir, "logs");
		assert_eq!(defaults.batch_window, Duration::from_secs(1));

		let custom = rotating_options_from_env(
			LogLevel::Info,
			&env(&[("LOG_STDOUT_FORMAT", "json"), ("LOG_FILE_ENABLED", "false"), ("LOG_MAX_FILES", "3"), ("LOG_DIR", "/tmp/x")]),
		)
		.unwrap();
		assert_eq!(custom.stdout_format, StdoutFormat::Json);
		assert!(!custom.file_logging);
		assert_eq!(custom.max_files, 3.0);

		assert_eq!(
			rotating_options_from_env(LogLevel::Info, &env(&[("LOG_STDOUT_FORMAT", "xml")])).unwrap_err(),
			"(Invalid data at LOG_STDOUT_FORMAT: \"Expected one of (pretty, json) but received \"xml\"\")"
		);
		assert!(rotating_options_from_env(LogLevel::Info, &env(&[("LOG_FILE_ENABLED", "maybe")])).is_err());
		assert!(rotating_options_from_env(LogLevel::Info, &env(&[("LOG_MAX_FILES", "many")])).is_err());
	}

	#[test]
	fn redaction_replaces_every_secret() {
		add_secret("hunter2-redaction-test");
		add_secret("");
		assert_eq!(redact("a hunter2-redaction-test b hunter2-redaction-test"), "a <redacted> b <redacted>");
	}
}
