//! Port of `src/index.ts` and `src/cli`.

pub mod command;
pub mod enable_fast;
pub mod get_version;
pub mod init;
pub mod node;
pub mod register;
pub mod run;
pub mod utils;

use command::{CommandDef, HelpWidths, Matches, OptionDef, Outcome};

use crate::constants::{DEFAULT_PRIVATE_KEY_JSON_FILE_NAME, PRIVATE_KEY_ENV_KEY};

fn add_common_options(command: CommandDef) -> CommandDef {
	command
		.option(
			OptionDef::new("-c, --config <string>", "Path to config.json or config.jsonc")
				.default_str("./config.json")
				.env("DATA_PROXY_CONFIG"),
		)
		.option(OptionDef::new("-p, --port <number>", "Port to run the server on").default_str(crate::constants::server_port()))
		.option(OptionDef::new(
			"-pkf, --private-key-file <string>",
			format!(
				"Path where to find the private key json (Defaults to either env variable ${PRIVATE_KEY_ENV_KEY} or {DEFAULT_PRIVATE_KEY_JSON_FILE_NAME})"
			),
		))
		.option(OptionDef::new("-n, --network <network>", "The SEDA network to chose"))
		.option(
			OptionDef::new(
				"--skip-registration-check",
				"Runs the data proxy without checking registration, useful for testing and development",
			)
			.default_bool(false),
		)
		.option(OptionDef::new(
			"-cca, --core-contract-address <string>",
			"Optional setting of the core contract address, fetches it automatically by default",
		))
		.option(OptionDef::new("-r, --rpc <rpc-url>", "Optional RPC URL to the SEDA network"))
}

/// The `dataproxy` program definition.
pub fn program() -> CommandDef {
	let run = add_common_options(CommandDef::new("run"))
		.description("Run the SEDA Data Proxy node")
		.option(
			OptionDef::new(
				"-dbg, --debug",
				"Sets log level at debug and runs the node without registration check and request verification",
			)
			.default_bool(false),
		)
		.option(
			OptionDef::new("-dp, --disable-proof", "Disables request verification mechanism, useful for testing and development")
				.default_bool(false),
		);

	let validate = add_common_options(CommandDef::new("validate"))
		.description("Validate the SEDA Data Proxy node configuration")
		.option(OptionDef::new("-s, --silent", "Do not print the config").default_bool(false));

	let init = CommandDef::new("init")
		.description("Initializes a config.json file and generates a private key")
		.option(
			OptionDef::new("-pkf, --private-key-file <string>", "Path where to create the private key json")
				.default_str(DEFAULT_PRIVATE_KEY_JSON_FILE_NAME),
		)
		.option(OptionDef::new("-c, --config <string>", "Path to config.json").default_str("./config.json"))
		.option(OptionDef::new("-n, --network <string>", "The SEDA network to chose"))
		.option(OptionDef::new("--print", "Print the content instead of writing it"));

	let register = CommandDef::new("register")
		.description("Register the Data Proxy node on the SEDA chain")
		.argument(
			"<admin-address>",
			"SEDA chain address to register as admin and payout address for completed requests. This should be the address with which you will be signing the transaction. Payout can also be set separately using the --payout-address flag.",
		)
		.argument("<fee>", "Fee amount per request in SEDA")
		.option(OptionDef::new("-pkf, --private-key-file <string>", "Path where to create the private key json"))
		.option(OptionDef::new("-n, --network <network>", "The SEDA network to chose"))
		.option(OptionDef::new(
			"--payout-address <address>",
			"SEDA chain address to payout for completing requests. If not provided, the admin address will be used as payout address.",
		))
		.option(OptionDef::new("--memo <string>", "A custom note to attach to this Data Proxy registration"));

	let enable_fast = CommandDef::new("enable-fast")
		.description("Enable Seda Fast with allowed client public keys")
		.option(OptionDef::new("-c, --config <string>", "Path to config.json").default_str("./config.json"))
		.option(OptionDef::new("--print", "Print the content instead of writing it"))
		.argument(
			"[allowed-clients]",
			"Comma-separated list of allowed client public keys (optional if existing clients are present)",
		);

	CommandDef::new("dataproxy")
		.description("SEDA Data Proxy CLI")
		.version(get_version::VERSION)
		.after_help("\r")
		.subcommand(run)
		.subcommand(validate)
		.subcommand(init)
		.subcommand(register)
		.subcommand(enable_fast)
		.help_description("Display this help")
}

/// Parses `std::env::args()`; prints help/version/errors and exits when that
/// is the outcome.
pub fn parse_args() -> Matches {
	let widths = HelpWidths {
		stdout: node::stdout_columns(),
		stderr: node::stderr_columns(),
	};
	let argv: Vec<String> = std::env::args().skip(1).collect();
	match command::parse(&program(), "dataproxy", argv, widths, &|key| std::env::var(key).ok()) {
		Outcome::Action(matches) => matches,
		Outcome::Exit { code, stdout, stderr } => {
			use std::io::Write;
			let _ = std::io::stdout().write_all(stdout.as_bytes());
			let _ = std::io::stderr().write_all(stderr.as_bytes());
			let _ = std::io::stdout().flush();
			std::process::exit(code)
		}
	}
}

