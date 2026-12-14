//! Port of the `@dotenvx/dotenvx` `config()` subset used at startup
//! (`index.ts`): `.env` loading with `overload: true`, variable expansion and
//! decryption of `encrypted:` values. Command substitution (`$(...)`) and
//! dotenvx armor are not supported.

pub mod decrypt;
pub mod errors;
pub mod parse;

use std::path::{Path, PathBuf};

use crate::cli::node::{color_depth, home_dir, path_join, path_resolve};
use errors::DotenvxError;
use parse::{scan, Env, Parse};

pub const DOTENVX_VERSION: &str = "1.75.1";

const PRIVATE_KEY_PREFIX: &str = "DOTENV_PRIVATE_KEY";
const PUBLIC_KEY_PREFIX: &str = "DOTENV_PUBLIC_KEY";

#[derive(Debug, Clone, Default)]
pub struct ConfigOptions {
	/// `options.path` (`DOTENV_CONFIG_PATH`).
	pub path: Option<String>,
	/// `options.envKeysFile`.
	pub env_keys_file: Option<String>,
	pub overload: bool,
}

#[derive(Debug, Default)]
pub struct ConfigOutcome {
	/// Every key/value written to the environment, in injection order.
	pub injected: Env,
	pub unique_injected_keys: Vec<String>,
	pub readable_filepaths: Vec<String>,
	pub errors: Vec<DotenvxError>,
}

/// `resolveHome`
fn resolve_home(filepath: &str) -> String {
	match filepath.strip_prefix('~') {
		Some(rest) => path_join(home_dir(), rest).to_string_lossy().into_owned(),
		None => filepath.to_string(),
	}
}

/// `guessPrivateKeyFilename`
fn guess_private_key_filename(private_key_name: &str) -> String {
	if private_key_name == PRIVATE_KEY_PREFIX {
		return ".env".into();
	}
	let suffix = private_key_name.get(PRIVATE_KEY_PREFIX.len() + 1..).unwrap_or("");
	format!(".env.{}", suffix.split('_').collect::<Vec<_>>().join(".").to_lowercase())
}

/// `buildEnvs` + `determine`: the env files to load.
fn determine_env_files(options: &ConfigOptions, process_env: &Env) -> Vec<String> {
	if let Some(path) = options.path.as_deref().filter(|p| !p.is_empty()) {
		return vec![resolve_home(path)];
	}
	let private_key_names: Vec<&String> = process_env.keys().filter(|k| k.starts_with(PRIVATE_KEY_PREFIX)).collect();
	if !private_key_names.is_empty() {
		return private_key_names.into_iter().map(|name| guess_private_key_filename(name)).collect();
	}
	vec![".env".into()]
}

/// `canonicalEnvFilename`
fn canonical_env_filename(filepath: &Path) -> String {
	let mut filename = filepath.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
	if filename.starts_with(".env") && filename.ends_with(".txt") {
		filename.truncate(filename.len() - 4);
	}
	filename
}

/// `envResolution/environment`
fn environment(filename: &str) -> String {
	let parts: Vec<&str> = filename.split('.').collect();
	let possible: Vec<&str> = parts.iter().skip(2).copied().collect();
	match possible.len() {
		0 => filename.replacen(".env", "development", 1),
		1 => possible[0].to_string(),
		_ => possible[..2].join("_"),
	}
}

/// `keyNamesForEnvFile`: `(publicKeyName, privateKeyName)`.
fn key_names_for_env_file(filepath: &Path) -> (String, String) {
	let filename = canonical_env_filename(filepath);
	if filename == ".env" {
		return (PUBLIC_KEY_PREFIX.into(), PRIVATE_KEY_PREFIX.into());
	}
	let env = environment(&filename).to_uppercase();
	(format!("{PUBLIC_KEY_PREFIX}_{env}"), format!("{PRIVATE_KEY_PREFIX}_{env}"))
}

/// `readFileKeySync`: last non-empty value of `key_name` in `filepath`.
fn read_file_key(key_name: &str, filepath: &Path) -> Option<String> {
	let src = std::fs::read(filepath).ok()?;
	let parsed = scan(&String::from_utf8_lossy(&src));
	parsed.get(key_name).and_then(|values| values.last()).filter(|v| !v.is_empty()).cloned()
}

/// `readProcessKey`
fn read_process_key<'a>(process_env: &'a Env, key_name: &str) -> Option<&'a String> {
	process_env.get(key_name).filter(|v| !v.is_empty())
}

