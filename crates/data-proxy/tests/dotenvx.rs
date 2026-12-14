//! dotenvx parsing/expansion/decryption vectors generated from the real
//! `@dotenvx/dotenvx@1.75.1` `Parse` class (`difftest/node/dotenvx_vectors.cjs`).

use data_proxy::dotenvx::parse::{Env, Parse};
use data_proxy::dotenvx::{self, ConfigOptions};
use data_proxy::js::json::{self, Value};

fn string_map(value: &Value) -> Env {
	value
		.as_object()
		.map(|object| object.iter().map(|(k, v)| (k.to_lossy().into_owned(), v.as_str().unwrap_or("").to_string())).collect())
		.unwrap_or_default()
}

fn strings(value: &Value) -> Vec<String> {
	value.as_array().map(|items| items.iter().map(|v| v.as_str().unwrap_or("").to_string()).collect()).unwrap_or_default()
}

#[test]
fn matches_dotenvx_parse_vectors() {
	let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/vectors/dotenvx.json")).unwrap();
	let cases = json::parse(&src).unwrap();
	let cases = cases.as_array().unwrap();
	assert!(cases.len() >= 20);

	for (index, case) in cases.iter().enumerate() {
		let source = case.get("src").and_then(Value::as_str).unwrap();
		let process_env = string_map(case.get("processEnv").unwrap());
		let overload = case.get("overload").and_then(Value::as_bool).unwrap();
		let private_key = case.get("privateKey").and_then(Value::as_str);

		let result = Parse::new(source, private_key, &process_env, overload, Some("DOTENV_PRIVATE_KEY")).run();

		let expected = string_map(case.get("parsed").unwrap());
		assert_eq!(result.parsed, expected, "case {index}: parsed for {source:?}");
		assert_eq!(result.injected.keys().cloned().collect::<Vec<_>>(), strings(case.get("injected").unwrap()), "case {index}: injected");
		assert_eq!(
			result.pre_existed.keys().cloned().collect::<Vec<_>>(),
			strings(case.get("preExisted").unwrap()),
			"case {index}: preExisted"
		);
		assert_eq!(
			result.errors.iter().map(ToString::to_string).collect::<Vec<_>>(),
			strings(case.get("errors").unwrap()),
			"case {index}: errors"
		);
	}
}

const ENCRYPTED_ENV: &str = r#"DOTENV_PUBLIC_KEY="033e065f095778a6adc883204f87275b62895d169dba31accc18136b9305894bff"

# .env
HELLO="encrypted:BEfQCyUXXCMzr2Gal0R4HqPdoRj38W7hnaMxFLfTmPZft9IWbGL3tDjogjQbndccliORQ3HE/xudffv8E57YErEKz+ONTA8tHPtqPuNCSIX/EfBvYj9u4c2t3NACsLNumNeI/ZRl"
GREETING="Hello ${HELLO}"
"#;
const PRIVATE_KEY: &str = "74e2fdee6560cce4acc0317a7755fd83a16650e9a6ba6dc1bf8289b9202e094d";

fn temp_dir(name: &str) -> std::path::PathBuf {
	let dir = std::env::temp_dir().join(format!("dp-dotenvx-{name}-{}", std::process::id()));
	let _ = std::fs::remove_dir_all(&dir);
	std::fs::create_dir_all(&dir).unwrap();
	dir
}

#[test]
fn run_decrypts_with_keys_file_and_expands() {
	let dir = temp_dir("keys");
	std::fs::write(dir.join(".env"), ENCRYPTED_ENV).unwrap();
	let keys = dir.join("data-proxy.keys");
	std::fs::write(&keys, format!("# .env\nDOTENV_PRIVATE_KEY={PRIVATE_KEY}\n")).unwrap();

	let options = ConfigOptions {
		path: Some(dir.join(".env").to_string_lossy().into_owned()),
		env_keys_file: Some(keys.to_string_lossy().into_owned()),
		overload: true,
	};
	let mut env = Env::new();
	env.insert("HELLO".into(), "pre-existing".into());
	let mut injected = Vec::new();
	let outcome = dotenvx::run(&options, &mut env, |k, v| injected.push((k.to_string(), v.to_string())));

	assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
	assert_eq!(env["HELLO"], "World");
	assert_eq!(env["GREETING"], "Hello World");
	assert_eq!(outcome.unique_injected_keys.len(), 3);
	assert_eq!(injected.len(), 3);
	assert!(dotenvx::summary_message(&outcome).starts_with("injected env (3) from /"));
}

#[test]
fn run_uses_private_key_from_env_and_reports_missing_key() {
	let dir = temp_dir("envkey");
	let path = dir.join(".env");
	std::fs::write(&path, ENCRYPTED_ENV).unwrap();
	let options = ConfigOptions {
		path: Some(path.to_string_lossy().into_owned()),
		env_keys_file: Some(dir.join("absent.keys").to_string_lossy().into_owned()),
		overload: true,
	};

	let mut env = Env::new();
	env.insert("DOTENV_PRIVATE_KEY".into(), PRIVATE_KEY.into());
	let outcome = dotenvx::run(&options, &mut env, |_, _| {});
	assert!(outcome.errors.is_empty());
	assert_eq!(env["HELLO"], "World");

	let mut env = Env::new();
	let outcome = dotenvx::run(&options, &mut env, |_, _| {});
	assert_eq!(
		outcome.errors.iter().map(ToString::to_string).collect::<Vec<_>>(),
		vec!["[MISSING_PRIVATE_KEY] could not decrypt HELLO using private key 'DOTENV_PRIVATE_KEY='. fix: [https://github.com/dotenvx/dotenvx/issues/464]"]
	);
	assert!(env["HELLO"].starts_with("encrypted:"));
	assert_eq!(outcome.unique_injected_keys.len(), 3);
}

#[test]
fn run_reports_missing_file() {
	let dir = temp_dir("missing");
	let options = ConfigOptions { path: Some(dir.join("nope.env").to_string_lossy().into_owned()), env_keys_file: None, overload: true };
	let outcome = dotenvx::run(&options, &mut Env::new(), |_, _| {});
	assert_eq!(outcome.errors.len(), 1);
	assert_eq!(outcome.errors[0].code, "MISSING_ENV_FILE");
	assert_eq!(dotenvx::summary_message(&outcome), "injected env (0)");
}