/// Runs the action of the parsed command.
pub async fn dispatch(matches: Matches) {
	match matches.command.first().map(String::as_str) {
		Some("run") => run::run(&matches).await,
		Some("validate") => run::validate(&matches).await,
		Some("init") => init::init(&matches),
		Some("register") => register::register(&matches),
		Some("enable-fast") => enable_fast::enable_fast(&matches),
		_ => {}
	}
}

/// Effect's `logfmtLogger` line for a failure reported by `NodeRuntime.runMain`
/// (printed to stdout).
pub fn log_defect(cause: &str) {
	let timestamp = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ");
	println!("timestamp={timestamp} level=ERROR fiber=#0 cause={}", logfmt_value(cause));
}

/// logfmt's `escapeDoubleQuotes`: wrap in quotes, escaping `"` but keeping
/// existing backslash escapes.
fn logfmt_value(cause: &str) -> String {
	let mut escaped = String::with_capacity(cause.len() + 2);
	escaped.push('"');
	let mut chars = cause.chars().peekable();
	while let Some(c) = chars.next() {
		match c {
			'\\' => {
				escaped.push('\\');
				if let Some(next) = chars.next() {
					escaped.push(next);
				}
			}
			'"' => escaped.push_str("\\\""),
			c => escaped.push(c),
		}
	}
	escaped.push('"');
	escaped
}

#[cfg(test)]
mod tests {
	use super::*;

	fn run(args: &[&str]) -> Outcome {
		let widths = HelpWidths { stdout: None, stderr: None };
		command::parse(&program(), "dataproxy", args.iter().map(|s| s.to_string()).collect(), widths, &|_| None)
	}

	#[test]
	fn program_help_matches_ts() {
		let Outcome::Exit { code, stdout, stderr } = run(&["--help"]) else { panic!() };
		assert_eq!(code, 0);
		assert_eq!(stderr, "");
		assert_eq!(
			stdout,
			"Usage: dataproxy [options] [command]

SEDA Data Proxy CLI

Options:
  -V, --version                             output the version number
  -h, --help                                Display this help

Commands:
  run [options]                             Run the SEDA Data Proxy node
  validate [options]                        Validate the SEDA Data Proxy node configuration
  init [options]                            Initializes a config.json file and generates a private key
  register [options] <admin-address> <fee>  Register the Data Proxy node on the SEDA chain
  enable-fast [options] [allowed-clients]   Enable Seda Fast with allowed client public keys
  help [command]                            display help for command
\r\n"
		);
		let Outcome::Exit { code, stdout, stderr } = run(&[]) else { panic!() };
		assert_eq!((code, stdout.as_str()), (1, ""));
		assert!(stderr.starts_with("Usage: dataproxy [options] [command]"));
	}

	#[test]
	fn errors_match_ts() {
		let err = |args: &[&str]| match run(args) {
			Outcome::Exit { code: 1, stderr, .. } => stderr,
			other => panic!("{other:?}"),
		};
		assert_eq!(err(&["run", "--confg", "x"]), "error: unknown option '--confg'\n(Did you mean --config?)\n");
		assert_eq!(err(&["foo"]), "error: unknown command 'foo'\n");
		assert_eq!(err(&["run", "-x"]), "error: unknown option '-x'\n");
		assert_eq!(err(&["register"]), "error: missing required argument 'admin-address'\n");
		let Outcome::Exit { code, stdout, .. } = run(&["-V"]) else { panic!() };
		assert_eq!((code, stdout.as_str()), (0, concat!(env!("CARGO_PKG_VERSION"), "\n")));
	}

	#[test]
	fn options_parse() {
		let Outcome::Action(m) = run(&["run", "-pkf", "k.json", "-dbg", "--config=c.jsonc", "-p5000"]) else { panic!() };
		assert_eq!(m.command, vec!["run"]);
		assert_eq!(m.str("private-key-file").as_deref(), Some("k.json"));
		assert_eq!(m.str("config").as_deref(), Some("c.jsonc"));
		assert_eq!(m.str("port").as_deref(), Some("5000"));
		assert!(m.flag("debug"));
		assert!(!m.flag("disable-proof"));
		let Outcome::Action(m) = run(&["register", "seda1x", "1.5", "--memo", "hi"]) else { panic!() };
		assert_eq!((m.arg(0).as_deref(), m.arg(1).as_deref()), (Some("seda1x"), Some("1.5")));
		assert_eq!(m.str("memo").as_deref(), Some("hi"));
	}

	#[test]
	fn logfmt_escaping() {
		assert_eq!(
			logfmt_value("Error: (Invalid data at X: \"Expected a number value but received \"x\"\")"),
			r#""Error: (Invalid data at X: \"Expected a number value but received \"x\"\")""#
		);
		assert_eq!(logfmt_value(r"a\b"), r#""a\b""#);
	}
}