/// `invertForPrivateKeyName`
fn invert_for_private_key_name(filepath: &Path) -> Option<String> {
	let src = std::fs::read(filepath).ok()?;
	let parsed = scan(&String::from_utf8_lossy(&src));
	let public_key_name = parsed.keys().filter(|name| name.starts_with(PUBLIC_KEY_PREFIX)).last()?;
	Some(public_key_name.replacen(PUBLIC_KEY_PREFIX, PRIVATE_KEY_PREFIX, 1))
}

/// `keyValuesSync(...).privateKeyValue` (armor is not supported).
fn private_key_value(filepath: &Path, keys_filepath: Option<&str>, process_env: &Env) -> Option<String> {
	let (_, private_key_name) = key_names_for_env_file(filepath);
	if let Some(key) = read_process_key(process_env, &private_key_name) {
		return Some(key.clone());
	}
	let keys_filepath = match keys_filepath.filter(|p| !p.is_empty()) {
		Some(path) => path_resolve(path),
		None => path_resolve(filepath.parent().unwrap_or(Path::new("/")).join(".env.keys")),
	};
	if let Some(key) = read_file_key(&private_key_name, &keys_filepath) {
		return Some(key);
	}
	let inverted = invert_for_private_key_name(filepath)?;
	read_process_key(process_env, &inverted).cloned().or_else(|| read_file_key(&inverted, &keys_filepath))
}

/// `detectEncodingSync` + `readFileXSync`. A UTF-8 BOM is kept, like Node.
fn decode_env_file(bytes: &[u8]) -> String {
	if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
		let units: Vec<u16> = bytes.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
		return String::from_utf16_lossy(&units);
	}
	String::from_utf8_lossy(bytes).into_owned()
}

fn snapshot_process_env() -> Env {
	std::env::vars_os()
		.map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned()))
		.collect()
}

/// `Run.runSync()` against an explicit environment. `inject` is called for
/// every parsed key/value.
pub fn run(options: &ConfigOptions, process_env: &mut Env, mut inject: impl FnMut(&str, &str)) -> ConfigOutcome {
	let mut outcome = ConfigOutcome::default();

	for env_filepath in determine_env_files(options, process_env) {
		let filepath: PathBuf = path_resolve(&env_filepath);
		let src = match std::fs::read(&filepath) {
			Ok(bytes) => decode_env_file(&bytes),
			Err(error) => {
				let missing = error.kind() == std::io::ErrorKind::NotFound
					|| error.kind() == std::io::ErrorKind::IsADirectory
					|| error.raw_os_error() == Some(libc::EISDIR);
				outcome.errors.push(if missing { errors::missing_env_file(&env_filepath) } else { errors::plain(error.to_string()) });
				continue;
			}
		};
		if !outcome.readable_filepaths.contains(&env_filepath) {
			outcome.readable_filepaths.push(env_filepath.clone());
		}

		let (_, private_key_name) = key_names_for_env_file(&filepath);
		let private_key = private_key_value(&filepath, options.env_keys_file.as_deref(), process_env);
		let result =
			Parse::new(&src, private_key.as_deref(), process_env, options.overload, Some(&private_key_name)).run();

		outcome.errors.extend(result.errors);
		for (key, value) in &result.parsed {
			inject(key, value);
			process_env.insert(key.clone(), value.clone());
			outcome.injected.insert(key.clone(), value.clone());
		}
		for key in result.injected.keys() {
			if !outcome.unique_injected_keys.contains(key) {
				outcome.unique_injected_keys.push(key.clone());
			}
		}
	}

	outcome
}

/// `config()` against the process environment: injects the values, prints
/// errors to stderr and the summary line to stdout.
pub fn config(options: &ConfigOptions) -> ConfigOutcome {
	let mut process_env = snapshot_process_env();
	let outcome = run(options, &mut process_env, |key, value| {
		if !key.is_empty() && !key.contains(['=', '\0']) && !value.contains('\0') {
			// SAFETY: called from `main` before any other thread is started.
			std::env::set_var(key, value);
		}
	});

	let depth = color_depth();
	for error in &outcome.errors {
		eprintln!("{}", bold(depth, &color(depth, "red", &format!("☠ {error}"))));
	}
	println!("{}", color(depth, "amber", &format!("⟐ {} · dotenvx@{DOTENVX_VERSION}", summary_message(&outcome))));
	outcome
}

