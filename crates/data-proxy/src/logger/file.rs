//! The rotating JSON-lines file logger: daily `YYYY-MM-DD.log` files (local
//! date) in `LOG_DIR`, tracked in `rotating-logger.json`, written in batches.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;

use parking_lot::Mutex;

use crate::cli::node::path_resolve;
use crate::js::json::{self, Object, Value};

pub const ROTATED_FILE_CONFIG_FILE: &str = "rotating-logger.json";
const CURRENT_CONFIG_VERSION: f64 = 1.0;

#[derive(Debug, Clone, PartialEq)]
struct RotatedFile {
	date: f64,
	file_path: String,
}

/// The in-memory `config` of the TS logger. When no state file existed, the
/// file is written with the first log file but `files` stays empty in memory
/// (so that first file is never rotated away), exactly like TS.
#[derive(Debug, Clone, PartialEq)]
struct RotatingConfig {
	version: f64,
	files: Vec<RotatedFile>,
}

impl RotatingConfig {
	fn to_json(&self) -> Value {
		let mut root = Object::new();
		root.insert("version", Value::Number(self.version));
		root.insert("files", Value::array(self.files.iter().map(rotated_file_json).collect()));
		Value::object(root)
	}
}

fn rotated_file_json(file: &RotatedFile) -> Value {
	let mut object = Object::new();
	object.insert("date", Value::Number(file.date));
	object.insert("filePath", Value::str(file.file_path.as_str()));
	Value::object(object)
}

/// `Schema.parseJson(Struct({ version: optional default 1, files: Array(Struct({ date, filePath })) }))`
fn decode_config(raw: &str) -> Result<RotatingConfig, String> {
	let value = json::parse(raw).map_err(|e| format!("Failed to parse {ROTATED_FILE_CONFIG_FILE}: {e:?}"))?;
	let invalid = || format!("Invalid {ROTATED_FILE_CONFIG_FILE}");
	let object = value.as_object().ok_or_else(invalid)?;
	let version = match object.get("version") {
		None => CURRENT_CONFIG_VERSION,
		Some(v) => v.as_f64().ok_or_else(invalid)?,
	};
	let files = object
		.get("files")
		.and_then(Value::as_array)
		.ok_or_else(invalid)?
		.iter()
		.map(|file| {
			Ok(RotatedFile {
				date: file.get("date").and_then(Value::as_f64).ok_or_else(invalid)?,
				file_path: file.get("filePath").and_then(Value::as_str).ok_or_else(invalid)?.to_string(),
			})
		})
		.collect::<Result<Vec<_>, String>>()?;
	Ok(RotatingConfig { version, files })
}

fn now_millis() -> f64 {
	chrono::Utc::now().timestamp_millis() as f64
}

/// `createFileName`: local date.
fn create_file_name() -> String {
	chrono::Local::now().format("%Y-%m-%d.log").to_string()
}

fn open_append(path: &Path) -> Result<File, String> {
	OpenOptions::new()
		.read(true)
		.append(true)
		.create(true)
		.open(path)
		.map_err(|e| format!("Failed to open log file {}: {e}", path.display()))
}

struct State {
	config: RotatingConfig,
	open_path: String,
	file: File,
}

pub struct FileSink {
	dir: PathBuf,
	max_files: f64,
	pending: Mutex<Vec<String>>,
	state: Mutex<State>,
}

impl FileSink {
	pub fn open(log_dir: &str, max_files: f64) -> Result<FileSink, String> {
		let dir = path_resolve(log_dir);
		std::fs::create_dir_all(&dir).map_err(|e| format!("Failed to create log directory {}: {e}", dir.display()))?;

		let config_path = dir.join(ROTATED_FILE_CONFIG_FILE);
		let config = if config_path.exists() {
			let raw = std::fs::read_to_string(&config_path).map_err(|e| e.to_string())?;
			decode_config(&raw)?
		} else {
			RotatingConfig { version: CURRENT_CONFIG_VERSION, files: Vec::new() }
		};

		let open_path = match config.files.last() {
			Some(last) => last.file_path.clone(),
			None => {
				let file_path = dir.join(create_file_name()).to_string_lossy().into_owned();
				let mut initial = Object::new();
				initial.insert(
					"files",
					Value::array(vec![rotated_file_json(&RotatedFile { date: now_millis(), file_path: file_path.clone() })]),
				);
				std::fs::write(&config_path, json::stringify_pretty(&Value::object(initial), 2))
					.map_err(|e| format!("Failed to write {}: {e}", config_path.display()))?;
				file_path
			}
		};
		let file = open_append(Path::new(&open_path))?;

		Ok(FileSink { dir, max_files, pending: Mutex::new(Vec::new()), state: Mutex::new(State { config, open_path, file }) })
	}

