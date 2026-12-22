//! `dataproxy enable-fast [allowed-clients]`

use std::io::{BufRead, Write};

use tracing::{error, info, warn};

use super::command::Matches;
use super::node;
use crate::config::config_parser::parse_config_from_process_env;
use crate::js::json::{self, Object, Value};
use crate::js::number::number_to_string;
use crate::logger::{self, LogLevel};

/// `String(value)`
fn js_string(value: &Value) -> String {
	match value {
		Value::Null => "null".into(),
		Value::Bool(b) => b.to_string(),
		Value::Number(n) => number_to_string(*n),
		Value::String(s) => s.to_lossy().into_owned(),
		Value::Array(items) => items
			.iter()
			.map(|item| if item.is_null() { String::new() } else { js_string(item) })
			.collect::<Vec<_>>()
			.join(","),
		Value::Object(_) => "[object Object]".into(),
	}
}

fn truthy(value: Option<&Value>) -> bool {
	match value {
		None | Some(Value::Null) => false,
		Some(Value::Bool(b)) => *b,
		Some(Value::Number(n)) => *n != 0.0 && !n.is_nan(),
		Some(Value::String(s)) => !s.is_empty(),
		Some(_) => true,
	}
}

/// `typeof value` + `'value'` as used in V8's "Cannot create property" message.
fn describe_primitive(value: &Value) -> String {
	format!("{} '{}'", value.type_of(), js_string(value))
}

fn print_list(clients: &[Value]) {
	for (index, client) in clients.iter().enumerate() {
		println!("- [{}]: {}", index + 1, js_string(client));
	}
}

fn plural(count: usize) -> &'static str {
	if count == 1 {
		""
	} else {
		"s"
	}
}

fn ask_for_confirmation(question: &str) -> bool {
	print!("{question}");
	let _ = std::io::stdout().flush();
	let mut answer = String::new();
	let _ = std::io::stdin().lock().read_line(&mut answer);
	let answer = answer.trim_end_matches(['\n', '\r']).to_lowercase();
	answer == "y" || answer == "yes"
}

/// An uncaught exception inside the Effect program (a defect).
fn defect(message: String) -> ! {
	error!("{message}");
	logger::exit(1)
}