pub fn summary_message(outcome: &ConfigOutcome) -> String {
	let mut message = format!("injected env ({})", outcome.unique_injected_keys.len());
	if !outcome.readable_filepaths.is_empty() {
		message.push_str(&format!(" from {}", outcome.readable_filepaths.join(", ")));
	}
	message
}

/// `index.ts`: `dotenv.config({ path: DOTENV_CONFIG_PATH, envKeysFile, overload: true })`.
pub fn config_from_process_env() -> ConfigOutcome {
	let env_keys_file = std::env::var("DOTENV_KEYS_PATH")
		.unwrap_or_else(|_| path_join(home_dir(), ".dotenvx/data-proxy.keys").to_string_lossy().into_owned());
	config(&ConfigOptions { path: std::env::var("DOTENV_CONFIG_PATH").ok(), env_keys_file: Some(env_keys_file), overload: true })
}

/// `shared/colors.js` `getColor`
fn color(depth: u8, name: &str, message: &str) -> String {
	let truecolor = match name {
		"amber" => Some((236, 213, 63)),
		"red" => Some((140, 35, 50)),
		_ => None,
	};
	let (code256, code16) = match name {
		"amber" => (136, 33),
		"red" => (124, 31),
		_ => (244, 37),
	};
	match (depth, truecolor) {
		(24.., Some((r, g, b))) => format!("\x1b[38;2;{r};{g};{b}m{message}\x1b[39m"),
		(8.., _) => format!("\x1b[38;5;{code256}m{message}\x1b[39m"),
		(4.., _) => format!("\x1b[{code16}m{message}\x1b[39m"),
		_ => message.to_string(),
	}
}

fn bold(depth: u8, message: &str) -> String {
	if depth >= 4 {
		format!("\x1b[1m{message}\x1b[22m")
	} else {
		message.to_string()
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn env_file_names() {
		assert_eq!(guess_private_key_filename("DOTENV_PRIVATE_KEY"), ".env");
		assert_eq!(guess_private_key_filename("DOTENV_PRIVATE_KEY_PRODUCTION"), ".env.production");
		assert_eq!(guess_private_key_filename("DOTENV_PRIVATE_KEY_CI_EU"), ".env.ci.eu");
		assert_eq!(key_names_for_env_file(Path::new("/x/.env")).1, "DOTENV_PRIVATE_KEY");
		assert_eq!(key_names_for_env_file(Path::new("/x/.env.production")).1, "DOTENV_PRIVATE_KEY_PRODUCTION");
		assert_eq!(key_names_for_env_file(Path::new("/x/.env.ci.eu.txt")).1, "DOTENV_PRIVATE_KEY_CI_EU");
		assert_eq!(key_names_for_env_file(Path::new("/x/.env1")).1, "DOTENV_PRIVATE_KEY_DEVELOPMENT1");
		assert_eq!(key_names_for_env_file(Path::new("/x/custom")).1, "DOTENV_PRIVATE_KEY_CUSTOM");
	}

	#[test]
	fn determine_prefers_path_then_private_keys() {
		let mut env = Env::new();
		assert_eq!(determine_env_files(&ConfigOptions::default(), &env), vec![".env"]);
		env.insert("DOTENV_PRIVATE_KEY_STAGING".into(), "k".into());
		assert_eq!(determine_env_files(&ConfigOptions::default(), &env), vec![".env.staging"]);
		let options = ConfigOptions { path: Some("other.env".into()), ..Default::default() };
		assert_eq!(determine_env_files(&options, &env), vec!["other.env"]);
	}

	#[test]
	fn summary() {
		let mut outcome = ConfigOutcome::default();
		assert_eq!(summary_message(&outcome), "injected env (0)");
		outcome.unique_injected_keys = vec!["A".into()];
		outcome.readable_filepaths = vec![".env".into()];
		assert_eq!(summary_message(&outcome), "injected env (1) from .env");
	}

	#[test]
	fn colors_follow_depth() {
		assert_eq!(color(1, "amber", "x"), "x");
		assert_eq!(color(4, "amber", "x"), "\x1b[33mx\x1b[39m");
		assert_eq!(color(8, "red", "x"), "\x1b[38;5;124mx\x1b[39m");
		assert_eq!(color(24, "amber", "x"), "\x1b[38;2;236;213;63mx\x1b[39m");
		assert_eq!(bold(4, "x"), "\x1b[1mx\x1b[22m");
	}
}