	/// Starts the batch window timer (`Logger.batched`).
	pub fn spawn_flusher(sink: &Arc<FileSink>, window: Duration) {
		let weak: Weak<FileSink> = Arc::downgrade(sink);
		std::thread::Builder::new()
			.name("log-file-writer".into())
			.spawn(move || loop {
				std::thread::sleep(window);
				match weak.upgrade() {
					Some(sink) => sink.flush(),
					None => break,
				}
			})
			.expect("spawn log writer thread");
	}

	pub fn push(&self, line: String) {
		self.pending.lock().push(line);
	}

	pub fn flush(&self) {
		let mut state = self.state.lock();
		let lines = std::mem::take(&mut *self.pending.lock());
		if lines.is_empty() {
			return;
		}
		if let Err(error) = self.write_batch(&mut state, &lines) {
			eprintln!("FATAL error in logs {error}");
		}
	}

	fn write_batch(&self, state: &mut State, lines: &[String]) -> Result<(), String> {
		let file_path = self.dir.join(create_file_name()).to_string_lossy().into_owned();

		if state.open_path != file_path {
			state.file = open_append(Path::new(&file_path))?;
			state.open_path = file_path.clone();
			state.config.files.push(RotatedFile { date: now_millis(), file_path });

			if (state.config.files.len() as f64) > self.max_files {
				let oldest = state.config.files.remove(0);
				std::fs::remove_file(&oldest.file_path)
					.map_err(|e| format!("SystemError: NotFound: FileSystem.remove ({}): {e}", oldest.file_path))?;
			}

			let config_path = self.dir.join(ROTATED_FILE_CONFIG_FILE);
			std::fs::write(&config_path, json::stringify_pretty(&state.config.to_json(), 2)).map_err(|e| e.to_string())?;
		}

		let output = super::redact(&lines.join("\n"));
		state.file.write_all(format!("{output}\n").as_bytes()).map_err(|e| e.to_string())
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn temp_dir(name: &str) -> PathBuf {
		let dir = std::env::temp_dir().join(format!("dp-logger-{name}-{}", std::process::id()));
		let _ = std::fs::remove_dir_all(&dir);
		dir
	}

	#[test]
	fn writes_batched_lines_and_state_file() {
		let dir = temp_dir("fresh");
		let sink = FileSink::open(dir.to_str().unwrap(), 14.0).unwrap();
		sink.push("{\"message\":\"hello\"}".into());
		sink.push("{\"message\":\"world\"}".into());
		assert_eq!(std::fs::read_to_string(dir.join(create_file_name())).unwrap(), "");
		sink.flush();
		assert_eq!(
			std::fs::read_to_string(dir.join(create_file_name())).unwrap(),
			"{\"message\":\"hello\"}\n{\"message\":\"world\"}\n"
		);

		let state = json::parse(&std::fs::read_to_string(dir.join(ROTATED_FILE_CONFIG_FILE)).unwrap()).unwrap();
		let files = state.get("files").and_then(Value::as_array).unwrap();
		assert_eq!(files.len(), 1);
		assert!(state.get("version").is_none());
		assert!(files[0].get("filePath").and_then(Value::as_str).unwrap().ends_with(&create_file_name()));
	}

	#[test]
	fn rotates_from_existing_state_and_removes_oldest() {
		let dir = temp_dir("rotate");
		std::fs::create_dir_all(&dir).unwrap();
		let old_a = dir.join("2020-01-01.log");
		let old_b = dir.join("2020-01-02.log");
		std::fs::write(&old_a, "a\n").unwrap();
		std::fs::write(&old_b, "b\n").unwrap();
		let state = format!(
			"{{\n  \"files\": [\n    {{\"date\": 1, \"filePath\": {}}},\n    {{\"date\": 2, \"filePath\": {}}}\n  ]\n}}",
			json::quote(old_a.to_str().unwrap()),
			json::quote(old_b.to_str().unwrap())
		);
		std::fs::write(dir.join(ROTATED_FILE_CONFIG_FILE), state).unwrap();

		let sink = FileSink::open(dir.to_str().unwrap(), 2.0).unwrap();
		sink.push("line".into());
		sink.flush();

		assert!(!old_a.exists());
		assert_eq!(std::fs::read_to_string(&old_b).unwrap(), "b\n");
		assert_eq!(std::fs::read_to_string(dir.join(create_file_name())).unwrap(), "line\n");
		let state = std::fs::read_to_string(dir.join(ROTATED_FILE_CONFIG_FILE)).unwrap();
		assert!(state.starts_with("{\n  \"version\": 1,\n  \"files\": [\n    {\n      \"date\": 2,"));
	}

	#[test]
	fn rejects_invalid_state_file() {
		let dir = temp_dir("invalid");
		std::fs::create_dir_all(&dir).unwrap();
		std::fs::write(dir.join(ROTATED_FILE_CONFIG_FILE), "{\"files\": 1}").unwrap();
		assert!(FileSink::open(dir.to_str().unwrap(), 14.0).is_err());
	}
}