pub fn enable_fast(matches: &Matches) {
	if let Err(e) = logger::init_effect_pretty(LogLevel::Info) {
		eprintln!("{e}");
	}
	let config_path = matches.str("config").unwrap_or_default();
	let allowed_clients = matches.arg(0);
	let print_only = matches.flag("print");

	if !node::exists(&config_path) {
		error!("Config file {config_path} does not exist, please run 'bun start init' to create it");
		logger::exit(1);
	}

	info!("Reading config from: {config_path}");
	let content = match node::read_file(&config_path) {
		Ok(content) => content,
		Err(e) => defect(e.effect_system_error("readFile", &config_path)),
	};
	let mut config = match crate::js::json5::parse(&String::from_utf8_lossy(&content)) {
		Ok(config) => config,
		Err(e) => defect(e.to_string()),
	};

	// `config.sedaFast`, and whether assignments to it are kept by `JSON.stringify`.
	let root_is_object = config.as_object().is_some();
	match &config {
		Value::Null => defect("TypeError: Cannot read properties of null (reading 'sedaFast')".into()),
		Value::Object(_) | Value::Array(_) => {}
		primitive => defect(format!("TypeError: Cannot create property 'sedaFast' on {}", describe_primitive(primitive))),
	}
	let current = config.get("sedaFast").filter(|_| root_is_object).cloned();
	let mut seda_fast = match current {
		Some(value) if truthy(Some(&value)) => value,
		_ => Value::object(Object::new()),
	};

	let existing_clients: Vec<Value> = match seda_fast.get("allowedClients") {
		Some(Value::Array(items)) => items.to_vec(),
		_ => Vec::new(),
	};
	let is_existing = |client: &str| existing_clients.iter().any(|c| c.as_str() == Some(client));

	let mut new_clients: Vec<String> = Vec::new();
	let trimmed = allowed_clients.as_deref().map(crate::dotenvx::parse::js_trim).unwrap_or("");
	if !trimmed.is_empty() {
		new_clients = allowed_clients
			.as_deref()
			.unwrap_or_default()
			.split(',')
			.map(|key| crate::dotenvx::parse::js_trim(key).to_string())
			.filter(|key| !key.is_empty())
			.collect();
		if new_clients.is_empty() {
			error!("No valid client public keys provided");
			error!("Please provide client public keys, use `enable-fast \"pubkey1,pubkey2\"`");
			logger::exit(1);
		}
	} else if !existing_clients.is_empty() {
		info!("No new clients provided, keeping existing ones...");
	} else {
		error!("No allowed clients provided and none exist in config");
		error!("Please provide client public keys, use `enable-fast \"pubkey1,pubkey2\"`");
		logger::exit(1);
	}

	let already_exists: Vec<Value> = new_clients.iter().filter(|c| is_existing(c)).map(|c| c.as_str().into()).collect();
	let actually_new: Vec<Value> = new_clients.iter().filter(|c| !is_existing(c)).map(|c| c.as_str().into()).collect();
	let final_clients: Vec<Value> = existing_clients.iter().chain(actually_new.iter()).cloned().collect();

	if !new_clients.is_empty() {
		if !existing_clients.is_empty() {
			info!("\nCurrent allowed clients:");
			print_list(&existing_clients);
		}
		if !already_exists.is_empty() {
			info!("\nAlready exists (will be skipped):");
			print_list(&already_exists);
		}
		if !actually_new.is_empty() {
			println!("\nAdding new clients:");
			print_list(&actually_new);
		}
		println!("\nFinal allowed clients:");
		print_list(&final_clients);

		if !actually_new.is_empty() && !print_only && !existing_clients.is_empty() {
			if !ask_for_confirmation("\nContinue? (y/N): ") {
				info!("Operation cancelled");
				logger::exit(0);
			}
		} else if actually_new.is_empty() {
			info!("\nNo new clients to add. All provided clients already exist.");
			logger::exit(0);
		}
	}

	let was_enabled = truthy(seda_fast.get("enable"));
	match &mut seda_fast {
		Value::Object(object) => {
			let object = std::sync::Arc::make_mut(object);
			object.insert("enable", Value::Bool(true));
			object.insert("allowedClients", Value::array(final_clients.clone()));
		}
		Value::Array(_) => {}
		primitive => defect(format!("TypeError: Cannot create property 'enable' on {}", describe_primitive(primitive))),
	}
	if let Value::Object(root) = &mut config {
		std::sync::Arc::make_mut(root).insert("sedaFast", seda_fast);
	}

	let (result, _, warnings) = parse_config_from_process_env(&config);
	for warning in &warnings {
		warn!("{warning}");
	}
	if let Err(e) = result {
		error!("\nConfiguration validation failed:");
		error!("{e}");
		logger::exit(1);
	}

	let output = json::stringify_pretty(&config, 2);
	if print_only {
		info!("\n📄 Content of the updated configuration file:");
		info!("{output}");
		return;
	}

	if let Err(e) = node::write_file(&config_path, output.as_bytes()) {
		defect(e.effect_system_error("writeFile", &config_path));
	}
	let count = final_clients.len();
	if !was_enabled {
		info!("\n✅ SEDA FAST enabled successfully with {count} client{}", plural(count));
	} else if !actually_new.is_empty() {
		info!("\n✅ SEDA FAST clients updated successfully ({count} total client{})", plural(count));
	} else {
		info!("\n✅ SEDA FAST is already enabled with {count} client{}", plural(count));
	}
	info!("\nRestart the data proxy service to apply the changes");
}
